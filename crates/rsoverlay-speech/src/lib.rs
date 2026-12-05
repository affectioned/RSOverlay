//! Voice typing: speech → text with Whisper (whisper.cpp), on the GPU
//! (Vulkan: NVIDIA, AMD, Intel) or the CPU, entirely on this PC.
//! Multilingual: the spoken language is detected.
//!
//! The model is downloaded on first use into `%APPDATA%\RSOverlay\models`
//! (checked against its SHA-256) and loaded when needed. A GPU context is
//! freed after [`GPU_IDLE`] without dictation so the game gets its VRAM
//! back; without a usable GPU everything falls back to the CPU.
//! All the work happens on one background thread; the UI polls
//! [`Speech::poll`] for status lines and the finished text.

#[cfg(whisper_engine)]
mod vulkan;

use rsoverlay_core::config::{VoiceCompute, VoiceModel};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;
#[cfg(whisper_engine)]
use std::time::Instant;
#[cfg(whisper_engine)]
use tracing::{info, warn};

/// A Whisper model file from whisper.cpp's model repository.
#[derive(Copy, Clone, Debug)]
pub struct ModelFile {
    pub file: &'static str,
    pub sha256: &'static str,
    pub bytes: u64,
}

pub fn model_file(m: VoiceModel) -> ModelFile {
    match m {
        VoiceModel::Fast => ModelFile {
            file: "ggml-base-q5_1.bin",
            sha256: "422f1ae452ade6f30a004d7e5c6a43195e4433bc370bf23fac9cc591f01a8898",
            bytes: 59_707_625,
        },
        VoiceModel::Accurate => ModelFile {
            file: "ggml-small-q5_1.bin",
            sha256: "ae85e4a935d7a567bd102fe55afc16bb595bdb618e11b2fc7591bc08120411bb",
            bytes: 190_085_487,
        },
        VoiceModel::Best => ModelFile {
            file: "ggml-large-v3-turbo-q5_0.bin",
            sha256: "394221709cd5ad1f40c46e6031ca61bce88931e6e088c188294c6d5a55ffa7e2",
            bytes: 574_041_195,
        },
    }
}

/// The model that actually runs: Best takes minutes per message on a
/// CPU (measured: over 10 min beside a VR game), so there it's Accurate.
pub fn model_for(m: VoiceModel, on_cpu: bool) -> VoiceModel {
    if on_cpu && m == VoiceModel::Best {
        VoiceModel::Accurate
    } else {
        m
    }
}

/// Is `m` already downloaded into `dir`?
pub fn model_ready(dir: &Path, m: VoiceModel) -> bool {
    let f = model_file(m);
    std::fs::metadata(dir.join(f.file)).is_ok_and(|md| md.len() == f.bytes)
}

/// What the worker reports back.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// Progress line for the keyboard bar ("Downloading speech model 42%").
    Status(String),
    /// Finished: what was said (may be empty: nothing recognised).
    Text(String),
    Error(String),
}

#[cfg_attr(not(windows), allow(dead_code))]
enum Job {
    Transcribe { audio: Vec<f32>, model: VoiceModel, compute: VoiceCompute },
    /// Load the model and run a second of silence through it, so the
    /// first real dictation isn't the one paying for shader compilation.
    Warm { model: VoiceModel, compute: VoiceCompute },
}

/// How long a GPU context is kept after the last dictation.
pub const GPU_IDLE: Duration = Duration::from_secs(60);

/// Where a job runs, and why not on the GPU.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Choice {
    Gpu,
    Cpu(CpuWhy),
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum CpuWhy {
    /// Run on: CPU in Settings.
    Chosen,
    /// No Vulkan loader (vulkan-1.dll) on this PC.
    NoVulkan,
    /// The GPU failed earlier this session.
    GpuFailed,
}

/// The GPU/CPU decision: the setting, whether a Vulkan loader exists, and
/// whether the GPU already failed this session.
pub fn choose(pref: VoiceCompute, vulkan_loader: bool, gpu_failed: bool) -> Choice {
    match pref {
        VoiceCompute::Cpu => Choice::Cpu(CpuWhy::Chosen),
        VoiceCompute::Gpu if !vulkan_loader => Choice::Cpu(CpuWhy::NoVulkan),
        VoiceCompute::Gpu if gpu_failed => Choice::Cpu(CpuWhy::GpuFailed),
        VoiceCompute::Gpu => Choice::Gpu,
    }
}

