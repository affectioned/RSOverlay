//! The pure half of talking to an X11 window manager (EWMH): building
//! the client-message payloads, reading the window properties that come
//! back, and the decisions around them (which windows to list, where a
//! resized window goes). Everything here is plain data in, data out, so
//! it is tested on any platform; `x11.rs` does the actual X requests.

// --- source ids ------------------------------------------------------------
//
// A capture source is one `isize` (the `hwnd` of a Windows window). Portal
// shares count up from 1; X11 sources live far above them.

/// Base of the ids of X11 windows (the window's X id is added).
pub const WINDOW_ID_BASE: isize = 1 << 40;
/// Base of the ids of X11 screens (the RandR monitor's index is added).
pub const MONITOR_ID_BASE: isize = 1 << 41;
/// Marks a `MonitorGeom::stream` as "an X11 source, not a PipeWire node".
pub const X11_STREAM: u32 = 0x8000_0000;

pub fn window_id(xid: u32) -> isize {
    WINDOW_ID_BASE + xid as isize
}

pub fn monitor_id(index: usize) -> isize {
    MONITOR_ID_BASE + index as isize
}

/// The X window an id stands for, when it is an X11 window id.
pub fn xid_of(id: isize) -> Option<u32> {
    (WINDOW_ID_BASE..MONITOR_ID_BASE).contains(&id).then(|| (id - WINDOW_ID_BASE) as u32)
}

/// The RandR monitor index an id stands for, when it is an X11 screen id.
pub fn monitor_index_of(id: isize) -> Option<usize> {
    (id >= MONITOR_ID_BASE).then(|| (id - MONITOR_ID_BASE) as usize)
}

/// Where the pointer is in a captured picture (`0..1` each way), packed
/// into one atomic-friendly word; all ones means "not over it".
pub const NO_CURSOR: u64 = u64::MAX;

pub fn pack_cursor(pos: Option<(f32, f32)>) -> u64 {
    match pos {
        Some((x, y)) if (0.0..1.0).contains(&x) && (0.0..1.0).contains(&y) => u64::from(x.to_bits()) << 32 | u64::from(y.to_bits()),
        _ => NO_CURSOR,
    }
}

pub fn unpack_cursor(v: u64) -> Option<(f32, f32)> {
    (v != NO_CURSOR).then(|| (f32::from_bits((v >> 32) as u32), f32::from_bits(v as u32)))
}

/// `_NET_MOVERESIZE_WINDOW` flag bits (data[0]).
pub const MR_X: u32 = 1 << 8;
pub const MR_Y: u32 = 1 << 9;
pub const MR_W: u32 = 1 << 10;
pub const MR_H: u32 = 1 << 11;
/// Who is asking (bits 12-15): 1 = a normal application, 2 = a pager /
/// taskbar-like tool. Window managers may refuse focus changes from 1.
pub const SOURCE_APP: u32 = 1;
pub const SOURCE_PAGER: u32 = 2;
/// Gravity 1 (NorthWest): x and y are where the window's frame starts.
pub const GRAVITY_NORTH_WEST: u32 = 1;

/// `_NET_WM_STATE` actions.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum StateAction {
    Remove = 0,
    Add = 1,
    Toggle = 2,
}

/// Payload of `_NET_MOVERESIZE_WINDOW`: the fields left `None` stay as
/// they are. `w` and `h` are the *client* size (inside the frame).
pub fn moveresize_data(x: Option<i32>, y: Option<i32>, w: Option<u32>, h: Option<u32>) -> [u32; 5] {
    let mut flags = GRAVITY_NORTH_WEST | (SOURCE_PAGER << 12);
    if x.is_some() {
        flags |= MR_X;
    }
    if y.is_some() {
        flags |= MR_Y;
    }
    if w.is_some() {
        flags |= MR_W;
    }
    if h.is_some() {
        flags |= MR_H;
    }
    // Coordinates travel as 32-bit two's complement.
    [flags, x.unwrap_or(0) as u32, y.unwrap_or(0) as u32, w.unwrap_or(0), h.unwrap_or(0)]
}

/// Payload of `_NET_WM_STATE`: change up to two state atoms at once.
pub fn state_data(action: StateAction, first: u32, second: u32) -> [u32; 5] {
    [action as u32, first, second, SOURCE_PAGER, 0]
}

/// Payload of `_NET_ACTIVE_WINDOW`.
pub fn active_window_data(current_active: u32) -> [u32; 5] {
    [SOURCE_PAGER, 0, current_active, 0, 0]
}

