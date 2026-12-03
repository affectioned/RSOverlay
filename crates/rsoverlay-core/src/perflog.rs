//! The performance log: while it's on, every game gets a CSV (one row per
//! second) and a summary (frame rate, 1% low, frame times, reprojection,
//! load), kept in a folder next to config.toml. Off by default.
//!
//! The VR loop only does arithmetic: the files are written by a worker
//! thread, so a slow disk can't make the overlay stutter. The summary is
//! rewritten once a minute, so a crash loses a minute at most.

use crate::perf::Frame;
use crate::session::{Cumulative, FrameStats};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, Sender};

/// Sessions kept; the oldest go first.
pub const KEEP: usize = 100;
/// Shorter than this isn't worth a log (a game that was only opened).
const MIN_S: f64 = 60.0;
const SUMMARY_EVERY_S: f64 = 60.0;
/// A longer gap between frames is a pause (headset off, SteamVR busy),
/// not a slow frame.
const PAUSE_MS: f32 = 1000.0;
/// The newest frames aren't finished yet: they're taken next time.
const UNFINISHED: u32 = 2;
/// Points in a summary's frame rate graph.
const GRAPH: usize = 240;

/// Where the logs live.
pub fn dir() -> PathBuf {
    crate::Config::default_path().with_file_name("performance")
}

/// What the PC was doing (missing parts stay empty).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Load {
    pub cpu_pct: Option<f32>,
    pub core_pct: Option<f32>,
    pub gpu_pct: Option<f32>,
    pub vram: Option<u64>,
    pub gpu_temp: Option<f32>,
}

/// One game's session.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Summary {
    pub game: String,
    /// When it started, Unix seconds.
    pub start: u64,
    /// Time the game was showing frames, seconds.
    pub secs: f64,
    pub hz: f32,
    pub frames: u64,
    pub fps: f32,
    /// The frame rate of the slowest 1% of frames (the 99th percentile
    /// frame time, as a rate).
    pub fps_low: f32,
    /// Frame times, ms: typical (median) and the 99th percentile.
    pub cpu_ms: [f32; 2],
    pub gpu_ms: [f32; 2],
    pub presents: u64,
    pub dropped: u64,
    pub reprojected: u64,
    /// Averages while playing, and the most VRAM / the hottest GPU.
    pub core_pct: Option<f32>,
    pub gpu_pct: Option<f32>,
    pub vram_max: Option<u64>,
    pub gpu_temp_max: Option<f32>,
    /// Frame rate over time, evenly spaced.
    pub graph: Vec<f32>,
    /// File name without extension (from the disk, not in the file).
    #[serde(skip)]
    pub file: String,
}

impl Summary {
    pub fn reprojected_pct(&self) -> f32 {
        100.0 * self.reprojected as f32 / self.presents.max(1) as f32
    }

    /// What held the game below the refresh rate: "GPU", "CPU" or
    /// nothing.
    pub fn held_back_by(&self) -> Option<&'static str> {
        if self.hz <= 1.0 || self.fps >= self.hz * 0.95 {
            return None;
        }
        Some(if self.gpu_ms[0] >= self.cpu_ms[0] { "GPU" } else { "CPU" })
    }
}

/// Frame times in 0.1 ms steps up to 200 ms: percentiles in fixed memory.
struct Hist {
    buckets: Vec<u32>,
    n: u64,
}

impl Hist {
    fn new() -> Self {
        Hist { buckets: vec![0; 2001], n: 0 }
    }

    fn add(&mut self, ms: f32) {
        let i = ((ms.max(0.0) * 10.0) as usize).min(self.buckets.len() - 1);
        self.buckets[i] += 1;
        self.n += 1;
    }

    /// The time `p` (0..1) of the frames stay under, ms.
    fn at(&self, p: f64) -> f32 {
        let want = (self.n as f64 * p).ceil().max(1.0) as u64;
        let mut seen = 0u64;
        for (i, c) in self.buckets.iter().enumerate() {
            seen += u64::from(*c);
            if seen >= want {
                return (i as f32 + 0.5) / 10.0;
            }
        }
        0.0
    }
}

/// Running average of a value that isn't always there.
#[derive(Default)]
struct Mean(f64, u32);

impl Mean {
    fn add(&mut self, v: Option<f32>) {
        if let Some(v) = v {
            self.0 += f64::from(v);
            self.1 += 1;
        }
    }

