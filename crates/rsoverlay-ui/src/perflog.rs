//! Settings › Performance log: record how games ran, and look back.

use crate::icons;
use crate::theme;
use rsoverlay_core::perflog::{self, Summary};
use std::sync::mpsc::Receiver;

/// Sessions listed before "Show all".
const SHORT_LIST: usize = 6;

#[derive(Default)]
pub struct PerfLog {
    pub enabled: bool,
    /// The game being recorded right now (the VR loop sets it).
    pub recording: Option<String>,
    sessions: Vec<Summary>,
    /// Read on a thread: up to a hundred small files.
    loading: Option<Receiver<Vec<Summary>>>,
    loaded: bool,
    /// The session whose details are open.
    open: Option<String>,
    all: bool,
}

/// Local time for file names: "2026-12-03 20-15-00".
pub fn stamp(unix: u64) -> String {
    local(unix, "%Y-%m-%d %H-%M-%S")
}

fn local(unix: u64, fmt: &str) -> String {
    use chrono::TimeZone;
    chrono::Local.timestamp_opt(unix as i64, 0).single().map(|t| t.format(fmt).to_string()).unwrap_or_default()
}

fn duration(secs: f64) -> String {
    let m = (secs / 60.0).round() as u64;
    if m >= 60 {
        format!("{} h {:02} min", m / 60, m % 60)
    } else {
        format!("{m} min")
    }
}

impl PerfLog {
    /// A session was finished: read the history again when it's shown.
    pub fn refresh(&mut self) {
        self.loaded = false;
    }

    /// Made-up history for screenshots; never reads this PC's.
    pub fn demo(&mut self) {
        let wave = |base: f32, dip: f32| -> Vec<f32> {
            (0..200).map(|i| base - dip * ((i as f32 * 0.13).sin().abs() * (i as f32 * 0.031).cos()).max(0.0)).collect()
        };
        let base = Summary {
            hz: 90.0,
            frames: 400_000,
            presents: 400_000,
            dropped: 212,
            core_pct: Some(71.0),
            gpu_pct: Some(88.0),
            vram_max: Some(11_400 << 20),
            gpu_temp_max: Some(71.0),
            ..Default::default()
        };
        self.enabled = true;
        self.loaded = true;
        self.recording = Some("VRChat".into());
        self.sessions = vec![
            Summary { game: "VRChat".into(), file: "a".into(), start: 1_796_000_000, secs: 8040.0, fps: 71.4, fps_low: 38.9, gpu_ms: [9.1, 14.8], cpu_ms: [11.9, 24.0], reprojected: 88_000, graph: wave(84.0, 45.0), ..base.clone() },
            Summary { game: "Beat Saber".into(), file: "b".into(), start: 1_795_920_000, secs: 2520.0, fps: 89.8, fps_low: 87.0, gpu_ms: [5.2, 7.9], cpu_ms: [3.1, 4.4], reprojected: 300, graph: wave(90.0, 4.0), ..base.clone() },
            Summary { game: "Half-Life: Alyx".into(), file: "c".into(), start: 1_795_800_000, secs: 5760.0, fps: 84.2, fps_low: 57.5, gpu_ms: [10.4, 13.9], cpu_ms: [5.0, 8.2], reprojected: 21_000, graph: wave(90.0, 25.0), ..base },
        ];
        self.open = Some("a".into());
    }

    pub fn card(&mut self, ui: &mut egui::Ui, accent: egui::Color32) {
        if !self.loaded && self.loading.is_none() {
            let (tx, rx) = std::sync::mpsc::channel();
            let ctx = ui.ctx().clone();
            std::thread::spawn(move || {
                let _ = tx.send(perflog::load_and_prune(&perflog::dir()));
                ctx.request_repaint();
            });
            self.loading = Some(rx);
            self.loaded = true;
        }
        if let Some(Ok(v)) = self.loading.as_ref().map(|rx| rx.try_recv()) {
            self.sessions = v;
            self.loading = None;
        }
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            crate::views::card_header(ui, icons::PULSE, "Performance log", accent);
            ui.checkbox(&mut self.enabled, "Record how games run in VR")
                .on_hover_text("Frame rate, CPU and GPU frame times, reprojection, load and GPU temperature, once a second. Stays on this PC.");
            if self.enabled {
                ui.label(theme::body_muted(&match &self.recording {
                    Some(g) => format!("Recording {g}"),
                    None => "Waiting for a game in VR".into(),
                }));
            }
            if self.sessions.is_empty() {
                if !self.enabled {
                    ui.label(theme::body_muted("Off. Turn it on to see how each session went, and what slowed it down."));
                }
                return;
            }
            ui.add_space(8.0);
            let n = if self.all { self.sessions.len() } else { SHORT_LIST.min(self.sessions.len()) };
            let mut delete = None;
            for s in &self.sessions[..n] {
                let is_open = self.open.as_deref() == Some(s.file.as_str());
                if row(ui, s, is_open) {
                    self.open = (!is_open).then(|| s.file.clone());
                }
                if is_open {
                    if details(ui, s, accent) {
                        delete = Some(s.file.clone());
                    }
                    ui.add_space(6.0);
                }
            }
            if let Some(f) = delete {
                perflog::delete(&perflog::dir(), &f);
                self.sessions.retain(|s| s.file != f);
            }
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if self.sessions.len() > SHORT_LIST && ui.button(if self.all { "Show fewer" } else { "Show all" }).clicked() {
                    self.all = !self.all;
                }
                if ui
                    .button("Open folder")
                    .on_hover_text("One CSV per session (a row per second) for a spreadsheet. The last 100 sessions are kept.")
                    .clicked()
                {
                    rsoverlay_core::update::open_performance_folder();
                }
            });
        });
    }
}

