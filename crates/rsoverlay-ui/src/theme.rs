//! Visual tokens. One source of truth so every card looks like it came from
//! the same product.
//!
//! Direction: RSOverlay's own. Calm, work-first and flat on AMOLED
//! black: neutral graphite surfaces with hairline borders (no glows,
//! sheens or shadows), Inter throughout with medium-weight display
//! type, sentence-case labels, and the rose accent as the signature,
//! marking where you are (selected item, page-title rule), never
//! decoration.

use egui::Color32;

/// Colour theme (Settings › Appearance). One global mode for every panel;
/// each egui context re-applies its style when it changes ([`sync`]).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    /// Follow the operating system: dark → AMOLED, light → Light. The
    /// default.
    #[default]
    System,
    /// Everything true black (unlit OLED pixels), told apart by
    /// hairlines, not grey fills.
    Amoled,
    /// Black background, graphite cards and controls.
    Dark,
    /// Light grey background, white cards, dark text.
    Light,
}

impl Mode {
    pub const ALL: [Mode; 4] = [Mode::System, Mode::Amoled, Mode::Dark, Mode::Light];

    /// As saved in the config ("system" / "amoled" / "dark" / "light").
    pub fn key(self) -> &'static str {
        match self {
            Mode::System => "system",
            Mode::Amoled => "amoled",
            Mode::Dark => "dark",
            Mode::Light => "light",
        }
    }

    pub fn from_key(s: &str) -> Self {
        Self::ALL.into_iter().find(|m| m.key() == s).unwrap_or_default()
    }

    pub fn label(self) -> &'static str {
        match self {
            Mode::System => "System",
            Mode::Amoled => "AMOLED",
            Mode::Dark => "Dark",
            Mode::Light => "Light",
        }
    }
}

/// Every surface and text colour of one mode.
pub struct Palette {
    pub root: Color32,
    pub card: Color32,
    pub raised: Color32,
    pub hover: Color32,
    pub active: Color32,
    pub stroke: Color32,
    pub fg: Color32,
    pub muted: Color32,
    pub faint: Color32,
    /// VR keyboard: key tops and their legends.
    pub key: Color32,
    pub legend: Color32,
}

const AMOLED: Palette = Palette {
    root: Color32::from_rgb(0x00, 0x00, 0x00),
    card: Color32::from_rgb(0x00, 0x00, 0x00),
    raised: Color32::from_rgb(0x0E, 0x0E, 0x10),
    hover: Color32::from_rgb(0x1A, 0x1A, 0x1E),
    active: Color32::from_rgb(0x25, 0x25, 0x2A),
    stroke: Color32::from_rgb(0x24, 0x24, 0x28),
    fg: Color32::from_rgb(0xF2, 0xF2, 0xF4),
    muted: Color32::from_rgb(0x9C, 0x9C, 0xA6),
    faint: Color32::from_rgb(0x5A, 0x5A, 0x62),
    key: Color32::from_rgb(0x00, 0x00, 0x00),
    legend: Color32::from_rgb(0xC9, 0xC9, 0xCE),
};

const DARK: Palette = Palette {
    root: Color32::from_rgb(0x00, 0x00, 0x00),
    card: Color32::from_rgb(0x12, 0x12, 0x14),
    raised: Color32::from_rgb(0x1C, 0x1C, 0x1F),
    hover: Color32::from_rgb(0x27, 0x27, 0x2B),
    active: Color32::from_rgb(0x32, 0x32, 0x37),
    stroke: Color32::from_rgb(0x25, 0x25, 0x29),
    fg: Color32::from_rgb(0xF2, 0xF2, 0xF4),
    muted: Color32::from_rgb(0x9C, 0x9C, 0xA6),
    faint: Color32::from_rgb(0x5A, 0x5A, 0x62),
    key: Color32::from_rgb(0x16, 0x16, 0x19),
    legend: Color32::from_rgb(0xD4, 0xD4, 0xD9),
};

