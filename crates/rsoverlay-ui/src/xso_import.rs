//! Settings › Import from XSOverlay: the card and its state. The app
//! (both shells) does the work when a request comes up; see
//! `rsoverlay-app` `preview::handle_xso_import`.

use crate::{icons, theme};
use rsoverlay_core::xso_import::Report;

/// What the card is asked to do.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Request {
    /// Import (or import again).
    Import,
    /// Look for XSOverlay's files again.
    Recheck,
    /// Go back to RSOverlay's own bindings.
    ForgetBindings,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum State {
    /// Not looked yet.
    #[default]
    Unknown,
    /// No XSOverlay files on this PC.
    NotFound,
    /// Found: `summary` says what an import would bring.
    Found { summary: String },
    /// Imported.
    Done(Report),
    Failed(String),
}

#[derive(Clone, Debug, Default)]
pub struct XsoImport {
    pub state: State,
    /// The one-time "XSOverlay found" notification was already shown
    /// (saved in config).
    pub offered: bool,
    /// "Not now" was clicked this session.
    pub not_now: bool,
    request: Option<Request>,
}

impl XsoImport {
    pub fn take_request(&mut self) -> Option<Request> {
        self.request.take()
    }

    /// Render the card in a given state (screenshots, docs):
    /// `found` or `done`.
    pub fn demo(&mut self, which: &str) {
        self.state = match which {
            "found" => State::Found { summary: "settings and controller bindings (Index, Touch)".into() },
            "done" => State::Done(Report {
                settings: ["Laser hand: Right", "Keyboard opacity: 80%", "Typing sounds: on", "Vibration: 100%", "Scroll speed: 100%", "Accent colour: #6B458A"].map(String::from).to_vec(),
                bindings: vec!["Index: Click, Trigger pull, Grab, Stick (scroll, push / pull, scale), Right click".into(), "Touch: Click, Trigger pull, Grab".into()],
                not_imported: vec!["Wrist position, rotation and size (RSOverlay mounts and sizes the wrist its own way; grab it to move it)".into(), "Input method (mouse or touch: pick it in Settings \u{203a} Window input)".into()],
                backup: Some("config.before-xsoverlay-1790000000.toml".into()),
                notes: vec![],
            }),
            _ => State::NotFound,
        };
    }

    pub fn card(&mut self, ui: &mut egui::Ui, accent: egui::Color32) {
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            crate::views::card_header(ui, icons::LOAD, "Import from XSOverlay", accent);
            ui.add_space(6.0);
            match self.state.clone() {
                State::Unknown | State::NotFound => {
                    ui.label(theme::body_muted("XSOverlay's settings weren't found on this PC."));
                    ui.add_space(4.0);
                    if ui.button("Check again").clicked() {
                        self.request = Some(Request::Recheck);
                    }
                }
                State::Found { summary } => {
                    ui.label(egui::RichText::new(format!("XSOverlay found: {summary}.")).color(theme::fg_primary()).size(theme::SIZE_BODY));
                    ui.label(theme::caption("Nothing in XSOverlay or SteamVR is changed. RSOverlay's settings are backed up first."));
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        if ui.button("Import").clicked() {
                            self.request = Some(Request::Import);
                        }
                        if !self.not_now && ui.button("Not now").clicked() {
                            self.not_now = true;
                        }
                    });
                    if self.not_now {
                        ui.label(theme::caption("Skipped for now. Import whenever you like."));
                    }
                }
                State::Done(r) => {
                    let n = r.settings.len();
                    ui.label(egui::RichText::new(format!("Imported {n} setting{} and {} controller binding set{}.", if n == 1 { "" } else { "s" }, r.bindings.len(), if r.bindings.len() == 1 { "" } else { "s" })).color(accent).size(theme::SIZE_BODY + 1.0));
                    if !r.bindings.is_empty() {
                        ui.label(theme::caption("Settings are live now. Restart SteamVR so the new bindings show up in its binding screen."));
                    }
                    list(ui, "Settings", &r.settings, "xso-done-settings");
                    list(ui, "Controller bindings", &r.bindings, "xso-done-bindings");
                    list(ui, "Not imported (no equivalent)", &r.not_imported, "xso-done-skipped");
                    for note in &r.notes {
                        ui.label(theme::caption(note));
                    }
                    if let Some(b) = &r.backup {
                        ui.label(theme::caption(&format!("Previous settings saved as {}", b.file_name().map_or_else(|| b.display().to_string(), |n| n.to_string_lossy().into_owned()))));
                    }
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        if ui.button("Import again").clicked() {
                            self.request = Some(Request::Import);
                        }
                        if !r.bindings.is_empty() && ui.button("Use RSOverlay's own bindings").on_hover_text("Forgets the imported bindings; RSOverlay's defaults are back the next time it starts in VR (restart SteamVR after)").clicked() {
                            self.request = Some(Request::ForgetBindings);
                        }
                    });
                }
                State::Failed(e) => {
                    ui.label(egui::RichText::new(format!("The import didn't finish: {e}")).color(theme::DANGER).size(theme::SIZE_CAPTION + 1.0));
                    ui.label(theme::caption("Nothing was changed."));
                    if ui.button("Try again").clicked() {
                        self.request = Some(Request::Import);
                    }
                }
            }
        });
    }
}

