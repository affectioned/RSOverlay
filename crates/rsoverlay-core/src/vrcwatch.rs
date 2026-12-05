//! Heavy-avatar watch: reads VRChat's own output log (nothing is injected
//! into VRChat) and spots avatars that make everyone's PC lag: dozens of
//! particle systems, effects VRChat had to clamp, hidden cameras.
//!
//! VRChat logs, per avatar load: `Switching <player> to avatar <name>`,
//! for a download `Unpacking Avatar (<name> by <author>)`, then the
//! limits it enforced (`Particle system named … breached particle limits`,
//! `Removing camera from …`, `[AvatarPrefab-<name>]==> Removing station
//! over limit`), a `CacheComponents: ParticleSystems N, AudioSources M`
//! count, and finally `Avatar is Ready, Initializing`. [`Watch`] follows
//! that sequence; [`Follower`] tails the newest log file.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// One flagged avatar load.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Alert {
    pub player: String,
    /// `usr_…`, when the player's join was in the log.
    pub user_id: Option<String>,
    pub avatar: String,
    /// The log's own timestamp, "2026.12.05 08:13:24".
    pub when: String,
    pub particle_systems: u32,
    pub audio_sources: u32,
    /// Particle systems VRChat clamped for breaching its limits.
    pub clamped: u32,
    /// Effects or cameras with scrambled names (long runs of `l`/`I`).
    pub hidden_names: u32,
    /// Cameras VRChat removed from the avatar.
    pub cameras: u32,
    /// Seats over VRChat's limit.
    pub stations: u32,
    /// Download size, when VRChat logged one.
    pub mb: Option<u32>,
}

impl Alert {
    /// What made it heavy, most telling first.
    pub fn reasons(&self) -> Vec<String> {
        let mut r = Vec::new();
        if self.particle_systems >= HEAVY_PARTICLES {
            r.push(format!("{} particle systems", self.particle_systems));
        }
        if self.clamped > 0 {
            r.push(format!("{} effects over VRChat's particle limit", self.clamped));
        }
        if self.audio_sources >= HEAVY_AUDIO {
            r.push(format!("{} audio sources", self.audio_sources));
        }
        if self.cameras > 0 {
            r.push(format!("{} cameras removed", self.cameras));
        }
        if self.hidden_names > 0 {
            r.push(format!("{} effects with scrambled names", self.hidden_names));
        }
        if self.stations > 0 {
            r.push(format!("{} seats over the limit", self.stations));
        }
        r
    }

    /// Short line for a toast or a list row.
    pub fn summary(&self) -> String {
        format!("{}: {}", self.avatar, self.reasons().join(", "))
    }

    pub fn report_subject(&self) -> String {
        "Extremely unoptimized avatar causing severe lag for others".to_string()
    }

    /// Ready-to-paste text for VRChat's report form. Neutral on purpose:
    /// most of these are badly optimized, not malicious.
    pub fn report_text(&self) -> String {
        let mut facts = Vec::new();
        if let Some(mb) = self.mb {
            facts.push(format!("- {mb} MB download"));
        }
        if self.particle_systems > 0 || self.audio_sources > 0 {
            facts.push(format!("- {} particle systems and {} audio sources", self.particle_systems, self.audio_sources));
        }
        if self.clamped > 0 {
            facts.push(format!("- {} particle effects breached VRChat's particle limits and had to be limited by the client", self.clamped));
        }
        if self.cameras > 0 {
            facts.push(format!("- {} cameras on the avatar were removed by the client", self.cameras));
        }
        if self.stations > 0 {
            facts.push(format!("- {} stations were removed for being over the limit", self.stations));
        }
        format!(
            "User: {}{}\nAvatar: \"{}\"\nTime: {} (my local time)\n\n\
             It is very badly optimized and made my PC lag heavily as soon as it loaded. \
             I don't think it was intentional.\n\nFrom my VRChat output log at that moment:\n{}\n\n\
             An avatar like this can freeze other players' PCs even when it isn't meant to. \
             Could it be reviewed or limited? I can provide my output log.",
            self.player,
            self.user_id.as_ref().map(|i| format!(" ({i})")).unwrap_or_default(),
            self.avatar,
            self.when,
            facts.join("\n"),
        )
    }
}

/// VRChat's support form, where the saved report goes.
pub const REPORT_FORM: &str = "https://help.vrchat.com/hc/en-us/requests/new";

