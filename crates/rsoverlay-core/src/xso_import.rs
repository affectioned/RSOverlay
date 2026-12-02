//! Import from XSOverlay: settings and SteamVR controller bindings.
//!
//! Works from XSOverlay's *data files* only, read-only:
//!
//! - Settings: `%USERPROFILE%\AppData\LocalLow\Xiexe\XSOverlay\config\overlaySettings.json`
//!   (flat JSON object).
//! - Bindings: SteamVR keeps the controller binding a user picked for an
//!   app in `<Steam>\config\steamvr.vrsettings`, in the section named
//!   after the app key (`steam.overlay.1173510` for XSOverlay) as
//!   `<controller type>_<id>_CurrentURL_steamvrinput`. The URL is either
//!   `vr-input-workshop://<id>` (a copy cached in
//!   `<library>\steamapps\workshop\content\250820\<id>\*.bin`, JSON) or a
//!   `file:///` path to a binding JSON. Only bindings the user chose are
//!   imported: XSOverlay's own defaults are what RSOverlay already ships.
//!
//! Nothing here reads XSOverlay's program code; nothing of XSOverlay or
//! SteamVR is ever written.
//!
//! Bindings are written as RSOverlay's *default* bindings
//! (`<config dir>\steamvr\imported\bindings_<type>.json`, copied over the
//! shipped default of the same controller type each time RSOverlay writes
//! its action manifest). SteamVR's own per-user choice lives in
//! `steamvr.vrsettings`, which SteamVR rewrites while it runs; we never
//! touch it. For a controller type the user hasn't rebound in SteamVR,
//! SteamVR shows the manifest's default as the current binding.

use crate::config::Config;
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};

/// XSOverlay's SteamVR app key.
pub const XSO_APP_KEY: &str = "steam.overlay.1173510";
/// XSOverlay's Steam app id.
pub const XSO_APP_ID: &str = "1173510";
/// SteamVR's own Steam app id (workshop bindings are stored under it).
const STEAMVR_APP_ID: &str = "250820";
/// Largest file we read.
const MAX_FILE: u64 = 4 << 20;

// ───────────────────────────── discovery ─────────────────────────────

/// Where XSOverlay and Steam keep their files. Tests point these at a
/// temp folder.
#[derive(Clone, Debug, Default)]
pub struct Dirs {
    /// `overlaySettings.json`.
    pub settings_file: Option<PathBuf>,
    /// Steam's install folder (contains `config\steamvr.vrsettings`).
    pub steam_root: Option<PathBuf>,
    /// Every Steam library folder (contains `steamapps\`).
    pub libraries: Vec<PathBuf>,
}

impl Dirs {
    pub fn detect() -> Self {
        let settings_file = std::env::var_os("USERPROFILE").map(|u| {
            PathBuf::from(u).join("AppData").join("LocalLow").join("Xiexe").join("XSOverlay").join("config").join("overlaySettings.json")
        });
        let steam_root = steam_path();
        let mut libraries = Vec::new();
        if let Some(root) = &steam_root {
            libraries.push(root.clone());
            if let Ok(text) = std::fs::read_to_string(root.join("steamapps").join("libraryfolders.vdf")) {
                for p in parse_library_paths(&text) {
                    if !libraries.contains(&p) {
                        libraries.push(p);
                    }
                }
            }
        }
        Self { settings_file, steam_root, libraries }
    }
}

#[cfg(windows)]
fn steam_path() -> Option<PathBuf> {
    use windows::core::HSTRING;
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_SZ};
    let mut buf = [0u16; 520];
    let mut len = std::mem::size_of_val(&buf) as u32;
    // SAFETY: buffer and its byte length; read-only registry query.
    let r = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, &HSTRING::from(r"Software\Valve\Steam"), &HSTRING::from("SteamPath"), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr().cast()), Some(&mut len))
    };
    if r.is_err() {
        return None;
    }
    let n = (len as usize / 2).saturating_sub(1).min(buf.len());
    let p = PathBuf::from(String::from_utf16_lossy(&buf[..n]));
    p.is_dir().then_some(p)
}

#[cfg(not(windows))]
fn steam_path() -> Option<PathBuf> {
    None
}

/// `"path"  "D:\\SteamLibrary"` lines of `libraryfolders.vdf`.
pub fn parse_library_paths(vdf: &str) -> Vec<PathBuf> {
    vdf.lines()
        .filter_map(|l| {
            let mut q = l.trim().split('"').filter(|s| !s.trim().is_empty());
            (q.next()? == "path").then(|| q.next().map(|p| PathBuf::from(p.replace("\\\\", "\\")))).flatten()
        })
        .collect()
}

/// One binding file XSOverlay's user chose in SteamVR.
#[derive(Clone, Debug)]
pub struct Profile {
    pub controller_type: String,
    pub json: String,
}

/// What was found on disk (raw text, nothing interpreted yet).
#[derive(Clone, Debug, Default)]
pub struct Source {
    pub settings: Option<String>,
    pub profiles: Vec<Profile>,
}

impl Source {
    pub fn is_empty(&self) -> bool {
        self.settings.is_none() && self.profiles.is_empty()
    }

    /// One line for the card: what an import would bring.
    pub fn summary(&self) -> String {
        let mut parts = Vec::new();
        if self.settings.is_some() {
            parts.push("settings".to_string());
        }
        if !self.profiles.is_empty() {
            let kinds: Vec<&str> = self.profiles.iter().map(|p| controller_label(&p.controller_type)).collect();
            parts.push(format!("controller bindings ({})", kinds.join(", ")));
        }
        parts.join(" and ")
    }
}

/// Friendly name of a SteamVR controller type.
pub fn controller_label(t: &str) -> &str {
    match t {
        "knuckles" => "Index",
        "oculus_touch" => "Touch",
        "vive_controller" => "Vive",
        "holographic_controller" => "Windows MR",
        "frame_controller" => "Steam Frame",
        "vive_cosmos_controller" => "Cosmos",
        "hpmotioncontroller" => "HP Reverb G2",
        "pico_controller" => "Pico",
        other => other,
    }
}

fn read_capped(p: &Path) -> Option<String> {
    let meta = std::fs::metadata(p).ok()?;
    if !meta.is_file() || meta.len() > MAX_FILE {
        return None;
    }
    std::fs::read_to_string(p).ok()
}

/// Read XSOverlay's files. Read-only; missing pieces are just absent.
pub fn read_source(dirs: &Dirs) -> Source {
    let settings = dirs.settings_file.as_deref().and_then(read_capped).filter(|t| serde_json::from_str::<Value>(t).is_ok_and(|v| v.is_object()));
    let mut profiles = Vec::new();
    if let Some(vrs) = dirs.steam_root.as_ref().and_then(|r| read_capped(&r.join("config").join("steamvr.vrsettings"))) {
        for (ctype, url) in chosen_bindings(&vrs) {
            let Some(path) = resolve_url(&url, dirs) else { continue };
            if let Some(json) = read_capped(&path).filter(|t| serde_json::from_str::<Value>(t).is_ok_and(|v| v.get("bindings").is_some())) {
                if !profiles.iter().any(|p: &Profile| p.controller_type == ctype) {
                    profiles.push(Profile { controller_type: ctype, json });
                }
            }
        }
    }
    Source { settings, profiles }
}

/// `(controller type, URL)` of every binding the user chose for XSOverlay
/// in `steamvr.vrsettings` (`<type>_<id>_CurrentURL_steamvrinput`).
pub fn chosen_bindings(vrsettings: &str) -> Vec<(String, String)> {
    let Ok(v) = serde_json::from_str::<Value>(vrsettings) else { return Vec::new() };
    let Some(section) = v.get(XSO_APP_KEY).and_then(Value::as_object) else { return Vec::new() };
    let mut out: Vec<(String, String)> = section
        .iter()
        .filter_map(|(k, url)| {
            let head = k.strip_suffix("_CurrentURL_steamvrinput")?;
            let (ctype, id) = head.rsplit_once('_')?;
            (!id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()) && valid_type(ctype)).then(|| (ctype.to_string(), url.as_str().unwrap_or("").to_string()))
        })
        .filter(|(_, url)| !url.is_empty())
        .collect();
    out.sort();
    out
}

