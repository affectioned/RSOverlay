//! Floating window overlay (VR): live capture + a dock toolbar.
//!
//! ```text
//! ╭────────────────────────────────────────────╮
//! │                                            │
//! │            captured window                 │
//! │      (laser = mouse on the real window)    │
//! │                                            │
//! ├────────────────────────────────────────────┤
//! │ Discord      [World][Head][L hand][R hand] ✕│
//! ╰────────────────────────────────────────────╯
//! ```

use crate::theme;
use crate::views::{CaptureSource, MirrorHandle, MirrorHit, SourcePicker};
use crate::motion;
pub use rsoverlay_core::crop::CropRect;

/// Where a window overlay is docked.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Attach {
    World,
    Head,
    LeftHand,
    RightHand,
}

impl Attach {
    pub const ALL: [Attach; 4] = [Attach::World, Attach::Head, Attach::LeftHand, Attach::RightHand];

    pub fn label(self) -> &'static str {
        match self {
            Self::World => "World",
            Self::Head => "Head",
            Self::LeftHand => "L hand",
            Self::RightHand => "R hand",
        }
    }
}

#[derive(Debug, Default)]
pub struct WindowPanelAction {
    /// Laser over the content: move (and maybe click) the real window.
    pub hit: Option<MirrorHit>,
    /// Where the capture was drawn this frame (panel points) — the app
    /// maps raw laser events through it to drive the real window.
    pub image_rect: Option<egui::Rect>,
    pub attach: Option<Attach>,
    pub close: bool,
    /// Leave the edge-docked group this panel is linked into.
    pub unlink: bool,
    /// Content opacity changed on the toolbar slider.
    pub opacity: Option<f32>,
    /// Pin pill clicked (stays visible when Windows hides the rest).
    pub toggle_pin: bool,
    /// Resize the real window to (w, h) pixels (Size menu).
    pub resize: Option<(u32, u32)>,
    /// "Keep smooth when not looking" toggled.
    pub toggle_smooth: bool,
    /// "Readable size": size the panel so its text is legible.
    pub readable: bool,
    /// Tilt pill clicked (panels rotate with the controller while held).
    pub toggle_tilt: bool,
    /// Snap pill clicked (this window joins others edge to edge).
    pub toggle_snap: bool,
    /// "Show another window here": pick a new source for this panel.
    pub switch: bool,
    /// Crop pill clicked: enter crop mode.
    pub crop_start: bool,
    /// Crop mode: a new rectangle was dragged out.
    pub crop_set: Option<CropRect>,
    /// Crop mode: Reset clicked (back to the whole window).
    pub crop_reset: bool,
    /// Crop mode: Done clicked.
    pub crop_done: bool,
}

/// A window panel's crop, as `show` draws it.
#[derive(Copy, Clone, Debug)]
pub struct CropView {
    pub crop: CropRect,
    /// Crop mode: the capture handed to `show` is the whole window and
    /// the crop is outlined on it for dragging a new one.
    pub editing: bool,
}

/// The part of `h` a crop leaves visible: its size in source pixels, the
/// texture sub-rectangle holding it and the OS cursor within it. An
/// uncropped handle comes back unchanged.
pub fn apply_crop(h: MirrorHandle, crop: &CropRect) -> MirrorHandle {
    if crop.is_full() {
        return h;
    }
    let (width, height) = crop.size_px(h.width, h.height);
    let (u0, v0, u1, v1) = crop.in_uv((h.uv.min.x, h.uv.min.y), (h.uv.max.x, h.uv.max.y));
    MirrorHandle {
        width,
        height,
        uv: egui::Rect::from_min_max(egui::pos2(u0, v0), egui::pos2(u1, v1)),
        cursor: h.cursor.and_then(|c| crop.from_source((c.x, c.y)).map(|(u, v)| egui::vec2(u, v))),
        focus: h.focus.and_then(|f| crop_focus(f, crop)),
        ..h
    }
}

/// A focus rect (source 0..1) as the crop shows it, clipped to the crop;
/// `None` when none of it is inside.
fn crop_focus(f: egui::Rect, crop: &CropRect) -> Option<egui::Rect> {
    let (w, h) = (crop.u1 - crop.u0, crop.v1 - crop.v0);
    let map = |p: egui::Pos2| egui::pos2(((p.x - crop.u0) / w).clamp(0.0, 1.0), ((p.y - crop.v0) / h).clamp(0.0, 1.0));
    let r = egui::Rect::from_min_max(map(f.min), map(f.max));
    (r.width() > 0.01 && r.height() > 0.01).then_some(r)
}

/// Window sizes on the toolbar's Size menu (outer size, pixels).
pub const SIZE_PRESETS: [(u32, u32); 4] = [(1280, 720), (1600, 900), (1920, 1080), (2560, 1440)];

/// Lowest per-window content opacity: still visible enough to aim at.
pub const MIN_CONTENT_OPACITY: f32 = 0.1;

pub const TOOLBAR_H: f32 = 52.0;