const LIGHT: Palette = Palette {
    root: Color32::from_rgb(0xF3, 0xF3, 0xF5),
    card: Color32::from_rgb(0xFF, 0xFF, 0xFF),
    raised: Color32::from_rgb(0xEA, 0xEA, 0xEE),
    hover: Color32::from_rgb(0xDE, 0xDE, 0xE3),
    active: Color32::from_rgb(0xD2, 0xD2, 0xD8),
    stroke: Color32::from_rgb(0xD6, 0xD6, 0xDC),
    fg: Color32::from_rgb(0x16, 0x16, 0x1A),
    muted: Color32::from_rgb(0x5E, 0x5E, 0x68),
    faint: Color32::from_rgb(0xA4, 0xA4, 0xAC),
    key: Color32::from_rgb(0xFF, 0xFF, 0xFF),
    legend: Color32::from_rgb(0x2A, 0x2A, 0x30),
};

use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

static MODE: AtomicU8 = AtomicU8::new(0);
/// The OS uses a light theme (kept fresh by [`watch_system`]).
static SYSTEM_LIGHT: AtomicBool = AtomicBool::new(false);

/// Switch every panel to `m` (each picks it up on its next frame).
pub fn set_mode(m: Mode) {
    MODE.store(m as u8, Ordering::Relaxed);
}

/// The chosen theme (may be [`Mode::System`]).
pub fn mode() -> Mode {
    match MODE.load(Ordering::Relaxed) {
        1 => Mode::Amoled,
        2 => Mode::Dark,
        3 => Mode::Light,
        _ => Mode::System,
    }
}

/// The theme being drawn: System resolved to AMOLED or Light.
pub fn effective() -> Mode {
    match mode() {
        Mode::System if SYSTEM_LIGHT.load(Ordering::Relaxed) => Mode::Light,
        Mode::System => Mode::Amoled,
        m => m,
    }
}

/// Keep [`SYSTEM_LIGHT`] in step with the OS: one small thread, a check
/// every 2 s (a registry read on Windows), so switching the system theme
/// switches RSOverlay live.
fn watch_system() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        SYSTEM_LIGHT.store(rsoverlay_core::os_theme::prefers_light().unwrap_or(false), Ordering::Relaxed);
        let _ = std::thread::Builder::new().name("os-theme".into()).spawn(|| loop {
            std::thread::sleep(std::time::Duration::from_secs(2));
            SYSTEM_LIGHT.store(rsoverlay_core::os_theme::prefers_light().unwrap_or(false), Ordering::Relaxed);
        });
    });
}

pub fn palette() -> &'static Palette {
    match effective() {
        Mode::Dark => &DARK,
        Mode::Light => &LIGHT,
        _ => &AMOLED,
    }
}

/// Window / panel background.
pub fn bg_root() -> Color32 {
    palette().root
}
/// Cards, sidebar, panels.
pub fn bg_card() -> Color32 {
    palette().card
}
/// Controls on a card (buttons, inputs, slider rails).
pub fn bg_raised() -> Color32 {
    palette().raised
}
pub fn bg_hover() -> Color32 {
    palette().hover
}
pub fn bg_active() -> Color32 {
    palette().active
}
/// Hairline border on every surface.
pub fn stroke_card() -> Color32 {
    palette().stroke
}
pub fn fg_primary() -> Color32 {
    palette().fg
}
pub fn fg_muted() -> Color32 {
    palette().muted
}
/// Quieter than muted: disabled glyphs, placeholder text.
pub fn fg_faint() -> Color32 {
    palette().faint
}