fn valid_type(t: &str) -> bool {
    !t.is_empty() && t.len() <= 40 && t.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// A binding URL → a local file: Steam workshop cache, or a `file:///` path.
fn resolve_url(url: &str, dirs: &Dirs) -> Option<PathBuf> {
    if let Some(id) = url.strip_prefix("vr-input-workshop://") {
        if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        for lib in &dirs.libraries {
            let folder = lib.join("steamapps").join("workshop").join("content").join(STEAMVR_APP_ID).join(id);
            let mut files: Vec<PathBuf> =
                std::fs::read_dir(&folder).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.is_file() && p.extension().is_some_and(|x| x == "bin" || x == "json")).collect();
            files.sort();
            if let Some(f) = files.into_iter().next() {
                return Some(f);
            }
        }
        return None;
    }
    let rest = url.strip_prefix("file:///")?;
    let p = PathBuf::from(percent_decode(rest));
    p.is_file().then_some(p)
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Some(v) = std::str::from_utf8(&b[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

// ───────────────────────────── report ─────────────────────────────

/// What an import did, for the card and the log.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Report {
    /// "Laser hand: Right".
    pub settings: Vec<String>,
    /// "Index: Click, Trigger pull, Grab" per controller type.
    pub bindings: Vec<String>,
    /// Things XSOverlay had that RSOverlay has no equivalent for.
    pub not_imported: Vec<String>,
    /// Where the previous config.toml was saved.
    pub backup: Option<PathBuf>,
    /// Anything unusual (a file that couldn't be read).
    pub notes: Vec<String>,
}

impl Report {
    pub fn is_empty(&self) -> bool {
        self.settings.is_empty() && self.bindings.is_empty()
    }
}

// ───────────────────────────── settings ─────────────────────────────

fn num(v: &Value, key: &str) -> Option<f32> {
    v.get(key)?.as_f64().filter(|f| f.is_finite()).map(|f| f as f32)
}

fn flag(v: &Value, key: &str) -> Option<bool> {
    v.get(key)?.as_bool()
}

fn pct(x: f32) -> String {
    format!("{}%", (x * 100.0).round() as i32)
}

/// Map XSOverlay's settings onto `cfg`. Unknown / missing / mistyped
/// fields are ignored. `backgrounds` is where a wrist background image is
/// copied to (None = don't import it).
pub fn import_settings(json: &str, cfg: &mut Config, backgrounds: Option<&Path>, report: &mut Report) {
    let Ok(v) = serde_json::from_str::<Value>(json) else {
        report.notes.push("XSOverlay's settings file couldn't be read".into());
        return;
    };
    if !v.is_object() {
        return;
    }
    let vr = &mut cfg.vr;

    // DominantHand: 0 = right, 1 = left (XSOverlay logs "Moving Wrist to
    // Left Hand" for 0, so the laser is on the right).
    if let Some(h) = v.get("DominantHand").and_then(Value::as_i64) {
        vr.left_handed = h == 1;
        report.settings.push(format!("Laser hand: {}", if vr.left_handed { "Left" } else { "Right" }));
    }
    if let Some(x) = flag(&v, "HideWristOverlay") {
        vr.hide_wrist = x;
        report.settings.push(format!("Wrist toolbar: {}", if x { "hidden" } else { "shown" }));
    }
    if let Some(x) = num(&v, "WristOpacity") {
        vr.wrist_opacity = x.clamp(0.2, 1.0);
        report.settings.push(format!("Wrist opacity: {}", pct(vr.wrist_opacity)));
    }
    if let Some(x) = num(&v, "OverlayClipAngle") {
        vr.clip_angle = x.clamp(30.0, 90.0);
        report.settings.push(format!("Hide panels beyond angle: {}\u{b0}", vr.clip_angle.round()));
    }
    if let Some(x) = num(&v, "KeyboardOpacity") {
        vr.keyboard_opacity = x.clamp(0.2, 1.0);
        report.settings.push(format!("Keyboard opacity: {}", pct(vr.keyboard_opacity)));
    }
    if let Some(x) = flag(&v, "KeyboardTypingSounds") {
        vr.typing_sounds = x;
        report.settings.push(format!("Typing sounds: {}", on_off(x)));
    }
    if let Some(x) = num(&v, "DoubleClickDelay") {
        vr.double_click_s = x.clamp(0.0, 0.8);
        report.settings.push(format!("Double-click delay: {:.2} s", vr.double_click_s));
    }
    if let Some(x) = flag(&v, "AutomaticMouseControl") {
        vr.mouse_follows_laser = x;
        report.settings.push(format!("Mouse follows the laser: {}", on_off(x)));
    }
    if let Some(x) = num(&v, "HapticsStrength") {
        vr.haptics = x.clamp(0.0, 1.5);
        report.settings.push(format!("Vibration: {}", pct(vr.haptics)));
    }
    if let Some(x) = num(&v, "PointerScale") {
        vr.pointer_size = x.clamp(0.5, 2.5);
        report.settings.push(format!("Pointer size: {}", pct(vr.pointer_size)));
    }
    // XSOverlay's scroll speed sits at 0.5 on an untouched install, so it
    // maps to RSOverlay's 1.0: proportional, approximate.
    if let Some(x) = num(&v, "ScrollSpeed") {
        vr.scroll_speed = (x * 2.0).clamp(0.25, 3.0);
        report.settings.push(format!("Scroll speed: {}", pct(vr.scroll_speed)));
    }
    if let Some(x) = num(&v, "OverlayDefaultMinFPS") {
        vr.background_fps = x.clamp(1.0, 90.0);
        report.settings.push(format!("Unwatched panels refresh: {} fps", vr.background_fps.round()));
    }
    if flag(&v, "ForceHigherQualityOverlays") == Some(true) {
        vr.render_scale = 1.5;
        report.settings.push("Panel resolution: High (1.5\u{d7})".into());
    }
    if let Some(x) = flag(&v, "BlockInputToBackgroundApplication") {
        vr.block_game_input = x;
        report.settings.push(format!("Block game input while pointing: {}", on_off(x)));
    }
    if let Some(x) = flag(&v, "MediaThemeing") {
        vr.media_theme = x;
        report.settings.push(format!("Media theme: {}", on_off(x)));
    }
    if let Some(x) = num(&v, "OverlayDefaultOpacity") {
        cfg.placement.opacity = x.clamp(0.2, 1.0);
        report.settings.push(format!("Dashboard opacity: {}", pct(cfg.placement.opacity)));
    }

    let a = &mut cfg.appearance;
    if let Some(c) = v.get("AccentColor") {
        let ch = |k: &str| num(c, k).map(|f| (f.clamp(0.0, 1.0) * 255.0).round() as u8);
        if let (Some(r), Some(g), Some(b)) = (ch("r"), ch("g"), ch("b")) {
            a.accent_hex = format!("#{r:02X}{g:02X}{b:02X}");
            report.settings.push(format!("Accent colour: {}", a.accent_hex));
        }
    }
    if flag(&v, "ContinentalTimeFormat") == Some(true) {
        a.clock_format = "24h".into();
        report.settings.push("Clock: 24 hour".into());
    }
    if let Some(x) = flag(&v, "DiscordRichPresence") {
        a.discord_presence = x;
        report.settings.push(format!("Discord presence: {}", on_off(x)));
    }
    if let Some(x) = flag(&v, "LowBatterySound") {
        a.battery_sound = x;
        report.settings.push(format!("Low-battery sound: {}", on_off(x)));
    }
    if let Some(x) = v.get("LowBatteryWarningPercent").and_then(Value::as_f64).filter(|f| f.is_finite()) {
        a.battery_warn_pct = (x.round() as i64).clamp(5, 50) as u8;
        report.settings.push(format!("Low-battery warning: {}%", a.battery_warn_pct));
    }
    if let (Some(dir), Some(src)) = (backgrounds, v.get("PathToWristBackgroundTheme").and_then(Value::as_str).filter(|s| !s.trim().is_empty())) {
        match copy_background(Path::new(src), dir) {
            Some(name) => {
                a.wrist_background = name.clone();
                report.settings.push(format!("Wrist background: {name}"));
            }
            None => report.notes.push("The wrist background image from XSOverlay wasn't found, so it wasn't copied".into()),
        }
    }
    // Night light. Hours are 12 h + an AM/PM flag.
    if let Some(on) = flag(&v, "NightLight") {
        let sched = flag(&v, "NightLightSchedule").unwrap_or(false);
        let nl = &mut cfg.night_light;
        nl.mode = if !on { "off" } else if sched { "scheduled" } else { "on" }.into();
        if let Some(x) = num(&v, "NightLightIntensity") {
            nl.strength = x.clamp(0.0, 1.0);
        }
        let hour = |h: &str, pm: &str| {
            let h = v.get(h)?.as_i64()?;
            let pm = flag(&v, pm).unwrap_or(false);
            Some(if h > 12 { h.rem_euclid(24) as u8 } else { (h.rem_euclid(12) + if pm { 12 } else { 0 }) as u8 })
        };
        if let (Some(s), Some(e)) = (hour("NightLightStartHour", "NightLightStartAMPM"), hour("NightLightEndHour", "NightLightEndAMPM")) {
            nl.start_hour = s;
            nl.end_hour = e;
        }
        report.settings.push(format!("Night light: {} ({} strength)", if on { if sched { "scheduled" } else { "on" } } else { "off" }, pct(nl.strength)));
    }

    // Notification placement: offsets are metres (y below eye level, z in front).
    if let Some(o) = v.get("NotificationOffsets") {
        let n = &mut cfg.notifications;
        let mut s = Vec::new();
        if let Some(y) = num(o, "y") {
            n.offset_y = y.clamp(-0.4, 0.2);
            s.push(format!("{:.2} m height", n.offset_y));
        }
        if let Some(z) = num(o, "z") {
            n.distance_m = z.clamp(0.3, 1.5);
            s.push(format!("{:.2} m away", n.distance_m));
        }
        if !s.is_empty() {
            report.settings.push(format!("Notifications: {}", s.join(", ")));
        }
    }

    // What the file had that RSOverlay can't take over.
    let has = |k: &str| v.get(k).is_some();
    let mut skip = |keys: &[&str], text: &str| {
        if keys.iter().any(|k| has(k)) {
            report.not_imported.push(text.to_string());
        }
    };
    skip(&["WristOffsets", "WristRotation", "WristScale"], "Wrist position, rotation and size (RSOverlay mounts and sizes the wrist its own way; grab it to move it)");
    skip(&["GrabSensitivity", "PushSpeed", "ScaleSpeed", "PositionDampening", "RotationDampening", "SmartRollAngle"], "Grab, push and scale speeds, dampening and smart roll (different scales; Settings \u{203a} VR panels has Grab smoothing)");
    skip(&["InputMethod"], "Input method (mouse or touch: pick it in Settings \u{203a} Window input)");
    skip(&["KeyboardSoundpackName", "KeyboardSoundpackIndex"], "Keyboard sound pack (XSOverlay's packs aren't compatible; RSOverlay reads WAV packs from its sounds folder)");
    skip(&["KeyboardFormat", "ForceJISKeyboard", "FavoriteLayout"], "Keyboard layout (RSOverlay follows the Windows layout of the focused window)");
    skip(&["NotificationScale"], "Notification scale (Settings \u{203a} Notifications has its own size)");
    skip(&["CurvedOverlays", "OverlayCurveBias", "OverlayDefaultScale"], "Default curve and scale for new windows (set per panel in RSOverlay)");
    skip(&["DateFormat", "WristClipAngle", "AutoMediaDetection", "AlwaysShowDetailedInformation", "DefaultShowBatteryPercentage", "BatteryFontScale", "UseDarkTheme", "AdaptiveColor"], "Date format, battery text size, media controls and theme extras (no matching option)");
    skip(&["AllowAdminPermissions"], "Run as administrator (never switched on by an import; Settings \u{203a} Administrator)");
    skip(&["Language", "LanguageURL", "HideTooltips", "ShowWindowPreviews", "CaptureMethod", "AutoRecenter", "InvertScaleGesture", "AimTarget", "AimAtTarget", "OverlayDefaultMaxFPS", "AllowWristMovement", "SendAnalytics", "UUID", "VersionNumber"], "Language, tooltips, capture API, aim, recentering, analytics and other options RSOverlay doesn't have");
}

fn on_off(b: bool) -> &'static str {
    if b {
        "on"
    } else {
        "off"
    }
}

/// Copy a PNG / JPG into the backgrounds folder; returns its name there.
fn copy_background(src: &Path, dir: &Path) -> Option<String> {
    let name = src.file_name()?.to_str()?.to_string();
    let l = name.to_ascii_lowercase();
    if !(l.ends_with(".png") || l.ends_with(".jpg") || l.ends_with(".jpeg")) || name.contains(['/', '\\', ':']) {
        return None;
    }
    let meta = std::fs::metadata(src).ok()?;
    if !meta.is_file() || meta.len() > 25 << 20 {
        return None;
    }
    std::fs::create_dir_all(dir).ok()?;
    let dst = dir.join(&name);
    if !dst.exists() {
        std::fs::copy(src, &dst).ok()?;
    }
    Some(name)
}

// ───────────────────────────── bindings ─────────────────────────────

/// What an XSOverlay action means in RSOverlay.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Target {
    Click,
    TriggerPull,
    Grab,
    Stick,
    RightClickModifier,
    MiddleClickModifier,
    RightClick,
    MiddleClick,
    ToggleEditMode,
}

