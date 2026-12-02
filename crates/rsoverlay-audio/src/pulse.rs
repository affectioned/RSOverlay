//! PulseAudio / PipeWire (pipewire-pulse) backend, through the `pactl`
//! tool: master volume, per-app volume, device lists and the default mic
//! on Linux.
//!
//! This file is the pure half: parsing `pactl -f json list ...` output,
//! grouping streams into per-app rows, building volume arguments and
//! pacing re-reads. It compiles (and is tested) everywhere; the part that
//! runs `pactl` is [`sys`], Linux / non-Windows only.

use crate::{dedupe, AppSession, Level};
use serde_json::Value;
use std::collections::HashMap;
use std::time::{Duration, Instant};

/// PulseAudio's 100 % volume.
const NORM: f32 = 65536.0;

/// A sink (output) or source (input) as `pactl` lists it.
#[derive(Clone, Debug, PartialEq)]
pub struct PulseDevice {
    /// The name `pactl set-default-sink` / `set-source-mute` take.
    pub name: String,
    /// Human name ("Speaker", "Headset Mic").
    pub description: String,
    pub level: Level,
    /// A source that records a sink's output ("Monitor of ..."), not a mic.
    pub monitor: bool,
}

/// One playback stream (a `sink-input`).
#[derive(Clone, Debug, PartialEq)]
pub struct Stream {
    pub index: u32,
    pub app: String,
    pub pid: Option<u32>,
    pub level: Level,
}

fn volume_of(v: &Value) -> f32 {
    // pactl prints one entry per channel; the loudest is what a slider shows.
    let Some(map) = v.as_object() else { return 0.0 };
    let max = map.values().filter_map(|c| c.get("value").and_then(Value::as_f64)).fold(0.0_f64, f64::max);
    (max as f32 / NORM).clamp(0.0, 1.0)
}

fn level_of(item: &Value) -> Level {
    Level { volume: item.get("volume").map(volume_of).unwrap_or(0.0), muted: item.get("mute").and_then(Value::as_bool).unwrap_or(false) }
}

fn str_of<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str).filter(|s| !s.is_empty())
}

fn items(json: &str) -> Vec<Value> {
    match serde_json::from_str::<Value>(json) {
        Ok(Value::Array(a)) => a,
        _ => Vec::new(),
    }
}

/// `pactl -f json list sinks` / `list sources`.
pub fn parse_devices(json: &str) -> Vec<PulseDevice> {
    items(json)
        .iter()
        .filter_map(|d| {
            let name = str_of(d, "name")?.to_string();
            let description = str_of(d, "description")
                .or_else(|| d.get("properties").and_then(|p| str_of(p, "device.description")))
                .unwrap_or(&name)
                .to_string();
            let monitor = d.get("monitor_of_sink").is_some_and(|m| !m.is_null()) || name.ends_with(".monitor");
            Some(PulseDevice { name, description, level: level_of(d), monitor })
        })
        .collect()
}

/// `pactl -f json list sink-inputs`.
pub fn parse_streams(json: &str) -> Vec<Stream> {
    items(json)
        .iter()
        .filter_map(|s| {
            let index = u32::try_from(s.get("index")?.as_u64()?).ok()?;
            let props = s.get("properties");
            let prop = |k: &str| props.and_then(|p| str_of(p, k));
            let pid = prop("application.process.id").and_then(|p| p.trim().parse::<u32>().ok());
            // Some apps only set the binary or the stream's media name.
            let app = prop("application.name")
                .or_else(|| prop("application.process.binary"))
                .or_else(|| prop("media.name"))
                .unwrap_or("Unknown")
                .to_string();
            Some(Stream { index, app, pid, level: level_of(s) })
        })
        .collect()
}

/// Stable, non-zero row id for an app: pids can repeat across sandboxes
/// and not every stream has one, so hash name + pid (high bit set, which
/// no Linux pid reaches). FNV-1a.
pub fn app_id(name: &str, pid: Option<u32>) -> u32 {
    let mut h: u32 = 0x811C_9DC5;
    for b in name.bytes().chain(pid.unwrap_or(0).to_le_bytes()) {
        h ^= u32::from(b);
        h = h.wrapping_mul(0x0100_0193);
    }
    h | 0x8000_0000
}