/// Frame size around the client: left, right, top, bottom
/// (`_NET_FRAME_EXTENTS`; zeros when the property is missing or short).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct Extents {
    pub left: u32,
    pub right: u32,
    pub top: u32,
    pub bottom: u32,
}

impl Extents {
    pub fn from_cardinals(v: &[u32]) -> Self {
        match v {
            [left, right, top, bottom, ..] => Self { left: *left, right: *right, top: *top, bottom: *bottom },
            _ => Self::default(),
        }
    }

    pub fn horizontal(&self) -> u32 {
        self.left + self.right
    }

    pub fn vertical(&self) -> u32 {
        self.top + self.bottom
    }
}

/// An outer (frame) size to ask for, as the client size inside the frame.
pub fn client_size_for_outer(outer_w: u32, outer_h: u32, e: Extents) -> (u32, u32) {
    (outer_w.saturating_sub(e.horizontal()).max(1), outer_h.saturating_sub(e.vertical()).max(1))
}

/// Where a window of `w` x `h` (outer size) goes: shrunk to fit the work
/// area `(left, top, right, bottom)`, kept at `at` when it fits, else
/// shifted back inside. Returns (x, y, w, h). Same rule as Windows.
pub fn place_in_work_area(work: (i32, i32, i32, i32), at: (i32, i32), w: u32, h: u32) -> (i32, i32, i32, i32) {
    let (l, t, r, b) = work;
    let w = (w as i32).min(r - l).max(1);
    let h = (h as i32).min(b - t).max(1);
    let x = at.0.clamp(l, (r - w).max(l));
    let y = at.1.clamp(t, (b - h).max(t));
    (x, y, w, h)
}

/// A rectangle `(x, y, w, h)`.
pub type Rect = (i32, i32, u32, u32);

fn overlap(a: Rect, b: Rect) -> i64 {
    let w = (a.0 as i64 + a.2 as i64).min(b.0 as i64 + b.2 as i64) - (a.0 as i64).max(b.0 as i64);
    let h = (a.1 as i64 + a.3 as i64).min(b.1 as i64 + b.3 as i64) - (a.1 as i64).max(b.1 as i64);
    if w > 0 && h > 0 {
        w * h
    } else {
        0
    }
}

/// The monitor a window mostly sits on (some monitor when none overlaps).
pub fn monitor_of(monitors: &[Rect], window: Rect) -> Option<Rect> {
    monitors.iter().copied().max_by_key(|m| overlap(*m, window))
}

/// A monitor's usable part: the monitor cut down to the desktop work area
/// (`_NET_WORKAREA`, which panels shrink) where they overlap.
pub fn usable_area(monitor: Rect, work: Option<Rect>) -> (i32, i32, i32, i32) {
    let (l, t, r, b) = (monitor.0, monitor.1, monitor.0 + monitor.2 as i32, monitor.1 + monitor.3 as i32);
    let Some(wa) = work else { return (l, t, r, b) };
    let cut = (l.max(wa.0), t.max(wa.1), r.min(wa.0 + wa.2 as i32), b.min(wa.1 + wa.3 as i32));
    if cut.2 > cut.0 && cut.3 > cut.1 {
        cut
    } else {
        (l, t, r, b)
    }
}

/// `_NET_CLIENT_LIST` and friends: window ids, 0 dropped.
pub fn window_ids(v: &[u32]) -> Vec<u32> {
    v.iter().copied().filter(|w| *w != 0).collect()
}

/// A text property's bytes as a string: UTF-8 for `_NET_WM_NAME`, Latin-1
/// for the legacy `WM_NAME`. Trailing NULs and surrounding blanks go.
pub fn decode_text(bytes: &[u8], utf8: bool) -> String {
    let bytes = bytes.split(|b| *b == 0).next().unwrap_or(&[]);
    let s = if utf8 { String::from_utf8_lossy(bytes).into_owned() } else { bytes.iter().map(|b| char::from(*b)).collect() };
    s.trim().to_string()
}

/// The window title: `_NET_WM_NAME` when set, else `WM_NAME`.
pub fn title_of(net_wm_name: &[u8], wm_name: &[u8]) -> String {
    let t = decode_text(net_wm_name, true);
    if t.is_empty() {
        decode_text(wm_name, false)
    } else {
        t
    }
}

/// `WM_CLASS` is two NUL-terminated strings, instance then class. The
/// class ("firefox", "Code") names the app; the instance is the fallback.
pub fn app_of(wm_class: &[u8]) -> Option<String> {
    let mut parts = wm_class.split(|b| *b == 0).map(|p| String::from_utf8_lossy(p).trim().to_string());
    let instance = parts.next().unwrap_or_default();
    let class = parts.next().unwrap_or_default();
    [class, instance].into_iter().find(|s| !s.is_empty())
}

