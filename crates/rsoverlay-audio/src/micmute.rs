//! System-wide microphone mute and push-to-talk.
//!
//! The Windows default recording device itself is muted
//! (`IAudioEndpointVolume::SetMute`), so Discord, VRChat and every other app
//! hear silence at once; no app-specific hook is involved.
//!
//! **Which device(s).** Windows keeps two "default" recording devices: the
//! Default Device (games, browsers, VRChat's "Default" entry) and the Default
//! Communications Device (what Discord, Teams, Zoom and Skype pick unless told
//! otherwise). Usually one device holds both roles; when two different ones
//! do, both are muted (the *targets*), and the mic counts as muted only when
//! every target is. An app that was pointed at some third device by hand
//! isn't covered; muting that one would need that app's own mute.
//!
//! The logic lives in [`MicController`], generic over a [`MicBackend`] (the
//! real [`SystemMic`], or a fake in the tests) and a [`RestoreMarker`] (the
//! crash-safe note on disk). It is driven from the UI loop: input methods
//! ([`MicController::click`], [`MicController::set_held`],
//! [`MicController::set_voice_active`]) and one [`MicController::tick`] per
//! frame, which returns the changes to announce (sound, haptic tick).
//!
//! **Modes** ([`MicMode`]):
//! - *Toggle*: the mute is whatever you last set; RSOverlay never changes it
//!   on its own and leaves it alone on exit.
//! - *Hold to talk*: muted except while the binding is held. A wrist click
//!   latches it open (click again to mute); pressing the binding clears the
//!   latch.
//! - *Hold to mute*: live except while the binding is held; a wrist click
//!   latches it muted.
//!
//! The hold modes own the mute: the original state of every device they
//! touched is remembered and put back on a clean exit, and while one is
//! muted by us a marker file lists it, so the next start restores a mic a
//! crash left muted.
//!
//! **The system is the truth.** Writes are acknowledged by the backend; a
//! state that differs afterwards (Windows' own mute, a headset button) is
//! adopted, not fought: Toggle just shows it, the hold modes turn it into a
//! latch so the next press behaves.

use rsoverlay_core::config::MicMode;
use std::collections::HashMap;
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

/// One recording device the mute applies to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub id: String,
    pub name: String,
    pub muted: bool,
}

/// The default recording device(s) now, and the last command the backend
/// has carried out (see [`MicBackend::set_muted`]).
#[derive(Clone, Debug, Default)]
pub struct MicSnapshot {
    pub targets: Vec<Target>,
    pub acked: u64,
}

/// The system side: read the default mic(s), mute / unmute a device.
pub trait MicBackend {
    /// Current targets. `acked` is the highest [`Self::set_muted`] number
    /// already applied, so the controller doesn't mistake its own
    /// not-yet-landed write for an outside change.
    fn poll(&mut self) -> MicSnapshot;
    /// Mute or unmute the device `id` (any device, not just a target).
    /// Returns the command's number.
    fn set_muted(&mut self, id: &str, muted: bool) -> u64;
    /// Wait (briefly) until every command has been applied. For exit.
    fn flush(&mut self) {}
}

/// The note that survives a crash.
pub trait RestoreMarker {
    /// Devices a previous run left muted (to unmute).
    fn load(&mut self) -> Vec<String>;
    /// Replace the note; an empty list removes it.
    fn store(&mut self, ids: &[String]);
}

/// What caused a change of the shown state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cause {
    /// A press of the binding or a click on the wrist button.
    Input,
    /// Windows, a headset button, another app, a default-device change.
    External,
    /// Voice typing lifting / restoring the mute.
    Voice,
}

/// The shown mute state changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MicEvent {
    pub muted: bool,
    pub cause: Cause,
}

/// What the wrist button shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MicStatus {
    /// A recording device exists (no mic: the button is greyed).
    pub present: bool,
    pub muted: bool,
    /// Friendly name of the device(s), for the tooltip.
    pub device: String,
}

pub struct MicController<B: MicBackend, M: RestoreMarker> {
    backend: B,
    marker: M,
    mode: MicMode,
    /// The binding is down.
    held: bool,
    /// Mode-specific latch (Toggle: the mute itself).
    manual: bool,
    /// Voice typing is recording: the mic stays open.
    voice: bool,
    /// The mute state we believe the system is in (after our own writes,
    /// before they are acknowledged).
    applied: bool,
    /// Last state announced; `None` until the first look at the mic.
    shown: Option<bool>,
    sent: u64,
    /// Sorted ids of the targets we are attached to.
    attached: Option<Vec<String>>,
    targets: Vec<Target>,
    /// Devices we changed -> their state before we first did.
    baselines: HashMap<String, bool>,
    /// What the marker file currently lists.
    marked: Vec<String>,
    cause: Option<Cause>,
    recovered: bool,
    finished: bool,
}

impl<B: MicBackend, M: RestoreMarker> MicController<B, M> {
    pub fn new(backend: B, marker: M, mode: MicMode) -> Self {
        Self {
            backend,
            marker,
            mode,
            held: false,
            manual: false,
            voice: false,
            applied: false,
            shown: None,
            sent: 0,
            attached: None,
            targets: Vec::new(),
            baselines: HashMap::new(),
            marked: Vec::new(),
            cause: None,
            recovered: false,
            finished: false,
        }
    }

