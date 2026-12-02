//! Talking to an X11 server (x11rb, pure Rust, no libxcb): the list of
//! open windows and screens, moving / resizing / focusing real windows
//! through the window manager (EWMH), and the mouse through XTest.
//!
//! What the requests are made of (client-message payloads, property
//! parsing, the placement rules) is in `ewmh.rs` and tested there; this
//! file is the part that needs an X server. One shared connection serves
//! the queries; each capture thread opens its own (`x11cap.rs`).

use crate::ewmh::{self, Extents, Rect, StateAction};
use anyhow::{anyhow, bail, Context, Result};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use x11rb::connection::Connection as _;
use x11rb::errors::{ConnectionError, ReplyError};
use x11rb::protocol::composite::{self, ConnectionExt as _};
use x11rb::protocol::randr::ConnectionExt as _;
use x11rb::protocol::xproto::{self, AtomEnum, ConfigureWindowAux, ConnectionExt as _, EventMask};
use x11rb::protocol::xtest::ConnectionExt as _;
use x11rb::rust_connection::RustConnection;

macro_rules! atoms {
    ($($field:ident => $name:literal),* $(,)?) => {
        /// The atoms used here, interned once per connection.
        pub struct Atoms { $(pub $field: u32,)* }
        impl Atoms {
            fn intern(c: &RustConnection) -> Result<Self> {
                // All requests out first, then the replies: one round trip.
                $(let $field = c.intern_atom(false, $name.as_bytes())?;)*
                Ok(Self { $($field: $field.reply()?.atom,)* })
            }
        }
    };
}

atoms! {
    net_client_list => "_NET_CLIENT_LIST",
    net_supported => "_NET_SUPPORTED",
    net_active_window => "_NET_ACTIVE_WINDOW",
    net_moveresize_window => "_NET_MOVERESIZE_WINDOW",
    net_workarea => "_NET_WORKAREA",
    net_current_desktop => "_NET_CURRENT_DESKTOP",
    net_frame_extents => "_NET_FRAME_EXTENTS",
    net_wm_name => "_NET_WM_NAME",
    net_wm_pid => "_NET_WM_PID",
    net_wm_icon => "_NET_WM_ICON",
    net_wm_state => "_NET_WM_STATE",
    state_hidden => "_NET_WM_STATE_HIDDEN",
    state_max_vert => "_NET_WM_STATE_MAXIMIZED_VERT",
    state_max_horz => "_NET_WM_STATE_MAXIMIZED_HORZ",
    state_fullscreen => "_NET_WM_STATE_FULLSCREEN",
    state_skip_taskbar => "_NET_WM_STATE_SKIP_TASKBAR",
    net_wm_window_type => "_NET_WM_WINDOW_TYPE",
    type_dock => "_NET_WM_WINDOW_TYPE_DOCK",
    type_desktop => "_NET_WM_WINDOW_TYPE_DESKTOP",
    type_toolbar => "_NET_WM_WINDOW_TYPE_TOOLBAR",
    type_menu => "_NET_WM_WINDOW_TYPE_MENU",
    type_utility => "_NET_WM_WINDOW_TYPE_UTILITY",
    type_splash => "_NET_WM_WINDOW_TYPE_SPLASH",
    type_dropdown => "_NET_WM_WINDOW_TYPE_DROPDOWN_MENU",
    type_popup => "_NET_WM_WINDOW_TYPE_POPUP_MENU",
    type_tooltip => "_NET_WM_WINDOW_TYPE_TOOLTIP",
    type_notification => "_NET_WM_WINDOW_TYPE_NOTIFICATION",
    type_combo => "_NET_WM_WINDOW_TYPE_COMBO",
    type_dnd => "_NET_WM_WINDOW_TYPE_DND",
    utf8_string => "UTF8_STRING",
}

/// A connection to the X server plus what was learned at connect time.
pub struct Conn {
    pub c: RustConnection,
    pub root: u32,
    pub atoms: Atoms,
    /// Pixels come as B, G, R, X in memory (the only layout handled).
    pub bgrx: bool,
    skip: ewmh::Skip,
}

