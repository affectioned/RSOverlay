//! Session stats: how far you have turned (cable twist), how far you
//! have walked, and the frames SteamVR dropped or reprojected, since the
//! VR shell started (or the last reset).
//!
//! Everything here is plain arithmetic on numbers the VR loop already
//! has, with fixed-size state: no allocation, nothing to cost the loop.
//! Poses come from SteamVR's raw, uncalibrated tracking space, which
//! playspace movers (RSPlayspace previews and offsets, SpaceSync) and
//! recenters never move, so they cannot show up as walking or turning.
//! Angles follow SteamVR's convention seen from above: 0 = facing -Z,
//! positive = turned left (counter-clockwise).

use std::f32::consts::{PI, TAU};

/// Fastest believable head turn, radians per second (about 720 deg/s).
/// A bigger step between two samples is a tracking jump, not a turn.
const MAX_TURN_RATE: f32 = 4.0 * PI;
/// Looking this close to straight up or down, the heading is noise.
const MIN_HORIZONTAL_FORWARD: f32 = 0.25;
/// Movement below this since the last counted spot isn't walking: about
/// half a step. At 3 cm, looking around and swaying added up to metres
/// without a step taken (owner: "11 m", standing in place).
pub const WALK_STEP_M: f32 = 0.30;
/// The neck, in the head's frame (metres; -Z forward, +Y up): the eyes
/// swing around it when you turn or nod, so walking is measured here.
const NECK: [f32; 3] = [0.0, -0.10, 0.09];
/// More than this in one sample (and faster than a sprint) is a jump:
/// relocalisation or a teleport.
pub const WALK_JUMP_M: f32 = 0.5;
/// Fastest believable head speed, m/s, for samples after a tracking gap.
const MAX_SPEED: f32 = 6.0;

/// Wrap an angle to (-pi, pi].
pub fn wrap(a: f32) -> f32 {
    let r = (a + PI).rem_euclid(TAU) - PI;
    if r <= -PI {
        r + TAU
    } else {
        r
    }
}

/// Heading (yaw) and floor position (x, z) of a SteamVR 3x4 pose
/// matrix (rows of `[right, up, back, position]`). The heading is `None`
/// while looking nearly straight up or down.
pub fn head_of(m: &[[f32; 4]; 3]) -> (Option<f32>, [f32; 2]) {
    // Forward is -Z; project it on the floor.
    let (fx, fz) = (-m[0][2], -m[2][2]);
    let yaw = (fx.hypot(fz) >= MIN_HORIZONTAL_FORWARD).then(|| (-fx).atan2(-fz));
    (yaw, [m[0][3], m[2][3]])
}

/// The neck's floor position (x, z) under a raw-space head pose: turning
/// and nodding move the eyes, not this.
pub fn neck_of(m: &[[f32; 4]; 3]) -> [f32; 2] {
    let at = |r: usize| m[r][0] * NECK[0] + m[r][1] * NECK[1] + m[r][2] * NECK[2] + m[r][3];
    [at(0), at(2)]
}

/// Headsets without a cable to twist: the Steam Frame, and PC VR streamed
/// to standalone headsets (Quest, Pico, Vive Focus). `identity` is the
/// headset's model, manufacturer and type, lower-cased and joined.
pub fn wireless(identity: &str) -> bool {
    // The Rift CV1 / S are Oculus too, and wired.
    if identity.contains("rift") {
        return false;
    }
    ["frame", "quest", "oculus", "meta", "pico", "focus", "vrlink", "virtual desktop", "alvr"].iter().any(|w| identity.contains(w))
}

/// Running total of how far the user has physically turned (radians,
/// positive = left). One full turn = 2 pi. Survives tracking gaps (a turn
/// under half a revolution while untracked still counts) and ignores
/// tracking jumps.
#[derive(Clone, Copy, Debug, Default)]
pub struct Twist {
    /// Last heading and its time.
    last: Option<(f32, f64)>,
    total: f32,
}

