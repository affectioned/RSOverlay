//! What this platform can't do (yet). The Linux port runs the whole UI;
//! capture (desktop portal + PipeWire), voice typing (parec + whisper.cpp),
//! the audio mixer, mic mute, Now playing and keyboard typing have Linux
//! backends. What a given Linux session lacks (no desktop portal on the
//! Steam Frame) is said on the page instead of showing controls that
//! can't work.

use crate::theme;

/// Desktop / window capture is built: Windows Graphics Capture + D3D11
/// shared textures, or the desktop portal + PipeWire on Linux (which
/// still needs a desktop session at run time, see
/// [`capture_unavailable_card`]).
pub const CAPTURE: bool = cfg!(any(windows, target_os = "linux"));
/// Voice typing (whisper.cpp + the microphone: WASAPI, or `parec` on Linux).
/// A Linux build without the `whisper` feature says so when it is used.
pub const VOICE_TYPING: bool = cfg!(any(windows, target_os = "linux"));
/// "Run as administrator" means something here (UAC).
pub const ELEVATION: bool = cfg!(windows);

/// The audio mixer, device switching and mic mute work: WASAPI on
/// Windows, `pactl` (PulseAudio / PipeWire) on Linux when it is installed.
pub fn audio() -> bool {
    rsoverlay_audio::available()
}

/// What to say when [`audio`] is false.
pub fn audio_missing_text(what: &str) -> String {
    if cfg!(windows) {
        not_available_text(what)
    } else {
        format!("{what} needs the pactl tool (PulseAudio or PipeWire's pipewire-pulse), which wasn't found.")
    }
}

/// "<what> isn't available on Linux yet", for a feature the platform lacks.
pub fn not_available_text(what: &str) -> String {
    format!("{what} isn't available on Linux yet.")
}

/// A card saying a feature is Windows-only for now.
pub fn not_available_card(ui: &mut egui::Ui, title: &str, what: &str, accent: egui::Color32) {
    theme::card().show(ui, |ui| {
        ui.set_width(ui.available_width());
        crate::views::card_header(ui, crate::icons::SETTINGS, title, accent);
        ui.add_space(6.0);
        ui.label(theme::body_muted(&not_available_text(what)));
        ui.label(theme::body_muted("Windows only for now."));
    });
}

/// Linux, no desktop portal (the Steam Frame's own session, a bare
/// console): say why the Desktop page is empty.
pub fn capture_unavailable_card(ui: &mut egui::Ui, accent: egui::Color32) {
    theme::card().show(ui, |ui| {
        ui.set_width(ui.available_width());
        crate::views::card_header(ui, crate::icons::SETTINGS, "Desktop", accent);
        ui.add_space(6.0);
        ui.label(theme::body_muted(CAPTURE_UNAVAILABLE));
    });
}

/// Why capture is off on a Linux session without the portal.
pub const CAPTURE_UNAVAILABLE: &str =
    "Desktop and window capture isn't available here. It needs a desktop session with the XDG desktop portal (GNOME, KDE, ...) and PipeWire, or an X11 session; the Steam Frame headset itself has no desktop to share.";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_audio_names_the_tool_off_windows() {
        let t = audio_missing_text("The volume mixer");
        assert!(t.starts_with("The volume mixer"));
        assert_eq!(t.contains("pactl"), !cfg!(windows));
    }

    #[test]
    fn the_message_names_the_feature_and_the_platform() {
        assert_eq!(not_available_text("Desktop and window capture"), "Desktop and window capture isn't available on Linux yet.");
    }
}
