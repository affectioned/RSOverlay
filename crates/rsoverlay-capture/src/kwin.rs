//! The pure half of moving windows on KDE Plasma (Wayland): the small
//! KWin script that finds a window and moves / resizes it, and the reply
//! it sends back. `kde.rs` loads the script over D-Bus and listens.
//!
//! KWin's scripting API is the only way one app can move another's window
//! on KDE Wayland. A script can't return a value, so it phones its result
//! home through `callDBus` to a one-method service RSOverlay offers.

/// The D-Bus interface and path of RSOverlay's reply service.
pub const REPLY_IFACE: &str = "org.rsoverlay.KWinReply";
pub const REPLY_PATH: &str = "/reply";

/// What to do to the window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Op {
    /// Restore it (un-maximise, un-minimise, un-fullscreen) and give it
    /// this outer size, kept inside the monitor's work area.
    Resize { w: u32, h: u32 },
    /// Put it exactly here (outer rect), maximised afterwards if asked.
    Place { x: i32, y: i32, w: u32, h: u32, maximized: bool },
    /// Bring it to the front and focus it.
    Focus,
    /// Un-minimise it without focusing it.
    Restore,
    /// Only find it (report its place).
    Probe,
}

/// How to find the window among KWin's.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Target {
    /// KWin's window id (`internalId`), when known: exact.
    pub uuid: Option<String>,
    /// Outer size to look for when the id isn't known: it must be unique.
    pub size: Option<(u32, u32)>,
}

/// Where the window ended up, as the script reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reply {
    pub uuid: String,
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
}

