//! Desktop and window capture on Linux PCs through the XDG desktop portal.
//!
//! The portal (`org.freedesktop.portal.ScreenCast`, paired with
//! `RemoteDesktop` for mouse input) shows the desktop's own "what do you
//! want to share" dialog, then hands over a PipeWire stream per screen /
//! window the user picked. This module talks D-Bus (zbus, blocking, on
//! background threads), keeps the granted streams, saves the portal's
//! restore tokens so screens come back without asking, and starts a
//! PipeWire capture per stream (`pw.rs`).
//!
//! The answers' meaning, the saved tokens and the pointer maths are in
//! `portal.rs` (tested everywhere); this file is the part that needs a
//! desktop to run.

use crate::ewmh;
use crate::dmabuf::{self, CapturePath, DmaCaps};
use crate::frames::FrameSlot;
use crate::portal::{self, GrantStore, PointerOp, SourceKind, StreamInfo};
use anyhow::{anyhow, bail, Context, Result};
use std::collections::HashMap;
use std::os::fd::OwnedFd as StdFd;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};
use zbus::blocking::{Connection, Proxy};
use zbus::zvariant::{ObjectPath, OwnedFd, OwnedObjectPath, OwnedValue, Value};

const DEST: &str = "org.freedesktop.portal.Desktop";
const ROOT: &str = "/org/freedesktop/portal/desktop";
const SCREENCAST: &str = "org.freedesktop.portal.ScreenCast";
const REMOTE: &str = "org.freedesktop.portal.RemoteDesktop";
const REQUEST: &str = "org.freedesktop.portal.Request";
const SESSION: &str = "org.freedesktop.portal.Session";

type Options<'a> = HashMap<&'a str, Value<'a>>;

/// The user closed the portal's dialog.
#[derive(Debug)]
pub struct Cancelled;

impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("cancelled")
    }
}

impl std::error::Error for Cancelled {}

// --- the D-Bus connection -----------------------------------------------

static CONN: Mutex<Option<Connection>> = Mutex::new(None);

fn connection() -> Result<Connection> {
    let mut c = CONN.lock().map_err(|_| anyhow!("portal state poisoned"))?;
    if c.is_none() {
        *c = Some(Connection::session().context("no D-Bus session bus")?);
    }
    Ok(c.clone().expect("just set"))
}

fn forget_connection() {
    if let Ok(mut c) = CONN.lock() {
        *c = None;
    }
}

