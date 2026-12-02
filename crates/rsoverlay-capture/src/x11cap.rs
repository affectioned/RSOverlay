//! Capturing a screen or a window straight from the X server, for
//! sessions without the desktop portal (a minimal window manager).
//!
//! * A window: the XComposite extension keeps a pixmap of its contents
//!   (we ask for automatic redirection ourselves, so it works with or
//!   without a compositor, and covered windows are captured whole); the
//!   XDamage extension says when it changed.
//! * A screen: the root window's pixels, one RandR monitor's rectangle.
//!
//! Pixels are fetched with MIT-SHM (`ShmGetImage` into a System V segment,
//! no copy through the X socket) and plain `GetImage` when the server
//! can't share memory, then converted by the same code the PipeWire frames
//! go through (`frames::convert_frame`) into the shared [`FrameSlot`].

use crate::ewmh;
use crate::frames::{convert_frame, FrameSlot, PixelFormat};
use crate::x11::Conn;
use anyhow::{bail, Context, Result};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use x11rb::connection::Connection as _;
use x11rb::errors::ReplyError;
use x11rb::protocol::composite::{self, ConnectionExt as _};
use x11rb::protocol::damage::{self, ConnectionExt as _};
use x11rb::protocol::shm::ConnectionExt as _;
use x11rb::protocol::xproto::{ConnectionExt as _, ImageFormat};
use x11rb::protocol::Event;

/// Screens are polled at this rate (the root window reports no damage once
/// a compositor draws elsewhere).
const SCREEN_INTERVAL: Duration = Duration::from_millis(33);
/// A window is fetched at most this often, when it changed.
const WINDOW_INTERVAL: Duration = Duration::from_millis(16);
const IDLE: Duration = Duration::from_millis(8);

/// A running X11 capture.
pub struct Started {
    pub slot: Arc<FrameSlot>,
    /// The pointer within the picture, see [`ewmh::pack_cursor`].
    pub cursor: Arc<AtomicU64>,
    pub stop: Arc<AtomicBool>,
    pub thread: std::thread::JoinHandle<()>,
    pub first_size: (u32, u32),
}

enum Target {
    Screen { x: i16, y: i16, w: u16, h: u16 },
    Window { xid: u32, damage: Option<u32> },
}

/// Start capturing the source `id` (see `ewmh::window_id`); `Ok(None)` when
/// `id` isn't an X11 source. Waits a moment for the first picture.
pub fn start(id: isize, max: (usize, usize)) -> Result<Option<Started>> {
    let screen = ewmh::monitor_index_of(id);
    let window = ewmh::xid_of(id);
    if screen.is_none() && window.is_none() {
        return Ok(None);
    }
    let conn = Conn::new()?;
    if !conn.bgrx {
        bail!("this X server's screen isn't 24-bit colour in B, G, R order, which is all the X11 capture handles");
    }
    let target = if let Some(index) = screen {
        let (x, y, w, h) = conn.monitors().get(index).map(|m| m.rect).context("that screen isn't there any more")?;
        Target::Screen { x: x as i16, y: y as i16, w: w.min(u32::from(u16::MAX)) as u16, h: h.min(u32::from(u16::MAX)) as u16 }
    } else {
        let xid = window.unwrap_or_default();
        conn.c.composite_query_version(0, 4)?.reply().context("the X server has no Composite extension, which capturing a single window needs")?;
        conn.c.composite_redirect_window(xid, composite::Redirect::AUTOMATIC)?.check().context("that window is gone or can't be captured")?;
        let damage = match conn.c.damage_query_version(1, 1).map(|c| c.reply()) {
            Ok(Ok(_)) => {
                let d = conn.c.generate_id()?;
                conn.c.damage_create(d, xid, damage::ReportLevel::NON_EMPTY)?.check().ok().map(|_| d)
            }
            _ => None,
        };
        Target::Window { xid, damage }
    };

    let slot = Arc::new(FrameSlot::default());
    let cursor = Arc::new(AtomicU64::new(ewmh::NO_CURSOR));
    let stop = Arc::new(AtomicBool::new(false));
    let thread = {
        let (slot, cursor, stop) = (slot.clone(), cursor.clone(), stop.clone());
        std::thread::Builder::new()
            .name("rso-x11-capture".into())
            .spawn(move || {
                if let Err(e) = run(&conn, &target, max, &slot, &cursor, &stop) {
                    tracing::warn!("capture: X11 source: {e:#}");
                }
                slot.end();
            })
            .context("spawning the X11 capture thread")?
    };
    let deadline = Instant::now() + Duration::from_millis(2500);
    while slot.size() == (0, 0) && !slot.ended() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(15));
    }
    if slot.ended() {
        stop.store(true, Ordering::Relaxed);
        let _ = thread.join();
        bail!("the X11 source stopped before sending a picture");
    }
    Ok(Some(Started { first_size: slot.size(), slot, cursor, stop, thread }))
}