/// One session in the list; true when clicked.
fn row(ui: &mut egui::Ui, s: &Summary, open: bool) -> bool {
    use egui::{Align2, FontId};
    let (rect, r) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 44.0), egui::Sense::click());
    if open || r.hovered() {
        ui.painter().rect_filled(rect, 8.0, theme::bg_raised());
    }
    let right = ui.painter().with_clip_rect(rect).text(
        rect.right_center() - egui::vec2(8.0, 0.0),
        Align2::RIGHT_CENTER,
        format!("{:.0} fps · 1% low {:.0}", s.fps, s.fps_low),
        FontId::monospace(theme::SIZE_CAPTION + 1.0),
        if s.held_back_by().is_some() { theme::DANGER } else { theme::fg_primary() },
    );
    let left = ui.painter().with_clip_rect(egui::Rect::from_min_max(rect.min, egui::pos2(right.left() - 8.0, rect.bottom())));
    left.text(rect.left_top() + egui::vec2(8.0, 4.0), Align2::LEFT_TOP, &s.game, FontId::proportional(theme::SIZE_BODY), theme::fg_primary());
    left.text(
        rect.left_bottom() + egui::vec2(8.0, -4.0),
        Align2::LEFT_BOTTOM,
        format!("{} · {}", local(s.start, "%d %b %H:%M"), duration(s.secs)),
        FontId::proportional(theme::SIZE_CAPTION + 1.0),
        theme::fg_muted(),
    );
    r.clicked()
}

/// The open session; true when Delete was pressed.
fn details(ui: &mut egui::Ui, s: &Summary, accent: egui::Color32) -> bool {
    let (r, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 72.0), egui::Sense::hover());
    ui.painter().rect_filled(r, 8.0, theme::bg_raised());
    let inner = r.shrink(8.0);
    let top = s.graph.iter().copied().fold(s.hz.max(1.0), f32::max) * 1.05;
    let y = |v: f32| inner.bottom() - inner.height() * (v / top).clamp(0.0, 1.0);
    ui.painter().hline(inner.x_range(), y(s.hz), egui::Stroke::new(1.0_f32, theme::veil(0x30)));
    if s.graph.len() > 1 {
        let dx = inner.width() / (s.graph.len() - 1) as f32;
        let pts: Vec<egui::Pos2> = s.graph.iter().enumerate().map(|(i, v)| egui::pos2(inner.left() + dx * i as f32, y(*v))).collect();
        ui.painter().add(egui::Shape::line(pts, egui::Stroke::new(1.5_f32, accent)));
    }
    ui.painter().text(
        inner.left_bottom(),
        egui::Align2::LEFT_BOTTOM,
        format!("fps over time, line = {:.0} Hz", s.hz),
        egui::FontId::proportional(theme::SIZE_CAPTION),
        theme::fg_muted(),
    );
    ui.add_space(4.0);
    let line = |ui: &mut egui::Ui, k: &str, v: String, bad: bool, tip: &str| {
        ui.horizontal(|ui| {
            ui.label(theme::body_muted(k));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(egui::RichText::new(v).monospace().size(theme::SIZE_CAPTION + 1.0).color(if bad { theme::DANGER } else { theme::fg_primary() }));
            });
        })
        .response
        .on_hover_text(tip);
    };
    let budget = 1000.0 / s.hz.max(1.0);
    const TIP: &str = "Typical (half the frames are faster) and the slowest 1%. Red when the typical frame takes longer than the headset allows";
    line(ui, "GPU frame", format!("{:.1} ms · slowest 1% {:.1}", s.gpu_ms[0], s.gpu_ms[1]), s.gpu_ms[0] > budget, TIP);
    line(ui, "CPU frame", format!("{:.1} ms · slowest 1% {:.1}", s.cpu_ms[0], s.cpu_ms[1]), s.cpu_ms[0] > budget, TIP);
    let rp = s.reprojected_pct();
    line(ui, "Reprojected", format!("{rp:.1}% · {} dropped", s.dropped), rp > 10.0, "Frames SteamVR had to reuse because the game wasn't ready in time");
    let pct = |v: Option<f32>| v.map_or("–".to_string(), |v| format!("{v:.0}%"));
    line(ui, "Average load", format!("GPU {} · core {}", pct(s.gpu_pct), pct(s.core_pct)), false, "While the game was running; core = the busiest CPU core");
    if s.vram_max.is_some() || s.gpu_temp_max.is_some() {
        let v = s.vram_max.map(rsoverlay_sysinfo::format_bytes);
        let t = s.gpu_temp_max.map(|t| format!("{t:.0} °C"));
        line(ui, "GPU peak", v.into_iter().chain(t).collect::<Vec<_>>().join(" · "), false, "The most video memory in use and the hottest the GPU got");
    }
    ui.horizontal(|ui| {
        if let Some(w) = s.held_back_by() {
            ui.label(egui::RichText::new(format!("Held back mostly by the {w}")).color(theme::DANGER));
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| ui.small_button("Delete").clicked()).inner
    })
    .inner
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_and_stamps_read_well() {
        assert_eq!(duration(95.0), "2 min");
        assert_eq!(duration(3_900.0), "1 h 05 min");
        assert_eq!(stamp(1_796_000_000).len(), "2026-12-03 20-15-00".len());
    }
}