#[allow(clippy::too_many_arguments)]
pub fn show(
    ctx: &egui::Context,
    title: &str,
    mirror: Option<MirrorHandle>,
    attach: Attach,
    input_blocked: bool,
    icon: Option<egui::TextureId>,
    linked: bool,
    opacity: f32,
    pinned: Option<bool>,
    show_toolbar: bool,
    smooth: bool,
    tilt: Option<bool>,
    snap: Option<bool>,
    crop: Option<CropView>,
    accent: egui::Color32,
) -> WindowPanelAction {
    let mut out = WindowPanelAction::default();
    let editing = crop.is_some_and(|c| c.editing);
    egui::CentralPanel::default().frame(egui::Frame::none()).show(ctx, |ui| {
        let full = ui.max_rect();
        let bar = egui::Rect::from_min_max(egui::pos2(full.left(), full.bottom() - TOOLBAR_H), full.max);
        let content = egui::Rect::from_min_max(full.min, egui::pos2(full.right(), bar.top() - 6.0));

        // Content: the capture, letterboxed to its aspect, centred.
        match mirror {
            Some(m) => {
                let aspect = m.width as f32 / m.height.max(1) as f32;
                let (w, h) = fit(aspect, content.width(), content.height());
                let rect = snap_to_texels(egui::Rect::from_center_size(content.center(), egui::vec2(w, h)), ui.ctx().pixels_per_point());
                // Per-window opacity fades only the content (the toolbar
                // stays solid so it can always be found): OpenVR honours
                // the texture's alpha.
                let a = opacity.clamp(MIN_CONTENT_OPACITY, 1.0);
                ui.painter().rect_filled(rect.expand(2.0), 10.0, theme::bg_root().gamma_multiply(a));
                let resp = ui.put(
                    rect,
                    egui::Image::new((m.id, rect.size()))
                        .uv(m.uv)
                        .rounding(8.0)
                        .tint(egui::Color32::WHITE.gamma_multiply(a))
                        .sense(if editing { egui::Sense::click_and_drag() } else { egui::Sense::click() }),
                );
                crate::views::paint_mirror_cursor(ui, rect, m.cursor);
                crate::views::paint_typing_focus(ui, rect, m.focus, accent);
                out.image_rect = Some(rect);
                theme::mark_hit_area(ui.ctx(), rect.expand(2.0));
                if let Some(cv) = crop.filter(|c| c.editing) {
                    out.crop_set = crop_drag(ui, &resp, rect, cv.crop, accent);
                } else if input_blocked {
                    uac_banner(ui, rect);
                } else if let Some(pos) = resp.hover_pos().or_else(|| resp.interact_pointer_pos()) {
                    let u = ((pos.x - rect.left()) / rect.width()).clamp(0.0, 1.0);
                    let v = ((pos.y - rect.top()) / rect.height()).clamp(0.0, 1.0);
                    out.hit = Some(MirrorHit {
                        x: (u * m.width as f32) as i32,
                        y: (v * m.height as f32) as i32,
                        clicked: resp.clicked(),
                    });
                }
            }
            None => {
                ui.painter().rect_filled(content, 12.0, theme::bg_card());
                ui.painter().text(content.center(), egui::Align2::CENTER_CENTER, "capture unavailable",
                    egui::FontId::proportional(theme::SIZE_BODY), theme::fg_muted());
            }
        }

        let mut op = opacity;
        // Window menu: smooth refresh for any capture; sizes only for
        // real windows Windows lets us touch.
        let menu = mirror.map(|m| WindowMenu {
            resizable: m.resizable && !input_blocked,
            resize_note: m.resize_note,
            smooth,
            tilt,
            snap,
            switch: true,
            crop: crop.map(|c| !c.crop.is_full()),
        });
        // Auto-hidden toolbars leave their strip empty (no layout jump).
        if let Some(cv) = crop.filter(|c| c.editing) {
            // Crop mode swaps the toolbar for its own bar, always shown.
            (out.crop_reset, out.crop_done) = crop_bar(ui, bar, !cv.crop.is_full(), accent);
        } else if show_toolbar {
            let t = toolbar(ui, bar, title, icon, attach, linked, pinned, menu, Some(&mut op), accent);
            (out.attach, out.close, out.unlink, out.toggle_pin, out.resize, out.toggle_smooth, out.readable, out.toggle_tilt, out.toggle_snap, out.switch) =
                (t.attach, t.close, t.unlink, t.toggle_pin, t.resize, t.toggle_smooth, t.readable, t.toggle_tilt, t.toggle_snap, t.switch);
            out.crop_start = t.crop;
        }
        if (op - opacity).abs() > f32::EPSILON {
            out.opacity = Some(op);
        }
    });
    out
}

/// Crop mode on the whole-window image at `rect`: dim what the crop
/// leaves out, outline it, and let the laser drag out a new rectangle
/// (shown live). Returns the rectangle when the drag ends.
fn crop_drag(ui: &egui::Ui, resp: &egui::Response, rect: egui::Rect, crop: CropRect, accent: egui::Color32) -> Option<CropRect> {
    // (where the drag started, the rectangle it has drawn so far).
    let id = resp.id.with("crop-drag");
    let norm = |p: egui::Pos2| ((p.x - rect.left()) / rect.width(), (p.y - rect.top()) / rect.height());
    if resp.drag_started() {
        // Where the button went down, not where egui noticed a drag.
        let at = ui.input(|i| i.pointer.press_origin()).or(resp.interact_pointer_pos());
        ui.data_mut(|d| d.insert_temp(id, (at, None::<CropRect>)));
    }
    let (start, mut live) = ui.data(|d| d.get_temp::<(Option<egui::Pos2>, Option<CropRect>)>(id)).unwrap_or_default();
    if let (Some(a), Some(b), true) = (start, resp.interact_pointer_pos(), resp.dragged()) {
        live = Some(CropRect::from_drag(norm(a), norm(b)));
        ui.data_mut(|d| d.insert_temp(id, (start, live)));
    }
    paint_crop_overlay(ui.painter(), rect, live.unwrap_or(crop), live.is_some(), accent);
    if resp.drag_released() {
        // The release frame may no longer carry the pointer: the last
        // rectangle drawn is the answer.
        ui.data_mut(|d| d.remove::<(Option<egui::Pos2>, Option<CropRect>)>(id));
        return live;
    }
    None
}

