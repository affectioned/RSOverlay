//! Wrist toolbar — the always-there VR control centre, laid out as the
//! stacked rows XSOverlay users know (our own look and icons). Every
//! button carries a visible label, so nothing has to be learned by
//! trial and error.
//!
//! Compact by default: the four everyday actions + More, the clock with
//! media, and device batteries. What compact shows is user-editable
//! (Settings → Wrist toolbar, [`compact`] bits). More reveals the rest
//! (all actions, layout slots, views); the choice persists. Expanded:
//!
//! ```text
//! ╭─────────────────────────────────────────────────╮
//! │  ＋   ↻   ⌨   ▦   🗀   ⚙   🗑                    │  actions
//! │ Add Recenter Keyboard Dashboard Layouts …       │
//! ╰─────────────────────────────────────────────────╯
//!    ╭ ‹ Slot 1 › ──────── ★  💾  ⇥  🗑 ╮              layouts
//!    ╭ 10:42 PM          ┃ ◈    ♫    ▮▮▮ ╮            clock + views
//!    │ Tue 24/11/2026 · 00:43:19           │
//!    │ ♪ Song — Artist          ‹ ⏯ ›     │            media
//!    ╰────────────────────────────────────╯
//!           [HMD 82% · 1h40]  [L 64%]  [R 71%]        devices
//! ```

use crate::battery::BatteryReading;
use crate::icons::{self, icon};
use crate::layouts_page::LayoutAction;
use crate::shell::Page;
use crate::{locale, motion, theme};
use chrono::Local;

/// Bits of the compact-wrist mask (`VrCfg::wrist_compact`).
pub mod compact {
    /// Action names, bit i = action i (shared with the full-toolbar mask).
    pub const ACTION_NAMES: [&str; 10] = ["Add", "Recenter", "Keyboard", "Dashboard", "Layouts", "Settings", "Close all", "Focus", "Windows", "Mic"];
    /// Number of action buttons (bit i of the full-toolbar mask).
    pub const ACTIONS: usize = ACTION_NAMES.len();
    /// Every action bit of the full-toolbar mask.
    pub const ALL_ACTIONS: u16 = 0x3FF;
    /// Full toolbar default: Add … Settings + Windows + Mic; Close all
    /// and Focus opt-in.
    pub const DEFAULT_ACTIONS: u16 = 0x33F;
    /// Index of the Windows action.
    pub const WINDOWS_ACTION: usize = 8;
    /// Index of the Mic (mute / push-to-talk) action.
    pub const MIC_ACTION: usize = 9;
    /// Compact-mask bit of action `i`: bits 0..7 for the first eight
    /// (older configs), later actions after the module bits.
    pub const fn action_bit(i: usize) -> u32 {
        if i < 8 {
            1 << i
        } else {
            1 << (20 + i - 8)
        }
    }
    pub const CLOCK: u32 = 1 << 8;
    pub const MEDIA: u32 = 1 << 9;
    pub const BATTERY: u32 = 1 << 10;
    pub const LAYOUTS: u32 = 1 << 11;
    /// Retired: the Windows / Media / Stats views box (it doubled the
    /// Windows button, the music row and the Stats pop-out; tester: it
    /// didn't fit). Kept so old configs keep their other bits.
    pub const VIEWS: u32 = 1 << 12;
    /// Session timer line under the clock.
    pub const TIMER: u32 = 1 << 13;
    /// Status chips (one row, each its own module).
    pub const PERF: u32 = 1 << 14;
    pub const RAM: u32 = 1 << 15;
    pub const ALERTS: u32 = 1 << 16;
    pub const VRAM: u32 = 1 << 17;
    /// SteamVR frame rate vs refresh + reprojection.
    pub const VR_FPS: u32 = 1 << 18;
    /// CPU + GPU frame time vs the frame budget.
    pub const FRAME: u32 = 1 << 19;
    /// Session stats: cable turns, distance walked, dropped / reprojected
    /// frames (high bits: the action bits grow up from 20).
    pub const TURNS: u32 = 1 << 28;
    pub const WALKED: u32 = 1 << 29;
    pub const FRAMES: u32 = 1 << 30;
    /// Non-action sections, in settings order.
    pub const SECTIONS: &[(u32, &str)] = &[
        (CLOCK, "Clock"),
        (TIMER, "Session timer"),
        (BATTERY, "Batteries"),
        (MEDIA, "Media"),
        (LAYOUTS, "Layout slots"),
    ];
    /// Status-chip modules, in row order.
    pub const CHIPS: &[(u32, &str)] = &[(VR_FPS, "VR FPS"), (FRAME, "Frame time"), (PERF, "CPU / GPU"), (VRAM, "VRAM"), (RAM, "RAM"), (ALERTS, "Alerts"), (TURNS, "Cable turns"), (WALKED, "Distance walked"), (FRAMES, "Dropped frames")];
    /// The session-stat chips (held to reset).
    pub const SESSION: [u32; 3] = [TURNS, WALKED, FRAMES];
    /// Compact action order: reach order, everyday four first.
    pub const ORDER: [usize; ACTIONS] = [3, 8, 2, 9, 0, 1, 7, 4, 5, 6];
}

/// Everything the wrist shows, gathered by DevView.
pub struct WristData<'a> {
    pub batteries: &'a [BatteryReading],
    pub estimates: &'a [Option<String>],
    pub title: Option<&'a str>,
    pub artist: Option<&'a str>,
    pub playing: bool,
    pub session_secs: u64,
    pub slot: usize,
    pub slot_filled: bool,
    pub slot_favorite: bool,
    pub keyboard_open: bool,
    /// Volume of the playing app (or master), 0..1, if known.
    pub music_volume: Option<f32>,
    /// Focus mode is on (lights the Focus button).
    pub focus: bool,
    /// Windows are up without the dashboard (lights the Windows button).
    pub windows_up: bool,
    /// The dashboard is open (lights the Dashboard button).
    pub dashboard_open: bool,
    /// Background image behind the clock + media, and how much to darken it.
    pub background: Option<(&'a std::sync::Arc<egui::ColorImage>, f32)>,
    pub accent: egui::Color32,
    /// Which action buttons to show (bit i = actions[i]).
    pub buttons: u16,
    /// Compact contents (see [`compact`]).
    pub compact: u32,
    /// Full set (layouts, views, devices) vs the compact default.
    pub expanded: bool,
    /// Edit mode: everything is shown; tapping an item shows / hides it
    /// on the compact wrist instead of running it.
    pub editing: bool,
    /// Latest machine load (only sampled when a chip needs it).
    pub system: Option<&'a rsoverlay_sysinfo::Snapshot>,
    /// SteamVR frame stats (VR only).
    pub vr_perf: Option<&'a rsoverlay_core::perf::VrPerf>,
    /// Session stats (VR only): turns, distance, frames.
    pub session: Option<&'a rsoverlay_core::session::SessionStats>,
    /// Notifications not yet looked at.
    pub unread: usize,
    /// The system mic (`None`: no recording device, the button is dimmed).
    pub mic: Option<MicShown<'a>>,
}