/// What Settings shows. `gpu` = the GPU whisper.cpp found, when it was
/// asked to use one.
pub fn device_label(choice: Choice, gpu: Option<&str>) -> String {
    match (choice, gpu) {
        (Choice::Gpu, Some(name)) => format!("GPU ({name})"),
        (Choice::Gpu, None) => "CPU (no usable GPU)".into(),
        (Choice::Cpu(CpuWhy::Chosen), _) => "CPU".into(),
        (Choice::Cpu(CpuWhy::NoVulkan), _) => "CPU (no Vulkan driver found)".into(),
        (Choice::Cpu(CpuWhy::GpuFailed), _) => "CPU (the GPU failed)".into(),
    }
}

/// The first GPU ggml sees (after a context was created): its name and
/// free video memory, MiB.
#[cfg(whisper_engine)]
fn gpu_info() -> Option<(String, u64)> {
    use whisper_rs_sys as sys;
    unsafe {
        for i in 0..sys::ggml_backend_dev_count() {
            let dev = sys::ggml_backend_dev_get(i);
            let t = sys::ggml_backend_dev_type(dev);
            if t == sys::ggml_backend_dev_type_GGML_BACKEND_DEVICE_TYPE_GPU || t == sys::ggml_backend_dev_type_GGML_BACKEND_DEVICE_TYPE_IGPU {
                let d = sys::ggml_backend_dev_description(dev);
                let name = if d.is_null() { "GPU".into() } else { std::ffi::CStr::from_ptr(d).to_string_lossy().into_owned() };
                let (mut free, mut total) = (0usize, 0usize);
                sys::ggml_backend_dev_memory(dev, &mut free, &mut total);
                return Some((name, (free >> 20) as u64));
            }
        }
    }
    None
}

#[cfg(whisper_engine)]
fn gpu_name() -> Option<String> {
    gpu_info().map(|g| g.0)
}

/// Handle to the transcription thread.
pub struct Speech {
    tx: mpsc::Sender<Job>,
    rx: mpsc::Receiver<Event>,
    busy: bool,
}

impl Speech {
    pub fn spawn(models_dir: PathBuf) -> Self {
        let (tx, jobs) = mpsc::channel::<Job>();
        let (events, rx) = mpsc::channel::<Event>();
        let _ = std::thread::Builder::new().name("speech".into()).spawn(move || worker(models_dir, jobs, events));
        Self { tx, rx, busy: false }
    }

    /// Transcribe 16 kHz mono audio. Results arrive through [`poll`].
    pub fn transcribe(&mut self, audio: Vec<f32>, model: VoiceModel, compute: VoiceCompute) {
        if self.tx.send(Job::Transcribe { audio, model, compute }).is_ok() {
            self.busy = true;
        }
    }

    /// Load the model in the background (a no-op when it isn't downloaded
    /// yet), so the dictation that follows starts fast.
    pub fn warm_up(&mut self, dir: &Path, model: VoiceModel, compute: VoiceCompute) {
        if model_ready(dir, model) {
            let _ = self.tx.send(Job::Warm { model, compute });
        }
    }

    /// A job is queued or running.
    pub fn busy(&self) -> bool {
        self.busy
    }

    pub fn poll(&mut self) -> Option<Event> {
        let e = self.rx.try_recv().ok()?;
        if matches!(e, Event::Text(_) | Event::Error(_)) {
            self.busy = false;
        }
        Some(e)
    }
}

/// A build without whisper.cpp (Linux built without the `whisper` feature,
/// like the zig cross check): voice typing answers every job with an error
/// the UI shows.
#[cfg(not(whisper_engine))]
fn worker(_dir: PathBuf, jobs: mpsc::Receiver<Job>, events: mpsc::Sender<Event>) {
    while let Ok(job) = jobs.recv() {
        if matches!(job, Job::Transcribe { .. }) {
            let _ = events.send(Event::Error("Voice typing isn't in this build of RSOverlay (Linux builds need the `whisper` feature)".into()));
        }
    }
}

#[cfg(whisper_engine)]
struct Loaded {
    model: VoiceModel,
    /// The GPU was asked for (it may still have ended up on the CPU).
    asked_gpu: bool,
    /// Actually running on a GPU.
    gpu: bool,
    ctx: whisper_rs::WhisperContext,
    last_used: Instant,
}

#[cfg(whisper_engine)]
#[derive(Default)]
struct Engine {
    loaded: Option<Loaded>,
    gpu_failed: bool,
}

