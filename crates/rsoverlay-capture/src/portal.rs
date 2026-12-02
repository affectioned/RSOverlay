//! The pure parts of the XDG desktop portal ScreenCast / RemoteDesktop
//! flow, used by Linux desktop and window capture: what the portal's
//! answers mean, the options we send, the saved restore tokens, and how a
//! point on a mirror panel becomes a point on the shared stream.
//!
//! Nothing here talks to D-Bus (see `linux.rs`), so it builds and is
//! tested on every platform.

use serde::{Deserialize, Serialize};
use std::path::Path;

/// `org.freedesktop.portal.ScreenCast` source types (bit mask).
pub const SOURCE_MONITOR: u32 = 1;
pub const SOURCE_WINDOW: u32 = 2;
pub const SOURCE_VIRTUAL: u32 = 4;

/// ScreenCast cursor modes (bit mask of what the portal offers; one value
/// is sent back).
pub const CURSOR_HIDDEN: u32 = 1;
pub const CURSOR_EMBEDDED: u32 = 2;
pub const CURSOR_METADATA: u32 = 4;

/// `persist_mode`: remember the choice until the user revokes it.
pub const PERSIST_UNTIL_REVOKED: u32 = 2;

/// RemoteDesktop device types (bit mask).
pub const DEVICE_KEYBOARD: u32 = 1;
pub const DEVICE_POINTER: u32 = 2;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum SourceKind {
    Monitor,
    Window,
    Virtual,
}

impl SourceKind {
    /// From a stream's `source_type`. A portal that doesn't say is taken
    /// as a monitor (the first portals only shared those).
    pub fn from_portal(v: Option<u32>) -> Self {
        match v {
            Some(SOURCE_WINDOW) => Self::Window,
            Some(SOURCE_VIRTUAL) => Self::Virtual,
            _ => Self::Monitor,
        }
    }
}

/// One stream the portal granted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StreamInfo {
    /// PipeWire node to connect to.
    pub node_id: u32,
    pub kind: SourceKind,
    /// Position in the compositor's logical space (monitors).
    pub position: Option<(i32, i32)>,
    /// Logical size: the coordinate space `NotifyPointerMotionAbsolute`
    /// uses (the frames themselves may be larger on a scaled output).
    pub size: Option<(u32, u32)>,
    /// The portal's own stable id for the source, when it has one.
    pub id: Option<String>,
}

impl StreamInfo {
    /// From the parts of a `Start` response entry `(u, a{sv})`.
    pub fn from_parts(node_id: u32, source_type: Option<u32>, position: Option<(i32, i32)>, size: Option<(i32, i32)>, id: Option<String>) -> Self {
        Self {
            node_id,
            kind: SourceKind::from_portal(source_type),
            position,
            size: size.filter(|s| s.0 > 0 && s.1 > 0).map(|s| (s.0 as u32, s.1 as u32)),
            id: id.filter(|s| !s.is_empty()),
        }
    }
}

/// Which cursor mode to ask for. The cursor painted into the picture is
/// the only one RSOverlay can show as is, so that wins; failing it, hide
/// the cursor rather than guess from metadata.
pub fn pick_cursor_mode(available: u32) -> u32 {
    if available & CURSOR_EMBEDDED != 0 {
        CURSOR_EMBEDDED
    } else {
        CURSOR_HIDDEN
    }
}

/// The source types to offer in the portal's picker: monitors and windows
/// when it has them (both, so one dialog covers "Add window / desktop").
/// 0 when it offers neither.
pub fn pick_source_types(available: u32) -> u32 {
    available & (SOURCE_MONITOR | SOURCE_WINDOW)
}

/// Running inside SteamOS's gamescope session (a Steam Frame): there is
/// no desktop portal there and nothing to share, so capture says so.
/// `env` reads the environment.
pub fn in_gamescope(env: impl Fn(&str) -> Option<String>) -> bool {
    env("XDG_CURRENT_DESKTOP").is_some_and(|d| d.eq_ignore_ascii_case("gamescope")) || env("GAMESCOPE_WAYLAND_DISPLAY").is_some_and(|d| !d.is_empty())
}

/// Why a portal `Response` code isn't success (`None` = success).
pub fn response_error(code: u32) -> Option<&'static str> {
    match code {
        0 => None,
        1 => Some("cancelled"),
        _ => Some("the portal ended the request"),
    }
}