/// A tint laid over pictures and fades so the theme's text stays
/// readable: black in the dark modes, white in Light. `a`: 0..255.
pub fn scrim(a: u8) -> Color32 {
    match effective() {
        Mode::Light => Color32::from_rgba_premultiplied(a, a, a, a),
        _ => Color32::from_black_alpha(a),
    }
}
/// Default accent (rose), overridden at runtime by the Appearance card.
pub const ACCENT: Color32 = Color32::from_rgb(0xE8, 0x8F, 0xA2);
/// Warning state (low battery). A true red, apart from every accent.
pub const DANGER: Color32 = Color32::from_rgb(0xE5, 0x53, 0x4B);
/// Charging mark (battery rows).
pub const CHARGING: Color32 = Color32::from_rgb(0x5C, 0xD6, 0x7A);

/// Accent choices offered in the Appearance picker: muted tones.
pub const ACCENT_PRESETS: &[(&str, Color32)] = &[
    ("rose",    Color32::from_rgb(0xE8, 0x8F, 0xA2)),
    ("clay",    Color32::from_rgb(0xD9, 0x77, 0x57)),
    ("kraft",   Color32::from_rgb(0xD4, 0xA2, 0x7F)),
    ("olive",   Color32::from_rgb(0x9A, 0xAE, 0x7A)),
    ("sky",     Color32::from_rgb(0x6A, 0x9B, 0xCC)),
    ("heather", Color32::from_rgb(0xA8, 0x95, 0xD0)),
    ("white",   Color32::from_rgb(0xF2, 0xF2, 0xF4)),
];

pub const RADIUS_CARD: f32 = 14.0;
pub const RADIUS_CONTROL: f32 = 10.0;
pub const RADIUS_PILL: f32 = 14.0;
pub const RADIUS_CHIP: f32 = 6.0;

pub const PAD_CARD_H: f32 = 20.0;
pub const PAD_CARD_V: f32 = 18.0;

pub const GUTTER: f32 = 14.0;

pub const SIZE_HEADLINE: f32 = 40.0;
pub const SIZE_CARD_TITLE: f32 = 16.0;
pub const SIZE_BODY: f32 = 15.0;
pub const SIZE_CAPTION: f32 = 12.0;

/// Display type: page titles, the wordmark, the clock (Inter medium).
pub fn display(size: f32) -> egui::FontId {
    medium(size)
}

/// Medium-weight Inter: card titles, selected items, display type.
pub fn medium(size: f32) -> egui::FontId {
    egui::FontId::new(size, egui::FontFamily::Name("medium".into()))
}

fn install_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    for (name, bytes) in [
        ("inter", &include_bytes!("fonts/Inter-Regular.ttf")[..]),
        ("inter-medium", &include_bytes!("fonts/Inter-Medium.ttf")[..]),
    ] {
        fonts.font_data.insert(name.into(), egui::FontData::from_static(bytes));
    }
    // egui's bundled fonts stay on as fallbacks (symbols, emoji).
    let fallback = fonts.families[&egui::FontFamily::Proportional].clone();
    fonts.families.get_mut(&egui::FontFamily::Proportional).unwrap().insert(0, "inter".into());
    let mut chain = vec!["inter-medium".to_string()];
    chain.extend(fallback.iter().cloned());
    fonts.families.insert(egui::FontFamily::Name("medium".into()), chain);
    // Last: the system's fonts for other scripts.
    for f in crate::sysfonts::fallbacks() {
        let mut data = egui::FontData::from_static(f.bytes);
        data.index = f.index;
        fonts.font_data.insert(f.name.clone(), data);
        for family in fonts.families.values_mut() {
            family.push(f.name.clone());
        }
    }
    ctx.set_fonts(fonts);
}

fn mode_id() -> egui::Id {
    egui::Id::new("rsoverlay-theme-mode")
}

/// Install the base style on the egui context once at startup.
pub fn install(ctx: &egui::Context) {
    install_fonts(ctx);
    apply_style(ctx);
}