/// The mic button's state.
#[derive(Clone, Copy, Debug)]
pub struct MicShown<'a> {
    pub muted: bool,
    pub mode: rsoverlay_core::config::MicMode,
    /// Friendly name of the recording device.
    pub device: &'a str,
}

#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct WristAction {
    pub toggle_dashboard: bool,
    pub toggle_keyboard: bool,
    /// Show the dashboard on this page.
    pub open_page: Option<Page>,
    pub recenter: bool,
    pub close_all: bool,
    pub toggle_focus: bool,
    /// Show / hide the desktop windows without the dashboard.
    pub toggle_windows: bool,
    /// The Mic button (mute / unmute, or the hold modes' latch).
    pub toggle_mic: bool,
    pub popout_stats: bool,
    /// A session-stat chip was held: reset the session stats.
    pub reset_session: bool,
    /// Move the selected layout slot (−1 / +1).
    pub slot_delta: i32,
    pub layout: Option<LayoutAction>,
    /// The More / Less button.
    pub toggle_more: bool,
    /// Edit / Done.
    pub toggle_edit: bool,
    /// Music volume change this frame (+/- buttons, stick on the row).
    pub volume_delta: f32,
    /// Edit mode: flip this compact bit.
    pub toggle_compact: Option<u32>,
}

const ROW_GAP: f32 = 8.0;
/// Music volume per - / + press.
pub const VOLUME_STEP: f32 = 0.05;
const CHIPS_PER_ROW: usize = 3;
/// The cable counter goes red from this many turns either way.
const TWIST_WARN_TURNS: f32 = 2.0;
/// Battery devices per wrist row.
const DEVICES_PER_ROW: usize = 3;