    pub fn mode(&self) -> MicMode {
        self.mode
    }

    pub fn status(&self) -> MicStatus {
        let present = self.attached.is_some() && !self.targets.is_empty();
        let mut names: Vec<&str> = self.targets.iter().map(|t| t.name.as_str()).collect();
        names.dedup();
        MicStatus { present, muted: present && self.applied, device: names.join(" + ") }
    }

    /// The muted state we want, from the mode, the binding, the latch and
    /// voice typing.
    fn desired(&self) -> bool {
        if self.voice {
            return false;
        }
        match self.mode {
            MicMode::Toggle => self.manual,
            MicMode::HoldToTalk => !(self.held || self.manual),
            MicMode::HoldToMute => self.held || self.manual,
        }
    }

    /// Change the mode (Settings). Toggle takes over the current state and
    /// lets go of the mute; the hold modes start enforcing.
    pub fn set_mode(&mut self, mode: MicMode) {
        if mode == self.mode {
            return;
        }
        self.mode = mode;
        match mode {
            MicMode::Toggle => {
                self.manual = self.applied;
                self.baselines.clear();
                self.sync_marker();
            }
            MicMode::HoldToTalk => self.manual = false,
            MicMode::HoldToMute => self.manual = self.applied,
        }
        self.reconcile(Cause::External);
    }

    /// The binding's level, every frame. In Toggle mode a press (rising
    /// edge) toggles.
    pub fn set_held(&mut self, held: bool) {
        let rising = held && !self.held;
        self.held = held;
        if self.mode == MicMode::Toggle {
            if rising {
                self.click();
            }
            return;
        }
        if rising {
            // A fresh press ends a wrist-click latch.
            self.manual = false;
        }
        self.reconcile(Cause::Input);
    }

    /// The wrist button: flip what it shows.
    pub fn click(&mut self) {
        if self.targets.is_empty() {
            return;
        }
        let to_muted = !self.applied;
        self.manual = match self.mode {
            MicMode::Toggle | MicMode::HoldToMute => to_muted,
            MicMode::HoldToTalk => !to_muted,
        };
        self.reconcile(Cause::Input);
    }

    /// Voice typing is recording (true) or done (false): the mic is open
    /// meanwhile, whatever the mode, and goes back to its state after.
    pub fn set_voice_active(&mut self, active: bool) {
        if active == self.voice {
            return;
        }
        self.voice = active;
        self.reconcile(Cause::Voice);
    }

    /// Per frame. Returns the changes to announce.
    pub fn tick(&mut self) -> Vec<MicEvent> {
        if self.finished {
            return Vec::new();
        }
        let snap = self.backend.poll();
        if !self.recovered {
            self.recovered = true;
            self.recover();
        }
        // Our own writes haven't landed: what the snapshot says is stale.
        if snap.acked >= self.sent {
            self.observe(snap.targets);
        }
        let mut events = Vec::new();
        if self.attached.is_some() {
            if let Some(prev) = self.shown {
                if prev != self.applied {
                    events.push(MicEvent { muted: self.applied, cause: self.cause.take().unwrap_or(Cause::External) });
                }
            }
            self.shown = Some(self.applied);
            self.cause = None;
        }
        events
    }

    fn observe(&mut self, targets: Vec<Target>) {
        self.targets = targets;
        if self.targets.is_empty() {
            return;
        }
        let mut ids: Vec<String> = self.targets.iter().map(|t| t.id.clone()).collect();
        ids.sort();
        let obs = self.targets.iter().all(|t| t.muted);
        let before = self.attached.replace(ids.clone());
        match before {
            None => self.first_attach(obs),
            Some(old) if old != ids => self.handover(&old, &ids, obs),
            Some(_) => {
                if obs != self.applied {
                    self.adopt(obs);
                }
            }
        }
        if self.mode.is_hold() {
            self.reconcile(Cause::External);
        }
    }

    /// The first look at the mic. Nothing is announced.
    fn first_attach(&mut self, obs: bool) {
        self.applied = obs;
        self.manual = match self.mode {
            MicMode::HoldToTalk => false,
            MicMode::Toggle | MicMode::HoldToMute => obs,
        };
        self.reconcile(Cause::External);
        self.shown = Some(self.applied);
        self.cause = None;
    }

    /// The default device(s) changed (headset plugged in, SteamVR
    /// switching the default): the mute follows to the new device(s), and
    /// the ones we changed go back to how we found them. A mute is carried
    /// over, never an unmute.
    fn handover(&mut self, old: &[String], new: &[String], obs: bool) {
        let carry = self.applied;
        for id in old.iter().filter(|id| !new.contains(id)) {
            if let Some(b) = self.baselines.remove(id) {
                self.sent = self.backend.set_muted(id, b);
            }
        }
        self.applied = obs;
        match self.mode {
            MicMode::Toggle => self.manual = carry || obs,
            MicMode::HoldToMute => self.manual = self.manual || (obs && !self.held),
            MicMode::HoldToTalk => {}
        }
        self.reconcile(Cause::External);
    }

