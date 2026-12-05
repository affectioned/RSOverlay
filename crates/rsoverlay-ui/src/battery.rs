//! Tracked-device battery widget + low-battery alerts.
//!
//! The UI crate stays OpenVR-agnostic: the app polls `IVRSystem` and
//! hands us plain [`BatteryReading`]s. Everything here is pure so the
//! alert hysteresis is unit-testable without a headset.

use crate::icons::{self, icon};
use crate::theme;
use rsoverlay_notify::Notification;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct BatteryReading {
    /// Stable per-session key (the OpenVR device index).
    pub id: u32,
    /// "HMD", "Left hand", "Tracker · VIVE Tracker 3.0", …
    pub label: String,
    /// 0.0..=1.0
    pub fraction: f32,
    pub charging: bool,
    /// SteamVR has no level for it: shown as "–", no estimate, alert or
    /// OSC value.
    pub unknown: bool,
    /// The device's SteamVR icon as an alpha mask (white, shape in alpha),
    /// loaded from the user's SteamVR install. `None` → our own icon.
    pub icon: Option<std::sync::Arc<egui::ColorImage>>,
}

/// Texture for a reading's SteamVR icon, uploaded once per image (the app
/// reuses one `Arc` per icon file, so the key is stable across polls).
fn icon_texture(ctx: &egui::Context, r: &BatteryReading) -> Option<(egui::TextureId, egui::Vec2)> {
    let img = r.icon.as_ref()?;
    let size = egui::vec2(img.size[0] as f32, img.size[1] as f32);
    let key = egui::Id::new(("device-icon", std::sync::Arc::as_ptr(img) as usize));
    if let Some(t) = ctx.data(|d| d.get_temp::<egui::TextureHandle>(key)) {
        return Some((t.id(), size));
    }
    // Created outside `data_mut`: load_texture locks the context too.
    let t = ctx.load_texture(format!("device-icon-{}", r.id), (**img).clone(), egui::TextureOptions::LINEAR);
    let id = t.id();
    ctx.data_mut(|d| d.insert_temp(key, t));
    Some((id, size))
}

/// Draw a device's icon fitted inside `rect` (aspect kept) in `tint`:
/// its SteamVR icon when there is one, else our headset / controller.
pub fn paint_device_icon(ui: &egui::Ui, r: &BatteryReading, rect: egui::Rect, tint: egui::Color32) {
    match icon_texture(ui.ctx(), r) {
        Some((id, size)) => {
            let s = (rect.width() / size.x).min(rect.height() / size.y);
            let fit = egui::Rect::from_center_size(rect.center(), size * s);
            egui::Image::new((id, fit.size())).tint(tint).paint_at(ui, fit);
        }
        None => {
            let src = if r.label == "HMD" { crate::icons::HEADSET } else { crate::icons::CONTROLLER };
            crate::icons::icon(src, rect.height(), tint).paint_at(ui, rect);
        }
    }
}

/// Playtime estimate from each device's recent discharge (or charge)
/// rate: least-squares slope over the last [`EST_WINDOW_S`]. Battery %
/// moves in 1 % steps, so it waits for [`EST_MIN_SPAN_S`] of history and
/// a [`EST_MIN_DELTA`] change before claiming anything; plugging in or
/// unplugging restarts the history.
#[derive(Default)]
pub struct BatteryEstimator {
    hist: std::collections::HashMap<u32, (bool, std::collections::VecDeque<(f64, f32)>)>,
    /// Device id → its kind (both hands are "controller"), for borrowing
    /// a sibling's drain rate.
    kinds: std::collections::HashMap<u32, String>,
}

/// Both controllers of a pair are one kind; anything else is its own.
fn kind(label: &str) -> String {
    if label.ends_with("hand") {
        "controller".into()
    } else {
        label.to_owned()
    }
}

/// An hour: controllers that last many hours lose 2 % only every half
/// hour or so, and a 15-minute window never saw the 2 % it waits for
/// (owner, Steam Frame controllers: no playtime ever showed).
pub const EST_WINDOW_S: f64 = 60.0 * 60.0;
pub const EST_MIN_SPAN_S: f64 = 120.0;
pub const EST_MIN_DELTA: f32 = 0.02;