/// One row per app (streams of one process, like a browser's tabs, are
/// one row; its level is the first stream's) with the `sink-input`
/// indices a change has to reach.
pub fn group_streams(streams: &[Stream]) -> (Vec<AppSession>, HashMap<u32, Vec<u32>>) {
    let mut rows: Vec<AppSession> = Vec::new();
    let mut indices: HashMap<u32, Vec<u32>> = HashMap::new();
    for s in streams {
        let id = app_id(&s.app, s.pid);
        let list = indices.entry(id).or_default();
        if list.is_empty() {
            rows.push(AppSession { pid: id, name: s.app.clone(), level: s.level });
        }
        list.push(s.index);
    }
    (dedupe(rows), indices)
}

/// `0.634` -> `63%` for `pactl set-*-volume`.
pub fn percent_arg(v: f32) -> String {
    format!("{}%", (v.clamp(0.0, 1.0) * 100.0).round() as u32)
}

/// Is this `pactl subscribe` line one that changes what we show? Streams,
/// devices and the defaults are; clients, modules and recording streams
/// are not.
pub fn event_relevant(line: &str) -> bool {
    let Some(rest) = line.strip_prefix("Event ") else { return false };
    let Some((_, target)) = rest.split_once(" on ") else { return false };
    let kind = target.split_whitespace().next().unwrap_or("");
    matches!(kind, "sink" | "source" | "sink-input" | "server")
}

/// When the worker should re-read: when `pactl subscribe` reported a
/// change (at most every [`Pacer::MIN_GAP`]), after a command, and at a
/// slow fallback pace (faster while no event stream is running).
#[derive(Debug, Default)]
pub struct Pacer {
    last_gen: u64,
    last_read: Option<Instant>,
}

impl Pacer {
    pub const MIN_GAP: Duration = Duration::from_millis(150);
    /// Safety net while events arrive.
    pub const SLOW: Duration = Duration::from_secs(3);
    /// Poll rate without an event stream.
    pub const POLL: Duration = Duration::from_secs(1);

    pub fn due(&mut self, now: Instant, generation: u64, events_alive: bool, force: bool) -> bool {
        let since = self.last_read.map(|t| now.saturating_duration_since(t));
        let due = match since {
            None => true,
            Some(_) if force => true,
            Some(s) if generation != self.last_gen => s >= Self::MIN_GAP,
            Some(s) => s >= if events_alive { Self::SLOW } else { Self::POLL },
        };
        if due {
            self.last_gen = generation;
            self.last_read = Some(now);
        }
        due
    }
}

#[cfg(not(windows))]
pub use sys::*;

/// Running `pactl`.
#[cfg(not(windows))]
mod sys {
    use super::{event_relevant, parse_devices, parse_streams, PulseDevice, Stream};
    use std::io::{BufRead, BufReader};
    use std::process::{Command, Stdio};
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::{Arc, OnceLock};
    use std::time::{Duration, Instant};

    fn pactl() -> Command {
        let mut c = Command::new("pactl");
        // Parsing never depends on translated text.
        c.env("LC_ALL", "C").stdin(Stdio::null()).stderr(Stdio::null());
        c
    }

    /// Is `pactl` installed? (Checked once.)
    pub fn available() -> bool {
        static OK: OnceLock<bool> = OnceLock::new();
        *OK.get_or_init(|| pactl().arg("--version").stdout(Stdio::null()).status().is_ok_and(|s| s.success()))
    }

    /// stdout of `pactl <args>`, `None` when it can't run or fails (no
    /// sound server).
    pub fn run(args: &[&str]) -> Option<String> {
        let out = pactl().args(args).stdout(Stdio::piped()).output().ok()?;
        out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
    }