    fn get(&self) -> Option<f32> {
        (self.1 > 0).then(|| (self.0 / f64::from(self.1)) as f32)
    }
}

/// The row being collected.
#[derive(Default)]
struct Second {
    n: u32,
    ms: f32,
    ms_max: f32,
    cpu: f32,
    cpu_max: f32,
    gpu: f32,
    gpu_max: f32,
}

struct Game {
    name: String,
    file: String,
    start: u64,
    began: f64,
    last_index: Option<u32>,
    last_row: f64,
    last_summary: f64,
    hz: f32,
    secs: f64,
    n: u64,
    interval: Hist,
    cpu: Hist,
    gpu: Hist,
    stats: FrameStats,
    row_stats: (u64, u64),
    row: Second,
    per_second: Vec<f32>,
    core_pct: Mean,
    gpu_pct: Mean,
    vram_max: Option<u64>,
    temp_max: Option<f32>,
}

impl Game {
    fn new(name: String, file: String, start: u64, now: f64) -> Self {
        Game {
            name,
            file,
            start,
            began: now,
            last_index: None,
            last_row: now,
            last_summary: now,
            hz: 0.0,
            secs: 0.0,
            n: 0,
            interval: Hist::new(),
            cpu: Hist::new(),
            gpu: Hist::new(),
            stats: FrameStats::default(),
            row_stats: (0, 0),
            row: Second::default(),
            per_second: Vec::new(),
            core_pct: Mean::default(),
            gpu_pct: Mean::default(),
            vram_max: None,
            temp_max: None,
        }
    }

    /// Take the frames that are new since last time.
    fn frames(&mut self, frames: &[(u32, Frame)]) {
        let Some(newest) = frames.iter().map(|f| f.0).max() else { return };
        // SteamVR started counting over.
        if self.last_index.is_some_and(|l| newest < l) {
            self.last_index = None;
        }
        let done = newest.saturating_sub(UNFINISHED);
        // The first call only sets the mark: those frames are from before.
        let Some(last) = self.last_index.replace(done.max(self.last_index.unwrap_or(0))) else { return };
        for (_, f) in frames.iter().filter(|(i, _)| *i > last && *i <= done) {
            let ms = f.interval_ms;
            if !ms.is_finite() || ms <= 0.0 || ms > PAUSE_MS {
                continue;
            }
            let (cpu, gpu) = (f.cpu_ms.max(0.0), f.gpu_ms.max(0.0));
            self.n += 1;
            self.secs += f64::from(ms) / 1000.0;
            self.interval.add(ms);
            self.cpu.add(cpu);
            self.gpu.add(gpu);
            let r = &mut self.row;
            r.n += 1;
            r.ms += ms;
            r.ms_max = r.ms_max.max(ms);
            r.cpu += cpu;
            r.cpu_max = r.cpu_max.max(cpu);
            r.gpu += gpu;
            r.gpu_max = r.gpu_max.max(gpu);
        }
    }

    /// The finished row as a CSV line; nothing when no frames came.
    fn take_row(&mut self, now: f64, l: &Load) -> Option<String> {
        self.last_row = now;
        let r = std::mem::take(&mut self.row);
        let was = std::mem::replace(&mut self.row_stats, (self.stats.dropped, self.stats.reprojected));
        if r.n == 0 {
            return None;
        }
        let n = r.n as f32;
        let fps = 1000.0 * n / r.ms;
        self.per_second.push(fps);
        self.core_pct.add(l.core_pct);
        self.gpu_pct.add(l.gpu_pct);
        self.vram_max = self.vram_max.max(l.vram);
        if let Some(t) = l.gpu_temp {
            self.temp_max = Some(self.temp_max.map_or(t, |m| m.max(t)));
        }
        let o = |v: Option<f32>| v.map(|v| format!("{v:.0}")).unwrap_or_default();
        Some(format!(
            "{:.0},{fps:.1},{:.1},{:.1},{:.1},{:.1},{:.1},{:.1},{},{},{},{},{},{},{}\n",
            now - self.began,
            r.ms / n,
            r.ms_max,
            r.cpu / n,
            r.cpu_max,
            r.gpu / n,
            r.gpu_max,
            self.stats.dropped - was.0,
            self.stats.reprojected - was.1,
            o(l.cpu_pct),
            o(l.core_pct),
            o(l.gpu_pct),
            l.vram.map(|v| (v >> 20).to_string()).unwrap_or_default(),
            o(l.gpu_temp),
        ))
    }