pub fn show(ctx: &egui::Context, d: &WristData) -> WristAction {
    let mut act = WristAction::default();
    let accent = d.accent;
    egui::CentralPanel::default().frame(egui::Frame::none()).show(ctx, |ui| {
        let full = ui.max_rect().shrink(4.0);
        let mut y = full.top();
        let row = |y: &mut f32, h: f32, inset: f32| {
            let r = egui::Rect::from_min_size(egui::pos2(full.left() + inset, *y), egui::vec2(full.width() - 2.0 * inset, h));
            *y += h + ROW_GAP;
            r
        };

        // 1 · Actions.
        let r1 = row(&mut y, 80.0, 0.0);
        slab(ui, r1, accent);
        let actions: [(egui::ImageSource<'static>, &str, &str, bool); compact::ACTIONS] = [
            (icons::PLUS, "Add", "Add a window or monitor", false),
            (icons::RECENTER, "Recenter", "Recenter panels in front of you", false),
            (icons::KEYBOARD, "Keyboard", "Show or hide the keyboard", d.keyboard_open),
            (icons::GRID, "Dashboard", "Open or close the dashboard", d.dashboard_open),
            (icons::FOLDER, "Layouts", "Saved panel layouts", false),
            (icons::SETTINGS, "Settings", "Settings", false),
            (icons::TRASH, "Close all", "Close all floating panels", false),
            (if d.focus { icons::STAR } else { icons::STAR_OUTLINE }, "Focus", "Focus mode: hold back notifications and dim the windows you aren't looking at", d.focus),
            (icons::MONITOR, "Windows", "Show or hide your windows and the keyboard, without the dashboard", d.windows_up),
            (icons::MIC, "Mic", "Mute or unmute your microphone (Windows' own mute, so Discord and games go silent too)", false),
        ];
        // Compact: the user's compact picks, in reach order. Expanded:
        // every enabled action in toolbar order. Editing: all of them.
        let shown: Vec<_> = if d.editing {
            (0..compact::ACTIONS).map(|i| (i, actions[i].clone())).collect()
        } else if d.expanded {
            (0..compact::ACTIONS).filter(|&i| d.buttons & (1 << i) != 0).map(|i| (i, actions[i].clone())).collect()
        } else {
            compact::ORDER.iter().filter(|&&i| d.compact & compact::action_bit(i) != 0).map(|&i| (i, actions[i].clone())).collect()
        };
        // Section visibility: expanded / editing show everything; compact
        // follows the mask.
        let has = |bit: u32| d.editing || d.expanded || d.compact & bit != 0;
        // Edit-mode hit areas: (rect, compact bit).
        let mut edits: Vec<(egui::Rect, u32)> = Vec::new();
        let show_edit = d.expanded && !d.editing;
        let cell = r1.width() / (shown.len() + 1 + usize::from(show_edit)) as f32;
        let more = egui::Rect::from_min_size(egui::pos2(r1.right() - cell, r1.top()), egui::vec2(cell, r1.height()));
        let (more_src, more_label, more_tip) = if d.editing {
            (icons::EDIT, "Done", "Finish editing the compact wrist")
        } else if d.expanded {
            (icons::MORE, "Less", "Show fewer options")
        } else {
            (icons::MORE, "More", "Show more options")
        };
        if labelled_button(ui, more.shrink(6.0), more_src, 24.0, d.expanded || d.editing, more_label, more_tip, accent) {
            if d.editing {
                act.toggle_edit = true;
            } else {
                act.toggle_more = true;
            }
        }
        if show_edit {
            let e = more.translate(egui::vec2(-cell, 0.0));
            if labelled_button(ui, e.shrink(6.0), icons::EDIT, 24.0, false, "Edit", "Choose what the compact wrist shows", accent) {
                act.toggle_edit = true;
            }
        }
        for (slot, (i, (src, label, tip, on))) in shown.into_iter().enumerate() {
            let c = egui::Rect::from_min_size(egui::pos2(r1.left() + slot as f32 * cell, r1.top()), egui::vec2(cell, r1.height()));
            if d.editing {
                paint_labelled(ui, c.shrink(6.0), src, 24.0, label, theme::fg_primary(), theme::fg_primary());
                edits.push((c.shrink(6.0), compact::action_bit(i)));
                continue;
            }
            if i == compact::MIC_ACTION {
                if mic_button(ui, c.shrink(6.0), d.mic, accent) {
                    act.toggle_mic = true;
                }
                continue;
            }
            if labelled_button(ui, c.shrink(6.0), src, 24.0, on, label, tip, accent) {
                match i {
                    0 => act.open_page = Some(Page::Desktop),
                    1 => act.recenter = true,
                    2 => act.toggle_keyboard = true,
                    3 => act.toggle_dashboard = true,
                    4 => act.open_page = Some(Page::Layouts),
                    5 => act.open_page = Some(Page::Settings),
                    6 => act.close_all = true,
                    7 => act.toggle_focus = true,
                    _ => act.toggle_windows = true,
                }
            }
        }

        // 2 · Layouts.
        if has(compact::LAYOUTS) {
        let r2 = row(&mut y, 64.0, full.width() * 0.08);
        slab(ui, r2, accent);
        edits.push((r2, compact::LAYOUTS));
        let half = r2.width() * 0.40;
        let sel = egui::Rect::from_min_size(r2.min, egui::vec2(half, r2.height())).shrink(8.0);
        ui.painter().rect_filled(sel, theme::RADIUS_CONTROL, theme::bg_raised());
        let arrow_w = 34.0;
        let prev_r = egui::Rect::from_min_size(sel.min, egui::vec2(arrow_w, sel.height()));
        let next_r = egui::Rect::from_min_size(egui::pos2(sel.right() - arrow_w, sel.top()), egui::vec2(arrow_w, sel.height()));
        if glyph_button(ui, prev_r, crate::glyphs::Glyph::Left, "Previous slot", accent) {
            act.slot_delta = -1;
        }
        if glyph_button(ui, next_r, crate::glyphs::Glyph::Right, "Next slot", accent) {
            act.slot_delta = 1;
        }
        let label = if d.slot_filled { format!("Slot {}", d.slot + 1) } else { format!("Slot {} · empty", d.slot + 1) };
        ui.painter().text(sel.center(), egui::Align2::CENTER_CENTER, label, egui::FontId::proportional(theme::SIZE_BODY), theme::fg_primary());
        let tools = egui::Rect::from_min_max(egui::pos2(r2.left() + half, r2.top()), r2.max).shrink(4.0);
        let tw = tools.width() / 4.0;
        let star = if d.slot_favorite { icons::STAR } else { icons::STAR_OUTLINE };
        let tool_defs: [(egui::ImageSource<'static>, &str, &str, bool, bool); 4] = [
            (star, "Startup", "Load this slot at startup", d.slot_favorite, d.slot_filled),
            (icons::SAVE, "Save", "Save the current arrangement here", false, true),
            (icons::LOAD, "Load", "Load this slot", false, d.slot_filled),
            (icons::TRASH, "Clear", "Clear this slot", false, d.slot_filled),
        ];
        for (i, (src, label, tip, on, enabled)) in tool_defs.into_iter().enumerate() {
            let c = egui::Rect::from_min_size(egui::pos2(tools.left() + i as f32 * tw, tools.top()), egui::vec2(tw, tools.height()));
            if !enabled {
                paint_labelled(ui, c.shrink(2.0), src, 18.0, label, theme::fg_faint(), theme::fg_faint());
            } else if labelled_button(ui, c.shrink(2.0), src, 18.0, on, label, tip, accent) {
                act.layout = Some(match i {
                    0 => LayoutAction::ToggleFavorite(d.slot),
                    1 => LayoutAction::Save(d.slot),
                    2 => LayoutAction::Load(d.slot),
                    _ => LayoutAction::Clear(d.slot),
                });
            }
        }
        }

        // 3 · Clock + views (+ media inside the same slab).
        let show_clock = has(compact::CLOCK);
        let show_views = false;
        // Editing with nothing playing: a stand-in so Media can be toggled.
        let title = d.title.filter(|_| has(compact::MEDIA)).or(d.editing.then_some("Media · shows while something plays"));
        let top_h = if show_clock || show_views { 108.0 } else { 8.0 };
        let media_h = if title.is_some() { 56.0 } else { 0.0 };
        if show_clock || show_views || title.is_some() {
        let r3 = row(&mut y, top_h + media_h, full.width() * 0.12);
        slab(ui, r3, accent);
        if let Some((img, dim)) = d.background {
            let r = r3.shrink(1.0);
            crate::backgrounds::paint(ui, img, r, 18.0, dim);
            // Scrim: darker on the left where the clock and title sit,
            // lighter on the right so the picture stays vivid (tester:
            // album covers; text got lost on busy ones).
            let mut m = egui::Mesh::default();
            let (l, rr) = (theme::scrim(150), theme::scrim(20));
            m.colored_vertex(r.left_top(), l);
            m.colored_vertex(r.right_top(), rr);
            m.colored_vertex(r.right_bottom(), rr);
            m.colored_vertex(r.left_bottom(), l);
            m.add_triangle(0, 1, 2);
            m.add_triangle(0, 2, 3);
            ui.painter().add(egui::Shape::mesh(m));
        }
        if show_clock {
        let clock_w = if show_views { r3.width() / 2.0 - 16.0 } else { r3.width() - 20.0 };
        edits.push((egui::Rect::from_min_size(r3.min + egui::vec2(8.0, 6.0), egui::vec2(clock_w, 76.0)), compact::CLOCK));
        let now = Local::now();
        let time = locale::format_time(&now);
        let p = ui.painter();
        p.text(r3.left_top() + egui::vec2(18.0, 8.0), egui::Align2::LEFT_TOP, time, theme::display(40.0), theme::fg_primary());
        p.text(r3.left_top() + egui::vec2(18.0, 60.0), egui::Align2::LEFT_TOP, locale::format_date(&now),
            egui::FontId::proportional(theme::SIZE_BODY), theme::fg_muted());
        if has(compact::TIMER) {
            let s = d.session_secs;
            let at = r3.left_top() + egui::vec2(18.0, 82.0);
            let galley = p.layout_no_wrap(format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60),
                egui::FontId::monospace(theme::SIZE_CAPTION + 2.0), theme::fg_muted());
            if d.editing {
                edits.push((egui::Rect::from_min_size(at - egui::vec2(6.0, 0.0), galley.size() + egui::vec2(60.0, 4.0)), compact::TIMER));
            }
            p.galley(at, galley, theme::fg_muted());
        }
        }
        if let Some(title) = title {
            let m = egui::Rect::from_min_max(egui::pos2(r3.left() + 10.0, r3.top() + top_h), egui::pos2(r3.right() - 10.0, r3.bottom() - 8.0));
            // Translucent over a background (the cover's wash shows
            // through), solid on plain black.
            let card = if d.background.is_some() { theme::scrim(95) } else { theme::bg_card() };
            ui.painter().rect_filled(m, theme::RADIUS_CONTROL, card);
            edits.push((m, compact::MEDIA));
            let text_r = egui::Rect::from_min_max(m.min + egui::vec2(14.0, 6.0), egui::pos2(m.right() - 246.0, m.bottom() - 6.0));
            let tp = ui.painter_at(text_r);
            tp.text(text_r.left_top(), egui::Align2::LEFT_TOP, title, egui::FontId::proportional(theme::SIZE_BODY), theme::fg_primary());
            if let Some(a) = d.artist {
                tp.text(text_r.left_top() + egui::vec2(0.0, 22.0), egui::Align2::LEFT_TOP, a, egui::FontId::proportional(theme::SIZE_CAPTION + 1.0), theme::fg_muted());
            }
            // Volume of the playing app: a slim level bar under the
            // title, - / + buttons, and the stick while pointing at the row.
            let vol = egui::Rect::from_min_max(egui::pos2(m.right() - 242.0, m.top() + 6.0), egui::pos2(m.right() - 148.0, m.bottom() - 6.0));
            if let Some(v) = d.music_volume {
                // Level bar under the - / + buttons (clear of the title).
                let bar = egui::Rect::from_min_size(egui::pos2(vol.left() + 10.0, vol.bottom() - 2.0), egui::vec2(vol.width() - 20.0, 3.0));
                ui.painter().rect_filled(bar, 1.5, theme::bg_hover());
                ui.painter().rect_filled(egui::Rect::from_min_size(bar.min, egui::vec2(bar.width() * v.clamp(0.0, 1.0), 3.0)), 1.5, accent);
            }
            let vw = vol.width() / 2.0;
            for (k, (glyph, tip, step)) in [(crate::glyphs::Glyph::Minus, "Music volume down", -VOLUME_STEP), (crate::glyphs::Glyph::Plus, "Music volume up", VOLUME_STEP)].into_iter().enumerate() {
                let c = egui::Rect::from_min_size(egui::pos2(vol.left() + k as f32 * vw, vol.top()), egui::vec2(vw, vol.height()));
                if glyph_button(ui, c.shrink(2.0), glyph, tip, accent) {
                    act.volume_delta += step;
                }
            }
            if ui.rect_contains_pointer(m) {
                let dy = ui.input(|i| i.raw_scroll_delta.y);
                if dy != 0.0 {
                    act.volume_delta += dy * 0.002;
                }
            }
            let ctrl = egui::Rect::from_min_max(egui::pos2(m.right() - 146.0, m.top() + 6.0), m.max - egui::vec2(6.0, 6.0));
            let cw = ctrl.width() / 3.0;
            let play = if d.playing { icons::PAUSE } else { icons::PLAY };
            let cmds = [crate::media::MediaCommand::Previous, crate::media::MediaCommand::PlayPause, crate::media::MediaCommand::Next];
            for (i, cmd) in cmds.into_iter().enumerate() {
                let c = egui::Rect::from_min_size(egui::pos2(ctrl.left() + i as f32 * cw, ctrl.top()), egui::vec2(cw, ctrl.height()));
                let clicked = match i {
                    1 => icon_button(ui, c.shrink(2.0), play.clone(), 20.0, false, "Play / pause", accent),
                    0 => glyph_button(ui, c.shrink(2.0), crate::glyphs::Glyph::Left, "Previous", accent),
                    _ => glyph_button(ui, c.shrink(2.0), crate::glyphs::Glyph::Right, "Next", accent),
                };
                if clicked {
                    crate::media::send(cmd);
                }
            }
        }

        }

        // 4 · Devices.
        if d.editing && d.batteries.is_empty() {
            let r5 = row(&mut y, 52.0, full.width() * 0.16);
            slab(ui, r5, accent);
            ui.painter().text(r5.center(), egui::Align2::CENTER_CENTER, "Batteries · show when devices report them",
                egui::FontId::proportional(theme::SIZE_BODY), theme::fg_muted());
            edits.push((r5, compact::BATTERY));
        } else if has(compact::BATTERY) && !d.batteries.is_empty() {
            // At most three devices per row, so "100% / 10h 40m" always
            // fits (tester: with more devices the text ran over / got cut).
            let per_row = DEVICES_PER_ROW.min(d.batteries.len());
            for (row_i, line) in d.batteries.chunks(per_row).enumerate() {
            let inset = if per_row >= 3 { 0.06 } else { 0.16 };
            let r5 = row(&mut y, 52.0, full.width() * inset);
            slab(ui, r5, accent);
            edits.push((r5, compact::BATTERY));
            let tw = r5.width() / per_row as f32;
            for (j, b) in line.iter().enumerate() {
                let i = row_i * per_row + j;
                let c = egui::Rect::from_min_size(egui::pos2(r5.left() + j as f32 * tw, r5.top()), egui::vec2(tw, r5.height())).shrink(6.0);
                let pct = (b.fraction * 100.0).round() as u32;
                let col = if !b.charging && pct < 20 { theme::DANGER } else { accent };
                let icon_r = egui::Rect::from_center_size(egui::pos2(c.left() + 18.0, c.center().y - 4.0), egui::vec2(28.0, 22.0));
                crate::battery::paint_device_icon(ui, b, icon_r, col);
                // Charging: a bolt badge on the icon, at any level.
                if b.charging {
                    let badge = egui::Rect::from_center_size(icon_r.right_bottom() + egui::vec2(-7.0, -2.0), egui::vec2(20.0, 20.0));
                    ui.painter().circle_filled(badge.center(), 11.0, theme::bg_card());
                    ui.painter().circle_stroke(badge.center(), 10.0, egui::Stroke::new(1.5_f32, theme::CHARGING));
                    crate::battery::paint_bolt(ui.painter(), badge.shrink2(egui::vec2(4.5, 3.5)), theme::CHARGING);
                }
                let bar = egui::Rect::from_min_size(egui::pos2(c.left() + 6.0, c.bottom() - 7.0), egui::vec2(24.0, 4.0));
                let fill = if b.charging { theme::CHARGING } else { col };
                ui.painter().rect_filled(bar, 2.0, theme::bg_hover());
                ui.painter().rect_filled(egui::Rect::from_min_size(bar.min, egui::vec2(24.0 * b.fraction.clamp(0.0, 1.0), 4.0)), 2.0, fill);
                // Text stays inside its own device's slot (tester: the
                // battery-life estimate ran into the next device). The
                // estimate goes on its own line under the percentage.
                let text_clip = egui::Rect::from_min_max(egui::pos2(c.left() + 34.0, c.top()), c.max);
                let p = ui.painter().with_clip_rect(text_clip);
                let pct_txt = format!("{pct}%");
                let est = d.estimates.get(i).cloned().flatten().filter(|_| !b.charging);
                let x = c.left() + 38.0;
                match est {
                    Some(e) => {
                        p.text(egui::pos2(x, c.center().y - 8.0), egui::Align2::LEFT_CENTER, pct_txt,
                            egui::FontId::monospace(theme::SIZE_CAPTION + 1.0), theme::fg_primary());
                        p.text(egui::pos2(x, c.center().y + 9.0), egui::Align2::LEFT_CENTER, e,
                            egui::FontId::monospace(theme::SIZE_CAPTION - 1.0), theme::fg_muted());
                    }
                    None => {
                        p.text(egui::pos2(x, c.center().y), egui::Align2::LEFT_CENTER, pct_txt,
                            egui::FontId::monospace(theme::SIZE_CAPTION + 1.0), theme::fg_primary());
                    }
                }
            }
            }
        }
        // 5 · Status chips.
        let chips: Vec<(u32, String, egui::ImageSource<'static>, egui::Color32)> = compact::CHIPS
            .iter()
            // No cable counter on a wireless headset (edit mode still lists it).
            .filter(|&&(bit, _)| has(bit) && !(bit == compact::TURNS && !d.editing && d.session.is_some_and(|s| s.turns.is_none())))
            .map(|&(bit, _)| chip_content(bit, d, accent))
            .collect();
        // Up to three chips per row (wider rows of 48 pt each).
        for line in chips.chunks(CHIPS_PER_ROW) {
            let r6 = row(&mut y, 48.0, full.width() * 0.06);
            slab(ui, r6, accent);
            let cw = r6.width() / line.len() as f32;
            for (i, (bit, text, src, tint)) in line.iter().cloned().enumerate() {
                let c = egui::Rect::from_min_size(egui::pos2(r6.left() + i as f32 * cw, r6.top()), egui::vec2(cw, r6.height())).shrink(5.0);
                if d.editing {
                    edits.push((c, bit));
                } else if compact::SESSION.contains(&bit) {
                    if hold_to_reset(ui, c, bit, accent) {
                        act.reset_session = true;
                    }
                } else if bit == compact::ALERTS {
                    let resp = ui.interact(c, ui.id().with("wrist-alerts"), egui::Sense::click()).on_hover_text("Open notifications");
                    let hover = motion::toggle(ui.ctx(), resp.id, resp.hovered(), motion::FAST);
                    if hover > 0.0 {
                        ui.painter().rect_filled(c, theme::RADIUS_CONTROL, theme::bg_raised().gamma_multiply(hover));
                    }
                    if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                        act.open_page = Some(Page::Notifications);
                    }
                }
                icon(src, 18.0, tint).paint_at(ui, egui::Rect::from_center_size(egui::pos2(c.left() + 18.0, c.center().y), egui::vec2(18.0, 18.0)));
                // Two-line chips (frames) use the smaller size.
                let size = if text.contains('\n') { theme::SIZE_CAPTION } else { theme::SIZE_CAPTION + 1.0 };
                ui.painter_at(c).text(egui::pos2(c.left() + 34.0, c.center().y), egui::Align2::LEFT_CENTER, text,
                    egui::FontId::proportional(size), theme::fg_primary());
            }
        }

        if d.editing {
            let (flip, done) = edit_overlays(ctx, &edits, d.compact, more.shrink(6.0), accent);
            act.toggle_compact = flip;
            if done {
                act.toggle_edit = true;
            }
        }
    });
    act
}

/// Edit mode: a foreground layer over every item (so the item's own
/// buttons can't fire). Shown items get an accent ring, hidden ones are
/// dimmed; a tap flips the item's compact bit. The layer covers the
/// whole wrist, Done included, so Done is handled here too: under the
/// layer it could never be clicked (tester: "can't hit done").
/// Returns (bit to flip, Done tapped).
fn edit_overlays(ctx: &egui::Context, items: &[(egui::Rect, u32)], compact: u32, done: egui::Rect, accent: egui::Color32) -> (Option<u32>, bool) {
    let mut flip = None;
    let mut done_clicked = false;
    egui::Area::new(egui::Id::new("wrist-edit")).order(egui::Order::Foreground).fixed_pos(egui::Pos2::ZERO).show(ctx, |ui| {
        // Grow the layer to the whole screen so it owns hits everywhere.
        ui.expand_to_include_rect(ctx.screen_rect());
        for &(r, bit) in items {
            let on = compact & bit != 0;
            let resp = ui
                .interact(r, egui::Id::new(("wrist-edit", bit)), egui::Sense::click())
                .on_hover_text(if on { "Shown on the compact wrist — tap to hide" } else { "Hidden on the compact wrist — tap to show" });
            let p = ui.painter();
            if !on {
                p.rect_filled(r, theme::RADIUS_CONTROL, theme::scrim(190));
            }
            let stroke = if on { egui::Stroke::new(2.0_f32, accent) } else { egui::Stroke::new(1.0_f32, theme::fg_faint()) };
            p.rect_stroke(r, theme::RADIUS_CONTROL, if resp.hovered() { egui::Stroke::new(2.5_f32, theme::fg_primary()) } else { stroke });
            if r.width() < 200.0 {
                // Narrow action cells: a dot, so the label doesn't hit the icon.
                let c = r.right_top() + egui::vec2(-8.0, 8.0);
                if on {
                    p.circle_filled(c, 3.5, accent);
                } else {
                    p.circle_stroke(c, 3.0, egui::Stroke::new(1.5_f32, theme::fg_muted()));
                }
            } else {
                p.text(r.right_top() + egui::vec2(-8.0, 5.0), egui::Align2::RIGHT_TOP, if on { "Shown" } else { "Hidden" },
                    egui::FontId::proportional(theme::SIZE_CAPTION - 1.0), if on { accent } else { theme::fg_muted() });
            }
            if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                flip = Some(bit);
            }
        }
        let resp = ui.interact(done, egui::Id::new("wrist-edit-done"), egui::Sense::click()).on_hover_text("Finish editing the compact wrist");
        if resp.hovered() {
            ui.painter().rect_stroke(done, theme::RADIUS_CONTROL, egui::Stroke::new(2.5_f32, theme::fg_primary()));
        }
        if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
            done_clicked = true;
        }
    });
    (flip, done_clicked)
}

