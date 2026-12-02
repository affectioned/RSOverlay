//! What this platform can't do (yet). Phase 1 of the Linux port runs the
//! whole UI, but desktop / window capture, the audio mixer and mic mute,
//! voice typing and input injection are Windows-only; their pages say so
//! instead of showing controls that can't work.

use crate::theme;

/// Desktop / window capture (Windows Graphics Capture, D3D11 shared
/// textures) is built.
pub const CAPTURE: bool = cfg!(windows);
/// The audio mixer, device switching and mic mute (WASAPI) are built.
pub const AUDIO: bool = cfg!(windows);
/// Voice typing (whisper.cpp + a Windows microphone) is built.
pub const VOICE_TYPING: bool = cfg!(windows);
/// "Run as administrator" means something here (UAC).
pub const ELEVATION: bool = cfg!(windows);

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_message_names_the_feature_and_the_platform() {
        assert_eq!(not_available_text("Desktop and window capture"), "Desktop and window capture isn't available on Linux yet.");
    }
}
