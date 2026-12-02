//! The mouse on Linux, aimed at a screen or window the user shared with
//! RSOverlay (see `rsoverlay-capture`).
//!
//! First choice is the desktop portal's RemoteDesktop session that came
//! with the share: it moves the real pointer on Wayland and X11 alike and
//! knows which monitor or window the stream is. Where there is no such
//! session (a portal without RemoteDesktop, a wlroots desktop) the
//! fallback is a uinput absolute pointer ("RSOverlay Pointer"), which
//! needs /dev/uinput and a shared *screen* whose place on the desktop the
//! portal reported; windows can't be aimed at that way.
//!
//! Where a point on the panel lands on the stream (crop included) is
//! decided by the caller and `rsoverlay_capture::portal::stream_point`;
//! this module only delivers it.

use crate::{MonitorGeom, MouseButton};
use anyhow::{bail, Result};

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use crate::evdev;
    use anyhow::{anyhow, Context};
    use rsoverlay_capture::portal::{self, BTN_LEFT, BTN_MIDDLE, BTN_RIGHT};
    use std::fs::{File, OpenOptions};
    use std::io::Write;
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;
    use std::sync::atomic::{AtomicU8, Ordering};
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    /// Where the last move went; buttons and the wheel follow it.
    const VIA_PORTAL: u8 = 1;
    const VIA_UINPUT: u8 = 2;
    const VIA_X11: u8 = 3;
    static MODE: AtomicU8 = AtomicU8::new(0);

    pub fn move_to(mon: &MonitorGeom, px: i32, py: i32) -> Result<()> {
        if mon.stream == 0 {
            bail!("there is no shared screen or window to point at");
        }
        // An X11 source (no portal): XTest, at the source's own place on the screen.
        if mon.stream & rsoverlay_capture::ewmh::X11_STREAM != 0 {
            rsoverlay_capture::x11::input::motion(mon.origin_x.saturating_add(px), mon.origin_y.saturating_add(py))?;
            MODE.store(VIA_X11, Ordering::Relaxed);
            return Ok(());
        }
        if rsoverlay_capture::pointer::motion(mon.stream, px, py, mon.width, mon.height) {
            MODE.store(VIA_PORTAL, Ordering::Relaxed);
            return Ok(());
        }
        let Some((fx, fy)) = rsoverlay_capture::pointer::desktop_point(mon.stream, px, py, mon.width, mon.height) else {
            bail!("the portal gave no mouse control for this window, and its place on the desktop isn't known for the uinput fallback");
        };
        dev::send(&evdev::abs_move_bytes(fx, fy))?;
        MODE.store(VIA_UINPUT, Ordering::Relaxed);
        Ok(())
    }

    pub fn button(btn: MouseButton, down: bool) -> Result<()> {
        let (portal_code, key) = match btn {
            MouseButton::Left => (BTN_LEFT, evdev::BTN_LEFT),
            MouseButton::Right => (BTN_RIGHT, evdev::BTN_RIGHT),
            MouseButton::Middle => (BTN_MIDDLE, evdev::BTN_MIDDLE),
        };
        match MODE.load(Ordering::Relaxed) {
            VIA_PORTAL if rsoverlay_capture::pointer::button(portal_code, down) => Ok(()),
            VIA_UINPUT => dev::send(&evdev::batch_bytes(&[(key, down)])),
            VIA_X11 => rsoverlay_capture::x11::input::button(
                match btn {
                    MouseButton::Left => 1,
                    MouseButton::Middle => 2,
                    MouseButton::Right => 3,
                },
                down,
            ),
            _ => bail!("no pointer to press a button on"),
        }
    }

    pub fn wheel(delta: i32, horizontal: bool) -> Result<()> {
        match MODE.load(Ordering::Relaxed) {
            VIA_PORTAL => {
                let (dx, dy) = portal::scroll_delta(delta, horizontal);
                if rsoverlay_capture::pointer::axis(dx, dy) {
                    return Ok(());
                }
                bail!("the portal session is gone")
            }
            VIA_UINPUT | VIA_X11 => {
                static REST: Mutex<[i32; 2]> = Mutex::new([0; 2]);
                let n = {
                    let mut r = REST.lock().map_err(|_| anyhow!("wheel state poisoned"))?;
                    evdev::take_notches(&mut r[usize::from(horizontal)], delta)
                };
                if n == 0 {
                    return Ok(());
                }
                if MODE.load(Ordering::Relaxed) == VIA_X11 {
                    rsoverlay_capture::x11::input::wheel(n, horizontal)
                } else {
                    dev::send(&evdev::wheel_bytes(n, horizontal))
                }
            }
            _ => bail!("no pointer to scroll"),
        }
    }

    /// Can the uinput fallback be used (for Settings / the self-test)?
    pub fn fallback_access() -> Result<(), String> {
        dev::access()
    }

    /// The uinput absolute pointer.
    mod dev {
        use super::*;

        const NODES: [&str; 2] = ["/dev/uinput", "/dev/input/uinput"];
        const NAME: &[u8] = b"RSOverlay Pointer";
        const RETRY: Duration = Duration::from_secs(5);

        struct Device {
            file: Option<File>,
            last_try: Option<Instant>,
        }

        static DEVICE: Mutex<Device> = Mutex::new(Device { file: None, last_try: None });

        #[repr(C)]
        struct Setup {
            bustype: u16,
            vendor: u16,
            product: u16,
            version: u16,
            name: [u8; 80],
            ff_effects_max: u32,
        }
        const _: () = assert!(std::mem::size_of::<Setup>() == evdev::UINPUT_SETUP_SIZE);

        #[repr(C)]
        struct AbsSetup {
            code: u16,
            absinfo: [i32; 6],
        }
        const _: () = assert!(std::mem::size_of::<AbsSetup>() == evdev::UINPUT_ABS_SETUP_SIZE);

        fn ioctl(fd: i32, req: u32, arg: usize) -> std::io::Result<()> {
            // SAFETY: `fd` is an open uinput descriptor; `arg` is an int
            // or a pointer to a live struct of the size the request encodes.
            let r = unsafe { libc::ioctl(fd, req as _, arg) };
            if r < 0 {
                Err(std::io::Error::last_os_error())
            } else {
                Ok(())
            }
        }

        fn open_node() -> Result<File> {
            let mut last = String::new();
            for node in NODES {
                match OpenOptions::new().write(true).custom_flags(libc::O_NONBLOCK).open(node) {
                    Ok(f) => return Ok(f),
                    Err(e) => last = format!("{node}: {e}"),
                }
            }
            bail!("can't open /dev/uinput for the pointer ({last})")
        }

        fn create() -> Result<File> {
            let file = open_node()?;
            let fd = file.as_raw_fd();
            for (bit, req) in [(evdev::EV_KEY, evdev::UI_SET_EVBIT), (evdev::EV_ABS, evdev::UI_SET_EVBIT), (evdev::EV_REL, evdev::UI_SET_EVBIT)] {
                ioctl(fd, req, usize::from(bit)).context("UI_SET_EVBIT")?;
            }
            for k in [evdev::BTN_LEFT, evdev::BTN_RIGHT, evdev::BTN_MIDDLE] {
                ioctl(fd, evdev::UI_SET_KEYBIT, usize::from(k)).context("UI_SET_KEYBIT")?;
            }
            for r in [evdev::REL_WHEEL, evdev::REL_HWHEEL] {
                ioctl(fd, evdev::UI_SET_RELBIT, usize::from(r)).context("UI_SET_RELBIT")?;
            }
            for a in [evdev::ABS_X, evdev::ABS_Y] {
                ioctl(fd, evdev::UI_SET_ABSBIT, usize::from(a)).context("UI_SET_ABSBIT")?;
                let setup = AbsSetup { code: a, absinfo: [0, 0, evdev::ABS_RANGE, 0, 0, 0] };
                ioctl(fd, evdev::UI_ABS_SETUP, std::ptr::addr_of!(setup) as usize).context("UI_ABS_SETUP")?;
            }
            let mut name = [0u8; 80];
            name[..NAME.len()].copy_from_slice(NAME);
            let setup = Setup { bustype: 0x06, vendor: 0x1209, product: 0x5254, version: 1, name, ff_effects_max: 0 };
            ioctl(fd, evdev::UI_DEV_SETUP, std::ptr::addr_of!(setup) as usize).context("UI_DEV_SETUP")?;
            ioctl(fd, evdev::UI_DEV_CREATE, 0).context("UI_DEV_CREATE")?;
            tracing::info!("uinput: created the virtual pointer \"RSOverlay Pointer\"");
            Ok(file)
        }

        pub fn send(bytes: &[u8]) -> Result<()> {
            let mut d = DEVICE.lock().map_err(|_| anyhow!("pointer state poisoned"))?;
            if d.file.is_none() {
                if d.last_try.is_some_and(|t| t.elapsed() < RETRY) {
                    bail!("the virtual pointer isn't available");
                }
                d.last_try = Some(Instant::now());
                d.file = Some(create()?);
            }
            let file = d.file.as_mut().expect("just created");
            match file.write(bytes) {
                Ok(n) if n == bytes.len() => Ok(()),
                Ok(n) => bail!("uinput took {n} of {} bytes", bytes.len()),
                Err(e) => {
                    d.file = None;
                    d.last_try = None;
                    Err(anyhow!("uinput write: {e}"))
                }
            }
        }

        pub fn access() -> Result<(), String> {
            let mut last = String::new();
            for node in NODES {
                match OpenOptions::new().write(true).open(node) {
                    Ok(_) => return Ok(()),
                    Err(e) => last = format!("{node}: {e}"),
                }
            }
            Err(last)
        }
    }
}

#[cfg(target_os = "linux")]
pub use linux::fallback_access;

/// Move the pointer to pixel `(px, py)` of the picture `mon` describes.
pub fn move_to(mon: &MonitorGeom, px: i32, py: i32) -> Result<()> {
    #[cfg(target_os = "linux")]
    {
        linux::move_to(mon, px, py)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (mon, px, py);
        bail!("mouse input isn't available on this platform")
    }
}

/// Press or release a button where the pointer is.
pub fn button(btn: MouseButton, down: bool) -> Result<()> {
    #[cfg(target_os = "linux")]
    {
        linux::button(btn, down)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (btn, down);
        bail!("mouse input isn't available on this platform")
    }
}

/// Scroll where the pointer is; `delta` in wheel units (120 = one notch,
/// positive = up / right).
pub fn wheel(delta: i32, horizontal: bool) -> Result<()> {
    #[cfg(target_os = "linux")]
    {
        linux::wheel(delta, horizontal)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (delta, horizontal);
        bail!("mouse input isn't available on this platform")
    }
}