    /// The state changed behind our back: take it as the new truth.
    fn adopt(&mut self, obs: bool) {
        self.applied = obs;
        self.cause = Some(Cause::External);
        if self.held || self.voice {
            return;
        }
        match self.mode {
            MicMode::Toggle | MicMode::HoldToMute => self.manual = obs,
            MicMode::HoldToTalk => self.manual = !obs,
        }
    }

    /// Write the desired state to the targets when it differs.
    fn reconcile(&mut self, cause: Cause) {
        if self.targets.is_empty() || self.attached.is_none() {
            return;
        }
        let want = self.desired();
        if want == self.applied {
            return;
        }
        for t in &mut self.targets {
            if t.muted != want {
                self.baselines.entry(t.id.clone()).or_insert(t.muted);
                self.sent = self.backend.set_muted(&t.id, want);
                t.muted = want;
            }
        }
        self.applied = want;
        self.cause = Some(cause);
        self.sync_marker();
    }

    /// The marker lists the devices that a hold mode has muted and that
    /// were live before: exactly what a crash would strand.
    fn sync_marker(&mut self) {
        let mut ids: Vec<String> = if self.mode.is_hold() && self.applied && !self.voice {
            self.targets.iter().filter(|t| self.baselines.get(&t.id) == Some(&false)).map(|t| t.id.clone()).collect()
        } else {
            Vec::new()
        };
        ids.sort();
        if ids != self.marked {
            self.marker.store(&ids);
            self.marked = ids;
        }
    }

    /// A previous run's leftover: unmute what it muted.
    fn recover(&mut self) {
        let ids = self.marker.load();
        if ids.is_empty() {
            return;
        }
        tracing::info!("mic: a previous run left {} device(s) muted; unmuting", ids.len());
        for id in &ids {
            self.sent = self.backend.set_muted(id, false);
        }
        self.marker.store(&[]);
    }

    /// Clean exit: the hold modes put every device back as found; Toggle
    /// leaves the mute as the user set it. Idempotent.
    pub fn shutdown(&mut self) {
        if self.finished {
            return;
        }
        self.finished = true;
        if self.mode.is_hold() {
            for (id, b) in std::mem::take(&mut self.baselines) {
                self.sent = self.backend.set_muted(&id, b);
            }
            self.backend.flush();
        }
        if !self.marked.is_empty() || self.mode.is_hold() {
            self.marker.store(&[]);
            self.marked.clear();
        }
    }
}

impl<B: MicBackend, M: RestoreMarker> Drop for MicController<B, M> {
    fn drop(&mut self) {
        self.shutdown();
    }
}

// ---------------------------------------------------------------------------
// The real thing.

/// The crash note: device ids, one per line, in `mic-restore.txt` next to
/// `config.toml`.
pub struct FileMarker {
    path: std::path::PathBuf,
}

impl FileMarker {
    pub fn new(path: std::path::PathBuf) -> Self {
        Self { path }
    }

    /// The standard location.
    pub fn standard() -> Self {
        Self::new(rsoverlay_core::config::mic_restore_path())
    }
}

impl RestoreMarker for FileMarker {
    fn load(&mut self) -> Vec<String> {
        std::fs::read_to_string(&self.path)
            .map(|t| t.lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_owned).collect())
            .unwrap_or_default()
    }

    fn store(&mut self, ids: &[String]) {
        if ids.is_empty() {
            let _ = std::fs::remove_file(&self.path);
            return;
        }
        if let Some(dir) = self.path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Err(e) = std::fs::write(&self.path, ids.join("\n")) {
            tracing::warn!("mic: couldn't write {}: {e}", self.path.display());
        }
    }
}

/// How often the worker looks at the default mic(s). Mutes done through
/// Windows or a headset button show up within this.
#[cfg(windows)]
const POLL: Duration = Duration::from_millis(100);

/// WASAPI endpoint-volume backend on its own COM thread. Polls
/// ([`POLL`]) instead of registering `IAudioEndpointVolumeCallback`: the
/// read is a cheap call, the thread needs no COM object of its own to
/// implement, and polling also notices default-device changes (which have a
/// separate notification interface).
pub struct SystemMic {
    shared: Arc<Mutex<MicSnapshot>>,
    tx: mpsc::Sender<(u64, String, bool)>,
    seq: u64,
}

impl SystemMic {
    pub fn spawn() -> Self {
        let shared = Arc::new(Mutex::new(MicSnapshot::default()));
        let (tx, rx) = mpsc::channel();
        let s = shared.clone();
        if let Err(e) = std::thread::Builder::new().name("rsoverlay-mic-mute".into()).spawn(move || imp::worker(rx, s)) {
            tracing::warn!("mic mute thread failed to start: {e}");
        }
        Self { shared, tx, seq: 0 }
    }
}

impl MicBackend for SystemMic {
    fn poll(&mut self) -> MicSnapshot {
        self.shared.lock().map(|s| s.clone()).unwrap_or_default()
    }

    fn set_muted(&mut self, id: &str, muted: bool) -> u64 {
        self.seq += 1;
        let _ = self.tx.send((self.seq, id.to_string(), muted));
        self.seq
    }

