//! Which kind of Linux desktop session this is, and with it which of the
//! ways to move, resize and capture other apps' windows can work.
//!
//! Pure: the environment is passed in, so every case is tested on any
//! platform.

use crate::portal;

/// The Wayland compositor family, by what it lets other apps do.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Compositor {
    /// KDE Plasma (KWin): windows can be scripted over D-Bus.
    Kde,
    /// GNOME Shell (Mutter): no API for one app to move another's window.
    Gnome,
    /// sway, Hyprland, COSMIC, ...: nothing common to rely on.
    Other,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Session {
    /// An X11 session (EWMH + X protocol extensions).
    X11,
    Wayland(Compositor),
    /// The Steam Frame's gamescope session: no desktop to share.
    Gamescope,
    /// No display server found.
    Unknown,
}

/// How a real window can be moved and resized in this session.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum WindowMove {
    /// EWMH requests to the X11 window manager.
    X11,
    /// A KWin script over D-Bus (KDE Plasma on Wayland).
    KWin,
    /// Not possible; the text says why, for the UI.
    No(&'static str),
}

pub const GNOME_NOTE: &str = "GNOME on Wayland gives apps no way to move or resize another app's window, so this isn't possible on this desktop. Resize the window on your desktop (or use a GNOME on Xorg session).";
pub const WAYLAND_NOTE: &str = "This Wayland desktop gives apps no way to move or resize another app's window (only KDE Plasma and X11 sessions allow it), so this isn't possible on this desktop.";
pub const PORTAL_ON_X11_NOTE: &str = "This window was shared through the desktop portal, which can't tell RSOverlay which X11 window it is. Pick it from the list of open windows instead to resize it from VR.";
pub const NO_SESSION_NOTE: &str = "Moving and resizing windows isn't possible in this session.";

fn has(list: &str, what: &str) -> bool {
    list.split([':', ';', ',']).any(|part| part.trim().eq_ignore_ascii_case(what))
}

/// Read the session from the environment (`XDG_SESSION_TYPE`,
/// `XDG_CURRENT_DESKTOP`, `KDE_FULL_SESSION`, `WAYLAND_DISPLAY`, `DISPLAY`).
pub fn detect(env: impl Fn(&str) -> Option<String>) -> Session {
    if portal::in_gamescope(&env) {
        return Session::Gamescope;
    }
    let get = |k: &str| env(k).filter(|v| !v.trim().is_empty());
    let kind = get("XDG_SESSION_TYPE").map(|s| s.trim().to_ascii_lowercase());
    let wayland = match kind.as_deref() {
        Some("wayland") => true,
        Some("x11") => false,
        // tty / unset / mir: go by which socket the session handed us.
        _ => get("WAYLAND_DISPLAY").is_some(),
    };
    if wayland {
        let desktop = get("XDG_CURRENT_DESKTOP").unwrap_or_default();
        let kde = has(&desktop, "KDE") || get("KDE_FULL_SESSION").is_some_and(|v| v.eq_ignore_ascii_case("true"));
        let gnome = has(&desktop, "GNOME") || has(&desktop, "ubuntu");
        return Session::Wayland(if kde {
            Compositor::Kde
        } else if gnome {
            Compositor::Gnome
        } else {
            Compositor::Other
        });
    }
    if kind.as_deref() == Some("x11") || get("DISPLAY").is_some() {
        Session::X11
    } else {
        Session::Unknown
    }
}

/// The session this process runs in.
pub fn current() -> Session {
    detect(|k| std::env::var(k).ok())
}

/// How windows can be moved and resized here.
pub fn window_move(session: Session) -> WindowMove {
    match session {
        Session::X11 => WindowMove::X11,
        Session::Wayland(Compositor::Kde) => WindowMove::KWin,
        Session::Wayland(Compositor::Gnome) => WindowMove::No(GNOME_NOTE),
        Session::Wayland(Compositor::Other) => WindowMove::No(WAYLAND_NOTE),
        Session::Gamescope | Session::Unknown => WindowMove::No(NO_SESSION_NOTE),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |k| pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string())
    }

    #[test]
    fn x11_sessions() {
        assert_eq!(detect(env(&[("XDG_SESSION_TYPE", "x11"), ("DISPLAY", ":0")])), Session::X11);
        assert_eq!(detect(env(&[("DISPLAY", ":1")])), Session::X11);
        // An X11 session type wins over a stray WAYLAND_DISPLAY.
        assert_eq!(detect(env(&[("XDG_SESSION_TYPE", "x11"), ("WAYLAND_DISPLAY", "wayland-0")])), Session::X11);
    }

    #[test]
    fn wayland_desktops_are_told_apart() {
        let kde = [("XDG_SESSION_TYPE", "wayland"), ("XDG_CURRENT_DESKTOP", "KDE"), ("DISPLAY", ":0")];
        assert_eq!(detect(env(&kde)), Session::Wayland(Compositor::Kde));
        let kde5 = [("WAYLAND_DISPLAY", "wayland-0"), ("KDE_FULL_SESSION", "true")];
        assert_eq!(detect(env(&kde5)), Session::Wayland(Compositor::Kde));
        let gnome = [("XDG_SESSION_TYPE", "wayland"), ("XDG_CURRENT_DESKTOP", "ubuntu:GNOME")];
        assert_eq!(detect(env(&gnome)), Session::Wayland(Compositor::Gnome));
        let sway = [("XDG_SESSION_TYPE", "wayland"), ("XDG_CURRENT_DESKTOP", "sway")];
        assert_eq!(detect(env(&sway)), Session::Wayland(Compositor::Other));
        // Wayland with no desktop name at all is still Wayland.
        assert_eq!(detect(env(&[("XDG_SESSION_TYPE", "wayland")])), Session::Wayland(Compositor::Other));
    }

    #[test]
    fn nothing_set_is_unknown_and_gamescope_is_its_own() {
        assert_eq!(detect(env(&[])), Session::Unknown);
        assert_eq!(detect(env(&[("XDG_SESSION_TYPE", "tty")])), Session::Unknown);
        assert_eq!(detect(env(&[("XDG_CURRENT_DESKTOP", "gamescope"), ("WAYLAND_DISPLAY", "wayland-0")])), Session::Gamescope);
        assert_eq!(detect(env(&[("GAMESCOPE_WAYLAND_DISPLAY", "gamescope-0")])), Session::Gamescope);
    }

    #[test]
    fn window_moves_by_session() {
        assert_eq!(window_move(Session::X11), WindowMove::X11);
        assert_eq!(window_move(Session::Wayland(Compositor::Kde)), WindowMove::KWin);
        assert_eq!(window_move(Session::Wayland(Compositor::Gnome)), WindowMove::No(GNOME_NOTE));
        assert!(matches!(window_move(Session::Wayland(Compositor::Other)), WindowMove::No(_)));
        assert!(matches!(window_move(Session::Gamescope), WindowMove::No(_)));
        assert!(GNOME_NOTE.contains("GNOME"));
    }
}