impl Alert {
    /// The whole saved report: where to file it, then each form field
    /// (Windows line endings, so Notepad shows it right everywhere).
    pub fn report_file(&self) -> String {
        let id = self.user_id.clone().unwrap_or_else(|| self.player.clone());
        let text = self.report_text();
        let body = text.split_once("\n\n").map_or(text.as_str(), |(_, b)| b);
        let lines = [
            format!("VRChat report, to file at {REPORT_FORM}"),
            "Form: Moderation Report / Appeal > I want to file a report > Account Report > My issue is not described above".to_string(),
            String::new(),
            "VRChat Username/ID:".to_string(),
            id,
            format!("(display name: {})", self.player),
            String::new(),
            "Subject:".to_string(),
            self.report_subject(),
            String::new(),
            "Description:".to_string(),
            format!("On {} (my local time) this user switched to their avatar \"{}\". {body}", self.when.replace('.', "-"), self.avatar),
        ];
        lines.join("\n").replace('\n', "\r\n") + "\r\n"
    }

    /// File name: "VRChat report - <player> - 2026-12-05 0813.txt", with
    /// characters Windows forbids replaced.
    pub fn report_name(&self) -> String {
        let safe: String = self.player.chars().map(|c| if r#"<>:"/\|?*"#.contains(c) || c.is_control() { '_' } else { c }).collect();
        let when: String = self.when.replace('.', "-").chars().filter(|c| *c != ':').collect();
        let when = when.get(..15).unwrap_or(&when).to_string();
        format!("VRChat report - {} - {when}.txt", safe.trim())
    }
}

/// Save the report into Documents (or next to the config when there's
/// none) and return its path.
pub fn save_report(a: &Alert) -> anyhow::Result<PathBuf> {
    let docs = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).map(|h| Path::new(&h).join("Documents"));
    let dir = docs.filter(|d| d.is_dir()).unwrap_or_else(|| crate::Config::default_path().with_file_name("reports"));
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(a.report_name());
    std::fs::write(&path, a.report_file())?;
    Ok(path)
}

/// Particle systems on one avatar that alone make it "heavy" (VRChat's
/// own Very Poor rank starts at 16; ordinary heavy avatars stay under 30).
pub const HEAVY_PARTICLES: u32 = 60;
pub const HEAVY_AUDIO: u32 = 40;
/// Clamped effects: one or two happen on normal avatars.
pub const HEAVY_CLAMPED: u32 = 5;

#[derive(Default)]
struct Load {
    player: Option<String>,
    avatar: String,
    when: String,
    mb: Option<u32>,
    a: Alert,
}

/// Follows avatar loads through VRChat's log lines.
#[derive(Default)]
pub struct Watch {
    local: Option<String>,
    ids: HashMap<String, String>,
    /// Avatar name → who last switched to it (a download finishes later).
    wearer: HashMap<String, String>,
    cur: Option<Load>,
    /// Pending download size, for the next `Unpacking`.
    next_mb: Option<u32>,
    alerted: HashSet<(String, String)>,
}

impl Watch {
    /// Feed one log line; an alert when an avatar load just finished
    /// heavy.
    pub fn feed(&mut self, line: &str) -> Option<Alert> {
        let when = line.get(..19).filter(|t| t.as_bytes().get(4) == Some(&b'.')).unwrap_or("").to_string();
        let msg = line.split_once(" -  ").map_or(line, |(_, m)| m).trim_end();
        let msg = msg.strip_prefix("[Behaviour] ").unwrap_or(msg);
        if let Some(rest) = msg.strip_prefix("Initialized PlayerAPI \"") {
            if let Some(name) = rest.strip_suffix("\" is local") {
                self.local = Some(name.to_string());
            }
        } else if let Some(rest) = msg.strip_prefix("OnPlayerJoined ") {
            if let Some((name, id)) = rest.rsplit_once(" (") {
                if let Some(id) = id.strip_suffix(')').filter(|i| i.starts_with("usr_")) {
                    self.ids.insert(name.to_string(), id.to_string());
                }
            }
        } else if let Some(rest) = msg.strip_prefix("Switching ") {
            if let Some((player, avatar)) = rest.split_once(" to avatar ") {
                let done = self.finish();
                self.wearer.insert(avatar.to_string(), player.to_string());
                self.cur = Some(Load { player: Some(player.to_string()), avatar: avatar.to_string(), when, ..Default::default() });
                return done;
            }
        } else if msg.contains("[AssetBundleDownloadManager] Starting download of Avatar @ ") {
            self.next_mb = msg.rsplit_once(" @ ").and_then(|(_, r)| r.split_once(" MB")).and_then(|(n, _)| n.trim().parse().ok());
        } else if let Some(i) = msg.find("Unpacking Avatar (") {
            let inner = msg[i + "Unpacking Avatar (".len()..].trim_end_matches(')');
            let avatar = inner.rsplit_once(" by ").map_or(inner, |(a, _)| a).to_string();
            let done = self.finish();
            let player = self.wearer.get(&avatar).cloned();
            self.cur = Some(Load { player, avatar, when, mb: self.next_mb.take(), ..Default::default() });
            return done;
        } else if let Some(l) = self.cur.as_mut() {
            if let Some(rest) = msg.strip_prefix("Particle system named ") {
                if let Some(name) = rest.strip_suffix(" breached particle limits, it has been limited") {
                    l.a.clamped += 1;
                    l.a.hidden_names += u32::from(scrambled(name));
                }
            } else if let Some(name) = msg.strip_prefix("Removing camera from ") {
                // Only scrambled ones: plain camera removals in the log
                // can belong to a different avatar loading at the same time.
                if scrambled(name) {
                    l.a.cameras += 1;
                    l.a.hidden_names += 1;
                }
            } else if msg.starts_with(&format!("[AvatarPrefab-{}]==> Removing station over limit", l.avatar)) {
                l.a.stations += 1;
            } else if let Some(rest) = msg.strip_prefix("CacheComponents: ParticleSystems ") {
                if let Some((p, a)) = rest.split_once(", AudioSources ") {
                    l.a.particle_systems = l.a.particle_systems.max(p.trim().parse().unwrap_or(0));
                    l.a.audio_sources = l.a.audio_sources.max(a.trim().parse().unwrap_or(0));
                }
            } else if msg == "Avatar is Ready, Initializing" {
                return self.finish();
            }
        }
        None
    }