#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Estimate {
    /// Seconds until empty (discharging) or full (charging).
    pub secs: f64,
    pub charging: bool,
}

impl BatteryEstimator {
    pub fn update(&mut self, now_s: f64, readings: &[BatteryReading]) {
        for r in readings.iter().filter(|r| !r.unknown) {
            let (charging, q) = self.hist.entry(r.id).or_insert_with(|| (r.charging, Default::default()));
            if *charging != r.charging {
                *charging = r.charging;
                q.clear();
            }
            q.push_back((now_s, r.fraction));
            while q.front().is_some_and(|(t, _)| now_s - t > EST_WINDOW_S) {
                q.pop_front();
            }
        }
        self.hist.retain(|id, _| readings.iter().any(|r| r.id == *id));
        self.kinds = readings.iter().map(|r| (r.id, kind(&r.label))).collect();
    }

    /// Playtime from the device's own history; until it has enough, a
    /// discharging controller borrows the other controller's drain rate
    /// (tester: only one of two controllers showed a playtime: one had
    /// dropped 2 % already, the other not yet).
    pub fn estimate(&self, r: &BatteryReading) -> Option<Estimate> {
        if r.unknown {
            return None;
        }
        if let Some(e) = self.own(r) {
            return Some(e);
        }
        let (charging, _) = self.hist.get(&r.id)?;
        if *charging {
            return None;
        }
        let k = self.kinds.get(&r.id)?;
        let rate = self
            .kinds
            .iter()
            .filter(|(id, kk)| **id != r.id && *kk == k)
            .filter_map(|(id, _)| self.slope(*id))
            .filter(|(slope, charging)| !charging && *slope < 0.0)
            .map(|(slope, _)| -slope)
            .next()?;
        let secs = f64::from(r.fraction) / rate;
        (secs.is_finite() && secs < 48.0 * 3600.0).then_some(Estimate { secs, charging: false })
    }

    fn own(&self, r: &BatteryReading) -> Option<Estimate> {
        let (slope, charging) = self.slope(r.id)?;
        let secs = if charging {
            if slope <= 0.0 {
                return None;
            }
            f64::from(1.0 - r.fraction) / slope
        } else {
            if slope >= 0.0 {
                return None;
            }
            f64::from(r.fraction) / -slope
        };
        (secs.is_finite() && secs < 48.0 * 3600.0).then_some(Estimate { secs, charging })
    }

    /// Least-squares fraction per second over the window, once there's
    /// enough history to trust it.
    fn slope(&self, id: u32) -> Option<(f64, bool)> {
        let (charging, q) = self.hist.get(&id)?;
        let (t0, f0) = *q.front()?;
        let (t1, _) = *q.back()?;
        let span = t1 - t0;
        let lo = q.iter().map(|(_, f)| *f).fold(f32::MAX, f32::min);
        let hi = q.iter().map(|(_, f)| *f).fold(f32::MIN, f32::max);
        if span < EST_MIN_SPAN_S || hi - lo < EST_MIN_DELTA {
            return None;
        }
        // Least-squares slope (fraction per second).
        let n = q.len() as f64;
        let mt = q.iter().map(|(t, _)| t - t0).sum::<f64>() / n;
        let mf = q.iter().map(|(_, f)| f64::from(*f - f0)).sum::<f64>() / n;
        let (mut num, mut den) = (0.0, 0.0);
        for (t, f) in q {
            let dt = t - t0 - mt;
            num += dt * (f64::from(*f - f0) - mf);
            den += dt * dt;
        }
        if den <= 0.0 {
            return None;
        }
        Some((num / den, *charging))
    }
}

/// A lightning bolt (charging mark, Tabler's filled bolt) filling `rect`.
pub fn paint_bolt(painter: &egui::Painter, rect: egui::Rect, color: egui::Color32) {
    crate::icons::paint(painter, crate::icons::BOLT, rect.expand(rect.width().min(rect.height()) * 0.15), color);
}

