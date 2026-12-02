//! Default audio device switching: list the output / input devices and
//! make one the Windows default.
//!
//! Like the mixer, every COM object lives on one worker thread; the UI
//! reads a [`DeviceLists`] snapshot and sends commands. The list refreshes
//! on request (the volume card asks every ~1.5 s while it is on screen)
//! rather than through `IMMNotificationClient`: enumerating a handful of
//! endpoints is cheap, and it means nothing runs while the card is closed.
//!
//! Switching sets all three Windows roles (Default, Multimedia and
//! Communications) like the Sound control panel's "Set Default" button, so
//! games, music and chat apps all follow.

use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Output (speakers, headset) or input (microphone).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Flow {
    Output,
    Input,
}

impl Flow {
    pub fn label(self) -> &'static str {
        match self {
            Self::Output => "Output",
            Self::Input => "Input",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    /// Endpoint id (`IMMDevice::GetId`).
    pub id: String,
    /// Friendly name ("Speakers (Realtek Audio)").
    pub name: String,
    /// The Windows default device (the "Default Device" role).
    pub default: bool,
    /// The default for calls (the "Default Communications Device" role).
    pub communications: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeviceLists {
    pub outputs: Vec<Device>,
    pub inputs: Vec<Device>,
}

impl DeviceLists {
    pub fn of(&self, flow: Flow) -> &[Device] {
        match flow {
            Flow::Output => &self.outputs,
            Flow::Input => &self.inputs,
        }
    }

    fn of_mut(&mut self, flow: Flow) -> &mut Vec<Device> {
        match flow {
            Flow::Output => &mut self.outputs,
            Flow::Input => &mut self.inputs,
        }
    }

    /// The current default of one kind.
    pub fn current(&self, flow: Flow) -> Option<&Device> {
        self.of(flow).iter().find(|d| d.default)
    }
}

/// Sort for display (by name, ties by id) and, when `default_id` / `comms_id`
/// are known, mark them. Pure.
pub fn arrange(mut list: Vec<Device>, default_id: Option<&str>, comms_id: Option<&str>) -> Vec<Device> {
    for d in &mut list {
        d.default = default_id == Some(d.id.as_str());
        d.communications = comms_id == Some(d.id.as_str());
    }
    list.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then_with(|| a.id.cmp(&b.id)));
    list
}

#[derive(Debug)]
enum Cmd {
    Refresh,
    SetDefault(Flow, String),
}

#[derive(Default)]
struct Shared {
    lists: DeviceLists,
    /// Set once the first enumeration finished.
    loaded: bool,
    /// Result of the last switch, shown once.
    message: Option<String>,
}

pub struct AudioDevices {
    shared: Arc<Mutex<Shared>>,
    tx: mpsc::Sender<Cmd>,
}

impl AudioDevices {
    /// Spawn the worker (it exits when this is dropped) and ask for a
    /// first listing.
    pub fn spawn() -> Self {
        let shared = Arc::new(Mutex::new(Shared::default()));
        let (tx, rx) = mpsc::channel();
        let s = shared.clone();
        if let Err(e) = std::thread::Builder::new().name("rsoverlay-audio-devices".into()).spawn(move || imp::worker(rx, s)) {
            tracing::warn!("audio devices thread failed to start: {e}");
        }
        let _ = tx.send(Cmd::Refresh);
        Self { shared, tx }
    }

    /// Made-up devices, no worker (screenshots, tests): picking only
    /// changes the list.
    pub fn fixed(lists: DeviceLists) -> Self {
        Self { shared: Arc::new(Mutex::new(Shared { lists, loaded: true, message: None })), tx: mpsc::channel().0 }
    }

    pub fn lists(&self) -> DeviceLists {
        self.shared.lock().map(|s| s.lists.clone()).unwrap_or_default()
    }

    /// The first listing is in (until then the card shows "Loading").
    pub fn loaded(&self) -> bool {
        self.shared.lock().is_ok_and(|s| s.loaded)
    }

    /// Re-read the devices (cheap; coalesced by the worker).
    pub fn refresh(&self) {
        let _ = self.tx.send(Cmd::Refresh);
    }

    /// Make `id` the default device of `flow`. The list updates at once;
    /// the worker confirms (or reports why not) through [`Self::take_message`].
    pub fn set_default(&self, flow: Flow, id: &str) {
        if let Ok(mut s) = self.shared.lock() {
            let list = s.lists.of_mut(flow);
            for d in list.iter_mut() {
                d.default = d.id == id;
                d.communications = d.id == id;
            }
        }
        let _ = self.tx.send(Cmd::SetDefault(flow, id.to_string()));
    }