impl Twist {
    /// Feed this sample's heading (`None` while the headset isn't
    /// tracking or looks straight up / down) at time `now` (seconds).
    pub fn update(&mut self, now: f64, yaw: Option<f32>) {
        let Some(y) = yaw else { return };
        if let Some((l, t)) = self.last {
            let d = wrap(y - l);
            // Gaps allow proportionally bigger steps; a jump is dropped
            // (the heading is re-anchored, nothing is counted).
            let allowed = MAX_TURN_RATE * ((now - t).max(0.0) as f32).max(1.0 / 60.0);
            if d.abs() <= allowed {
                self.total += d;
            }
        }
        self.last = Some((y, now));
    }

    pub fn turns(&self) -> f32 {
        self.total / TAU
    }

    pub fn reset(&mut self) {
        self.total = 0.0;
    }
}

/// Distance walked: the head's horizontal movement, with jitter and
/// jumps filtered out.
#[derive(Clone, Copy, Debug, Default)]
pub struct Walk {
    /// Where the last counted step ended (jitter is measured from here).
    anchor: Option<[f32; 2]>,
    /// The previous sample and its time (jumps are measured from here).
    last: Option<([f32; 2], f64)>,
    total: f32,
}

impl Walk {
    /// Feed this sample's floor position (`None` while untracked).
    pub fn update(&mut self, now: f64, pos: Option<[f32; 2]>) {
        let Some(p) = pos else { return };
        let dist = |a: [f32; 2], b: [f32; 2]| (a[0] - b[0]).hypot(a[1] - b[1]);
        if let Some((l, t)) = self.last {
            let dt = (now - t).max(0.0) as f32;
            if dist(l, p) > WALK_JUMP_M.max(MAX_SPEED * dt) {
                // Relocalisation or teleport: start over from here.
                self.anchor = Some(p);
            }
        }
        self.last = Some((p, now));
        match self.anchor {
            None => self.anchor = Some(p),
            Some(a) => {
                let d = dist(a, p);
                if d >= WALK_STEP_M {
                    self.total += d;
                    self.anchor = Some(p);
                }
            }
        }
    }

    pub fn metres(&self) -> f32 {
        self.total
    }

    pub fn reset(&mut self) {
        self.total = 0.0;
    }
}

/// `IVRCompositor::GetCumulativeStats`, the fields we use.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Cumulative {
    /// The game these counters belong to (0 = none running).
    pub pid: u32,
    pub presents: u32,
    pub dropped: u32,
    pub reprojected: u32,
}

/// Dropped and reprojected frames since the session started: deltas of
/// SteamVR's cumulative counters, which belong to the running game and
/// start over when a different one launches.
#[derive(Clone, Copy, Debug, Default)]
pub struct FrameStats {
    last: Option<Cumulative>,
    pub presents: u64,
    pub dropped: u64,
    pub reprojected: u64,
}

impl FrameStats {
    pub fn update(&mut self, r: Cumulative) {
        if r.pid == 0 {
            return;
        }
        match self.last {
            // First reading: whatever happened before we started isn't ours.
            None => {}
            Some(l) if l.pid == r.pid && r.presents >= l.presents && r.dropped >= l.dropped && r.reprojected >= l.reprojected => {
                self.presents += u64::from(r.presents - l.presents);
                self.dropped += u64::from(r.dropped - l.dropped);
                self.reprojected += u64::from(r.reprojected - l.reprojected);
            }
            // A game launched during the session (or its counters
            // restarted): all of its frames are ours.
            Some(_) => {
                self.presents += u64::from(r.presents);
                self.dropped += u64::from(r.dropped);
                self.reprojected += u64::from(r.reprojected);
            }
        }
        self.last = Some(r);
    }

    /// Start counting from now (the baseline stays, so the next reading
    /// adds only what happens after the reset).
    pub fn reset(&mut self) {
        self.presents = 0;
        self.dropped = 0;
        self.reprojected = 0;
    }
}

/// What the UI shows.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SessionStats {
    /// Net turns since the start, positive = turned left. `None` on a
    /// wireless headset (no cable to twist).
    pub turns: Option<f32>,
    pub walked_m: f32,
    /// Frame counters; `None` when SteamVR gives no compositor stats.
    pub frames: Option<FrameCounts>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameCounts {
    pub presents: u64,
    pub dropped: u64,
    pub reprojected: u64,
}