/// Some devices don't tell SteamVR they're charging until they're full
/// (tester: the charging mark only ever showed at 100 %). A battery whose
/// level climbs [`CHARGE_RISE`] above its low point counts as charging
/// until it drops [`CHARGE_FALL`] below its high point. The rise is 2 %:
/// a resting battery can bounce up 1 %, which marked controllers as
/// charging and hid their playtime estimates (tester).
#[derive(Default)]
pub struct ChargeSense {
    /// Per device: (low point, high point, rising).
    seen: std::collections::HashMap<u32, (f32, f32, bool)>,
}

pub const CHARGE_RISE: f32 = 0.02;
pub const CHARGE_FALL: f32 = 0.01;

impl ChargeSense {
    pub fn apply(&mut self, readings: &mut [BatteryReading]) {
        for r in readings.iter_mut().filter(|r| !r.unknown) {
            let f = r.fraction;
            let e = self.seen.entry(r.id).or_insert((f, f, false));
            if e.2 {
                e.1 = e.1.max(f);
                if f <= e.1 - CHARGE_FALL + 1e-4 {
                    *e = (f, f, false);
                }
            } else {
                e.0 = e.0.min(f);
                if f >= e.0 + CHARGE_RISE - 1e-4 {
                    *e = (f, f, true);
                }
            }
            r.charging |= e.2;
        }
        self.seen.retain(|id, _| readings.iter().any(|r| r.id == *id));
    }
}

/// "2h 05m" / "45m" / "<1m".
pub fn format_duration(secs: f64) -> String {
    let m = (secs / 60.0).round() as u64;
    match m {
        0 => "<1m".into(),
        m if m < 60 => format!("{m}m"),
        m => format!("{}h {:02}m", m / 60, m % 60),
    }
}

/// Re-arm margin above the threshold. Without it a device hovering at
/// the threshold (19 % ↔ 20 % jitter) would re-alert every poll.
pub const REARM_MARGIN_PCT: u8 = 5;

/// Fires one toast per device when it drops below `warn_pct` while
/// discharging. Re-arms once the device charges or climbs back above
/// `warn_pct + REARM_MARGIN_PCT`.
#[derive(Default)]
pub struct LowBatteryWatch {
    /// Bitset of device indices already alerted. OpenVR caps tracked
    /// devices at 64, so one u64 covers every index.
    alerted: u64,
}

impl LowBatteryWatch {
    pub fn update(&mut self, readings: &[BatteryReading], warn_pct: u8) -> Vec<Notification> {
        let warn = f32::from(warn_pct) / 100.0;
        let rearm = f32::from(warn_pct.saturating_add(REARM_MARGIN_PCT)) / 100.0;
        let mut out = Vec::new();
        for r in readings.iter().filter(|r| !r.unknown) {
            let Some(bit) = 1u64.checked_shl(r.id) else { continue };
            let armed = self.alerted & bit == 0;
            if r.charging || r.fraction >= rearm {
                self.alerted &= !bit;
            } else if armed && r.fraction < warn {
                self.alerted |= bit;
                out.push(Notification {
                    title: format!("{} battery low", r.label),
                    content: format!("{}% remaining", pct(r.fraction)),
                    timeout: 6.0,
                    ..Default::default()
                });
            }
        }
        out
    }
}

impl BatteryReading {
    /// "83%", or "–" when SteamVR has no level.
    pub fn level_text(&self) -> String {
        if self.unknown {
            "–".into()
        } else {
            format!("{}%", pct(self.fraction))
        }
    }

    /// Below `warn_pct` and not charging (never for an unknown level).
    pub fn is_low(&self, warn_pct: u32) -> bool {
        !self.unknown && !self.charging && pct(self.fraction) < warn_pct
    }
}

fn pct(fraction: f32) -> u32 {
    (fraction * 100.0).round() as u32
}

