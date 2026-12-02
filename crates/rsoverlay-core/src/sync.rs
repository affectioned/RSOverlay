//! Settings shared between a Steam Frame copy and a PC copy of this app.
//!
//! While the headset streams the PC's SteamVR, both copies run. They find
//! each other on the local network ([`net`]) and keep the user's
//! *preferences* equal; anything about one machine or its tracking space
//! stays per device. No internet, no accounts.
//!
//! This file is the transport-independent half: which fields sync
//! ([`Schema`]), the per-field timestamps next to the settings
//! (`sync-state.toml`, [`SyncState`]), the merge ([`plan_merge`]), the wire
//! messages and the session that runs over any [`Transport`]. The merge and
//! the session are tested without a network.
//!
//! The same file lives in RSOverlay and RSPlayspace (same owner); only the
//! app's `sync_schema.rs` differs.
//!
//! Threat model: the settings are preferences, never secrets (tokens,
//! paths and tracking data are per device). A peer is accepted only from a
//! private / link-local / loopback address, speaks a handshake naming this
//! app and protocol version, may send at most [`MAX_MESSAGE`] bytes, and
//! its fields are applied only when they name a synced field and the whole
//! result still parses as the app's settings (otherwise the message is
//! rejected). Somebody else on your LAN who also runs the app could set
//! your preferences; they cannot read anything beyond the preferences and
//! cannot touch device fields. There is no pairing token: a shared secret
//! would need a channel between the two copies that does not exist.

use anyhow::{anyhow, bail, Context, Result};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::collections::BTreeMap;
use std::marker::PhantomData;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use toml::Value;

pub mod net;

pub const PROTOCOL: u32 = 1;
/// Largest message accepted or sent, bytes.
pub const MAX_MESSAGE: usize = 1 << 20;
const MAX_FIELDS: usize = 2048;
const MAX_PATH: usize = 128;
/// Settings changes are sent this long after the last one.
pub const DEBOUNCE: Duration = Duration::from_millis(1000);
/// Timestamps before 2020-01-01 are a clock that was never set: unknown.
const SANE_AFTER_MS: u64 = 1_577_836_800_000;
const PING_EVERY: Duration = Duration::from_secs(10);
const IDLE_LIMIT: Duration = Duration::from_secs(45);
const HELLO_WAIT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// The copy on the Steam Frame: starts the connection, takes the PC's
    /// settings the first time.
    Headset,
    /// The copy on the PC: listens, wins ties.
    Pc,
}

impl Role {
    /// Linux on ARM is the Steam Frame; everything else is a PC.
    pub fn this_build() -> Role {
        if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
            Role::Headset
        } else {
            Role::Pc
        }
    }

    pub fn other(self) -> Role {
        match self {
            Role::Headset => Role::Pc,
            Role::Pc => Role::Headset,
        }
    }

    /// What this role calls its peer in the UI.
    pub fn peer_name(self) -> &'static str {
        match self {
            Role::Headset => "your PC",
            Role::Pc => "your Steam Frame",
        }
    }
}

/// Which settings sync. Paths are dotted TOML paths ("grab.left"); an
/// entry covers itself and everything under it, and the longest matching
/// entry wins, so a section can sync with a few fields carved out (or the
/// other way round). Paths matching neither list never sync.
pub struct Schema {
    /// Names the app in the handshake ("RSPlayspace").
    pub app: &'static str,
    /// TCP port of the PC's listener; the same number answers UDP
    /// discovery probes.
    pub port: u16,
    pub synced: &'static [&'static str],
    pub device: &'static [&'static str],
    /// Paths merged as one unit (lists, maps) instead of per field.
    pub atomic: &'static [&'static str],
    /// Lists / maps the settings type leaves out of the file when empty
    /// (`skip_serializing_if`): absent counts as empty, so emptying one
    /// syncs too.
    pub empty_lists: &'static [&'static str],
    pub empty_maps: &'static [&'static str],
}

fn covers(entry: &str, path: &str) -> bool {
    path == entry || (path.starts_with(entry) && path.as_bytes().get(entry.len()) == Some(&b'.'))
}

impl Schema {
    /// Some(true) synced, Some(false) per device, None unclassified.
    pub fn classify(&self, path: &str) -> Option<bool> {
        let best = |list: &[&str]| {
            list.iter()
                .filter(|e| covers(e, path))
                .map(|e| e.len())
                .max()
        };
        match (best(self.synced), best(self.device)) {
            (Some(s), Some(d)) => Some(s > d),
            (Some(_), None) => Some(true),
            (None, Some(_)) => Some(false),
            (None, None) => None,
        }
    }

    pub fn is_synced(&self, path: &str) -> bool {
        self.classify(path) == Some(true)
    }

    fn is_atomic(&self, path: &str) -> bool {
        self.atomic.contains(&path)
    }