    fn summary(&self) -> Summary {
        Summary {
            game: self.name.clone(),
            start: self.start,
            secs: self.secs,
            hz: self.hz,
            frames: self.n,
            fps: if self.secs > 0.0 { (self.n as f64 / self.secs) as f32 } else { 0.0 },
            fps_low: 1000.0 / self.interval.at(0.99).max(0.1),
            cpu_ms: [self.cpu.at(0.5), self.cpu.at(0.99)],
            gpu_ms: [self.gpu.at(0.5), self.gpu.at(0.99)],
            presents: self.stats.presents,
            dropped: self.stats.dropped,
            reprojected: self.stats.reprojected,
            core_pct: self.core_pct.get(),
            gpu_pct: self.gpu_pct.get(),
            vram_max: self.vram_max,
            gpu_temp_max: self.temp_max,
            graph: thin(&self.per_second, GRAPH),
            file: self.file.clone(),
        }
    }
}

/// At most `n` points, each the average of its stretch.
fn thin(v: &[f32], n: usize) -> Vec<f32> {
    let step = v.len().div_ceil(n).max(1);
    v.chunks(step).map(|c| (c.iter().sum::<f32>() / c.len() as f32 * 10.0).round() / 10.0).collect()
}

const CSV_HEAD: &str = "seconds,fps,frame_ms,frame_ms_max,cpu_ms,cpu_ms_max,gpu_ms,gpu_ms_max,dropped,reprojected,cpu_percent,busiest_core_percent,gpu_percent,vram_mb,gpu_celsius\n";

enum Msg {
    Start(PathBuf),
    Line(String),
    /// Write the summary; the CSV is flushed with it.
    Summary(PathBuf, String),
    /// Too short: take the CSV away again.
    Discard(PathBuf),
}

fn write_files(dir: PathBuf, rx: Receiver<Msg>) {
    use std::io::Write;
    if let Err(e) = std::fs::create_dir_all(&dir) {
        tracing::warn!("performance log: {}: {e}", dir.display());
    }
    let mut csv: Option<std::io::BufWriter<std::fs::File>> = None;
    for m in rx {
        let r = match m {
            Msg::Start(p) => std::fs::File::create(p).and_then(|f| csv.insert(std::io::BufWriter::new(f)).write_all(CSV_HEAD.as_bytes())),
            Msg::Line(l) => csv.as_mut().map_or(Ok(()), |w| w.write_all(l.as_bytes())),
            Msg::Summary(p, s) => {
                let flushed = csv.as_mut().map_or(Ok(()), |w| w.flush());
                let tmp = p.with_extension("tmp");
                flushed.and_then(|()| std::fs::write(&tmp, s)).and_then(|()| std::fs::rename(&tmp, &p))
            }
            Msg::Discard(p) => {
                csv = None; // closed first: Windows won't delete an open file
                std::fs::remove_file(p)
            }
        };
        if let Err(e) = r {
            tracing::warn!("performance log: {e}");
        }
    }
}

/// Feeds on the VR loop's twice-a-second frame timings.
pub struct Recorder {
    dir: PathBuf,
    /// Unix seconds → local date and time for file names.
    stamp: fn(u64) -> String,
    out: Option<(Sender<Msg>, std::thread::JoinHandle<()>)>,
    pid: u32,
    /// `None` while the running app isn't recorded (SteamVR's own rooms).
    game: Option<Game>,
}

/// What the VR loop knows at this moment.
pub struct Now<'a> {
    /// Seconds, monotonic.
    pub time: f64,
    pub unix: u64,
    pub hz: f32,
    pub counters: Cumulative,
    /// (SteamVR's frame counter, frame).
    pub frames: &'a [(u32, Frame)],
    pub load: Load,
}

impl Recorder {
    pub fn new(dir: PathBuf, stamp: fn(u64) -> String) -> Self {
        Recorder { dir, stamp, out: None, pid: 0, game: None }
    }

    /// The game being recorded.
    pub fn recording(&self) -> Option<&str> {
        self.game.as_ref().map(|g| g.name.as_str())
    }

    fn send(&mut self, m: Msg) {
        if self.out.is_none() {
            let (tx, rx) = channel();
            let dir = self.dir.clone();
            match std::thread::Builder::new().name("rsoverlay-perflog".into()).spawn(move || write_files(dir, rx)) {
                Ok(t) => self.out = Some((tx, t)),
                Err(e) => return tracing::warn!("performance log thread: {e}"),
            }
        }
        if let Some((tx, _)) = &self.out {
            let _ = tx.send(m);
        }
    }

