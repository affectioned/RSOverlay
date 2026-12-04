//! Volume mixer card — master + per-app sliders with mute toggles.

use crate::icons::{self, icon};
use crate::theme;
use rsoverlay_audio::devices::{AudioDevices, Device, Flow};
use rsoverlay_audio::{Level, Mixer};

/// How often the device lists are re-read while the card is on screen.
const DEVICE_REFRESH_S: f64 = 1.5;
/// How long the result of a switch stays on the card.
const MESSAGE_S: f64 = 6.0;

/// Lazily owns the mixer and device workers: no COM thread exists until
/// the card is first shown.
#[derive(Default)]
pub struct VolumeCard {
    mixer: Option<Mixer>,
    devices: Option<AudioDevices>,
    refreshed_at: f64,
    /// Outcome of the last device switch, and when it arrived.
    message: Option<(String, f64)>,
    /// Screenshots: keep this device list open.
    demo_open: Option<Flow>,
}

impl VolumeCard {
    /// Screenshots / previews: made-up apps and devices (nobody's real
    /// audio setup), and `open` kept dropped down.
    pub fn set_demo(&mut self, open: Option<Flow>) {
        use rsoverlay_audio::devices::{arrange, DeviceLists};
        use rsoverlay_audio::{AppSession, Snapshot};
        let app = |pid, name: &str, volume| AppSession { pid, name: name.into(), level: Level { volume, muted: false } };
        self.mixer = Some(Mixer::fixed(Snapshot {
            master: Some(Level { volume: 0.62, muted: false }),
            apps: vec![app(1, "Spotify", 0.8), app(2, "VRChat", 0.55), app(3, "Discord", 0.7)],
        }));
        let dev = |id: &str, name: &str| Device { id: id.into(), name: name.into(), default: false, communications: false };
        self.devices = Some(AudioDevices::fixed(DeviceLists {
            outputs: arrange(vec![dev("o1", "Speakers (Realtek Audio)"), dev("o2", "Headset (Valve Index HMD)"), dev("o3", "Monitor (HDMI)")], Some("o2"), Some("o2")),
            inputs: arrange(vec![dev("i1", "Microphone (USB Microphone)"), dev("i2", "Headset Mic (Valve Index HMD)"), dev("i3", "Line In (Realtek Audio)")], Some("i2"), Some("i2")),
        }));
        self.demo_open = open;
    }

    /// The mixer (started on first use).
    pub fn mixer(&mut self) -> &Mixer {
        self.mixer.get_or_insert_with(Mixer::spawn)
    }

    pub fn show(&mut self, ui: &mut egui::Ui, accent: egui::Color32) {
        let Self { mixer, devices, refreshed_at, message, demo_open } = self;
        let mixer = mixer.get_or_insert_with(Mixer::spawn);
        let snap = mixer.snapshot();
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.add(icon(icons::SPEAKER, 18.0, crate::theme::fg_muted()));
                ui.add_space(6.0);
                ui.label(theme::card_title("Volume"));
                crate::widgets::popout_button(ui, "Volume", accent);
            });
            ui.add_space(6.0);
            let Some(master) = snap.master else {
                let msg = if crate::platform::audio() { "no audio output device".to_string() } else { crate::platform::audio_missing_text("The volume mixer") };
                ui.label(theme::body_muted(&msg));
                return;
            };
            if let Some(l) = row(ui, "Master", master, true) {
                apply(l, master, |v| mixer.set_master_volume(v), |m| mixer.set_master_mute(m));
            }
            let devices = devices.get_or_insert_with(AudioDevices::spawn);
            devices_ui(ui, devices, refreshed_at, message, *demo_open);
            if snap.apps.is_empty() {
                return;
            }
            ui.add_space(4.0);
            egui::ScrollArea::vertical()
                .id_source("volume-apps")
                .max_height(180.0)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    for app in &snap.apps {
                        ui.push_id(app.pid, |ui| {
                            if let Some(l) = row(ui, &app.name, app.level, false) {
                                let pid = app.pid;
                                apply(l, app.level, |v| mixer.set_app_volume(pid, v), |m| mixer.set_app_mute(pid, m));
                            }
                        });
                    }
                });
        });
    }
}

/// Send only what changed — a mute click must not also re-send volume.
fn apply(new: Level, old: Level, vol: impl FnOnce(f32), mute: impl FnOnce(bool)) {
    if new.muted != old.muted {
        mute(new.muted);
    }
    if (new.volume - old.volume).abs() > f32::EPSILON {
        vol(new.volume);
    }
}

/// One mixer row. Returns the edited level when the user touched it.
fn row(ui: &mut egui::Ui, name: &str, level: Level, strong: bool) -> Option<Level> {
    let mut l = level;
    let mut changed = false;
    ui.horizontal(|ui| {
        let glyph = if l.muted { crate::icons::MUTE } else { crate::icons::SPEAKER };
        let color = if l.muted { theme::DANGER } else { theme::fg_muted() };
        if ui
            .add(egui::Button::image(crate::icons::icon(glyph, 14.0, color)).min_size(egui::vec2(26.0, 22.0)))
            .on_hover_text(if l.muted { "Unmute" } else { "Mute" })
            .clicked()
        {
            l.muted = !l.muted;
            changed = true;
        }
        let text = egui::RichText::new(name).color(if strong { theme::fg_primary() } else { theme::fg_muted() });
        // Fixed-width, left-aligned name column so sliders line up.
        ui.allocate_ui_with_layout(
            egui::vec2(92.0, 20.0),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                ui.set_width(92.0);
                ui.add(egui::Label::new(text).truncate(true));
            },
        );
        // Right-aligned % readout; the slider takes whatever is left.
        const VALUE_W: f32 = 34.0;
        ui.spacing_mut().slider_width = (ui.available_width() - VALUE_W - ui.spacing().item_spacing.x).max(40.0);
        let mut pct = l.volume * 100.0;
        let resp = ui.add(egui::Slider::new(&mut pct, 0.0..=100.0).show_value(false).trailing_fill(true));
        ui.add_sized(
            egui::vec2(VALUE_W, 18.0),
            egui::Label::new(
                egui::RichText::new(format!("{:.0}", pct)).monospace().size(theme::SIZE_CAPTION + 1.0).color(theme::fg_muted()),
            ),
        );
        if resp.changed() {
            l.volume = pct / 100.0;
            changed = true;
        }
    });
    changed.then_some(l)
}

