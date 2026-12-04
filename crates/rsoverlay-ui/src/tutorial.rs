//! The first-run walkthrough: a small card floating in VR, a handful of
//! steps, Back / Next and an always-visible "Skip tutorial".
//!
//! Only a brand-new install gets it (see `Config::load_first_run`), and
//! Settings › Help brings it back. It never blocks anything: the card
//! sits to one side, Next always works, and a step that notices you doing
//! the thing (looking at the wrist, adding a window, grabbing a panel,
//! opening the keyboard) moves on by itself.
//!
//! Nothing here touches OpenVR. The VR shell feeds [`Signals`] once a
//! frame while the card is up and draws [`Tutorial::ui`] into its own
//! panel; when it's done, [`Tutorial::is_active`] is false and the shell
//! does no work for it at all.

use crate::theme;

/// Steps in the walkthrough.
pub const STEPS: usize = 6;

/// Card size in points (the VR panel is exactly this, 2 texels per point).
pub const CARD_PT: (f32, f32) = (400.0, 270.0);

/// What the VR shell saw this frame; only the things steps wait for.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct Signals {
    /// A laser is on the wrist toolbar.
    pub pointed_at_wrist: bool,
    /// Windows and widget panels open now.
    pub windows: usize,
    /// A panel is being carried.
    pub grabbing: bool,
    /// The VR keyboard is up.
    pub keyboard_open: bool,
}

/// Which controller the user holds, for naming its buttons. Comes from
/// SteamVR's controller type string (the same one our default binding
/// files are keyed by), so the names match the bindings we ship.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum Controller {
    #[default]
    Generic,
    Index,
    Touch,
    Vive,
    Wmr,
}

impl Controller {
    /// `knuckles`, `oculus_touch`, `vive_controller`, `holographic_controller`;
    /// anything else (Steam Frame, trackers, new hardware) is generic.
    pub fn from_type(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "knuckles" => Self::Index,
            "oculus_touch" => Self::Touch,
            "vive_controller" => Self::Vive,
            "holographic_controller" => Self::Wmr,
            _ => Self::Generic,
        }
    }

    /// What to press to carry a panel.
    fn grip(self) -> &'static str {
        match self {
            Self::Index | Self::Touch => "grip",
            Self::Vive | Self::Wmr => "grip button",
            Self::Generic => "grip",
        }
    }

    /// What to push to move / resize a carried panel.
    fn stick(self) -> &'static str {
        match self {
            Self::Index | Self::Touch | Self::Wmr => "thumbstick",
            Self::Vive => "trackpad",
            Self::Generic => "stick",
        }
    }

    /// The default dashboard shortcut (double-press on the left controller).
    fn dashboard_button(self) -> Option<&'static str> {
        match self {
            Self::Index => Some("A"),
            Self::Touch => Some("X"),
            Self::Vive | Self::Wmr => Some("menu button"),
            Self::Generic => None,
        }
    }
}

/// One step as shown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step {
    pub title: &'static str,
    pub body: String,
    /// Small line under the text: what moves it on by itself, or a tip.
    pub hint: String,
}

#[derive(Clone, Debug, Default)]
pub struct Tutorial {
    active: bool,
    step: usize,
    /// Your controller, for button names (the shell fills it in).
    pub controller: Controller,
    /// The wrist is on this side ("left" unless left-handed).
    pub wrist_side: &'static str,
    /// The condition for this step went false since we got here (so a
    /// state that was already true on arrival doesn't count).
    armed: bool,
    /// Windows open when this step began.
    windows_at_entry: usize,
}

impl Tutorial {
    pub fn is_active(&self) -> bool {
        self.active
    }

    /// Zero-based current step.
    pub fn step(&self) -> usize {
        self.step
    }

    /// From the first step (a new install, or Settings › Help).
    pub fn start(&mut self) {
        self.active = true;
        self.enter(0, None);
    }

    /// Done or skipped: gone for good (until started again).
    pub fn finish(&mut self) {
        self.active = false;
    }

    pub fn next(&mut self) {
        if self.step + 1 >= STEPS {
            self.finish();
        } else {
            self.enter(self.step + 1, None);
        }
    }

    pub fn back(&mut self) {
        if self.step > 0 {
            self.enter(self.step - 1, None);
        }
    }