    /// The outcome of the last switch ("Output is now Headset", or why it
    /// failed), once.
    pub fn take_message(&self) -> Option<String> {
        self.shared.lock().ok().and_then(|mut s| s.message.take())
    }
}

/// Message for a finished switch. Pure.
pub fn switched_message(flow: Flow, name: &str, result: &Result<(), String>) -> String {
    match result {
        Ok(()) => format!("{} is now {name}", flow.label()),
        Err(e) => format!("Couldn't switch the {} device: {e}", flow.label().to_lowercase()),
    }
}

/// How long the worker waits for a command before looping (the channel
/// closing ends it).
const IDLE: Duration = Duration::from_secs(5);

#[cfg(windows)]
mod imp {
    use super::{arrange, switched_message, Cmd, Device, DeviceLists, Shared, IDLE};
    use crate::policy::{IPolicyConfig, Role};
    use std::collections::HashMap;
    use std::sync::{mpsc, Arc, Mutex};
    use windows::core::Result;
    use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
    use windows::Win32::Media::Audio::{
        eCapture, eCommunications, eConsole, eRender, EDataFlow, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator,
        DEVICE_STATE_ACTIVE,
    };
    use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_ALL, COINIT_MULTITHREADED, STGM_READ};

    pub(super) fn worker(rx: mpsc::Receiver<Cmd>, shared: Arc<Mutex<Shared>>) {
        // SAFETY: COM init for this thread.
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        let enumerator: IMMDeviceEnumerator = match unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) } {
            Ok(e) => e,
            Err(e) => {
                tracing::warn!("audio devices: MMDeviceEnumerator unavailable: {e}");
                if let Ok(mut s) = shared.lock() {
                    s.loaded = true;
                }
                return;
            }
        };
        let mut names: HashMap<String, String> = HashMap::new();
        let mut policy: Option<std::result::Result<IPolicyConfig, String>> = None;
        loop {
            let first = match rx.recv_timeout(IDLE) {
                Ok(c) => Some(c),
                Err(mpsc::RecvTimeoutError::Timeout) => None,
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
            };
            let mut cmds: Vec<Cmd> = first.into_iter().collect();
            while let Ok(c) = rx.try_recv() {
                cmds.push(c);
            }
            let mut message = None;
            for c in cmds {
                if let Cmd::SetDefault(flow, id) = c {
                    let policy = policy.get_or_insert_with(|| IPolicyConfig::new().map_err(|e| format!("this Windows doesn't offer it ({e})")));
                    let r = match policy {
                        Ok(p) => set_all_roles(p, &id).map_err(|e| e.to_string()),
                        Err(e) => Err(e.clone()),
                    };
                    let name = names.get(&id).cloned().unwrap_or_else(|| id.clone());
                    if let Err(e) = &r {
                        tracing::warn!("audio devices: switching {flow:?} to {name}: {e}");
                    }
                    message = Some(switched_message(flow, &name, &r));
                }
            }
            let lists = DeviceLists { outputs: list(&enumerator, eRender, &mut names), inputs: list(&enumerator, eCapture, &mut names) };
            if let Ok(mut s) = shared.lock() {
                s.lists = lists;
                s.loaded = true;
                if message.is_some() {
                    s.message = message;
                }
            }
        }
    }

    /// Default, Multimedia and Communications, like the Sound panel.
    fn set_all_roles(p: &IPolicyConfig, id: &str) -> Result<()> {
        for role in [Role::Console, Role::Multimedia, Role::Communications] {
            p.set_default_endpoint(id, role)?;
        }
        Ok(())
    }

    fn list(e: &IMMDeviceEnumerator, flow: EDataFlow, names: &mut HashMap<String, String>) -> Vec<Device> {
        // SAFETY: COM calls on live interfaces.
        unsafe {
            let default_id = e.GetDefaultAudioEndpoint(flow, eConsole).ok().and_then(|d| id_of(&d));
            let comms_id = e.GetDefaultAudioEndpoint(flow, eCommunications).ok().and_then(|d| id_of(&d));
            let Ok(coll) = e.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE) else { return Vec::new() };
            let n = coll.GetCount().unwrap_or(0);
            let mut out = Vec::new();
            for i in 0..n {
                let Ok(d) = coll.Item(i) else { continue };
                let Some(id) = id_of(&d) else { continue };
                let name = names.entry(id.clone()).or_insert_with(|| friendly_name(&d).unwrap_or_else(|| id.clone())).clone();
                out.push(Device { id, name, default: false, communications: false });
            }
            arrange(out, default_id.as_deref(), comms_id.as_deref())
        }
    }

    pub(crate) fn id_of(d: &IMMDevice) -> Option<String> {
        // SAFETY: GetId returns a CoTaskMem string we copy and free.
        unsafe {
            let p = d.GetId().ok()?;
            let s = p.to_string().ok();
            CoTaskMemFree(Some(p.0 as *const _));
            s
        }
    }

    pub(crate) fn friendly_name(d: &IMMDevice) -> Option<String> {
        // SAFETY: property-store read; the PROPVARIANT holds a VT_LPWSTR
        // for the friendly name, read before it is dropped.
        unsafe {
            let store = d.OpenPropertyStore(STGM_READ).ok()?;
            let v = store.GetValue(&PKEY_Device_FriendlyName).ok()?;
            let p = v.Anonymous.Anonymous.Anonymous.pwszVal;
            (!p.is_null()).then(|| p.to_string().ok()).flatten()
        }
    }

    /// `(default render, default capture, default communications capture)`
    /// ids: for the live checks.
    #[cfg(test)]
    pub(super) fn default_ids() -> (Option<String>, Option<String>, Option<String>) {
        // SAFETY: COM calls on live interfaces.
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let e: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).expect("enumerator");
            let id = |f, r| e.GetDefaultAudioEndpoint(f, r).ok().and_then(|d| id_of(&d));
            (id(eRender, eConsole), id(eCapture, eConsole), id(eCapture, eCommunications))
        }
    }

    /// The mix format through the public `IAudioClient`, for the live
    /// layout cross-check.
    #[cfg(test)]
    pub(super) fn public_mix_format(id: &str) -> (u16, u32, u16) {
        use windows::core::{HSTRING, PCWSTR};
        use windows::Win32::Media::Audio::IAudioClient;
        // SAFETY: COM calls on live interfaces; the format is freed.
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let e: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).expect("enumerator");
            let d = e.GetDevice(PCWSTR(HSTRING::from(id).as_ptr())).expect("device");
            let c: IAudioClient = d.Activate(CLSCTX_ALL, None).expect("client");
            let f = c.GetMixFormat().expect("format");
            let r = ((*f).nChannels, (*f).nSamplesPerSec, (*f).wBitsPerSample);
            CoTaskMemFree(Some(f as *const _));
            r
        }
    }
}