    /// Run a command that prints nothing; the error is its exit status.
    pub fn act(args: &[&str]) -> Result<(), String> {
        match pactl().args(args).stdout(Stdio::null()).stderr(Stdio::piped()).output() {
            Ok(o) if o.status.success() => Ok(()),
            Ok(o) => Err(String::from_utf8_lossy(&o.stderr).trim().to_string()),
            Err(e) => Err(e.to_string()),
        }
    }

    pub fn sinks() -> Option<Vec<PulseDevice>> {
        run(&["-f", "json", "list", "sinks"]).map(|j| parse_devices(&j))
    }

    pub fn sources() -> Option<Vec<PulseDevice>> {
        run(&["-f", "json", "list", "sources"]).map(|j| parse_devices(&j))
    }

    pub fn streams() -> Option<Vec<Stream>> {
        run(&["-f", "json", "list", "sink-inputs"]).map(|j| parse_streams(&j))
    }

    pub fn default_sink() -> Option<String> {
        run(&["get-default-sink"]).map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
    }

    pub fn default_source() -> Option<String> {
        run(&["get-default-source"]).map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
    }

    /// Change notifications from one shared `pactl subscribe`, so the
    /// workers re-read when something changed instead of on a short timer.
    pub struct Hub {
        generation: AtomicU64,
        alive: AtomicBool,
    }

    impl Hub {
        /// Bumped by every relevant event.
        pub fn generation(&self) -> u64 {
            self.generation.load(Ordering::Relaxed)
        }

        /// The event stream is running (otherwise callers poll).
        pub fn alive(&self) -> bool {
            self.alive.load(Ordering::Relaxed)
        }
    }

    /// The shared hub (the `pactl subscribe` thread starts on first use).
    pub fn hub() -> Arc<Hub> {
        static HUB: OnceLock<Arc<Hub>> = OnceLock::new();
        HUB.get_or_init(|| {
            let hub = Arc::new(Hub { generation: AtomicU64::new(0), alive: AtomicBool::new(false) });
            let h = hub.clone();
            if let Err(e) = std::thread::Builder::new().name("rsoverlay-pulse-events".into()).spawn(move || subscribe_loop(&h)) {
                tracing::warn!("audio: event thread failed to start: {e}");
            }
            hub
        })
        .clone()
    }

    fn subscribe_loop(hub: &Hub) {
        let mut quick_failures = 0u32;
        while quick_failures < 5 {
            let started = Instant::now();
            let mut cmd = pactl();
            cmd.arg("subscribe").stdout(Stdio::piped());
            #[cfg(target_os = "linux")]
            {
                use std::os::unix::process::CommandExt;
                // SAFETY: only async-signal-safe prctl between fork and exec.
                // The child dies with RSOverlay instead of lingering.
                unsafe {
                    cmd.pre_exec(|| {
                        libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
                        Ok(())
                    });
                }
            }
            match cmd.spawn() {
                Ok(mut child) => {
                    if let Some(out) = child.stdout.take() {
                        hub.alive.store(true, Ordering::Relaxed);
                        for line in BufReader::new(out).lines().map_while(Result::ok) {
                            if event_relevant(&line) {
                                hub.generation.fetch_add(1, Ordering::Relaxed);
                            }
                        }
                    }
                    hub.alive.store(false, Ordering::Relaxed);
                    let _ = child.wait();
                }
                Err(e) => {
                    tracing::warn!("audio: pactl subscribe: {e}");
                    hub.alive.store(false, Ordering::Relaxed);
                }
            }
            if started.elapsed() > Duration::from_secs(30) {
                quick_failures = 0;
            } else {
                quick_failures += 1;
            }
            // The sound server restarted or went away: look again shortly.
            hub.generation.fetch_add(1, Ordering::Relaxed);
            std::thread::sleep(Duration::from_secs(2));
        }
        tracing::warn!("audio: pactl subscribe keeps ending; polling instead");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SINKS: &str = r#"[
      {"index": 54, "state": "RUNNING",
       "name": "alsa_loopback_device.stereo.alsa_output.platform-sound.HiFi__Speaker__sink",
       "description": "Speaker", "mute": false,
       "volume": {"front-left": {"value": 39321, "value_percent": "60%", "db": "-13.30 dB"},
                  "front-right": {"value": 45874, "value_percent": "70%", "db": "-9.30 dB"}},
       "monitor_source": "x.monitor", "properties": {"device.description": "Speaker"}},
      {"index": 55, "name": "bt", "description": "Headphones", "mute": true,
       "volume": {"mono": {"value": 65536, "value_percent": "100%"}}}
    ]"#;