    fn enter(&mut self, step: usize, now: Option<Signals>) {
        self.step = step;
        self.armed = false;
        self.windows_at_entry = now.map_or(usize::MAX, |s| s.windows);
    }

    /// Feed this frame's signals; moves on when the step's thing happened.
    /// Returns true when the step changed or the tutorial ended.
    pub fn update(&mut self, s: Signals) -> bool {
        if !self.active {
            return false;
        }
        // The window count at the moment the step began (first frame after).
        if self.windows_at_entry == usize::MAX {
            self.windows_at_entry = s.windows;
        }
        let done = match self.step {
            1 => self.edge(s.pointed_at_wrist),
            2 => s.windows > self.windows_at_entry,
            3 => self.edge(s.grabbing),
            4 => self.edge(s.keyboard_open),
            _ => false,
        };
        if done {
            self.next();
        }
        done
    }

    /// True the first frame `now` is true after having been false in this step.
    fn edge(&mut self, now: bool) -> bool {
        if !now {
            self.armed = true;
            false
        } else {
            self.armed
        }
    }

    /// The words for a step.
    pub fn step_text(&self, i: usize) -> Step {
        let c = self.controller;
        let side = if self.wrist_side.is_empty() { "left" } else { self.wrist_side };
        match i {
            0 => Step {
                title: "Point and click",
                body: "Aim your controller's laser at this card and pull the trigger. That's a click, and it's how everything here works.".into(),
                hint: "Press Next with the trigger to carry on.".into(),
            },
            1 => Step {
                title: "Your wrist",
                body: format!("Look at your {side} wrist. The toolbar is there: Dashboard, Windows, Keyboard, Add and Recenter. More shows the rest."),
                hint: "Point at it to carry on.".into(),
            },
            2 => Step {
                title: "Bring a window in",
                body: "Press Add on your wrist, then pick a monitor or an open window. It appears in front of you.".into(),
                hint: "Windows on the wrist shows or hides them again.".into(),
            },
            3 => Step {
                title: "Move and resize",
                body: format!(
                    "Hold {} on a panel to carry it. Push the {} up or down to bring it closer or further, left or right to resize.",
                    c.grip(),
                    c.stick()
                ),
                hint: "You can also drag a window's corner. Its bar docks it to a hand, your head or the room.".into(),
            },
            4 => Step {
                title: "Keyboard and voice",
                body: "Tap a text box and the keyboard opens, or press Keyboard on your wrist. The mic key on it types what you say.".into(),
                hint: "Try the Keyboard button to carry on.".into(),
            },
            _ => Step {
                title: "You're set",
                body: match c.dashboard_button() {
                    Some(b) => format!("Open the dashboard by double-pressing {b} on your left controller, or with Dashboard on your wrist. Settings has the rest."),
                    None => "Open the dashboard with Dashboard on your wrist. Settings has the rest.".into(),
                },
                hint: "Settings > Help shows this tutorial again.".into(),
            },
        }
    }

    /// Draw the card filling the panel. Back / Next / Skip act right here.
    pub fn ui(&mut self, ctx: &egui::Context, accent: egui::Color32) {
        if !self.active {
            return;
        }
        let step = self.step;
        let text = self.step_text(step);
        let mut go: Option<Nav> = None;
        egui::CentralPanel::default().frame(egui::Frame::none()).show(ctx, |ui| {
            let rect = ui.max_rect().shrink(2.0);
            theme::surface(ui.painter(), rect, theme::RADIUS_CARD);
            let mut inner = ui.child_ui(rect.shrink2(egui::vec2(20.0, 16.0)), egui::Layout::top_down(egui::Align::Min));
            let ui = &mut inner;
            ui.spacing_mut().item_spacing = egui::vec2(10.0, 6.0);
            // Top row: where you are, and the way out.
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new(format!("{} of {}", step + 1, STEPS)).size(theme::SIZE_CAPTION + 1.0).color(accent));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let skip = egui::Button::new(egui::RichText::new("Skip tutorial").size(theme::SIZE_CAPTION + 2.0).color(theme::fg_muted())).min_size(egui::vec2(0.0, 28.0));
                    if ui.add(skip).clicked() {
                        go = Some(Nav::Skip);
                    }
                });
            });
            ui.label(egui::RichText::new(text.title).font(theme::medium(20.0)).color(theme::fg_primary()));
            ui.label(theme::body(&text.body).size(16.0));
            ui.label(theme::caption(&text.hint));
            // Buttons pinned to the bottom.
            let left = ui.available_height() - 40.0;
            if left > 0.0 {
                ui.add_space(left);
            }
            ui.horizontal(|ui| {
                let back = egui::Button::new(egui::RichText::new("Back").size(16.0)).min_size(egui::vec2(96.0, 38.0));
                if ui.add_enabled(step > 0, back).clicked() {
                    go = Some(Nav::Back);
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let last = step + 1 >= STEPS;
                    let label = if last { "Done" } else { "Next" };
                    let next = egui::Button::new(egui::RichText::new(label).size(16.0).color(theme::bg_root())).fill(accent).min_size(egui::vec2(110.0, 38.0));
                    if ui.add(next).clicked() {
                        go = Some(Nav::Next);
                    }
                });
            });
        });
        match go {
            Some(Nav::Next) => self.next(),
            Some(Nav::Back) => self.back(),
            Some(Nav::Skip) => self.finish(),
            None => {}
        }
    }
}