#[cfg(whisper_engine)]
fn worker(dir: PathBuf, jobs: mpsc::Receiver<Job>, events: mpsc::Sender<Event>) {
    whisper_rs::install_logging_hooks();
    let mut eng = Engine::default();
    loop {
        let job = match jobs.recv_timeout(Duration::from_secs(10)) {
            Ok(j) => j,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                // Give the game its VRAM back.
                if eng.loaded.as_ref().is_some_and(|l| l.gpu && l.last_used.elapsed() >= GPU_IDLE) {
                    info!("voice typing: freeing the GPU model after {} s idle", GPU_IDLE.as_secs());
                    eng.loaded = None;
                }
                continue;
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };
        match job {
            Job::Transcribe { audio, model, compute } => {
                let r = run(&dir, &mut eng, &audio, model, compute, Some(&events));
                let _ = events.send(match r {
                    Ok(t) => Event::Text(t),
                    Err(e) => {
                        warn!("voice typing: {e:#}");
                        Event::Error(format!("{e:#}"))
                    }
                });
            }
            Job::Warm { model, compute } => {
                let t0 = Instant::now();
                match run(&dir, &mut eng, &[0.0; 16_000], model, compute, None) {
                    Ok(_) => info!("voice typing: warmed up in {:.2} s", t0.elapsed().as_secs_f32()),
                    Err(e) => warn!("voice typing warm-up: {e:#}"),
                }
            }
        }
    }
}

/// Create the context for a model on the GPU or the CPU.
#[cfg(whisper_engine)]
fn load(path: &Path, name: &str, gpu: bool) -> anyhow::Result<whisper_rs::WhisperContext> {
    let mut p = whisper_rs::WhisperContextParameters::default();
    p.use_gpu(gpu);
    whisper_rs::WhisperContext::new_with_params(path, p).map_err(|e| anyhow::anyhow!("loading {name}: {e}"))
}

/// `events`: None for a silent warm-up (no status lines, no download).
#[cfg(whisper_engine)]
fn run(dir: &Path, eng: &mut Engine, audio: &[f32], model: VoiceModel, compute: VoiceCompute, events: Option<&mpsc::Sender<Event>>) -> anyhow::Result<String> {
    use anyhow::Context;
    // whisper.cpp is built for AVX2 (see .cargo/config.toml).
    #[cfg(target_arch = "x86_64")]
    anyhow::ensure!(
        std::is_x86_feature_detected!("avx2") && std::is_x86_feature_detected!("fma") && std::is_x86_feature_detected!("f16c"),
        "this CPU has no AVX2, which voice typing needs"
    );
    let status = |t: &str| {
        if let Some(e) = events {
            let _ = e.send(Event::Status(t.into()));
        }
    };
    // Under half a second of audio: nothing to transcribe (a warm-up
    // second of silence is longer).
    if audio.len() < 8_000 {
        return Ok(String::new());
    }
    // Linux builds without the `vulkan` feature have the CPU backend only.
    let compute = if cfg!(all(target_os = "linux", not(whisper_vulkan))) { VoiceCompute::Cpu } else { compute };
    let on_cpu = choose(compute, vulkan::loader_present(), eng.gpu_failed) != Choice::Gpu;
    let model = model_for(model, on_cpu);
    let f = model_file(model);
    let path = dir.join(f.file);
    if !model_ready(dir, model) {
        anyhow::ensure!(events.is_some(), "speech model not downloaded");
        let mut last = u64::MAX;
        let body = rsoverlay_core::update::download_model(f.file, f.sha256, f.bytes as usize + 1024, &mut |got, total| {
            let pct = got * 100 / total.unwrap_or(f.bytes).max(1);
            if pct != last {
                last = pct;
                status(&format!("Downloading speech model {pct}%"));
            }
        })
        .context("downloading the speech model")?;
        std::fs::create_dir_all(dir).context("creating the models folder")?;
        let tmp = path.with_extension("part");
        std::fs::write(&tmp, &body).context("saving the speech model")?;
        std::fs::rename(&tmp, &path).context("saving the speech model")?;
        info!("voice typing: downloaded {}", f.file);
    }
    loop {
        let choice = choose(compute, vulkan::loader_present(), eng.gpu_failed);
        let want_gpu = choice == Choice::Gpu;
        if eng.loaded.as_ref().map(|l| (l.model, l.asked_gpu)) != Some((model, want_gpu)) {
            status("Loading speech model…");
            eng.loaded = None;
            let t0 = Instant::now();
            let free_before = if want_gpu { gpu_info().map(|g| g.1) } else { None };
            match load(&path, f.file, want_gpu) {
                Ok(ctx) => {
                    let found = if want_gpu { gpu_name() } else { None };
                    if let (Some(b), Some((_, a))) = (free_before, gpu_info()) {
                        info!("voice typing: the model holds {} MiB of video memory", b.saturating_sub(a));
                    }
                    // Asked for the GPU but ggml found none: it ran on the CPU.
                    let label = device_label(choice, found.as_deref());
                    info!("voice typing: {} loaded on {label} in {:.2} s", f.file, t0.elapsed().as_secs_f32());
                    rsoverlay_core::config::set_voice_device(&label);
                    eng.loaded = Some(Loaded { model, asked_gpu: want_gpu, gpu: found.is_some(), ctx, last_used: Instant::now() });
                }
                Err(e) if want_gpu => {
                    warn!("voice typing: GPU load failed, using the CPU: {e:#}");
                    eng.gpu_failed = true;
                    continue;
                }
                Err(e) => return Err(e),
            }
        }
        let l = eng.loaded.as_mut().expect("loaded above");
        status("Transcribing…");
        let on_gpu = l.gpu;
        match transcribe(&l.ctx, audio, on_gpu) {
            Ok(t) => {
                l.last_used = Instant::now();
                return Ok(t);
            }
            Err(e) if on_gpu => {
                warn!("voice typing: GPU transcription failed, retrying on the CPU: {e:#}");
                eng.gpu_failed = true;
                eng.loaded = None;
            }
            Err(e) => return Err(e),
        }
    }
}