fn portal_proxy(conn: &Connection, iface: &'static str) -> Result<Proxy<'static>> {
    Proxy::new(conn, DEST, ROOT, iface).with_context(|| format!("proxy for {iface}"))
}

/// Call a portal method that answers through a `Request` object and wait
/// for its `Response` signal. The signal is subscribed before the call:
/// the portal can answer before the call returns.
fn request(conn: &Connection, iface: &'static str, method: &'static str, token: &str, body: &(impl serde::Serialize + zbus::zvariant::DynamicType)) -> Result<HashMap<String, OwnedValue>> {
    let unique = conn.unique_name().ok_or_else(|| anyhow!("the bus gave no name"))?.to_string();
    let expected = portal::request_path(&unique, token);
    let signals = Proxy::new(conn, DEST, expected.clone(), REQUEST)?;
    let mut responses = signals.receive_signal("Response")?;
    let handle: OwnedObjectPath = portal_proxy(conn, iface)?.call(method, body).with_context(|| format!("{iface}.{method}"))?;
    // Portals older than 0.9 pick their own request path: listen there.
    if handle.as_str() != expected {
        let signals = Proxy::new(conn, DEST, handle.as_str().to_string(), REQUEST)?;
        responses = signals.receive_signal("Response")?;
    }
    let msg = responses.next().ok_or_else(|| anyhow!("the portal never answered {method}"))?;
    let (code, results): (u32, HashMap<String, OwnedValue>) = msg.body().deserialize().with_context(|| format!("{method} response"))?;
    match portal::response_error(code) {
        None => Ok(results),
        Some("cancelled") => Err(Cancelled.into()),
        Some(why) => bail!("{method}: {why}"),
    }
}

// --- reading the portal's answers ---------------------------------------

/// Strip the `Value::Value` variant wrappers a{sv} dictionaries carry.
fn plain<'a, 'b>(v: &'a Value<'b>) -> &'a Value<'b> {
    match v {
        Value::Value(inner) => plain(inner),
        other => other,
    }
}

fn string_of(v: &Value) -> Option<String> {
    match plain(v) {
        Value::Str(s) => Some(s.as_str().to_string()),
        Value::ObjectPath(p) => Some(p.as_str().to_string()),
        _ => None,
    }
}

fn u32_of(v: &Value) -> Option<u32> {
    match plain(v) {
        Value::U32(n) => Some(*n),
        _ => None,
    }
}

fn pair_of(v: &Value) -> Option<(i32, i32)> {
    let Value::Structure(s) = plain(v) else { return None };
    match s.fields() {
        [a, b] => match (plain(a), plain(b)) {
            (Value::I32(a), Value::I32(b)) => Some((*a, *b)),
            _ => None,
        },
        _ => None,
    }
}

/// The `streams` of a `Start` response: `a(ua{sv})`.
fn parse_streams(results: &HashMap<String, OwnedValue>) -> Vec<StreamInfo> {
    let Some(Value::Array(list)) = results.get("streams").map(|v| plain(v)) else { return Vec::new() };
    let mut out = Vec::new();
    for item in list.iter() {
        let Value::Structure(s) = plain(item) else { continue };
        let [node, Value::Dict(props)] = s.fields() else { continue };
        let Some(node) = u32_of(node) else { continue };
        let get = |key: &str| -> Option<Value<'_>> {
            props.iter().find(|(k, _)| string_of(k).as_deref() == Some(key)).and_then(|(_, v)| v.try_clone().ok())
        };
        let st = get("source_type").and_then(|v| u32_of(&v));
        let pos = get("position").and_then(|v| pair_of(&v));
        let size = get("size").and_then(|v| pair_of(&v));
        let id = get("id").and_then(|v| string_of(&v)).or_else(|| get("mapping_id").and_then(|v| string_of(&v)));
        out.push(StreamInfo::from_parts(node, st, pos, size, id));
    }
    out
}

// --- one portal session ---------------------------------------------------

/// A live portal session: the streams it granted, the PipeWire connection
/// to them, and (when RemoteDesktop is there) the means to move the mouse.
pub struct Session {
    conn: Connection,
    path: String,
    /// RemoteDesktop pointer control was granted.
    pub pointer: bool,
    pipewire: StdFd,
    pub streams: Vec<StreamInfo>,
    /// The portal's restore token for what was picked (empty: none).
    pub restore_token: String,
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Ok(p) = Proxy::new(&self.conn, DEST, self.path.clone(), SESSION) {
            let _: Result<(), _> = p.call("Close", &());
        }
    }
}

impl Session {
    fn session_path(&self) -> Result<ObjectPath<'_>> {
        Ok(ObjectPath::try_from(self.path.as_str())?)
    }

    fn notify(&self, op: PointerOp) -> Result<()> {
        if !self.pointer {
            bail!("no pointer access in this portal session");
        }
        let p = portal_proxy(&self.conn, REMOTE)?;
        let s = self.session_path()?;
        match op {
            PointerOp::Motion { node, x, y } => p.call_noreply("NotifyPointerMotionAbsolute", &(s, Options::new(), node, x, y))?,
            PointerOp::Button { code, down } => p.call_noreply("NotifyPointerButton", &(s, Options::new(), code, u32::from(down)))?,
            PointerOp::Axis { dx, dy } => p.call_noreply("NotifyPointerAxis", &(s, Options::new(), dx, dy))?,
        }
        Ok(())
    }
}