    /// Every unit (leaf or atomic value) of a settings document.
    pub fn flatten(&self, doc: &Value) -> BTreeMap<String, Value> {
        fn walk(s: &Schema, path: String, v: &Value, out: &mut BTreeMap<String, Value>) {
            match v {
                Value::Table(t) if !s.is_atomic(&path) => {
                    for (k, x) in t {
                        let p = if path.is_empty() {
                            k.clone()
                        } else {
                            format!("{path}.{k}")
                        };
                        walk(s, p, x, out);
                    }
                }
                _ if path.is_empty() => {}
                _ => {
                    out.insert(path, v.clone());
                }
            }
        }
        let mut out = BTreeMap::new();
        walk(self, String::new(), doc, &mut out);
        for p in self.empty_lists {
            out.entry(p.to_string())
                .or_insert_with(|| Value::Array(Vec::new()));
        }
        for p in self.empty_maps {
            out.entry(p.to_string())
                .or_insert_with(|| Value::Table(Default::default()));
        }
        out
    }

    /// The units that sync.
    pub fn synced_fields(&self, doc: &Value) -> BTreeMap<String, Value> {
        let mut m = self.flatten(doc);
        m.retain(|p, _| self.is_synced(p));
        m
    }
}

/// Set `path` in a settings document.
fn set_path(doc: &mut Value, path: &str, value: Value) {
    let mut cur = doc;
    let mut parts = path.split('.').peekable();
    while let Some(k) = parts.next() {
        let Value::Table(t) = cur else { return };
        if parts.peek().is_none() {
            t.insert(k.to_string(), value);
            return;
        }
        cur = t
            .entry(k.to_string())
            .or_insert_with(|| Value::Table(Default::default()));
    }
}

/// Put `fields` into the document (only synced paths; others ignored).
fn apply_fields(schema: &Schema, doc: &mut Value, fields: &BTreeMap<String, Value>) {
    for (p, v) in fields {
        if schema.is_synced(p) {
            set_path(doc, p, v.clone());
        }
    }
}

/// One synced unit on the wire: its value and when it last changed
/// (milliseconds since the Unix epoch, on the sender's clock).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Field {
    pub path: String,
    pub ts: u64,
    pub value: Value,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Msg {
    Hello {
        app: String,
        proto: u32,
        role: Role,
        now: u64,
        /// The sender has synced with a peer before.
        paired: bool,
    },
    /// Everything that syncs, right after the handshake.
    State { now: u64, fields: Vec<Field> },
    /// Fields that changed since.
    Update { now: u64, fields: Vec<Field> },
    Ping { now: u64 },
    Bye,
}

// ── Merge ─────────────────────────────────────────────────────────────

/// A remote timestamp on this machine's clock: shifted by the clock
/// offset (remote now minus local now), and clamped. A clock that was
/// never set (before 2020) is "unknown" (0); one ahead of this machine's
/// now counts as now.
pub fn correct_ts(ts: u64, offset_ms: i64, now: u64) -> u64 {
    if ts < SANE_AFTER_MS {
        return 0;
    }
    let c = ts as i128 - offset_ms as i128;
    if c < SANE_AFTER_MS as i128 {
        return 0;
    }
    (c as u64).min(now)
}

/// What to take from `remote`: the fields whose remote value wins.
///
/// - Per field, the newer change wins; the PC's value wins a tie.
/// - `migrate` (the headset's first sync): every differing remote field
///   wins whatever the timestamps say; the PC is the main setup.
/// - `peer_migrating` (we are the PC and the headset is migrating): take
///   nothing.
///
/// `local` holds value and timestamp (local clock) per synced field;
/// timestamps in the result are on the local clock.
pub fn plan_merge(
    local: &BTreeMap<String, (Value, u64)>,
    remote: &[Field],
    remote_role: Role,
    offset_ms: i64,
    now: u64,
    migrate: bool,
    peer_migrating: bool,
) -> Vec<Field> {
    if peer_migrating {
        return Vec::new();
    }
    let mut out = Vec::new();
    for f in remote {
        let rts = correct_ts(f.ts, offset_ms, now);
        let take = match local.get(&f.path) {
            None => true,
            Some((v, _)) if *v == f.value => false,
            Some((_, lts)) => migrate || rts > *lts || (rts == *lts && remote_role == Role::Pc),
        };
        if take {
            out.push(Field {
                path: f.path.clone(),
                ts: rts,
                value: f.value.clone(),
            });
        }
    }
    out
}

// ── Sidecar state ─────────────────────────────────────────────────────

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Meta {
    /// Last change, ms since the epoch on this machine's clock. 0 =
    /// unchanged since sync began watching it.
    pub ts: u64,
    /// Hash of the value then; a different hash now = changed locally.
    pub hash: String,
}

/// `sync-state.toml`, next to the settings file.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SyncState {
    /// Has synced with a peer before (the migration happened).
    pub paired: bool,
    /// Last sync, ms since the epoch (local clock).
    pub last_synced: u64,
    pub fields: BTreeMap<String, Meta>,
}