#[derive(Copy, Clone, PartialEq, Eq)]
enum Kind {
    Bool,
    Vec1,
    Vec2,
}

impl Target {
    fn out(self) -> &'static str {
        match self {
            Target::Click => "/actions/rsoverlay/in/click",
            Target::TriggerPull => "/actions/rsoverlay/in/triggerpull",
            Target::Grab => "/actions/rsoverlay/in/grab",
            Target::Stick => "/actions/rsoverlay/in/stick",
            Target::RightClickModifier => "/actions/rsoverlay/in/rightclickmodifier",
            Target::MiddleClickModifier => "/actions/rsoverlay/in/middleclickmodifier",
            Target::RightClick => "/actions/rsoverlay/in/rightclick",
            Target::MiddleClick => "/actions/rsoverlay/in/middleclick",
            Target::ToggleEditMode => "/actions/rsoverlay/in/toggleeditmode",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Target::Click => "Click",
            Target::TriggerPull => "Trigger pull",
            Target::Grab => "Grab",
            Target::Stick => "Stick (scroll, push / pull, scale)",
            Target::RightClickModifier => "Right-click modifier",
            Target::MiddleClickModifier => "Middle-click modifier",
            Target::RightClick => "Right click",
            Target::MiddleClick => "Middle click",
            Target::ToggleEditMode => "Show / hide dashboard",
        }
    }

    fn kind(self) -> Kind {
        match self {
            Target::TriggerPull => Kind::Vec1,
            Target::Stick => Kind::Vec2,
            _ => Kind::Bool,
        }
    }
}

