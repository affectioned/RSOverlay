//! Layouts page: 8 save slots for the whole VR arrangement (XSO-style).
//! Tap a filled slot to load it; save the current arrangement into any
//! slot; star one to load it automatically when VR starts.

use crate::theme;
use crate::window_panel::pill;
use rsoverlay_core::layouts::{Layouts, SLOTS};

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum LayoutAction {
    Load(usize),
    Save(usize),
    Clear(usize),
    ToggleFavorite(usize),
    /// The built-in DJ layout: rekordbox or Serato, wide at deck height.
    Dj,
}

/// Caption of the built-in DJ card (search jumps to it).
pub const DJ_CAPTION: &str = "DJ layout";

/// The built-in layouts above the save slots. `note`: what the last
/// try said (e.g. "Start rekordbox or Serato first").
fn builtin_dj(ui: &mut egui::Ui, vr: bool, note: Option<&str>, accent: egui::Color32) -> Option<LayoutAction> {
    let mut out = None;
    theme::card().show(ui, |ui| {
        ui.set_width(ui.available_width() - 2.0 * theme::PAD_CARD_H - 2.0);
        ui.horizontal(|ui| {
            ui.label(theme::card_title(DJ_CAPTION));
            crate::widgets::popout_button(ui, DJ_CAPTION, accent);
        });
        ui.label(theme::body_muted(
            "rekordbox or Serato DJ, large and tilted at deck height in front of you, with its second window (the browser) beside it. Crop it to the waveforms from a window's toolbar, then save the result into a slot.",
        ));
        ui.horizontal(|ui| {
            if vr && pill(ui, "Place my DJ software", false, accent).on_hover_text("Finds the running rekordbox or Serato DJ window and floats it in front of you").clicked() {
                out = Some(LayoutAction::Dj);
            }
            if !vr {
                ui.label(theme::body_muted("Available from inside VR"));
            } else if let Some(n) = note {
                ui.label(egui::RichText::new(n).size(theme::SIZE_BODY).color(accent));
            }
        });
    });
    ui.add_space(theme::GUTTER);
    out
}

pub fn page(ui: &mut egui::Ui, layouts: &Layouts, vr: bool, dj_note: Option<&str>, accent: egui::Color32) -> Option<LayoutAction> {
    let mut out = builtin_dj(ui, vr, dj_note, accent);
    ui.label(theme::body_muted(if vr {
        "Save every floating window, widget and the keyboard — position, size and dock — into a slot. Tap a slot to load it; ★ loads it when VR starts."
    } else {
        "Layouts are saved and loaded from inside VR. Slots saved there show up here."
    }));
    ui.add_space(theme::GUTTER);
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let gap = theme::GUTTER;
    let w = (ui.available_width() - gap) / 2.0;
    ui.label(theme::card_title("Your layouts"));
    ui.add_space(6.0);
    for row in 0..SLOTS / 2 {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            for col in 0..2 {
                let i = row * 2 + col;
                let slot = layouts.slot(i);
                let fav = layouts.favorite == Some(i);
                // Top-down inside each tile (the row itself is horizontal).
                ui.allocate_ui_with_layout(egui::vec2(w, 118.0), egui::Layout::top_down(egui::Align::Min), |ui| {
                    theme::card().show(ui, |ui| {
                        ui.set_width(w - 2.0 * theme::PAD_CARD_H - 2.0);
                        ui.horizontal(|ui| {
                            let title = slot.map_or_else(|| format!("Slot {}", i + 1), |l| {
                                if l.name.is_empty() { format!("Slot {}", i + 1) } else { l.name.clone() }
                            });
                            ui.label(theme::card_title(&title));
                            if fav {
                                ui.label(egui::RichText::new("★ startup").size(theme::SIZE_CAPTION + 1.0).color(accent));
                            }
                        });
                        match slot {
                            Some(l) => {
                                let wins = l.panels.iter().filter(|p| p.kind != "widgets").count();
                                let wids = l.panels.iter().filter(|p| p.kind == "widgets").count();
                                let ago = crate::views::relative_time_secs(now.saturating_sub(l.saved_unix));
                                let kb = if l.keyboard.is_some() { " · keyboard" } else { "" };
                                ui.add(egui::Label::new(theme::body_muted(&format!("{wins} windows · {wids} widgets{kb} · {ago} ago"))).truncate(true));
                            }
                            None => {
                                ui.label(theme::body_muted("empty"));
                            }
                        }
                        ui.horizontal(|ui| {
                            if slot.is_some() && vr && pill(ui, "Load", false, accent).clicked() {
                                out = Some(LayoutAction::Load(i));
                            }
                            if vr && pill(ui, "Save here", false, accent).clicked() {
                                out = Some(LayoutAction::Save(i));
                            }
                            if slot.is_some() {
                                if pill(ui, if fav { "★" } else { "☆" }, fav, accent).on_hover_text("Load at VR startup").clicked() {
                                    out = Some(LayoutAction::ToggleFavorite(i));
                                }
                                if pill(ui, "Clear", false, theme::DANGER).clicked() {
                                    out = Some(LayoutAction::Clear(i));
                                }
                            }
                        });
                    });
                });
            }
        });
        ui.add_space(gap);
    }
    out
}