enum Nav {
    Next,
    Back,
    Skip,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn started() -> Tutorial {
        let mut t = Tutorial::default();
        t.start();
        t
    }

    #[test]
    fn walks_forward_and_back_and_ends_after_the_last_step() {
        let mut t = started();
        assert!(t.is_active() && t.step() == 0);
        t.back();
        assert_eq!(t.step(), 0, "Back on the first step stays put");
        for i in 1..STEPS {
            t.next();
            assert_eq!(t.step(), i);
        }
        t.back();
        assert_eq!(t.step(), STEPS - 2);
        t.next();
        t.next();
        assert!(!t.is_active(), "Next on the last step finishes");
    }

    #[test]
    fn skip_ends_it_from_any_step() {
        for stop in 0..STEPS {
            let mut t = started();
            for _ in 0..stop {
                t.next();
            }
            t.finish();
            assert!(!t.is_active());
            assert!(!t.update(Signals { pointed_at_wrist: true, ..Default::default() }), "a finished tutorial ignores signals");
        }
    }

    #[test]
    fn restart_begins_at_the_first_step() {
        let mut t = started();
        t.next();
        t.next();
        t.finish();
        t.start();
        assert!(t.is_active() && t.step() == 0);
    }

    #[test]
    fn looking_at_the_wrist_moves_step_two_on_only_after_it_was_elsewhere() {
        let mut t = started();
        t.next();
        let on = Signals { pointed_at_wrist: true, ..Default::default() };
        // Already pointing when the step began: no jump.
        assert!(!t.update(on));
        assert_eq!(t.step(), 1);
        assert!(!t.update(Signals::default()));
        assert!(t.update(on));
        assert_eq!(t.step(), 2);
    }

    #[test]
    fn adding_a_window_moves_step_three_on() {
        let mut t = started();
        t.next();
        t.next();
        // The count on arrival is the baseline, whatever it is.
        assert!(!t.update(Signals { windows: 2, ..Default::default() }));
        assert!(!t.update(Signals { windows: 2, ..Default::default() }));
        assert!(!t.update(Signals { windows: 1, ..Default::default() }), "closing one is not adding");
        assert!(t.update(Signals { windows: 3, ..Default::default() }));
        assert_eq!(t.step(), 3);
    }

    #[test]
    fn grabbing_then_the_keyboard_move_the_next_steps_on() {
        let mut t = started();
        for _ in 0..3 {
            t.next();
        }
        assert!(!t.update(Signals::default()));
        assert!(t.update(Signals { grabbing: true, ..Default::default() }));
        assert_eq!(t.step(), 4);
        // Still holding on arrival: the keyboard step only watches the keyboard.
        assert!(!t.update(Signals { grabbing: true, ..Default::default() }));
        assert!(!t.update(Signals::default()));
        assert!(t.update(Signals { keyboard_open: true, ..Default::default() }));
        assert_eq!(t.step(), 5);
        // The last step waits for Done.
        assert!(!t.update(Signals { keyboard_open: true, grabbing: true, windows: 9, pointed_at_wrist: true }));
        assert!(t.is_active() && t.step() == 5);
    }

