//! A virtual keyboard on Linux: `/dev/uinput` creates an input device
//! ("RSOverlay Keyboard") the compositor treats like any USB keyboard, so
//! the VR keyboard types into whatever has focus. Only the process-level
//! plumbing is here; the key tables and the event layout are in
//! [`crate::evdev`].
//!
//! Other platforms get the same functions failing with an error.

#[cfg(not(target_os = "linux"))]
#[allow(dead_code)]
mod sys {
    use anyhow::{bail, Result};

    pub fn open_device() -> Result<()> {
        bail!("the virtual keyboard is only implemented on Windows and Linux")
    }
    pub fn access() -> Result<(), String> {
        Err("the virtual keyboard is only implemented on Windows and Linux".into())
    }
    pub fn send_keys(_keys: &[(u16, bool)]) -> Result<()> {
        open_device()
    }
    pub fn press_key(_code: u16, _down: bool) -> Result<()> {
        open_device()
    }
    pub fn caps_lock_on() -> bool {
        false
    }
}

#[cfg(target_os = "linux")]
mod sys {
    use crate::evdev::{self, batch_bytes, InputEvent, EV_KEY, KEY_CAPSLOCK};
    use anyhow::{anyhow, bail, Context, Result};
    use std::fs::{File, OpenOptions};
    use std::io::Write;
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    // The record we write is the kernel's, byte for byte.
    const _: () = assert!(std::mem::size_of::<InputEvent>() == std::mem::size_of::<libc::input_event>());
    const _: () = assert!(std::mem::size_of::<InputEvent>() == evdev::EVENT_SIZE);

    const NODES: [&str; 2] = ["/dev/uinput", "/dev/input/uinput"];
    const NAME: &[u8] = b"RSOverlay Keyboard";
    /// How long to wait before opening /dev/uinput again after it failed.
    const RETRY: Duration = Duration::from_secs(5);

    struct Device {
        file: Option<File>,
        /// Keys currently held down, by key code (all declared keys are < 256).
        down: [bool; 256],
        last_try: Option<Instant>,
    }

    static DEVICE: Mutex<Device> = Mutex::new(Device { file: None, down: [false; 256], last_try: None });
    static CAPS: AtomicBool = AtomicBool::new(false);

    /// `struct uinput_setup`.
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