/// The crop outline over the whole-window image at `rect`: what stays is
/// bright inside an accent frame with corner grips, the rest is dimmed.
/// `live`: being dragged right now (a thicker frame).
pub fn paint_crop_overlay(p: &egui::Painter, rect: egui::Rect, crop: CropRect, live: bool, accent: egui::Color32) {
    let at = |u: f32, v: f32| egui::pos2(rect.left() + u * rect.width(), rect.top() + v * rect.height());
    let keep = egui::Rect::from_min_max(at(crop.u0, crop.v0), at(crop.u1, crop.v1));
    let dim = egui::Color32::from_black_alpha(165);
    if !crop.is_full() {
        for r in [
            egui::Rect::from_min_max(rect.min, egui::pos2(rect.right(), keep.top())),
            egui::Rect::from_min_max(egui::pos2(rect.left(), keep.bottom()), rect.max),
            egui::Rect::from_min_max(egui::pos2(rect.left(), keep.top()), egui::pos2(keep.left(), keep.bottom())),
            egui::Rect::from_min_max(egui::pos2(keep.right(), keep.top()), egui::pos2(rect.right(), keep.bottom())),
        ] {
            p.rect_filled(r, 0.0, dim);
        }
    }
    p.rect_stroke(keep, 2.0, egui::Stroke::new(if live { 4.0_f32 } else { 3.0 }, accent));
    for c in [keep.left_top(), keep.right_top(), keep.left_bottom(), keep.right_bottom()] {
        p.circle_filled(c, 7.0, accent);
        p.circle_stroke(c, 7.0, egui::Stroke::new(1.5_f32, theme::bg_root()));
    }
}

/// Crop mode's own bottom bar: what to do, Reset and Done. Returns
/// (reset, done) clicked.
pub fn crop_bar(ui: &mut egui::Ui, bar: egui::Rect, can_reset: bool, accent: egui::Color32) -> (bool, bool) {
    theme::mark_hit_area(ui.ctx(), bar.expand2(egui::vec2(0.0, 4.0)).with_min_y(bar.top() - 8.0));
    ui.painter().rect_filled(bar, 14.0, theme::bg_root());
    ui.painter().rect_stroke(bar, 14.0, egui::Stroke::new(1.0_f32, accent));
    let mut bar_ui = ui.child_ui(bar.shrink2(egui::vec2(16.0, 8.0)), egui::Layout::left_to_right(egui::Align::Center));
    bar_ui.add(egui::Label::new(theme::body("Crop: drag over the part of the window to keep")).truncate(true));
    let mut out = (false, false);
    bar_ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        out.1 = pill(ui, "Done", true, accent).on_hover_text("Show only the outlined part").clicked();
        if can_reset {
            ui.add_space(8.0);
            out.0 = pill(ui, "Reset", false, accent).on_hover_text("Show the whole window again").clicked();
        }
    });
    out
}

/// Put a rect's corners on whole texels. At native resolution the
/// capture is then drawn one source pixel per texel, every sample at a
/// texel centre: an exact copy, not a blend of neighbours.
pub fn snap_to_texels(r: egui::Rect, ppp: f32) -> egui::Rect {
    let snap = |v: f32| (v * ppp).round() / ppp;
    egui::Rect::from_min_max(egui::pos2(snap(r.min.x), snap(r.min.y)), egui::pos2(snap(r.max.x), snap(r.max.y)))
}

#[cfg(test)]
mod snap_tests {
    #[test]
    fn capture_rect_lands_on_whole_texels() {
        let ppp = 2.0;
        let r = super::snap_to_texels(egui::Rect::from_min_size(egui::pos2(0.3, 10.77), egui::vec2(1280.0, 720.1)), ppp);
        for v in [r.min.x, r.min.y, r.max.x, r.max.y] {
            assert_eq!((v * ppp).fract(), 0.0, "{v}");
        }
        assert_eq!(r.width() * ppp, 2560.0);
    }
}

/// The toolbar's Window menu: what it offers for this panel.
#[derive(Copy, Clone, Debug)]
pub struct WindowMenu {
    /// A real window we may resize (Size presets).
    pub resizable: bool,
    /// Why sizes aren't offered (or a catch), see `MirrorHandle::resize_note`.
    pub resize_note: Option<&'static str>,
    /// "Keep smooth when not looking" is on.
    pub smooth: bool,
    /// Tilt pill: panels rotate with the controller while held (Some =
    /// shown, with its state).
    pub tilt: Option<bool>,
    /// Snap pill: this window edge-docks to others (Some = shown).
    pub snap: Option<bool>,
    /// "Show another window here" item.
    pub switch: bool,
    /// Crop pill (Some = shown, lit while a crop is on).
    pub crop: Option<bool>,
}

/// What the toolbar's controls asked for this frame.
#[derive(Debug, Default)]
pub struct ToolbarOut {
    pub attach: Option<Attach>,
    pub close: bool,
    pub unlink: bool,
    pub toggle_pin: bool,
    pub resize: Option<(u32, u32)>,
    /// "Keep smooth when not looking" toggled.
    pub toggle_smooth: bool,
    /// "Readable size" picked.
    pub readable: bool,
    /// Tilt pill clicked.
    pub toggle_tilt: bool,
    /// Snap pill clicked.
    pub toggle_snap: bool,
    /// "Show another window here" picked.
    pub switch: bool,
    /// Crop pill clicked.
    pub crop: bool,
}