/// XSOverlay action (last path segment, lower-case) → RSOverlay target
/// and whether it is only a fallback for the stick.
fn target_for(action: &str) -> Option<(Target, bool)> {
    Some(match action {
        "triggerclickleft" | "triggerclickright" | "leftclick" => (Target::Click, false),
        "triggerdepthleft" | "triggerdepthright" => (Target::TriggerPull, false),
        "grabwindowleft" | "grabwindowright" => (Target::Grab, false),
        "scroll" | "pushpull" => (Target::Stick, false),
        "thumbstickposleft" | "thumbstickposright" => (Target::Stick, true),
        "rightclickmodifer" | "rightclickmodifier" => (Target::RightClickModifier, false),
        "middleclickmodifier" => (Target::MiddleClickModifier, false),
        "rightclick" => (Target::RightClick, false),
        "middleclick" => (Target::MiddleClick, false),
        "toggleeditmode" => (Target::ToggleEditMode, false),
        _ => return None,
    })
}

/// XSOverlay's action names as its binding screen words them.
fn xso_action_label(action: &str) -> String {
    match action {
        "recenterwindowspace" => "Recenter window space",
        "openwindowsettings" => "Open window settings",
        "togglesimulationmode" => "Simulation mode toggle",
        "middleclickmodifierglobal" => "Middle-click modifier (global)",
        "rightclickmodifierglobal" => "Right-click modifier (global)",
        "rightclickglobal" => "Right click (global)",
        "middleclickglobal" => "Middle click (global)",
        "trackpadposleft" | "trackpadposright" => "Trackpad position",
        "thumbstickposleft" | "thumbstickposright" => "Thumbstick position",
        other => return other.to_string(),
    }
    .to_string()
}

/// Is `slot` of an input in `mode` a yes/no signal?
fn bool_slot(mode: &str, slot: &str) -> bool {
    match mode {
        "button" => matches!(slot, "click" | "touch" | "double" | "long" | "held"),
        "trigger" | "joystick" | "trackpad" => matches!(slot, "click" | "touch"),
        "dpad" => matches!(slot, "north" | "south" | "east" | "west" | "center"),
        "grab" => slot == "grab",
        _ => false,
    }
}

/// One RSOverlay source being built: (path, mode, parameters) + inputs.
struct Built {
    path: String,
    mode: String,
    params: Map<String, Value>,
    inputs: Vec<(String, Target)>,
}

/// What translating one XSOverlay binding file gave.
#[derive(Clone, Debug, PartialEq)]
pub struct Translated {
    pub controller_type: String,
    /// RSOverlay's binding file for this controller type.
    pub json: String,
    /// RSOverlay actions that got a binding.
    pub bound: Vec<String>,
    /// XSOverlay actions with no RSOverlay equivalent (or an unusable
    /// input mode).
    pub dropped: Vec<String>,
}

/// Grab-force parameters of RSOverlay's own Index binding.
fn grab_params() -> Map<String, Value> {
    let mut m = Map::new();
    for (k, v) in [("force_hold_threshold", "0.35"), ("force_release_threshold", "0.2"), ("value_hold_threshold", "1.35"), ("value_release_threshold", "1.2")] {
        m.insert(k.into(), Value::String(v.into()));
    }
    m
}

fn safe_input_path(p: &str) -> bool {
    p.starts_with("/user/hand/") && p.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'/' | b'_' | b'-'))
}

/// Translate an XSOverlay binding file (SteamVR binding JSON with the
/// `/actions/xsoverlay` set) into an RSOverlay binding file for the same
/// controller type. `hint` is the type SteamVR stored it under.
pub fn translate_profile(json: &str, hint: &str) -> Result<Translated, String> {
    let v: Value = serde_json::from_str(json).map_err(|e| format!("not valid JSON: {e}"))?;
    let ctype = v.get("controller_type").and_then(Value::as_str).filter(|t| valid_type(t)).unwrap_or(hint);
    if !valid_type(ctype) {
        return Err("unknown controller type".into());
    }
    let set = v
        .get("bindings")
        .and_then(Value::as_object)
        .and_then(|b| b.iter().find(|(k, _)| k.eq_ignore_ascii_case("/actions/xsoverlay")))
        .map(|(_, s)| s)
        .ok_or("no XSOverlay bindings in it")?;
    let sources = set.get("sources").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]);

    // (built source index source of the stick fallback?) pass 1: collect.
    let mut cands: Vec<(Built, bool)> = Vec::new();
    let mut dropped: Vec<String> = Vec::new();
    let mut add_drop = |s: String| {
        if !dropped.contains(&s) {
            dropped.push(s);
        }
    };
    for src in sources {
        let (Some(path), Some(mode)) = (src.get("path").and_then(Value::as_str), src.get("mode").and_then(Value::as_str)) else { continue };
        if !safe_input_path(path) || !valid_type(mode) {
            continue;
        }
        let params = src.get("parameters").and_then(Value::as_object).cloned().unwrap_or_default();
        let Some(inputs) = src.get("inputs").and_then(Value::as_object) else { continue };
        for (slot, o) in inputs {
            let Some(out) = o.get("output").and_then(Value::as_str) else { continue };
            let lower = out.to_ascii_lowercase();
            let Some(action) = lower.strip_prefix("/actions/xsoverlay/in/") else { continue };
            let Some((target, fallback)) = target_for(action) else {
                add_drop(xso_action_label(action));
                continue;
            };
            let slot = slot.as_str();
            // The slot has to carry the kind of signal the action needs.
            let converted = match target.kind() {
                Kind::Bool if bool_slot(mode, slot) => Some((mode.to_string(), slot.to_string(), params.clone())),
                // Analog grab (XSOverlay's grab is a 0..1 value) becomes
                // RSOverlay's yes/no grab, as in RSOverlay's own defaults.
                Kind::Bool if target == Target::Grab && ((mode == "force_sensor" && slot == "force") || (mode == "trigger" && slot == "pull")) => {
                    if ctype == "knuckles" && path.ends_with("/grip") {
                        Some(("grab".to_string(), "grab".to_string(), grab_params()))
                    } else {
                        Some(("trigger".to_string(), "click".to_string(), Map::new()))
                    }
                }
                Kind::Vec1 if mode == "trigger" && slot == "pull" => Some((mode.to_string(), slot.to_string(), params.clone())),
                Kind::Vec2 if matches!(mode, "joystick" | "trackpad") && slot == "position" => Some((mode.to_string(), slot.to_string(), params.clone())),
                _ => None,
            };
            let Some((m, s, p)) = converted else {
                let how = if mode == slot { mode.to_string() } else { format!("{} {slot}", mode.replace('_', " ")) };
                add_drop(format!("{} ({how})", xso_action_label(action)));
                continue;
            };
            // Merge into a source with the same path, mode and parameters.
            let slot_target = (s, target);
            match cands.iter_mut().find(|(b, fb)| b.path == path && b.mode == m && b.params == p && *fb == fallback && !b.inputs.iter().any(|(sl, t)| *sl == slot_target.0 && *t != target)) {
                Some((b, _)) => {
                    if !b.inputs.contains(&slot_target) {
                        b.inputs.push(slot_target);
                    }
                }
                None => cands.push((Built { path: path.to_string(), mode: m, params: p, inputs: vec![slot_target] }, fallback)),
            }
        }
    }
    // Thumbstick position is only a stand-in for scroll / push-pull.
    let has_real_stick = cands.iter().any(|(b, fb)| !fb && b.inputs.iter().any(|(_, t)| *t == Target::Stick));
    let mut built: Vec<Built> = Vec::new();
    for (b, fb) in cands {
        if fb && has_real_stick {
            add_drop("Thumbstick position (Scroll and Push / pull are bound instead)".to_string());
            continue;
        }
        // The fallback can duplicate a real stick source's content.
        if let Some(e) = built.iter_mut().find(|e| e.path == b.path && e.mode == b.mode && e.params == b.params) {
            for i in b.inputs {
                if !e.inputs.contains(&i) {
                    e.inputs.push(i);
                }
            }
        } else {
            built.push(b);
        }
    }
    if !built.iter().any(|b| b.inputs.iter().any(|(_, t)| *t == Target::Click)) {
        return Err("it has no click binding RSOverlay can use".into());
    }

    let mut bound: Vec<&'static str> = Vec::new();
    let mut src_json = Vec::new();
    for b in &built {
        let mut inputs = Map::new();
        for (slot, t) in &b.inputs {
            inputs.insert(slot.clone(), json!({ "output": t.out() }));
            if !bound.contains(&t.label()) {
                bound.push(t.label());
            }
        }
        let mut s = Map::new();
        s.insert("path".into(), json!(b.path));
        s.insert("mode".into(), json!(b.mode));
        s.insert("inputs".into(), Value::Object(inputs));
        if !b.params.is_empty() {
            s.insert("parameters".into(), Value::Object(b.params.clone()));
        }
        src_json.push(Value::Object(s));
    }
    let hands = ["left", "right"];
    let doc = json!({
        "controller_type": ctype,
        "name": "RSOverlay (imported from XSOverlay)",
        "description": "Your XSOverlay controller bindings, mapped to RSOverlay's actions",
        "bindings": {
            "/actions/rsoverlay": {
                "sources": src_json,
                "haptics": hands.map(|h| json!({ "output": "/actions/rsoverlay/out/haptic", "path": format!("/user/hand/{h}/output/haptic") })),
                "poses": hands.map(|h| json!({ "output": "/actions/rsoverlay/in/pointer", "path": format!("/user/hand/{h}/pose/tip") })),
            }
        }
    });
    Ok(Translated {
        controller_type: ctype.to_string(),
        json: serde_json::to_string_pretty(&doc).map_err(|e| e.to_string())?,
        bound: bound.into_iter().map(String::from).collect(),
        dropped,
    })
}