impl Conn {
    pub fn new() -> Result<Self> {
        let (c, screen) = RustConnection::connect(None).context("can't reach the X server (is DISPLAY set?)")?;
        let setup = c.setup();
        let root = setup.roots.get(screen).ok_or_else(|| anyhow!("the X server has no screen {screen}"))?.root;
        let lsb = setup.image_byte_order == xproto::ImageOrder::LSB_FIRST;
        let bpp32 = setup.pixmap_formats.iter().any(|f| f.depth == 24 && f.bits_per_pixel == 32);
        let atoms = Atoms::intern(&c)?;
        // RandR 1.5 monitors need the version announced first.
        let _ = c.randr_query_version(1, 5).map(|r| r.reply());
        let skip = ewmh::Skip {
            types: vec![
                atoms.type_dock,
                atoms.type_desktop,
                atoms.type_toolbar,
                atoms.type_menu,
                atoms.type_utility,
                atoms.type_splash,
                atoms.type_dropdown,
                atoms.type_popup,
                atoms.type_tooltip,
                atoms.type_notification,
                atoms.type_combo,
                atoms.type_dnd,
            ],
            skip_taskbar: atoms.state_skip_taskbar,
        };
        Ok(Self { c, root, atoms, bgrx: lsb && bpp32, skip })
    }

    fn prop(&self, win: u32, prop: u32, ty: impl Into<u32>) -> Option<xproto::GetPropertyReply> {
        self.c.get_property(false, win, prop, ty, 0, 1 << 16).ok()?.reply().ok()
    }

    fn cards(&self, win: u32, prop: u32, ty: impl Into<u32>) -> Vec<u32> {
        self.prop(win, prop, ty).and_then(|r| r.value32().map(|i| i.collect())).unwrap_or_default()
    }

    fn states(&self, win: u32) -> Vec<u32> {
        self.cards(win, self.atoms.net_wm_state, AtomEnum::ATOM)
    }

    fn client_message(&self, win: u32, ty: u32, data: [u32; 5]) -> Result<()> {
        let ev = xproto::ClientMessageEvent::new(32, win, ty, data);
        self.c.send_event(false, self.root, EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY, ev)?;
        self.c.flush()?;
        Ok(())
    }

    fn wm_supports(&self, atom: u32) -> bool {
        self.cards(self.root, self.atoms.net_supported, AtomEnum::ATOM).contains(&atom)
    }

    fn active_window(&self) -> u32 {
        self.cards(self.root, self.atoms.net_active_window, AtomEnum::WINDOW).first().copied().unwrap_or(0)
    }

    fn viewable(&self, win: u32) -> bool {
        self.c.get_window_attributes(win).ok().and_then(|c| c.reply().ok()).is_some_and(|a| a.map_state == xproto::MapState::VIEWABLE)
    }

    /// The client window's rectangle in root coordinates.
    pub fn client_rect(&self, win: u32) -> Option<Rect> {
        let geo = self.c.get_geometry(win).ok()?.reply().ok()?;
        let at = self.c.translate_coordinates(win, self.root, 0, 0).ok()?.reply().ok()?;
        (geo.width > 0 && geo.height > 0).then_some((i32::from(at.dst_x), i32::from(at.dst_y), u32::from(geo.width), u32::from(geo.height)))
    }

    fn extents(&self, win: u32) -> Extents {
        Extents::from_cardinals(&self.cards(win, self.atoms.net_frame_extents, AtomEnum::CARDINAL))
    }

    /// The window with its frame: `(x, y, w, h)` outer rectangle.
    fn outer_rect(&self, win: u32) -> Option<Rect> {
        let (x, y, w, h) = self.client_rect(win)?;
        let e = self.extents(win);
        Some((x - e.left as i32, y - e.top as i32, w + e.horizontal(), h + e.vertical()))
    }