impl SyncState {
    pub fn path_in(dir: &Path) -> PathBuf {
        dir.join("sync-state.toml")
    }

    pub fn load(path: &Path) -> SyncState {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|t| toml::from_str(&t).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d)?;
        }
        let tmp = path.with_extension("toml.tmp");
        std::fs::write(&tmp, toml::to_string_pretty(self)?)?;
        std::fs::rename(&tmp, path)?;
        Ok(())
    }
}

/// FNV-1a over the value's JSON (tables are sorted, so it is stable).
fn hash_value(v: &Value) -> String {
    let text = serde_json::to_string(v).unwrap_or_default();
    let mut h: u64 = 0xcbf29ce484222325;
    for b in text.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{h:016x}")
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

// ── Status ────────────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    /// The toggle is off.
    Off,
    NotConnected,
    /// Streaming, looking for the PC.
    Searching,
    Connected { peer: Role, at: u64 },
}

/// "just now", "3 min ago", "2 h ago".
fn ago(ms: u64) -> String {
    let s = ms / 1000;
    match s {
        0..=59 => "just now".into(),
        60..=3599 => format!("{} min ago", s / 60),
        3600..=86399 => format!("{} h ago", s / 3600),
        _ => format!("{} days ago", s / 86400),
    }
}

// ── The hub: the app's side of the sync ───────────────────────────────

struct Inner {
    state: SyncState,
    /// The settings as the app last showed them (whole document).
    full: Option<Value>,
    /// Local changes not sent yet: path → when it changed.
    dirty: BTreeMap<String, Instant>,
    /// Accepted from the peer, waiting for the app to take them.
    incoming: BTreeMap<String, Value>,
    status: Status,
    state_changed: bool,
    saved_at: Option<Instant>,
}

/// Shared between the app's loop ([`Hub::exchange`], every few hundred
/// ms) and the session thread. `T` is the app's settings type.
pub struct Hub<T> {
    schema: &'static Schema,
    path: PathBuf,
    clock: Arc<dyn Fn() -> u64 + Send + Sync>,
    pub debounce: Duration,
    inner: Mutex<Inner>,
    _t: PhantomData<fn() -> T>,
}

impl<T: Serialize + DeserializeOwned> Hub<T> {
    /// `dir`: the app's config folder (holds `sync-state.toml`).
    pub fn new(schema: &'static Schema, dir: &Path) -> Hub<T> {
        Self::with_clock(schema, dir, Arc::new(now_ms))
    }