/// The object path a portal request will answer on, so the `Response`
/// signal can be matched before the call is made (the race the portal
/// documentation warns about). `unique_name` is the bus connection's
/// (":1.42").
pub fn request_path(unique_name: &str, token: &str) -> String {
    format!("/org/freedesktop/portal/desktop/request/{}/{}", sender_part(unique_name), token)
}

/// The session handle a `session_handle_token` produces.
pub fn session_path(unique_name: &str, token: &str) -> String {
    format!("/org/freedesktop/portal/desktop/session/{}/{}", sender_part(unique_name), token)
}

fn sender_part(unique_name: &str) -> String {
    unique_name.trim_start_matches(':').replace('.', "_")
}

/// Only letters, digits and underscores are valid in a handle token.
pub fn token(prefix: &str, n: u32) -> String {
    let clean: String = prefix.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
    format!("{clean}_{n}")
}

/// Portal interface versions we need: persistence (restore tokens) came
/// with RemoteDesktop 2 and ScreenCast 4.
pub fn can_persist(screencast_version: u32, remote_desktop_version: Option<u32>) -> bool {
    screencast_version >= 4 && remote_desktop_version.is_none_or(|v| v >= 2)
}

// --- saved choices -------------------------------------------------------

/// A saved portal grant: the token the compositor gave for what the user
/// picked, and how it was labelled.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedGrant {
    pub token: String,
    /// What it holds, for logs and Settings ("2 screens").
    pub label: String,
    /// Windows can't be re-shared without asking if they are gone, so only
    /// grants made of monitors are restored silently at start-up.
    pub monitors_only: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GrantStore {
    #[serde(default)]
    pub grants: Vec<SavedGrant>,
}

/// More saved grants than anyone has screens.
const MAX_GRANTS: usize = 8;

impl GrantStore {
    /// An unreadable or missing file is an empty store.
    pub fn load(path: &Path) -> Self {
        std::fs::read_to_string(path).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let json = serde_json::to_string_pretty(self).map_err(std::io::Error::other)?;
        std::fs::write(path, json)
    }

    /// Record a grant after the portal handed out `new_token`. A grant
    /// made by restoring `old_token` replaces that one (tokens are
    /// single-use on some portals); an empty token saves nothing.
    pub fn remember(&mut self, old_token: Option<&str>, new_token: &str, label: &str, monitors_only: bool) {
        if let Some(old) = old_token {
            self.grants.retain(|g| g.token != old);
        }
        if new_token.is_empty() {
            return;
        }
        self.grants.retain(|g| g.token != new_token);
        self.grants.push(SavedGrant { token: new_token.to_string(), label: label.to_string(), monitors_only });
        let extra = self.grants.len().saturating_sub(MAX_GRANTS);
        self.grants.drain(..extra);
    }

    /// Drop a token the portal no longer accepts.
    pub fn forget(&mut self, token: &str) {
        self.grants.retain(|g| g.token != token);
    }

    /// The grants to restore without asking the user anything.
    pub fn silent(&self) -> Vec<SavedGrant> {
        self.grants.iter().filter(|g| g.monitors_only).cloned().collect()
    }
}

/// "2 screens", "1 window", "1 screen and 2 windows".
pub fn describe(streams: &[StreamInfo]) -> String {
    let screens = streams.iter().filter(|s| s.kind != SourceKind::Window).count();
    let windows = streams.len() - screens;
    let part = |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
    match (screens, windows) {
        (0, 0) => "nothing".to_string(),
        (s, 0) => part(s, "screen", "screens"),
        (0, w) => part(w, "window", "windows"),
        (s, w) => format!("{} and {}", part(s, "screen", "screens"), part(w, "window", "windows")),
    }
}

// --- pointer mapping ------------------------------------------------------

/// Where a pixel of the mirror texture is on the stream, in the logical
/// coordinates `NotifyPointerMotionAbsolute` takes. `(px, py)` is the
/// pixel of the whole captured picture (the crop already undone, as
/// `CropRect::to_source_px` gives it); the picture is `tex` pixels, the
/// stream `logical` units. Pixel centres, so the last pixel lands inside.
pub fn stream_point(px: i32, py: i32, tex: (u32, u32), logical: (u32, u32)) -> (f64, f64) {
    let axis = |p: i32, t: u32, l: u32| {
        let t = t.max(1) as f64;
        let p = (p.max(0) as f64 + 0.5).min(t);
        (p / t * l.max(1) as f64).min((l.max(1) - 1) as f64 + 0.999)
    };
    (axis(px, tex.0, logical.0), axis(py, tex.1, logical.1))
}