/// A window panel's bottom toolbar: app icon + title, dock + close, and
/// Unlink while edge-docked to other windows, Pin (`pinned` given), the
/// Size menu (`resizable`) and the content-opacity slider (`opacity`
/// given).
#[allow(clippy::too_many_arguments)]
pub fn toolbar(
    ui: &mut egui::Ui,
    bar: egui::Rect,
    title: &str,
    icon: Option<egui::TextureId>,
    attach: Attach,
    linked: bool,
    pinned: Option<bool>,
    menu: Option<WindowMenu>,
    opacity: Option<&mut f32>,
    accent: egui::Color32,
) -> ToolbarOut {
    // The toolbar and the strip above it (no laser gap between the
    // window and its bar).
    theme::mark_hit_area(ui.ctx(), bar.expand2(egui::vec2(0.0, 4.0)).with_min_y(bar.top() - 8.0));
    ui.painter().rect_filled(bar, 14.0, theme::bg_root());
    ui.painter().rect_stroke(bar, 14.0, egui::Stroke::new(1.0_f32, theme::stroke_card()));
    let mut bar_ui = ui.child_ui(bar.shrink2(egui::vec2(16.0, 8.0)), egui::Layout::left_to_right(egui::Align::Center));
    if let Some(id) = icon {
        bar_ui.add(egui::Image::new((id, egui::vec2(24.0, 24.0))));
    }
    bar_ui.add(egui::Label::new(egui::RichText::new(title).color(theme::fg_primary()).size(theme::SIZE_BODY)).truncate(true));
    let mut out = ToolbarOut::default();
    bar_ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        (out.attach, out.close, out.toggle_pin) = dock_controls(ui, attach, pinned, accent);
        if linked {
            ui.add_space(8.0);
            out.unlink = unlink_pill(ui, accent);
        }
        if let Some(on) = menu.and_then(|m| m.tilt) {
            ui.add_space(8.0);
            let tip = if on {
                "Tilt on: a held window rotates with your controller (twist or tilt your wrist). Click to have windows face you instead."
            } else {
                "Tilt off: a held window always turns to face you. Click to rotate windows with your controller."
            };
            if pill(ui, "Tilt", on, accent).on_hover_text(tip).clicked() {
                out.toggle_tilt = true;
            }
        }
        if let Some(on) = menu.and_then(|m| m.snap) {
            ui.add_space(8.0);
            let tip = if on {
                "Snap on: this window joins other windows edge to edge when you drop it beside them. Click to keep it apart."
            } else {
                "Snap off: this window never joins other windows. Click to let it snap edge to edge again."
            };
            if pill(ui, "Snap", on, accent).on_hover_text(tip).clicked() {
                out.toggle_snap = true;
            }
        }
        if let Some(on) = menu.and_then(|m| m.crop) {
            ui.add_space(8.0);
            let tip = if on {
                "Cropped: only part of this window shows. Click to change the part or show the whole window again."
            } else {
                "Crop: show only part of this window (the waveforms of a DJ app, a chat column) and make it big."
            };
            if pill(ui, "Crop", on, accent).on_hover_text(tip).clicked() {
                out.crop = true;
            }
        }
        if let Some(op) = opacity {
            ui.add_space(12.0);
            ui.spacing_mut().slider_width = 120.0;
            let mut pct = (*op * 100.0).round();
            let lo = (MIN_CONTENT_OPACITY * 100.0).round();
            if ui
                .add(egui::Slider::new(&mut pct, lo..=100.0).fixed_decimals(0).suffix("%").show_value(true))
                .on_hover_text("Window opacity: see your game world through this window (the toolbar stays solid)")
                .changed()
            {
                *op = pct / 100.0;
            }
            ui.label(theme::caption("Opacity"));
        }
        if let Some(m) = menu {
            ui.add_space(12.0);
            (out.resize, out.toggle_smooth, out.readable, out.switch) = window_menu(ui, m);
        }
    });
    out
}

/// "Window" menu: keep this panel at full frame rate when you look
/// away, and (real windows) resize the window so its text reads well at
/// the panel's size. Returns (size picked, smooth toggled, readable,
/// switch).
fn window_menu(ui: &mut egui::Ui, m: WindowMenu) -> (Option<(u32, u32)>, bool, bool, bool) {
    let (mut pick, mut toggle, mut readable, mut switch) = (None, false, false, false);
    ui.menu_button("Window", |ui| {
        if m.switch
            && ui
                .button("Show another window here")
                .on_hover_text("Pick a different window or monitor for this panel: it stays where it is (Settings › VR panels › Size preservation decides its new size)")
                .clicked()
        {
            switch = true;
            ui.close_menu();
        }
        if ui
            .button("Readable size")
            .on_hover_text("Make this panel big enough to read its text from where you are (up to 90° of your view)")
            .clicked()
        {
            readable = true;
            ui.close_menu();
        }
        let mut on = m.smooth;
        if ui
            .checkbox(&mut on, "Keep smooth when not looking")
            .on_hover_text("Full frame rate even out of the corner of your eye (videos, a game you watch). Uses a little more GPU.")
            .changed()
        {
            toggle = true;
            ui.close_menu();
        }
        if m.resizable {
            ui.separator();
            ui.label(theme::caption("Resize the real window"));
            for (w, h) in SIZE_PRESETS {
                if ui.button(format!("{w} × {h}")).clicked() {
                    pick = Some((w, h));
                    ui.close_menu();
                }
            }
            if let Some(note) = m.resize_note {
                ui.set_max_width(300.0);
                ui.add(egui::Label::new(theme::caption(note)).wrap(true));
            }
        } else if let Some(note) = m.resize_note {
            ui.separator();
            ui.label(theme::caption("Resize the real window"));
            ui.set_max_width(300.0);
            ui.add(egui::Label::new(theme::body_muted(note)).wrap(true));
        }
    })
    .response
    .on_hover_text("Refresh and size options for this window");
    (pick, toggle, readable, switch)
}