/// Seconds a session-stat chip is held to reset the stats.
const RESET_HOLD_S: f64 = 0.8;

/// Hold a session-stat chip to reset the session stats: a fill sweeps
/// across it while held, and it resets when the sweep completes.
fn hold_to_reset(ui: &mut egui::Ui, c: egui::Rect, bit: u32, accent: egui::Color32) -> bool {
    let id = ui.id().with(("wrist-session", bit));
    let resp = ui.interact(c, id, egui::Sense::click_and_drag()).on_hover_text("Hold to reset the session stats (cable turns, distance, frames)");
    let now = ui.input(|i| i.time);
    let key = id.with("held");
    if resp.is_pointer_button_down_on() {
        let since = ui.data_mut(|d| *d.get_temp_mut_or_insert_with(key, || now));
        let f = ((now - since) / RESET_HOLD_S).clamp(0.0, 1.0) as f32;
        ui.painter().rect_filled(egui::Rect::from_min_size(c.min, egui::vec2(c.width() * f, c.height())), theme::RADIUS_CONTROL, accent.gamma_multiply(0.35));
        ui.ctx().request_repaint();
        if f >= 1.0 {
            // Fired: wait for the release before it can fire again.
            ui.data_mut(|d| d.insert_temp(key, f64::INFINITY));
            return true;
        }
    } else {
        ui.data_mut(|d| d.remove::<f64>(key));
    }
    false
}