    pub fn monitors(&self) -> Vec<Mon> {
        let mut out = Vec::new();
        if let Some(reply) = self.c.randr_get_monitors(self.root, true).ok().and_then(|c| c.reply().ok()) {
            for m in reply.monitors {
                if m.width == 0 || m.height == 0 {
                    continue;
                }
                let name = self
                    .c
                    .get_atom_name(m.name)
                    .ok()
                    .and_then(|c| c.reply().ok())
                    .map(|n| String::from_utf8_lossy(&n.name).into_owned())
                    .unwrap_or_default();
                out.push(Mon { name, rect: (i32::from(m.x), i32::from(m.y), u32::from(m.width), u32::from(m.height)) });
            }
        }
        if out.is_empty() {
            if let Some(g) = self.c.get_geometry(self.root).ok().and_then(|c| c.reply().ok()) {
                out.push(Mon { name: String::new(), rect: (0, 0, u32::from(g.width), u32::from(g.height)) });
            }
        }
        out
    }

    /// `_NET_WORKAREA` of the current desktop (the part panels leave).
    fn work_area(&self) -> Option<Rect> {
        let desk = self.cards(self.root, self.atoms.net_current_desktop, AtomEnum::CARDINAL).first().copied().unwrap_or(0) as usize;
        let all = self.cards(self.root, self.atoms.net_workarea, AtomEnum::CARDINAL);
        let q = all.get(desk * 4..desk * 4 + 4).or_else(|| all.get(..4))?;
        Some((q[0] as i32, q[1] as i32, q[2], q[3]))
    }

    /// Move / resize through the window manager; `outer_*` is the frame.
    fn move_resize(&self, win: u32, outer_x: i32, outer_y: i32, outer_w: u32, outer_h: u32) -> Result<()> {
        let e = self.extents(win);
        let (cw, ch) = ewmh::client_size_for_outer(outer_w, outer_h, e);
        if self.wm_supports(self.atoms.net_moveresize_window) {
            let data = ewmh::moveresize_data(Some(outer_x), Some(outer_y), Some(cw), Some(ch));
            self.client_message(win, self.atoms.net_moveresize_window, data)
        } else {
            // No EWMH window manager (or none at all): ask the server directly.
            let aux = ConfigureWindowAux::new().x(outer_x + e.left as i32).y(outer_y + e.top as i32).width(cw).height(ch);
            self.c.configure_window(win, &aux)?;
            self.c.flush()?;
            Ok(())
        }
    }

    fn set_state(&self, win: u32, action: StateAction, a: u32, b: u32) -> Result<()> {
        self.client_message(win, self.atoms.net_wm_state, ewmh::state_data(action, a, b))
    }

    fn is_maximized(&self, states: &[u32]) -> bool {
        states.contains(&self.atoms.state_max_vert) && states.contains(&self.atoms.state_max_horz)
    }

    fn activate(&self, win: u32) -> Result<()> {
        if self.wm_supports(self.atoms.net_active_window) {
            self.client_message(win, self.atoms.net_active_window, ewmh::active_window_data(self.active_window()))
        } else {
            self.c.configure_window(win, &ConfigureWindowAux::new().stack_mode(xproto::StackMode::ABOVE))?;
            self.c.set_input_focus(xproto::InputFocus::POINTER_ROOT, win, x11rb::CURRENT_TIME)?;
            self.c.flush()?;
            Ok(())
        }
    }
}

/// An X11 screen (RandR monitor).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mon {
    pub name: String,
    pub rect: Rect,
}

/// An open window for the picker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Win {
    pub xid: u32,
    pub title: String,
}

// --- the shared connection ---------------------------------------------------

static CONN: Mutex<Option<Arc<Conn>>> = Mutex::new(None);
/// When connecting last failed (so the UI asking every frame doesn't retry
/// every frame).
static FAILED: Mutex<Option<Instant>> = Mutex::new(None);
const RETRY: Duration = Duration::from_secs(10);

fn conn() -> Result<Arc<Conn>> {
    let mut g = CONN.lock().map_err(|_| anyhow!("X11 state poisoned"))?;
    if let Some(c) = g.as_ref() {
        return Ok(c.clone());
    }
    if FAILED.lock().ok().and_then(|f| *f).is_some_and(|t| t.elapsed() < RETRY) {
        bail!("the X server isn't reachable");
    }
    match Conn::new() {
        Ok(c) => {
            let c = Arc::new(c);
            *g = Some(c.clone());
            Ok(c)
        }
        Err(e) => {
            if let Ok(mut f) = FAILED.lock() {
                *f = Some(Instant::now());
            }
            Err(e)
        }
    }
}