/// A JavaScript string literal for `s`. JSON escaping, plus the two line
/// separators JSON allows but old JavaScript doesn't, and `</` so the text
/// can't end a script block.
pub fn js_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '/' => out.push_str("\\/"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// A window id in the form the script compares: lower case, no braces.
/// `None` unless it looks like a UUID (so nothing odd reaches the script).
pub fn normalize_uuid(s: &str) -> Option<String> {
    let t = s.trim().trim_start_matches('{').trim_end_matches('}').to_ascii_lowercase();
    let ok = t.len() == 36 && t.char_indices().all(|(i, c)| if matches!(i, 8 | 13 | 18 | 23) { c == '-' } else { c.is_ascii_hexdigit() });
    ok.then_some(t)
}

/// A D-Bus bus name for the reply service that is valid and unique to
/// this process.
pub fn reply_service_name(pid: u32, n: u32) -> String {
    format!("org.rsoverlay.KWinReply.p{pid}n{n}")
}

/// The script. `service` is the reply service's bus name.
pub fn script(op: &Op, target: &Target, service: &str) -> String {
    let uuid = target.uuid.as_deref().and_then(normalize_uuid).map_or("null".to_string(), |u| js_string(&u));
    let size = target.size.map_or("null".to_string(), |(w, h)| format!("[{w}, {h}]"));
    let mut s = String::new();
    s.push_str("(function () {\n");
    s.push_str(&format!("  var SERVICE = {};\n  var WANT_ID = {uuid};\n  var WANT_SIZE = {size};\n", js_string(service)));
    s.push_str(&format!(
        "  function say(msg) {{ callDBus(SERVICE, {}, {}, \"Done\", msg); }}\n",
        js_string(REPLY_PATH),
        js_string(REPLY_IFACE)
    ));
    s.push_str(PRELUDE);
    s.push_str(&match op {
        Op::Resize { w, h } => format!(
            "    if (hit.fullScreen) {{ hit.fullScreen = false; }}\n    hit.minimized = false;\n    hit.setMaximize(false, false);\n    var a = area(hit);\n    var g = geo(hit);\n    var w = Math.max(1, Math.min({w}, a.width)), h = Math.max(1, Math.min({h}, a.height));\n    var x = Math.min(Math.max(g.x, a.x), a.x + a.width - w);\n    var y = Math.min(Math.max(g.y, a.y), a.y + a.height - h);\n    setGeo(hit, x, y, w, h);\n"
        ),
        Op::Place { x, y, w, h, maximized } => format!(
            "    hit.minimized = false;\n    if (hit.fullScreen) {{ hit.fullScreen = false; }}\n    hit.setMaximize(false, false);\n    setGeo(hit, {x}, {y}, {w}, {h});\n    if ({maximized}) {{ hit.setMaximize(true, true); }}\n"
        ),
        Op::Focus => "    if (\"activeWindow\" in workspace) { workspace.activeWindow = hit; } else { workspace.activeClient = hit; }\n".to_string(),
        Op::Restore => "    hit.minimized = false;\n".to_string(),
        Op::Probe => String::new(),
    });
    s.push_str(EPILOGUE);
    s
}

const PRELUDE: &str = r#"  function idOf(w) { return String(w.internalId).replace(/[{}]/g, "").toLowerCase(); }
  function geo(w) { return w.frameGeometry !== undefined ? w.frameGeometry : w.geometry; }
  function setGeo(w, x, y, ww, hh) {
    var r = { x: x, y: y, width: ww, height: hh };
    if (w.frameGeometry !== undefined) { w.frameGeometry = r; } else { w.geometry = r; }
  }
  function area(w) {
    var opt = (typeof KWin !== "undefined" && KWin.MaximizeArea !== undefined) ? KWin.MaximizeArea : 2;
    return workspace.clientArea(opt, w);
  }
  try {
    var all = (typeof workspace.windowList === "function") ? workspace.windowList() : workspace.clientList();
    var hit = null, same = [];
    for (var i = 0; i < all.length; i++) {
      var w = all[i];
      if (WANT_ID !== null && idOf(w) === WANT_ID) { hit = w; break; }
      if (WANT_SIZE !== null && w.normalWindow) {
        var g0 = geo(w);
        if (g0.width === WANT_SIZE[0] && g0.height === WANT_SIZE[1]) { same.push(w); }
      }
    }
    if (hit === null && same.length === 1) { hit = same[0]; }
    if (hit === null) {
      say(same.length > 1 ? "err:" + same.length + " windows have this size, so which one is shared can't be told" : "err:KWin has no window that matches the shared one");
      return;
    }
"#;

const EPILOGUE: &str = r#"    var g = geo(hit);
    say("ok:" + idOf(hit) + ":" + g.x + ":" + g.y + ":" + g.width + ":" + g.height);
  } catch (e) {
    say("err:" + e);
  }
})();
"#;

/// What the script said: `ok:<uuid>:<x>:<y>:<w>:<h>` or `err:<why>`.
pub fn parse_reply(s: &str) -> Result<Reply, String> {
    if let Some(why) = s.strip_prefix("err:") {
        return Err(why.trim().to_string());
    }
    let body = s.strip_prefix("ok:").ok_or_else(|| format!("KWin's answer made no sense: {s:?}"))?;
    let parts: Vec<&str> = body.split(':').collect();
    let [uuid, x, y, w, h] = parts.as_slice() else { return Err(format!("KWin's answer made no sense: {s:?}")) };
    let num = |t: &str| t.trim().parse::<f64>().map(|v| v.round() as i64).map_err(|_| format!("KWin's answer made no sense: {s:?}"));
    Ok(Reply { uuid: uuid.to_string(), x: num(x)? as i32, y: num(y)? as i32, w: num(w)?.max(0) as u32, h: num(h)?.max(0) as u32 })
}

#[cfg(test)]
mod tests {
    use super::*;

    const UUID: &str = "0f8fad5b-d9cb-469f-a165-70867728950e";