/// Dashboard card. `warn_pct` is editable inline.
#[allow(clippy::too_many_arguments)]
pub fn card(
    ui: &mut egui::Ui,
    readings: &[BatteryReading],
    hidden: &mut Vec<String>,
    estimates: &BatteryEstimator,
    warn_pct: &mut u8,
    sound: &mut bool,
    steamvr_icons: &mut bool,
    osc: &mut BatteryOsc,
    accent: egui::Color32,
) {
    theme::card().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.add(icon(icons::BATTERY, 18.0, crate::theme::fg_muted()));
            ui.add_space(6.0);
            ui.label(theme::card_title("Battery"));
            crate::widgets::popout_button(ui, "Battery", accent);
        });
        ui.add_space(6.0);
        if readings.is_empty() {
            ui.label(theme::body_muted("no battery-reporting devices"));
        }
        for r in readings.iter().filter(|r| !hidden.contains(&r.label)) {
            row(ui, r, estimates.estimate(r), *warn_pct, accent);
        }
        device_toggles(ui, readings, hidden);
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.label(theme::body_muted("warn below"));
            crate::theme::fit_slider(ui);
            ui.add(egui::Slider::new(warn_pct, 5..=50).suffix("%"));
        });
        ui.checkbox(sound, "chime when low").on_hover_text("Play a short chime in VR with the low-battery alert");
        ui.checkbox(steamvr_icons, "SteamVR device icons")
            .on_hover_text("Show each device with the icon from your own SteamVR install (Index, Quest, Vive, trackers…). Off: RSOverlay's own icons.");
        ui.checkbox(&mut osc.enabled, "send to VRChat avatar").on_hover_text(format!(
            "OSC /avatar/parameters/{p}/HMD, {p}/LeftHand, {p}/Charging/HMD ... (float 0-1 / bool)",
            p = osc.prefix
        ));
    });
}

/// "Devices": a checkbox per device to show / hide it. Hidden devices
/// that aren't connected right now stay listed so they can be shown again.
fn device_toggles(ui: &mut egui::Ui, readings: &[BatteryReading], hidden: &mut Vec<String>) {
    let mut labels: Vec<String> = readings.iter().map(|r| r.label.clone()).collect();
    labels.extend(hidden.iter().filter(|h| !labels.contains(h)).cloned().collect::<Vec<_>>());
    if labels.is_empty() {
        return;
    }
    let title = if hidden.is_empty() { "Devices".to_string() } else { format!("Devices ({} hidden)", hidden.len()) };
    egui::CollapsingHeader::new(theme::body_muted(&title)).id_source("battery-devices").show(ui, |ui| {
        for label in labels {
            let mut shown = !hidden.contains(&label);
            if ui.checkbox(&mut shown, label.as_str()).on_hover_text("Hidden devices don't show anywhere and don't raise low-battery alerts").changed() {
                if shown {
                    hidden.retain(|h| *h != label);
                } else {
                    hidden.push(label);
                }
            }
        }
    });
}

fn row(ui: &mut egui::Ui, r: &BatteryReading, est: Option<Estimate>, warn_pct: u8, accent: egui::Color32) {
    let low = !r.unknown && !r.charging && pct(r.fraction) < u32::from(warn_pct);
    let fill = if low { theme::DANGER } else { accent };
    ui.horizontal(|ui| {
        let (ir, _) = ui.allocate_exact_size(egui::vec2(26.0, 20.0), egui::Sense::hover());
        paint_device_icon(ui, r, ir, fill);
        ui.label(theme::body_muted(&r.label));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let text = if r.unknown {
                "–".to_string()
            } else if r.charging {
                format!("⚡{}%", pct(r.fraction))
            } else {
                format!("{}%", pct(r.fraction))
            };
            ui.monospace(egui::RichText::new(text).color(fill).size(theme::SIZE_BODY));
            if let Some(e) = est {
                let t = if e.charging {
                    format!("full in ~{}", format_duration(e.secs))
                } else {
                    format!("~{} left", format_duration(e.secs))
                };
                ui.label(egui::RichText::new(t).size(theme::SIZE_CAPTION + 1.0).color(theme::fg_muted()));
            }
        });
    });
    // Thin level bar under the label; painter-drawn so it stays 3px on
    // every pixels-per-point.
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 3.0), egui::Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, 1.5, crate::theme::veil(0x18));
    // Bar glides to new readings instead of jumping every 5 s poll.
    let shown = crate::motion::value(ui.ctx(), egui::Id::new(("battery-bar", r.id)), r.fraction.clamp(0.0, 1.0), crate::motion::SLOW);
    let mut filled = rect;
    filled.set_width(rect.width() * shown);
    p.rect_filled(filled, 1.5, fill);
    ui.add_space(4.0);
}