fn reset() {
    if let Ok(mut g) = CONN.lock() {
        *g = None;
    }
}

fn is_dead(e: &anyhow::Error) -> bool {
    e.chain().any(|c| c.downcast_ref::<ConnectionError>().is_some() || matches!(c.downcast_ref::<ReplyError>(), Some(ReplyError::ConnectionError(_))))
}

/// Run `f` on the shared connection; when the connection turned out dead,
/// reconnect and run it once more.
fn with<T>(f: impl Fn(&Conn) -> Result<T>) -> Result<T> {
    let c = conn()?;
    match f(&c) {
        Err(e) if is_dead(&e) => {
            reset();
            let c = conn()?;
            f(&c)
        }
        r => r,
    }
}

/// Is there an X11 session to work with: the session is X11 and the
/// server answers.
pub fn usable() -> bool {
    crate::desktop::current() == crate::desktop::Session::X11 && conn().is_ok()
}

// --- what is on the desktop ----------------------------------------------------

/// The open windows a person would pick from, in the window manager's
/// order. Without `_NET_CLIENT_LIST` (no EWMH window manager) the
/// server's top-level windows are used.
pub fn list_windows() -> Result<Vec<Win>> {
    with(|c| {
        let mut ids = ewmh::window_ids(&c.cards(c.root, c.atoms.net_client_list, AtomEnum::WINDOW));
        if ids.is_empty() {
            let tree = c.c.query_tree(c.root)?.reply()?;
            ids = tree.children.into_iter().filter(|w| c.viewable(*w)).collect();
        }
        let own = std::process::id();
        let mut out = Vec::new();
        for xid in ids {
            let net = c.prop(xid, c.atoms.net_wm_name, c.atoms.utf8_string).map(|r| r.value).unwrap_or_default();
            let old = c.prop(xid, AtomEnum::WM_NAME.into(), AtomEnum::ANY).map(|r| r.value).unwrap_or_default();
            let title = ewmh::title_of(&net, &old);
            let pid = c.cards(xid, c.atoms.net_wm_pid, AtomEnum::CARDINAL).first().copied();
            let types = c.cards(xid, c.atoms.net_wm_window_type, AtomEnum::ATOM);
            let states = c.states(xid);
            if ewmh::listable(&title, pid, own, &types, &states, &c.skip) {
                out.push(Win { xid, title });
            }
        }
        Ok(out)
    })
}

pub fn list_monitors() -> Result<Vec<Mon>> {
    with(|c| Ok(c.monitors()))
}

/// The client area of a window on the desktop (root coordinates).
pub fn window_rect(xid: u32) -> Option<Rect> {
    with(|c| c.client_rect(xid).ok_or_else(|| anyhow!("gone"))).ok()
}

/// Where a screen (by RandR index) is on the desktop.
pub fn monitor_rect(index: usize) -> Option<Rect> {
    list_monitors().ok()?.get(index).map(|m| m.rect)
}

pub fn app(xid: u32) -> Option<String> {
    with(|c| Ok(c.prop(xid, AtomEnum::WM_CLASS.into(), AtomEnum::STRING).map(|r| r.value))).ok().flatten().and_then(|v| ewmh::app_of(&v))
}

pub fn icon(xid: u32) -> Option<(u32, u32, Vec<u8>)> {
    let data = with(|c| Ok(c.cards(xid, c.atoms.net_wm_icon, AtomEnum::CARDINAL))).ok()?;
    ewmh::icon_rgba(&data, 32)
}

pub fn cursor_pos() -> Option<(i32, i32)> {
    with(|c| {
        let p = c.c.query_pointer(c.root)?.reply()?;
        Ok((i32::from(p.root_x), i32::from(p.root_y)))
    })
    .ok()
}

pub fn is_minimized(xid: u32) -> bool {
    with(|c| Ok(!c.viewable(xid) || c.states(xid).contains(&c.atoms.state_hidden))).unwrap_or(false)
}

// --- moving real windows ---------------------------------------------------------

