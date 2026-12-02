//! Linux desktop notifications, shown as toasts in VR.
//!
//! Desktop apps send notifications by calling `Notify` on
//! `org.freedesktop.Notifications` on the session bus. RSOverlay asks
//! the bus daemon to make a second connection a *monitor* (the same
//! mechanism `dbus-monitor` uses), which sees those calls without
//! taking the notification service over: the desktop keeps showing
//! them as usual. Nothing is sent back and nothing is stored.
//!
//! What a notification becomes (the text cleaned of markup, urgency to
//! a type, the expiry to a timeout) is in [`from_notify`] and tested
//! everywhere; the bus plumbing is Linux only, and only runs once
//! [`set_relay`] turned the setting on.

use crate::Notification;

/// Longest and shortest a relayed toast stays up, seconds.
const MIN_TIMEOUT: f32 = 2.5;
const MAX_TIMEOUT: f32 = 10.0;
/// Used when the app says "server decides" (`expire_timeout` -1) or never.
const DEFAULT_TIMEOUT: f32 = 4.0;
/// Cap on what one toast carries; a toast is a glance, not a document.
const MAX_BODY_CHARS: usize = 400;

/// Remove the markup the notification spec allows (`<b>`, `<i>`, `<u>`,
/// `<a href>`, `<img>`) and decode the five XML entities. Anything that
/// looks like a tag goes; a lone `<` that isn't one stays.
pub fn strip_markup(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('<') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        let looks_like_tag = after.chars().next().is_some_and(|c| c.is_ascii_alphabetic() || c == '/');
        match after.find('>') {
            Some(end) if looks_like_tag => rest = &after[end + 1..],
            _ => {
                out.push('<');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    // `&amp;` last so `&amp;lt;` stays `&lt;`.
    out.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&")
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut t: String = s.chars().take(max.saturating_sub(1)).collect();
    t.push('…');
    t
}

/// One `Notify` call as a toast. `urgency` is the `urgency` hint
/// (0 low, 1 normal, 2 critical); `expire_ms` the call's expire timeout
/// (-1: the server decides, 0: never). `None` when there is nothing to
/// show.
pub fn from_notify(app_name: &str, summary: &str, body: &str, urgency: Option<u8>, expire_ms: i32) -> Option<Notification> {
    let title = strip_markup(summary).trim().to_string();
    let content = truncate(strip_markup(body).trim(), MAX_BODY_CHARS);
    if title.is_empty() && content.is_empty() {
        return None;
    }
    let app = app_name.trim();
    // Our own toasts, should an app ever route them through the desktop.
    if app.eq_ignore_ascii_case("RSOverlay") {
        return None;
    }
    let timeout = if expire_ms > 0 { (expire_ms as f32 / 1000.0).clamp(MIN_TIMEOUT, MAX_TIMEOUT) } else { DEFAULT_TIMEOUT };
    Some(Notification {
        // 1 notification, 2 warning: a critical desktop notification is
        // the closest to a warning.
        message_type: if urgency == Some(2) { 2 } else { 1 },
        timeout,
        title: if title.is_empty() { app.to_string() } else { title },
        content,
        source_app: if app.is_empty() { "Desktop".into() } else { app.to_string() },
        ..Default::default()
    })
}

#[cfg(target_os = "linux")]
pub use linux::{relay_on, set_relay, start};

#[cfg(not(target_os = "linux"))]
pub fn set_relay(_on: bool) {}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;
    use tokio::sync::mpsc::UnboundedSender;
    use zbus::blocking::{Connection, MessageIterator};
    use zbus::message::Type;
    use zbus::zvariant::OwnedValue;

    static RELAY: AtomicBool = AtomicBool::new(false);

    /// Turn the relay on or off (the Settings toggle). Off, calls seen on
    /// the bus are dropped unread.
    pub fn set_relay(on: bool) {
        RELAY.store(on, Ordering::Relaxed);
    }

    pub fn relay_on() -> bool {
        RELAY.load(Ordering::Relaxed)
    }

    const RULE: &str = "type='method_call',interface='org.freedesktop.Notifications',member='Notify'";

    type NotifyArgs = (String, u32, String, String, String, Vec<String>, HashMap<String, OwnedValue>, i32);

    /// Watch the session bus on a background thread. Connects only after
    /// the relay was first turned on, so nobody who never enables it has
    /// a monitor on their bus.
    pub fn start(tx: UnboundedSender<Notification>) {
        let _ = std::thread::Builder::new().name("rso-desktop-notify".into()).spawn(move || loop {
            if !relay_on() {
                std::thread::sleep(Duration::from_secs(1));
                continue;
            }
            match watch(&tx) {
                Ok(()) => return, // the receiver is gone: the app is closing
                Err(e) => {
                    tracing::info!("desktop notifications: {e:#}; trying again in a minute");
                    std::thread::sleep(Duration::from_secs(60));
                }
            }
        });
    }

    fn watch(tx: &UnboundedSender<Notification>) -> anyhow::Result<()> {
        let conn = Connection::session()?;
        conn.call_method(
            Some("org.freedesktop.DBus"),
            "/org/freedesktop/DBus",
            Some("org.freedesktop.DBus.Monitoring"),
            "BecomeMonitor",
            &(vec![RULE], 0u32),
        )?;
        tracing::info!("desktop notifications: watching the session bus");
        for msg in MessageIterator::from(conn) {
            let Ok(msg) = msg else { continue };
            let header = msg.header();
            if header.message_type() != Type::MethodCall || header.member().map(|m| m.as_str()) != Some("Notify") || !relay_on() {
                continue;
            }
            let Ok((app, _replaces, _icon, summary, body, _actions, hints, expire)) = msg.body().deserialize::<NotifyArgs>() else { continue };
            let urgency = hints.get("urgency").and_then(|v| u8::try_from(v).ok());
            if let Some(n) = from_notify(&app, &summary, &body, urgency, expire) {
                if tx.send(n).is_err() {
                    return Ok(());
                }
            }
        }
        anyhow::bail!("the bus closed the monitor connection")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markup_goes_and_entities_decode() {
        assert_eq!(strip_markup("<b>Hi</b> <a href=\"x\">there</a> &amp; &lt;you&gt;"), "Hi there & <you>");
        assert_eq!(strip_markup("1 < 2 and 3 > 2"), "1 < 2 and 3 > 2");
        assert_eq!(strip_markup("a &amp;lt; b"), "a &lt; b");
        assert_eq!(strip_markup("<img src=\"a.png\"/>text"), "text");
    }

    #[test]
    fn a_normal_notification_becomes_a_toast() {
        let n = from_notify("Discord", "Alice", "<b>hey</b> are you on?", Some(1), 5000).unwrap();
        assert_eq!((n.title.as_str(), n.content.as_str(), n.source_app.as_str()), ("Alice", "hey are you on?", "Discord"));
        assert_eq!(n.message_type, 1);
        assert_eq!(n.timeout, 5.0);
    }

    #[test]
    fn urgency_expiry_and_empties() {
        assert_eq!(from_notify("a", "s", "", Some(2), -1).unwrap().message_type, 2);
        assert_eq!(from_notify("a", "s", "", None, -1).unwrap().timeout, DEFAULT_TIMEOUT);
        assert_eq!(from_notify("a", "s", "", None, 0).unwrap().timeout, DEFAULT_TIMEOUT);
        assert_eq!(from_notify("a", "s", "", None, 100).unwrap().timeout, MIN_TIMEOUT);
        assert_eq!(from_notify("a", "s", "", None, 60_000).unwrap().timeout, MAX_TIMEOUT);
        assert!(from_notify("a", " ", "<b></b>", None, -1).is_none());
        assert!(from_notify("RSOverlay", "x", "y", None, -1).is_none());
    }

    #[test]
    fn a_missing_title_falls_back_to_the_app_and_long_text_is_cut() {
        let n = from_notify("Thunderbird", "", &"x".repeat(1000), None, -1).unwrap();
        assert_eq!(n.title, "Thunderbird");
        assert_eq!(n.content.chars().count(), MAX_BODY_CHARS);
        assert!(n.content.ends_with('…'));
        assert_eq!(from_notify("", "hi", "", None, -1).unwrap().source_app, "Desktop");
    }
}