/// A point of the stream as a fraction of the whole desktop, for the
/// uinput absolute pointer (`0..=1` on both axes). `desktop` is the
/// bounding box `(x, y, w, h)` of every monitor the compositor reported.
pub fn desktop_fraction(stream_pos: (i32, i32), point: (f64, f64), desktop: (i32, i32, u32, u32)) -> (f64, f64) {
    let f = |origin: i32, p: f64, d0: i32, dl: u32| (((origin - d0) as f64 + p) / dl.max(1) as f64).clamp(0.0, 1.0);
    (f(stream_pos.0, point.0, desktop.0, desktop.2), f(stream_pos.1, point.1, desktop.1, desktop.3))
}

/// Bounding box `(x, y, w, h)` of the monitors that have a position and a
/// size; `None` when none do.
pub fn desktop_bounds(streams: &[StreamInfo]) -> Option<(i32, i32, u32, u32)> {
    let mut b: Option<(i32, i32, i32, i32)> = None;
    for s in streams.iter().filter(|s| s.kind == SourceKind::Monitor) {
        let (Some((x, y)), Some((w, h))) = (s.position, s.size) else { continue };
        let (x1, y1) = (x + w as i32, y + h as i32);
        b = Some(match b {
            None => (x, y, x1, y1),
            Some((a, bb, c, d)) => (a.min(x), bb.min(y), c.max(x1), d.max(y1)),
        });
    }
    b.map(|(x0, y0, x1, y1)| (x0, y0, (x1 - x0) as u32, (y1 - y0) as u32))
}

/// Linux evdev button codes the portal's `NotifyPointerButton` takes.
pub const BTN_LEFT: i32 = 0x110;
pub const BTN_RIGHT: i32 = 0x111;
pub const BTN_MIDDLE: i32 = 0x112;

/// Wheel units (120 = one notch, positive = away from the user / up on
/// Windows) as the portal's smooth scroll `(dx, dy)`: positive `dy` is
/// down and positive `dx` right, 15 px per notch.
pub fn scroll_delta(delta: i32, horizontal: bool) -> (f64, f64) {
    const PX_PER_NOTCH: f64 = 15.0;
    let px = delta as f64 / 120.0 * PX_PER_NOTCH;
    if horizontal {
        (px, 0.0)
    } else {
        (0.0, -px)
    }
}

/// One pointer event on its way to the portal.
#[derive(Copy, Clone, Debug, PartialEq)]
pub enum PointerOp {
    /// Absolute move on a stream (PipeWire node), in stream units.
    Motion { node: u32, x: f64, y: f64 },
    Button { code: i32, down: bool },
    Axis { dx: f64, dy: f64 },
}