    const SOURCES: &str = r#"[
      {"index": 1, "name": "alsa_loopback_device.stereo.alsa_output.platform-sound.HiFi__Speaker__sink.monitor",
       "description": "Monitor of Speaker", "mute": false, "monitor_of_sink": 54,
       "volume": {"front-left": {"value": 65536}}},
      {"index": 2, "name": "alsa_loopback_device.alsa_input.platform-sound.HiFi__Mic__source",
       "description": "Headset Mic", "mute": true, "monitor_of_sink": null,
       "volume": {"mono": {"value": 32768, "value_percent": "50%"}}},
      {"index": 3, "name": "other.monitor", "mute": false}
    ]"#;

    const INPUTS: &str = r#"[
      {"index": 120, "mute": false, "corked": false,
       "volume": {"front-left": {"value": 65536}, "front-right": {"value": 65536}},
       "properties": {"application.name": "Firefox", "application.process.id": "4242",
                      "application.process.binary": "firefox", "media.name": "AudioStream"}},
      {"index": 121, "mute": true,
       "volume": {"front-left": {"value": 13107}},
       "properties": {"application.name": "Firefox", "application.process.id": "4242"}},
      {"index": 130, "mute": false, "volume": {"front-left": {"value": 32768}},
       "properties": {"application.process.binary": "spotify", "application.process.id": "99"}},
      {"index": 131, "mute": false, "volume": {"front-left": {"value": 6554}},
       "properties": {"media.name": "Playback"}},
      {"index": 132, "mute": false, "volume": {"front-left": {"value": 6554}}}
    ]"#;

    #[test]
    fn sinks_have_names_levels_and_mute() {
        let s = parse_devices(SINKS);
        assert_eq!(s.len(), 2);
        assert_eq!(s[0].name, "alsa_loopback_device.stereo.alsa_output.platform-sound.HiFi__Speaker__sink");
        assert_eq!(s[0].description, "Speaker");
        // The loudest channel.
        assert!((s[0].level.volume - 0.7).abs() < 0.001, "{}", s[0].level.volume);
        assert!(!s[0].level.muted && !s[0].monitor);
        assert!(s[1].level.muted);
        assert_eq!(s[1].level.volume, 1.0);
    }

    #[test]
    fn monitors_are_marked() {
        let s = parse_devices(SOURCES);
        let mics: Vec<&str> = s.iter().filter(|d| !d.monitor).map(|d| d.description.as_str()).collect();
        assert_eq!(mics, ["Headset Mic"]);
        assert!(s[0].monitor && s[2].monitor, "by monitor_of_sink and by the .monitor suffix");
        assert!(s[1].level.muted && (s[1].level.volume - 0.5).abs() < 0.001);
        // No description: the name stands in; no volume: silent, not a crash.
        assert_eq!(s[2].description, "other.monitor");
        assert_eq!(s[2].level.volume, 0.0);
    }

    #[test]
    fn over_amplified_volume_is_capped_for_the_slider() {
        let j = r#"[{"name":"s","mute":false,"volume":{"mono":{"value":98304}}}]"#;
        assert_eq!(parse_devices(j)[0].level.volume, 1.0);
    }

    #[test]
    fn garbage_is_an_empty_list() {
        assert!(parse_devices("").is_empty());
        assert!(parse_devices("not json").is_empty());
        assert!(parse_devices("{}").is_empty());
        assert!(parse_streams("[{\"no_index\": 1}]").is_empty());
    }

    #[test]
    fn stream_app_names_come_from_the_properties() {
        let s = parse_streams(INPUTS);
        assert_eq!(s.len(), 5);
        assert_eq!((s[0].app.as_str(), s[0].pid), ("Firefox", Some(4242)));
        // Binary when there's no application name, then media name.
        assert_eq!(s[2].app, "spotify");
        assert_eq!(s[3].app, "Playback");
        assert_eq!((s[4].app.as_str(), s[4].pid), ("Unknown", None));
        assert!(s[1].level.muted);
        assert!((s[2].level.volume - 0.5).abs() < 0.001);
    }

    #[test]
    fn streams_of_one_process_are_one_row() {
        let (rows, idx) = group_streams(&parse_streams(INPUTS));
        assert_eq!(rows.len(), 4, "two Firefox streams, one row");
        let ff = rows.iter().find(|r| r.name == "Firefox").unwrap();
        assert_eq!(idx[&ff.pid], vec![120, 121]);
        // The first stream's level shows.
        assert_eq!(ff.level, Level { volume: 1.0, muted: false });
        // Sorted by name, ids never 0 (that's "system sounds") and distinct.
        assert!(rows.iter().all(|r| r.pid != 0));
        let mut ids: Vec<u32> = rows.iter().map(|r| r.pid).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), 4);
    }

    #[test]
    fn two_processes_with_one_name_are_numbered() {
        let j = r#"[
          {"index": 1, "volume": {}, "properties": {"application.name": "Discord", "application.process.id": "10"}},
          {"index": 2, "volume": {}, "properties": {"application.name": "Discord", "application.process.id": "11"}}]"#;
        let (rows, idx) = group_streams(&parse_streams(j));
        let names: Vec<&str> = rows.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["Discord", "Discord 2"]);
        assert_eq!(idx.len(), 2);
    }

    #[test]
    fn app_ids_are_stable() {
        assert_eq!(app_id("Firefox", Some(1)), app_id("Firefox", Some(1)));
        assert_ne!(app_id("Firefox", Some(1)), app_id("Firefox", Some(2)));
        assert_ne!(app_id("Firefox", Some(1)), app_id("Chrome", Some(1)));
        assert_ne!(app_id("", None), 0);
    }

    #[test]
    fn percent_arguments() {
        assert_eq!(percent_arg(0.0), "0%");
        assert_eq!(percent_arg(0.634), "63%");
        assert_eq!(percent_arg(1.0), "100%");
        assert_eq!(percent_arg(7.0), "100%");
        assert_eq!(percent_arg(-1.0), "0%");
    }

    #[test]
    fn only_device_and_stream_events_matter() {
        assert!(event_relevant("Event 'change' on sink #54"));
        assert!(event_relevant("Event 'change' on source #2"));
        assert!(event_relevant("Event 'new' on sink-input #120"));
        assert!(event_relevant("Event 'remove' on sink-input #120"));
        assert!(event_relevant("Event 'change' on server"));
        assert!(!event_relevant("Event 'change' on source-output #5"));
        assert!(!event_relevant("Event 'new' on client #7"));
        assert!(!event_relevant("Event 'change' on card #1"));
        assert!(!event_relevant("garbage"));
    }

    #[test]
    fn pacer_reads_on_change_command_and_slowly_otherwise() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let mut p = Pacer::default();
        assert!(p.due(at(0), 0, true, false), "first read");
        assert!(!p.due(at(500), 0, true, false), "nothing changed");
        assert!(!p.due(at(2900), 0, true, false));
        assert!(p.due(at(3000), 0, true, false), "safety net");
        assert!(!p.due(at(3050), 1, true, false), "an event, but just read");
        assert!(p.due(at(3200), 1, true, false), "event after the gap");
        assert!(p.due(at(3210), 1, true, true), "after our own command");
        assert!(!p.due(at(3900), 1, false, false));
        assert!(p.due(at(4300), 1, false, false), "no event stream: polls each second");
    }
}