/// One status chip: (bit, text, icon, icon tint).
fn chip_content(bit: u32, d: &WristData, accent: egui::Color32) -> (u32, String, egui::ImageSource<'static>, egui::Color32) {
    let pct = |v: Option<f32>| v.map_or("--".to_string(), |v| format!("{:.0}%", v));
    let hot = |v: Option<f32>| if v.is_some_and(|v| v >= 90.0) { theme::DANGER } else { accent };
    match bit {
        compact::PERF => {
            let (cpu, core, gpu) = (d.system.and_then(|s| s.cpu_pct), d.system.and_then(|s| s.cpu_max_core_pct), d.system.and_then(|s| s.gpu_pct));
            // Red on a pegged busiest core too: that's what stalls VRChat.
            let worst = cpu.into_iter().chain(core).chain(gpu).reduce(f32::max);
            (bit, format!("CPU {} · GPU {}", pct(cpu), pct(gpu)), icons::CHART, hot(worst))
        }
        compact::VRAM => {
            let gb = |b: u64| b as f64 / (1u64 << 30) as f64;
            match d.system.and_then(|s| s.vram_used.zip(s.vram_total)).filter(|(_, t)| *t > 0) {
                Some((u, t)) => (bit, format!("VRAM {:.1}/{:.0} GB", gb(u), gb(t)), icons::LAYERS, hot(Some(100.0 * u as f32 / t as f32))),
                None => (bit, "VRAM --".into(), icons::LAYERS, accent),
            }
        }
        compact::VR_FPS => match d.vr_perf {
            Some(v) => {
                let bad = v.fps < v.hz * 0.9 || v.reprojected_pct > 10.0;
                let text = if v.reprojected_pct >= 1.0 {
                    format!("{:.0}/{:.0} fps · {:.0}% reproj", v.fps, v.hz, v.reprojected_pct)
                } else {
                    format!("{:.0}/{:.0} fps", v.fps, v.hz)
                };
                (bit, text, icons::GAUGE, if bad { theme::DANGER } else { accent })
            }
            None => (bit, "VR fps --".into(), icons::GAUGE, theme::fg_muted()),
        },
        compact::FRAME => match d.vr_perf {
            Some(v) => {
                let over = v.cpu_ms.max(v.gpu_ms) > v.budget_ms;
                (bit, format!("CPU {:.1} · GPU {:.1} ms", v.cpu_ms, v.gpu_ms), icons::PULSE, if over { theme::DANGER } else { accent })
            }
            None => (bit, "Frame time --".into(), icons::PULSE, theme::fg_muted()),
        },
        compact::TURNS => match d.session.and_then(|s| s.turns) {
            Some(t) => (bit, rsoverlay_core::session::format_turns(t), icons::ROTATE, if t.abs() >= TWIST_WARN_TURNS { theme::DANGER } else { accent }),
            None => (bit, "Cable turns --".into(), icons::ROTATE, theme::fg_muted()),
        },
        compact::WALKED => match d.session {
            Some(s) => (bit, format!("Walked {}", rsoverlay_core::session::format_distance(s.walked_m)), icons::WALK, accent),
            None => (bit, "Walked --".into(), icons::WALK, theme::fg_muted()),
        },
        compact::FRAMES => match d.session.and_then(|s| s.frames) {
            Some(f) => {
                let rp = f.pct(f.reprojected);
                let text = format!("{} dropped\n{} reprojected", f.dropped, if rp < 10.0 { format!("{rp:.1}%") } else { format!("{rp:.0}%") });
                (bit, text, icons::GAUGE, if f.pct(f.dropped) > 1.0 || rp > 10.0 { theme::DANGER } else { accent })
            }
            None => (bit, "Dropped frames --".into(), icons::GAUGE, theme::fg_muted()),
        },
        compact::RAM => {
            let gb = |b: u64| b as f64 / (1u64 << 30) as f64;
            let text = match d.system.filter(|s| s.ram_total > 0) {
                Some(s) => format!("RAM {:.1}/{:.0} GB", gb(s.ram_used), gb(s.ram_total)),
                None => "RAM --".into(),
            };
            let frac = d.system.filter(|s| s.ram_total > 0).map(|s| 100.0 * s.ram_used as f32 / s.ram_total as f32);
            (bit, text, icons::PULSE, hot(frac))
        }
        _ => {
            let text = match d.unread {
                0 => "No alerts".to_string(),
                1 => "1 alert".to_string(),
                n => format!("{n} alerts"),
            };
            (bit, text, icons::BELL, if d.unread > 0 { accent } else { theme::fg_muted() })
        }
    }
}