/// Re-apply the colours if the theme changed since this context last
/// drew (call before each frame).
pub fn sync(ctx: &egui::Context) {
    if mode() == Mode::System {
        watch_system();
    }
    let m = effective();
    if ctx.data(|d| d.get_temp::<u8>(mode_id())) != Some(m as u8) {
        apply_style(ctx);
    }
}

fn apply_style(ctx: &egui::Context) {
    if mode() == Mode::System {
        watch_system();
    }
    let m = effective();
    ctx.data_mut(|d| d.insert_temp(mode_id(), m as u8));
    let mut style = (*ctx.style()).clone();
    // Start from egui's own light / dark set (selection, hyperlinks,
    // text cursor), then put ours on top.
    style.visuals = if m == Mode::Light { egui::Visuals::light() } else { egui::Visuals::dark() };
    style.visuals.override_text_color = Some(fg_primary());
    style.visuals.panel_fill = bg_root();
    style.visuals.window_fill = bg_root();
    style.visuals.window_stroke = egui::Stroke::new(1.0_f32, stroke_card());
    style.visuals.window_rounding = egui::Rounding::same(RADIUS_CONTROL);
    // Shadows band in the SteamVR compositor; hairlines carry depth.
    style.visuals.popup_shadow = egui::epaint::Shadow::NONE;
    style.visuals.window_shadow = egui::epaint::Shadow::NONE;
    // Text fields + slider rails: one step above the card so inputs read
    // as inputs.
    style.visuals.extreme_bg_color = bg_raised();
    style.visuals.widgets.noninteractive.bg_fill = bg_card();
    style.visuals.widgets.noninteractive.bg_stroke = egui::Stroke::new(1.0_f32, stroke_card());
    style.spacing.item_spacing = egui::vec2(GUTTER, 8.0);
    // Scrollbar: wide enough and bright enough to actually read against
    // AMOLED-true-black. Default egui scrollbars disappear on #000.
    style.spacing.scroll.bar_width = 10.0;
    style.spacing.scroll.bar_inner_margin = 4.0;
    style.spacing.scroll.bar_outer_margin = 2.0;
    style.spacing.scroll.handle_min_length = 32.0;
    // Controls: raised fills with a hairline edge.
    for (w, fill) in [
        (&mut style.visuals.widgets.inactive, bg_raised()),
        (&mut style.visuals.widgets.hovered, bg_hover()),
        (&mut style.visuals.widgets.active, bg_active()),
    ] {
        w.bg_fill = fill;
        w.weak_bg_fill = fill;
        w.bg_stroke = egui::Stroke::new(1.0_f32, stroke_card());
        w.rounding = egui::Rounding::same(RADIUS_CONTROL);
        w.expansion = 0.0;
    }
    style.visuals.widgets.inactive.fg_stroke.color = fg_primary();
    // Tooltips name every icon. A laser never holds perfectly still, so
    // "only when still" would mean "never" in VR.
    style.interaction.show_tooltips_only_when_still = false;
    style.interaction.tooltip_delay = 0.25;
    // VR hit targets: lasers jitter, so every control gets real height.
    style.spacing.interact_size.y = 30.0;
    style.spacing.button_padding = egui::vec2(12.0, 6.0);
    ctx.set_style(style);
}

/// A card frame: black, hairline edge.
pub fn card() -> egui::Frame {
    egui::Frame::none()
        .fill(bg_card())
        .stroke(egui::Stroke::new(1.0_f32, stroke_card()))
        .rounding(RADIUS_CARD)
        .inner_margin(egui::Margin::symmetric(PAD_CARD_H, PAD_CARD_V))
}

/// A faint veil (white on the dark modes, black on Light), as a
/// premultiplied colour built directly.
/// `Color32::from_white_alpha` builds in *linear* light and gamma-encodes
/// it, so a "3 %" veil lands near 20 % grey, far too bright on AMOLED
/// black. `veil(8)` really is ~3 %.
pub fn veil(level: u8) -> egui::Color32 {
    match effective() {
        Mode::Light => egui::Color32::from_rgba_premultiplied(0, 0, 0, level),
        _ => egui::Color32::from_rgba_premultiplied(level, level, level, level),
    }
}