    fn flush(&mut self) {
        for _ in 0..60 {
            if self.shared.lock().is_ok_and(|s| s.acked >= self.seq) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        tracing::warn!("mic: exit restore not confirmed within 600 ms");
    }
}

/// The controller the app uses.
pub type SystemMicController = MicController<SystemMic, FileMarker>;

/// Start the real controller (recovers a leftover mute on its first tick).
pub fn system_controller(mode: MicMode) -> SystemMicController {
    MicController::new(SystemMic::spawn(), FileMarker::standard(), mode)
}

#[cfg(windows)]
mod imp {
    use super::{MicSnapshot, Target, POLL};
    use std::collections::HashMap;
    use std::sync::{mpsc, Arc, Mutex};
    use windows::core::{Result, HSTRING, PCWSTR};
    use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
    use windows::Win32::Media::Audio::{eCapture, eCommunications, eConsole, ERole, IMMDeviceEnumerator, MMDeviceEnumerator};
    use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED};

    pub(super) fn worker(rx: mpsc::Receiver<(u64, String, bool)>, shared: Arc<Mutex<MicSnapshot>>) {
        // SAFETY: COM init for this thread.
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        let e: IMMDeviceEnumerator = match unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) } {
            Ok(e) => e,
            Err(err) => {
                tracing::warn!("mic mute: MMDeviceEnumerator unavailable: {err}");
                return;
            }
        };
        let mut names: HashMap<String, String> = HashMap::new();
        let mut acked = 0;
        loop {
            let mut cmds = Vec::new();
            match rx.recv_timeout(POLL) {
                Ok(c) => cmds.push(c),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
            }
            while let Ok(c) = rx.try_recv() {
                cmds.push(c);
            }
            for (seq, id, muted) in cmds {
                if let Err(err) = set_mute(&e, &id, muted) {
                    tracing::warn!("mic mute: couldn't set mute on {id}: {err}");
                }
                acked = acked.max(seq);
            }
            let targets = read_targets(&e, &mut names);
            if let Ok(mut s) = shared.lock() {
                *s = MicSnapshot { targets, acked };
            }
        }
    }

    fn set_mute(e: &IMMDeviceEnumerator, id: &str, muted: bool) -> Result<()> {
        // SAFETY: COM calls on live interfaces; the id string outlives the call.
        unsafe {
            let d = e.GetDevice(PCWSTR(HSTRING::from(id).as_ptr()))?;
            let ep: IAudioEndpointVolume = d.Activate(CLSCTX_ALL, None)?;
            ep.SetMute(muted, std::ptr::null())
        }
    }

    /// The Default and the Communications recording devices (one entry
    /// when they are the same device).
    fn read_targets(e: &IMMDeviceEnumerator, names: &mut HashMap<String, String>) -> Vec<Target> {
        let mut out: Vec<Target> = Vec::new();
        for role in [eConsole, eCommunications] {
            if let Some(t) = read_target(e, role, names) {
                if !out.iter().any(|o| o.id == t.id) {
                    out.push(t);
                }
            }
        }
        out
    }

    fn read_target(e: &IMMDeviceEnumerator, role: ERole, names: &mut HashMap<String, String>) -> Option<Target> {
        // SAFETY: COM calls on live interfaces.
        unsafe {
            let d = e.GetDefaultAudioEndpoint(eCapture, role).ok()?;
            let id = crate::devices::id_of(&d)?;
            let ep: IAudioEndpointVolume = d.Activate(CLSCTX_ALL, None).ok()?;
            let muted = ep.GetMute().ok()?.as_bool();
            let name = names.entry(id.clone()).or_insert_with(|| crate::devices::friendly_name(&d).unwrap_or_else(|| id.clone())).clone();
            Some(Target { id, name, muted })
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use super::{MicSnapshot, Target};
    use crate::pulse::{self, Pacer};
    use std::sync::{mpsc, Arc, Mutex};
    use std::time::{Duration, Instant};

    /// How often the worker looks for commands; reads follow the sound
    /// server's change events (see [`Pacer`]).
    const TICK: Duration = Duration::from_millis(100);

    pub(super) fn worker(rx: mpsc::Receiver<(u64, String, bool)>, shared: Arc<Mutex<MicSnapshot>>) {
        if !pulse::available() {
            tracing::warn!("mic mute: pactl not found");
            // Commands are acknowledged anyway so the controller never waits.
            while let Ok((seq, ..)) = rx.recv() {
                if let Ok(mut s) = shared.lock() {
                    s.acked = s.acked.max(seq);
                }
            }
            return;
        }
        let hub = pulse::hub();
        let mut pacer = Pacer::default();
        let mut acked = 0;
        let mut force = false;
        loop {
            let mut cmds = Vec::new();
            match rx.recv_timeout(TICK) {
                Ok(c) => cmds.push(c),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
            }
            while let Ok(c) = rx.try_recv() {
                cmds.push(c);
            }
            for (seq, id, muted) in cmds {
                if let Err(err) = pulse::act(&["set-source-mute", &id, if muted { "1" } else { "0" }]) {
                    tracing::warn!("mic mute: couldn't set mute on {id}: {err}");
                }
                acked = acked.max(seq);
                force = true;
            }
            if pacer.due(Instant::now(), hub.generation(), hub.alive(), force) {
                force = false;
                let targets = read_targets();
                if let Ok(mut s) = shared.lock() {
                    *s = MicSnapshot { targets, acked };
                }
            } else if let Ok(mut s) = shared.lock() {
                s.acked = acked;
            }
        }
    }

    /// The default recording device (PulseAudio has one default for calls
    /// and everything else; every default source is muted, like Windows'
    /// Default and Communications roles). Monitors aren't microphones.
    fn read_targets() -> Vec<Target> {
        let (Some(default), Some(sources)) = (pulse::default_source(), pulse::sources()) else { return Vec::new() };
        sources
            .into_iter()
            .filter(|s| s.name == default && !s.monitor)
            .map(|s| Target { id: s.name, name: s.description, muted: s.level.muted })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    /// The pretend system: devices with a mute flag, which of them are the
    /// defaults, and (optionally) writes that land late.
    #[derive(Default)]
    struct World {
        devices: Vec<(String, bool)>,
        defaults: Vec<String>,
        seq: u64,
        acked: u64,
        lag: bool,
        pending: Vec<(u64, String, bool)>,
        log: Vec<(String, bool)>,
    }

    impl World {
        fn muted(&self, id: &str) -> bool {
            self.devices.iter().find(|d| d.0 == id).is_some_and(|d| d.1)
        }
        fn set(&mut self, id: &str, m: bool) {
            if let Some(d) = self.devices.iter_mut().find(|d| d.0 == id) {
                d.1 = m;
            }
        }
        /// Someone else (Windows, a headset button) changes it.
        fn outside(&mut self, id: &str, m: bool) {
            self.set(id, m);
        }
        fn deliver(&mut self) {
            for (seq, id, m) in std::mem::take(&mut self.pending) {
                self.set(&id, m);
                self.log.push((id, m));
                self.acked = seq;
            }
        }
    }

    struct Fake(Rc<RefCell<World>>);

    impl MicBackend for Fake {
        fn poll(&mut self) -> MicSnapshot {
            let w = self.0.borrow();
            let targets = w.defaults.iter().map(|id| Target { id: id.clone(), name: format!("name-{id}"), muted: w.muted(id) }).collect();
            MicSnapshot { targets, acked: w.acked }
        }
        fn set_muted(&mut self, id: &str, muted: bool) -> u64 {
            let mut w = self.0.borrow_mut();
            w.seq += 1;
            let seq = w.seq;
            w.pending.push((seq, id.to_string(), muted));
            if !w.lag {
                w.deliver();
            }
            seq
        }
        fn flush(&mut self) {
            self.0.borrow_mut().deliver();
        }
    }

    #[derive(Default)]
    struct Note(Rc<RefCell<Vec<String>>>);

    impl RestoreMarker for Note {
        fn load(&mut self) -> Vec<String> {
            self.0.borrow().clone()
        }
        fn store(&mut self, ids: &[String]) {
            *self.0.borrow_mut() = ids.to_vec();
        }
    }

    type Ctl = MicController<Fake, Note>;

    fn world(devs: &[(&str, bool)], defaults: &[&str]) -> Rc<RefCell<World>> {
        Rc::new(RefCell::new(World {
            devices: devs.iter().map(|(i, m)| (i.to_string(), *m)).collect(),
            defaults: defaults.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        }))
    }

    fn ctl(w: &Rc<RefCell<World>>, mode: MicMode) -> (Ctl, Rc<RefCell<Vec<String>>>) {
        let note = Rc::new(RefCell::new(Vec::new()));
        (MicController::new(Fake(w.clone()), Note(note.clone()), mode), note)
    }

    /// Tick until quiet, collecting the events.
    fn settle(c: &mut Ctl) -> Vec<MicEvent> {
        let mut all = Vec::new();
        for _ in 0..4 {
            all.extend(c.tick());
        }
        all
    }

    fn ev(muted: bool, cause: Cause) -> MicEvent {
        MicEvent { muted, cause }
    }

    #[test]
    fn toggle_starts_silent_and_mutes_on_press() {
        let w = world(&[("m", false)], &["m"]);
        let (mut c, note) = ctl(&w, MicMode::Toggle);
        assert!(settle(&mut c).is_empty(), "nothing is announced at start");
        assert!(w.borrow().log.is_empty(), "Toggle writes nothing until pressed");
        assert_eq!(c.status(), MicStatus { present: true, muted: false, device: "name-m".into() });
        c.set_held(true);
        assert_eq!(settle(&mut c), [ev(true, Cause::Input)]);
        assert!(w.borrow().muted("m"));
        c.set_held(false);
        assert!(settle(&mut c).is_empty(), "release does nothing in Toggle");
        c.click();
        assert_eq!(settle(&mut c), [ev(false, Cause::Input)]);
        assert!(!w.borrow().muted("m"));
        assert!(note.borrow().is_empty(), "Toggle never leaves a marker");
    }

    #[test]
    fn toggle_leaves_the_mute_alone_on_exit() {
        let w = world(&[("m", false)], &["m"]);
        let (mut c, _) = ctl(&w, MicMode::Toggle);
        settle(&mut c);
        c.click();
        settle(&mut c);
        c.shutdown();
        assert!(w.borrow().muted("m"), "the user's mute stays");
    }

    #[test]
    fn mic_already_muted_at_start_is_adopted() {
        let w = world(&[("m", true)], &["m"]);
        let (mut c, _) = ctl(&w, MicMode::Toggle);
        assert!(settle(&mut c).is_empty());
        assert!(c.status().muted);
        c.click();
        assert_eq!(settle(&mut c), [ev(false, Cause::Input)]);
    }

    #[test]
    fn hold_to_talk_is_muted_until_held() {
        let w = world(&[("m", false)], &["m"]);
        let (mut c, note) = ctl(&w, MicMode::HoldToTalk);
        assert!(settle(&mut c).is_empty());
        assert!(w.borrow().muted("m"), "PTT mutes at start");
        assert_eq!(*note.borrow(), ["m"], "and notes it for crash recovery");
        c.set_held(true);
        assert_eq!(settle(&mut c), [ev(false, Cause::Input)]);
        assert!(note.borrow().is_empty(), "nothing is stranded while it's open");
        c.set_held(false);
        assert_eq!(settle(&mut c), [ev(true, Cause::Input)]);
        assert_eq!(*note.borrow(), ["m"]);
    }

    #[test]
    fn hold_to_talk_wrist_click_latches_open_and_a_press_clears_it() {
        let w = world(&[("m", false)], &["m"]);
        let (mut c, _) = ctl(&w, MicMode::HoldToTalk);
        settle(&mut c);
        c.click();
        assert_eq!(settle(&mut c), [ev(false, Cause::Input)]);
        assert!(!w.borrow().muted("m"));
        c.click();
        assert_eq!(settle(&mut c), [ev(true, Cause::Input)]);
        c.click();
        settle(&mut c);
        c.set_held(true);
        c.set_held(false);
        assert_eq!(settle(&mut c), [ev(true, Cause::Input)], "press + release ends the latch");
    }

    #[test]
    fn hold_to_mute_is_live_until_held() {
        let w = world(&[("m", false)], &["m"]);
        let (mut c, note) = ctl(&w, MicMode::HoldToMute);
        assert!(settle(&mut c).is_empty());
        assert!(!w.borrow().muted("m"), "push-to-mute leaves a live mic live");
        c.set_held(true);
        assert_eq!(settle(&mut c), [ev(true, Cause::Input)]);
        assert_eq!(*note.borrow(), ["m"]);
        c.set_held(false);
        assert_eq!(settle(&mut c), [ev(false, Cause::Input)]);
        assert!(note.borrow().is_empty());
    }

    #[test]
    fn hold_to_mute_keeps_a_mic_the_user_muted() {
        let w = world(&[("m", true)], &["m"]);
        let (mut c, _) = ctl(&w, MicMode::HoldToMute);
        settle(&mut c);
        assert!(w.borrow().muted("m"), "an already-muted mic isn't opened");
        assert!(w.borrow().log.is_empty());
    }

    #[test]
    fn clean_exit_puts_the_mic_back_and_clears_the_marker() {
        let w = world(&[("m", false)], &["m"]);
        let (mut c, note) = ctl(&w, MicMode::HoldToTalk);
        settle(&mut c);
        assert!(w.borrow().muted("m"));
        c.shutdown();
        assert!(!w.borrow().muted("m"), "restored to its pre-RSOverlay state");
        assert!(note.borrow().is_empty());
        // Dropping after shutdown does nothing more.
        let writes = w.borrow().log.len();
        drop(c);
        assert_eq!(w.borrow().log.len(), writes);
    }

    #[test]
    fn exit_restores_a_mic_that_was_muted_before_us_to_muted() {
        let w = world(&[("m", true)], &["m"]);
        let (mut c, _) = ctl(&w, MicMode::HoldToTalk);
        settle(&mut c);
        c.set_held(true);
        settle(&mut c);
        assert!(!w.borrow().muted("m"));
        c.shutdown();
        assert!(w.borrow().muted("m"), "it was muted when we came, so it is when we leave");
    }

    #[test]
    fn dropping_restores_too() {
        let w = world(&[("m", false)], &["m"]);
        {
            let (mut c, _) = ctl(&w, MicMode::HoldToTalk);
            settle(&mut c);
            assert!(w.borrow().muted("m"));
        }
        assert!(!w.borrow().muted("m"));
    }

    #[test]
    fn a_crash_leftover_is_unmuted_at_the_next_start() {
        // The previous run (hold to talk) died with the mic muted.
        let w = world(&[("m", true), ("other", true)], &["m"]);
        let note = Rc::new(RefCell::new(vec!["m".to_string()]));
        let mut c: Ctl = MicController::new(Fake(w.clone()), Note(note.clone()), MicMode::Toggle);
        settle(&mut c);
        assert!(!w.borrow().muted("m"), "restored");
        assert!(w.borrow().muted("other"), "devices we never touched stay as they are");
        assert!(note.borrow().is_empty());
        assert!(!c.status().muted && c.status().present);
    }

    #[test]
    fn a_crash_leftover_does_not_fool_hold_to_talk() {
        let w = world(&[("m", true)], &["m"]);
        let note = Rc::new(RefCell::new(vec!["m".to_string()]));
        let mut c: Ctl = MicController::new(Fake(w.clone()), Note(note.clone()), MicMode::HoldToTalk);
        settle(&mut c);
        assert!(w.borrow().muted("m"), "unmuted, then muted again as PTT wants");
        assert!(w.borrow().log.contains(&("m".to_string(), false)));
        c.shutdown();
        assert!(!w.borrow().muted("m"), "and the baseline recorded is the restored one");
    }

    #[test]
    fn outside_changes_are_adopted_in_toggle() {
        let w = world(&[("m", false)], &["m"]);
        let (mut c, _) = ctl(&w, MicMode::Toggle);
        settle(&mut c);
        w.borrow_mut().outside("m", true);
        assert_eq!(settle(&mut c), [ev(true, Cause::External)]);
        assert!(c.status().muted);
        c.click();
        assert_eq!(settle(&mut c), [ev(false, Cause::Input)], "the next press unmutes");
    }

    #[test]
    fn outside_unmute_in_push_to_talk_becomes_a_latch() {
        let w = world(&[("m", false)], &["m"]);
        let (mut c, _) = ctl(&w, MicMode::HoldToTalk);
        settle(&mut c);
        w.borrow_mut().outside("m", false);
        assert_eq!(settle(&mut c), [ev(false, Cause::External)]);
        assert!(!w.borrow().muted("m"), "not fought");
        c.set_held(true);
        c.set_held(false);
        assert_eq!(settle(&mut c), [ev(true, Cause::Input)]);
    }

    #[test]
    fn a_late_write_is_not_mistaken_for_an_outside_change() {
        let w = world(&[("m", false)], &["m"]);
        let (mut c, _) = ctl(&w, MicMode::Toggle);
        settle(&mut c);
        w.borrow_mut().lag = true;
        c.click();
        // Announced at once, from what we believe...
        assert_eq!(c.tick(), [ev(true, Cause::Input)]);
        // ...and the stale snapshots while the write is in flight say nothing.
        assert!(c.tick().is_empty());
        assert!(c.status().muted);
        w.borrow_mut().deliver();
        assert!(settle(&mut c).is_empty());
        assert!(w.borrow().muted("m"));
    }

    #[test]
    fn voice_typing_opens_the_mic_and_closes_it_again() {
        let w = world(&[("m", false)], &["m"]);
        let (mut c, _) = ctl(&w, MicMode::Toggle);
        settle(&mut c);
        c.click();
        settle(&mut c);
        assert!(w.borrow().muted("m"));
        c.set_voice_active(true);
        assert_eq!(settle(&mut c), [ev(false, Cause::Voice)]);
        assert!(!w.borrow().muted("m"), "the recorder hears the mic");
        c.set_voice_active(false);
        assert_eq!(settle(&mut c), [ev(true, Cause::Voice)]);
        assert!(w.borrow().muted("m"), "back to muted for Discord");
    }

    #[test]
    fn voice_typing_on_a_live_mic_changes_nothing() {
        let w = world(&[("m", false)], &["m"]);
        let (mut c, _) = ctl(&w, MicMode::Toggle);
        settle(&mut c);
        c.set_voice_active(true);
        c.set_voice_active(false);
        assert!(settle(&mut c).is_empty());
        assert!(w.borrow().log.is_empty());
    }

    #[test]
    fn voice_typing_in_push_to_talk_and_a_crash_midway() {
        let w = world(&[("m", false)], &["m"]);
        let (mut c, note) = ctl(&w, MicMode::HoldToTalk);
        settle(&mut c);
        c.set_voice_active(true);
        settle(&mut c);
        assert!(!w.borrow().muted("m"));
        assert!(note.borrow().is_empty(), "open mic: nothing to strand");
        c.set_voice_active(false);
        assert_eq!(settle(&mut c), [ev(true, Cause::Voice)]);
        assert_eq!(*note.borrow(), ["m"]);
    }

    #[test]
    fn a_new_default_mic_inherits_the_mute_and_the_old_one_is_put_back() {
        let w = world(&[("pc", false), ("hmd", false)], &["pc"]);
        let (mut c, _) = ctl(&w, MicMode::Toggle);
        settle(&mut c);
        c.click();
        settle(&mut c);
        assert!(w.borrow().muted("pc"));
        // SteamVR / the user makes the headset mic the default.
        w.borrow_mut().defaults = vec!["hmd".into()];
        settle(&mut c);
        assert!(w.borrow().muted("hmd"), "still muted");
        assert!(!w.borrow().muted("pc"), "the old mic isn't left muted behind us");
        assert!(c.status().muted);
        c.click();
        settle(&mut c);
        assert!(!w.borrow().muted("hmd"));
    }

    #[test]
    fn a_live_mic_never_unmutes_a_new_default_that_is_muted() {
        let w = world(&[("pc", false), ("hmd", true)], &["pc"]);
        let (mut c, _) = ctl(&w, MicMode::Toggle);
        settle(&mut c);
        w.borrow_mut().defaults = vec!["hmd".into()];
        settle(&mut c);
        assert!(w.borrow().muted("hmd"));
        assert!(c.status().muted, "shown as it is");
    }

    #[test]
    fn push_to_talk_follows_the_default_mic() {
        let w = world(&[("pc", false), ("hmd", false)], &["pc"]);
        let (mut c, _) = ctl(&w, MicMode::HoldToTalk);
        settle(&mut c);
        w.borrow_mut().defaults = vec!["hmd".into()];
        settle(&mut c);
        assert!(w.borrow().muted("hmd"));
        assert!(!w.borrow().muted("pc"));
        c.shutdown();
        assert!(!w.borrow().muted("hmd"));
    }

    #[test]
    fn default_and_communications_mics_are_muted_together() {
        let w = world(&[("a", false), ("b", false)], &["a", "b"]);
        let (mut c, _) = ctl(&w, MicMode::Toggle);
        settle(&mut c);
        assert_eq!(c.status().device, "name-a + name-b");
        c.click();
        settle(&mut c);
        assert!(w.borrow().muted("a") && w.borrow().muted("b"));
        // One of them gets unmuted from outside: the mic shows live.
        w.borrow_mut().outside("b", false);
        assert_eq!(settle(&mut c), [ev(false, Cause::External)]);
        c.click();
        settle(&mut c);
        assert!(w.borrow().muted("a") && w.borrow().muted("b"), "the next press mutes both again");
    }

    #[test]
    fn no_mic_means_a_greyed_button_and_a_dead_click() {
        let w = world(&[], &[]);
        let (mut c, _) = ctl(&w, MicMode::Toggle);
        assert!(settle(&mut c).is_empty());
        assert!(!c.status().present && !c.status().muted);
        c.click();
        assert!(settle(&mut c).is_empty());
        // A mic appears later.
        {
            let mut wm = w.borrow_mut();
            wm.devices.push(("m".into(), false));
            wm.defaults.push("m".into());
        }
        assert!(settle(&mut c).is_empty());
        assert!(c.status().present);
    }

    #[test]
    fn switching_mode_takes_over_or_lets_go() {
        let w = world(&[("m", false)], &["m"]);
        let (mut c, note) = ctl(&w, MicMode::HoldToTalk);
        settle(&mut c);
        assert!(w.borrow().muted("m"));
        // Back to Toggle: stays muted (that's the current state), no marker, nothing restored at exit.
        c.set_mode(MicMode::Toggle);
        settle(&mut c);
        assert!(w.borrow().muted("m"));
        assert!(note.borrow().is_empty());
        c.shutdown();
        assert!(w.borrow().muted("m"));
        // Toggle -> hold to talk mutes at once.
        let w2 = world(&[("m", false)], &["m"]);
        let (mut c2, _) = ctl(&w2, MicMode::Toggle);
        settle(&mut c2);
        c2.set_mode(MicMode::HoldToTalk);
        assert_eq!(settle(&mut c2), [ev(true, Cause::External)]);
    }

    /// Real default mic, real WASAPI mute, restored within ~1 s: hold to
    /// talk mutes it, a clean shutdown puts it back and removes the marker
    /// file. A guard puts the original state back even if an assert fails.
    /// `cargo test -p rsoverlay-audio --offline -- --ignored --nocapture live_mute`
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn live_mute_round_trip_restores_the_mic() {
        struct Guard(SystemMic, Vec<Target>);
        impl Drop for Guard {
            fn drop(&mut self) {
                for t in &self.1 {
                    self.0.set_muted(&t.id, t.muted);
                }
                self.0.flush();
            }
        }
        let mut probe = SystemMic::spawn();
        let mut before = Vec::new();
        for _ in 0..30 {
            std::thread::sleep(Duration::from_millis(50));
            before = probe.poll().targets;
            if !before.is_empty() {
                break;
            }
        }
        assert!(!before.is_empty(), "no default recording device");
        println!("before: {before:?}");
        if before.iter().any(|t| t.muted) {
            println!("already muted: not touching it");
            return;
        }
        let _guard = Guard(SystemMic::spawn(), before.clone());
        let path = std::env::temp_dir().join(format!("rso-mic-marker-{}.txt", std::process::id()));
        let started = std::time::Instant::now();
        let mut c = MicController::new(SystemMic::spawn(), FileMarker::new(path.clone()), MicMode::HoldToTalk);
        let mut seen_muted = false;
        for _ in 0..30 {
            c.tick();
            std::thread::sleep(Duration::from_millis(20));
            if probe.poll().targets.iter().all(|t| t.muted) {
                seen_muted = true;
                break;
            }
        }
        assert!(seen_muted, "the real endpoint muted");
        assert!(path.exists(), "marker written while muted by us");
        c.shutdown();
        let after = probe.poll().targets;
        std::thread::sleep(Duration::from_millis(150));
        let after2 = probe.poll().targets;
        println!("muted for {:?}; after shutdown {after:?} / {after2:?}", started.elapsed());
        assert!(after2.iter().all(|t| !t.muted), "restored");
        assert!(!path.exists(), "marker removed");
    }
}