fn run(conn: &Conn, target: &Target, max: (usize, usize), slot: &FrameSlot, cursor: &AtomicU64, stop: &AtomicBool) -> Result<()> {
    let mut grabber = Grabber::default();
    let mut scratch: Vec<u8> = Vec::new();
    let publish = |scratch: &mut Vec<u8>, (w, h): (usize, usize)| {
        slot.publish(|b| {
            std::mem::swap(b, scratch);
            (w, h)
        });
    };
    let mut pixmap = 0u32;
    let mut size = (0u16, 0u16);
    let mut dirty = true;
    let mut last_grab = Instant::now() - Duration::from_secs(1);
    let mut last_pointer = Instant::now() - Duration::from_secs(1);
    let result = (|| -> Result<()> {
        while !stop.load(Ordering::Relaxed) {
            let mut had_event = false;
            while let Some(ev) = conn.c.poll_for_event()? {
                had_event |= matches!(ev, Event::DamageNotify(_));
            }
            match target {
                Target::Screen { x, y, w, h } => {
                    if last_grab.elapsed() >= SCREEN_INTERVAL {
                        last_grab = Instant::now();
                        match grabber.grab(conn, conn.root, (*x, *y, *w, *h), max, &mut scratch) {
                            Ok(sz) => publish(&mut scratch, sz),
                            Err(GrabError::Rejected(why)) => tracing::debug!("capture: X11 screen grab: {why}"),
                            Err(GrabError::Fatal(e)) => return Err(e),
                        }
                    }
                }
                Target::Window { xid, damage } => {
                    dirty |= had_event || damage.is_none();
                    if dirty && last_grab.elapsed() >= WINDOW_INTERVAL {
                        last_grab = Instant::now();
                        let geo = match conn.c.get_geometry(*xid)?.reply() {
                            Ok(g) => g,
                            // The window was closed.
                            Err(ReplyError::X11Error(_)) => return Ok(()),
                            Err(e) => return Err(e.into()),
                        };
                        if geo.width == 0 || geo.height == 0 {
                            continue;
                        }
                        if pixmap == 0 || size != (geo.width, geo.height) {
                            if pixmap != 0 {
                                conn.c.free_pixmap(pixmap)?;
                                pixmap = 0;
                            }
                            let id = conn.c.generate_id()?;
                            // An unmapped (minimised) window has no pixmap to name.
                            match conn.c.composite_name_window_pixmap(*xid, id)?.check() {
                                Ok(()) => {
                                    pixmap = id;
                                    size = (geo.width, geo.height);
                                }
                                Err(_) => {
                                    std::thread::sleep(Duration::from_millis(250));
                                    continue;
                                }
                            }
                        }
                        // Re-arm the damage report *before* fetching, so a change
                        // during the fetch isn't lost.
                        dirty = false;
                        if let Some(d) = damage {
                            conn.c.damage_subtract(*d, x11rb::NONE, x11rb::NONE)?;
                            conn.c.flush()?;
                        }
                        match grabber.grab(conn, pixmap, (0, 0, size.0, size.1), max, &mut scratch) {
                            Ok(sz) => publish(&mut scratch, sz),
                            Err(GrabError::Rejected(why)) => {
                                // Stale pixmap (the window was remapped): name it again.
                                tracing::debug!("capture: X11 window grab: {why}");
                                conn.c.free_pixmap(pixmap)?;
                                pixmap = 0;
                                continue;
                            }
                            Err(GrabError::Fatal(e)) => return Err(e),
                        }
                    }
                }
            }
            if last_pointer.elapsed() >= SCREEN_INTERVAL {
                last_pointer = Instant::now();
                cursor.store(pointer_in(conn, target)?, Ordering::Relaxed);
            }
            std::thread::sleep(IDLE);
        }
        Ok(())
    })();
    grabber.release(conn);
    result
}

/// The pointer's place in the picture as [`ewmh::pack_cursor`] packs it.
fn pointer_in(conn: &Conn, target: &Target) -> Result<u64> {
    Ok(match target {
        Target::Screen { x, y, w, h } => {
            let p = conn.c.query_pointer(conn.root)?.reply()?;
            let (px, py) = (f32::from(p.root_x - x), f32::from(p.root_y - y));
            ewmh::pack_cursor(Some((px / f32::from(*w), py / f32::from(*h))))
        }
        Target::Window { xid, .. } => match conn.c.query_pointer(*xid)?.reply() {
            Ok(p) if p.same_screen => {
                let geo = conn.c.get_geometry(*xid)?.reply()?;
                ewmh::pack_cursor(Some((f32::from(p.win_x) / f32::from(geo.width.max(1)), f32::from(p.win_y) / f32::from(geo.height.max(1)))))
            }
            _ => ewmh::NO_CURSOR,
        },
    })
}

