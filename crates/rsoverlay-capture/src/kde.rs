//! Moving and resizing windows on KDE Plasma (Wayland) through KWin's
//! scripting interface over D-Bus: load a tiny generated script
//! (`kwin.rs`), run it, and hear its result back on a one-method service.
//!
//! Which window? The portal's stream says nothing KWin can match for sure
//! (its `mapping_id` is tried when it looks like a KWin window id). So a
//! shared window is found by size, and only when exactly one window has
//! that size; the id KWin reports is remembered, which makes every later
//! call exact. Ambiguous means an error, never a guess.

use crate::kwin::{self, Op, Reply, Target};
use anyhow::{anyhow, bail, Context, Result};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{mpsc, Mutex};
use std::time::Duration;
use zbus::blocking::{Connection, Proxy};

const KWIN: &str = "org.kde.KWin";

struct Sink(Mutex<mpsc::Sender<String>>);

#[zbus::interface(name = "org.rsoverlay.KWinReply")]
impl Sink {
    fn done(&self, msg: String) {
        if let Ok(tx) = self.0.lock() {
            let _ = tx.send(msg);
        }
    }
}

/// What was learned about each shared window (by share id).
static LEARNED: Mutex<Option<HashMap<isize, Target>>> = Mutex::new(None);

/// How to look for share `id`: what was learned from KWin, else the
/// portal's own hints.
pub fn target_for(id: isize, mapping: Option<&str>, size: Option<(u32, u32)>) -> Target {
    let learned = LEARNED.lock().ok().and_then(|l| l.as_ref().and_then(|m| m.get(&id).cloned()));
    learned.unwrap_or_else(|| Target { uuid: mapping.and_then(kwin::normalize_uuid), size })
}

fn learn(id: isize, r: &Reply) {
    if let Ok(mut l) = LEARNED.lock() {
        l.get_or_insert_with(HashMap::new).insert(id, Target { uuid: Some(r.uuid.clone()), size: Some((r.w, r.h)) });
    }
}

/// Run `op` on the window of share `id` described by `target`.
pub fn run(id: isize, op: &Op, target: &Target) -> Result<Reply> {
    static N: AtomicU32 = AtomicU32::new(1);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let conn = Connection::session().context("no D-Bus session bus")?;
    let service = kwin::reply_service_name(std::process::id(), n);
    let (tx, rx) = mpsc::channel();
    conn.object_server().at(kwin::REPLY_PATH, Sink(Mutex::new(tx))).context("offering the reply service")?;
    conn.request_name(service.as_str()).context("taking the reply service's name")?;

    let dir = std::env::var_os("XDG_RUNTIME_DIR").map(std::path::PathBuf::from).unwrap_or_else(std::env::temp_dir);
    let file = dir.join(format!("rsoverlay-kwin-{}-{n}.js", std::process::id()));
    std::fs::write(&file, kwin::script(op, target, &service)).context("writing the KWin script")?;
    let plugin = format!("rsoverlay-{}-{n}", std::process::id());
    let result = load_and_wait(&conn, &file, &plugin, &rx);
    let _ = std::fs::remove_file(&file);
    let reply = result?;
    let reply = kwin::parse_reply(&reply).map_err(|e| anyhow!(e))?;
    learn(id, &reply);
    Ok(reply)
}

fn load_and_wait(conn: &Connection, file: &std::path::Path, plugin: &str, rx: &mpsc::Receiver<String>) -> Result<String> {
    let scripting = Proxy::new(conn, KWIN, "/Scripting", "org.kde.kwin.Scripting").context("KWin scripting proxy")?;
    let path = file.to_str().ok_or_else(|| anyhow!("the script path isn't text"))?;
    let script_id: i32 = scripting.call("loadScript", &(path, plugin)).context("KWin refused the script (is this KDE Plasma?)")?;
    if script_id < 0 {
        bail!("KWin couldn't load the script");
    }
    let unload = || {
        let _: Result<bool, _> = scripting.call("unloadScript", &(plugin,));
    };
    // Plasma 5.2x / 6 put loaded scripts under /Scripting/Script<id>; the
    // earliest versions had them at /<id>.
    let ran = [format!("/Scripting/Script{script_id}"), format!("/{script_id}")].iter().any(|p| {
        Proxy::new(conn, KWIN, p.clone(), "org.kde.kwin.Script").and_then(|s| s.call::<_, _, ()>("run", &())).is_ok()
    });
    if !ran {
        unload();
        bail!("KWin loaded the script but wouldn't run it");
    }
    let said = rx.recv_timeout(Duration::from_millis(2500));
    unload();
    said.map_err(|_| anyhow!("KWin didn't answer (is scripting turned off in System Settings?)"))
}