/// Ask the portal for screens / windows: its own dialog opens, and the
/// answer is a session holding PipeWire streams. `restore` is a saved
/// token (no dialog when the portal still honours it). Pointer control is
/// requested alongside; a portal without RemoteDesktop gets a plain
/// screen-cast session.
fn share(restore: Option<&str>) -> Result<Session> {
    let conn = connection()?;
    match start_session(&conn, restore, true) {
        Ok(s) => Ok(s),
        Err(e) if e.downcast_ref::<Cancelled>().is_some() => Err(e),
        Err(e) => {
            tracing::info!("capture: no RemoteDesktop session ({e:#}); sharing without mouse control");
            start_session(&conn, restore, false)
        }
    }
}

fn start_session(conn: &Connection, restore: Option<&str>, with_remote: bool) -> Result<Session> {
    static N: AtomicU32 = AtomicU32::new(1);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let sc = portal_proxy(conn, SCREENCAST)?;
    let sc_version: u32 = sc.get_property("version").context("the desktop portal has no ScreenCast (install xdg-desktop-portal and your desktop's backend)")?;
    let source_types: u32 = sc.get_property("AvailableSourceTypes").unwrap_or(portal::SOURCE_MONITOR | portal::SOURCE_WINDOW);
    let cursors: u32 = sc.get_property("AvailableCursorModes").unwrap_or(0);
    let rd_version: Option<u32> = if with_remote { portal_proxy(conn, REMOTE).ok().and_then(|p| p.get_property("version").ok()) } else { None };
    let remote = rd_version.is_some();
    let persist = portal::can_persist(sc_version, rd_version);
    let types = portal::pick_source_types(source_types);
    if types == 0 {
        bail!("the portal offers neither screens nor windows");
    }

    let iface: &'static str = if remote { REMOTE } else { SCREENCAST };
    let (t_create, t_session) = (portal::token("rso_create", n), portal::token("rso_session", n));
    let mut o = Options::new();
    o.insert("handle_token", Value::from(t_create.as_str()));
    o.insert("session_handle_token", Value::from(t_session.as_str()));
    let res = request(conn, iface, "CreateSession", &t_create, &(o,))?;
    let path = res.get("session_handle").and_then(|v| string_of(v)).ok_or_else(|| anyhow!("CreateSession gave no session"))?;
    // From here a failure must still close the session: build the value
    // first (its Drop closes the session).
    let mut session = Session { conn: conn.clone(), path, pointer: false, pipewire: dummy_fd()?, streams: Vec::new(), restore_token: String::new() };

    let persist_opts = |o: &mut Options<'_>, tok: &'_ Option<String>| {
        if persist {
            o.insert("persist_mode", Value::from(portal::PERSIST_UNTIL_REVOKED));
            if let Some(t) = tok {
                o.insert("restore_token", Value::from(t.clone()));
            }
        }
    };
    let restore_owned = restore.map(str::to_string);

    if remote {
        let t = portal::token("rso_devices", n);
        let mut o = Options::new();
        o.insert("handle_token", Value::from(t.as_str()));
        o.insert("types", Value::from(portal::DEVICE_POINTER));
        persist_opts(&mut o, &restore_owned);
        request(conn, REMOTE, "SelectDevices", &t, &(session.session_path()?, o))?;
    }
    let t = portal::token("rso_sources", n);
    let mut o = Options::new();
    o.insert("handle_token", Value::from(t.as_str()));
    o.insert("types", Value::from(types));
    o.insert("multiple", Value::from(true));
    o.insert("cursor_mode", Value::from(portal::pick_cursor_mode(cursors)));
    if !remote {
        persist_opts(&mut o, &restore_owned);
    }
    request(conn, SCREENCAST, "SelectSources", &t, &(session.session_path()?, o))?;

    let t = portal::token("rso_start", n);
    let mut o = Options::new();
    o.insert("handle_token", Value::from(t.as_str()));
    let res = request(conn, iface, "Start", &t, &(session.session_path()?, "", o))?;
    session.streams = parse_streams(&res);
    if session.streams.is_empty() {
        bail!("nothing was shared");
    }
    session.pointer = remote && res.get("devices").and_then(|v| u32_of(v)).is_some_and(|d| d & portal::DEVICE_POINTER != 0);
    session.restore_token = res.get("restore_token").and_then(|v| string_of(v)).unwrap_or_default();

    let fd: OwnedFd = portal_proxy(conn, SCREENCAST)?
        .call("OpenPipeWireRemote", &(session.session_path()?, Options::new()))
        .context("ScreenCast.OpenPipeWireRemote")?;
    session.pipewire = fd.into();
    tracing::info!(
        "capture: portal shared {} (pointer control: {})",
        portal::describe(&session.streams),
        if session.pointer { "yes" } else { "no" }
    );
    Ok(session)
}