/// Resize a real window (restoring it first if maximised), keeping it on
/// its monitor's work area. Same rule as on Windows.
pub fn resize(xid: u32, w: u32, h: u32) -> Result<()> {
    with(|c| {
        if c.client_rect(xid).is_none() {
            bail!("window is gone");
        }
        let states = c.states(xid);
        let a = &c.atoms;
        if states.contains(&a.state_fullscreen) {
            c.set_state(xid, StateAction::Remove, a.state_fullscreen, 0)?;
        }
        if c.is_maximized(&states) {
            c.set_state(xid, StateAction::Remove, a.state_max_vert, a.state_max_horz)?;
        }
        if states.contains(&a.state_hidden) {
            restore(c, xid)?;
        }
        if c.is_maximized(&states) || states.contains(&a.state_fullscreen) {
            // The window manager answers asynchronously; wait for the
            // frame to settle so the position below is the restored one.
            std::thread::sleep(Duration::from_millis(120));
        }
        let outer = c.outer_rect(xid).ok_or_else(|| anyhow!("window is gone"))?;
        let mons: Vec<Rect> = c.monitors().into_iter().map(|m| m.rect).collect();
        let mon = ewmh::monitor_of(&mons, outer).unwrap_or((0, 0, 65535, 65535));
        let area = ewmh::usable_area(mon, c.work_area());
        let (x, y, w, h) = ewmh::place_in_work_area(area, (outer.0, outer.1), w, h);
        c.move_resize(xid, x, y, w as u32, h as u32)
    })
}

/// A window's frame rectangle and maximised state (the window manager
/// keeps the restore rectangle of a maximised window to itself, so that
/// one is its current, maximised, rectangle).
pub fn placement(xid: u32) -> Option<(i32, i32, i32, i32, bool)> {
    with(|c| {
        let (x, y, w, h) = c.outer_rect(xid).ok_or_else(|| anyhow!("gone"))?;
        Ok((x, y, w as i32, h as i32, c.is_maximized(&c.states(xid))))
    })
    .ok()
}

/// Put a window back where [`placement`] found it, without focusing it.
pub fn set_placement(xid: u32, x: i32, y: i32, w: i32, h: i32, maximized: bool) -> Result<()> {
    with(|c| {
        if c.client_rect(xid).is_none() {
            bail!("window is gone");
        }
        let a = &c.atoms;
        let states = c.states(xid);
        if c.is_maximized(&states) {
            c.set_state(xid, StateAction::Remove, a.state_max_vert, a.state_max_horz)?;
            std::thread::sleep(Duration::from_millis(120));
        }
        c.move_resize(xid, x, y, w.max(1) as u32, h.max(1) as u32)?;
        if maximized {
            c.set_state(xid, StateAction::Add, a.state_max_vert, a.state_max_horz)?;
        }
        Ok(())
    })
}

/// Bring a window to the front and focus it (before a forwarded click, so
/// the click lands on it and not on whatever covers it). Best effort.
pub fn focus(xid: u32) {
    let _ = with(|c| c.activate(xid));
}

fn restore(c: &Conn, xid: u32) -> Result<()> {
    let before = c.active_window();
    c.activate(xid)?;
    // Give focus back to what had it: the window comes back, quietly.
    if before != 0 && before != xid {
        std::thread::sleep(Duration::from_millis(80));
        c.activate(before)?;
    }
    Ok(())
}

/// A minimised window has nothing to capture: bring it back without
/// leaving it focused. `true` when it was minimised.
pub fn restore_quietly(xid: u32) -> bool {
    with(|c| {
        if c.viewable(xid) && !c.states(xid).contains(&c.atoms.state_hidden) {
            return Ok(false);
        }
        restore(c, xid)?;
        Ok(true)
    })
    .unwrap_or(false)
}