impl FrameCounts {
    /// Share of frames, 0..=100 (0 before any frame).
    pub fn pct(&self, n: u64) -> f32 {
        if self.presents == 0 {
            0.0
        } else {
            (100.0 * n as f64 / self.presents as f64).min(100.0) as f32
        }
    }
}

/// The tracker the VR loop owns.
#[derive(Clone, Copy, Debug, Default)]
pub struct Session {
    pub twist: Twist,
    pub walk: Walk,
    pub frames: FrameStats,
    /// Wireless headset: no cable counter.
    pub wireless: bool,
    /// Compositor stats have been read at least once.
    pub has_frames: bool,
}

impl Session {
    /// One HMD sample: the raw-space pose, `None` unless tracking is OK.
    pub fn head(&mut self, now: f64, pose: Option<&[[f32; 4]; 3]>) {
        let yaw = pose.and_then(|p| head_of(p).0);
        let pos = pose.map(neck_of);
        if !self.wireless {
            self.twist.update(now, yaw);
        }
        self.walk.update(now, pos);
    }

    pub fn compositor(&mut self, r: Cumulative) {
        self.has_frames = true;
        self.frames.update(r);
    }

    pub fn reset(&mut self) {
        self.twist.reset();
        self.walk.reset();
        self.frames.reset();
    }

    pub fn snapshot(&self) -> SessionStats {
        SessionStats {
            turns: (!self.wireless).then(|| self.twist.turns()),
            walked_m: self.walk.metres(),
            frames: self.has_frames.then_some(FrameCounts { presents: self.frames.presents, dropped: self.frames.dropped, reprojected: self.frames.reprojected }),
        }
    }
}

/// "1.5 turns left", "0.2 turns right", "No twist".
pub fn format_turns(turns: f32) -> String {
    let a = turns.abs();
    if a < 0.05 {
        return "No twist".into();
    }
    format!("{a:.1} {} {}", if (a - 1.0).abs() < 0.05 { "turn" } else { "turns" }, if turns > 0.0 { "left" } else { "right" })
}