/// Output and input pickers: the Windows default devices, switchable
/// without taking the headset off. The lists are re-read every
/// [`DEVICE_REFRESH_S`] while this is on screen (and nothing runs while it
/// isn't).
fn devices_ui(ui: &mut egui::Ui, devices: &AudioDevices, refreshed_at: &mut f64, message: &mut Option<(String, f64)>, demo_open: Option<Flow>) {
    let now = ui.input(|i| i.time);
    if now - *refreshed_at > DEVICE_REFRESH_S {
        *refreshed_at = now;
        devices.refresh();
    }
    ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64(DEVICE_REFRESH_S));
    if let Some(m) = devices.take_message() {
        *message = Some((m, now));
    }
    let lists = devices.lists();
    ui.add_space(4.0);
    if !devices.loaded() {
        ui.label(theme::body_muted("Loading audio devices"));
        return;
    }
    for (flow, glyph, tip) in [
        (Flow::Output, icons::SPEAKER, "Where sound plays. Sets the Windows default (Default, Multimedia and Communications) so every app follows. SteamVR may switch it back to your usual device when it closes."),
        (Flow::Input, icons::MIC, "The microphone apps listen to. Sets the Windows default (Default, Multimedia and Communications) so every app follows."),
    ] {
        let list = lists.of(flow);
        ui.horizontal(|ui| {
            // Same label width on both rows so the pickers line up.
            ui.allocate_ui_with_layout(egui::vec2(72.0, 20.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                ui.add(icon(glyph, 14.0, theme::fg_muted()));
                ui.label(theme::body_muted(flow.label())).on_hover_text(tip);
            });
            let current = lists.current(flow).map_or("None".to_string(), |d| d.name.clone());
            if demo_open == Some(flow) {
                let popup = ui.make_persistent_id(egui::Id::new(("audio-device", flow as u8))).with("popup");
                ui.memory_mut(|m| m.open_popup(popup));
            }
            // egui's ComboBox grows to fit its text instead of cutting it,
            // so a long name ("Voicemeeter VAIO3 Input (VB-Audio
            // Voicemeeter VAIO)") pushed the card under the next one
            // (tester). Shorten it to the room there is.
            let width = (ui.available_width() - 12.0).max(120.0);
            let shown = fit_text(ui, &current, width - 28.0);
            egui::ComboBox::from_id_source(("audio-device", flow as u8))
                .width(width)
                .selected_text(egui::RichText::new(shown).color(theme::fg_primary()))
                .show_ui(ui, |ui| {
                    ui.set_min_width(280.0);
                    if list.is_empty() {
                        ui.label(theme::body_muted("No devices found"));
                    }
                    for d in list {
                        if ui.selectable_label(d.default, device_label(d)).on_hover_text(&d.name).clicked() && !d.default {
                            devices.set_default(flow, &d.id);
                        }
                    }
                })
                .response
                .on_hover_text(&current);
        });
    }
    if let Some((text, at)) = message.clone() {
        if now - at < MESSAGE_S {
            let color = if text.starts_with("Couldn't") { theme::DANGER } else { theme::fg_muted() };
            ui.label(egui::RichText::new(text).size(theme::SIZE_CAPTION).color(color));
        } else {
            *message = None;
        }
    }
}

/// `text` cut with "…" to fit `width` points in the button font.
fn fit_text(ui: &egui::Ui, text: &str, width: f32) -> String {
    let font = egui::TextStyle::Button.resolve(ui.style());
    let w = |t: &str| ui.fonts(|f| f.layout_no_wrap(t.to_owned(), font.clone(), egui::Color32::WHITE).size().x);
    if w(text) <= width {
        return text.to_owned();
    }
    let mut chars: Vec<char> = text.chars().collect();
    while !chars.is_empty() {
        chars.pop();
        let t: String = chars.iter().collect::<String>().trim_end().to_owned() + "…";
        if w(&t) <= width {
            return t;
        }
    }
    "…".to_owned()
}

/// "Speakers (Realtek)  ·  current" in the list.
fn device_label(d: &Device) -> String {
    match (d.default, d.communications) {
        (true, _) => format!("{}  ·  current", d.name),
        (false, true) => format!("{}  ·  calls", d.name),
        _ => d.name.clone(),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn long_device_names_are_cut_to_fit() {
        let ctx = egui::Context::default();
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                let long = "Voicemeeter VAIO3 Input (VB-Audio Voicemeeter VAIO)";
                let font = egui::TextStyle::Button.resolve(ui.style());
                let w = |t: &str| ui.fonts(|f| f.layout_no_wrap(t.to_owned(), font.clone(), egui::Color32::WHITE).size().x);
                let cut = super::fit_text(ui, long, 150.0);
                assert!(cut.ends_with('…') && w(&cut) <= 150.0, "{cut}");
                assert_eq!(super::fit_text(ui, "Speakers", 150.0), "Speakers");
            });
        });
    }
}