/// Atoms (as the ids the server gave) the window filter looks for.
#[derive(Clone, Debug, Default)]
pub struct Skip {
    /// `_NET_WM_WINDOW_TYPE_*` of things that aren't "an open window"
    /// (dock, desktop, menu, tooltip, splash, notification...).
    pub types: Vec<u32>,
    /// `_NET_WM_STATE_SKIP_TASKBAR`.
    pub skip_taskbar: u32,
}

/// Is this a window a person would call "an open window"? Needs a title,
/// not RSOverlay's own, not a panel / menu / tooltip, not hidden from the
/// taskbar.
pub fn listable(title: &str, pid: Option<u32>, own_pid: u32, types: &[u32], states: &[u32], skip: &Skip) -> bool {
    if title.is_empty() || pid == Some(own_pid) {
        return false;
    }
    if types.iter().any(|t| skip.types.contains(t)) {
        return false;
    }
    !(skip.skip_taskbar != 0 && states.contains(&skip.skip_taskbar))
}

/// `_NET_WM_ICON`: sequences of `width, height, width*height ARGB`
/// cardinals. The size closest to `want` pixels wide (preferring bigger)
/// as straight-alpha RGBA; `None` when nothing parses.
pub fn icon_rgba(data: &[u32], want: u32) -> Option<(u32, u32, Vec<u8>)> {
    let mut best: Option<(u32, u32, &[u32])> = None;
    let mut rest = data;
    while let [w, h, tail @ ..] = rest {
        let n = (*w as usize).checked_mul(*h as usize)?;
        if *w == 0 || *h == 0 || *w > 512 || *h > 512 || tail.len() < n {
            break;
        }
        let (pixels, next) = tail.split_at(n);
        let score = |w: u32| if w >= want { w - want } else { (want - w) * 4 };
        if best.is_none_or(|(bw, _, _)| score(*w) < score(bw)) {
            best = Some((*w, *h, pixels));
        }
        rest = next;
    }
    let (w, h, px) = best?;
    let mut out = Vec::with_capacity(px.len() * 4);
    for p in px {
        out.extend_from_slice(&[(p >> 16) as u8, (p >> 8) as u8, *p as u8, (p >> 24) as u8]);
    }
    Some((w, h, out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn moveresize_flags_follow_what_is_set() {
        let d = moveresize_data(Some(10), Some(-20), Some(800), None);
        assert_eq!(d[0], GRAVITY_NORTH_WEST | (SOURCE_PAGER << 12) | MR_X | MR_Y | MR_W);
        assert_eq!(d[1], 10);
        assert_eq!(d[2] as i32, -20);
        assert_eq!((d[3], d[4]), (800, 0));
        assert_eq!(moveresize_data(None, None, None, None)[0] & 0xf00, 0);
    }

    #[test]
    fn state_and_active_payloads() {
        assert_eq!(state_data(StateAction::Add, 7, 8), [1, 7, 8, SOURCE_PAGER, 0]);
        assert_eq!(state_data(StateAction::Remove, 7, 0)[0], 0);
        assert_eq!(active_window_data(42), [SOURCE_PAGER, 0, 42, 0, 0]);
    }

    #[test]
    fn frames_are_taken_off_the_requested_size() {
        let e = Extents::from_cardinals(&[1, 1, 30, 1]);
        assert_eq!(client_size_for_outer(1920, 1080, e), (1918, 1049));
        // A tiny request never goes to zero.
        assert_eq!(client_size_for_outer(1, 1, e), (1, 1));
        assert_eq!(Extents::from_cardinals(&[1, 2]), Extents::default());
    }

    #[test]
    fn a_window_is_kept_inside_the_work_area() {
        let work = (0, 30, 1920, 1080);
        assert_eq!(place_in_work_area(work, (100, 100), 800, 600), (100, 100, 800, 600));
        assert_eq!(place_in_work_area(work, (1500, 900), 800, 600), (1120, 480, 800, 600));
        assert_eq!(place_in_work_area(work, (0, 0), 5000, 5000), (0, 30, 1920, 1050));
    }

    #[test]
    fn the_monitor_is_the_one_with_most_of_the_window() {
        let mons = [(0, 0, 1920, 1080), (1920, 0, 2560, 1440)];
        assert_eq!(monitor_of(&mons, (1800, 100, 400, 300)), Some(mons[1]));
        assert_eq!(monitor_of(&mons, (100, 100, 400, 300)), Some(mons[0]));
        assert_eq!(monitor_of(&[], (0, 0, 1, 1)), None);
        // Off every screen: some monitor, not none.
        assert!(monitor_of(&mons, (-5000, -5000, 10, 10)).is_some());
    }

    #[test]
    fn work_area_cuts_a_monitor_only_where_they_overlap() {
        let m = (1920, 0, 2560, 1440);
        assert_eq!(usable_area(m, None), (1920, 0, 4480, 1440));
        assert_eq!(usable_area(m, Some((0, 0, 4480, 1400))), (1920, 0, 4480, 1400));
        // A work area that misses the monitor is ignored.
        assert_eq!(usable_area(m, Some((0, 0, 100, 100))), (1920, 0, 4480, 1440));
    }

    #[test]
    fn x11_ids_stay_clear_of_portal_shares() {
        let w = window_id(0x3a00007);
        assert_eq!(xid_of(w), Some(0x3a00007));
        assert_eq!(monitor_index_of(w), None);
        let m = monitor_id(2);
        assert_eq!((xid_of(m), monitor_index_of(m)), (None, Some(2)));
        // Portal shares are small counters.
        assert_eq!((xid_of(1), monitor_index_of(1), xid_of(4_000_000), xid_of(0)), (None, None, None, None));
    }

    #[test]
    fn the_cursor_survives_packing() {
        assert_eq!(unpack_cursor(pack_cursor(Some((0.25, 0.75)))), Some((0.25, 0.75)));
        assert_eq!(unpack_cursor(pack_cursor(Some((1.5, 0.5)))), None);
        assert_eq!(unpack_cursor(pack_cursor(Some((f32::NAN, 0.5)))), None);
        assert_eq!(unpack_cursor(pack_cursor(None)), None);
        assert_eq!(unpack_cursor(pack_cursor(Some((0.0, 0.0)))), Some((0.0, 0.0)));
    }

    #[test]
    fn client_lists_drop_zero() {
        assert_eq!(window_ids(&[3, 0, 9]), vec![3, 9]);
    }

    #[test]
    fn titles_prefer_utf8_and_fall_back_to_latin1() {
        assert_eq!(title_of("Zürich – Firefox\0".as_bytes(), b"old"), "Zürich – Firefox");
        assert_eq!(title_of(b"", &[b'C', b'a', b'f', 0xe9]), "Café");
        assert_eq!(title_of(b"", b"  "), "");
    }

    #[test]
    fn the_app_is_the_wm_class_class() {
        assert_eq!(app_of(b"navigator\0Firefox\0").as_deref(), Some("Firefox"));
        assert_eq!(app_of(b"xterm\0\0").as_deref(), Some("xterm"));
        assert_eq!(app_of(b""), None);
    }

    #[test]
    fn only_real_windows_are_listed() {
        let skip = Skip { types: vec![100, 101], skip_taskbar: 200 };
        assert!(listable("Terminal", Some(5), 1, &[], &[], &skip));
        assert!(listable("Terminal", None, 1, &[300], &[], &skip));
        assert!(!listable("", Some(5), 1, &[], &[], &skip));
        assert!(!listable("RSOverlay", Some(1), 1, &[], &[], &skip));
        assert!(!listable("panel", Some(5), 1, &[100], &[], &skip));
        assert!(!listable("tray", Some(5), 1, &[], &[200], &skip));
        // Atoms that never interned (0) match nothing.
        assert!(listable("x", None, 1, &[], &[0], &Skip::default()));
    }

    #[test]
    fn the_icon_closest_to_the_wanted_size_is_converted() {
        // A 1x1 icon, then a 2x2 one; ARGB 0x80ff0000 is half-opaque red.
        let data = [1, 1, 0xff00ff00, 2, 2, 0x80ff0000, 0, 0, 0xff0000ff];
        let (w, h, px) = icon_rgba(&data, 2).unwrap();
        assert_eq!((w, h), (2, 2));
        assert_eq!(&px[..4], &[0xff, 0, 0, 0x80]);
        assert_eq!(&px[12..], &[0, 0, 0xff, 0xff]);
        let (w, _, px) = icon_rgba(&data, 1).unwrap();
        assert_eq!((w, px.len()), (1, 4));
        assert_eq!(px, [0, 0xff, 0, 0xff]);
    }

    #[test]
    fn a_truncated_icon_is_ignored() {
        assert!(icon_rgba(&[4, 4, 1, 2, 3], 32).is_none());
        assert!(icon_rgba(&[], 32).is_none());
        assert!(icon_rgba(&[0, 0], 32).is_none());
    }
}
