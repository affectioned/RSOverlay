//! What RSOverlay syncs between a Steam Frame and a PC (see
//! [`crate::sync`]): the user's preferences. Whatever describes one
//! machine (windows, capture, audio devices, performance, paths, tracking
//! space placements) stays per device.
//!
//! Every field of [`Config`] is listed here, one side or the other; a test
//! fails when a new field is in neither list, so it cannot sync (or stay
//! behind) by accident.

use crate::config::Config;
use crate::sync::{Hub, Schema};

/// TCP port of the PC copy's listener (UDP discovery answers on the same
/// number). RSPlayspace uses 24318.
pub const PORT: u16 = 24317;

pub static SCHEMA: Schema = Schema {
    app: "RSOverlay",
    port: PORT,
    synced: &[
        // Theme / accent, language, wrist and dashboard toggles, clock and
        // battery preferences, Discord Rich Presence switch.
        "appearance",
        "night_light",
        "osc",
        // Laser / pointer, haptics, accessibility, wrist toolbar buttons and
        // compact set, keyboard look and typing sounds, grab feel.
        "vr",
        // Toast size / sounds, muted apps, per-app sounds.
        "notifications",
        "discord",
        "gamepad",
        // Mic mode, sounds, Discord mute key.
        "mic",
        // Keyboard toggles and saved keyboard set-ups.
        "vr_state.kb_pinned",
        "vr_state.kb_auto_repeat",
        "vr_state.kb_full",
        "vr_state.kb_minimal",
        "vr_state.kb_hide_numpad",
        "vr_state.kb_vrchat",
        "kb_favourites.list",
        // Virtual StreamDeck buttons.
        "macros",
    ],
    device: &[
        // Wallpaper files, and which batteries this machine lists.
        "appearance.wrist_background",
        "appearance.wrist_background_dim",
        "appearance.battery_hidden",
        // Sound pack folders, window input and capture, programs hidden from
        // the picker: this machine's windows and files.
        "vr.sound_pack",
        "vr.window_touch",
        "vr.block_game_input",
        "vr.hidden_apps",
        "vr.restore_session",
        "vr.perf_log",
        "vr.windows_follow_dashboard",
        "vr.size_keep",
        // Elevation, render cost and frame rate: this machine's hardware.
        "vr.run_as_admin",
        "vr.render_scale",
        "vr.background_fps",
        // Voice typing: model, compute, microphone, VRChat mute.
        "vr.voice_model",
        "vr.voice_mic",
        "vr.voice_mute_vrchat",
        "vr.voice_compute",
        // Desktop preview window, render and local notification server
        // (its token is a secret).
        "render",
        "notify",
        "preview",
        // Where the overlay sits, the wrist pose, the dashboard pose.
        "placement",
        "vr_state",
        "updates",
        "imports",
        "tutorial",
        // Headset brightness: this headset's SteamVR settings (and what
        // to give back), like the hardware it dims.
        "headset",
        // The sync switch itself is per device.
        "sync",
    ],
    atomic: &[
        "kb_favourites.list",
        "notifications.muted_apps",
        "notifications.app_sounds",
        "macros",
    ],
    // Left out of config.toml when empty.
    empty_lists: &["notifications.muted_apps"],
    empty_maps: &["notifications.app_sounds"],
};

pub type ConfigHub = Hub<Config>;

#[cfg(test)]
mod tests {
    use super::*;
    use toml::Value;

    /// A config with every optional field filled in.
    fn full() -> Config {
        let mut c = Config::default();
        c.vr_state.wrist_pose = Some([[1.0; 4]; 3]);
        c.vr_state.wrist_width = Some(0.3);
        c.vr_state.dash_pose = Some([[1.0; 4]; 3]);
        c.vr_state.dash_width = Some(0.9);
        c.vr_state.kb_width = Some(0.6);
        c.notify.token = Some("secret".into());
        c.notifications.muted_apps = vec!["x".into()];
        c.notifications
            .app_sounds
            .insert("Discord".into(), "ping.wav".into());
        c.appearance.battery_hidden = vec!["Tracker".into()];
        c.vr.hidden_apps = vec!["a.exe".into()];
        c
    }

    #[test]
    fn every_field_is_classified() {
        let all = SCHEMA.flatten(&Value::try_from(full()).unwrap());
        assert!(all.len() > 80, "{}", all.len());
        let missing: Vec<_> = all.keys().filter(|p| SCHEMA.classify(p).is_none()).collect();
        assert!(missing.is_empty(), "not in synced or device: {missing:?}");
    }

    #[test]
    fn device_specific_fields_never_sync() {
        let synced = SCHEMA.synced_fields(&Value::try_from(full()).unwrap());
        for bad in [
            "render", "notify", "preview", "placement", "updates", "imports", "tutorial", "sync",
            "vr_state.wrist_pose", "vr_state.dash_pose", "vr_state.dash_width", "vr_state.kb_width", "vr_state.dash_pinned",
            "appearance.wrist_background", "appearance.battery_hidden",
            "vr.run_as_admin", "vr.render_scale", "vr.background_fps", "vr.voice_model",
            "vr.voice_mic", "vr.voice_compute", "vr.sound_pack", "vr.hidden_apps",
            "vr.window_touch", "vr.restore_session", "vr.size_keep",
        ] {
            assert!(!SCHEMA.is_synced(bad), "{bad}");
            assert!(
                synced.keys().all(|p| p != bad && !p.starts_with(&format!("{bad}."))),
                "{bad}"
            );
        }
        for good in [
            "appearance.accent_hex", "appearance.discord_presence", "appearance.language",
            "vr.wrist_buttons", "vr.wrist_compact", "vr.pointer_size", "vr.ui_scale",
            "vr_state.kb_full", "kb_favourites.list", "notifications.app_sounds",
            "notifications.muted_apps", "mic.mode", "gamepad.enabled", "macros", "osc.battery_prefix",
        ] {
            assert!(synced.contains_key(good), "{good}");
        }
    }

    #[test]
    fn discord_presence_is_a_synced_preference() {
        assert!(SCHEMA.is_synced("appearance.discord_presence"));
    }

    #[test]
    fn a_synced_copy_keeps_its_own_machine_settings() {
        use crate::sync::{now_ms, Field, Role};
        let dir = std::env::temp_dir().join(format!("rso-sync-{}", std::process::id()));
        let hub = Hub::<Config>::new(&SCHEMA, &dir);
        let mut mine = Config::default();
        mine.vr.render_scale = 2.0;
        mine.vr.run_as_admin = true;
        mine.notify.token = Some("mine".into());
        mine.placement.offset_x = 0.9;
        hub.exchange(&mut mine);
        let f = |p: &str, v: Value| Field {
            path: p.into(),
            ts: now_ms(),
            value: v,
        };
        hub.merge_remote(
            vec![
                f("appearance.accent_hex", Value::String("#112233".into())),
                f("vr.render_scale", Value::Float(1.0)),
                f("vr.run_as_admin", Value::Boolean(false)),
                f("notify.token", Value::String("theirs".into())),
                f("placement.offset_x", Value::Float(0.0)),
            ],
            Role::Pc,
            now_ms(),
            true,
            false,
        )
        .unwrap();
        assert!(hub.exchange(&mut mine));
        assert_eq!(mine.appearance.accent_hex, "#112233");
        assert_eq!(mine.vr.render_scale, 2.0);
        assert!(mine.vr.run_as_admin);
        assert_eq!(mine.notify.token.as_deref(), Some("mine"));
        assert_eq!(mine.placement.offset_x, 0.9);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
