//! Moving, resizing and focusing the real window behind a capture source
//! on Linux: the Linux face of what `window.rs` does with `SetWindowPos`
//! on Windows. Which way to go depends on the source and the session:
//!
//! * an X11 window (picked from the open-windows list): EWMH requests to
//!   the window manager (`x11.rs`);
//! * a window shared through the portal on KDE Plasma Wayland: a KWin
//!   script (`kde.rs`);
//! * anything else (GNOME Wayland, sway, ...): not possible, and
//!   [`move_note`] says so for the UI.

use crate::desktop::{self, Compositor, Session, WindowMove};
use crate::kwin::Op;
use crate::{ewmh, kde, x11};
use anyhow::{bail, Result};

/// Why the real window behind `id` can't be moved or resized from VR on
/// this desktop (`None` = it can).
pub fn move_note(id: isize) -> Option<&'static str> {
    if ewmh::xid_of(id).is_some() {
        return None;
    }
    match desktop::window_move(desktop::current()) {
        WindowMove::KWin => None,
        WindowMove::X11 => Some(desktop::PORTAL_ON_X11_NOTE),
        WindowMove::No(why) => Some(why),
    }
}

/// A caution to show beside the size choices when they work but have a
/// catch (KDE finds a shared window by its size).
pub fn move_caveat(id: isize) -> Option<&'static str> {
    (ewmh::xid_of(id).is_none() && desktop::current() == Session::Wayland(Compositor::Kde))
        .then_some("On KDE the shared window is found by its size: if two windows are the same size, it can't tell which is which.")
}

fn kwin_run(id: isize, op: &Op) -> Result<crate::kwin::Reply> {
    let info = crate::shared_info(id);
    let target = kde::target_for(id, info.as_ref().and_then(|s| s.mapping.as_deref()), info.as_ref().and_then(|s| s.size));
    kde::run(id, op, &target)
}

pub fn resize_window(id: isize, w: u32, h: u32) -> Result<()> {
    if let Some(xid) = ewmh::xid_of(id) {
        return x11::resize(xid, w, h);
    }
    match move_note(id) {
        Some(why) => bail!("{why}"),
        None => kwin_run(id, &Op::Resize { w, h }).map(|_| ()),
    }
}

pub fn window_placement(id: isize) -> Option<(i32, i32, i32, i32, bool)> {
    if let Some(xid) = ewmh::xid_of(id) {
        return x11::placement(xid);
    }
    // KWin's script can report a window's rectangle but not whether it
    // was maximised before; restoring layouts is X11-only.
    None
}

pub fn set_window_placement(id: isize, x: i32, y: i32, w: i32, h: i32, maximized: bool) -> Result<()> {
    if let Some(xid) = ewmh::xid_of(id) {
        return x11::set_placement(xid, x, y, w, h, maximized);
    }
    match move_note(id) {
        Some(why) => bail!("{why}"),
        None => kwin_run(id, &Op::Place { x, y, w: w.max(1) as u32, h: h.max(1) as u32, maximized }).map(|_| ()),
    }
}

pub fn focus_window(id: isize) {
    if let Some(xid) = ewmh::xid_of(id) {
        x11::focus(xid);
    } else if move_note(id).is_none() {
        let _ = kwin_run(id, &Op::Focus);
    }
}

pub fn restore_quietly(id: isize) -> bool {
    if let Some(xid) = ewmh::xid_of(id) {
        return x11::restore_quietly(xid);
    }
    false
}

pub fn is_minimized(id: isize) -> bool {
    ewmh::xid_of(id).is_some_and(x11::is_minimized)
}

/// Where a window is on the desktop (client area), for aiming the mouse.
pub fn window_frame_rect(id: isize) -> Option<(i32, i32, u32, u32)> {
    x11::window_rect(ewmh::xid_of(id)?)
}

pub fn window_app(id: isize) -> Option<String> {
    x11::app(ewmh::xid_of(id)?)
}

pub fn window_icon(id: isize) -> Option<(u32, u32, Vec<u8>)> {
    x11::icon(ewmh::xid_of(id)?)
}

pub fn cursor_pos() -> Option<(i32, i32)> {
    x11::cursor_pos()
}

/// Where an X11 source is on the desktop: a window's client area or a
/// screen's rectangle (root coordinates); `None` for portal shares.
pub fn source_rect(id: isize) -> Option<(i32, i32, u32, u32)> {
    match (ewmh::xid_of(id), ewmh::monitor_index_of(id)) {
        (Some(xid), _) => x11::window_rect(xid),
        (_, Some(i)) => x11::monitor_rect(i),
        _ => None,
    }
}
