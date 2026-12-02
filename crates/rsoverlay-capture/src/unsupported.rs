//! Linux stand-ins for the Windows-only capture API (Windows Graphics
//! Capture, DXGI desktop duplication, shared D3D11 textures). Every
//! constructor fails with [`NOT_AVAILABLE`] and every query comes back
//! empty, so the app can keep one code path and show the message instead
//! of a capture picker that can't work.

use anyhow::{bail, Result};
use std::ffi::c_void;

/// What the UI tells the user when they try to capture something.
pub const NOT_AVAILABLE: &str = "Desktop and window capture isn't available on Linux yet";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowInfo {
    pub hwnd: isize,
    pub title: String,
}

/// Linux: the windows the user shared through the portal (`hwnd` is the
/// share's own id); nothing elsewhere.
pub fn enumerate_windows() -> Result<Vec<WindowInfo>> {
    #[cfg(target_os = "linux")]
    {
        Ok(crate::shared()
            .into_iter()
            .filter(|s| s.kind == crate::portal::SourceKind::Window)
            .map(|s| WindowInfo { hwnd: s.id, title: s.label })
            .collect())
    }
    #[cfg(not(target_os = "linux"))]
    Ok(Vec::new())
}

pub fn find_window(needle: &str) -> Result<Option<WindowInfo>> {
    let needle = needle.to_lowercase();
    Ok(enumerate_windows()?.into_iter().find(|w| w.title.to_lowercase().contains(&needle)))
}

/// Owned D3D11 side of a GPU-to-GPU desktop mirror (Windows only).
pub struct SharedCapture {
    pub width: u32,
    pub height: u32,
}

impl SharedCapture {
    pub fn new(_monitor_index: u32, _wgpu_luid: Option<(u32, i32)>) -> Result<Self> {
        bail!(NOT_AVAILABLE)
    }
    pub fn shared_handle_raw(&self) -> *mut c_void {
        std::ptr::null_mut()
    }
    pub fn capture_next_frame(&mut self, _timeout_ms: u32) -> Result<bool> {
        bail!(NOT_AVAILABLE)
    }
}

pub struct WindowCapture {
    pub width: u32,
    pub height: u32,
    pub content: window::ContentSize,
}

impl WindowCapture {
    pub fn new(_hwnd: isize, _wgpu_luid: Option<(u32, i32)>) -> Result<Self> {
        bail!(NOT_AVAILABLE)
    }
    pub fn hwnd(&self) -> isize {
        0
    }
    pub fn shared_handle_raw(&self) -> *mut c_void {
        std::ptr::null_mut()
    }
    pub fn capture_next_frame(&mut self, _idle_ms: u32) -> Result<bool> {
        bail!(NOT_AVAILABLE)
    }
}

pub mod window {
    use anyhow::Result;

    pub use super::{enumerate_windows, find_window, WindowCapture, WindowInfo};

    /// Live content size of a captured window.
    #[derive(Clone, Default)]
    pub struct ContentSize;

    impl ContentSize {
        pub fn get(&self) -> (u32, u32) {
            (0, 0)
        }
    }

    // Linux: X11 windows and (KDE) portal shares go through `wm`; other
    // platforms have nothing to move.
    #[cfg(target_os = "linux")]
    pub use crate::wm::{move_caveat, move_note};

    pub fn window_frame_rect(_hwnd: isize) -> Option<(i32, i32, u32, u32)> {
        #[cfg(target_os = "linux")]
        {
            crate::wm::window_frame_rect(_hwnd)
        }
        #[cfg(not(target_os = "linux"))]
        {
            None
        }
    }
    pub fn focus_window(_hwnd: isize) {
        #[cfg(target_os = "linux")]
        crate::wm::focus_window(_hwnd);
    }
    pub fn resize_window(_hwnd: isize, _w: u32, _h: u32) -> Result<()> {
        #[cfg(target_os = "linux")]
        {
            crate::wm::resize_window(_hwnd, _w, _h)
        }
        #[cfg(not(target_os = "linux"))]
        {
            anyhow::bail!(super::NOT_AVAILABLE)
        }
    }
    pub fn window_placement(_hwnd: isize) -> Option<(i32, i32, i32, i32, bool)> {
        #[cfg(target_os = "linux")]
        {
            crate::wm::window_placement(_hwnd)
        }
        #[cfg(not(target_os = "linux"))]
        {
            None
        }
    }
    pub fn set_window_placement(_hwnd: isize, _x: i32, _y: i32, _w: i32, _h: i32, _maximized: bool) -> Result<()> {
        #[cfg(target_os = "linux")]
        {
            crate::wm::set_window_placement(_hwnd, _x, _y, _w, _h, _maximized)
        }
        #[cfg(not(target_os = "linux"))]
        {
            anyhow::bail!(super::NOT_AVAILABLE)
        }
    }
    pub fn restore_quietly(_hwnd: isize) -> bool {
        #[cfg(target_os = "linux")]
        {
            crate::wm::restore_quietly(_hwnd)
        }
        #[cfg(not(target_os = "linux"))]
        {
            false
        }
    }
    pub fn is_minimized(_hwnd: isize) -> bool {
        #[cfg(target_os = "linux")]
        {
            crate::wm::is_minimized(_hwnd)
        }
        #[cfg(not(target_os = "linux"))]
        {
            false
        }
    }
    pub fn cursor_pos() -> Option<(i32, i32)> {
        #[cfg(target_os = "linux")]
        {
            crate::wm::cursor_pos()
        }
        #[cfg(not(target_os = "linux"))]
        {
            None
        }
    }
    pub fn window_app(_hwnd: isize) -> Option<String> {
        #[cfg(target_os = "linux")]
        {
            crate::wm::window_app(_hwnd)
        }
        #[cfg(not(target_os = "linux"))]
        {
            None
        }
    }
    pub fn window_icon(_hwnd: isize) -> Option<(u32, u32, Vec<u8>)> {
        #[cfg(target_os = "linux")]
        {
            crate::wm::window_icon(_hwnd)
        }
        #[cfg(not(target_os = "linux"))]
        {
            None
        }
    }
}