/// A placeholder descriptor until the real PipeWire one arrives (so
/// `Session` can exist, and be closed on `Drop`, before `OpenPipeWireRemote`).
fn dummy_fd() -> Result<StdFd> {
    std::fs::File::open("/dev/null").map(Into::into).context("opening /dev/null")
}

// --- what is shared right now -------------------------------------------

/// A shared stream as the app sees it.
#[derive(Clone, Debug)]
pub struct Shared {
    /// Process-wide id (the `hwnd` of a Linux capture source).
    pub id: isize,
    pub label: String,
    pub kind: SourceKind,
    pub node_id: u32,
    pub position: Option<(i32, i32)>,
    pub size: Option<(u32, u32)>,
    /// The portal's own id for the source (KDE: maybe the window's KWin id).
    pub mapping: Option<String>,
}

struct Entry {
    info: Shared,
    session: Arc<Session>,
}

static ENTRIES: Mutex<Vec<Entry>> = Mutex::new(Vec::new());
static NEXT_ID: AtomicU32 = AtomicU32::new(1);
static NOTICE: Mutex<String> = Mutex::new(String::new());
static BUSY: AtomicBool = AtomicBool::new(false);

fn notice(s: impl Into<String>) {
    if let Ok(mut n) = NOTICE.lock() {
        *n = s.into();
    }
}

/// The last thing worth telling the user ("cancelled", an error), cleared
/// by the next share.
pub fn last_notice() -> String {
    NOTICE.lock().map(|n| n.clone()).unwrap_or_default()
}

/// A share dialog is open (or restoring) right now.
pub fn busy() -> bool {
    BUSY.load(Ordering::Relaxed)
}

/// Everything shared and still alive, screens first in the order they
/// were granted. On an X11 session the open windows are always there too
/// (no dialog to pick them), and so are the screens when the desktop has
/// no portal to share them through.
pub fn shared() -> Vec<Shared> {
    let mut v: Vec<Shared> = match ENTRIES.lock() {
        Ok(e) => e.iter().map(|e| e.info.clone()).collect(),
        Err(_) => Vec::new(),
    };
    v.sort_by_key(|s| (s.kind == SourceKind::Window, s.id));
    if crate::x11::usable() {
        v.extend(x11_sources(!portal_available()));
    }
    v
}

/// The X11 screens (when asked) and windows as shared entries; their ids
/// are in the X11 ranges of `ewmh`, and their stream is `X11_STREAM`.
fn x11_sources(screens: bool) -> Vec<Shared> {
    let mut out = Vec::new();
    if screens {
        for (i, m) in crate::x11::list_monitors().unwrap_or_default().into_iter().enumerate() {
            let (x, y, w, h) = m.rect;
            let label = if m.name.is_empty() { format!("Screen {} ({w}×{h})", i + 1) } else { format!("{} ({w}×{h})", m.name) };
            out.push(Shared { id: ewmh::monitor_id(i), label, kind: SourceKind::Monitor, node_id: ewmh::X11_STREAM, position: Some((x, y)), size: Some((w, h)), mapping: None });
        }
    }
    for w in crate::x11::list_windows().unwrap_or_default() {
        out.push(Shared { id: ewmh::window_id(w.xid), label: w.title, kind: SourceKind::Window, node_id: ewmh::X11_STREAM, position: None, size: None, mapping: None });
    }
    out
}

/// One portal share by id (for matching it to a window on KDE).
pub fn shared_info(id: isize) -> Option<Shared> {
    ENTRIES.lock().ok()?.iter().find(|e| e.info.id == id).map(|e| e.info.clone())
}