    fn finish(&mut self) -> Option<Alert> {
        let l = self.cur.take()?;
        let player = l.player?;
        if self.local.as_deref() == Some(player.as_str()) || !heavy(&l.a) {
            return None;
        }
        if !self.alerted.insert((player.clone(), l.avatar.clone())) {
            return None;
        }
        Some(Alert { user_id: self.ids.get(&player).cloned(), player, avatar: l.avatar, when: l.when, mb: l.mb, ..l.a })
    }
}

/// How bad a load is: a point per sign, two for an extreme one.
/// Measured on a real 40-player evening: one sign alone (200 particle
/// systems, 130 audio sources, 28 clamped effects) shows up on several
/// avatars an hour without freezing anyone; the avatar that lagged the
/// owner's PC scored 6.
pub fn score(a: &Alert) -> u32 {
    let tier = |n: u32, heavy: u32, extreme: u32| u32::from(n >= heavy) + u32::from(n >= extreme);
    tier(a.particle_systems, HEAVY_PARTICLES, 150)
        + tier(a.audio_sources, HEAVY_AUDIO, 100)
        + tier(a.clamped, HEAVY_CLAMPED, 15)
        + if a.hidden_names > 0 { 2 } else { 0 }
}

/// Score that warns.
pub const ALERT_SCORE: u32 = 3;

fn heavy(a: &Alert) -> bool {
    score(a) >= ALERT_SCORE
}

/// Names padded with long runs of `l` / `I` (look-alike letters) to hide
/// what an object is.
fn scrambled(name: &str) -> bool {
    let mut run = 0;
    for c in name.chars() {
        run = if matches!(c, 'l' | 'I') { run + 1 } else { 0 };
        if run >= 12 {
            return true;
        }
    }
    false
}

/// VRChat's log folders: Windows, and Steam's Proton prefix on Linux.
pub fn log_dirs() -> Vec<PathBuf> {
    let mut v = Vec::new();
    if let Some(home) = std::env::var_os("USERPROFILE") {
        v.push(Path::new(&home).join("AppData/LocalLow/VRChat/VRChat"));
    }
    if let Some(home) = std::env::var_os("HOME") {
        v.push(Path::new(&home).join(".local/share/Steam/steamapps/compatdata/438100/pfx/drive_c/users/steamuser/AppData/LocalLow/VRChat/VRChat"));
        v.push(Path::new(&home).join(".steam/steam/steamapps/compatdata/438100/pfx/drive_c/users/steamuser/AppData/LocalLow/VRChat/VRChat"));
    }
    v
}

/// The newest `output_log_*.txt` in any of `dirs`.
pub fn newest_log(dirs: &[PathBuf]) -> Option<PathBuf> {
    dirs.iter()
        .filter_map(|d| std::fs::read_dir(d).ok())
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("output_log_"))
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .max()
        .map(|(_, p)| p)
}

/// Tails VRChat's newest log. The part written before RSOverlay started
/// is read silently (who joined, who wears what), so only new loads alert.
#[derive(Default)]
pub struct Follower {
    path: Option<PathBuf>,
    offset: u64,
    partial: Vec<u8>,
    watch: Watch,
}