fn slab(ui: &egui::Ui, r: egui::Rect, _accent: egui::Color32) {
    theme::surface(ui.painter(), r, 18.0);
}

/// Icon over a short label. The label is always visible; `tip` adds
/// the longer explanation on hover.
#[allow(clippy::too_many_arguments)]
fn labelled_button(
    ui: &mut egui::Ui,
    r: egui::Rect,
    src: egui::ImageSource<'static>,
    size: f32,
    on: bool,
    label: &str,
    tip: &str,
    accent: egui::Color32,
) -> bool {
    let resp = ui.interact(r, ui.id().with(tip), egui::Sense::click()).on_hover_text(tip);
    let hover = motion::toggle(ui.ctx(), resp.id, resp.hovered(), motion::FAST);
    if hover > 0.0 || on {
        let fill = if on { theme::bg_raised() } else { theme::bg_raised().gamma_multiply(hover) };
        ui.painter().rect_filled(r, theme::RADIUS_CONTROL, fill);
    }
    let icon_tint = if on { accent } else { motion::mix(theme::fg_muted(), theme::fg_primary(), hover) };
    let text_tint = motion::mix(theme::fg_muted(), theme::fg_primary(), hover.max(if on { 1.0 } else { 0.0 }));
    paint_labelled(ui, r, src, size, label, icon_tint, text_tint);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
}

/// The Mic button: a microphone, crossed out and red while muted,
/// dimmed (and inert) when Windows has no recording device.
fn mic_button(ui: &mut egui::Ui, r: egui::Rect, mic: Option<MicShown>, accent: egui::Color32) -> bool {
    let Some(m) = mic else {
        paint_labelled(ui, r, icons::MIC, 24.0, "Mic", theme::fg_faint(), theme::fg_faint());
        ui.interact(r, ui.id().with("mic-none"), egui::Sense::hover()).on_hover_text("No microphone found");
        return false;
    };
    let action = match m.mode {
        rsoverlay_core::config::MicMode::Toggle => if m.muted { "Click to unmute" } else { "Click to mute" },
        rsoverlay_core::config::MicMode::HoldToTalk => if m.muted { "Muted until you hold the Mic binding. Click to leave it open" } else { "Open. Click to mute again" },
        rsoverlay_core::config::MicMode::HoldToMute => if m.muted { "Muted. Click to unmute" } else { "Live. Hold the Mic binding to mute. Click to mute" },
    };
    let tip = format!("{}: {}. {action}. Mode and sounds: Settings > Microphone", m.device, if m.muted { "muted" } else { "live" });
    let (src, label) = if m.muted { (icons::MIC_OFF, "Muted") } else { (icons::MIC, "Mic") };
    let resp = ui.interact(r, ui.id().with("mic-button"), egui::Sense::click()).on_hover_text(tip);
    let hover = motion::toggle(ui.ctx(), resp.id, resp.hovered(), motion::FAST);
    if hover > 0.0 || m.muted {
        let fill = if m.muted { theme::bg_raised() } else { theme::bg_raised().gamma_multiply(hover) };
        ui.painter().rect_filled(r, theme::RADIUS_CONTROL, fill);
    }
    let tint = if m.muted { theme::DANGER } else { motion::mix(theme::fg_muted(), theme::fg_primary(), hover) };
    let _ = accent;
    paint_labelled(ui, r, src, 24.0, label, tint, if m.muted { theme::fg_primary() } else { motion::mix(theme::fg_muted(), theme::fg_primary(), hover) });
    resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
}