/// Folder holding the imported binding files, inside RSOverlay's
/// `steamvr` folder.
pub fn imported_dir(steamvr_dir: &Path) -> PathBuf {
    steamvr_dir.join("imported")
}

/// The SteamVR input files as they should be on disk: RSOverlay's shipped
/// `files` (actions.json + default bindings), with every
/// `imported/bindings_<type>.json` replacing the default for its controller
/// type and new types listed in `actions.json`'s default bindings. Worked
/// out in memory so each file is written once, and only if it changed.
pub fn steamvr_files(steamvr_dir: &Path, files: &[(&str, &str)]) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = files.iter().map(|(n, b)| (n.to_string(), b.to_string())).collect();
    let mut types = Vec::new();
    if let Ok(rd) = std::fs::read_dir(imported_dir(steamvr_dir)) {
        let mut entries: Vec<_> = rd.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let name = e.file_name().to_string_lossy().into_owned();
            let Some(t) = name.strip_prefix("bindings_").and_then(|n| n.strip_suffix(".json")) else { continue };
            if !valid_type(t) {
                continue;
            }
            let Some(text) = read_capped(&e.path()).filter(|t| serde_json::from_str::<Value>(t).is_ok()) else { continue };
            match out.iter_mut().find(|(n, _)| *n == name) {
                Some(slot) => slot.1 = text,
                None => out.push((name.clone(), text)),
            }
            types.push(t.to_string());
        }
    }
    if let Some(slot) = out.iter_mut().find(|(n, _)| n == "actions.json") {
        if let Ok(mut doc) = serde_json::from_str::<Value>(&slot.1) {
            if let Some(list) = doc.get_mut("default_bindings").and_then(Value::as_array_mut) {
                let mut changed = false;
                for t in types {
                    if !list.iter().any(|d| d.get("controller_type").and_then(Value::as_str) == Some(&t)) {
                        list.push(json!({ "controller_type": t, "binding_url": format!("bindings_{t}.json") }));
                        changed = true;
                    }
                }
                if changed {
                    if let Ok(s) = serde_json::to_string_pretty(&doc) {
                        slot.1 = s;
                    }
                }
            }
        }
    }
    out
}

/// Apply the imported bindings to the files already in `steamvr_dir`
/// (right after an import, while RSOverlay runs): each imported binding
/// over its type's file, new types listed in `actions.json`. Writes only
/// what changes.
pub fn install_imported(steamvr_dir: &Path) {
    let current: Vec<(String, String)> = ["actions.json"]
        .into_iter()
        .filter_map(|n| read_capped(&steamvr_dir.join(n)).map(|t| (n.to_string(), t)))
        .collect();
    let refs: Vec<(&str, &str)> = current.iter().map(|(n, b)| (n.as_str(), b.as_str())).collect();
    for (name, body) in steamvr_files(steamvr_dir, &refs) {
        let _ = crate::steamvr::write_if_changed(&steamvr_dir.join(&name), body.as_bytes());
    }
}

/// Forget imported bindings: RSOverlay's own defaults are written again
/// the next time RSOverlay starts (it rewrites its manifest every start).
pub fn forget_imported_bindings(steamvr_dir: &Path) {
    let _ = std::fs::remove_dir_all(imported_dir(steamvr_dir));
}

// ───────────────────────────── the import ─────────────────────────────

/// Where an import reads RSOverlay's own files from.
pub struct Targets {
    pub config_path: PathBuf,
    pub steamvr_dir: PathBuf,
    pub backgrounds_dir: PathBuf,
}

/// Save config.toml (if it exists) as `config.before-xsoverlay-<secs>.toml`.
pub fn backup_config(path: &Path) -> Option<PathBuf> {
    if !path.is_file() {
        return None;
    }
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let dst = path.with_file_name(format!("config.before-xsoverlay-{secs}.toml"));
    std::fs::copy(path, &dst).ok().map(|_| dst)
}

/// Import everything in `source` into `cfg`, writing binding files into
/// `targets.steamvr_dir`. The caller saves `cfg` (and has flushed the
/// current config to disk, so the backup is current).
pub fn run_import(source: &Source, cfg: &mut Config, targets: &Targets) -> Report {
    let mut report = Report { backup: backup_config(&targets.config_path), ..Default::default() };
    if let Some(text) = &source.settings {
        import_settings(text, cfg, Some(&targets.backgrounds_dir), &mut report);
    }
    let dir = imported_dir(&targets.steamvr_dir);
    for p in &source.profiles {
        let label = controller_label(&p.controller_type);
        match translate_profile(&p.json, &p.controller_type) {
            Ok(t) => {
                let file = dir.join(format!("bindings_{}.json", t.controller_type));
                if std::fs::create_dir_all(&dir).and_then(|()| std::fs::write(&file, &t.json)).is_err() {
                    report.notes.push(format!("{label} bindings couldn't be saved"));
                    continue;
                }
                report.bindings.push(format!("{label}: {}", t.bound.join(", ")));
                if !t.dropped.is_empty() {
                    report.not_imported.push(format!("{label} bindings with no RSOverlay action: {}", t.dropped.join(", ")));
                }
            }
            Err(e) => report.notes.push(format!("{label} bindings skipped: {e}")),
        }
    }
    if !report.bindings.is_empty() {
        install_imported(&targets.steamvr_dir);
    }
    report
}