impl Follower {
    /// Read what's new; alerts from lines written since the last poll.
    pub fn poll(&mut self, dirs: &[PathBuf]) -> Vec<Alert> {
        use std::io::{Read, Seek, SeekFrom};
        let Some(newest) = newest_log(dirs) else { return Vec::new() };
        // A new VRChat start writes a new file: begin it from the top, quietly
        // only if it's the first file we see at all.
        let quiet = self.path.is_none();
        if self.path.as_ref() != Some(&newest) {
            self.path = Some(newest.clone());
            self.offset = 0;
            self.partial.clear();
            self.watch = Watch::default();
        }
        let Ok(mut f) = std::fs::File::open(&newest) else { return Vec::new() };
        let len = f.metadata().map_or(0, |m| m.len());
        if len < self.offset {
            self.offset = 0;
            self.partial.clear();
        }
        if len == self.offset || f.seek(SeekFrom::Start(self.offset)).is_err() {
            return Vec::new();
        }
        let mut buf = Vec::with_capacity((len - self.offset) as usize);
        if f.take(len - self.offset).read_to_end(&mut buf).is_err() {
            return Vec::new();
        }
        self.offset += buf.len() as u64;
        self.partial.extend_from_slice(&buf);
        let Some(end) = self.partial.iter().rposition(|b| *b == b'\n') else { return Vec::new() };
        let done: Vec<u8> = self.partial.drain(..=end).collect();
        let mut out = Vec::new();
        for line in String::from_utf8_lossy(&done).lines() {
            if let Some(a) = self.watch.feed(line) {
                if !quiet {
                    out.push(a);
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed(lines: &[&str]) -> Vec<Alert> {
        let mut w = Watch::default();
        lines.iter().filter_map(|l| w.feed(l)).collect()
    }

    const HIDDEN: &str = "fx by someone lllIIIIllllIllIllIlIllIl";

    fn heavy_download() -> Vec<String> {
        let mut v = vec![
            "2026.12.05 07:04:51 Debug      -  [Behaviour] Initialized PlayerAPI \"me\" is local".to_string(),
            "2026.12.05 08:11:31 Debug      -  [Behaviour] OnPlayerJoined Heavy One (usr_123)".to_string(),
            "2026.12.05 08:13:24 Debug      -  [Behaviour] Switching Heavy One to avatar Big Star".to_string(),
            // The placeholder shown while it downloads.
            "2026.12.05 08:13:24 Debug      -  [Behaviour] CacheComponents: ParticleSystems 1, AudioSources 0".to_string(),
            "2026.12.05 08:13:24 Debug      -  [Behaviour] Avatar is Ready, Initializing".to_string(),
            "2026.12.05 08:13:24 Debug      -  [AssetBundleDownloadManager] Starting download of Avatar @ 109 MB, 0 still queued.".to_string(),
            // Someone else switches (cached) meanwhile.
            "2026.12.05 08:13:28 Debug      -  [Behaviour] Switching Friend to avatar Fox".to_string(),
            "2026.12.05 08:13:28 Debug      -  [Behaviour] CacheComponents: ParticleSystems 3, AudioSources 1".to_string(),
            "2026.12.05 08:13:28 Debug      -  [Behaviour] Avatar is Ready, Initializing".to_string(),
            "2026.12.05 08:13:31 Debug      -  [AssetBundleDownloadManager] [477] Unpacking Avatar (Big Star by Author)".to_string(),
            "2026.12.05 08:13:34 Error      -  [AvatarPrefab-Big Star]==> Removing station over limit of 6".to_string(),
        ];
        for _ in 0..15 {
            v.push(format!("2026.12.05 08:13:34 Warning    -  Particle system named {HIDDEN} breached particle limits, it has been limited"));
        }
        v.push("2026.12.05 08:13:36 Debug      -  [Behaviour] CacheComponents: ParticleSystems 87, AudioSources 46".into());
        for _ in 0..5 {
            v.push(format!("2026.12.05 08:13:36 Warning    -  Removing camera from {HIDDEN}"));
        }
        v.push("2026.12.05 08:13:36 Warning    -  Removing camera from Camera".into());
        v.push("2026.12.05 08:13:36 Debug      -  [Behaviour] Avatar is Ready, Initializing".into());
        v
    }

    #[test]
    fn a_heavy_download_is_pinned_on_who_switched_to_it() {
        let lines = heavy_download();
        let a = feed(&lines.iter().map(String::as_str).collect::<Vec<_>>());
        assert_eq!(a.len(), 1, "{a:?}");
        let a = &a[0];
        assert_eq!((a.player.as_str(), a.user_id.as_deref(), a.avatar.as_str()), ("Heavy One", Some("usr_123"), "Big Star"));
        assert_eq!((a.particle_systems, a.audio_sources, a.clamped, a.cameras, a.stations, a.hidden_names, a.mb), (87, 46, 15, 5, 1, 20, Some(109)));
        assert_eq!(a.when, "2026.12.05 08:13:31");
        assert!(a.summary().starts_with("Big Star: 87 particle systems"), "{}", a.summary());
        let r = a.report_text();
        assert!(r.contains("usr_123") && r.contains("109 MB") && r.contains("I don't think it was intentional"), "{r}");
        let f = a.report_file();
        assert!(f.contains("VRChat Username/ID:\r\nusr_123\r\n") && f.contains("avatar \"Big Star\". It is very badly"), "{f}");
        assert_eq!(a.report_name(), "VRChat report - Heavy One - 2026-12-05 0813.txt");
    }

    #[test]
    fn ordinary_heavy_avatars_and_a_single_clamp_stay_quiet() {
        assert!(feed(&[
            "x -  [Behaviour] Switching A to avatar Rose",
            "x -  [Behaviour] CacheComponents: ParticleSystems 17, AudioSources 24",
            "x -  Particle system named Peeticle System breached particle limits, it has been limited",
            "x -  Removing camera from Camera",
            "x -  [Behaviour] Avatar is Ready, Initializing",
            // One extreme sign alone (seen several times an hour) isn't enough.
            "x -  [Behaviour] Switching B to avatar Roses",
            "x -  [Behaviour] CacheComponents: ParticleSystems 200, AudioSources 2",
            "x -  [Behaviour] Avatar is Ready, Initializing",
        ])
        .is_empty());
    }

    #[test]
    fn your_own_avatar_never_alerts_and_each_avatar_alerts_once() {
        let heavy = |who: &str| {
            vec![
                format!("x -  [Behaviour] Switching {who} to avatar Big"),
                "x -  [Behaviour] CacheComponents: ParticleSystems 160, AudioSources 50".to_string(),
                "x -  [Behaviour] Avatar is Ready, Initializing".to_string(),
            ]
        };
        let mut lines = vec!["x -  [Behaviour] Initialized PlayerAPI \"me\" is local".to_string()];
        lines.extend(heavy("me"));
        lines.extend(heavy("B"));
        lines.extend(heavy("B"));
        let a = feed(&lines.iter().map(String::as_str).collect::<Vec<_>>());
        assert_eq!(a.iter().map(|a| a.player.as_str()).collect::<Vec<_>>(), ["B"]);
    }

    #[test]
    fn scrambled_names_are_long_look_alike_runs() {
        assert!(scrambled(HIDDEN));
        assert!(!scrambled("Hair_Physics_L"));
        assert!(!scrambled("Illllusion"));
    }

    #[test]
    fn the_follower_stays_quiet_about_the_past_and_reports_new_lines() {
        let dir = std::env::temp_dir().join(format!("rso-vrcwatch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("output_log_2026-12-05_07-03-20.txt");
        let lines = heavy_download();
        std::fs::write(&log, lines.join("\n") + "\n").unwrap();
        let mut f = Follower::default();
        let dirs = vec![dir.clone()];
        assert!(f.poll(&dirs).is_empty(), "written before we started");
        // The same avatar on someone new, written now.
        let more = lines.iter().map(|l| l.replace("Heavy One", "Other")).collect::<Vec<_>>().join("\n") + "\n";
        use std::io::Write;
        std::fs::OpenOptions::new().append(true).open(&log).unwrap().write_all(more.as_bytes()).unwrap();
        let a = f.poll(&dirs);
        assert_eq!(a.iter().map(|a| a.player.as_str()).collect::<Vec<_>>(), ["Other"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// RSO_VRC_LOG=<output_log_*.txt>: list what a real log would flag.
    #[test]
    #[ignore]
    fn flags_in_a_real_log() {
        let p = std::env::var("RSO_VRC_LOG").expect("RSO_VRC_LOG");
        let text = String::from_utf8_lossy(&std::fs::read(p).unwrap()).into_owned();
        let mut w = Watch::default();
        for line in text.lines() {
            if let Some(a) = w.feed(line) {
                println!("{} {} [{}] {}", a.when, a.player, a.user_id.clone().unwrap_or_default(), a.summary());
                println!("--- {}
{}", a.report_name(), a.report_file());
            }
        }
    }
}