    /// `name` is asked once per game; `None` = don't record this app.
    /// True when a session was finished (the history changed).
    pub fn tick(&mut self, n: &Now, name: impl FnOnce(u32) -> Option<String>) -> bool {
        let mut ended = false;
        let pid = n.counters.pid;
        if pid != self.pid {
            ended = self.stop();
            self.pid = pid;
            if let Some(name) = (pid != 0).then(|| name(pid)).flatten() {
                let file = format!("{} {}", (self.stamp)(n.unix), safe_name(&name));
                self.send(Msg::Start(self.dir.join(format!("{file}.csv"))));
                tracing::info!("performance log: recording {name}");
                self.game = Some(Game::new(name, file, n.unix, n.time));
            }
        }
        let Some(g) = self.game.as_mut() else { return ended };
        g.hz = n.hz;
        g.stats.update(n.counters);
        g.frames(n.frames);
        let row = if n.time - g.last_row >= 1.0 { g.take_row(n.time, &n.load) } else { None };
        let mut summary = None;
        if n.time - g.last_summary >= SUMMARY_EVERY_S && g.secs >= MIN_S {
            g.last_summary = n.time;
            summary = Some(g.summary());
        }
        if let Some(r) = row {
            self.send(Msg::Line(r));
        }
        if let Some(s) = summary {
            self.write_summary(&s);
        }
        ended
    }

    fn write_summary(&mut self, s: &Summary) {
        match serde_json::to_string(s) {
            Ok(j) => self.send(Msg::Summary(self.dir.join(format!("{}.json", s.file)), j)),
            Err(e) => tracing::warn!("performance log: {e}"),
        }
    }

    /// Finish the running session and wait until it's on disk. True when
    /// there was one.
    pub fn stop(&mut self) -> bool {
        self.pid = 0;
        let Some(g) = self.game.take() else { return false };
        if g.secs >= MIN_S {
            self.write_summary(&g.summary());
        } else {
            self.send(Msg::Discard(self.dir.join(format!("{}.csv", g.file))));
        }
        // Closing the channel ends the worker after its last message.
        if let Some((tx, t)) = self.out.take() {
            drop(tx);
            let _ = t.join();
        }
        true
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.stop();
    }
}

/// A game's name as part of a file name, on every system.
fn safe_name(s: &str) -> String {
    let s: String = s.chars().map(|c| if c.is_control() || "\\/:*?\"<>|".contains(c) { ' ' } else { c }).take(60).collect();
    let s = s.trim().trim_end_matches('.').trim_end();
    if s.is_empty() {
        "game".into()
    } else {
        s.into()
    }
}

/// Every recorded session, newest first.
pub fn load(dir: &Path) -> Vec<Summary> {
    let mut all: Vec<Summary> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .filter_map(|e| {
            let mut s: Summary = serde_json::from_str(&std::fs::read_to_string(e.path()).ok()?).ok()?;
            s.file = e.path().file_stem()?.to_str()?.to_string();
            Some(s)
        })
        .collect();
    all.sort_by_key(|s| std::cmp::Reverse(s.start));
    all
}

/// Delete one session's files.
pub fn delete(dir: &Path, file: &str) {
    for ext in ["json", "csv"] {
        let _ = std::fs::remove_file(dir.join(format!("{file}.{ext}")));
    }
}