// --- fetching pixels --------------------------------------------------------------

enum GrabError {
    /// The server refused this one (a stale pixmap, an unmapped window).
    Rejected(String),
    /// The connection is gone.
    Fatal(anyhow::Error),
}

fn classify(e: ReplyError) -> GrabError {
    match e {
        ReplyError::X11Error(x) => GrabError::Rejected(format!("{:?}", x.error_kind)),
        ReplyError::ConnectionError(c) => GrabError::Fatal(c.into()),
    }
}

/// A System V shared-memory segment the X server writes pictures into.
struct Shm {
    seg: u32,
    addr: *mut u8,
    size: usize,
}

// SAFETY: the segment is only touched by the capture thread that made it.
unsafe impl Send for Shm {}

impl Shm {
    fn new(conn: &Conn, size: usize) -> Result<Self> {
        conn.c.shm_query_version()?.reply().context("the X server has no MIT-SHM")?;
        // SAFETY: plain System V calls; every failure path undoes what was done.
        unsafe {
            let id = libc::shmget(libc::IPC_PRIVATE, size, libc::IPC_CREAT | 0o600);
            if id < 0 {
                bail!("shmget: {}", std::io::Error::last_os_error());
            }
            let addr = libc::shmat(id, std::ptr::null(), 0);
            if addr as isize == -1 {
                let e = std::io::Error::last_os_error();
                libc::shmctl(id, libc::IPC_RMID, std::ptr::null_mut());
                bail!("shmat: {e}");
            }
            let seg = conn.c.generate_id()?;
            let attached = conn.c.shm_attach(seg, id as u32, false)?.check();
            // The segment goes away once the server and we let go of it.
            libc::shmctl(id, libc::IPC_RMID, std::ptr::null_mut());
            if let Err(e) = attached {
                libc::shmdt(addr);
                return Err(e).context("the X server couldn't attach the shared memory (a remote display?)");
            }
            Ok(Self { seg, addr: addr.cast(), size })
        }
    }

    fn release(self, conn: &Conn) {
        let _ = conn.c.shm_detach(self.seg);
        let _ = conn.c.flush();
        // SAFETY: `addr` came from `shmat` and is not used afterwards.
        unsafe {
            libc::shmdt(self.addr.cast());
        }
    }
}

struct Grabber {
    shm: Option<Shm>,
    /// Shared memory still seems possible.
    shm_ok: bool,
}

impl Default for Grabber {
    fn default() -> Self {
        Self { shm: None, shm_ok: true }
    }
}

impl Grabber {
    /// Fetch `(x, y, w, h)` of `drawable` as tightly packed BGRA into `dst`
    /// (at most `max` pixels); returns the size copied.
    fn grab(&mut self, conn: &Conn, drawable: u32, (x, y, w, h): (i16, i16, u16, u16), max: (usize, usize), dst: &mut Vec<u8>) -> Result<(usize, usize), GrabError> {
        let (wu, hu) = (usize::from(w), usize::from(h));
        let need = wu * hu * 4;
        if self.shm_ok && self.shm.as_ref().is_none_or(|s| s.size < need) {
            if let Some(old) = self.shm.take() {
                old.release(conn);
            }
            match Shm::new(conn, need.max(1 << 20)) {
                Ok(s) => self.shm = Some(s),
                Err(e) => {
                    tracing::info!("capture: X11 shared memory unavailable ({e:#}); using plain GetImage");
                    self.shm_ok = false;
                }
            }
        }
        let format = ImageFormat::Z_PIXMAP;
        if let (true, Some(shm)) = (self.shm_ok, self.shm.as_ref()) {
            let reply = conn.c.shm_get_image(drawable, x, y, w, h, u32::MAX, u8::from(format), shm.seg, 0).map_err(|e| GrabError::Fatal(e.into()))?.reply().map_err(classify)?;
            let n = (reply.size as usize).min(shm.size);
            // SAFETY: the server has written `n` bytes into the segment and
            // won't touch it until the next request.
            let src = unsafe { std::slice::from_raw_parts(shm.addr, n) };
            Ok(convert_frame(src, wu * 4, wu, hu, PixelFormat::Bgrx, max, dst))
        } else {
            let reply = conn.c.get_image(format, drawable, x, y, w, h, u32::MAX).map_err(|e| GrabError::Fatal(e.into()))?.reply().map_err(classify)?;
            Ok(convert_frame(&reply.data, wu * 4, wu, hu, PixelFormat::Bgrx, max, dst))
        }
    }

    fn release(&mut self, conn: &Conn) {
        if let Some(s) = self.shm.take() {
            s.release(conn);
        }
    }
}
