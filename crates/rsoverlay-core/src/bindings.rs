//! "Reset all bindings": the pure parts.
//!
//! Three places hold a binding: RSOverlay's own config (gamepad chords,
//! the mic binding's mode and Discord key), the files under
//! `<config dir>/steamvr` (bindings imported from XSOverlay replace the
//! shipped defaults), and SteamVR's `steamvr.vrsettings`, which remembers
//! the binding a user picked or edited per app key.

use crate::config::{Config, GamepadCfg, MicCfg};

/// Put the binding-ish config fields back to their defaults. Everything
/// else (gamepad on/off, mic sounds, macros, layouts, ...) is left alone.
pub fn reset_config_bindings(cfg: &mut Config) {
    let g = GamepadCfg::default();
    cfg.gamepad.dashboard = g.dashboard;
    cfg.gamepad.recenter = g.recenter;
    cfg.gamepad.keyboard = g.keyboard;
    let m = MicCfg::default();
    cfg.mic.mode = m.mode;
    cfg.mic.discord_mute = m.discord_mute;
    cfg.mic.discord_keys = m.discord_keys;
}

/// Forget what SteamVR remembers about this app's bindings (its chosen /
/// edited binding URLs: `<controller>_<ver>_CurrentURL_steamvrinput`,
/// `..._AutosaveURL_...`, `..._PreviousURL_...`) by removing the app's
/// whole settings section through `remove_section`. Only ever that one
/// section: an empty key or SteamVR's own `steamvr` section is refused.
/// Returns whether SteamVR accepted the call.
pub fn forget_steamvr_selection(app_key: &str, mut remove_section: impl FnMut(&str) -> bool) -> bool {
    if app_key.trim().is_empty() || app_key.eq_ignore_ascii_case("steamvr") {
        return false;
    }
    remove_section(app_key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_reset_touches_only_binding_fields() {
        let mut cfg = Config { gamepad: GamepadCfg { enabled: true, dashboard: 1, recenter: 2, keyboard: 0 }, ..Default::default() };
        cfg.mic.mode = crate::config::MicMode::HoldToTalk;
        cfg.mic.discord_mute = true;
        cfg.mic.discord_keys = "ctrl+shift+f13".into();
        cfg.mic.sounds = false;
        cfg.mic.voice_unmute = false;
        cfg.appearance.accent_hex = "#00ff00".into();
        cfg.macros.0.clear();
        let mut expect = cfg.clone();
        reset_config_bindings(&mut cfg);
        let d = Config::default();
        assert_eq!((cfg.gamepad.dashboard, cfg.gamepad.recenter, cfg.gamepad.keyboard), (d.gamepad.dashboard, d.gamepad.recenter, d.gamepad.keyboard));
        assert_eq!((cfg.mic.mode, cfg.mic.discord_mute, cfg.mic.discord_keys.as_str()), (d.mic.mode, d.mic.discord_mute, ""));
        // Not bindings: kept.
        expect.gamepad.dashboard = d.gamepad.dashboard;
        expect.gamepad.recenter = d.gamepad.recenter;
        expect.gamepad.keyboard = d.gamepad.keyboard;
        expect.mic.mode = d.mic.mode;
        expect.mic.discord_mute = d.mic.discord_mute;
        expect.mic.discord_keys = String::new();
        assert_eq!(cfg, expect);
        assert!(cfg.gamepad.enabled && !cfg.mic.sounds && !cfg.mic.voice_unmute && cfg.macros.0.is_empty());
    }

    #[test]
    fn steamvr_selection_clears_exactly_the_app_section() {
        let mut seen = Vec::new();
        assert!(forget_steamvr_selection("rsoverlay.overlay", |s| {
            seen.push(s.to_string());
            true
        }));
        assert_eq!(seen, ["rsoverlay.overlay"]);
        // SteamVR refusing is reported.
        assert!(!forget_steamvr_selection("rsoverlay.overlay", |_| false));
        // Never SteamVR's own settings or an empty name.
        let mut called = false;
        for bad in ["", "  ", "steamvr", "STEAMVR"] {
            assert!(!forget_steamvr_selection(bad, |_| {
                called = true;
                true
            }));
        }
        assert!(!called);
    }

    #[test]
    fn imported_folder_is_removed_and_nothing_else() {
        let dir = std::env::temp_dir().join(format!("rso-bindreset-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let imported = crate::xso_import::imported_dir(&dir);
        std::fs::create_dir_all(&imported).unwrap();
        std::fs::write(imported.join("bindings_knuckles.json"), "{}").unwrap();
        std::fs::write(dir.join("actions.json"), "{}").unwrap();
        crate::xso_import::forget_imported_bindings(&dir);
        assert!(!imported.exists());
        assert!(dir.join("actions.json").exists());
        // Nothing imported: still fine.
        crate::xso_import::forget_imported_bindings(&dir);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