    #[test]
    fn strings_are_escaped_for_javascript() {
        assert_eq!(js_string("plain"), "\"plain\"");
        assert_eq!(js_string("a\"b\\c\n"), "\"a\\\"b\\\\c\\n\"");
        assert_eq!(js_string("</script>"), "\"<\\/script>\"");
        assert_eq!(js_string("x\u{2028}y\u{1}"), "\"x\\u2028y\\u0001\"");
        // A string that tries to close the literal and run code stays a string.
        let evil = js_string("\"); evil(); (\"");
        assert!(evil.starts_with("\"\\\"); evil(); (\\\"") && evil.ends_with('"'));
    }

    #[test]
    fn only_uuids_get_through() {
        assert_eq!(normalize_uuid(&format!("{{{}}}", UUID.to_uppercase())).as_deref(), Some(UUID));
        assert_eq!(normalize_uuid(UUID).as_deref(), Some(UUID));
        assert_eq!(normalize_uuid("\"; evil(); \""), None);
        assert_eq!(normalize_uuid("0f8fad5b-d9cb-469f-a165-70867728950"), None);
        assert_eq!(normalize_uuid("0f8fad5bd-9cb-469f-a165-70867728950e"), None);
    }

    #[test]
    fn a_resize_script_names_its_target_and_size() {
        let t = Target { uuid: Some(UUID.into()), size: Some((800, 600)) };
        let s = script(&Op::Resize { w: 1920, h: 1080 }, &t, "org.rsoverlay.KWinReply.p1n2");
        assert!(s.contains(&format!("var WANT_ID = \"{UUID}\";")));
        assert!(s.contains("var WANT_SIZE = [800, 600];"));
        assert!(s.contains("Math.min(1920, a.width)") && s.contains("Math.min(1080, a.height)"));
        assert!(s.contains("callDBus(SERVICE, \"\\/reply\""));
        assert!(s.contains("setMaximize(false, false)"));
        assert!(!s.contains("evil"));
    }

    #[test]
    fn an_unknown_target_is_null_and_a_bad_uuid_is_dropped() {
        let s = script(&Op::Focus, &Target::default(), "svc");
        assert!(s.contains("var WANT_ID = null;") && s.contains("var WANT_SIZE = null;"));
        let bad = Target { uuid: Some("\"; evil(); \"".into()), size: None };
        let s = script(&Op::Probe, &bad, "svc");
        assert!(s.contains("var WANT_ID = null;") && !s.contains("evil"));
    }

    #[test]
    fn place_and_restore_scripts() {
        let s = script(&Op::Place { x: -10, y: 20, w: 640, h: 480, maximized: true }, &Target::default(), "svc");
        assert!(s.contains("setGeo(hit, -10, 20, 640, 480);") && s.contains("if (true) { hit.setMaximize(true, true); }"));
        let s = script(&Op::Place { x: 0, y: 0, w: 1, h: 1, maximized: false }, &Target::default(), "svc");
        assert!(s.contains("if (false)"));
        assert!(script(&Op::Restore, &Target::default(), "svc").contains("hit.minimized = false;"));
        assert!(script(&Op::Focus, &Target::default(), "svc").contains("workspace.activeWindow = hit"));
    }

    #[test]
    fn replies_parse() {
        let r = parse_reply(&format!("ok:{UUID}:10:-20:800.4:600")).unwrap();
        assert_eq!((r.uuid.as_str(), r.x, r.y, r.w, r.h), (UUID, 10, -20, 800, 600));
        assert_eq!(parse_reply("err: nothing here ").unwrap_err(), "nothing here");
        assert!(parse_reply("ok:1:2").is_err());
        assert!(parse_reply("ok:a:b:c:d:e").is_err());
        assert!(parse_reply("hello").is_err());
    }

    #[test]
    fn the_reply_service_name_is_a_valid_bus_name() {
        let n = reply_service_name(4242, 3);
        assert_eq!(n, "org.rsoverlay.KWinReply.p4242n3");
        assert!(n.split('.').all(|part| !part.is_empty() && !part.starts_with(|c: char| c.is_ascii_digit())));
    }
}