/// [`load`], with everything past the newest [`KEEP`] deleted.
pub fn load_and_prune(dir: &Path) -> Vec<Summary> {
    let mut all = load(dir);
    for s in all.drain(KEEP.min(all.len())..) {
        delete(dir, &s.file);
    }
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(n: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rso-perflog-{n}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    /// Play `secs` seconds at `fps` on a 90 Hz headset, two in every
    /// hundred frames taking 50 ms.
    fn play(r: &mut Recorder, pid: u32, from: f64, secs: u32, fps: f32) {
        let per_tick = (fps / 2.0) as u32;
        for t in 0..secs * 2 {
            let newest = 1000 + (t + 1) * per_tick;
            let frames: Vec<(u32, Frame)> = (newest - 127..=newest)
                .map(|i| {
                    let ms = if i % 100 < 2 { 50.0 } else { 1000.0 / fps };
                    (i, Frame { interval_ms: ms, gpu_ms: 14.0, cpu_ms: 6.0, presents: 1, dropped: 0 })
                })
                .collect();
            let time = from + f64::from(t) * 0.5;
            let n = Now {
                time,
                unix: 1_000_000 + time as u64,
                hz: 90.0,
                counters: Cumulative { pid, presents: 45 * t, dropped: t, reprojected: 9 * t },
                frames: &frames,
                load: Load { gpu_pct: Some(90.0), gpu_temp: Some(60.0 + (t % 5) as f32), vram: Some(8 << 30), ..Default::default() },
            };
            r.tick(&n, |p| (p != 99).then(|| format!("Game: {p}")));
        }
    }

    #[test]
    fn a_session_is_recorded_and_summed_up() {
        let d = tmp("one");
        let mut r = Recorder::new(d.clone(), |u| format!("at {u}"));
        play(&mut r, 7, 0.0, 120, 45.0);
        assert_eq!(r.recording(), Some("Game: 7"));
        assert!(r.stop() && r.recording().is_none());
        let all = load(&d);
        assert_eq!(all.len(), 1);
        let s = &all[0];
        assert_eq!((s.game.as_str(), s.file.as_str()), ("Game: 7", "at 1000000 Game  7"));
        // 22 new frames a tick: none twice, none missed, 2% of them slow.
        assert_eq!(s.frames, 239 * 22);
        assert!((43.0..45.0).contains(&s.fps), "{}", s.fps);
        assert!((s.fps_low - 20.0).abs() < 0.1, "{}", s.fps_low);
        assert!((s.gpu_ms[0] - 14.0).abs() < 0.11 && (s.cpu_ms[1] - 6.0).abs() < 0.11);
        assert!((s.reprojected_pct() - 20.0).abs() < 0.1);
        assert_eq!((s.gpu_temp_max, s.vram_max, s.core_pct), (Some(64.0), Some(8 << 30), None));
        assert_eq!(s.held_back_by(), Some("GPU"));
        assert!(!s.graph.is_empty() && s.graph.len() <= GRAPH);
        let csv = std::fs::read_to_string(d.join("at 1000000 Game  7.csv")).unwrap();
        let cols = CSV_HEAD.split(',').count();
        assert!(csv.lines().count() > 100 && csv.lines().all(|l| l.split(',').count() == cols));
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn games_are_kept_apart_and_short_or_unwanted_ones_dropped() {
        let d = tmp("more");
        let mut r = Recorder::new(d.clone(), |u| u.to_string());
        play(&mut r, 1, 0.0, 90, 90.0);
        play(&mut r, 2, 100.0, 10, 90.0); // too short
        play(&mut r, 99, 120.0, 90, 90.0); // SteamVR's own room
        assert_eq!(r.recording(), None);
        play(&mut r, 3, 300.0, 90, 90.0);
        drop(r);
        let all = load(&d);
        assert_eq!(all.iter().map(|s| s.game.as_str()).collect::<Vec<_>>(), ["Game: 3", "Game: 1"]);
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), 4, "two games, two files each");
        delete(&d, &all[0].file);
        assert_eq!(load(&d).len(), 1);
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn the_oldest_sessions_go() {
        let d = tmp("prune");
        std::fs::create_dir_all(&d).unwrap();
        for i in 0..KEEP as u64 + 5 {
            let s = Summary { start: i, ..Default::default() };
            std::fs::write(d.join(format!("{i}.json")), serde_json::to_string(&s).unwrap()).unwrap();
        }
        assert_eq!(load_and_prune(&d).last().unwrap().start, 5);
        assert_eq!(load(&d).len(), KEEP);
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn pauses_are_not_slow_frames() {
        let mut g = Game::new("g".into(), "g".into(), 0, 0.0);
        let f = |ms| Frame { interval_ms: ms, ..Default::default() };
        g.frames(&[(5, f(11.0))]);
        g.frames(&[(6, f(60_000.0)), (7, f(11.0)), (8, f(11.0)), (9, f(11.0)), (10, f(11.0))]);
        assert_eq!(g.n, 2);
        assert!(g.secs < 0.03);
    }

    #[test]
    fn names_make_valid_files() {
        assert_eq!(safe_name("A: B/C?"), "A  B C");
        assert_eq!(safe_name("..."), "game");
        assert_eq!(safe_name("ゲーム"), "ゲーム");
    }
}