/// Shown over an elevated window's capture when RSOverlay isn't elevated:
/// Windows (UIPI) drops our input, so say so instead of failing silently.
fn uac_banner(ui: &egui::Ui, content: egui::Rect) {
    let w = (content.width() - 40.0).min(720.0);
    let r = egui::Rect::from_min_size(egui::pos2(content.center().x - w / 2.0, content.top() + 20.0), egui::vec2(w, 92.0));
    let p = ui.painter();
    p.rect_filled(r, 14.0, theme::scrim(230));
    p.rect_stroke(r, 14.0, egui::Stroke::new(1.5_f32, theme::DANGER));
    p.text(r.center_top() + egui::vec2(0.0, 26.0), egui::Align2::CENTER_CENTER,
        "This window is running as administrator",
        egui::FontId::proportional(theme::SIZE_CARD_TITLE), theme::DANGER);
    p.text(r.center_top() + egui::vec2(0.0, 58.0), egui::Align2::CENTER_CENTER,
        "Windows (UAC) blocks VR input to it — use your PC's mouse/keyboard,",
        egui::FontId::proportional(theme::SIZE_BODY), theme::fg_primary());
    p.text(r.center_top() + egui::vec2(0.0, 78.0), egui::Align2::CENTER_CENTER,
        "or enable Settings → Administrator → Run as administrator.",
        egui::FontId::proportional(theme::SIZE_BODY), theme::fg_muted());
}

/// The controls every floating panel carries (windows, widgets, the
/// dashboard; not the keyboard): dock target + close. Call inside a
/// right-to-left layout. `pinned`: show the Pin pill (stays up when the Windows button hides the rest;
/// `None` = not applicable). Returns (dock request, close, pin toggled).
pub fn dock_controls(ui: &mut egui::Ui, attach: Attach, pinned: Option<bool>, accent: egui::Color32) -> (Option<Attach>, bool, bool) {
    dock_controls_with(ui, attach, pinned, PIN_TIPS_WINDOW, accent)
}

/// Pin tooltips (pinned, not pinned) for a window / widget.
pub const PIN_TIPS_WINDOW: (&str, &str) = (
    "Pinned: stays visible when the wrist Windows button hides your windows. Click to unpin.",
    "Pin to keep this one visible when the wrist Windows button hides your windows.",
);
/// Pin tooltips for the dashboard.
pub const PIN_TIPS_DASHBOARD: (&str, &str) = (
    "Pinned: the dashboard reopens right here instead of in front of you. Click to unpin.",
    "Pin to have the dashboard reopen right here instead of in front of you.",
);

/// [`dock_controls`] with the Pin pill's own tooltips (pinned, unpinned).
pub fn dock_controls_with(ui: &mut egui::Ui, attach: Attach, pinned: Option<bool>, tips: (&str, &str), accent: egui::Color32) -> (Option<Attach>, bool, bool) {
    let mut out = (None, false, false);
    if pill(ui, "✕", false, theme::DANGER).on_hover_text("Close").clicked() {
        out.1 = true;
    }
    ui.add_space(8.0);
    if let Some(on) = pinned {
        let tip = if on { tips.0 } else { tips.1 };
        if pill(ui, if on { "Pinned" } else { "Pin" }, on, accent).on_hover_text(tip).clicked() {
            out.2 = true;
        }
        ui.add_space(8.0);
    }
    for a in Attach::ALL.into_iter().rev() {
        if pill(ui, a.label(), attach == a, accent).on_hover_text(format!("Dock to {}", a.label())).clicked() && attach != a {
            out.0 = Some(a);
        }
    }
    ui.label(theme::caption("Dock"));
    out
}

/// Shown on a panel that's edge-docked to others. Returns clicked.
pub fn unlink_pill(ui: &mut egui::Ui, accent: egui::Color32) -> bool {
    pill(ui, "Unlink", true, accent)
        .on_hover_text("Docked to the panels beside it — they move together. Unlink to move this one alone.")
        .clicked()
}