/// Publishes battery levels as VRChat avatar parameters:
/// `<prefix>/<Device>` float 0..1 and `<prefix>/Charging/<Device>` bool.
/// Sends a device only when its level moved >= 1 % or charging flipped,
/// plus a full resend every [`OSC_HEARTBEAT`] so an avatar loaded
/// mid-session picks the values up.
pub struct BatteryOsc {
    pub enabled: bool,
    pub prefix: String,
    last: std::collections::HashMap<u32, (f32, bool)>,
    last_full: Option<std::time::Instant>,
}

pub const OSC_HEARTBEAT: std::time::Duration = std::time::Duration::from_secs(30);

impl Default for BatteryOsc {
    fn default() -> Self {
        Self { enabled: false, prefix: "RSO/Battery".into(), last: Default::default(), last_full: None }
    }
}

impl BatteryOsc {
    pub fn messages(
        &mut self,
        readings: &[BatteryReading],
        now: std::time::Instant,
    ) -> Vec<(String, rsoverlay_osc::OscValue)> {
        use rsoverlay_osc::OscValue;
        if !self.enabled {
            return Vec::new();
        }
        let full = self.last_full.is_none_or(|t| now.duration_since(t) >= OSC_HEARTBEAT);
        if full {
            self.last_full = Some(now);
        }
        let mut out = Vec::new();
        for r in readings.iter().filter(|r| !r.unknown) {
            let changed = match self.last.get(&r.id) {
                None => true,
                Some(&(f, c)) => (f - r.fraction).abs() >= 0.01 || c != r.charging,
            };
            if !(full || changed) {
                continue;
            }
            self.last.insert(r.id, (r.fraction, r.charging));
            let dev = osc_device_name(r);
            out.push((format!("{}/{dev}", self.prefix), OscValue::Float32(r.fraction.clamp(0.0, 1.0))));
            out.push((format!("{}/Charging/{dev}", self.prefix), OscValue::Bool(r.charging)));
        }
        out
    }
}