    #[test]
    fn first_step_never_advances_by_itself() {
        let mut t = started();
        for _ in 0..3 {
            assert!(!t.update(Signals { pointed_at_wrist: true, windows: 4, grabbing: true, keyboard_open: true }));
        }
        assert_eq!(t.step(), 0);
    }

    #[test]
    fn a_step_two_signal_does_not_chain_through_later_steps() {
        let mut t = started();
        t.next();
        assert!(!t.update(Signals::default()));
        let both = Signals { pointed_at_wrist: true, grabbing: true, keyboard_open: true, windows: 0 };
        assert!(t.update(both));
        // One signal moves one step; the next step needs its own.
        assert_eq!(t.step(), 2);
    }

    #[test]
    fn controller_names_follow_the_shipped_bindings() {
        assert_eq!(Controller::from_type("knuckles"), Controller::Index);
        assert_eq!(Controller::from_type("oculus_touch"), Controller::Touch);
        assert_eq!(Controller::from_type("Vive_Controller"), Controller::Vive);
        assert_eq!(Controller::from_type("holographic_controller"), Controller::Wmr);
        assert_eq!(Controller::from_type("frame_controller"), Controller::Generic);
        assert_eq!(Controller::from_type(""), Controller::Generic);
        let mut t = started();
        t.controller = Controller::Vive;
        let s = t.step_text(3).body;
        assert!(s.contains("grip button") && s.contains("trackpad"), "{s}");
        t.controller = Controller::Index;
        assert!(t.step_text(5).body.contains("double-pressing A"));
        t.controller = Controller::Touch;
        assert!(t.step_text(5).body.contains("double-pressing X"));
        t.controller = Controller::Generic;
        let s = t.step_text(3).body;
        assert!(s.contains("stick") && !s.contains("trackpad"), "{s}");
        assert!(!t.step_text(5).body.contains("double-press"));
    }

    #[test]
    fn wrist_side_follows_handedness() {
        let mut t = started();
        t.wrist_side = "right";
        assert!(t.step_text(1).body.contains("right wrist"));
        t.wrist_side = "";
        assert!(t.step_text(1).body.contains("left wrist"));
    }

    #[test]
    fn every_step_has_text() {
        let t = started();
        for i in 0..STEPS {
            let s = t.step_text(i);
            assert!(!s.title.is_empty() && !s.body.is_empty() && !s.hint.is_empty());
        }
    }

    /// The card's buttons work through egui: click Next, Back, Skip.
    #[test]
    fn card_buttons_navigate() {
        fn frame(ctx: &egui::Context, t: &mut Tutorial, events: Vec<egui::Event>) {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(CARD_PT.0, CARD_PT.1))),
                events,
                ..Default::default()
            };
            let _ = ctx.run(input, |ctx| t.ui(ctx, theme::ACCENT));
        }
        fn click(ctx: &egui::Context, t: &mut Tutorial, at: egui::Pos2) {
            use egui::{Event, PointerButton};
            let m = egui::Modifiers::default();
            frame(ctx, t, vec![Event::PointerMoved(at)]);
            frame(ctx, t, vec![Event::PointerButton { pos: at, button: PointerButton::Primary, pressed: true, modifiers: m }]);
            frame(ctx, t, vec![Event::PointerButton { pos: at, button: PointerButton::Primary, pressed: false, modifiers: m }]);
        }
        let ctx = egui::Context::default();
        theme::install(&ctx);
        let mut t = started();
        frame(&ctx, &mut t, vec![]);
        frame(&ctx, &mut t, vec![]);
        let (w, h) = CARD_PT;
        let next = egui::pos2(w - 20.0 - 40.0, h - 16.0 - 18.0);
        let back = egui::pos2(20.0 + 40.0, h - 16.0 - 18.0);
        let skip = egui::pos2(w - 20.0 - 40.0, 16.0 + 12.0);
        click(&ctx, &mut t, next);
        assert_eq!(t.step(), 1, "Next");
        click(&ctx, &mut t, back);
        assert_eq!(t.step(), 0, "Back");
        click(&ctx, &mut t, skip);
        assert!(!t.is_active(), "Skip tutorial");
    }
}
