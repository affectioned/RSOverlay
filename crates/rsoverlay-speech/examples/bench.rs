//! Voice typing benchmark and GPU/CPU self-test (no VR, no OpenVR):
//!   cargo run --release -p rsoverlay-speech --example bench -- <16 kHz mono 16-bit wav> [gpu|cpu] [runs] [fast|accurate|best]
//! Logs the model load time, the warm-up (first run: shader compilation on
//! the GPU) and each transcription, then the text.

use rsoverlay_core::config::{VoiceCompute, VoiceModel};
use rsoverlay_speech::{Event, Speech};

fn main() {
    tracing_subscriber::fmt().with_env_filter("rsoverlay_speech=info,whisper_rs=warn").with_target(false).init();
    let mut a = std::env::args().skip(1);
    let wav = a.next().expect("wav path");
    let compute = if a.next().as_deref() == Some("cpu") { VoiceCompute::Cpu } else { VoiceCompute::Gpu };
    let runs: usize = a.next().and_then(|r| r.parse().ok()).unwrap_or(3);
    let model = match a.next().as_deref() {
        Some("accurate") => VoiceModel::Accurate,
        Some("best") => VoiceModel::Best,
        _ => VoiceModel::Fast,
    };
    let b = std::fs::read(wav).unwrap();
    let data = b.windows(4).position(|w| w == b"data").unwrap() + 8;
    let audio: Vec<f32> = b[data..].as_chunks::<2>().0.iter().map(|c| i16::from_le_bytes(*c) as f32 / 32768.0).collect();
    let dir = rsoverlay_core::config::models_dir();
    let mut s = Speech::spawn(dir.clone());
    s.warm_up(&dir, model, compute);
    for i in 0..runs {
        s.transcribe(audio.clone(), model, compute);
        loop {
            match s.poll() {
                Some(Event::Text(t)) => {
                    println!("run {i}: {t:?}  [{}]", rsoverlay_core::config::voice_device());
                    break;
                }
                Some(Event::Error(e)) => panic!("{e}"),
                _ => std::thread::sleep(std::time::Duration::from_millis(5)),
            }
        }
    }
}