/// Avatar-parameter-safe device name: `HMD`, `LeftHand`, `RightHand`,
/// `Tracker<index>`, else `Device<index>`.
pub fn osc_device_name(r: &BatteryReading) -> String {
    match r.label.as_str() {
        "HMD" => "HMD".into(),
        "Left hand" => "LeftHand".into(),
        "Right hand" => "RightHand".into(),
        l if l.starts_with("Tracker") => format!("Tracker{}", r.id),
        _ => format!("Device{}", r.id),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rising_battery_counts_as_charging() {
        let mut s = ChargeSense::default();
        let mut at = |f: f32, reported: bool| {
            let mut r = vec![BatteryReading { id: 1, label: "Left hand".into(), fraction: f, charging: reported, unknown: false, icon: None }];
            s.apply(&mut r);
            r[0].charging
        };
        assert!(!at(0.50, false));
        assert!(!at(0.49, false), "discharging");
        assert!(!at(0.495, false), "jitter isn't charging");
        assert!(!at(0.50, false), "a 1 % bounce isn't charging");
        assert!(at(0.51, false), "climbed 2 % from its low: charging");
        assert!(at(0.62, false));
        assert!(at(0.615, false), "a wobble keeps it");
        assert!(!at(0.61, false), "dropped 1 % from its high: unplugged");
        assert!(at(0.40, true), "SteamVR's own flag always wins");
    }

    fn r(id: u32, fraction: f32, charging: bool) -> BatteryReading {
        BatteryReading { id, label: format!("dev{id}"), fraction, charging, ..Default::default() }
    }

    #[test]
    fn alerts_once_per_crossing() {
        let mut w = LowBatteryWatch::default();
        assert!(w.update(&[r(1, 0.50, false)], 20).is_empty());
        assert_eq!(w.update(&[r(1, 0.19, false)], 20).len(), 1);
        assert!(w.update(&[r(1, 0.15, false)], 20).is_empty());
    }

    #[test]
    fn hysteresis_blocks_jitter() {
        let mut w = LowBatteryWatch::default();
        w.update(&[r(1, 0.19, false)], 20);
        // Climbs to 21 % (below 20 + 5) and drops again: no re-alert.
        assert!(w.update(&[r(1, 0.21, false)], 20).is_empty());
        assert!(w.update(&[r(1, 0.19, false)], 20).is_empty());
        // Clears the re-arm margin, then drops: alerts again.
        w.update(&[r(1, 0.25, false)], 20);
        assert_eq!(w.update(&[r(1, 0.18, false)], 20).len(), 1);
    }

    #[test]
    fn charging_rearms_and_suppresses() {
        let mut w = LowBatteryWatch::default();
        w.update(&[r(2, 0.10, false)], 20);
        assert!(w.update(&[r(2, 0.10, true)], 20).is_empty());
        assert_eq!(w.update(&[r(2, 0.10, false)], 20).len(), 1);
    }

    #[test]
    fn osc_sends_on_change_and_heartbeat() {
        use std::time::{Duration, Instant};
        let mut o = BatteryOsc { enabled: true, ..Default::default() };
        let t0 = Instant::now();
        let hmd = |f, c| BatteryReading { label: "HMD".into(), ..r(0, f, c) };
        let first = o.messages(&[hmd(0.80, false)], t0);
        assert_eq!(first.len(), 2);
        assert_eq!(first[0].0, "RSO/Battery/HMD");
        assert_eq!(first[1].0, "RSO/Battery/Charging/HMD");
        // < 1 % drift, before heartbeat: silent.
        assert!(o.messages(&[hmd(0.805, false)], t0 + Duration::from_secs(5)).is_empty());
        // Charging flip: resend.
        assert_eq!(o.messages(&[hmd(0.805, true)], t0 + Duration::from_secs(10)).len(), 2);
        // Heartbeat: resend even unchanged.
        assert_eq!(o.messages(&[hmd(0.805, true)], t0 + OSC_HEARTBEAT).len(), 2);
    }

    #[test]
    fn osc_names_and_disabled() {
        let mut o = BatteryOsc::default();
        assert!(o.messages(&[r(0, 0.5, false)], std::time::Instant::now()).is_empty());
        let mut t = r(5, 0.5, false);
        t.label = "Tracker x".into();
        assert_eq!(osc_device_name(&t), "Tracker5");
        t.label = "Left hand".into();
        assert_eq!(osc_device_name(&t), "LeftHand");
    }

    fn rd(id: u32, f: f32, charging: bool) -> BatteryReading {
        BatteryReading { id, label: "HMD".into(), fraction: f, charging, ..Default::default() }
    }

    #[test]
    fn a_controller_without_history_yet_borrows_its_pairs_rate() {
        let hand = |id, label: &str, f| BatteryReading { id, label: label.into(), fraction: f, charging: false, ..Default::default() };
        let mut e = BatteryEstimator::default();
        // Left drains 1 %/min; right has sat on 80 % so far.
        for i in 0..=120 {
            let t = i as f64 * 5.0;
            e.update(t, &[hand(1, "Left hand", 0.9 - t as f32 / 6000.0), hand(2, "Right hand", 0.8)]);
        }
        let right = hand(2, "Right hand", 0.8);
        let est = e.estimate(&right).expect("borrowed estimate");
        assert!((est.secs - 0.8 * 6000.0).abs() < 300.0, "{}", est.secs);
        // The headset never borrows from a controller.
        e.update(605.0, &[hand(1, "Left hand", 0.8), hand(2, "Right hand", 0.8), BatteryReading { id: 0, label: "HMD".into(), fraction: 0.7, ..Default::default() }]);
        assert!(e.estimate(&BatteryReading { id: 0, label: "HMD".into(), fraction: 0.7, ..Default::default() }).is_none());
    }

    #[test]
    fn estimate_needs_history_then_tracks_drain() {
        let mut e = BatteryEstimator::default();
        // 1 % per minute, sampled every 5 s.
        let mut last = rd(0, 1.0, false);
        for i in 0..=120 {
            let t = i as f64 * 5.0;
            last = rd(0, 1.0 - (t / 60.0) as f32 * 0.01, false);
            e.update(t, std::slice::from_ref(&last));
            if t < EST_MIN_SPAN_S {
                assert!(e.estimate(&last).is_none(), "too early at {t}s");
            }
        }
        // At 90 %, 1 %/min -> ~90 minutes left.
        let est = e.estimate(&last).expect("estimate after 10 min");
        assert!(!est.charging);
        assert!((est.secs / 60.0 - 90.0).abs() < 2.0, "{}", est.secs / 60.0);
    }

    /// Long-lasting controllers: 4 %/h, whole-percent readings that
    /// bounce 1 % up and down. An estimate shows within about half an
    /// hour, and it's in the right range.
    #[test]
    fn a_slow_drain_still_gets_an_estimate() {
        let mut e = BatteryEstimator::default();
        let mut first = None;
        let mut last = rd(0, 0.78, false);
        for i in 0..=720 {
            let t = i as f64 * 5.0;
            let true_pct = 78.0 - 4.0 * t / 3600.0;
            let bounce = if i % 3 == 0 { 0.6 } else { 0.0 };
            last = rd(0, ((true_pct + bounce).floor() / 100.0) as f32, false);
            e.update(t, std::slice::from_ref(&last));
            if first.is_none() && e.estimate(&last).is_some() {
                first = Some(t);
            }
        }
        let first = first.expect("no estimate in an hour");
        assert!(first <= 40.0 * 60.0, "first estimate after {} min", first / 60.0);
        // 74 % at 4 %/h: about 18.5 h.
        let h = e.estimate(&last).unwrap().secs / 3600.0;
        assert!((14.0..24.0).contains(&h), "{h} h");
    }

    #[test]
    fn plugging_in_resets_and_reports_time_to_full() {
        let mut e = BatteryEstimator::default();
        for i in 0..60 {
            e.update(i as f64 * 5.0, &[rd(0, 0.5 - i as f32 * 0.001, false)]);
        }
        e.update(300.0, &[rd(0, 0.44, true)]);
        assert!(e.estimate(&rd(0, 0.44, true)).is_none(), "history restarted");
        let mut r = rd(0, 0.44, true);
        for i in 1..=60 {
            r = rd(0, 0.44 + i as f32 * 0.002, true); // +2.4 %/min
            e.update(300.0 + i as f64 * 5.0, std::slice::from_ref(&r));
        }
        let est = e.estimate(&r).unwrap();
        assert!(est.charging);
        assert!((est.secs / 60.0 - (1.0 - 0.56) / 0.024).abs() < 1.0);
    }

    /// Owner: a third tracker SteamVR gives no level for. Listed as "–",
    /// never low, never estimated, nothing sent over OSC.
    #[test]
    fn an_unknown_level_is_shown_but_never_used() {
        let t = BatteryReading { id: 7, label: "Tracker · VIVE Tracker 3.0".into(), unknown: true, ..Default::default() };
        let other = BatteryReading { id: 8, label: t.label.clone(), fraction: 0.9, ..Default::default() };
        assert_eq!(t.level_text(), "–");
        assert!(!t.is_low(20));
        let mut e = BatteryEstimator::default();
        for i in 0..=200 {
            let o = BatteryReading { fraction: 0.9 - i as f32 * 0.001, ..other.clone() };
            e.update(i as f64 * 5.0, &[t.clone(), o]);
        }
        assert!(e.estimate(&t).is_none(), "borrowed a sibling's rate");
        assert!(LowBatteryWatch::default().update(std::slice::from_ref(&t), 20).is_empty());
    }

    #[test]
    fn duration_format() {
        assert_eq!(format_duration(20.0), "<1m");
        assert_eq!(format_duration(45.0 * 60.0), "45m");
        assert_eq!(format_duration(125.0 * 60.0), "2h 05m");
    }

    #[test]
    fn devices_tracked_independently() {
        let mut w = LowBatteryWatch::default();
        let n = w.update(&[r(0, 0.1, false), r(63, 0.1, false), r(64, 0.1, false)], 20);
        // Index 64 is out of OpenVR's range and ignored rather than wrapping.
        assert_eq!(n.len(), 2);
    }
}