pub fn pill(ui: &mut egui::Ui, text: &str, on: bool, accent: egui::Color32) -> egui::Response {
    let glyph = crate::glyphs::Glyph::from_label(text);
    let font = egui::FontId::proportional(theme::SIZE_CAPTION + 2.0);
    let galley = ui.painter().layout_no_wrap(if glyph.is_some() { String::new() } else { text.to_string() }, font, theme::fg_primary());
    let size = egui::vec2(if glyph.is_some() { 34.0 } else { galley.size().x + 24.0 }, 34.0);
    let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::click());
    let hover = motion::toggle(ui.ctx(), resp.id, resp.hovered(), motion::FAST);
    let sel = motion::toggle(ui.ctx(), resp.id.with("on"), on, motion::MEDIUM);
    let base = motion::mix(crate::theme::bg_raised(), crate::theme::bg_hover(), hover);
    ui.painter().rect_filled(rect, 17.0, motion::mix(base, accent.gamma_multiply(0.25), sel));
    let color = motion::mix(theme::fg_muted(), if on { accent } else { theme::fg_primary() }, sel.max(hover));
    match glyph {
        Some(g) => crate::glyphs::draw(ui.painter(), g, rect.center(), 14.0, color),
        None => ui.painter().galley(rect.center() - galley.size() / 2.0, galley, color),
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// The largest `aspect` (w/h) box inside `max_w` × `max_h`.
pub fn fit(aspect: f32, max_w: f32, max_h: f32) -> (f32, f32) {
    if max_h * aspect <= max_w {
        (max_h * aspect, max_h)
    } else {
        (max_w, max_w / aspect)
    }
}

/// Linux: the button that opens the desktop's own "what to share" dialog,
/// and what it last said.
fn share_row(ui: &mut egui::Ui, sources: &mut SourcePicker, accent: egui::Color32) {
    ui.horizontal(|ui| {
        let label = if sources.share_busy { "Waiting for your desktop…" } else { "Share a screen or window…" };
        if pill(ui, label, false, accent)
            .on_hover_text("Your desktop asks what to share (a screen or a window). RSOverlay remembers screens, so they come back next time without asking.")
            .clicked()
            && !sources.share_busy
        {
            sources.share_request = true;
        }
        if !sources.share_note.is_empty() && sources.share_note != "cancelled" {
            ui.label(theme::body_muted(&sources.share_note));
        }
    });
}

/// Desktop-picker tile height: a preview area plus a caption row.
const TILE_H: f32 = 190.0;

/// VR Desktop page: every capturable window + monitor as a big tile;
/// clicking one requests it as a floating window overlay.
pub fn source_grid(ui: &mut egui::Ui, sources: &mut SourcePicker, open: &[CaptureSource], accent: egui::Color32) {
    if let Some((_, title)) = sources.replace.clone() {
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(format!("Pick what the “{title}” panel shows instead")).color(accent).size(theme::SIZE_BODY));
            if pill(ui, "Cancel", false, accent).on_hover_text("Keep that panel as it is; picks open new panels again").clicked() {
                sources.replace = None;
            }
        });
    } else {
        ui.label(theme::body_muted("Pick a window or monitor — it opens floating in front of you. Grip to carry it, dock it from its toolbar."));
    }
    ui.add_space(theme::GUTTER);
    if sources.share_portal {
        share_row(ui, sources, accent);
        ui.add_space(theme::GUTTER);
    }
    if sources.choices.is_empty() {
        let hint = if sources.share_portal { "Nothing is shared yet: press the button above and pick a screen or window." } else { "looking for windows…" };
        ui.label(theme::body_muted(hint));
        return;
    }
    let cols = 3usize;
    let gap = theme::GUTTER;
    let w = (ui.available_width() - gap * (cols as f32 - 1.0)) / cols as f32;
    ui.horizontal(|ui| {
        ui.add(egui::TextEdit::singleline(&mut sources.filter).hint_text("Filter windows…").desired_width(320.0));
        if !sources.filter.is_empty() && pill(ui, "✕", false, accent).on_hover_text("Clear").clicked() {
            sources.filter.clear();
        }
        let monitors = sources.choices.iter().filter(|s| matches!(s, CaptureSource::Monitor(_))).count();
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if !sources.hidden_apps.is_empty() {
                let label = if sources.show_hidden { "Hide hidden".to_string() } else { format!("Show hidden ({})", sources.hidden_apps.len()) };
                if pill(ui, &label, sources.show_hidden, accent)
                    .on_hover_text("Apps you hid from this list: show them again to open or unhide one")
                    .clicked()
                {
                    sources.show_hidden = !sources.show_hidden;
                }
            }
            if monitors > 1
                && pill(ui, "All monitors", false, accent)
                    .on_hover_text("Open every monitor at once, arranged in an arc around you (left to right as on your desk)")
                    .clicked()
            {
                sources.wall_request = true;
            }
            if monitors > 0
                && pill(ui, "Big screen", false, accent)
                    .on_hover_text("Your main monitor as one large curved screen in front of you, pinned")
                    .clicked()
            {
                sources.big_screen_request = true;
            }
        });
    });
    ui.add_space(theme::GUTTER);
    let needle = sources.filter.trim().to_lowercase();
    // Snapshots: the grid below needs `sources` mutably.
    let (apps, hidden_apps, show_hidden) = (sources.apps.clone(), sources.hidden_apps.clone(), sources.show_hidden);
    let app_of = |s: &CaptureSource| match s {
        CaptureSource::Window { hwnd, .. } => apps.get(hwnd).cloned(),
        _ => None,
    };
    let is_hidden = |s: &CaptureSource| app_of(s).is_some_and(|a| hidden_apps.contains(&a));
    let choices: Vec<CaptureSource> = sources
        .choices
        .iter()
        .filter(|s| needle.is_empty() || s.label().to_lowercase().contains(&needle))
        .filter(|s| show_hidden || !is_hidden(s))
        .cloned()
        .collect();
    // (tile, hide / unhide) asked for this frame.
    let mut toggle_app: Option<String> = None;
    if !needle.is_empty() {
        ui.label(egui::RichText::new(format!("{} of {}", choices.len(), sources.choices.len())).size(theme::SIZE_CAPTION + 1.0).color(theme::fg_muted()));
        ui.add_space(6.0);
    }
    for row in choices.chunks(cols) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            for src in row {
                let is_open = open.contains(src);
                let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, TILE_H), egui::Sense::click());
                let hover = motion::toggle(ui.ctx(), resp.id, resp.hovered(), motion::FAST);
                let fill = motion::mix(theme::bg_card(), crate::theme::bg_hover(), hover);
                ui.painter().rect_filled(rect, 14.0, fill);
                if is_open {
                    ui.painter().rect_stroke(rect, 14.0, egui::Stroke::new(1.5_f32, accent));
                }
                // Preview on top, icon + title along the bottom.
                let preview = egui::Rect::from_min_max(rect.min + egui::vec2(10.0, 10.0), egui::pos2(rect.right() - 10.0, rect.bottom() - 52.0));
                let caption = rect.left_bottom() + egui::vec2(0.0, -26.0);
                let icon_r = egui::Rect::from_center_size(caption + egui::vec2(28.0, 0.0), egui::vec2(26.0, 26.0));
                ui.painter().rect_filled(preview, 10.0, theme::bg_root());
                let label = match src {
                    CaptureSource::Monitor(i) => {
                        let tint = if is_open { accent } else { theme::fg_muted() };
                        crate::icons::icon(crate::icons::MONITOR, 48.0, tint)
                            .paint_at(ui, egui::Rect::from_center_size(preview.center(), egui::vec2(48.0, 48.0)));
                        crate::icons::icon(crate::icons::MONITOR, 22.0, tint).paint_at(ui, icon_r.shrink(2.0));
                        crate::views::monitor_label(*i)
                    }
                    CaptureSource::Window { hwnd, title } => {
                        let icon = sources.icon_texture(ui.ctx(), *hwnd);
                        match sources.thumb_texture(ui.ctx(), *hwnd) {
                            Some((id, size)) => {
                                let (tw, th) = fit(size.x / size.y.max(1.0), preview.width(), preview.height());
                                let r = egui::Rect::from_center_size(preview.center(), egui::vec2(tw, th));
                                egui::Image::new((id, r.size())).rounding(8.0).paint_at(ui, r);
                            }
                            // Minimised / not captured yet: the app icon, large.
                            None => match icon {
                                Some(id) => egui::Image::new((id, egui::vec2(48.0, 48.0)))
                                    .paint_at(ui, egui::Rect::from_center_size(preview.center(), egui::vec2(48.0, 48.0))),
                                None => crate::icons::icon(crate::icons::MONITOR, 48.0, theme::fg_faint())
                                    .paint_at(ui, egui::Rect::from_center_size(preview.center(), egui::vec2(48.0, 48.0))),
                            },
                        }
                        match icon {
                            Some(id) => egui::Image::new((id, icon_r.size())).paint_at(ui, icon_r),
                            None => crate::icons::icon(crate::icons::MONITOR, 22.0, theme::fg_muted()).paint_at(ui, icon_r.shrink(2.0)),
                        }
                        title.clone()
                    }
                };
                let painter = ui.painter_at(rect.shrink(10.0));
                // Titles carry symbols the font lacks (terminal spinners
                // like ◑ ✳) — drop those rather than draw empty boxes.
                let font = egui::FontId::proportional(theme::SIZE_BODY);
                let label: String = ui.fonts(|f| label.chars().filter(|c| f.has_glyph(&font, *c)).collect());
                painter.text(caption + egui::vec2(50.0, 0.0), egui::Align2::LEFT_CENTER,
                    shell_truncate(label.trim(), 28), font, theme::fg_primary());
                // Hide / unhide this app from the list (top-right of the tile).
                let mut hide_clicked = false;
                if let Some(app) = app_of(src) {
                    let hidden = hidden_apps.contains(&app);
                    if hidden || resp.hovered() {
                        let r = egui::Rect::from_min_size(egui::pos2(rect.right() - 86.0, rect.top() + 14.0), egui::vec2(72.0, 30.0));
                        let mut sub = ui.child_ui(r, egui::Layout::right_to_left(egui::Align::Center));
                        let tip = if hidden { format!("Show {app} in this list again") } else { format!("Hide every {app} window from this list") };
                        if pill(&mut sub, if hidden { "Unhide" } else { "Hide" }, hidden, accent).on_hover_text(tip).clicked() {
                            hide_clicked = true;
                            toggle_app = Some(app);
                        }
                    }
                }
                if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() && !is_open && !hide_clicked {
                    sources.request = Some(src.clone());
                }
            }
        });
        ui.add_space(gap);
    }
    if let Some(app) = toggle_app {
        match sources.hidden_apps.iter().position(|a| *a == app) {
            Some(i) => {
                sources.hidden_apps.remove(i);
            }
            None if sources.hidden_apps.len() < 100 => sources.hidden_apps.push(app),
            None => {}
        }
        if sources.hidden_apps.is_empty() {
            sources.show_hidden = false;
        }
    }
}