/// "12 m", "1.34 km".
pub fn format_distance(m: f32) -> String {
    if m < 1000.0 {
        format!("{m:.0} m")
    } else {
        format!("{:.2} km", m / 1000.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STEP: f64 = 1.0 / 30.0;

    /// Head pose facing `yaw` at floor position (x, z).
    fn pose(yaw: f32, x: f32, z: f32) -> [[f32; 4]; 3] {
        // Forward (-Z column negated): f = (-sin yaw, 0, -cos yaw), so the
        // back axis is its negative.
        [[yaw.cos(), 0.0, yaw.sin(), x], [0.0, 1.0, 0.0, 1.6], [-yaw.sin(), 0.0, yaw.cos(), z]]
    }

    #[test]
    fn heading_and_position_from_a_pose() {
        let (y, p) = head_of(&pose(0.0, 1.0, 2.0));
        assert!(y.unwrap().abs() < 1e-6);
        assert_eq!(p, [1.0, 2.0]);
        // Turned left a quarter turn.
        let (y, _) = head_of(&pose(PI / 2.0, 0.0, 0.0));
        assert!((y.unwrap() - PI / 2.0).abs() < 1e-5);
        // Looking straight up: no heading.
        let up = [[1.0, 0.0, 0.0, 0.0], [0.0, 0.0, 1.0, 1.6], [0.0, -1.0, 0.0, 0.0]];
        assert_eq!(head_of(&up).0, None);
    }

    /// Head pose turned `yaw` and pitched `pitch` (nod) about the neck
    /// at floor position (x, z): the eyes sit ahead of and above it.
    fn look(yaw: f32, pitch: f32, x: f32, z: f32) -> [[f32; 4]; 3] {
        let (cy, sy, cp, sp) = (yaw.cos(), yaw.sin(), pitch.cos(), pitch.sin());
        // R = Ry(yaw) * Rx(pitch)
        let r = [[cy, sy * sp, sy * cp], [0.0, cp, -sp], [-sy, cy * sp, cy * cp]];
        let mut m = [[0.0; 4]; 3];
        for i in 0..3 {
            m[i][..3].copy_from_slice(&r[i]);
            // eyes = neck - R * NECK
            m[i][3] = [x, 1.5, z][i] - (r[i][0] * NECK[0] + r[i][1] * NECK[1] + r[i][2] * NECK[2]);
        }
        m
    }

    /// Owner: "I def didn't walk 11 m". Looking around, nodding and
    /// swaying in place for ten minutes walks nowhere; then real steps
    /// still count.
    #[test]
    fn looking_around_and_swaying_is_not_walking() {
        let mut s = Session::default();
        let mut t = 0.0;
        for i in 0..18_000 {
            t += STEP;
            let a = i as f32 * 0.05;
            let sway = 0.12 * (a * 0.3).sin();
            s.head(t, Some(&look(1.2 * a.sin(), 0.5 * (a * 1.7).sin(), sway, 0.08 * (a * 0.7).cos())));
        }
        assert_eq!(s.walk.metres(), 0.0);
        // Four metres across the room.
        for i in 1..=90 {
            t += STEP;
            s.head(t, Some(&look(0.0, 0.0, i as f32 * 4.0 / 90.0, 0.0)));
        }
        let m = s.walk.metres();
        assert!((m - 4.0).abs() <= WALK_STEP_M, "{m}");
    }

    fn spin(s: &mut Twist, t: &mut f64, from: f32, to: f32, steps: u32) {
        for i in 1..=steps {
            *t += STEP;
            s.update(*t, Some(from + (to - from) * i as f32 / steps as f32));
        }
    }

    #[test]
    fn counts_full_turns_signed() {
        let mut s = Twist::default();
        let mut t = 0.0;
        s.update(t, Some(0.0));
        // Three left quarter turns, half a second each, across the wrap.
        let mut y = 0.0;
        for _ in 0..6 {
            spin(&mut s, &mut t, y, y + PI / 2.0, 15);
            y = wrap(y + PI / 2.0);
        }
        assert!((s.turns() - 1.5).abs() < 0.01, "{}", s.turns());
        // Back right by one turn.
        for _ in 0..4 {
            spin(&mut s, &mut t, y, y - PI / 2.0, 15);
            y = wrap(y - PI / 2.0);
        }
        assert!((s.turns() - 0.5).abs() < 0.01, "{}", s.turns());
        s.reset();
        assert_eq!(s.turns(), 0.0);
    }

    #[test]
    fn survives_a_tracking_gap_under_half_a_turn() {
        let mut s = Twist::default();
        s.update(0.0, Some(0.0));
        for i in 1..30 {
            s.update(STEP * i as f64, None);
        }
        s.update(1.0, Some(2.5));
        assert!((s.turns() - 2.5 / TAU).abs() < 1e-4);
    }

    #[test]
    fn a_tracking_jump_is_not_a_turn() {
        let mut s = Twist::default();
        s.update(0.0, Some(0.0));
        s.update(STEP, Some(0.1));
        // Relocalisation: 120 degrees in one frame.
        s.update(2.0 * STEP, Some(0.1 + 2.1));
        s.update(3.0 * STEP, Some(0.1 + 2.1 + 0.1));
        assert!((s.turns() - 0.2 / TAU).abs() < 1e-4, "{}", s.turns());
    }

    #[test]
    fn looking_up_neither_counts_nor_breaks_it() {
        let mut s = Twist::default();
        s.update(0.0, Some(0.0));
        s.update(STEP, None);
        s.update(2.0 * STEP, Some(0.2));
        assert!((s.turns() - 0.2 / TAU).abs() < 1e-4);
    }

    #[test]
    fn walking_sums_steps_and_ignores_jitter() {
        let mut w = Walk::default();
        let mut t = 0.0;
        // Standing still with 5 mm of noise: nothing.
        for i in 0..300 {
            t += STEP;
            let n = if i % 2 == 0 { 0.005 } else { -0.005 };
            w.update(t, Some([n, -n]));
        }
        assert_eq!(w.metres(), 0.0);
        // Five metres at 1.4 m/s.
        let mut x = 0.0;
        while x < 5.0 {
            t += STEP;
            x += 1.4 * STEP as f32;
            w.update(t, Some([x, 0.0]));
        }
        assert!((w.metres() - x).abs() < WALK_STEP_M + 0.01, "{} vs {x}", w.metres());
    }

    #[test]
    fn walking_ignores_jumps_and_gaps_keep_moving() {
        let mut w = Walk::default();
        w.update(0.0, Some([0.0, 0.0]));
        w.update(STEP, Some([0.2, 0.0]));
        w.update(2.0 * STEP, Some([0.4, 0.0]));
        // Teleport 3 m: not walked.
        w.update(3.0 * STEP, Some([3.4, 0.0]));
        assert!((w.metres() - 0.4).abs() < 1e-4);
        // On from the new spot.
        w.update(4.0 * STEP, Some([3.6, 0.0]));
        w.update(5.0 * STEP, Some([3.8, 0.0]));
        assert!((w.metres() - 0.8).abs() < 1e-4);
        // Untracked for two seconds, then 1.5 m away: walked (slower than a sprint).
        w.update(5.0 * STEP + 2.0, Some([5.3, 0.0]));
        assert!((w.metres() - 2.3).abs() < 1e-3, "{}", w.metres());
        w.reset();
        assert_eq!(w.metres(), 0.0);
    }

    fn c(pid: u32, presents: u32, dropped: u32, reprojected: u32) -> Cumulative {
        Cumulative { pid, presents, dropped, reprojected }
    }

    #[test]
    fn frames_count_from_the_first_reading() {
        let mut f = FrameStats::default();
        f.update(c(0, 0, 0, 0));
        f.update(c(10, 50_000, 300, 900)); // before we started: baseline
        assert_eq!((f.presents, f.dropped, f.reprojected), (0, 0, 0));
        f.update(c(10, 50_900, 305, 960));
        assert_eq!((f.presents, f.dropped, f.reprojected), (900, 5, 60));
        // Between games (pid 0): ignored.
        f.update(c(0, 0, 0, 0));
        // A new game: all of its frames count.
        f.update(c(11, 100, 2, 4));
        assert_eq!((f.presents, f.dropped, f.reprojected), (1000, 7, 64));
        f.update(c(11, 190, 2, 10));
        assert_eq!((f.presents, f.dropped, f.reprojected), (1090, 7, 70));
        // Reset keeps the baseline.
        f.reset();
        f.update(c(11, 200, 3, 10));
        assert_eq!((f.presents, f.dropped, f.reprojected), (10, 1, 0));
        // Counters going backwards in the same game: restarted.
        f.update(c(11, 20, 0, 0));
        assert_eq!(f.presents, 30);
    }

    #[test]
    fn percentages() {
        let n = FrameCounts { presents: 200, dropped: 3, reprojected: 50 };
        assert_eq!(n.pct(n.reprojected), 25.0);
        assert!((n.pct(n.dropped) - 1.5).abs() < 1e-5);
        assert_eq!(FrameCounts::default().pct(0), 0.0);
    }

    #[test]
    fn wireless_headsets_have_no_cable_counter() {
        assert!(wireless("deckard mp valve frame_hmd"));
        assert!(wireless("quest 3 oculus"));
        assert!(wireless("vive focus 3 htc"));
        assert!(!wireless("index valve knuckles"));
        assert!(!wireless("vive pro 2 htc"));
        assert!(!wireless("oculus rift s oculus"));
        assert!(!wireless(""));
        let mut s = Session { wireless: true, ..Default::default() };
        s.head(0.0, Some(&pose(0.0, 0.0, 0.0)));
        s.head(STEP, Some(&pose(0.2, 0.0, 0.0)));
        assert_eq!(s.snapshot().turns, None);
        let mut s = Session::default();
        s.head(0.0, Some(&pose(0.0, 0.0, 0.0)));
        s.head(STEP, Some(&pose(0.2, 0.0, 0.0)));
        assert!(s.snapshot().turns.unwrap() > 0.0);
        assert_eq!(s.snapshot().frames, None);
        s.compositor(c(1, 10, 0, 0));
        assert!(s.snapshot().frames.is_some());
    }

    #[test]
    fn formats() {
        assert_eq!(format_turns(1.5), "1.5 turns left");
        assert_eq!(format_turns(-0.24), "0.2 turns right");
        assert_eq!(format_turns(1.0), "1.0 turn left");
        assert_eq!(format_turns(0.01), "No twist");
        assert_eq!(format_distance(12.4), "12 m");
        assert_eq!(format_distance(1340.0), "1.34 km");
    }
}