#[cfg(whisper_engine)]
fn transcribe(ctx: &whisper_rs::WhisperContext, audio: &[f32], gpu: bool) -> anyhow::Result<String> {
    let t0 = Instant::now();
    let free_before = if gpu { gpu_info().map(|g| g.1) } else { None };
    let mut state = ctx.create_state().map_err(|e| anyhow::anyhow!("whisper state: {e}"))?;
    let mut p = whisper_rs::FullParams::new(whisper_rs::SamplingStrategy::Greedy { best_of: 1 });
    // Leave cores for the game.
    let threads = if gpu { 2 } else { std::thread::available_parallelism().map_or(4, |n| n.get() / 2).clamp(2, 8) };
    p.set_n_threads(threads as _);
    p.set_language(Some("auto"));
    p.set_no_context(true);
    p.set_suppress_blank(true);
    p.set_print_progress(false);
    p.set_print_realtime(false);
    p.set_print_special(false);
    p.set_print_timestamps(false);
    state.full(p, audio).map_err(|e| anyhow::anyhow!("transcribing: {e}"))?;
    if let (Some(b), Some((_, a))) = (free_before, if gpu { gpu_info() } else { None }) {
        info!("voice typing: this run holds {} MiB of video memory on top of the model", b.saturating_sub(a));
    }
    let segments: Vec<String> = (0..state.full_n_segments())
        .filter_map(|i| state.get_segment(i))
        .filter_map(|s| s.to_str_lossy().ok().map(|t| t.into_owned()))
        .collect();
    let text = clean(&segments);
    info!(
        "voice typing: {:.1} s of audio → {} chars in {:.2} s ({}, {threads} threads)",
        audio.len() as f32 / 16_000.0,
        text.chars().count(),
        t0.elapsed().as_secs_f32(),
        if gpu { "GPU" } else { "CPU" }
    );
    Ok(text)
}