    fn ioctl(fd: i32, req: u32, arg: usize) -> std::io::Result<()> {
        // SAFETY: `fd` is an open uinput descriptor; `arg` is an int value
        // or a pointer to a live struct of the size the request encodes.
        let r = unsafe { libc::ioctl(fd, req as _, arg) };
        if r < 0 {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    fn create() -> Result<File> {
        let mut last = None;
        let mut file = None;
        for node in NODES {
            match OpenOptions::new().write(true).custom_flags(libc::O_NONBLOCK).open(node) {
                Ok(f) => {
                    file = Some(f);
                    break;
                }
                Err(e) => last = Some((node, e)),
            }
        }
        let Some(file) = file else {
            let (node, e) = last.expect("a node was tried");
            bail!("{}", open_error(node, &e));
        };
        let fd = file.as_raw_fd();
        ioctl(fd, evdev::UI_SET_EVBIT, usize::from(EV_KEY)).context("UI_SET_EVBIT")?;
        for k in evdev::supported_keys() {
            ioctl(fd, evdev::UI_SET_KEYBIT, usize::from(k)).context("UI_SET_KEYBIT")?;
        }
        let mut name = [0u8; 80];
        name[..NAME.len()].copy_from_slice(NAME);
        // BUS_VIRTUAL
        let setup = Setup { bustype: 0x06, vendor: 0x1209, product: 0x5253, version: 1, name, ff_effects_max: 0 };
        ioctl(fd, evdev::UI_DEV_SETUP, std::ptr::addr_of!(setup) as usize).context("UI_DEV_SETUP")?;
        ioctl(fd, evdev::UI_DEV_CREATE, 0).context("UI_DEV_CREATE")?;
        tracing::info!("uinput: created the virtual keyboard \"RSOverlay Keyboard\"");
        Ok(file)
    }

    fn open_error(node: &str, e: &std::io::Error) -> String {
        match e.kind() {
            std::io::ErrorKind::PermissionDenied => format!("no permission to write {node} (add your user to the input group, or a udev rule)"),
            std::io::ErrorKind::NotFound => format!("{node} doesn't exist (the uinput kernel module isn't loaded)"),
            _ => format!("couldn't open {node}: {e}"),
        }
    }

    /// Open the device now if it isn't (the compositor needs a moment to
    /// notice a new keyboard, so the app creates it at start-up).
    pub fn open_device() -> Result<()> {
        let mut d = DEVICE.lock().map_err(|_| anyhow!("uinput state poisoned"))?;
        ensure(&mut d)
    }

    fn ensure(d: &mut Device) -> Result<()> {
        if d.file.is_some() {
            return Ok(());
        }
        if d.last_try.is_some_and(|t| t.elapsed() < RETRY) {
            bail!("the virtual keyboard isn't available (see Settings)");
        }
        d.last_try = Some(Instant::now());
        match create() {
            Ok(f) => {
                d.file = Some(f);
                Ok(())
            }
            Err(e) => {
                tracing::warn!("uinput: {e:#}");
                Err(e)
            }
        }
    }

    /// Can /dev/uinput be written (without creating anything)? The error
    /// is what Settings shows.
    pub fn access() -> Result<(), String> {
        if DEVICE.lock().is_ok_and(|d| d.file.is_some()) {
            return Ok(());
        }
        let mut last = String::new();
        for node in NODES {
            match OpenOptions::new().write(true).open(node) {
                Ok(_) => return Ok(()),
                Err(e) => last = open_error(node, &e),
            }
        }
        Err(last)
    }

    fn write_all(d: &mut Device, bytes: &[u8]) -> Result<()> {
        let file = d.file.as_mut().ok_or_else(|| anyhow!("no virtual keyboard"))?;
        // One write per batch; the kernel takes whole events, so a short
        // or failed write is a broken device.
        match file.write(bytes) {
            Ok(n) if n == bytes.len() => Ok(()),
            Ok(n) => bail!("uinput took {n} of {} bytes", bytes.len()),
            Err(e) => {
                // The device is gone (EIO / ENODEV): create it again next time.
                d.file = None;
                d.down = [false; 256];
                d.last_try = None;
                Err(anyhow!("uinput write: {e}"))
            }
        }
    }

    /// Presses / releases in order, as one write.
    pub fn send_keys(keys: &[(u16, bool)]) -> Result<()> {
        let mut d = DEVICE.lock().map_err(|_| anyhow!("uinput state poisoned"))?;
        ensure(&mut d)?;
        let mut keys = keys.to_vec();
        track(&mut d, &mut keys);
        write_all(&mut d, &batch_bytes(&keys))
    }

    /// Keep what's held, and turn a press of a key that is already down
    /// into release + press: Windows treats that as a repeated key-down,
    /// but libinput ignores the kernel's own repeat events, so a release
    /// first is what makes a held key type again.
    fn track(d: &mut Device, keys: &mut Vec<(u16, bool)>) {
        let mut out = Vec::with_capacity(keys.len());
        for &(code, down) in keys.iter() {
            if down {
                let slot = &mut d.down[usize::from(code) & 0xFF];
                if std::mem::replace(slot, true) {
                    out.push((code, false));
                }
                if code == KEY_CAPSLOCK {
                    CAPS.fetch_xor(true, Ordering::Relaxed);
                }
            } else {
                d.down[usize::from(code) & 0xFF] = false;
            }
            out.push((code, down));
        }
        *keys = out;
    }

    pub fn press_key(code: u16, down: bool) -> Result<()> {
        send_keys(&[(code, down)])
    }

    /// Our own idea of Caps Lock (toggled by presses we sent).
    pub fn caps_lock_on() -> bool {
        CAPS.load(Ordering::Relaxed)
    }
}

use crate::evdev::{self, KEY_LEFTSHIFT};
use anyhow::{anyhow, Result};
use std::collections::HashSet;
use std::sync::Mutex;

/// Create the virtual keyboard now (see `sys::open_device`).
pub fn open() -> Result<()> {
    sys::open_device()
}

/// `Ok` when the virtual keyboard can be used, else why not, in words for
/// Settings.
pub fn access() -> Result<(), String> {
    sys::access()
}

/// A hardware key by Set-1 scan code, press or release (the VR
/// keyboard's path).
pub fn send_scan(scan: u16, ext: bool, down: bool) -> Result<()> {
    let code = evdev::scan_key(scan, ext).ok_or_else(|| anyhow!("no Linux key for scan code {scan:#x}"))?;
    sys::press_key(code, down)
}

pub fn caps_lock_on() -> bool {
    sys::caps_lock_on()
}

/// Press a key (and hold the listed modifiers around it).
pub fn tap_with(mods: &[u16], key: u16, shift: bool) -> Result<()> {
    let mut keys: Vec<(u16, bool)> = Vec::with_capacity(mods.len() * 2 + 4);
    if shift && !mods.contains(&KEY_LEFTSHIFT) {
        keys.push((KEY_LEFTSHIFT, true));
    }
    keys.extend(mods.iter().map(|&m| (m, true)));
    keys.push((key, true));
    keys.push((key, false));
    keys.extend(mods.iter().rev().map(|&m| (m, false)));
    if shift && !mods.contains(&KEY_LEFTSHIFT) {
        keys.push((KEY_LEFTSHIFT, false));
    }
    sys::send_keys(&keys)
}

/// Type one character on a US layout. Characters it can't produce are
/// skipped (logged once each) and reported as an error.
pub fn type_char(c: char) -> Result<()> {
    static SKIPPED: Mutex<Option<HashSet<char>>> = Mutex::new(None);
    match evdev::char_key(c) {
        Some((key, shift)) => tap_with(&[], key, shift),
        None => {
            let first = SKIPPED.lock().map(|mut s| s.get_or_insert_with(HashSet::new).insert(c)).unwrap_or(false);
            if first {
                tracing::info!("uinput: can't type {c:?} on a US layout; skipped");
            }
            Err(anyhow!("{c:?} isn't on a US layout"))
        }
    }
}