/// Drop moves that a later move (with nothing between) supersedes, so a
/// busy laser can't build a backlog of D-Bus calls. Buttons and scrolls
/// are never dropped or reordered.
pub fn coalesce(ops: Vec<PointerOp>) -> Vec<PointerOp> {
    let mut out: Vec<PointerOp> = Vec::with_capacity(ops.len());
    for op in ops {
        if let (PointerOp::Motion { .. }, Some(PointerOp::Motion { .. })) = (&op, out.last()) {
            out.pop();
        }
        out.push(op);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_last_of_a_run_of_moves_is_sent() {
        let m = |x| PointerOp::Motion { node: 1, x, y: 0.0 };
        let b = PointerOp::Button { code: BTN_LEFT, down: true };
        assert_eq!(coalesce(vec![m(1.0), m(2.0), m(3.0), b, m(4.0), m(5.0)]), vec![m(3.0), b, m(5.0)]);
        assert_eq!(coalesce(vec![b, b]), vec![b, b]);
        assert!(coalesce(vec![]).is_empty());
    }

    #[test]
    fn source_types_map_and_default_to_monitor() {
        assert_eq!(SourceKind::from_portal(Some(2)), SourceKind::Window);
        assert_eq!(SourceKind::from_portal(Some(4)), SourceKind::Virtual);
        assert_eq!(SourceKind::from_portal(Some(1)), SourceKind::Monitor);
        assert_eq!(SourceKind::from_portal(None), SourceKind::Monitor);
    }

    #[test]
    fn a_stream_entry_is_parsed_with_its_geometry() {
        let s = StreamInfo::from_parts(57, Some(1), Some((1920, 0)), Some((2560, 1440)), Some("DP-2".into()));
        assert_eq!(s.node_id, 57);
        assert_eq!(s.kind, SourceKind::Monitor);
        assert_eq!(s.position, Some((1920, 0)));
        assert_eq!(s.size, Some((2560, 1440)));
        assert_eq!(s.id.as_deref(), Some("DP-2"));
        // A window with no usable size or id.
        let w = StreamInfo::from_parts(9, Some(2), None, Some((0, -1)), Some(String::new()));
        assert_eq!((w.kind, w.size, w.id), (SourceKind::Window, None, None));
    }

    #[test]
    fn the_embedded_cursor_is_preferred() {
        assert_eq!(pick_cursor_mode(CURSOR_HIDDEN | CURSOR_EMBEDDED | CURSOR_METADATA), CURSOR_EMBEDDED);
        assert_eq!(pick_cursor_mode(CURSOR_HIDDEN | CURSOR_METADATA), CURSOR_HIDDEN);
        assert_eq!(pick_cursor_mode(0), CURSOR_HIDDEN);
    }

    #[test]
    fn the_picker_offers_monitors_and_windows_only() {
        assert_eq!(pick_source_types(7), 3);
        assert_eq!(pick_source_types(1), 1);
        assert_eq!(pick_source_types(4), 0);
    }

    #[test]
    fn gamescope_is_recognised_from_the_environment() {
        let env = |pairs: &'static [(&'static str, &'static str)]| move |k: &str| pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string());
        assert!(in_gamescope(env(&[("XDG_CURRENT_DESKTOP", "gamescope")])));
        assert!(in_gamescope(env(&[("GAMESCOPE_WAYLAND_DISPLAY", "gamescope-0")])));
        assert!(!in_gamescope(env(&[("XDG_CURRENT_DESKTOP", "GNOME"), ("GAMESCOPE_WAYLAND_DISPLAY", "")])));
    }

    #[test]
    fn response_codes() {
        assert_eq!(response_error(0), None);
        assert_eq!(response_error(1), Some("cancelled"));
        assert!(response_error(2).is_some());
    }

    #[test]
    fn request_paths_follow_the_portal_convention() {
        assert_eq!(request_path(":1.42", "rso_req_3"), "/org/freedesktop/portal/desktop/request/1_42/rso_req_3");
        assert_eq!(session_path(":1.7", "rso_s"), "/org/freedesktop/portal/desktop/session/1_7/rso_s");
        assert_eq!(token("rso req", 3), "rso_req_3");
    }

    #[test]
    fn persistence_needs_new_enough_portals() {
        assert!(can_persist(5, Some(2)));
        assert!(can_persist(4, None));
        assert!(!can_persist(3, Some(2)));
        assert!(!can_persist(5, Some(1)));
    }

    #[test]
    fn the_store_replaces_a_used_token_and_caps_its_size() {
        let mut s = GrantStore::default();
        s.remember(None, "a", "1 screen", true);
        s.remember(None, "b", "1 window", false);
        assert_eq!(s.silent().len(), 1);
        // Restoring "a" gave "a2": the old token goes.
        s.remember(Some("a"), "a2", "1 screen", true);
        assert_eq!(s.grants.iter().map(|g| g.token.as_str()).collect::<Vec<_>>(), ["b", "a2"]);
        // An empty token (portal without persistence) saves nothing but
        // still retires the old one.
        s.remember(Some("b"), "", "", false);
        assert_eq!(s.grants.len(), 1);
        for i in 0..20 {
            s.remember(None, &format!("t{i}"), "x", true);
        }
        assert_eq!(s.grants.len(), MAX_GRANTS);
        assert_eq!(s.grants.last().unwrap().token, "t19");
        s.forget("t19");
        assert!(s.grants.iter().all(|g| g.token != "t19"));
    }

    #[test]
    fn the_store_round_trips_and_survives_garbage() {
        let dir = std::env::temp_dir().join(format!("rso-portal-{}", std::process::id()));
        let path = dir.join("portal.json");
        let mut s = GrantStore::default();
        s.remember(None, "tok", "2 screens", true);
        s.save(&path).unwrap();
        assert_eq!(GrantStore::load(&path), s);
        std::fs::write(&path, "{ not json").unwrap();
        assert_eq!(GrantStore::load(&path), GrantStore::default());
        assert_eq!(GrantStore::load(&dir.join("missing.json")), GrantStore::default());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn grants_are_described_in_words() {
        let m = |n| StreamInfo::from_parts(n, Some(1), None, None, None);
        let w = |n| StreamInfo::from_parts(n, Some(2), None, None, None);
        assert_eq!(describe(&[m(1)]), "1 screen");
        assert_eq!(describe(&[m(1), m(2)]), "2 screens");
        assert_eq!(describe(&[w(1)]), "1 window");
        assert_eq!(describe(&[m(1), w(2), w(3)]), "1 screen and 2 windows");
        assert_eq!(describe(&[]), "nothing");
    }

    #[test]
    fn pixels_map_to_stream_points() {
        // A 2x scaled output: 3840x2160 frames, 1920x1080 logical.
        let (x, y) = stream_point(0, 0, (3840, 2160), (1920, 1080));
        assert!(x < 1.0 && y < 1.0);
        let (x, y) = stream_point(1920, 1080, (3840, 2160), (1920, 1080));
        assert!((x - 960.25).abs() < 0.01 && (y - 540.25).abs() < 0.01, "{x} {y}");
        // The last pixel stays inside the stream, never on its far edge.
        let (x, y) = stream_point(3839, 2159, (3840, 2160), (1920, 1080));
        assert!(x < 1920.0 && y < 1080.0 && x > 1919.0);
        // Out-of-range pixels are clamped.
        let (x, _) = stream_point(99999, 0, (100, 100), (100, 100));
        assert!(x < 100.0);
        let (x, _) = stream_point(-5, 0, (100, 100), (100, 100));
        assert!((0.0..1.0).contains(&x));
    }

    #[test]
    fn a_cropped_panel_point_lands_on_the_right_stream_point() {
        // The right half of a 1000x500 window, 1:1 scale. The panel's
        // own centre (0.5, 0.5) is the source point (0.75, 0.5).
        let crop = rsoverlay_core::crop::CropRect::from_array([0.5, 0.0, 1.0, 1.0]);
        let (px, py) = crop.to_source_px((0.5, 0.5), 1000, 500);
        assert_eq!((px, py), (750, 250));
        let (x, y) = stream_point(px, py, (1000, 500), (1000, 500));
        assert!((x - 750.5).abs() < 0.01 && (y - 250.5).abs() < 0.01);
        // The panel's far corner is the window's last pixel, not past it.
        let (px, py) = crop.to_source_px((1.0, 1.0), 1000, 500);
        let (x, y) = stream_point(px, py, (1000, 500), (1000, 500));
        assert!(x < 1000.0 && y < 500.0 && x > 999.0 && y > 499.0);
    }

    #[test]
    fn the_uinput_fallback_maps_through_the_whole_desktop() {
        let left = StreamInfo::from_parts(1, Some(1), Some((0, 0)), Some((1920, 1080)), None);
        let right = StreamInfo::from_parts(2, Some(1), Some((1920, 0)), Some((2560, 1440)), None);
        let win = StreamInfo::from_parts(3, Some(2), Some((5, 5)), Some((100, 100)), None);
        let desk = desktop_bounds(&[left, right.clone(), win]).unwrap();
        assert_eq!(desk, (0, 0, 4480, 1440));
        // The middle of the right monitor.
        let (fx, fy) = desktop_fraction((1920, 0), (1280.0, 720.0), desk);
        assert!((fx - (3200.0 / 4480.0)).abs() < 1e-9 && (fy - 0.5).abs() < 1e-9);
        assert_eq!(desktop_bounds(&[]), None);
        // A desktop that starts left of the origin.
        let l = StreamInfo::from_parts(1, Some(1), Some((-1920, 0)), Some((1920, 1080)), None);
        assert_eq!(desktop_bounds(&[l]), Some((-1920, 0, 1920, 1080)));
        assert_eq!(desktop_fraction((-1920, 0), (0.0, 0.0), (-1920, 0, 1920, 1080)).0, 0.0);
    }

    #[test]
    fn the_wheel_scrolls_the_way_the_portal_expects() {
        // Windows: positive = up. Portal: positive dy = down.
        assert_eq!(scroll_delta(120, false), (0.0, -15.0));
        assert_eq!(scroll_delta(-60, false), (0.0, 7.5));
        assert_eq!(scroll_delta(120, true), (15.0, 0.0));
    }
}