fn list(ui: &mut egui::Ui, title: &str, items: &[String], id: &str) {
    if items.is_empty() {
        return;
    }
    egui::CollapsingHeader::new(theme::body_muted(&format!("{title} ({})", items.len()))).id_source(id).show(ui, |ui| {
        for i in items {
            ui.label(theme::caption(&format!("\u{2022} {i}")));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every text drawn in one frame of the card, with where it is.
    fn frame(ctx: &egui::Context, x: &mut XsoImport, t: f64, events: Vec<egui::Event>) -> Vec<(String, egui::Pos2)> {
        let screen = Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(600.0, 900.0)));
        let out = ctx.run(egui::RawInput { screen_rect: screen, time: Some(t), events, ..Default::default() }, |c| {
            egui::CentralPanel::default().show(c, |ui| x.card(ui, egui::Color32::LIGHT_BLUE));
        });
        fn walk(s: &egui::Shape, out: &mut Vec<(String, egui::Pos2)>) {
            match s {
                egui::Shape::Text(t) => out.push((t.galley.text().to_string(), t.pos + t.galley.rect.center().to_vec2())),
                egui::Shape::Vec(v) => v.iter().for_each(|s| walk(s, out)),
                _ => {}
            }
        }
        let mut texts = Vec::new();
        out.shapes.iter().for_each(|c| walk(&c.shape, &mut texts));
        texts
    }

    /// Click the button labelled `label`; `t` is when (each call later than the last).
    fn click(ctx: &egui::Context, x: &mut XsoImport, label: &str, t: f64) {
        let at = frame(ctx, x, t, vec![]).into_iter().find(|(t, _)| t == label).unwrap_or_else(|| panic!("no {label} button")).1;
        let press = |pressed| egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
        frame(ctx, x, t + 0.1, vec![egui::Event::PointerMoved(at)]);
        frame(ctx, x, t + 0.2, vec![press(true)]);
        frame(ctx, x, t + 0.3, vec![press(false)]);
    }

    fn ctx() -> egui::Context {
        let c = egui::Context::default();
        crate::theme::install(&c);
        c
    }

    #[test]
    fn nothing_found_offers_only_a_recheck() {
        let c = ctx();
        let mut x = XsoImport::default();
        let texts = frame(&c, &mut x, 0.0, vec![]);
        assert!(texts.iter().any(|(t, _)| t.contains("weren't found")));
        assert!(!texts.iter().any(|(t, _)| t == "Import"), "no Import without XSOverlay");
        click(&c, &mut x, "Check again", 1.0);
        assert_eq!(x.take_request(), Some(Request::Recheck));
        assert_eq!(x.take_request(), None);
    }

    #[test]
    fn importing_needs_a_click_and_not_now_asks_for_nothing() {
        let c = ctx();
        let mut x = XsoImport::default();
        x.demo("found");
        let texts = frame(&c, &mut x, 0.0, vec![]);
        assert!(texts.iter().any(|(t, _)| t.starts_with("XSOverlay found")));
        assert_eq!(x.take_request(), None, "showing the card imports nothing");
        click(&c, &mut x, "Not now", 1.0);
        assert!(x.not_now);
        assert_eq!(x.take_request(), None);
        click(&c, &mut x, "Import", 2.0);
        assert_eq!(x.take_request(), Some(Request::Import));
    }

    #[test]
    fn done_card_can_import_again_or_go_back_to_our_bindings() {
        let c = ctx();
        let mut x = XsoImport::default();
        x.demo("done");
        let texts = frame(&c, &mut x, 0.0, vec![]);
        assert!(texts.iter().any(|(t, _)| t.starts_with("Imported 6 settings")), "{texts:?}");
        assert!(texts.iter().any(|(t, _)| t.contains("Restart SteamVR")));
        click(&c, &mut x, "Use RSOverlay's own bindings", 1.0);
        assert_eq!(x.take_request(), Some(Request::ForgetBindings));
        click(&c, &mut x, "Import again", 2.0);
        assert_eq!(x.take_request(), Some(Request::Import));
    }
}