/// A still of a window for the picker: its contents (through a temporary
/// XComposite redirection, so covered windows work too) scaled down to
/// `max_w` pixels wide as RGBA. `None` for minimised, huge or all-black
/// windows (the picker shows the app icon then).
pub fn thumbnail(xid: u32, max_w: u32) -> Option<(u32, u32, Vec<u8>)> {
    with(|c| {
        if !c.bgrx || !c.viewable(xid) {
            bail!("nothing to grab");
        }
        let geo = c.c.get_geometry(xid)?.reply()?;
        if geo.width == 0 || geo.height == 0 || geo.width > 4096 || geo.height > 4096 {
            bail!("window size out of range");
        }
        c.c.composite_query_version(0, 4)?.reply()?;
        c.c.composite_redirect_window(xid, composite::Redirect::AUTOMATIC)?.check()?;
        let pixmap = c.c.generate_id()?;
        let image = c
            .c
            .composite_name_window_pixmap(xid, pixmap)?
            .check()
            .map_err(anyhow::Error::from)
            .and_then(|()| Ok(c.c.get_image(xproto::ImageFormat::Z_PIXMAP, pixmap, 0, 0, geo.width, geo.height, u32::MAX)?.reply()?));
        let _ = c.c.free_pixmap(pixmap);
        let _ = c.c.composite_unredirect_window(xid, composite::Redirect::AUTOMATIC);
        let _ = c.c.flush();
        let image = image?;
        crate::thumbnail::downscale_bgra(&image.data, u32::from(geo.width), u32::from(geo.height), max_w).ok_or_else(|| anyhow!("blank"))
    })
    .ok()
}

// --- the mouse (XTest) -----------------------------------------------------------

/// Pointer input through the XTest extension: events the server treats as
/// coming from a real device, so they reach any app on the screen.
pub mod input {
    use super::*;

    fn fake(c: &Conn, kind: u8, detail: u8, x: i16, y: i16) -> Result<()> {
        c.c.xtest_fake_input(kind, detail, 0, c.root, x, y, 0)?;
        c.c.flush()?;
        Ok(())
    }

    /// Move the pointer to a point on the desktop.
    pub fn motion(x: i32, y: i32) -> Result<()> {
        let (x, y) = (x.clamp(0, i32::from(i16::MAX)) as i16, y.clamp(0, i32::from(i16::MAX)) as i16);
        with(|c| fake(c, xproto::MOTION_NOTIFY_EVENT, 0, x, y))
    }

    /// Press or release a button: 1 left, 2 middle, 3 right.
    pub fn button(button: u8, down: bool) -> Result<()> {
        let kind = if down { xproto::BUTTON_PRESS_EVENT } else { xproto::BUTTON_RELEASE_EVENT };
        with(|c| fake(c, kind, button, 0, 0))
    }

    /// Scroll by notches (positive = up / right), as button 4/5 (6/7) clicks.
    pub fn wheel(notches: i32, horizontal: bool) -> Result<()> {
        let up = notches > 0;
        let button = match (horizontal, up) {
            (false, true) => 4,
            (false, false) => 5,
            (true, false) => 6,
            (true, true) => 7,
        };
        with(|c| {
            for _ in 0..notches.unsigned_abs().min(20) {
                fake(c, xproto::BUTTON_PRESS_EVENT, button, 0, 0)?;
                fake(c, xproto::BUTTON_RELEASE_EVENT, button, 0, 0)?;
            }
            Ok(())
        })
    }

    /// Does the server have XTest?
    pub fn available() -> bool {
        with(|c| Ok(c.c.xtest_get_version(2, 1)?.reply()?.major_version > 0)).unwrap_or(false)
    }
}

/// For `--linux-selftest`.
pub fn report() -> String {
    use crate::desktop;
    use std::fmt::Write;
    let session = desktop::current();
    let mut out = String::new();
    let _ = writeln!(out, "session: {session:?}");
    let _ = writeln!(out, "moving windows: {:?}", desktop::window_move(session));
    if session != desktop::Session::X11 {
        let _ = writeln!(out, "X11 capture: not an X11 session");
        return out;
    }
    match conn() {
        Ok(c) => {
            let _ = writeln!(out, "X11 capture: connected; windows {}, screens {}, XTest {}, pixels {}", list_windows().map_or(0, |w| w.len()), c.monitors().len(), if input::available() { "yes" } else { "no" }, if c.bgrx { "BGRx" } else { "unsupported layout" });
        }
        Err(e) => {
            let _ = writeln!(out, "X11 capture: {e:#}");
        }
    }
    out
}