#[cfg(windows)]
pub(crate) use imp::{friendly_name, id_of};

#[cfg(not(windows))]
mod imp {
    use super::{arrange, switched_message, Cmd, Device, DeviceLists, Flow, Shared, IDLE};
    use crate::pulse::{self, Pacer, PulseDevice};
    use std::sync::{mpsc, Arc, Mutex};
    use std::time::Instant;

    pub(super) fn worker(rx: mpsc::Receiver<Cmd>, shared: Arc<Mutex<Shared>>) {
        if !pulse::available() {
            tracing::warn!("audio devices: pactl not found");
            if let Ok(mut s) = shared.lock() {
                s.loaded = true;
            }
            while rx.recv().is_ok() {}
            return;
        }
        let hub = pulse::hub();
        let mut pacer = Pacer::default();
        loop {
            let first = match rx.recv_timeout(IDLE) {
                Ok(c) => Some(c),
                Err(mpsc::RecvTimeoutError::Timeout) => None,
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
            };
            let mut cmds: Vec<Cmd> = first.into_iter().collect();
            while let Ok(c) = rx.try_recv() {
                cmds.push(c);
            }
            let mut message = None;
            let mut force = false;
            for c in cmds {
                if let Cmd::SetDefault(flow, id) = c {
                    let r = set_default(flow, &id);
                    let name = name_of(flow, &id).unwrap_or_else(|| id.clone());
                    if let Err(e) = &r {
                        tracing::warn!("audio devices: switching {flow:?} to {name}: {e}");
                    }
                    message = Some(switched_message(flow, &name, &r));
                    force = true;
                }
            }
            // The card asks for a refresh about every 1.5 s while it is on
            // screen; each read runs pactl a few times, so only read when
            // something changed (or as the slow safety net).
            if !pacer.due(Instant::now(), hub.generation(), hub.alive(), force) && message.is_none() && !first_listing(&shared) {
                continue;
            }
            let lists = read();
            if let Ok(mut s) = shared.lock() {
                if let Some(l) = lists {
                    s.lists = l;
                }
                s.loaded = true;
                if message.is_some() {
                    s.message = message;
                }
            }
        }
    }

    fn first_listing(shared: &Mutex<Shared>) -> bool {
        shared.lock().is_ok_and(|s| !s.loaded)
    }

    fn set_default(flow: Flow, id: &str) -> Result<(), String> {
        pulse::act(&[if flow == Flow::Output { "set-default-sink" } else { "set-default-source" }, id])
    }