fn shell_truncate(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        None => s.to_string(),
        Some((i, _)) => format!("{}…", &s[..i]),
    }
}

#[cfg(test)]
mod crop_tests {
    use super::*;

    const ACCENT: egui::Color32 = egui::Color32::from_rgb(200, 90, 120);

    fn handle() -> MirrorHandle {
        // A window capture in the top-left 60% x 80% of its shared texture,
        // with the OS cursor at the middle of the window.
        let mut h = MirrorHandle::full(egui::TextureId::default(), 2000, 1000);
        h.uv = egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(0.6, 0.8));
        h.cursor = Some(egui::vec2(0.5, 0.5));
        h
    }

    #[test]
    fn the_typing_outline_follows_the_crop_and_goes_when_cropped_away() {
        let crop = CropRect { u0: 0.5, v0: 0.0, u1: 1.0, v1: 1.0 };
        let mut h = handle();
        // A focused window over the left 60% of a monitor: its right
        // tenth shows in the right-half crop, clipped at the crop's edge.
        h.focus = Some(egui::Rect::from_min_max(egui::pos2(0.0, 0.2), egui::pos2(0.6, 0.6)));
        let f = apply_crop(h, &crop).focus.unwrap();
        let close = |a: f32, b: f32| (a - b).abs() < 1e-5;
        assert!(close(f.min.x, 0.0) && close(f.max.x, 0.2) && close(f.min.y, 0.2) && close(f.max.y, 0.6), "{f:?}");
        h.focus = Some(egui::Rect::from_min_max(egui::pos2(0.0, 0.2), egui::pos2(0.4, 0.6)));
        assert_eq!(apply_crop(h, &crop).focus, None);
    }

    #[test]
    fn a_full_crop_leaves_the_handle_alone() {
        let h = apply_crop(handle(), &CropRect::FULL);
        assert_eq!((h.width, h.height, h.uv, h.cursor), (2000, 1000, handle().uv, handle().cursor));
    }

    #[test]
    fn a_crop_narrows_size_texture_window_and_cursor_to_its_part() {
        let crop = CropRect { u0: 0.25, v0: 0.5, u1: 0.75, v1: 1.0 };
        let h = apply_crop(handle(), &crop);
        assert_eq!((h.width, h.height), (1000, 500));
        // uv: half of the 0.6 x 0.8 region, from its middle.
        let close = |a: f32, b: f32| (a - b).abs() < 1e-5;
        assert!(close(h.uv.min.x, 0.15) && close(h.uv.max.x, 0.45) && close(h.uv.min.y, 0.4) && close(h.uv.max.y, 0.8), "{:?}", h.uv);
        // The cursor at the window's middle is on the crop's top edge, centred.
        let c = h.cursor.unwrap();
        assert!(close(c.x, 0.5) && close(c.y, 0.0), "{c:?}");
        // A cursor outside the crop isn't drawn.
        let mut away = handle();
        away.cursor = Some(egui::vec2(0.1, 0.1));
        assert_eq!(apply_crop(away, &crop).cursor, None);
    }

    /// One frame of `show` with `events`; returns what it reported.
    fn frame(ctx: &egui::Context, t: f64, events: Vec<egui::Event>, h: MirrorHandle, crop: CropView) -> WindowPanelAction {
        let raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280.0, 800.0))),
            time: Some(t),
            events,
            ..Default::default()
        };
        let mut act = None;
        let _ = ctx.run(raw, |ctx| {
            act = Some(show(ctx, "rekordbox", Some(h), Attach::World, false, None, false, 1.0, None, true, false, None, None, Some(crop), ACCENT));
        });
        act.unwrap()
    }

    #[test]
    fn a_laser_point_on_a_cropped_panel_is_a_pixel_of_the_real_window() {
        let ctx = egui::Context::default();
        let crop = CropRect { u0: 0.5, v0: 0.25, u1: 1.0, v1: 0.75 };
        let shown = apply_crop(MirrorHandle::full(egui::TextureId::default(), 2000, 1000), &crop);
        let act = frame(&ctx, 0.0, vec![], shown, CropView { crop, editing: false });
        let rect = act.image_rect.unwrap();
        // The drawn image keeps the crop's proportions (1000 x 500).
        assert!((rect.width() / rect.height() - 2.0).abs() < 0.01, "{rect:?}");
        // The middle of the drawn part is the middle of that part of the window.
        let local = ((rect.center().x - rect.left()) / rect.width(), (rect.center().y - rect.top()) / rect.height());
        assert_eq!(crop.to_source_px(local, 2000, 1000), (1500, 500));
        // Its top-left corner is the crop's top-left pixel.
        assert_eq!(crop.to_source_px((0.0, 0.0), 2000, 1000), (1000, 250));
    }

    #[test]
    fn dragging_in_crop_mode_draws_out_a_rectangle() {
        let ctx = egui::Context::default();
        let whole = MirrorHandle::full(egui::TextureId::default(), 1920, 1080);
        let view = CropView { crop: CropRect::FULL, editing: true };
        let rect = frame(&ctx, 0.0, vec![], whole, view).image_rect.unwrap();
        let at = |u: f32, v: f32| egui::pos2(rect.left() + u * rect.width(), rect.top() + v * rect.height());
        let press = |p| egui::Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() };
        let release = |p| egui::Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed: false, modifiers: Default::default() };
        let (a, b) = (at(0.2, 0.6), at(0.9, 0.8));
        let mut got = None;
        let steps = [
            vec![egui::Event::PointerMoved(a)],
            vec![press(a)],
            vec![egui::Event::PointerMoved(at(0.5, 0.7))],
            vec![egui::Event::PointerMoved(b)],
            vec![release(b)],
            vec![],
        ];
        for (i, events) in steps.into_iter().enumerate() {
            let act = frame(&ctx, 0.1 * (i + 1) as f64, events, whole, view);
            got = got.or(act.crop_set);
        }
        let c = got.expect("a crop came out of the drag");
        let close = |a: f32, b: f32| (a - b).abs() < 0.02;
        assert!(close(c.u0, 0.2) && close(c.v0, 0.6) && close(c.u1, 0.9) && close(c.v1, 0.8), "{c:?}");
    }

    #[test]
    fn crop_mode_has_its_own_bar_and_the_toolbar_has_a_crop_pill() {
        let ctx = egui::Context::default();
        let whole = MirrorHandle::full(egui::TextureId::default(), 1920, 1080);
        // No click, no request.
        let act = frame(&ctx, 0.0, vec![], whole, CropView { crop: CropRect::FULL, editing: true });
        assert!(!act.crop_done && !act.crop_reset && act.crop_set.is_none());
        let act = frame(&ctx, 0.1, vec![], whole, CropView { crop: CropRect::FULL, editing: false });
        assert!(!act.crop_start);
    }
}