// ───────────────────────────── tests ─────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    /// Synthesised settings in the shape XSOverlay writes (made-up values).
    pub const SETTINGS: &str = r##"{
        "VersionNumber": 680, "DominantHand": 1, "KeyboardOpacity": 0.6, "KeyboardTypingSounds": true,
        "DoubleClickDelay": 0.45, "AutomaticMouseControl": false, "HapticsStrength": 0.5, "PointerScale": 1.5,
        "ScrollSpeed": 0.75, "OverlayClipAngle": 45, "OverlayDefaultOpacity": 0.8, "OverlayDefaultMinFPS": 20,
        "OverlayDefaultMaxFPS": 60, "ForceHigherQualityOverlays": true, "BlockInputToBackgroundApplication": true,
        "HideWristOverlay": true, "WristOpacity": 0.9, "ContinentalTimeFormat": true, "MediaThemeing": false,
        "LowBatterySound": false, "LowBatteryWarningPercent": 30, "DiscordRichPresence": false,
        "AccentColor": {"r": 1.0, "g": 0.5, "b": 0.0, "a": 1.0},
        "NightLight": true, "NightLightSchedule": true, "NightLightIntensity": 0.4,
        "NightLightStartHour": 9, "NightLightStartAMPM": true, "NightLightEndHour": 7, "NightLightEndAMPM": false,
        "NotificationOffsets": {"x": 0.1, "y": -0.2, "z": 0.8}, "NotificationScale": 0.3,
        "WristOffsets": {"x": 0.1, "y": 0.2, "z": 0.3}, "AllowAdminPermissions": true, "SomethingNew": [1, 2]
    }"##;

    /// A Steam-style binding file the way SteamVR saves a user's choice
    /// for an Index controller (made-up choices).
    pub fn knuckles_profile() -> String {
        json!({
            "app_key": XSO_APP_KEY, "controller_type": "knuckles", "action_manifest_version": 1,
            "bindings": {
                "/actions/xsoverlay": { "sources": [
                    {"path": "/user/hand/left/input/trigger", "mode": "trigger", "inputs": {
                        "click": {"output": "/actions/xsoverlay/in/triggerclickleft"}, "pull": {"output": "/actions/xsoverlay/in/triggerdepthleft"}}},
                    {"path": "/user/hand/right/input/trigger", "mode": "trigger", "inputs": {
                        "click": {"output": "/actions/xsoverlay/in/triggerclickright"}, "pull": {"output": "/actions/xsoverlay/in/triggerdepthright"}}},
                    {"path": "/user/hand/left/input/thumbstick", "mode": "joystick", "inputs": {"position": {"output": "/actions/xsoverlay/in/thumbstickposleft"}}},
                    {"path": "/user/hand/right/input/thumbstick", "mode": "joystick", "inputs": {"position": {"output": "/actions/xsoverlay/in/thumbstickposright"}}},
                    {"path": "/user/hand/left/input/grip", "mode": "force_sensor", "inputs": {"force": {"output": "/actions/xsoverlay/in/grabwindowleft"}}},
                    {"path": "/user/hand/right/input/grip", "mode": "force_sensor", "inputs": {"force": {"output": "/actions/xsoverlay/in/grabwindowright"}}},
                    {"path": "/user/hand/right/input/thumbstick", "mode": "joystick", "inputs": {"position": {"output": "/actions/xsoverlay/in/pushpull"}}},
                    {"path": "/user/hand/right/input/thumbstick", "mode": "joystick", "inputs": {"position": {"output": "/actions/xsoverlay/in/scroll"}}},
                    {"path": "/user/hand/right/input/a", "mode": "button", "inputs": {"double": {"output": "/actions/xsoverlay/in/toggleeditmode"}}},
                    {"path": "/user/hand/left/input/trackpad", "mode": "button", "inputs": {"click": {"output": "/actions/xsoverlay/in/rightclick"}}},
                    {"path": "/user/hand/left/input/trackpad", "mode": "dpad", "parameters": {"sub_mode": "touch"}, "inputs": {
                        "north": {"output": "/actions/xsoverlay/in/middleclickmodifier"}, "south": {"output": "/actions/xsoverlay/in/rightclickmodifer"}}},
                    {"path": "/user/hand/left/input/b", "mode": "button", "inputs": {"click": {"output": "/actions/xsoverlay/in/recenterwindowspace"}}},
                    {"path": "/user/hand/left/input/trackpad", "mode": "trackpad", "inputs": {"position": {"output": "/actions/xsoverlay/in/trackpadposleft"}}}
                ], "haptics": [], "poses": [], "skeleton": [] },
                "/actions/other": { "sources": [{"path": "/user/hand/left/input/trigger", "mode": "button", "inputs": {"click": {"output": "/actions/other/in/x"}}}] }
            }
        })
        .to_string()
    }

    fn sources_of(t: &Translated) -> Vec<Value> {
        let v: Value = serde_json::from_str(&t.json).unwrap();
        v["bindings"]["/actions/rsoverlay"]["sources"].as_array().unwrap().clone()
    }

    fn find<'a>(s: &'a [Value], path: &str, mode: &str) -> Vec<&'a Value> {
        s.iter().filter(|x| x["path"] == path && x["mode"] == mode).collect()
    }

    #[test]
    fn settings_map_onto_rsoverlays_config() {
        let mut cfg = Config::default();
        let mut r = Report::default();
        import_settings(SETTINGS, &mut cfg, None, &mut r);
        assert!(cfg.vr.left_handed);
        assert_eq!(cfg.vr.keyboard_opacity, 0.6);
        assert!(cfg.vr.typing_sounds);
        assert_eq!(cfg.vr.double_click_s, 0.45);
        assert!(!cfg.vr.mouse_follows_laser);
        assert_eq!(cfg.vr.haptics, 0.5);
        assert_eq!(cfg.vr.pointer_size, 1.5);
        assert_eq!(cfg.vr.scroll_speed, 1.5);
        assert_eq!(cfg.vr.clip_angle, 45.0);
        assert_eq!(cfg.placement.opacity, 0.8);
        assert_eq!(cfg.vr.background_fps, 20.0);
        assert_eq!(cfg.vr.render_scale, 1.5);
        assert!(cfg.vr.block_game_input && cfg.vr.hide_wrist);
        assert_eq!(cfg.vr.wrist_opacity, 0.9);
        assert_eq!(cfg.appearance.clock_format, "24h");
        assert!(!cfg.vr.media_theme && !cfg.appearance.battery_sound && !cfg.appearance.discord_presence);
        assert_eq!(cfg.appearance.battery_warn_pct, 30);
        assert_eq!(cfg.appearance.accent_hex, "#FF8000");
        assert_eq!((cfg.night_light.mode.as_str(), cfg.night_light.strength, cfg.night_light.start_hour, cfg.night_light.end_hour), ("scheduled", 0.4, 21, 7));
        assert_eq!((cfg.notifications.offset_y, cfg.notifications.distance_m), (-0.2, 0.8));
        // Not carried over, and said so; admin is never switched on.
        assert!(!cfg.vr.run_as_admin);
        assert!(r.not_imported.iter().any(|l| l.contains("Run as administrator")));
        assert!(r.not_imported.iter().any(|l| l.contains("Wrist position")));
        assert!(r.settings.iter().any(|l| l == "Laser hand: Left"));
    }

    #[test]
    fn missing_unknown_and_mistyped_fields_are_ignored() {
        let mut cfg = Config::default();
        let mut r = Report::default();
        import_settings(r#"{"Mystery": 1, "HapticsStrength": "loud", "DominantHand": null, "AccentColor": {"r": 1}, "OverlayClipAngle": 500}"#, &mut cfg, None, &mut r);
        let mut want = Config::default();
        want.vr.clip_angle = 90.0; // clamped, the one valid number
        assert_eq!(cfg, want);
        assert_eq!(r.settings.len(), 1);
        let mut r = Report::default();
        import_settings("not json", &mut cfg, None, &mut r);
        import_settings("[1,2]", &mut cfg, None, &mut r);
        assert_eq!(cfg, want);
        assert_eq!(r.notes.len(), 1);
    }

    #[test]
    fn defaults_for_hands_and_flags_that_arent_on_stay_put() {
        let mut cfg = Config::default();
        let mut r = Report::default();
        import_settings(r#"{"DominantHand": 0, "ContinentalTimeFormat": false, "ForceHigherQualityOverlays": false, "NightLight": false}"#, &mut cfg, None, &mut r);
        assert!(!cfg.vr.left_handed);
        assert_eq!(cfg.appearance.clock_format, "system", "12 h in XSOverlay doesn't override Windows' clock");
        assert_eq!(cfg.vr.render_scale, 1.0);
        assert_eq!(cfg.night_light.mode, "off");
    }

    #[test]
    fn wrist_background_is_copied_and_only_images() {
        let tmp = std::env::temp_dir().join(format!("rso-xso-bg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let img = tmp.join("space.png");
        std::fs::write(&img, b"png").unwrap();
        let mut cfg = Config::default();
        let mut r = Report::default();
        let json = format!(r#"{{"PathToWristBackgroundTheme": {}}}"#, serde_json::to_string(img.to_str().unwrap()).unwrap());
        import_settings(&json, &mut cfg, Some(&tmp.join("backgrounds")), &mut r);
        assert_eq!(cfg.appearance.wrist_background, "space.png");
        assert!(tmp.join("backgrounds").join("space.png").is_file());
        let mut cfg2 = Config::default();
        import_settings(r#"{"PathToWristBackgroundTheme": "C:\\nowhere\\x.png"}"#, &mut cfg2, Some(&tmp.join("b2")), &mut r);
        assert_eq!(cfg2.appearance.wrist_background, "");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn knuckles_bindings_become_rsoverlay_actions() {
        let t = translate_profile(&knuckles_profile(), "knuckles").unwrap();
        assert_eq!(t.controller_type, "knuckles");
        let s = sources_of(&t);
        // Triggers keep click + pull in one source.
        let trig = find(&s, "/user/hand/left/input/trigger", "trigger");
        assert_eq!(trig.len(), 1);
        assert_eq!(trig[0]["inputs"]["click"]["output"], "/actions/rsoverlay/in/click");
        assert_eq!(trig[0]["inputs"]["pull"]["output"], "/actions/rsoverlay/in/triggerpull");
        // Analog grab on the Index grip becomes RSOverlay's grab mode.
        let grab = find(&s, "/user/hand/right/input/grip", "grab");
        assert_eq!(grab.len(), 1);
        assert_eq!(grab[0]["inputs"]["grab"]["output"], "/actions/rsoverlay/in/grab");
        assert_eq!(grab[0]["parameters"]["force_hold_threshold"], "0.35");
        // Scroll + push/pull on the right stick collapse into one Stick; the left stick
        // (only a position stand-in) isn't bound.
        assert_eq!(find(&s, "/user/hand/right/input/thumbstick", "joystick").len(), 1);
        assert!(find(&s, "/user/hand/left/input/thumbstick", "joystick").is_empty());
        // Double-press, trackpad click, dpad modifiers with their parameters.
        assert_eq!(find(&s, "/user/hand/right/input/a", "button")[0]["inputs"]["double"]["output"], "/actions/rsoverlay/in/toggleeditmode");
        assert_eq!(find(&s, "/user/hand/left/input/trackpad", "button")[0]["inputs"]["click"]["output"], "/actions/rsoverlay/in/rightclick");
        let dpad = find(&s, "/user/hand/left/input/trackpad", "dpad");
        assert_eq!(dpad[0]["parameters"]["sub_mode"], "touch");
        assert_eq!(dpad[0]["inputs"]["south"]["output"], "/actions/rsoverlay/in/rightclickmodifier");
        assert_eq!(dpad[0]["inputs"]["north"]["output"], "/actions/rsoverlay/in/middleclickmodifier");
        // Nothing else: no other sets, no unmapped actions.
        assert!(find(&s, "/user/hand/left/input/b", "button").is_empty());
        assert!(find(&s, "/user/hand/left/input/trackpad", "trackpad").is_empty());
        assert!(t.dropped.iter().any(|d| d == "Recenter window space"));
        assert!(t.dropped.iter().any(|d| d.starts_with("Trackpad position")));
        for want in ["Click", "Trigger pull", "Grab", "Right click", "Show / hide dashboard"] {
            assert!(t.bound.iter().any(|b| b == want), "{want}");
        }
    }

    #[test]
    fn analog_grab_on_other_controllers_is_a_trigger_click() {
        let p = json!({"controller_type": "oculus_touch", "bindings": {"/actions/xsoverlay": {"sources": [
            {"path": "/user/hand/left/input/trigger", "mode": "trigger", "inputs": {"click": {"output": "/actions/xsoverlay/in/triggerclickleft"}}},
            {"path": "/user/hand/left/input/grip", "mode": "trigger", "inputs": {"pull": {"output": "/actions/xsoverlay/in/grabwindowleft"}}}
        ]}}});
        let t = translate_profile(&p.to_string(), "oculus_touch").unwrap();
        let s = sources_of(&t);
        let g = find(&s, "/user/hand/left/input/grip", "trigger");
        assert_eq!(g[0]["inputs"]["click"]["output"], "/actions/rsoverlay/in/grab");
        assert!(g[0].get("parameters").is_none());
    }

    #[test]
    fn thumbstick_position_is_used_when_scroll_isnt_bound() {
        let p = json!({"controller_type": "vive_controller", "bindings": {"/actions/xsoverlay": {"sources": [
            {"path": "/user/hand/left/input/trigger", "mode": "trigger", "inputs": {"click": {"output": "/actions/xsoverlay/in/triggerclickleft"}}},
            {"path": "/user/hand/left/input/trackpad", "mode": "joystick", "inputs": {"position": {"output": "/actions/xsoverlay/in/thumbstickposleft"}}}
        ]}}});
        let s = sources_of(&translate_profile(&p.to_string(), "vive_controller").unwrap());
        assert_eq!(find(&s, "/user/hand/left/input/trackpad", "joystick").len(), 1);
    }

    #[test]
    fn unusable_profiles_are_refused() {
        assert!(translate_profile("nope", "knuckles").is_err());
        assert!(translate_profile(r#"{"bindings": {"/actions/global": {"sources": []}}}"#, "knuckles").is_err());
        // Another app's set only, or no click: nothing to import.
        let no_click = json!({"bindings": {"/actions/xsoverlay": {"sources": [
            {"path": "/user/hand/left/input/thumbstick", "mode": "joystick", "inputs": {"position": {"output": "/actions/xsoverlay/in/scroll"}}}]}}});
        assert!(translate_profile(&no_click.to_string(), "knuckles").is_err());
        assert!(translate_profile(&knuckles_profile(), "../evil").is_ok(), "the file's own type wins over the hint");
        let bad_type = json!({"controller_type": "../x", "bindings": {"/actions/xsoverlay": {"sources": []}}});
        assert!(translate_profile(&bad_type.to_string(), "..").is_err());
    }

    #[test]
    fn paths_and_modes_from_the_file_are_checked() {
        let p = json!({"controller_type": "knuckles", "bindings": {"/actions/xsoverlay": {"sources": [
            {"path": "/user/hand/left/input/trigger", "mode": "trigger", "inputs": {"click": {"output": "/actions/xsoverlay/in/triggerclickleft"}}},
            {"path": "../../etc", "mode": "button", "inputs": {"click": {"output": "/actions/xsoverlay/in/rightclick"}}},
            {"path": "/user/hand/left/input/a", "mode": "bu\"tton", "inputs": {"click": {"output": "/actions/xsoverlay/in/middleclick"}}}
        ]}}});
        let s = sources_of(&translate_profile(&p.to_string(), "knuckles").unwrap());
        assert_eq!(s.len(), 1);
    }

    /// What SteamVR reads must be well formed: every source has a path,
    /// a mode and inputs that point at actions in RSOverlay's manifest,
    /// and the manifest lists the controller type.
    #[test]
    fn written_bindings_are_valid_for_steamvr() {
        let manifest: Value = serde_json::from_str(include_str!("../../rsoverlay-app/steamvr/actions.json")).unwrap();
        let actions: Vec<String> = manifest["actions"].as_array().unwrap().iter().map(|a| a["name"].as_str().unwrap().to_ascii_lowercase()).collect();
        let t = translate_profile(&knuckles_profile(), "knuckles").unwrap();
        let v: Value = serde_json::from_str(&t.json).unwrap();
        assert_eq!(v["controller_type"], "knuckles");
        let set = &v["bindings"]["/actions/rsoverlay"];
        let mut outs = 0;
        for s in set["sources"].as_array().unwrap() {
            assert!(s["path"].as_str().unwrap().starts_with("/user/hand/"));
            assert!(!s["mode"].as_str().unwrap().is_empty());
            for (_, i) in s["inputs"].as_object().unwrap() {
                assert!(actions.contains(&i["output"].as_str().unwrap().to_string()), "{i}");
                outs += 1;
            }
        }
        assert!(outs > 8);
        for k in ["haptics", "poses"] {
            for h in set[k].as_array().unwrap() {
                assert!(actions.contains(&h["output"].as_str().unwrap().to_string()));
            }
        }
    }

    fn temp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rso-xso-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// A fake Steam + XSOverlay on disk: one workshop-chosen binding, one
    /// `file:///` one, an unchosen default that must be ignored.
    fn fake_steam(root: &Path) -> Dirs {
        let steam = root.join("Steam");
        let lib2 = root.join("Lib2");
        std::fs::create_dir_all(steam.join("config")).unwrap();
        let ws = lib2.join("steamapps/workshop/content/250820/4242");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::write(ws.join("1_legacy.bin"), knuckles_profile()).unwrap();
        let file_binding = root.join("my bindings.json");
        let touch = knuckles_profile().replace("knuckles", "oculus_touch");
        std::fs::write(&file_binding, touch).unwrap();
        let url = format!("file:///{}", file_binding.to_string_lossy().replace('\\', "/").replace(' ', "%20"));
        let vrs = json!({
            XSO_APP_KEY: {
                "knuckles_250820_CurrentURL_steamvrinput": "vr-input-workshop://4242",
                "knuckles_250820_PreviousURL_steamvrinput": "vr-input-workshop://1",
                "oculus_touch_250820_CurrentURL_steamvrinput": url,
                "vive_controller_250820_CurrentURL_steamvrinput": "vr-input-workshop://999999",
                "frame_controller_250820_NeedToUpdateAutosave_steamvrinput": false
            },
            "steam.app.438100": { "knuckles_250820_CurrentURL_steamvrinput": "vr-input-workshop://4242" }
        });
        std::fs::write(steam.join("config/steamvr.vrsettings"), vrs.to_string()).unwrap();
        let settings = root.join("overlaySettings.json");
        std::fs::write(&settings, SETTINGS).unwrap();
        Dirs { settings_file: Some(settings), steam_root: Some(steam), libraries: vec![root.join("Steam"), lib2] }
    }

    #[test]
    fn finds_what_the_user_chose_in_steamvr() {
        let root = temp("find");
        let dirs = fake_steam(&root);
        let src = read_source(&dirs);
        assert!(src.settings.is_some());
        let types: Vec<&str> = src.profiles.iter().map(|p| p.controller_type.as_str()).collect();
        assert_eq!(types, ["knuckles", "oculus_touch"], "unresolvable and unchosen entries are skipped");
        assert_eq!(src.summary(), "settings and controller bindings (Index, Touch)");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn no_xsoverlay_means_nothing_to_offer() {
        let root = temp("none");
        let src = read_source(&Dirs { settings_file: Some(root.join("missing.json")), steam_root: Some(root.join("NoSteam")), libraries: vec![] });
        assert!(src.is_empty());
        assert!(read_source(&Dirs::default()).is_empty());
        // A corrupt settings file isn't an installation either.
        std::fs::write(root.join("bad.json"), "{{{").unwrap();
        assert!(read_source(&Dirs { settings_file: Some(root.join("bad.json")), ..Default::default() }).is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_full_import_writes_config_backup_and_bindings() {
        let root = temp("run");
        let dirs = fake_steam(&root);
        let steamvr = root.join("RSO/steamvr");
        std::fs::create_dir_all(&steamvr).unwrap();
        // RSOverlay's own manifest, as written at start.
        std::fs::write(steamvr.join("actions.json"), include_str!("../../rsoverlay-app/steamvr/actions.json")).unwrap();
        std::fs::write(steamvr.join("bindings_knuckles.json"), include_str!("../../rsoverlay-app/steamvr/bindings_knuckles.json")).unwrap();
        let config_path = root.join("RSO/config.toml");
        Config::default().save(&config_path).unwrap();
        let before = std::fs::read_to_string(&config_path).unwrap();

        let mut cfg = Config::default();
        let targets = Targets { config_path: config_path.clone(), steamvr_dir: steamvr.clone(), backgrounds_dir: root.join("RSO/backgrounds") };
        let r = run_import(&read_source(&dirs), &mut cfg, &targets);

        assert!(cfg.vr.left_handed);
        assert_eq!(std::fs::read_to_string(r.backup.as_ref().unwrap()).unwrap(), before, "backup is the config as it was");
        assert_eq!(r.bindings.len(), 2);
        assert!(r.bindings[0].starts_with("Index: Click"));
        // The imported file replaced RSOverlay's default for that type, and
        // a type RSOverlay has no default for is listed in the manifest
        // (here: touch was never written, so it's new).
        let k: Value = serde_json::from_str(&std::fs::read_to_string(steamvr.join("bindings_knuckles.json")).unwrap()).unwrap();
        assert_eq!(k["name"], "RSOverlay (imported from XSOverlay)");
        let m: Value = serde_json::from_str(&std::fs::read_to_string(steamvr.join("actions.json")).unwrap()).unwrap();
        let listed: Vec<&str> = m["default_bindings"].as_array().unwrap().iter().map(|d| d["controller_type"].as_str().unwrap()).collect();
        assert_eq!(listed.iter().filter(|t| **t == "oculus_touch").count(), 1);
        assert!(steamvr.join("bindings_oculus_touch.json").is_file());
        // Installing again (every RSOverlay start) doesn't duplicate entries.
        install_imported(&steamvr);
        let m2: Value = serde_json::from_str(&std::fs::read_to_string(steamvr.join("actions.json")).unwrap()).unwrap();
        assert_eq!(m, m2);
        // XSOverlay's own files are untouched.
        assert_eq!(std::fs::read_to_string(dirs.settings_file.as_ref().unwrap()).unwrap(), SETTINGS);
        // Forgetting leaves nothing to re-install.
        forget_imported_bindings(&steamvr);
        assert!(!imported_dir(&steamvr).exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn library_folders_and_urls_parse() {
        let vdf = "\"libraryfolders\"\n{\n\t\"0\"\n\t{\n\t\t\"path\"\t\t\"C:\\\\Program Files (x86)\\\\Steam\"\n\t\t\"label\"\t\t\"\"\n\t}\n\t\"1\"\n\t{\n\t\t\"path\"\t\t\"F:\\\\SteamLibrary\"\n\t}\n}";
        assert_eq!(parse_library_paths(vdf), [PathBuf::from(r"C:\Program Files (x86)\Steam"), PathBuf::from(r"F:\SteamLibrary")]);
        assert_eq!(percent_decode("C:/Program%20Files%20%28x86%29/a%2"), "C:/Program Files (x86)/a%2");
        let c = chosen_bindings(r#"{"steam.overlay.1173510": {"frame_controller_250820_CurrentURL_steamvrinput": "vr-input-workshop://7", "x_CurrentURL_steamvrinput": "y", "knuckles_250820_PreviousURL_steamvrinput": "z"}}"#);
        assert_eq!(c, [("frame_controller".to_string(), "vr-input-workshop://7".to_string())]);
        assert!(chosen_bindings("{}").is_empty() && chosen_bindings("nope").is_empty());
    }

    /// Reads this PC's real XSOverlay files (read-only) and prints what an
    /// import would do. `cargo test -p rsoverlay-core real_machine -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn real_machine() {
        let src = read_source(&Dirs::detect());
        println!("found: {}", if src.is_empty() { "nothing".into() } else { src.summary() });
        let mut cfg = Config::default();
        let mut r = Report::default();
        if let Some(s) = &src.settings {
            import_settings(s, &mut cfg, None, &mut r);
        }
        for p in &src.profiles {
            match translate_profile(&p.json, &p.controller_type) {
                Ok(t) => println!("{}: bound {:?}, dropped {:?}
{}", p.controller_type, t.bound, t.dropped, t.json),
                Err(e) => println!("{}: skipped ({e})", p.controller_type),
            }
        }
        println!("{r:#?}");
    }
}