fn paint_labelled(ui: &egui::Ui, r: egui::Rect, src: egui::ImageSource<'static>, size: f32, label: &str, icon_tint: egui::Color32, text_tint: egui::Color32) {
    let mut text = (theme::SIZE_CAPTION).min(r.height() * 0.24);
    // Narrow cells (many buttons in a row): shrink the label to fit, so
    // neighbours never run together.
    let width = ui.fonts(|f| f.layout_no_wrap(label.to_string(), egui::FontId::proportional(text), text_tint).size().x);
    if width > r.width() - 4.0 {
        text = (text * (r.width() - 4.0) / width).max(9.0);
    }
    let gap = 4.0;
    let block = size + gap + text;
    let top = r.center().y - block / 2.0;
    icon(src, size, icon_tint).paint_at(ui, egui::Rect::from_center_size(egui::pos2(r.center().x, top + size / 2.0), egui::vec2(size, size)));
    ui.painter().text(egui::pos2(r.center().x, top + size + gap), egui::Align2::CENTER_TOP, label, egui::FontId::proportional(text), text_tint);
}

/// Unlabelled icon button, for controls whose meaning is universal
/// (play / pause). Still names itself on hover.
fn icon_button(ui: &mut egui::Ui, r: egui::Rect, src: egui::ImageSource<'static>, size: f32, on: bool, tip: &str, accent: egui::Color32) -> bool {
    let resp = ui.interact(r, ui.id().with(tip), egui::Sense::click()).on_hover_text(tip);
    let hover = motion::toggle(ui.ctx(), resp.id, resp.hovered(), motion::FAST);
    if hover > 0.0 || on {
        ui.painter().rect_filled(r, theme::RADIUS_CONTROL, theme::bg_raised().gamma_multiply(if on { 1.0 } else { hover }));
    }
    let tint = if on { accent } else { motion::mix(theme::fg_muted(), theme::fg_primary(), hover) };
    icon(src, size, tint).paint_at(ui, egui::Rect::from_center_size(r.center(), egui::vec2(size, size)));
    resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
}