/// A free-standing panel surface (VR dashboard, wrist rows, widgets,
/// keyboard): true black body, one warm hairline. Nothing else.
pub fn surface(p: &egui::Painter, r: egui::Rect, radius: f32) {
    mark_hit_area(p.ctx(), r);
    p.rect_filled(r, radius, bg_root());
    p.rect_stroke(r, radius, egui::Stroke::new(1.0_f32, stroke_card()));
}

/// A card frame with the pill radius — used for toasts.
pub fn pill() -> egui::Frame {
    egui::Frame::none()
        .fill(bg_card())
        .stroke(egui::Stroke::new(1.0_f32, stroke_card()))
        .rounding(RADIUS_PILL)
        .inner_margin(egui::Margin::symmetric(14.0, 10.0))
}

/// Section label: small, muted, sentence case (no shouting caps).
pub fn caption(text: &str) -> egui::RichText {
    egui::RichText::new(text).size(SIZE_CAPTION + 1.0).color(fg_muted())
}

/// Card title: medium-weight sans.
pub fn card_title(text: &str) -> egui::RichText {
    egui::RichText::new(text).font(medium(SIZE_CARD_TITLE)).color(fg_primary())
}

pub fn body(text: &str) -> egui::RichText {
    egui::RichText::new(text).size(SIZE_BODY).color(fg_primary())
}

pub fn body_muted(text: &str) -> egui::RichText {
    egui::RichText::new(text).size(SIZE_BODY).color(fg_muted())
}

pub fn headline(text: &str) -> egui::RichText {
    egui::RichText::new(text).font(display(SIZE_HEADLINE)).color(fg_primary())
}

pub fn accent_dot_for(c: Color32) -> egui::RichText {
    egui::RichText::new("●").color(c)
}

/// Size the next slider in a `label · slider · value` row to the room
/// left after the label, so rows never push a card past its column.
pub fn fit_slider(ui: &mut egui::Ui) {
    let room = ui.available_width() - 72.0 - ui.spacing().item_spacing.x;
    ui.spacing_mut().slider_width = room.clamp(40.0, 220.0);
}

fn hit_id() -> egui::Id {
    egui::Id::new("rsoverlay-hit-areas")
}

/// Record a visible surface this frame: in VR the laser only catches
/// these (SteamVR intersection mask), so empty space between the
/// wrist's rows or around a panel's rounded card lets it pass through
/// to what's behind.
pub fn mark_hit_area(ctx: &egui::Context, r: egui::Rect) {
    ctx.data_mut(|d| d.get_temp_mut_or_default::<Vec<egui::Rect>>(hit_id()).push(r));
}

/// This frame's hit areas (points), cleared for the next frame.
pub fn take_hit_areas(ctx: &egui::Context) -> Vec<egui::Rect> {
    ctx.data_mut(|d| std::mem::take(d.get_temp_mut_or_default::<Vec<egui::Rect>>(hit_id())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_follows_the_os_and_saved_keys_round_trip() {
        for m in Mode::ALL {
            assert_eq!(Mode::from_key(m.key()), m);
        }
        assert_eq!(Mode::from_key("nonsense"), Mode::System);
        set_mode(Mode::System);
        SYSTEM_LIGHT.store(false, Ordering::Relaxed);
        assert_eq!(effective(), Mode::Amoled, "dark system: AMOLED");
        SYSTEM_LIGHT.store(true, Ordering::Relaxed);
        assert_eq!(effective(), Mode::Light);
        assert_eq!(palette().card, LIGHT.card);
        set_mode(Mode::Dark);
        assert_eq!(effective(), Mode::Dark, "a fixed choice ignores the system");
        set_mode(Mode::System);
    }
}