fn find(id: isize) -> Option<(Shared, Arc<Session>)> {
    ENTRIES.lock().ok()?.iter().find(|e| e.info.id == id).map(|e| (e.info.clone(), e.session.clone()))
}

/// Stop sharing one stream (its capture ended, or the user removed it).
/// The portal session closes with its last stream.
pub fn unshare(id: isize) {
    if let Ok(mut e) = ENTRIES.lock() {
        e.retain(|x| x.info.id != id);
    }
}

fn register(session: Session) -> usize {
    let session = Arc::new(session);
    let mut entries = ENTRIES.lock().unwrap_or_else(|e| e.into_inner());
    let mut screens = entries.iter().filter(|e| e.info.kind != SourceKind::Window).count();
    let mut windows = entries.iter().filter(|e| e.info.kind == SourceKind::Window).count();
    for s in &session.streams {
        let label = match s.kind {
            SourceKind::Window => {
                windows += 1;
                format!("Shared window {windows}")
            }
            _ => {
                screens += 1;
                match s.size {
                    Some((w, h)) => format!("Screen {screens} ({w}×{h})"),
                    None => format!("Screen {screens}"),
                }
            }
        };
        entries.push(Entry {
            info: Shared { id: NEXT_ID.fetch_add(1, Ordering::Relaxed) as isize, label, kind: s.kind, node_id: s.node_id, position: s.position, size: s.size, mapping: s.id.clone() },
            session: session.clone(),
        });
    }
    session.streams.len()
}

// --- availability -------------------------------------------------------------

/// Can this machine capture its desktop at all: through the portal, or
/// (on an X11 session) straight from the X server.
pub fn available() -> bool {
    portal_available() || crate::x11::usable()
}

/// Can this machine share its desktop through the portal: a desktop
/// session with the portal (not the Steam Frame's gamescope). Checked at
/// most every 30 s once it failed, so the UI can ask every frame.
pub fn portal_available() -> bool {
    static CACHE: Mutex<Option<(bool, Instant)>> = Mutex::new(None);
    if portal::in_gamescope(|k| std::env::var(k).ok()) {
        return false;
    }
    let Ok(mut c) = CACHE.lock() else { return false };
    if let Some((ok, at)) = *c {
        if ok || at.elapsed() < Duration::from_secs(30) {
            return ok;
        }
    }
    let ok = connection().and_then(|conn| portal_proxy(&conn, SCREENCAST)?.get_property::<u32>("version").context("no ScreenCast portal")).is_ok();
    if !ok {
        forget_connection();
    }
    *c = Some((ok, Instant::now()));
    ok
}