    pub fn with_clock(
        schema: &'static Schema,
        dir: &Path,
        clock: Arc<dyn Fn() -> u64 + Send + Sync>,
    ) -> Hub<T> {
        let path = SyncState::path_in(dir);
        Hub {
            schema,
            path: path.clone(),
            clock,
            debounce: DEBOUNCE,
            inner: Mutex::new(Inner {
                state: SyncState::load(&path),
                full: None,
                dirty: BTreeMap::new(),
                incoming: BTreeMap::new(),
                status: Status::NotConnected,
                state_changed: false,
                saved_at: None,
            }),
            _t: PhantomData,
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn now(&self) -> u64 {
        (self.clock)()
    }

    pub fn schema(&self) -> &'static Schema {
        self.schema
    }

    pub fn paired(&self) -> bool {
        self.lock().state.paired
    }

    pub fn state(&self) -> SyncState {
        self.lock().state.clone()
    }

    pub fn set_status(&self, s: Status) {
        self.lock().status = s;
    }

    pub fn status(&self) -> Status {
        self.lock().status
    }

    /// "Synced with your PC just now" / "Not connected" for the UI.
    /// `me`: this copy's role.
    pub fn status_line(&self, me: Role) -> String {
        let g = self.lock();
        match g.status {
            Status::Off => "Sync is off".into(),
            Status::NotConnected => "Not connected".into(),
            Status::Searching => format!("Looking for {}", me.peer_name()),
            Status::Connected { peer, at } => format!(
                "Synced with {} {}",
                match peer {
                    Role::Pc => "your PC",
                    Role::Headset => "your Steam Frame",
                },
                ago(self.now().saturating_sub(at))
            ),
        }
    }

    /// The app calls this every few hundred ms with its live settings:
    /// notices local changes (timestamps them, queues them for the peer),
    /// and applies what the peer sent into `s`. True when `s` changed
    /// because of the peer, so the app can reload what it derives from it.
    /// Device fields are never touched.
    pub fn exchange(&self, s: &mut T) -> bool {
        let now = self.now();
        let mut g = self.lock();
        let Ok(mut doc) = Value::try_from(&*s) else {
            return false;
        };
        let mut applied = false;
        let incoming = std::mem::take(&mut g.incoming);
        if !incoming.is_empty() {
            let mut next = doc.clone();
            apply_fields(self.schema, &mut next, &incoming);
            match next.clone().try_into::<T>() {
                Ok(t) => {
                    *s = t;
                    doc = next;
                    applied = true;
                }
                Err(e) => tracing::warn!("sync: settings from the peer rejected: {e}"),
            }
        }
        let cur = self.schema.synced_fields(&doc);
        for (p, v) in &cur {
            let h = hash_value(v);
            match g.state.fields.get_mut(p) {
                None => {
                    // First sight: the baseline, not a change.
                    g.state.fields.insert(p.clone(), Meta { ts: 0, hash: h });
                    g.state_changed = true;
                }
                Some(m) if m.hash != h => {
                    m.hash = h;
                    // What came from the peer was timestamped when it was
                    // taken; only the app's own changes get "now".
                    if !incoming.contains_key(p) {
                        m.ts = now;
                        g.dirty.insert(p.clone(), Instant::now());
                    }
                    g.state_changed = true;
                }
                Some(_) => {}
            }
        }
        g.full = Some(doc);
        self.save_if_due(&mut g, false);
        applied
    }

    fn save_if_due(&self, g: &mut Inner, force: bool) {
        if !g.state_changed {
            return;
        }
        if !force && g.saved_at.is_some_and(|t| t.elapsed() < Duration::from_secs(1)) {
            return;
        }
        if let Err(e) = g.state.save(&self.path) {
            tracing::warn!("sync: saving {}: {e:#}", self.path.display());
        }
        g.state_changed = false;
        g.saved_at = Some(Instant::now());
    }

    /// Write the sidecar now (shutdown).
    pub fn flush(&self) {
        let mut g = self.lock();
        self.save_if_due(&mut g, true);
    }

    /// Everything that syncs, with its timestamps, for the peer.
    pub fn local_state(&self) -> Vec<Field> {
        let g = self.lock();
        let Some(doc) = &g.full else {
            return Vec::new();
        };
        self.schema
            .synced_fields(doc)
            .into_iter()
            .map(|(path, value)| Field {
                ts: g.state.fields.get(&path).map_or(0, |m| m.ts),
                path,
                value,
            })
            .collect()
    }

    /// Local changes that have been quiet for the debounce time.
    pub fn take_dirty(&self) -> Vec<Field> {
        let mut g = self.lock();
        let quiet = g.dirty.values().all(|t| t.elapsed() >= self.debounce);
        if g.dirty.is_empty() || !quiet {
            return Vec::new();
        }
        let dirty = std::mem::take(&mut g.dirty);
        let mut out = Vec::new();
        if let Some(doc) = &g.full {
            let cur = self.schema.synced_fields(doc);
            for p in dirty.keys() {
                if let Some(v) = cur.get(p) {
                    out.push(Field {
                        path: p.clone(),
                        ts: g.state.fields.get(p).map_or(0, |m| m.ts),
                        value: v.clone(),
                    });
                }
            }
        }
        out
    }

    /// Merge fields from the peer. `peer_now`: its clock when it sent
    /// them. Returns how many fields were taken. A message that does not
    /// fit the settings is rejected as a whole (Err).
    pub fn merge_remote(
        &self,
        fields: Vec<Field>,
        peer_role: Role,
        peer_now: u64,
        migrate: bool,
        peer_migrating: bool,
    ) -> Result<usize> {
        if fields.len() > MAX_FIELDS {
            bail!("too many fields ({})", fields.len());
        }
        let now = self.now();
        let offset = peer_now as i64 - now as i64;
        let mut g = self.lock();
        let Some(doc) = g.full.clone() else {
            bail!("settings not loaded yet");
        };
        let local: BTreeMap<String, (Value, u64)> = self
            .schema
            .synced_fields(&doc)
            .into_iter()
            .map(|(p, v)| {
                let ts = g.state.fields.get(&p).map_or(0, |m| m.ts);
                (p, (v, ts))
            })
            .collect();
        let remote: Vec<Field> = fields
            .into_iter()
            .filter(|f| f.path.len() <= MAX_PATH && self.schema.is_synced(&f.path))
            .collect();
        let takes = plan_merge(&local, &remote, peer_role, offset, now, migrate, peer_migrating);
        if takes.is_empty() {
            return Ok(0);
        }
        // Strict: the whole result must still be valid settings.
        let map: BTreeMap<String, Value> =
            takes.iter().map(|f| (f.path.clone(), f.value.clone())).collect();
        let mut next = doc;
        apply_fields(self.schema, &mut next, &map);
        let typed: T = next
            .try_into::<T>()
            .map_err(|e| anyhow!("does not fit the settings: {e}"))?;
        // Only units that really exist afterwards (unknown fields are
        // ignored by the settings types and must not be recorded), with
        // the value as the settings type holds it.
        let normalised = Value::try_from(&typed).context("settings do not serialise")?;
        let known = self.schema.synced_fields(&normalised);
        let next = normalised;
        let mut n = 0;
        for f in takes {
            let Some(v) = known.get(&f.path) else {
                continue;
            };
            g.state.fields.insert(
                f.path.clone(),
                Meta {
                    ts: f.ts,
                    hash: hash_value(v),
                },
            );
            g.dirty.remove(&f.path);
            g.incoming.insert(f.path, v.clone());
            n += 1;
        }
        g.full = Some(next);
        g.state_changed = true;
        self.save_if_due(&mut g, false);
        Ok(n)
    }

    /// A sync completed with `peer`.
    pub fn mark_synced(&self, peer: Role) {
        let now = self.now();
        let mut g = self.lock();
        g.state.paired = true;
        g.state.last_synced = now;
        g.status = Status::Connected { peer, at: now };
        g.state_changed = true;
        self.save_if_due(&mut g, true);
    }
}

// ── Session ───────────────────────────────────────────────────────────

/// A message pipe to the peer.
pub trait Transport {
    fn send(&mut self, m: &Msg) -> Result<()>;
    /// The next message, `None` when nothing arrived within `wait`; Err
    /// when the connection is gone or the peer sent garbage.
    fn recv(&mut self, wait: Duration) -> Result<Option<Msg>>;
}

fn recv_until(tr: &mut dyn Transport, limit: Duration) -> Result<Msg> {
    let end = Instant::now() + limit;
    loop {
        if let Some(m) = tr.recv(Duration::from_millis(100))? {
            return Ok(m);
        }
        if Instant::now() >= end {
            bail!("the peer did not answer");
        }
    }
}

/// Run one connection to its end: handshake, full exchange, then live
/// updates until `stop()` or the connection drops.
pub fn run_session<T: Serialize + DeserializeOwned>(
    hub: &Hub<T>,
    role: Role,
    tr: &mut dyn Transport,
    stop: &dyn Fn() -> bool,
) -> Result<()> {
    let schema = hub.schema();
    let paired = hub.paired();
    tr.send(&Msg::Hello {
        app: schema.app.into(),
        proto: PROTOCOL,
        role,
        now: hub.now(),
        paired,
    })?;
    let Msg::Hello {
        app,
        proto,
        role: peer_role,
        now: peer_now,
        paired: peer_paired,
    } = recv_until(tr, HELLO_WAIT).context("waiting for the handshake")?
    else {
        bail!("no handshake");
    };
    if app != schema.app || proto != PROTOCOL {
        bail!("not the same app / protocol: {app} v{proto}");
    }
    if peer_role == role {
        bail!("the peer is also the {role:?} copy");
    }
    let migrate = role == Role::Headset && !paired;
    let peer_migrating = role == Role::Pc && !peer_paired;
    let skew = peer_now as i64 - hub.now() as i64;
    if skew.unsigned_abs() > 24 * 3600 * 1000 {
        tracing::warn!("sync: the peer's clock is {} h off; correcting", skew / 3_600_000);
    }
    tr.send(&Msg::State {
        now: hub.now(),
        fields: hub.local_state(),
    })?;
    let mut got_state = false;
    let mut last_rx = Instant::now();
    let mut last_tx = Instant::now();
    loop {
        if stop() {
            let _ = tr.send(&Msg::Bye);
            return Ok(());
        }
        if got_state {
            let out = hub.take_dirty();
            if !out.is_empty() {
                tr.send(&Msg::Update {
                    now: hub.now(),
                    fields: out,
                })?;
                last_tx = Instant::now();
            }
        }
        if last_tx.elapsed() >= PING_EVERY {
            tr.send(&Msg::Ping { now: hub.now() })?;
            last_tx = Instant::now();
        }
        match tr.recv(Duration::from_millis(100))? {
            None => {
                if last_rx.elapsed() > IDLE_LIMIT {
                    bail!("the peer went quiet");
                }
            }
            Some(m) => {
                last_rx = Instant::now();
                match m {
                    Msg::State { now, fields } if !got_state => {
                        let n = hub.merge_remote(fields, peer_role, now, migrate, peer_migrating)?;
                        got_state = true;
                        hub.mark_synced(peer_role);
                        tracing::info!("sync: first exchange done, {n} settings taken");
                    }
                    Msg::Update { now, fields } if got_state => {
                        let n = hub.merge_remote(fields, peer_role, now, false, false)?;
                        if n > 0 {
                            tracing::info!("sync: {n} settings changed by the peer");
                        }
                        hub.mark_synced(peer_role);
                    }
                    Msg::Ping { .. } => {}
                    Msg::Bye => return Ok(()),
                    other => bail!("unexpected message: {other:?}"),
                }
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests_support {
    use super::*;
    use std::sync::mpsc;

    /// In-memory pipe: two ends talking to each other.
    pub struct MemTransport {
        pub tx: mpsc::Sender<Msg>,
        pub rx: mpsc::Receiver<Msg>,
    }

    pub fn mem_pair() -> (MemTransport, MemTransport) {
        let (a_tx, b_rx) = mpsc::channel();
        let (b_tx, a_rx) = mpsc::channel();
        (
            MemTransport { tx: a_tx, rx: a_rx },
            MemTransport { tx: b_tx, rx: b_rx },
        )
    }

    impl Transport for MemTransport {
        fn send(&mut self, m: &Msg) -> Result<()> {
            self.tx.send(m.clone()).map_err(|_| anyhow!("closed"))
        }
        fn recv(&mut self, wait: Duration) -> Result<Option<Msg>> {
            match self.rx.recv_timeout(wait) {
                Ok(m) => Ok(Some(m)),
                Err(mpsc::RecvTimeoutError::Timeout) => Ok(None),
                Err(_) => Err(anyhow!("closed")),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::tests_support::*;
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    #[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
    #[serde(default)]
    struct Sec {
        on: bool,
        level: f32,
    }
    impl Default for Sec {
        fn default() -> Self {
            Sec { on: false, level: 1.0 }
        }
    }
    #[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
    #[serde(default)]
    struct Prefs {
        theme: String,
        sec: Sec,
        machine: String,
        secret: Option<String>,
        list: Vec<String>,
    }

    static SCHEMA: Schema = Schema {
        app: "Test",
        port: 1,
        synced: &["theme", "sec", "list", "secret"],
        device: &["machine", "sec.level"],
        atomic: &["list"],
        empty_lists: &["list"],
        empty_maps: &[],
    };

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("sync-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn hub(name: &str, clock: Arc<dyn Fn() -> u64 + Send + Sync>) -> Hub<Prefs> {
        let mut h = Hub::with_clock(&SCHEMA, &tmp(name), clock);
        h.debounce = Duration::from_millis(30);
        h
    }

    const T0: u64 = 1_800_000_000_000;

    fn clock(v: &Arc<AtomicU64>) -> Arc<dyn Fn() -> u64 + Send + Sync> {
        let v = v.clone();
        Arc::new(move || v.load(Ordering::SeqCst))
    }

    #[test]
    fn longest_entry_wins_and_unknown_never_syncs() {
        assert_eq!(SCHEMA.classify("theme"), Some(true));
        assert_eq!(SCHEMA.classify("sec.on"), Some(true));
        assert_eq!(SCHEMA.classify("sec.level"), Some(false));
        assert_eq!(SCHEMA.classify("machine"), Some(false));
        assert_eq!(SCHEMA.classify("themes"), None, "prefix match needs a dot");
        assert!(!SCHEMA.is_synced("other"));
    }

    #[test]
    fn flatten_keeps_atomic_values_whole() {
        let p = Prefs {
            list: vec!["a".into()],
            ..Default::default()
        };
        let v = Value::try_from(&p).unwrap();
        let f = SCHEMA.synced_fields(&v);
        let keys: Vec<&str> = f.keys().map(String::as_str).collect();
        assert_eq!(keys, ["list", "sec.on", "theme"]);
        assert!(!f.contains_key("machine") && !f.contains_key("sec.level"));
    }

    fn lf(v: &[(&str, i64, u64)]) -> BTreeMap<String, (Value, u64)> {
        v.iter()
            .map(|(p, x, t)| (p.to_string(), (Value::Integer(*x), *t)))
            .collect()
    }
    fn rf(p: &str, x: i64, ts: u64) -> Field {
        Field {
            path: p.into(),
            ts,
            value: Value::Integer(x),
        }
    }

    #[test]
    fn newer_wins_per_field_and_the_pc_wins_a_tie() {
        let local = lf(&[("a", 1, T0 + 100), ("b", 1, T0 + 500), ("c", 1, T0 + 100)]);
        let remote = [rf("a", 2, T0 + 200), rf("b", 2, T0 + 400), rf("c", 2, T0 + 100)];
        let take = plan_merge(&local, &remote, Role::Pc, 0, T0 + 1000, false, false);
        let paths: Vec<_> = take.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, ["a", "c"], "a is newer, b older, c a tie won by the PC");
        // The headset as the peer loses the tie.
        let take = plan_merge(&local, &remote, Role::Headset, 0, T0 + 1000, false, false);
        assert_eq!(take.len(), 1);
        // Equal values: nothing to do.
        let take = plan_merge(&lf(&[("a", 2, 0)]), &[rf("a", 2, T0)], Role::Pc, 0, T0, false, false);
        assert!(take.is_empty());
    }

    #[test]
    fn migration_takes_everything_that_differs_and_a_migrating_peer_is_ignored() {
        let local = lf(&[("a", 1, T0 + 900), ("b", 5, T0)]);
        let remote = [rf("a", 2, T0 + 100), rf("b", 5, T0 + 100), rf("n", 3, 0)];
        let take = plan_merge(&local, &remote, Role::Pc, 0, T0 + 1000, true, false);
        let paths: Vec<_> = take.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, ["a", "n"], "older remote still wins; equal b untouched");
        assert!(plan_merge(&local, &remote, Role::Headset, 0, T0 + 1000, false, true).is_empty());
    }

    #[test]
    fn clock_skew_is_corrected_and_absurd_times_are_clamped() {
        // The peer's clock runs 1 h ahead: its T0+3_600_000 is our T0.
        let off = 3_600_000;
        assert_eq!(correct_ts(T0 + off as u64, off, T0 + 10), T0);
        // Never in our future.
        assert_eq!(correct_ts(T0 + 9_999_999_999, 0, T0), T0);
        // A clock that was never set is unknown, not "older than everything real".
        assert_eq!(correct_ts(5_000, 0, T0), 0);
        assert_eq!(correct_ts(T0, T0 as i64, T0), 0, "corrected into the 1970s");
        // A change made 10 s ago on a peer 1 h ahead still beats ours from 60 s ago.
        let local = lf(&[("a", 1, T0 - 60_000)]);
        let remote = [rf("a", 2, T0 + off as u64 - 10_000)];
        let take = plan_merge(&local, &remote, Role::Headset, off, T0, false, false);
        assert_eq!(take.len(), 1);
        assert_eq!(take[0].ts, T0 - 10_000);
        // And an older one does not.
        let remote = [rf("a", 2, T0 + off as u64 - 120_000)];
        assert!(plan_merge(&local, &remote, Role::Headset, off, T0, false, false).is_empty());
    }

    #[test]
    fn local_changes_are_timestamped_and_taken_changes_do_not_echo() {
        let now = Arc::new(AtomicU64::new(T0));
        let h = hub("echo", clock(&now));
        let mut s = Prefs::default();
        assert!(!h.exchange(&mut s));
        assert!(h.take_dirty().is_empty(), "the first sight is a baseline");
        now.store(T0 + 5, Ordering::SeqCst);
        s.theme = "dark".into();
        h.exchange(&mut s);
        std::thread::sleep(Duration::from_millis(40));
        let out = h.take_dirty();
        assert_eq!(out.len(), 1);
        assert_eq!((out[0].path.as_str(), out[0].ts), ("theme", T0 + 5));
        // From the peer: taken into s, not sent back.
        now.store(T0 + 100, Ordering::SeqCst);
        let n = h
            .merge_remote(
                vec![Field {
                    path: "theme".into(),
                    ts: T0 + 50,
                    value: Value::String("light".into()),
                }],
                Role::Pc,
                T0 + 100,
                false,
                false,
            )
            .unwrap();
        assert_eq!(n, 1);
        assert!(h.exchange(&mut s));
        assert_eq!(s.theme, "light");
        std::thread::sleep(Duration::from_millis(40));
        assert!(!h.exchange(&mut s));
        assert!(h.take_dirty().is_empty(), "no echo");
    }

    #[test]
    fn device_fields_unknown_paths_and_bad_values_never_get_in() {
        let now = Arc::new(AtomicU64::new(T0));
        let h = hub("strict", clock(&now));
        let mut s = Prefs {
            machine: "mine".into(),
            ..Default::default()
        };
        h.exchange(&mut s);
        let f = |p: &str, v: Value| Field {
            path: p.into(),
            ts: T0,
            value: v,
        };
        let n = h
            .merge_remote(
                vec![
                    f("machine", Value::String("theirs".into())),
                    f("sec.level", Value::Float(9.0)),
                    f("nonsense", Value::Boolean(true)),
                    f("sec.nonsense", Value::Boolean(true)),
                    f("theme", Value::String("ok".into())),
                ],
                Role::Pc,
                T0,
                true,
                false,
            )
            .unwrap();
        assert_eq!(n, 1, "only theme");
        h.exchange(&mut s);
        assert_eq!((s.machine.as_str(), s.sec.level, s.theme.as_str()), ("mine", 1.0, "ok"));
        // A wrong type rejects the whole message.
        let r = h.merge_remote(
            vec![f("theme", Value::Integer(3)), f("sec.on", Value::Boolean(true))],
            Role::Pc,
            T0,
            true,
            false,
        );
        assert!(r.is_err());
        h.exchange(&mut s);
        assert!(!s.sec.on);
    }

    /// Two apps on a loopback pipe: migration, then live changes both ways.
    #[test]
    fn two_apps_migrate_then_follow_each_other() {
        // The headset's clock is 20 minutes slow.
        let pc_now = Arc::new(AtomicU64::new(T0));
        let hs_now = Arc::new(AtomicU64::new(T0 - 20 * 60_000));
        let pc = Arc::new(hub("pc", clock(&pc_now)));
        let hs = Arc::new(hub("hs", clock(&hs_now)));
        let mut pc_s = Prefs {
            theme: "pink".into(),
            sec: Sec { on: true, level: 0.3 },
            machine: "desktop".into(),
            list: vec!["x".into()],
            ..Default::default()
        };
        // The headset has its own, even newer-looking, settings: unpaired,
        // so the PC's still win.
        let mut hs_s = Prefs {
            theme: "teal".into(),
            machine: "frame".into(),
            ..Default::default()
        };
        pc.exchange(&mut pc_s);
        hs.exchange(&mut hs_s);
        hs_now.fetch_add(1000, Ordering::SeqCst);
        hs_s.theme = "teal2".into();
        hs.exchange(&mut hs_s);

        let (mut a, mut b) = mem_pair();
        let stop = Arc::new(AtomicBool::new(false));
        let (pc2, st) = (pc.clone(), stop.clone());
        let t_pc = std::thread::spawn(move || run_session(&*pc2, Role::Pc, &mut a, &|| st.load(Ordering::SeqCst)));
        let (hs2, st) = (hs.clone(), stop.clone());
        let t_hs = std::thread::spawn(move || run_session(&*hs2, Role::Headset, &mut b, &|| st.load(Ordering::SeqCst)));

        let wait = |f: &mut dyn FnMut() -> bool| {
            for _ in 0..200 {
                if f() {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            false
        };
        assert!(wait(&mut || {
            hs.exchange(&mut hs_s);
            pc.exchange(&mut pc_s);
            hs_s.theme == "pink"
        }));
        assert_eq!(hs_s.sec, Sec { on: true, level: 1.0 }, "level is per device");
        assert_eq!(hs_s.list, vec!["x".to_string()]);
        assert_eq!((hs_s.machine.as_str(), pc_s.machine.as_str()), ("frame", "desktop"));
        assert_eq!(pc_s.theme, "pink", "the PC keeps its own");
        assert!(pc.paired() && hs.paired());

        // Live: a change on the headset reaches the PC...
        hs_now.fetch_add(60_000, Ordering::SeqCst);
        pc_now.fetch_add(60_000, Ordering::SeqCst);
        hs_s.theme = "blue".into();
        assert!(wait(&mut || {
            hs.exchange(&mut hs_s);
            pc.exchange(&mut pc_s);
            pc_s.theme == "blue"
        }));
        // ...and a later one on the PC reaches the headset, in spite of
        // the 20 minute clock difference.
        hs_now.fetch_add(60_000, Ordering::SeqCst);
        pc_now.fetch_add(60_000, Ordering::SeqCst);
        pc_s.sec.on = false;
        assert!(wait(&mut || {
            hs.exchange(&mut hs_s);
            pc.exchange(&mut pc_s);
            !hs_s.sec.on
        }));
        // Quiet afterwards: nothing bounces back and forth.
        std::thread::sleep(Duration::from_millis(200));
        pc.exchange(&mut pc_s);
        hs.exchange(&mut hs_s);
        assert_eq!((pc_s.theme.as_str(), hs_s.theme.as_str()), ("blue", "blue"));
        stop.store(true, Ordering::SeqCst);
        t_pc.join().unwrap().unwrap();
        t_hs.join().unwrap().unwrap();
        assert_eq!(
            hs.status_line(Role::Headset),
            "Synced with your PC just now".to_string()
        );
    }

    #[test]
    fn a_wrong_app_or_version_is_refused() {
        let now = Arc::new(AtomicU64::new(T0));
        let h = hub("hello", clock(&now));
        let (mut a, mut b) = mem_pair();
        b.send(&Msg::Hello {
            app: "Other".into(),
            proto: PROTOCOL,
            role: Role::Pc,
            now: T0,
            paired: false,
        })
        .unwrap();
        assert!(run_session(&h, Role::Headset, &mut a, &|| false).is_err());
        let (mut a, mut b) = mem_pair();
        b.send(&Msg::Hello {
            app: "Test".into(),
            proto: PROTOCOL + 1,
            role: Role::Pc,
            now: T0,
            paired: false,
        })
        .unwrap();
        assert!(run_session(&h, Role::Headset, &mut a, &|| false).is_err());
    }

    #[test]
    fn emptying_a_list_that_the_file_omits_still_syncs() {
        // `list` is left out of the serialised form when empty in the
        // real settings; here it is always present, so check the fill-in.
        let doc = Value::try_from(Sec::default()).unwrap();
        let f = SCHEMA.synced_fields(&Value::Table(
            [("sec".to_string(), doc)].into_iter().collect(),
        ));
        assert_eq!(f.get("list"), Some(&Value::Array(Vec::new())));
    }

    #[test]
    fn sidecar_survives_a_restart() {
        let now = Arc::new(AtomicU64::new(T0));
        let h = hub("sidecar", clock(&now));
        let mut s = Prefs::default();
        h.exchange(&mut s);
        now.store(T0 + 7, Ordering::SeqCst);
        s.theme = "x".into();
        h.exchange(&mut s);
        h.mark_synced(Role::Pc);
        h.flush();
        let st = SyncState::load(&SyncState::path_in(h.path.parent().unwrap()));
        assert!(st.paired);
        assert_eq!(st.fields["theme"].ts, T0 + 7);
    }
}