    fn name_of(flow: Flow, id: &str) -> Option<String> {
        let list = if flow == Flow::Output { pulse::sinks() } else { pulse::sources() }?;
        list.into_iter().find(|d| d.name == id).map(|d| d.description)
    }

    /// Both lists, `None` when the sound server doesn't answer.
    fn read() -> Option<DeviceLists> {
        let (sinks, sources) = (pulse::sinks()?, pulse::sources()?);
        let (def_sink, def_source) = (pulse::default_sink(), pulse::default_source());
        Some(DeviceLists {
            outputs: arrange(devices(sinks, false), def_sink.as_deref(), def_sink.as_deref()),
            inputs: arrange(devices(sources, true), def_source.as_deref(), def_source.as_deref()),
        })
    }

    fn devices(list: Vec<PulseDevice>, hide_monitors: bool) -> Vec<Device> {
        list.into_iter()
            .filter(|d| !(hide_monitors && d.monitor))
            .map(|d| Device { id: d.name, name: d.description, default: false, communications: false })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dev(id: &str, name: &str) -> Device {
        Device { id: id.into(), name: name.into(), default: false, communications: false }
    }

    #[test]
    fn arranged_by_name_with_defaults_marked() {
        let out = arrange(vec![dev("b", "speakers"), dev("a", "Headset"), dev("c", "Monitor")], Some("b"), Some("a"));
        let names: Vec<_> = out.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names, ["Headset", "Monitor", "speakers"]);
        assert!(out[2].default && !out[2].communications);
        assert!(out[0].communications && !out[0].default);
        assert!(!out[1].default);
        let none = arrange(vec![dev("a", "A")], None, None);
        assert!(!none[0].default);
    }

    #[test]
    fn picking_a_device_marks_it_at_once() {
        let d = AudioDevices { shared: Arc::new(Mutex::new(Shared::default())), tx: mpsc::channel().0 };
        d.shared.lock().unwrap().lists.inputs = arrange(vec![dev("a", "A"), dev("b", "B")], Some("a"), Some("a"));
        d.set_default(Flow::Input, "b");
        let l = d.lists();
        assert_eq!(l.current(Flow::Input).map(|x| x.id.as_str()), Some("b"));
        assert_eq!(l.inputs.iter().filter(|x| x.default).count(), 1);
        assert!(l.current(Flow::Output).is_none());
    }

    #[test]
    fn messages_say_what_happened() {
        assert_eq!(switched_message(Flow::Output, "Headset", &Ok(())), "Output is now Headset");
        assert!(switched_message(Flow::Input, "Mic", &Err("nope".into())).contains("Couldn't switch the input device: nope"));
    }

    /// Read-only cross-check of the hand-written `IPolicyConfig` layout:
    /// the interface exists, and slot 3 (GetMixFormat) returns the same
    /// format as the public API. Changes nothing.
    /// `cargo test -p rsoverlay-audio -- --ignored --nocapture live_policy`
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn live_policy_layout_matches_the_public_api() {
        let p = crate::policy::IPolicyConfig::new().expect("IPolicyConfig is available");
        let (out, mic, _) = imp::default_ids();
        for id in [out, mic].into_iter().flatten() {
            let via_policy = p.mix_format(&id).expect("GetMixFormat via slot 3");
            let public = imp::public_mix_format(&id);
            println!("{id}: policy {via_policy:?}, public {public:?}");
            assert_eq!(via_policy, public);
        }
    }

    /// Calls SetDefaultEndpoint (slot 13) with an id that doesn't exist:
    /// Windows must answer with an error and the defaults must not move.
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn live_set_default_rejects_a_bogus_id_and_changes_nothing() {
        let before = imp::default_ids();
        let p = crate::policy::IPolicyConfig::new().expect("IPolicyConfig is available");
        for role in [crate::policy::Role::Console, crate::policy::Role::Multimedia, crate::policy::Role::Communications] {
            let r = p.set_default_endpoint("{0.0.0.00000000}.{00000000-0000-0000-0000-000000000000}", role);
            println!("bogus id, {role:?}: {r:?}");
            assert!(r.is_err());
        }
        assert_eq!(imp::default_ids(), before);
    }

    /// Read-only: lists both kinds as the volume card would.
    #[test]
    #[ignore]
    fn live_lists() {
        let d = AudioDevices::spawn();
        std::thread::sleep(Duration::from_millis(800));
        let l = d.lists();
        for (f, v) in [("outputs", &l.outputs), ("inputs", &l.inputs)] {
            println!("{f}:");
            for x in v {
                println!("  {} {} {}{}", if x.default { "*" } else { " " }, x.name, x.id, if x.communications { " (calls)" } else { "" });
            }
        }
        assert!(d.loaded());
    }
}