fn glyph_button(ui: &mut egui::Ui, r: egui::Rect, g: crate::glyphs::Glyph, tip: &str, _accent: egui::Color32) -> bool {
    let resp = ui.interact(r, ui.id().with(tip), egui::Sense::click()).on_hover_text(tip);
    let hover = motion::toggle(ui.ctx(), resp.id, resp.hovered(), motion::FAST);
    if hover > 0.0 {
        ui.painter().rect_filled(r, theme::RADIUS_CONTROL, theme::bg_hover().gamma_multiply(hover));
    }
    crate::glyphs::draw(ui.painter(), g, r.center(), 14.0, motion::mix(theme::fg_muted(), theme::fg_primary(), hover));
    resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data<'a>(system: Option<&'a rsoverlay_sysinfo::Snapshot>, unread: usize) -> WristData<'a> {
        WristData {
            batteries: &[],
            estimates: &[],
            title: None,
            artist: None,
            playing: false,
            session_secs: 0,
            slot: 0,
            slot_filled: false,
            slot_favorite: false,
            keyboard_open: false,
            accent: egui::Color32::WHITE,
            buttons: compact::ALL_ACTIONS,
            focus: false,
            windows_up: false,
            dashboard_open: false,
            music_volume: None,
            background: None,
            compact: rsoverlay_core::config::DEFAULT_WRIST_COMPACT,
            expanded: false,
            editing: false,
            system,
            vr_perf: None,
            session: None,
            unread,
            mic: None,
        }
    }

    #[test]
    fn alert_chip_counts_unread() {
        assert_eq!(chip_content(compact::ALERTS, &data(None, 0), egui::Color32::WHITE).1, "No alerts");
        assert_eq!(chip_content(compact::ALERTS, &data(None, 1), egui::Color32::WHITE).1, "1 alert");
        assert_eq!(chip_content(compact::ALERTS, &data(None, 4), egui::Color32::WHITE).1, "4 alerts");
    }

    #[test]
    fn perf_chip_goes_red_when_either_load_is_pegged() {
        let s = rsoverlay_sysinfo::Snapshot { cpu_pct: Some(20.0), gpu_pct: Some(97.0), ..Default::default() };
        let (_, text, _, tint) = chip_content(compact::PERF, &data(Some(&s), 0), egui::Color32::WHITE);
        assert_eq!(text, "CPU 20% · GPU 97%");
        assert_eq!(tint, theme::DANGER);
        let (_, text, _, _) = chip_content(compact::PERF, &data(None, 0), egui::Color32::WHITE);
        assert_eq!(text, "CPU -- · GPU --");
    }

    #[test]
    fn frame_chip_shows_cpu_and_gpu_and_goes_red_over_budget() {
        let ok = rsoverlay_core::perf::VrPerf { hz: 90.0, fps: 90.0, gpu_ms: 8.4, cpu_ms: 6.1, budget_ms: 11.1, headroom_ms: 2.7, reprojected_pct: 0.0, dropped: 0 };
        let slow_cpu = rsoverlay_core::perf::VrPerf { cpu_ms: 12.5, ..ok };
        let mut d = data(None, 0);
        d.vr_perf = Some(&ok);
        let (_, text, _, tint) = chip_content(compact::FRAME, &d, egui::Color32::WHITE);
        assert_eq!(text, "CPU 6.1 · GPU 8.4 ms");
        assert_eq!(tint, egui::Color32::WHITE);
        d.vr_perf = Some(&slow_cpu);
        assert_eq!(chip_content(compact::FRAME, &d, egui::Color32::WHITE).3, theme::DANGER, "CPU over budget");
        assert_eq!(chip_content(compact::FRAME, &data(None, 0), egui::Color32::WHITE).1, "Frame time --");
    }

    #[test]
    fn session_chips_show_turns_distance_and_frames() {
        use rsoverlay_core::session::{FrameCounts, SessionStats};
        let w = egui::Color32::WHITE;
        let chip = |st: Option<&SessionStats>, bit: u32| {
            let mut d = data(None, 0);
            d.session = st;
            let (_, text, _, tint) = chip_content(bit, &d, w);
            (text, tint)
        };
        let st = SessionStats { turns: Some(1.5), walked_m: 1340.0, frames: Some(FrameCounts { presents: 1000, dropped: 3, reprojected: 12 }) };
        assert_eq!(chip(Some(&st), compact::TURNS), ("1.5 turns left".to_string(), w));
        assert_eq!(chip(Some(&st), compact::WALKED).0, "Walked 1.34 km");
        assert_eq!(chip(Some(&st), compact::FRAMES), ("3 dropped\n1.2% reprojected".to_string(), w));
        // Red: a badly twisted cable, many dropped frames.
        let bad = SessionStats { turns: Some(-2.5), frames: Some(FrameCounts { presents: 1000, dropped: 30, reprojected: 12 }), ..st };
        assert_eq!(chip(Some(&bad), compact::TURNS), ("2.5 turns right".to_string(), theme::DANGER));
        assert_eq!(chip(Some(&bad), compact::FRAMES).1, theme::DANGER);
        // No data (desktop, or SteamVR gives no compositor stats).
        assert_eq!(chip(None, compact::TURNS).0, "Cable turns --");
        assert_eq!(chip(None, compact::WALKED).0, "Walked --");
        let no_frames = SessionStats { frames: None, ..st };
        assert_eq!(chip(Some(&no_frames), compact::FRAMES).0, "Dropped frames --");
        // Wireless: no cable counter.
        let wireless = SessionStats { turns: None, ..st };
        assert_eq!(chip(Some(&wireless), compact::TURNS).0, "Cable turns --");
    }

    #[test]
    fn action_bits_are_distinct() {
        let bits: Vec<u32> = (0..compact::ACTIONS).map(compact::action_bit).collect();
        for (i, b) in bits.iter().enumerate() {
            assert_eq!(b.count_ones(), 1);
            assert!(bits[i + 1..].iter().all(|o| o != b));
        }
        assert!(compact::ORDER.iter().copied().collect::<std::collections::BTreeSet<_>>().len() == compact::ACTIONS);
    }

    #[test]
    fn module_bits_are_distinct_and_clear_of_actions() {
        let all: Vec<u32> = compact::SECTIONS.iter().chain(compact::CHIPS).map(|&(b, _)| b).collect();
        for (i, a) in all.iter().enumerate() {
            assert_eq!(a.count_ones(), 1);
            assert!((0..compact::ACTIONS).all(|i| compact::action_bit(i) != *a), "module bits must not overlap the action bits");
            assert!(all[i + 1..].iter().all(|b| b != a));
        }
    }

    /// Tester: the battery-life estimate ran into the next device. With
    /// five devices and long estimates, every device's text must stay
    /// inside its own slot (nothing drawn over a neighbour).
    #[test]
    fn battery_texts_never_overlap_their_neighbours() {
        let batteries: Vec<BatteryReading> = (0..5)
            .map(|i| BatteryReading { id: i, label: "Device".into(), fraction: 0.82, charging: i == 3, ..Default::default() })
            .collect();
        let estimates: Vec<Option<String>> = (0..5).map(|_| Some("10h 40m".to_string())).collect();
        let mut d = data(None, 0);
        d.batteries = &batteries;
        d.estimates = &estimates;
        let ctx = egui::Context::default();
        theme::install(&ctx);
        crate::icons::install_loaders(&ctx);
        let raw = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(600.0, 520.0))), ..Default::default() };
        let out = ctx.run(raw, |ctx| {
            show(ctx, &d);
        });
        // Visible boxes of every battery text (galley ∩ clip).
        let texts: Vec<(String, egui::Rect)> = out
            .shapes
            .iter()
            .filter_map(|cs| match &cs.shape {
                egui::Shape::Text(t) if t.galley.job.text.contains('%') || t.galley.job.text.ends_with('m') => {
                    let r = t.galley.rect.translate(t.pos.to_vec2()).intersect(cs.clip_rect);
                    (r.width() > 0.0).then(|| (t.galley.job.text.clone(), r))
                }
                _ => None,
            })
            .filter(|(t, _)| t.contains("82%") || t == "10h 40m")
            .collect();
        assert!(texts.len() >= 9, "battery texts drawn: {texts:?}");
        // ...and never cut off: each text fully inside its clip.
        for cs in &out.shapes {
            if let egui::Shape::Text(t) = &cs.shape {
                let txt = &t.galley.job.text;
                if txt.contains("82%") || txt == "10h 40m" {
                    let r = t.galley.rect.translate(t.pos.to_vec2());
                    assert!(cs.clip_rect.contains_rect(r.shrink(0.5)), "{txt:?} cut off: {r:?} vs clip {:?}", cs.clip_rect);
                }
            }
        }
        for (i, (ta, a)) in texts.iter().enumerate() {
            for (tb, b) in &texts[i + 1..] {
                let overlap = a.intersect(*b);
                let same_slot = (a.center().x - b.center().x).abs() < 1.0;
                assert!(same_slot || overlap.width() <= 0.0 || overlap.height() <= 0.0, "{ta:?} {a:?} overlaps {tb:?} {b:?}");
            }
        }
    }

    /// Tester: "can't hit done" after pressing Edit. Click across the
    /// wrist in edit mode: some click must finish editing.
    #[test]
    fn done_finishes_editing() {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        crate::icons::install_loaders(&ctx);
        let mut d = data(None, 0);
        d.editing = true;
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(600.0, 520.0));
        let frame = |events: Vec<egui::Event>| {
            let raw = egui::RawInput { screen_rect: Some(screen), events, ..Default::default() };
            let mut act = WristAction::default();
            let _ = ctx.run(raw, |ctx| act = show(ctx, &d));
            act
        };
        frame(vec![]);
        let mut done = false;
        'scan: for y in (0..120).step_by(6) {
            for x in (300..600).rev().step_by(6) {
                let p = egui::pos2(x as f32, y as f32);
                frame(vec![egui::Event::PointerMoved(p)]);
                let btn = |pressed| egui::Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
                let a = frame(vec![btn(true)]);
                let b = frame(vec![btn(false)]);
                if a.toggle_edit || b.toggle_edit {
                    done = true;
                    break 'scan;
                }
            }
        }
        assert!(done, "no click on the wrist finished editing");
    }

    /// Tester: the music volume - / + did nothing. Click across the wrist
    /// (with music playing) and check some clicks change the volume.
    #[test]
    fn music_volume_buttons_click() {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        crate::icons::install_loaders(&ctx);
        let mut d = data(None, 0);
        d.title = Some("Song");
        d.artist = Some("Artist");
        d.playing = true;
        d.music_volume = Some(0.5);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(600.0, 520.0));
        let frame = |events: Vec<egui::Event>| {
            let raw = egui::RawInput { screen_rect: Some(screen), events, ..Default::default() };
            let mut act = WristAction::default();
            let _ = ctx.run(raw, |ctx| act = show(ctx, &d));
            act
        };
        frame(vec![]);
        let mut hits = Vec::new();
        for y in (0..520).step_by(8) {
            for x in (0..600).step_by(8) {
                let p = egui::pos2(x as f32, y as f32);
                frame(vec![egui::Event::PointerMoved(p)]);
                let btn = |pressed| egui::Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
                let a = frame(vec![btn(true)]);
                let b = frame(vec![btn(false)]);
                let v = a.volume_delta + b.volume_delta;
                if v != 0.0 {
                    hits.push((x, y, v));
                }
            }
        }
        assert!(hits.iter().any(|h| h.2 > 0.0), "no click raised the volume");
        assert!(hits.iter().any(|h| h.2 < 0.0), "no click lowered the volume");
    }
}