/// For `--linux-selftest`.
pub fn report() -> String {
    use std::fmt::Write;
    let mut out = String::new();
    if portal::in_gamescope(|k| std::env::var(k).ok()) {
        return "gamescope session: no desktop portal, capture is off
".into();
    }
    let conn = match connection() {
        Ok(c) => c,
        Err(e) => return format!("no D-Bus session bus: {e:#}
"),
    };
    for (iface, name) in [(SCREENCAST, "ScreenCast"), (REMOTE, "RemoteDesktop")] {
        match portal_proxy(&conn, iface).and_then(|p| Ok(p.get_property::<u32>("version")?)) {
            Ok(v) => {
                let _ = writeln!(out, "{name} portal: version {v}");
            }
            Err(e) => {
                let _ = writeln!(out, "{name} portal: not there ({e:#})");
            }
        }
    }
    if let Ok(p) = portal_proxy(&conn, SCREENCAST) {
        let _ = writeln!(
            out,
            "source types {:?}, cursor modes {:?}",
            p.get_property::<u32>("AvailableSourceTypes").ok(),
            p.get_property::<u32>("AvailableCursorModes").ok()
        );
    }
    let _ = writeln!(out, "PipeWire frames: {}", if cfg!(feature = "pipewire") { "built in" } else { "not in this build (cargo feature pipewire)" });
    let _ = writeln!(out, "capture path override: RSOVERLAY_CAPTURE={:?} (shm forces shared memory)", std::env::var("RSOVERLAY_CAPTURE").unwrap_or_default());
    let _ = writeln!(out, "saved screens: {}", GrantStore::load(&store_path()).grants.len());
    out.push_str(&crate::x11::report());
    out
}

// --- sharing and restoring -------------------------------------------------

fn store_path() -> std::path::PathBuf {
    rsoverlay_core::Config::default_path().with_file_name("portal.json")
}

/// Open the portal's picker (on a background thread: the dialog waits for
/// the user) and share what they pick. `done` gets how many streams were
/// added, or why not (`"cancelled"` when the dialog was closed).
pub fn request_share(done: impl FnOnce(Result<usize, String>) + Send + 'static) {
    if BUSY.swap(true, Ordering::AcqRel) {
        done(Err("a share dialog is already open".into()));
        return;
    }
    notice("");
    let spawned = std::thread::Builder::new().name("rso-portal".into()).spawn(move || {
        let r = share(None);
        BUSY.store(false, Ordering::Release);
        match r {
            Ok(session) => {
                remember(None, &session);
                done(Ok(register(session)));
            }
            Err(e) => {
                let msg = if e.downcast_ref::<Cancelled>().is_some() { "cancelled".to_string() } else { format!("{e:#}") };
                if msg != "cancelled" {
                    tracing::warn!("capture: share failed: {msg}");
                    forget_connection();
                }
                notice(msg.clone());
                done(Err(msg));
            }
        }
    });
    if spawned.is_err() {
        BUSY.store(false, Ordering::Release);
    }
}

fn remember(old: Option<&str>, session: &Session) {
    let path = store_path();
    let mut store = GrantStore::load(&path);
    let monitors_only = session.streams.iter().all(|s| s.kind != SourceKind::Window);
    store.remember(old, &session.restore_token, &portal::describe(&session.streams), monitors_only);
    if let Err(e) = store.save(&path) {
        tracing::warn!("capture: saving {}: {e}", path.display());
    }
}

/// Share the screens the user picked last time again, without asking (the
/// portal's restore tokens). Windows aren't restored this way: they may be
/// gone, and then the portal would ask. Runs on a background thread.
pub fn restore_saved() {
    if !available() || BUSY.swap(true, Ordering::AcqRel) {
        return;
    }
    let grants = GrantStore::load(&store_path()).silent();
    if grants.is_empty() {
        BUSY.store(false, Ordering::Release);
        return;
    }
    let spawned = std::thread::Builder::new().name("rso-portal-restore".into()).spawn(move || {
        for g in grants {
            match share(Some(&g.token)) {
                Ok(session) => {
                    remember(Some(&g.token), &session);
                    let n = register(session);
                    tracing::info!("capture: restored {} ({n} streams)", g.label);
                }
                Err(e) => {
                    tracing::info!("capture: couldn't restore {}: {e:#}", g.label);
                    let path = store_path();
                    let mut store = GrantStore::load(&path);
                    store.forget(&g.token);
                    let _ = store.save(&path);
                }
            }
        }
        BUSY.store(false, Ordering::Release);
    });
    if spawned.is_err() {
        BUSY.store(false, Ordering::Release);
    }
}

// --- capturing a stream ---------------------------------------------------------

/// A running PipeWire capture of one shared stream.
pub struct LinuxCapture {
    pub slot: Arc<FrameSlot>,
    pub id: isize,
    pub node_id: u32,
    /// Size of the first frame (`0 x 0` when none arrived in time).
    pub first_size: (u32, u32),
    /// Where the pointer is in the picture, for sources whose frames come
    /// without it (X11): see `ewmh::unpack_cursor`.
    cursor: Option<Arc<std::sync::atomic::AtomicU64>>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl LinuxCapture {
    /// Start capturing shared stream `id`; waits a moment for the first
    /// frame so the texture can be sized from it. `max` is the largest
    /// frame the caller's texture can hold (shared-memory frames; DMA-BUF
    /// frames are as big as they are). `dma` is what the GPU can import
    /// (see [`crate::dmabuf`]): with it the stream is offered DMA-BUFs
    /// first and shared memory as the fallback; `None` offers memory only.
    pub fn start(id: isize, max: (usize, usize), dma: Option<DmaCaps>) -> Result<Self> {
        if let Some(x) = crate::x11cap::start(id, max)? {
            return Ok(Self { first_size: x.first_size, slot: x.slot, id, node_id: ewmh::X11_STREAM, cursor: Some(x.cursor), stop: x.stop, thread: Some(x.thread) });
        }
        let (info, session) = find(id).ok_or_else(|| anyhow!("that screen or window isn't shared any more"))?;
        let slot = Arc::new(FrameSlot::default());
        let stop = Arc::new(AtomicBool::new(false));
        let forced = std::env::var("RSOVERLAY_CAPTURE").ok();
        let offer = match dmabuf::plan(forced.as_deref(), dma.as_ref()) {
            Ok(()) => dma,
            Err(why) => {
                slot.set_path(CapturePath::Shm(why));
                None
            }
        };
        let thread = spawn_pipewire(&session, info.node_id, slot.clone(), stop.clone(), max, offer)?;
        let deadline = Instant::now() + Duration::from_millis(2500);
        while slot.size() == (0, 0) && !slot.ended() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(15));
        }
        if slot.ended() {
            stop.store(true, Ordering::Relaxed);
            let _ = thread.join();
            unshare(id);
            bail!("{} stopped before sending a picture", info.label);
        }
        tracing::info!("capture path for {}: {}", info.label, slot.path().map_or_else(|| "not known yet".to_string(), CapturePath::describe));
        Ok(Self { first_size: slot.size(), slot, id, node_id: info.node_id, cursor: None, stop, thread: Some(thread) })
    }

    /// The pointer's place in the picture (`0..1` each way), when this
    /// source reports it (X11 sources do; PipeWire streams carry the cursor
    /// in the picture).
    pub fn cursor(&self) -> Option<(f32, f32)> {
        ewmh::unpack_cursor(self.cursor.as_ref()?.load(Ordering::Relaxed))
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for LinuxCapture {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(feature = "pipewire")]
fn spawn_pipewire(session: &Arc<Session>, node: u32, slot: Arc<FrameSlot>, stop: Arc<AtomicBool>, max: (usize, usize), dma: Option<DmaCaps>) -> Result<std::thread::JoinHandle<()>> {
    let fd = session.pipewire.try_clone().context("duplicating the PipeWire connection")?;
    let keep = session.clone();
    std::thread::Builder::new()
        .name("rso-pipewire".into())
        .spawn(move || {
            if let Err(e) = crate::pw::run(fd, node, slot.clone(), stop, max, dma) {
                tracing::warn!("capture: PipeWire stream {node}: {e:#}");
            }
            slot.end();
            drop(keep);
        })
        .context("spawning the PipeWire thread")
}

#[cfg(not(feature = "pipewire"))]
fn spawn_pipewire(_session: &Arc<Session>, _node: u32, slot: Arc<FrameSlot>, _stop: Arc<AtomicBool>, _max: (usize, usize), _dma: Option<DmaCaps>) -> Result<std::thread::JoinHandle<()>> {
    slot.set_path(CapturePath::Shm(crate::dmabuf::ShmWhy::NoPipewire));
    bail!("this build of RSOverlay was made without PipeWire support (cargo feature `pipewire`)")
}

// --- the mouse ------------------------------------------------------------------------

/// Pointer control for shared streams, used by the input crate.
pub mod pointer {
    use super::*;

    struct Worker {
        tx: mpsc::Sender<(Arc<Session>, PointerOp)>,
    }

    static WORKER: Mutex<Option<Worker>> = Mutex::new(None);
    /// The session of the last pointer move: buttons and the wheel go
    /// where the pointer is.
    static ACTIVE: Mutex<Option<Arc<Session>>> = Mutex::new(None);

    fn session_for(node: u32) -> Option<Arc<Session>> {
        ENTRIES.lock().ok()?.iter().find(|e| e.info.node_id == node).map(|e| e.session.clone())
    }

    fn send(session: Arc<Session>, op: PointerOp) -> bool {
        let Ok(mut w) = WORKER.lock() else { return false };
        if w.is_none() {
            let (tx, rx) = mpsc::channel::<(Arc<Session>, PointerOp)>();
            let spawned = std::thread::Builder::new().name("rso-portal-pointer".into()).spawn(move || {
                while let Ok(first) = rx.recv() {
                    let mut batch = vec![first];
                    while let Ok(more) = rx.try_recv() {
                        batch.push(more);
                    }
                    // Moves of one session only collapse with each other.
                    let mut run: Vec<(Arc<Session>, PointerOp)> = Vec::new();
                    for (s, op) in batch {
                        if run.last().is_some_and(|(p, _)| !Arc::ptr_eq(p, &s)) {
                            flush(std::mem::take(&mut run));
                        }
                        run.push((s, op));
                    }
                    flush(run);
                }
            });
            if spawned.is_err() {
                return false;
            }
            *w = Some(Worker { tx });
        }
        w.as_ref().is_some_and(|w| w.tx.send((session, op)).is_ok())
    }

    fn flush(run: Vec<(Arc<Session>, PointerOp)>) {
        let Some((session, _)) = run.first().cloned() else { return };
        for op in portal::coalesce(run.into_iter().map(|(_, op)| op).collect()) {
            if let Err(e) = session.notify(op) {
                tracing::debug!("capture: pointer {op:?}: {e:#}");
            }
        }
    }

    /// Can the mouse be moved on this stream through the portal?
    pub fn available(node: u32) -> bool {
        session_for(node).is_some_and(|s| s.pointer)
    }

    /// Move the pointer to pixel `(px, py)` of a `w` x `h` picture of the
    /// stream. `false` when the portal can't (the caller falls back).
    pub fn motion(node: u32, px: i32, py: i32, w: u32, h: u32) -> bool {
        let Some(session) = session_for(node).filter(|s| s.pointer) else { return false };
        let logical = ENTRIES.lock().ok().and_then(|e| e.iter().find(|e| e.info.node_id == node).and_then(|e| e.info.size)).unwrap_or((w, h));
        let (x, y) = portal::stream_point(px, py, (w, h), logical);
        if let Ok(mut a) = ACTIVE.lock() {
            *a = Some(session.clone());
        }
        send(session, PointerOp::Motion { node, x, y })
    }

    /// Press or release a button (evdev code) where the pointer is.
    pub fn button(code: i32, down: bool) -> bool {
        let Some(s) = ACTIVE.lock().ok().and_then(|a| a.clone()) else { return false };
        send(s, PointerOp::Button { code, down })
    }

    /// Scroll (portal units, see [`portal::scroll_delta`]).
    pub fn axis(dx: f64, dy: f64) -> bool {
        let Some(s) = ACTIVE.lock().ok().and_then(|a| a.clone()) else { return false };
        send(s, PointerOp::Axis { dx, dy })
    }

    /// Where a stream pixel is on the whole desktop as fractions `0..=1`,
    /// for the uinput fallback; `None` without positions to go by.
    pub fn desktop_point(node: u32, px: i32, py: i32, w: u32, h: u32) -> Option<(f64, f64)> {
        let entries = ENTRIES.lock().ok()?;
        let me = entries.iter().find(|e| e.info.node_id == node)?;
        if me.info.kind != SourceKind::Monitor {
            return None;
        }
        let (pos, logical) = (me.info.position?, me.info.size?);
        let streams: Vec<StreamInfo> = entries.iter().map(|e| e.session.streams.iter().find(|s| s.node_id == e.info.node_id).cloned()).collect::<Option<_>>()?;
        let desk = portal::desktop_bounds(&streams)?;
        Some(portal::desktop_fraction(pos, portal::stream_point(px, py, (w, h), logical), desk))
    }
}