/// Join Whisper's segments, dropping its non-speech tags ("[BLANK_AUDIO]",
/// "(music)", "[Applause]").
pub fn clean(segments: &[String]) -> String {
    let mut out = String::new();
    for s in segments {
        let mut kept = String::new();
        let mut depth = 0u32;
        for c in s.chars() {
            match c {
                '[' | '(' if depth == 0 && kept.trim().is_empty() => depth = 1,
                ']' | ')' if depth == 1 => depth = 0,
                _ if depth == 1 => {}
                _ => kept.push(c),
            }
        }
        let t = kept.trim();
        if !t.is_empty() {
            if !out.is_empty() {
                out.push(' ');
            }
            out.push_str(t);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_speech_tags_are_dropped_and_segments_joined() {
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert_eq!(clean(&s(&[" Hello there.", " How are you?"])), "Hello there. How are you?");
        assert_eq!(clean(&s(&[" [BLANK_AUDIO]"])), "");
        assert_eq!(clean(&s(&[" (music)", " Hi!"])), "Hi!");
        // Brackets inside a sentence are speech, keep them.
        assert_eq!(clean(&s(&[" I said (quietly) no"])), "I said (quietly) no");
    }

    #[test]
    fn gpu_cpu_choice_and_fallback() {
        use VoiceCompute::{Cpu, Gpu};
        // GPU wanted, loader there, nothing failed: GPU.
        assert_eq!(choose(Gpu, true, false), Choice::Gpu);
        // The setting wins over everything.
        assert_eq!(choose(Cpu, true, false), Choice::Cpu(CpuWhy::Chosen));
        assert_eq!(choose(Cpu, false, true), Choice::Cpu(CpuWhy::Chosen));
        // No Vulkan loader: CPU, and never touch the GPU.
        assert_eq!(choose(Gpu, false, false), Choice::Cpu(CpuWhy::NoVulkan));
        assert_eq!(choose(Gpu, false, true), Choice::Cpu(CpuWhy::NoVulkan));
        // A GPU that failed once stays off for the session.
        assert_eq!(choose(Gpu, true, true), Choice::Cpu(CpuWhy::GpuFailed));
    }

    #[test]
    fn device_labels() {
        assert_eq!(device_label(Choice::Gpu, Some("NVIDIA GeForce RTX 4070")), "GPU (NVIDIA GeForce RTX 4070)");
        assert_eq!(device_label(Choice::Gpu, None), "CPU (no usable GPU)");
        assert_eq!(device_label(Choice::Cpu(CpuWhy::Chosen), None), "CPU");
        assert_eq!(device_label(Choice::Cpu(CpuWhy::NoVulkan), None), "CPU (no Vulkan driver found)");
        assert_eq!(device_label(Choice::Cpu(CpuWhy::GpuFailed), None), "CPU (the GPU failed)");
    }

    #[test]
    fn best_runs_only_on_a_gpu() {
        assert_eq!(model_for(VoiceModel::Best, false), VoiceModel::Best);
        assert_eq!(model_for(VoiceModel::Best, true), VoiceModel::Accurate);
        assert_eq!(model_for(VoiceModel::Fast, true), VoiceModel::Fast);
    }

    #[test]
    fn model_files_are_whisper_ggml() {
        for m in [VoiceModel::Fast, VoiceModel::Accurate, VoiceModel::Best] {
            let f = model_file(m);
            assert!(f.file.starts_with("ggml-") && f.file.ends_with(".bin"));
            assert_eq!(f.sha256.len(), 64);
        }
    }

    /// RSO_TEST_WAV=<16 kHz mono 16-bit wav>: transcribe it with the
    /// Fast model and print the text.
    #[test]
    #[ignore]
    fn transcribes_a_wav() {
        let Ok(path) = std::env::var("RSO_TEST_WAV") else { return };
        let b = std::fs::read(path).unwrap();
        let data = b.windows(4).position(|w| w == b"data").unwrap() + 8;
        let audio: Vec<f32> = b[data..].as_chunks::<2>().0.iter().map(|c| i16::from_le_bytes(*c) as f32 / 32768.0).collect();
        let mut s = Speech::spawn(rsoverlay_core::config::models_dir());
        s.transcribe(audio, VoiceModel::Fast, VoiceCompute::Cpu);
        loop {
            match s.rx.recv().unwrap() {
                Event::Text(t) => {
                    println!("text: {t:?}");
                    assert!(!t.is_empty());
                    break;
                }
                Event::Error(e) => panic!("{e}"),
                Event::Status(_) => {}
            }
        }
    }

    /// Downloads the Fast model (60 MB) and transcribes silence.
    #[test]
    #[ignore]
    fn downloads_and_runs_the_fast_model() {
        let dir = rsoverlay_core::config::models_dir();
        let mut s = Speech::spawn(dir);
        s.transcribe(vec![0.0; 16_000 * 2], VoiceModel::Fast, VoiceCompute::Gpu);
        loop {
            match s.rx.recv().unwrap() {
                Event::Status(l) => println!("{l}"),
                Event::Text(t) => {
                    println!("text: {t:?}");
                    break;
                }
                Event::Error(e) => panic!("{e}"),
            }
        }
    }
}
