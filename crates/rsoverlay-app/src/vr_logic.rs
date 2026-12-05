//! The VR shell's decisions, free of SteamVR: which panel the laser
//! picks, where a grabbed panel goes, the stick lock, what's shown,
//! hidden or throttled, focus. `vr.rs` calls these every frame; the tests
//! below drive them with scripted controller sessions against
//! [`SimOverlay`], a stand-in for SteamVR's overlay hit-testing.

use glam::{Affine3A, Quat, Vec3A};

pub(crate) const STICK_DEAD: f32 = 0.2;

/// The `.vrmanifest` key naming our binary for this platform. SteamVR on
/// ARM Linux (the Steam Frame) reads `binary_path_linux_arm`; with the
/// wrong key it answers the auto-launch with error 104.
pub(crate) fn binary_path_key(windows: bool, aarch64: bool) -> &'static str {
    match (windows, aarch64) {
        (true, _) => "binary_path_windows",
        (false, true) => "binary_path_linux_arm",
        (false, false) => "binary_path_linux",
    }
}

/// Grab smoothing time constant range (Settings › Pointer › Grab
/// smoothing 0..1); the default 0.3 ≈ 0.05 s kills hand tremor on big
/// panels without feeling laggy.
pub(crate) const GRAB_TAU: (f32, f32) = (0.005, 0.15);

/// Auto-hidden window toolbars stay up this long after the laser leaves.
pub(crate) const TOOLBAR_LINGER_S: f64 = 1.5;

/// Focus moves to another window only when it's this many degrees
/// closer to your gaze (no flicker between neighbours).
pub(crate) const FOCUS_HYSTERESIS_DEG: f32 = 6.0;

/// Stick (x, y) after the one-action-at-a-time lock: the axis that
/// leaves the dead zone first wins until the stick recentres.
pub(crate) fn lock_axis(axis: &mut Option<bool>, x: f32, y: f32) -> (f32, f32) {
    if x == 0.0 && y == 0.0 {
        *axis = None;
        return (0.0, 0.0);
    }
    match *axis.get_or_insert(x.abs() > y.abs()) {
        true => (x, 0.0),
        false => (0.0, y),
    }
}

/// Panels on a horizontal arc around `eye`, centred on the flat
/// forward direction `fwd`, left to right, each `radius` from the eye,
/// upright and facing it. `widths` in metres, `gap` along the arc.
pub(crate) fn arc_poses(eye: Vec3A, fwd: Vec3A, widths: &[f32], radius: f32, gap: f32, drop: f32) -> Vec<Affine3A> {
    let fwd = Vec3A::new(fwd.x, 0.0, fwd.z).try_normalize().unwrap_or(Vec3A::NEG_Z);
    let total: f32 = widths.iter().sum::<f32>() + gap * widths.len().saturating_sub(1) as f32;
    let mut along = -total / 2.0;
    widths
        .iter()
        .map(|w| {
            let a = (along + w / 2.0) / radius; // radians, + = to the right
            along += w + gap;
            let dir = glam::Quat::from_rotation_y(-a) * glam::Vec3::from(fwd);
            let pos = eye + Vec3A::from(dir) * radius + Vec3A::new(0.0, drop, 0.0);
            face(pos, Vec3A::new(eye.x, pos.y, eye.z))
        })
        .collect()
}

/// Degrees between the head's gaze and the direction to `p`.
pub(crate) fn gaze_angle(hmd: &Affine3A, p: Vec3A) -> f32 {
    let gaze = -hmd.matrix3.z_axis;
    let to = (p - hmd.translation).try_normalize().unwrap_or(gaze);
    gaze.dot(to).clamp(-1.0, 1.0).acos().to_degrees()
}

/// Focus mode: which window (by seq) you're working in. The laser
/// wins; otherwise the window nearest your gaze, switching only when
/// another is clearly nearer than the current one.
pub(crate) fn pick_focus(current: Option<u32>, laser: Option<u32>, by_gaze: &[(u32, f32)]) -> Option<u32> {
    if laser.is_some() {
        return laser;
    }
    let best = by_gaze.iter().copied().min_by(|a, b| a.1.total_cmp(&b.1))?;
    match current.and_then(|c| by_gaze.iter().find(|(s, _)| *s == c)) {
        Some(&(c, a)) if a <= best.1 + FOCUS_HYSTERESIS_DEG => Some(c),
        _ => Some(best.0),
    }
}

/// XSO-style auto-hide: shown while the angle between the head's
/// gaze and the panel's facing direction stays under `clip_deg`.
/// Panels face the viewer along +Z, so straight-on is gaze == −Z.
pub(crate) fn in_view(hmd: &Affine3A, panel: &Affine3A, clip_deg: f32) -> bool {
    let gaze = -hmd.matrix3.z_axis;
    let toward = -panel.matrix3.z_axis;
    gaze.dot(toward).clamp(-1.0, 1.0).acos().to_degrees() < clip_deg
}

/// First-run tutorial card: this far ahead, this far below eye level,
/// this many degrees to the right of where you look (so it isn't in the
/// way of what you open in front of you), facing you.
pub(crate) const TUTORIAL_DISTANCE_M: f32 = 0.8;
pub(crate) const TUTORIAL_DROP_M: f32 = -0.10;
pub(crate) const TUTORIAL_YAW_DEG: f32 = 18.0;
/// The card counts as out of sight beyond this angle from your gaze.
pub(crate) const TUTORIAL_SIGHT_DEG: f32 = 55.0;
/// ...for this long, then it comes back to you.
pub(crate) const TUTORIAL_LOST_S: f64 = 1.2;

pub(crate) fn tutorial_pose(hmd: &Affine3A) -> Affine3A {
    // Turn toward your right (clockwise seen from above).
    let aim = Quat::from_rotation_y(-TUTORIAL_YAW_DEG.to_radians()) * Vec3A::NEG_Z;
    view_frame(hmd) * face(aim * TUTORIAL_DISTANCE_M + Vec3A::new(0.0, TUTORIAL_DROP_M, 0.0), Vec3A::ZERO)
}

/// Is the card within `cone_deg` of where you're looking?
pub(crate) fn tutorial_in_sight(hmd: &Affine3A, card: &Affine3A, cone_deg: f32) -> bool {
    let gaze = -hmd.matrix3.z_axis;
    let to = (card.translation - hmd.translation).try_normalize().unwrap_or(Vec3A::NEG_Z);
    gaze.dot(to).clamp(-1.0, 1.0).acos().to_degrees() < cone_deg
}

/// Head tilted further than this from upright counts as lying down
/// (unless you're looking down).
pub(crate) const RECLINED_DEG: f32 = 35.0;
/// Looking further down than this is looking at the floor, not lying.
const LOOK_DOWN_DEG: f32 = 20.0;

/// The frame panels are placed in: at your eyes, +X right, +Y up, −Z
/// ahead. Upright it is level, along your horizontal gaze. Lying down it
/// follows your head instead, so "in front" is where you look (the
/// ceiling) and not over your chest.
pub(crate) fn view_frame(hmd: &Affine3A) -> Affine3A {
    let (right, up, fwd) = (hmd.matrix3.x_axis, hmd.matrix3.y_axis, -hmd.matrix3.z_axis);
    let reclined = up.y < RECLINED_DEG.to_radians().cos() && fwd.y > -LOOK_DOWN_DEG.to_radians().sin();
    if reclined {
        // On your back: a slightly turned head doesn't roll the panels.
        // On your side they turn with your head.
        let z = (-fwd).try_normalize().unwrap_or(Vec3A::Z);
        let level = Vec3A::Y.cross(z).normalize_or_zero();
        let level = level * level.dot(right).signum();
        let x = if level.dot(right) > 20f32.to_radians().cos() { level } else { right };
        return Affine3A::from_cols(x, z.cross(x), z, hmd.translation);
    }
    let z = -Vec3A::new(fwd.x, 0.0, fwd.z).try_normalize().unwrap_or(Vec3A::NEG_Z);
    Affine3A::from_cols(Vec3A::Y.cross(z), Vec3A::Y, z, hmd.translation)
}

/// Recenter that keeps your layout: the rigid move that puts the
/// world-docked `panels` around you the way they sit around the spot they
/// face. Their distances, sizes and arrangement don't change (tester:
/// gathering them into one row lost the layout). `view`: [`view_frame`]
/// now, so lying down the layout goes up where you look, not over your
/// chest (tester). `layout_eye_y`: eye height the layout was made at, so
/// sitting down or standing up moves it with you. `fallback_m`: how far
/// ahead a lone panel (or a flat wall of them, which faces no single spot)
/// lands. `anchor`: the panel that ends up straight ahead (your main
/// monitor; tester: "main monitor to the center, second to the right");
/// none: the layout's middle.
pub(crate) fn layout_recenter(panels: &[Affine3A], view: &Affine3A, fallback_m: f32, layout_eye_y: f32, anchor: Option<usize>) -> Affine3A {
    use glam::{Mat2, Vec2};
    if panels.is_empty() {
        return Affine3A::IDENTITY;
    }
    let flat = |v: Vec3A| Vec2::new(v.x, v.z);
    let centroid = panels.iter().map(|p| flat(p.translation)).sum::<Vec2>() / panels.len() as f32;
    // Where they face: the point nearest to every panel's facing line
    // (least squares, on the floor plane).
    let (mut a, mut b, mut facing) = (Mat2::ZERO, Vec2::ZERO, Vec2::ZERO);
    for p in panels {
        let Some(n) = flat(p.matrix3.z_axis).try_normalize() else { continue };
        facing += n;
        let m = Mat2::IDENTITY - Mat2::from_cols(n * n.x, n * n.y);
        a += m;
        b += m * flat(p.translation);
    }
    let facing = facing.try_normalize().unwrap_or(Vec2::Y);
    let fallback = centroid + facing * fallback_m;
    let viewer = if a.determinant() > 0.05 {
        let v = a.inverse() * b;
        let ahead = (v - centroid).dot(facing);
        if ahead > 0.1 && (v - centroid).length() < 8.0 { v } else { fallback }
    } else {
        fallback
    };
    let target = anchor.and_then(|k| panels.get(k)).map_or(centroid, |p| flat(p.translation));
    let ahead = (target - viewer).try_normalize().unwrap_or(-facing);
    // The frame the layout was made in: at the viewer's eyes, level,
    // −Z towards the anchor. Then carried onto your view now.
    let z = -Vec3A::new(ahead.x, 0.0, ahead.y);
    let made = Affine3A::from_cols(Vec3A::Y.cross(z), Vec3A::Y, z, Vec3A::new(viewer.x, layout_eye_y, viewer.y));
    *view * made.inverse()
}

/// Pose at `pos` whose +Z (visible face) points at `eye`, upright in the
/// room. No roll: panels stay level however you twist the controller.
pub(crate) fn face(pos: Vec3A, eye: Vec3A) -> Affine3A {
    face_up(pos, eye, Vec3A::Y)
}

/// [`face`] with another "up" (lying down: your head's).
pub(crate) fn face_up(pos: Vec3A, eye: Vec3A, up: Vec3A) -> Affine3A {
    let z = (eye - pos).try_normalize().unwrap_or(Vec3A::Z);
    let x = up.cross(z).try_normalize().unwrap_or(Vec3A::X);
    let y = z.cross(x);
    Affine3A::from_cols(x, y, z, pos)
}

/// Frame-rate-independent exponential approach for poses.
pub(crate) fn smooth(from: Affine3A, to: Affine3A, dt: f32, smoothing: f32) -> Affine3A {
    let tau = GRAB_TAU.0 + (GRAB_TAU.1 - GRAB_TAU.0) * smoothing.clamp(0.0, 1.0);
    let k = 1.0 - (-dt.max(0.0) / tau).exp();
    let (_, r0, t0) = from.to_scale_rotation_translation();
    let (_, r1, t1) = to.to_scale_rotation_translation();
    Affine3A::from_rotation_translation(r0.slerp(r1, k), t0.lerp(t1, k))
}

/// Seconds a keyboard favourite takes to glide into place.
pub(crate) const GLIDE_S: f64 = 0.3;

/// A panel gliding from one pose and width to another (applying a
/// keyboard favourite): smoothstep over [`GLIDE_S`].
#[derive(Clone, Copy, Debug)]
pub(crate) struct Glide {
    pub from: Affine3A,
    pub to: Affine3A,
    pub w0: f32,
    pub w1: f32,
    pub t0: f64,
}

impl Glide {
    /// Pose and width at `time`, and whether the glide is over.
    pub fn at(&self, time: f64) -> (Affine3A, f32, bool) {
        let t = ((time - self.t0) / GLIDE_S).clamp(0.0, 1.0) as f32;
        let k = t * t * (3.0 - 2.0 * t);
        let (_, r0, p0) = self.from.to_scale_rotation_translation();
        let (_, r1, p1) = self.to.to_scale_rotation_translation();
        (Affine3A::from_rotation_translation(r0.slerp(r1, k), p0.lerp(p1, k)), self.w0 + (self.w1 - self.w0) * k, t >= 1.0)
    }
}

/// SteamVR draws overlays by sort order, not depth. Each panel gets
/// an explicit layer (higher = drawn on top), and the laser picks the
/// top layer where panels overlap, so it hits what you see.
/// Windows 0, dashboard 10, keyboard 20, wrist 30 (toasts 60,
/// beams 100).
pub(crate) fn layer(panel: usize) -> u32 {
    match panel {
        0 => 30,
        1 => 10,
        2 => 20,
        _ => 0,
    }
}

/// Does hit `a` (panel, distance) beat `b`? Top layer first, then
/// nearest.
pub(crate) fn hit_beats(a: (usize, f32), b: (usize, f32)) -> bool {
    (layer(a.0), -a.1) > (layer(b.0), -b.1)
}

pub(crate) fn stick(v: f32) -> f32 {
    if v.abs() < STICK_DEAD {
        0.0
    } else {
        v.signum() * (v.abs() - STICK_DEAD) / (1.0 - STICK_DEAD)
    }
}

/// Where a grabbed panel goes this frame. `hit` is the laser point the
/// panel is held at, `offset` the grab point → centre in panel axes per
/// metre of width. With `tilt` (the panel's rotation relative to the
/// hand at grab) it turns with the hand; without, it keeps `up` up and
/// faces `eye`.
pub(crate) fn grab_target(hit: Vec3A, offset: Vec3A, width: f32, tilt: Option<Quat>, hand_rot: Quat, eye: Option<Vec3A>, up: Vec3A) -> Affine3A {
    let mut target = match tilt {
        Some(rel) => Affine3A::from_rotation_translation(hand_rot * rel, hit.into()),
        None => face_up(hit, eye.unwrap_or(hit + Vec3A::Z), up),
    };
    target.translation = hit + target.matrix3 * (offset * width);
    if let (Some(e), None) = (eye, tilt) {
        target = Affine3A { translation: target.translation, ..face_up(target.translation, e, up) };
    }
    target
}

/// Is a window panel visible this frame? Hidden while SteamVR's menu is
/// open; otherwise shown while the Windows button has them up (or it's
/// pinned), and it must be in view (or held). The dashboard plays no
/// part: opening or closing it never shows or hides windows.
/// Steam Link's processes on a Steam Frame (`vrlink`, and the
/// `vrlinkrunthread` the kernel names after its thread): while they run,
/// the headset is streaming a PC's SteamVR, and the headset's own SteamVR
/// (with this copy of RSOverlay) keeps running underneath.
/// Nobody is wearing the headset: SteamVR's activity level is standby (3)
/// or idle timed out (4). The loop then ticks a few times a second instead
/// of every frame (battery, on a Steam Frame).
pub(crate) fn is_standby(level: i32) -> bool {
    matches!(level, 3 | 4)
}

/// Loop interval while the headset is in standby.
pub(crate) const STANDBY_TICK_S: f64 = 0.25;

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn is_stream_process(comm: &str) -> bool {
    comm == "vrlink" || comm.starts_with("vrlinkrun")
}

/// Is this headset streaming a PC's SteamVR right now? Linux only (the
/// Steam Frame); always false elsewhere.
pub(crate) fn pc_stream_running() -> bool {
    #[cfg(target_os = "linux")]
    {
        let Ok(dir) = std::fs::read_dir("/proc") else { return false };
        dir.flatten().any(|p| std::fs::read_to_string(p.path().join("comm")).is_ok_and(|c| is_stream_process(c.trim())))
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

pub(crate) fn window_shown(steamvr_menu: bool, windows_up: bool, pinned: bool, grabbed: bool, in_view: bool) -> bool {
    !steamvr_menu && (pinned || windows_up) && (grabbed || in_view)
}

/// Windows button state after this frame: a newly opened window brings
/// the windows back up (you just asked for one, so it must be seen).
pub(crate) fn windows_up_after(up: bool, prev_count: usize, count: usize) -> bool {
    up || count > prev_count
}

/// Should a window re-render this frame? Always when looked at (and not
/// dimmed by Focus), when it has input, or with "Keep smooth"; otherwise
/// at the unwatched rate.
pub(crate) fn should_render(in_view: bool, dimmed: bool, smooth: bool, since_last_s: f64, background_s: f64, has_events: bool) -> bool {
    smooth || has_events || (in_view && !dimmed) || since_last_s >= background_s
}

/// Window toolbar visible? Always without auto-hide; otherwise while the
/// laser was on it within the last [`TOOLBAR_LINGER_S`].
pub(crate) fn toolbar_visible(autohide: bool, now: f64, last_seen: f64) -> bool {
    !autohide || now - last_seen < TOOLBAR_LINGER_S
}

/// Window panel texture multiplier range (on the 1920-texel base):
/// up to 4800 texels, enough for a 4K monitor at 1:1.
pub(crate) const RENDER_K: (f32, f32) = (1.0, 2.5);

/// Angle a panel `width_m` wide spans at `dist_m`, radians.
#[cfg(test)]
pub(crate) fn angular_width(width_m: f32, dist_m: f32) -> f32 {
    2.0 * (0.5 * width_m / dist_m.max(0.05)).atan()
}

/// Native resolution: the texture multiplier that draws the capture
/// one source pixel per texel, so it is copied, not resampled, and
/// SteamVR's sampling is the only filtering (what XSOverlay's monitor
/// capture looks like). `content_texels` is how wide the capture was
/// drawn last frame at `current_k`; the capture's size in points
/// doesn't depend on k, so this lands exactly in one step. Smaller
/// sources stay at the base (the toolbar needs its texels).
pub(crate) fn native_render_k(current_k: f32, src_px: u32, content_texels: f32) -> f32 {
    if content_texels < 1.0 || src_px == 0 {
        return current_k;
    }
    // Unrounded: base x k must come out a whole texel count exactly
    // (2560 / 1920, not 1.333 → 2559). ResSettle ignores float noise.
    (current_k * src_px as f32 / content_texels).clamp(RENDER_K.0, RENDER_K.1)
}

/// Steady pointer (Accessibility): an adaptive low-pass on the laser
/// ray itself, before anything uses it, so the beam, cursor, keyboard
/// and clicks all follow the same steadied ray. Nearly still (tremor)
/// → heavy smoothing; moving on purpose → almost none (a "1€ filter":
/// the cut-off frequency rises with the filtered angular speed).
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct RayStabilizer {
    /// (origin, direction, low-passed angular velocity vector).
    state: Option<(Vec3A, Vec3A, Vec3A)>,
}

/// Cut-off when still, Hz: from barely-there (strength 0+) to strong.
const STEADY_FC: (f32, f32) = (4.0, 0.3);
/// Cut-off rise per rad/s of deliberate motion.
const STEADY_BETA: f32 = 3.0;
/// Cut-off for the speed estimate itself, Hz (averages tremor out).
const STEADY_DFC: f32 = 1.0;

fn lp_alpha(fc: f32, dt: f32) -> f32 {
    let tau = 1.0 / (std::f32::consts::TAU * fc);
    1.0 / (1.0 + tau / dt.max(1e-4))
}

impl RayStabilizer {
    /// Filter one frame's ray. `strength` 0 = off (raw ray), 1 = strongest.
    pub fn step(&mut self, origin: Vec3A, dir: Vec3A, strength: f32, dt: f32) -> (Vec3A, Vec3A) {
        let dir = dir.normalize_or_zero();
        if strength <= 0.0 || dir == Vec3A::ZERO {
            self.state = None;
            return (origin, dir);
        }
        let Some((o0, d0, vel0)) = self.state else {
            self.state = Some((origin, dir, Vec3A::ZERO));
            return (origin, dir);
        };
        // Angular velocity (rad/s) as a vector, low-passed, then its size:
        // a tremor's back-and-forth cancels out; a deliberate move doesn't.
        let raw_vel = (dir - d0) / dt.max(1e-4);
        let vel = vel0 + (raw_vel - vel0) * lp_alpha(STEADY_DFC, dt);
        let speed = vel.length();
        let s = strength.clamp(0.0, 1.0);
        let fc = STEADY_FC.0 + (STEADY_FC.1 - STEADY_FC.0) * s + STEADY_BETA * speed;
        let a = lp_alpha(fc, dt);
        let d = (d0 + (dir - d0) * a).normalize_or_zero();
        let o = o0 + (origin - o0) * a;
        self.state = Some((o, d, vel));
        (o, d)
    }
}

/// The real mouse is yours: after you move it, the laser leaves it
/// alone for this long (clicks and drags still move it).
pub(crate) const MOUSE_YIELD_S: f64 = 2.0;
/// Laser hover only moves the real mouse once its point has moved this
/// far (screen px), so hand tremor doesn't keep grabbing it.
pub(crate) const MOUSE_DEADBAND_PX: i32 = 4;

/// Our own moves stay "ours" this long: Windows moves the cursor a
/// little after SendInput, later still when the PC is busy.
const MOUSE_OURS_S: f64 = 0.5;

/// Who owns the real mouse: notices when it moved without us (you, on
/// the PC mouse) and yields hover moves for [`MOUSE_YIELD_S`].
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct MouseYield {
    /// Where the cursor was at the last look.
    prev: Option<(i32, i32)>,
    /// Where we recently sent it, and when (a small ring).
    sent: [Option<((i32, i32), f64)>; 8],
    next: usize,
    now: f64,
    yield_until: f64,
}

impl MouseYield {
    /// Once per frame, before any laser moves, with the real cursor
    /// position (screen px; None if unknown / hidden). `Some(position)`
    /// when this look made the laser yield.
    pub fn observe(&mut self, actual: Option<(i32, i32)>, now: f64) -> Option<(i32, i32)> {
        self.now = now;
        let far = |a: (i32, i32), b: (i32, i32)| (a.0 - b.0).abs() > 2 || (a.1 - b.1).abs() > 2;
        let mut yielded = None;
        if let (Some(a), Some(p)) = (actual, self.prev) {
            // Still where it was (our move not applied yet), or at one of
            // our recent targets: not you.
            let ours = self.sent.iter().flatten().any(|&(s, t)| now - t <= MOUSE_OURS_S && !far(a, s));
            if far(a, p) && !ours {
                self.yield_until = now + MOUSE_YIELD_S;
                yielded = Some(a);
            }
        }
        self.prev = actual.or(self.prev);
        yielded
    }

    /// May a laser *hover* move the real mouse now?
    pub fn may_hover(&self, now: f64) -> bool {
        now >= self.yield_until
    }

    /// We moved the real mouse to `p` (screen px) this frame.
    pub fn moved(&mut self, p: (i32, i32)) {
        self.sent[self.next] = Some((p, self.now));
        self.next = (self.next + 1) % self.sent.len();
    }
}

/// Has the laser point moved far enough from where it last put the
/// mouse to move it again?
pub(crate) fn beyond_deadband(last: Option<(i32, i32)>, now: (i32, i32)) -> bool {
    last.is_none_or(|l| (l.0 - now.0).abs() >= MOUSE_DEADBAND_PX || (l.1 - now.1).abs() >= MOUSE_DEADBAND_PX)
}

/// SteamVR's laser stays on this long after it reports leaving our
/// panels (crossing the gap between two of them).
pub(crate) const STEAM_GRACE_S: f64 = 0.5;
/// If SteamVR sends nothing this long after engaging, use our laser.
pub(crate) const STEAM_FALLBACK_S: f64 = 1.0;

/// SteamVR laser-mouse event on panel `.0` from hand slot `.1`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum LaserEv {
    Enter,
    Leave,
    Move(f32, f32),
    /// Position and button (1 left, 2 right, 4 middle).
    Down(f32, f32, u32),
    Up,
    Scroll(f32, f32),
}

/// RSOverlay on SteamVR's own laser (tester: far more accurate than
/// ours; the compositor draws it and decides the hit with no lag).
/// Our ray only *starts* it: when it first reaches a panel we set
/// MakeOverlaysInteractiveIfVisible, SteamVR's laser appears and takes
/// the controllers (our own input goes quiet), and from then on only
/// SteamVR's focus events decide when you've left. The first build let
/// our (by then input-less) ray decide that too, and the two fought.
#[derive(Clone, Copy, Debug)]
pub(crate) struct SteamLaser {
    engaged: bool,
    flag_panel: Option<usize>,
    since: f64,
    last_event: f64,
    last_hover: f64,
    hover: Option<usize>,
    pos: Option<(f32, f32)>,
    hand: usize,
    down: Option<u32>,
    release_next: bool,
    /// Left on SteamVR's word while our ray still saw a panel: don't
    /// re-engage until our ray has been off the panels once.
    need_fresh: bool,
    /// SteamVR has reported its laser on a panel this stint ("left"
    /// only counts after that).
    seen: bool,
}

impl Default for SteamLaser {
    fn default() -> Self {
        Self {
            engaged: false,
            flag_panel: None,
            since: 0.0,
            last_event: f64::NEG_INFINITY,
            last_hover: f64::NEG_INFINITY,
            hover: None,
            pos: None,
            hand: 1,
            down: None,
            release_next: false,
            need_fresh: false,
            seen: false,
        }
    }
}

/// This frame's pointing, when SteamVR's laser is engaged.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct SteamLaserFrame {
    /// SteamVR's laser is on: our beams / cursors hide, panels take input
    /// from the fields below.
    pub engaged: bool,
    /// Panel carrying the interactive flag.
    pub flag_panel: Option<usize>,
    /// Panel under SteamVR's laser, and where (panel points).
    pub panel: Option<usize>,
    pub pos: Option<(f32, f32)>,
    pub hand: usize,
    /// Button held (1 left, 2 right, 4 middle).
    pub down: Option<u32>,
    pub scroll: (f32, f32),
}

impl SteamLaser {
    /// The "Use SteamVR's laser" setting is off: forget everything. Once
    /// the panels stop taking SteamVR's mouse, SteamVR sends no Leave, so
    /// a laser that was on a panel at the switch stayed engaged for good
    /// and replaced our own laser until a restart (tester).
    pub fn off(&mut self) -> SteamLaserFrame {
        *self = Self { hand: self.hand, ..Self::default() };
        SteamLaserFrame { hand: self.hand, ..Default::default() }
    }

    /// `ray_panel`: a panel our own ray is on (starts SteamVR's laser).
    pub fn step(&mut self, ray_panel: Option<usize>, events: &[(usize, usize, LaserEv)], now: f64) -> SteamLaserFrame {
        if std::mem::take(&mut self.release_next) {
            self.down = None;
        }
        let mut pressed_now = false;
        let mut scroll = (0.0, 0.0);
        for &(panel, hand, e) in events {
            self.last_event = now;
            self.hand = hand;
            match e {
                LaserEv::Enter => self.hover = Some(panel),
                LaserEv::Leave => {
                    if self.hover == Some(panel) {
                        self.hover = None;
                        self.pos = None;
                        // Grace counts from the moment it left.
                        self.last_hover = now;
                    }
                }
                LaserEv::Move(x, y) => {
                    self.hover = Some(panel);
                    self.pos = Some((x, y));
                }
                LaserEv::Down(x, y, b) => {
                    self.hover = Some(panel);
                    self.pos = Some((x, y));
                    self.down = Some(b);
                    pressed_now = true;
                }
                // A click inside one frame still shows as held for one.
                LaserEv::Up if pressed_now => self.release_next = true,
                LaserEv::Up => self.down = None,
                LaserEv::Scroll(x, y) => {
                    scroll.0 += x;
                    scroll.1 += y;
                }
            }
        }
        if self.hover.is_some() {
            self.last_hover = now;
            self.seen = true;
        }
        if !self.engaged {
            if ray_panel.is_none() {
                self.need_fresh = false;
            }
            if let (Some(p), false) = (ray_panel, self.need_fresh) {
                self.engaged = true;
                self.flag_panel = Some(p);
                self.since = now;
                self.last_hover = now;
            }
        } else {
            let left = self.seen && self.hover.is_none() && self.down.is_none() && now - self.last_hover >= STEAM_GRACE_S;
            let silent = self.last_event < self.since && now - self.since >= STEAM_FALLBACK_S;
            if left || silent {
                *self = Self { need_fresh: ray_panel.is_some(), hand: self.hand, last_event: self.last_event, ..Self::default() };
            }
        }
        if !self.engaged {
            return SteamLaserFrame { hand: self.hand, ..Default::default() };
        }
        SteamLaserFrame {
            engaged: true,
            flag_panel: self.flag_panel,
            panel: self.hover,
            pos: self.pos.filter(|_| self.hover.is_some()),
            hand: self.hand,
            down: self.down,
            scroll,
        }
    }
}

/// Does a laser hit at `p` (panel points) count? Only on what the panel
/// drew (its hit areas, a few points of slack); a panel that drew none
/// counts everywhere. Tester: with the keyboard under Monitor 0 the
/// taskbar couldn't be clicked: the keyboard's invisible margin, which
/// outranks windows, caught the laser.
pub(crate) fn hit_allowed(hits: &[[f32; 4]], p: (f32, f32)) -> bool {
    hits.is_empty() || hits.iter().any(|r| in_rect(r, p, 4.0))
}

/// SteamVR's intersection-mask limit per overlay.
pub(crate) const MASK_MAX: usize = 32;

/// The laser-catching areas of a panel (x, y, w, h; points, y down) from
/// what it drew this frame: clipped to the panel, tiny bits dropped,
/// rounded outward. None = no mask needed (the drawn areas cover the
/// whole panel, or nothing was drawn). More than [`MASK_MAX`] → one box
/// around them all.
pub(crate) fn mask_rects(areas: &[[f32; 4]], size: (f32, f32)) -> Option<Vec<[f32; 4]>> {
    let mut out: Vec<[f32; 4]> = Vec::new();
    for &[x, y, w, h] in areas {
        let (x0, y0) = (x.max(0.0).floor(), y.max(0.0).floor());
        let (x1, y1) = ((x + w).min(size.0).ceil(), (y + h).min(size.1).ceil());
        if x1 - x0 < 4.0 || y1 - y0 < 4.0 {
            continue;
        }
        let r = [x0, y0, x1 - x0, y1 - y0];
        if !out.contains(&r) {
            out.push(r);
        }
    }
    if out.is_empty() {
        return None;
    }
    if out.iter().any(|r| r[2] >= size.0 - 1.0 && r[3] >= size.1 - 1.0) {
        return None;
    }
    if out.len() > MASK_MAX {
        let x0 = out.iter().map(|r| r[0]).fold(f32::MAX, f32::min);
        let y0 = out.iter().map(|r| r[1]).fold(f32::MAX, f32::min);
        let x1 = out.iter().map(|r| r[0] + r[2]).fold(0.0, f32::max);
        let y1 = out.iter().map(|r| r[1] + r[3]).fold(0.0, f32::max);
        out = vec![[x0, y0, x1 - x0, y1 - y0]];
    }
    Some(out)
}

fn in_rect(r: &[f32; 4], p: (f32, f32), margin: f32) -> bool {
    p.0 >= r[0] - margin && p.0 <= r[0] + r[2] + margin && p.1 >= r[1] - margin && p.1 <= r[1] + r[3] + margin
}

/// Which way y runs in SteamVR's intersection mask: its header names the
/// fields "TopLeft" but documents nothing, and OpenVR uses both origins
/// elsewhere. Checked once at runtime against SteamVR itself.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum MaskOrigin {
    #[default]
    Unknown,
    TopDown,
    BottomUp,
    /// Neither checked out: no masks (the whole panel catches the laser,
    /// as before).
    Off,
}

/// A probe pair for the check: a point inside a mask rect whose vertical
/// mirror is in none (so the wrong convention misses it), and that mirror.
pub(crate) fn mask_probe(rects: &[[f32; 4]], size: (f32, f32)) -> Option<((f32, f32), (f32, f32))> {
    let n = 24;
    for gy in 1..n {
        for gx in 1..n {
            let p = (size.0 * gx as f32 / n as f32, size.1 * gy as f32 / n as f32);
            let m = (p.0, size.1 - p.1);
            let inside = rects.iter().any(|r| in_rect(r, p, -6.0));
            let mirror_out = !rects.iter().any(|r| in_rect(r, m, 6.0));
            if inside && mirror_out {
                return Some((p, m));
            }
        }
    }
    None
}

/// Run the check: set the mask one way, probe both points through
/// SteamVR; the convention where the inside point hits and its mirror
/// misses is the real one.
pub(crate) fn calibrate_mask(
    mut set_mask: impl FnMut(bool),
    mut hits: impl FnMut((f32, f32)) -> bool,
    probe: ((f32, f32), (f32, f32)),
) -> MaskOrigin {
    for top_down in [true, false] {
        set_mask(top_down);
        if hits(probe.0) && !hits(probe.1) {
            return if top_down { MaskOrigin::TopDown } else { MaskOrigin::BottomUp };
        }
    }
    MaskOrigin::Off
}

/// Frame pacing: finish this long before SteamVR's next vsync, on top
/// of our measured work time (the compositor starts composing a few ms
/// ahead of vsync).
pub(crate) const PACE_MARGIN_S: f64 = 0.003;

/// How long to sleep after a frame so the next one starts just in time
/// to be drawn and submitted before SteamVR composes: one update per
/// headset frame, at a steady phase. Tester: a flat 11 ms sleep gave
/// ~60 updates/s, out of step with a 90 Hz+ headset, so in-panel cursors
/// trailed the controller-parented beam.
pub(crate) fn pace_sleep(since_vsync: f64, period: f64, work: f64) -> f64 {
    let period = period.clamp(1.0 / 240.0, 1.0 / 30.0);
    // Phase (since vsync) at which the next frame should start.
    let start = (period - work - PACE_MARGIN_S).rem_euclid(period);
    let mut wait = (start - since_vsync.rem_euclid(period)).rem_euclid(period);
    // Just missed it: don't spin a frame right away twice.
    if wait < 0.0005 {
        wait += period;
    }
    wait
}

/// Default trigger click point (share of the pull), like XSOverlay's:
/// Index triggers otherwise only click at their physical click.
#[cfg(test)]
pub(crate) const CLICK_POINT: f32 = 0.7;

/// The trigger as the panels see it (they press at
/// `rsoverlay_ui::laser::PRESS`, release at `RELEASE`): pulling to
/// `point` of the way presses; the hardware click always does.
pub(crate) fn trigger_value(pull: f32, click: bool, point: f32) -> f32 {
    if click {
        return 1.0;
    }
    let point = point.clamp(0.2, 1.0);
    (pull.clamp(0.0, 1.0) / point * rsoverlay_ui::laser::PRESS).min(1.0)
}

/// SteamVR's ComputeOverlayIntersection measures our panels as if they
/// were square: it can't read the size of the D3D12 textures we submit
/// (it draws them right). Its u is correct; its v is squashed toward the
/// middle by width / height (log: keyboard 2048x800, v 0.447 where the
/// true v is 0.363), and it reports hits above / below the panel where
/// nothing is drawn. Rescale v by the real aspect (`points` w / h) and
/// drop hits off the panel. Pure.
pub(crate) fn fix_square_uv(uv: [f32; 2], points: (f32, f32)) -> Option<[f32; 2]> {
    if points.1 <= 0.0 {
        return Some(uv);
    }
    let v = 0.5 + (uv[1] - 0.5) * (points.0 / points.1);
    (0.0..=1.0).contains(&v).then_some([uv[0], v])
}

/// The beam's overlay transform with its length and thickness baked in
/// as a scale (the overlay itself is a fixed 1 m wide, square-texel
/// quad whose natural height is `natural_h`). One transform call then
/// moves, lengthens and thickens it at once. Tester: the cursor
/// desynced from the beam's tip while moving up and down, when the hit
/// distance (beam length, set separately as the overlay width) changes
/// fastest and SteamVR applied width and transform on different frames.
pub(crate) fn beam_transform(origin: Vec3A, dir: Vec3A, len: f32, eye: Vec3A, thickness: f32, natural_h: f32) -> Affine3A {
    let d = dir.normalize_or_zero();
    let mid = origin + d * (len * 0.5);
    let to_eye = eye - mid;
    // Billboard around its own axis so it never goes edge-on.
    let z = (to_eye - d * to_eye.dot(d)).try_normalize().unwrap_or(Vec3A::Y);
    let y = z.cross(d);
    Affine3A::from_cols(d * len, y * (thickness / natural_h), z, mid)
}

/// The cursor's transform with its size baked in (a 1 m overlay scaled
/// to `size`), for the same reason as [`beam_transform`].
#[cfg(test)]
pub(crate) fn cursor_transform(origin: Vec3A, dir: Vec3A, dist: f32, eye: Vec3A, size: f32) -> Affine3A {
    let p = cursor_pose(origin, dir, dist, eye);
    Affine3A::from_cols(p.matrix3.x_axis * size, p.matrix3.y_axis * size, p.matrix3.z_axis, p.translation)
}

/// The cursor as a child of the beam overlay: its transform in the
/// beam's own frame. SteamVR then places the ring from the beam's
/// current transform in the same frame, so the two can't come apart
/// (tester: the ring drifted from the beam moving up / down, where the
/// beam's length changes every frame and two separate overlay updates
/// could land a frame apart). `beam` and `cursor` are in the same space.
#[cfg(test)]
pub(crate) fn cursor_in_beam_frame(beam: Affine3A, cursor: Affine3A) -> Affine3A {
    beam.inverse() * cursor
}

/// The cursor pinned flat onto a panel at a laser hit (`uv`, v up from
/// the bottom, as SteamVR reports it), in the panel's own frame (metres,
/// origin at its centre, +Z out of its face), lifted 2 mm off it and
/// scaled to `size`. It can't float in front of / behind the panel while
/// the beam swings (tester: the cursor at the beam's tip didn't match
/// where they really pointed; the beam did).
///
/// y: the parent-overlay frame SteamVR places children in runs the
/// other way from the intersection's v (tester: left / right were right,
/// up / down mirrored, worse away from the centre; clicks, which use
/// `1 - v`, were right).
#[cfg(test)]
pub(crate) fn cursor_on_panel(uv: [f32; 2], panel_w: f32, panel_h: f32, size: f32) -> Affine3A {
    let t = Vec3A::new((uv[0] - 0.5) * panel_w, (0.5 - uv[1]) * panel_h, CURSOR_LIFT_M);
    Affine3A::from_cols(Vec3A::X * size, Vec3A::Y * size, Vec3A::Z, t)
}

/// Laser look and feel: fade in / out, the cursor's pop on arrival, and
/// the click flash (brighter, thicker beam; squeezed cursor). Only
/// overlay properties change per frame (alpha, width), nothing redraws.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct LaserAnim {
    /// 0..1 visibility.
    fade: f32,
    /// Seconds since it (re)appeared; drives the cursor's pop.
    shown_for: f32,
    /// 1 right after a click, decaying.
    flash: f32,
    was_pressed: bool,
}

/// One frame of the laser's look.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct LaserLook {
    /// Overlay alpha for the beam / cursor (0 = hide).
    pub beam_alpha: f32,
    pub cursor_alpha: f32,
    /// Multipliers on the beam thickness and cursor size.
    pub beam_thick: f32,
    pub cursor_scale: f32,
}

pub(crate) const LASER_FADE_S: f32 = 0.08;

impl LaserAnim {
    pub fn step(&mut self, on_panel: bool, pressed: bool, dt: f32) -> LaserLook {
        let dt = dt.clamp(0.0, 0.1);
        let k = 1.0 - (-dt / LASER_FADE_S).exp();
        let was_hidden = self.fade < 0.01;
        self.fade += ((if on_panel { 1.0 } else { 0.0 }) - self.fade) * k;
        if self.fade < 0.02 && !on_panel {
            self.fade = 0.0;
        }
        if on_panel && was_hidden {
            self.shown_for = 0.0;
        } else {
            self.shown_for += dt;
        }
        if pressed && !self.was_pressed {
            self.flash = 1.0;
        }
        self.was_pressed = pressed;
        self.flash *= (-dt / 0.12).exp();
        // Pop: 0.6 → 1.0 over ~120 ms with a little overshoot.
        let t = (self.shown_for / 0.12).min(1.0);
        let pop = 0.6 + 0.4 * (1.0 + 0.12 * (std::f32::consts::PI * t).sin()) * t;
        let squeeze = if pressed { 0.78 } else { 1.0 };
        LaserLook {
            beam_alpha: self.fade * (if pressed { 0.95 } else { 0.6 } + 0.3 * self.flash).min(1.0),
            cursor_alpha: self.fade,
            beam_thick: 1.0 + 0.5 * self.flash,
            cursor_scale: pop * squeeze * (1.0 - 0.1 * self.flash),
        }
    }
}

/// Laser cursor: how far it sits back from the surface along the beam
/// (keeps it in front of the panel), metres.
pub(crate) const CURSOR_LIFT_M: f32 = 0.002;

/// Where the laser cursor goes: on the beam, `dist` along it (just short
/// of the surface), facing the eye. Its own overlay, parented to the
/// controller like the beam, so it rides the beam's tip every frame
/// instead of being drawn into the panel (a frame or two late).
pub(crate) fn cursor_pose(origin: Vec3A, dir: Vec3A, dist: f32, eye: Vec3A) -> Affine3A {
    let d = dir.normalize_or_zero();
    let p = origin + d * (dist - CURSOR_LIFT_M).max(0.0);
    let z = (eye - p).try_normalize().unwrap_or(-d);
    let x = Vec3A::Y.cross(z).try_normalize().unwrap_or(Vec3A::X);
    Affine3A::from_cols(x, z.cross(x), z, p)
}

/// Debounce for texture rebuilds: a new multiplier is applied once it
/// has been wanted for [`RES_SETTLE_S`] and the panel isn't held.
pub(crate) const RES_SETTLE_S: f64 = 0.75;

#[derive(Default, Clone, Copy, Debug)]
pub(crate) struct ResSettle {
    pending: Option<(f32, f64)>,
}

impl ResSettle {
    /// `Some(k)` when the texture should be rebuilt at `k` now.
    pub fn step(&mut self, current: f32, wanted: f32, now: f64, held: bool) -> Option<f32> {
        if (wanted - current).abs() < 1e-3 {
            self.pending = None;
            return None;
        }
        match self.pending {
            Some((k, since)) if (k - wanted).abs() < 1e-3 => {
                if !held && now - since >= RES_SETTLE_S {
                    self.pending = None;
                    Some(wanted)
                } else {
                    None
                }
            }
            _ => {
                self.pending = Some((wanted, now));
                None
            }
        }
    }
}

/// Readable size: source pixels per headset pixel. Around 1.3 small
/// UI text (9–12 px) still lands on 7–9 headset pixels: legible.
pub(crate) const READ_RATIO: f32 = 1.3;
/// Widest the content may get, radians (90°): past this you'd be
/// turning your head to read a line.
pub(crate) const READ_MAX_ANGLE: f32 = std::f32::consts::FRAC_PI_2;

/// Panel width that makes `src_px` source pixels across readable at
/// Panel width after its capture changes shape from aspect `old` to
/// `new` (w/h). `content`: the box the capture is fitted into, panel
/// points. Auto keeps the frame (the new shape fits inside it); Height /
/// Width rescale the panel so that side of the content keeps its size.
pub(crate) fn kept_width(width_m: f32, content: (f32, f32), old: f32, new: f32, keep: rsoverlay_core::config::SizeKeep) -> f32 {
    use rsoverlay_core::config::SizeKeep;
    let fit = |a: f32| rsoverlay_ui::window_panel::fit(a.max(0.01), content.0, content.1);
    let (o, n) = (fit(old), fit(new));
    let k = match keep {
        SizeKeep::Auto => 1.0,
        SizeKeep::Height => o.1 / n.1.max(1e-3),
        SizeKeep::Width => o.0 / n.0.max(1e-3),
    };
    width_m * k
}

/// Panel width after the shown part of its capture changes from `old`
/// to `new` pixels (width, height) — a crop applied, edited or reset —
/// so each source pixel keeps the metres it had: cropping makes the part
/// as big as it was, never stretched, and the whole window shows at the
/// scale of the crop. `content`: the box the capture is fitted into,
/// panel points.
pub(crate) fn crop_resized_width(width_m: f32, content: (f32, f32), old: (f32, f32), new: (f32, f32)) -> f32 {
    let fit = |d: (f32, f32)| rsoverlay_ui::window_panel::fit((d.0 / d.1.max(1.0)).max(0.01), content.0, content.1);
    let (o, n) = (fit(old), fit(new));
    width_m * (o.0 / n.0.max(1e-3)) * (new.0.max(1.0) / old.0.max(1.0))
}

/// Widest crop shape a panel follows (width over height): a 10:1 strip
/// fits, anything wider is letterboxed inside a 12:1 panel.
pub(crate) const CROP_MAX_ASPECT: f32 = 12.0;

/// Texture height of a window panel showing a `aspect` (w/h) capture:
/// the content box (panel width x this height minus the toolbar strip)
/// takes the capture's shape, so a wide window or crop has no empty band
/// between it and its toolbar. `full_h` is the ordinary panel's height,
/// never exceeded: shapes at or below the ordinary content box's aspect
/// keep the ordinary panel. `ppp`: texels per
/// point at the base size, `toolbar_pts`: the toolbar strip with its gap.
pub(crate) fn crop_panel_tex_h(aspect: f32, width: u32, full_h: u32, ppp: f32, toolbar_pts: f32) -> u32 {
    let a = if aspect.is_finite() { aspect.clamp(0.01, CROP_MAX_ASPECT) } else { 1.0 };
    let h = width as f32 / a + toolbar_pts * ppp;
    (h.round() as u32).clamp((toolbar_pts * 2.0 * ppp) as u32, full_h.max(1))
}

/// The DJ layout: the main window is this wide (metres), this far out,
/// its centre this far below the eyes, tilted back toward the eyes by
/// this much (a screen on a desk you look down at).
pub(crate) const DJ_MAIN_WIDTH_M: f32 = 1.5;
pub(crate) const DJ_DISTANCE_M: f32 = 0.9;
pub(crate) const DJ_DROP_M: f32 = -0.6;
pub(crate) const DJ_TILT_DEG: f32 = 30.0;
/// The second window (rekordbox's browser): width, and the gap to the main one.
pub(crate) const DJ_SIDE_WIDTH_M: f32 = 0.8;
pub(crate) const DJ_SIDE_GAP_M: f32 = 0.05;

/// A panel on a circle of `dist` around `eye`, `yaw` radians right of the
/// flat forward `fwd`, centred `drop` above the eyes (negative = below),
/// facing back at the wearer and leaning its top away by `tilt` radians
/// (the panel's face turns up toward the eyes).
pub(crate) fn desk_pose(eye: Vec3A, fwd: Vec3A, yaw: f32, dist: f32, drop: f32, tilt: f32) -> Affine3A {
    let fwd = Vec3A::new(fwd.x, 0.0, fwd.z).try_normalize().unwrap_or(Vec3A::NEG_Z);
    let dir = Vec3A::from(glam::Quat::from_rotation_y(-yaw) * glam::Vec3::from(fwd));
    let pos = eye + dir * dist + Vec3A::new(0.0, drop, 0.0);
    let z = -dir;
    let x = Vec3A::Y.cross(z).try_normalize().unwrap_or(Vec3A::X);
    let (sin, cos) = tilt.sin_cos();
    Affine3A::from_cols(x, Vec3A::Y * cos - z * sin, z * cos + Vec3A::Y * sin, pos)
}

/// (main, side) poses of the DJ layout for a wearer at `eye` looking
/// along `fwd`: the main window ahead, the second beside it on the right,
/// edge to edge on the same circle.
pub(crate) fn dj_poses(eye: Vec3A, fwd: Vec3A) -> (Affine3A, Affine3A) {
    let tilt = DJ_TILT_DEG.to_radians();
    let main = desk_pose(eye, fwd, 0.0, DJ_DISTANCE_M, DJ_DROP_M, tilt);
    let along = (DJ_MAIN_WIDTH_M + DJ_SIDE_WIDTH_M) / 2.0 + DJ_SIDE_GAP_M;
    let side = desk_pose(eye, fwd, (along / DJ_DISTANCE_M).min(1.4), DJ_DISTANCE_M, DJ_DROP_M, tilt);
    (main, side)
}

/// `dist_m`: the content (`content_frac` of the panel's width) spans
/// src_px / ([`READ_RATIO`] x headset px per radian), at most
/// [`READ_MAX_ANGLE`]. Returns (width m, capped).
pub(crate) fn readable_width(src_px: u32, content_frac: f32, dist_m: f32, px_per_rad: f32) -> (f32, bool) {
    let want = src_px as f32 / (READ_RATIO * px_per_rad.max(1.0));
    let angle = want.min(READ_MAX_ANGLE);
    let content_w = 2.0 * dist_m.max(0.05) * (0.5 * angle).tan();
    (content_w / content_frac.clamp(0.2, 1.0), want > READ_MAX_ANGLE)
}

/// A resize handle around a panel: which edge or corner, as the
/// direction from the centre (x right, y up): (1, 1) top-right corner,
/// (-1, 0) left edge, (0, 1) top edge, (0, -1) bottom edge. The handle
/// lives in a ring OUTSIDE the panel quad: every point on the panel
/// (toolbar and its buttons included) belongs to the panel, never to a
/// handle.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) struct EdgeHandle {
    pub hx: i8,
    pub hy: i8,
}

/// How far outside the panel's edge the handle catches the laser, metres.
pub(crate) const EDGE_RING_M: f32 = 0.05;
/// How far along an edge (towards its middle, still outside the panel)
/// a corner handle reaches, metres.
pub(crate) const EDGE_CORNER_M: f32 = 0.05;
/// Distance of the drawn handle's centre from the panel's edge or corner
/// (per axis), metres: the middle of the ring.
pub(crate) const EDGE_HANDLE_OFFSET_M: f32 = 0.028;
/// Width of the drawn handle overlay, metres.
pub(crate) const EDGE_HANDLE_SIZE_M: f32 = 0.06;

/// Handle under a laser point `local` (metres from the panel centre, y
/// up, may be outside the quad) on a panel `size` (w, h) metres, if any.
/// Inside the quad: never. Outside, within [`EDGE_RING_M`] of it: the
/// corner handle where both axes are outside (or the point is within
/// [`EDGE_CORNER_M`] of the corner along the edge), else the edge handle.
pub(crate) fn edge_handle_at(local: (f32, f32), size: (f32, f32)) -> Option<EdgeHandle> {
    let (hw, hh) = (size.0 / 2.0, size.1 / 2.0);
    // Distance outside the quad on each axis (negative: inside that span).
    let (ox, oy) = (local.0.abs() - hw, local.1.abs() - hh);
    if (ox <= 0.0 && oy <= 0.0) || ox > EDGE_RING_M || oy > EDGE_RING_M {
        return None;
    }
    let (sx, sy) = (if local.0 < 0.0 { -1 } else { 1 }, if local.1 < 0.0 { -1 } else { 1 });
    let small = size.0.min(size.1);
    let reach = EDGE_CORNER_M.min(0.3 * small);
    if (ox > 0.0 && oy > -reach) || (oy > 0.0 && ox > -reach) {
        Some(EdgeHandle { hx: sx, hy: sy })
    } else if ox > 0.0 {
        Some(EdgeHandle { hx: sx, hy: 0 })
    } else {
        Some(EdgeHandle { hx: 0, hy: sy })
    }
}

/// Where the handle is drawn, panel-local metres: outside the edge or
/// corner, in the middle of the ring.
pub(crate) fn edge_handle_draw_point(h: EdgeHandle, size: (f32, f32)) -> (f32, f32) {
    let (rx, ry) = edge_handle_point(h, size);
    (rx + f32::from(h.hx) * EDGE_HANDLE_OFFSET_M, ry + f32::from(h.hy) * EDGE_HANDLE_OFFSET_M)
}

/// The drawn handle's turn about the panel's normal, radians: its arrow
/// points along the resize direction.
pub(crate) fn edge_handle_angle(h: EdgeHandle) -> f32 {
    f32::from(h.hy).atan2(f32::from(h.hx))
}

/// The handle's anchor point on the panel's edge or corner, panel-local
/// metres (the resize scales about the opposite one).
pub(crate) fn edge_handle_point(h: EdgeHandle, size: (f32, f32)) -> (f32, f32) {
    (f32::from(h.hx) * size.0 / 2.0, f32::from(h.hy) * size.1 / 2.0)
}

/// Where a ray meets a panel's plane, panel-local metres (y up), also
/// outside the quad (a drag leaves the panel). None if parallel / behind.
pub(crate) fn ray_panel_local(pose: &Affine3A, origin: Vec3A, dir: Vec3A) -> Option<(f32, f32)> {
    let n = pose.matrix3.z_axis;
    let denom = n.dot(dir);
    if denom.abs() < 1e-6 {
        return None;
    }
    let t = n.dot(pose.translation - origin) / denom;
    if t <= 0.0 {
        return None;
    }
    let l = pose.inverse().transform_point3a(origin + dir * t);
    Some((l.x, l.y))
}

/// Scale factor for dragging `h` to `target` (panel-local metres, the
/// laser point minus the grab offset): the target's progress along the
/// line from the opposite rim point to the handle, aspect kept.
pub(crate) fn edge_resize_scale(h: EdgeHandle, size: (f32, f32), target: (f32, f32)) -> f32 {
    let (hx, hy) = edge_handle_point(h, size);
    let (ax, ay) = (-hx, -hy);
    let (vx, vy) = (hx - ax, hy - ay);
    let len2 = (vx * vx + vy * vy).max(1e-9);
    (((target.0 - ax) * vx + (target.1 - ay) * vy) / len2).max(0.0)
}

/// Width limits for an edge resize, metres: the dashboard keeps its bar
/// and pages usable, the keyboard its keys.
pub(crate) const DASH_WIDTH_RANGE: (f32, f32) = (0.40, 2.5);
pub(crate) const KB_WIDTH_RANGE: (f32, f32) = (0.30, 1.6);

/// New width for dragging `h` to `target` on a panel `size` (w, h)
/// metres, kept inside `range`.
pub(crate) fn edge_resize_width(h: EdgeHandle, size: (f32, f32), target: (f32, f32), range: (f32, f32)) -> f32 {
    (size.0 * edge_resize_scale(h, size, target)).clamp(range.0, range.1)
}

/// The panel's pose after scaling by `s` about the point opposite the
/// handle: that rim point stays where it is in the world, the handle's
/// side follows the hand.
pub(crate) fn edge_resized_pose(pose: &Affine3A, h: EdgeHandle, size: (f32, f32), s: f32) -> Affine3A {
    let (hx, hy) = edge_handle_point(h, size);
    let centre = Vec3A::new(hx * (s - 1.0), hy * (s - 1.0), 0.0);
    Affine3A { translation: pose.transform_point3a(centre), ..*pose }
}

/// A stand-in for a SteamVR overlay (tests): a flat quad `width` metres
/// wide (`aspect` = height / width) at `pose`, its face along +Z.
/// Also used live as our own hit test for the wrist (see vr.rs).
#[derive(Copy, Clone, Debug)]
pub(crate) struct SimOverlay {
    pub pose: Affine3A,
    pub width: f32,
    pub aspect: f32,
}

impl SimOverlay {
    /// Ray hit like `ComputeOverlayIntersection`: (uv with v up from the
    /// bottom, distance), or None if the ray misses the quad.
    pub fn intersect(&self, origin: Vec3A, dir: Vec3A) -> Option<([f32; 2], f32)> {
        let n = self.pose.matrix3.z_axis;
        let denom = n.dot(dir);
        if denom.abs() < 1e-6 {
            return None;
        }
        let t = n.dot(self.pose.translation - origin) / denom;
        if t <= 0.0 {
            return None;
        }
        let local = self.pose.inverse().transform_point3a(origin + dir * t);
        let (w, h) = (self.width, self.width * self.aspect);
        let uv = [local.x / w + 0.5, local.y / h + 0.5];
        ((0.0..=1.0).contains(&uv[0]) && (0.0..=1.0).contains(&uv[1])).then_some((uv, t))
    }
}

/// The panel a ray picks among visible overlays: top layer first, then
/// nearest (the same rule the VR loop uses with SteamVR's intersections).
#[cfg(test)]
pub(crate) fn pick(panels: &[(usize, SimOverlay, bool)], origin: Vec3A, dir: Vec3A) -> Option<(usize, [f32; 2], f32)> {
    let mut best: Option<(usize, [f32; 2], f32)> = None;
    for &(i, o, visible) in panels {
        if !visible {
            continue;
        }
        if let Some((uv, d)) = o.intersect(origin, dir) {
            if best.is_none_or(|b| hit_beats((i, d), (b.0, b.2))) {
                best = Some((i, uv, d));
            }
        }
    }
    best
}

#[cfg(test)]
mod sim {
    //! Scripted VR sessions: an eye, panels as [`SimOverlay`]s and a
    //! controller ray, stepped frame by frame through the same decisions
    //! the VR loop makes.
    use super::*;

    #[test]
    fn view_frame_is_level_upright_and_follows_the_head_lying_down() {
        let at = |q: Quat| Affine3A::from_rotation_translation(q, EYE.into());
        let pitch = |d: f32| Quat::from_rotation_x(d.to_radians());
        // Standing, looking a bit up or far down: level, straight ahead.
        for d in [0.0, 25.0, -30.0, -70.0] {
            let v = view_frame(&at(pitch(d)));
            assert!((v.matrix3.y_axis - Vec3A::Y).length() < 1e-4, "pitch {d}: {v:?}");
            assert!((v.matrix3.z_axis - Vec3A::Z).length() < 1e-4, "pitch {d}");
        }
        // On your back, propped up or flat, even past vertical: where you look.
        for d in [45.0, 70.0, 90.0, 100.0] {
            let h = at(pitch(d));
            let v = view_frame(&h);
            assert!((v.matrix3.z_axis - h.matrix3.z_axis).length() < 1e-4, "back {d}");
            assert!((v.matrix3.y_axis - h.matrix3.y_axis).length() < 1e-3, "back {d}");
        }
        // Head turned a little on the pillow: the panels don't roll.
        let v = view_frame(&at(pitch(60.0) * Quat::from_rotation_z(10f32.to_radians())));
        assert!(v.matrix3.x_axis.y.abs() < 1e-4);
        // On your side: the panels lie on their side too, ahead.
        let h = at(Quat::from_rotation_z(90f32.to_radians()));
        let v = view_frame(&h);
        assert!((v.matrix3.y_axis - h.matrix3.y_axis).length() < 1e-4);
        assert!((v.matrix3.determinant() - 1.0).abs() < 1e-4);
        // A panel dragged overhead keeps the head's up.
        let h = at(pitch(90.0));
        let up = view_frame(&h).matrix3.y_axis;
        let p = grab_target(EYE + Vec3A::Y, Vec3A::ZERO, 1.0, None, Quat::IDENTITY, Some(EYE), up);
        assert!((p.matrix3.y_axis - up).length() < 1e-4);
    }

    #[test]
    fn tutorial_card_sits_ahead_to_the_right_facing_you() {
        let hmd = Affine3A::from_translation(glam::Vec3::new(0.5, 1.7, 0.2));
        let p = tutorial_pose(&hmd);
        let rel = p.translation - hmd.translation;
        assert!((rel.length() - (TUTORIAL_DISTANCE_M.powi(2) + TUTORIAL_DROP_M.powi(2)).sqrt()).abs() < 1e-4);
        assert!(rel.x > 0.1 && rel.z < -0.6, "to the right and ahead: {rel:?}");
        assert!((rel.y - TUTORIAL_DROP_M).abs() < 1e-5);
        assert!(p.matrix3.y_axis.y > 0.98 && p.matrix3.x_axis.y.abs() < 1e-5, "level, tipped up a few degrees toward the eyes");
        // +Z (the visible side) points back at the eyes.
        assert!(p.matrix3.z_axis.dot(-rel.normalize()) > 0.99);
        // Looking along +X it is still to the right of the gaze (toward +Z).
        let turned = Affine3A::from_rotation_y(-std::f32::consts::FRAC_PI_2);
        let q = tutorial_pose(&turned);
        assert!(q.translation.x > 0.5 && q.translation.z > 0.1, "{:?}", q.translation);
    }

    #[test]
    fn tutorial_sight_cone() {
        let hmd = Affine3A::from_translation(glam::Vec3::new(0.0, 1.7, 0.0));
        let card = tutorial_pose(&hmd);
        assert!(tutorial_in_sight(&hmd, &card, TUTORIAL_SIGHT_DEG));
        let away = Affine3A::from_rotation_y(2.0) * hmd;
        assert!(!tutorial_in_sight(&away, &card, TUTORIAL_SIGHT_DEG));
    }

    #[test]
    fn edge_handles_live_outside_the_panel() {
        let size = (0.9, 0.5625);
        let (hw, hh) = (0.45, 0.28125);
        let out = 0.02; // inside the ring
        // Corners, outside both axes.
        assert_eq!(edge_handle_at((hw + out, hh + out), size), Some(EdgeHandle { hx: 1, hy: 1 }));
        assert_eq!(edge_handle_at((hw + out, -hh - out), size), Some(EdgeHandle { hx: 1, hy: -1 }));
        assert_eq!(edge_handle_at((-hw - out, hh + out), size), Some(EdgeHandle { hx: -1, hy: 1 }));
        assert_eq!(edge_handle_at((-hw - out, -hh - out), size), Some(EdgeHandle { hx: -1, hy: -1 }));
        // Edges away from the corners, all four sides.
        assert_eq!(edge_handle_at((hw + out, 0.0), size), Some(EdgeHandle { hx: 1, hy: 0 }));
        assert_eq!(edge_handle_at((-hw - out, 0.1), size), Some(EdgeHandle { hx: -1, hy: 0 }));
        assert_eq!(edge_handle_at((0.1, hh + out), size), Some(EdgeHandle { hx: 0, hy: 1 }));
        assert_eq!(edge_handle_at((0.0, -hh - out), size), Some(EdgeHandle { hx: 0, hy: -1 }));
        // Beyond the ring: nothing.
        assert_eq!(edge_handle_at((hw + EDGE_RING_M + 0.01, 0.0), size), None);
        assert_eq!(edge_handle_at((0.0, hh + EDGE_RING_M + 0.01), size), None);
        assert_eq!(edge_handle_at((hw + EDGE_RING_M + 0.01, hh + 0.01), size), None);
        // A tiny panel still has a ring.
        assert_eq!(edge_handle_at((0.075 + out, 0.0), (0.15, 0.09)), Some(EdgeHandle { hx: 1, hy: 0 }));
    }

    #[test]
    fn nothing_on_the_panel_is_ever_a_handle() {
        // Every point of the quad, edges and corners included (the toolbar
        // and its X button live inside the quad), on panels of any size.
        for size in [(0.9, 0.5625), (0.56, 0.35), (0.15, 0.09), (2.0, 1.2)] {
            let (hw, hh) = (size.0 / 2.0, size.1 / 2.0);
            for i in 0..=40 {
                for j in 0..=40 {
                    let p = (-hw + size.0 * i as f32 / 40.0, -hh + size.1 * j as f32 / 40.0);
                    assert_eq!(edge_handle_at(p, size), None, "{p:?} on {size:?}");
                }
            }
        }
    }

    #[test]
    fn edge_handle_corner_wins_near_the_corner() {
        let size = (0.9, 0.5625);
        let (hw, hh) = (0.45, 0.28125);
        // Just beside the right edge near its top end: the corner, not the edge.
        assert_eq!(edge_handle_at((hw + 0.01, hh - 0.02), size), Some(EdgeHandle { hx: 1, hy: 1 }));
        // Just above the top edge near its right end: also the corner.
        assert_eq!(edge_handle_at((hw - 0.02, hh + 0.01), size), Some(EdgeHandle { hx: 1, hy: 1 }));
        // Further along, the edge takes over.
        assert_eq!(edge_handle_at((hw + 0.01, hh - EDGE_CORNER_M - 0.02), size), Some(EdgeHandle { hx: 1, hy: 0 }));
        assert_eq!(edge_handle_at((hw - EDGE_CORNER_M - 0.02, hh + 0.01), size), Some(EdgeHandle { hx: 0, hy: 1 }));
        // Bottom corner beside the toolbar's X: outside the quad only.
        assert_eq!(edge_handle_at((hw - 0.03, -hh + 0.01), size), None);
        assert_eq!(edge_handle_at((hw + 0.01, -hh + 0.03), size), Some(EdgeHandle { hx: 1, hy: -1 }));
    }

    #[test]
    fn dashboard_edge_resize_clamps_and_keeps_the_opposite_corner() {
        let size = (0.85, 0.53125);
        let br = EdgeHandle { hx: 1, hy: -1 };
        let (cx, cy) = edge_handle_point(br, size);
        // Dragged far out: capped at the maximum; far in: at the minimum.
        assert_eq!(edge_resize_width(br, size, (cx + 5.0, cy - 5.0), DASH_WIDTH_RANGE), DASH_WIDTH_RANGE.1);
        assert_eq!(edge_resize_width(br, size, (-cx, -cy), DASH_WIDTH_RANGE), DASH_WIDTH_RANGE.0);
        // A grown dashboard: the top-left corner stays put in the world.
        let pose = Affine3A::from_translation(glam::Vec3::new(0.2, 1.5, -0.7));
        let w = edge_resize_width(br, size, (cx + 0.3, cy - 0.3 * size.1 / size.0), DASH_WIDTH_RANGE);
        assert!(w > size.0 && w < DASH_WIDTH_RANGE.1);
        let np = edge_resized_pose(&pose, br, size, w / size.0);
        let corner = |p: &Affine3A, s: (f32, f32)| p.transform_point3a(Vec3A::new(-s.0 / 2.0, s.1 / 2.0, 0.0));
        let nsize = (w, w * size.1 / size.0);
        assert!((corner(&pose, size) - corner(&np, nsize)).length() < 1e-5);
        // The keyboard has its own, tighter limits.
        assert_eq!(edge_resize_width(br, size, (-cx, -cy), KB_WIDTH_RANGE), KB_WIDTH_RANGE.0);
        assert_eq!(edge_resize_width(br, size, (cx + 5.0, cy - 5.0), KB_WIDTH_RANGE), KB_WIDTH_RANGE.1);
    }

    #[test]
    fn edge_handle_is_drawn_in_the_ring_pointing_along_the_resize() {
        let size = (0.9, 0.5625);
        for (hx, hy) in [(1, 1), (-1, 1), (1, -1), (-1, -1), (1, 0), (-1, 0), (0, 1), (0, -1)] {
            let h = EdgeHandle { hx, hy };
            let (x, y) = edge_handle_draw_point(h, size);
            // The drawn handle sits in its own catch zone, never on the panel.
            assert_eq!(edge_handle_at((x, y), size), Some(h), "{h:?}");
            assert!(x.abs() > 0.45 || y.abs() > 0.28125);
        }
        assert!((edge_handle_angle(EdgeHandle { hx: 1, hy: 0 })).abs() < 1e-6);
        assert!((edge_handle_angle(EdgeHandle { hx: 0, hy: 1 }) - std::f32::consts::FRAC_PI_2).abs() < 1e-6);
        assert!((edge_handle_angle(EdgeHandle { hx: -1, hy: -1 }) + 3.0 * std::f32::consts::FRAC_PI_4).abs() < 1e-6);
    }

    #[test]
    fn edge_resize_scales_about_the_opposite_corner() {
        let pose = Affine3A::from_rotation_translation(Quat::from_rotation_y(0.4), Vec3A::new(1.0, 1.5, -2.0).into());
        let size = (0.9, 0.5625);
        let h = EdgeHandle { hx: 1, hy: 1 };
        let corner = |p: &Affine3A, s: (f32, f32), hh: EdgeHandle| {
            let (x, y) = edge_handle_point(hh, s);
            p.transform_point3a(Vec3A::new(x, y, 0.0))
        };
        let anchor = corner(&pose, size, EdgeHandle { hx: -1, hy: -1 });
        // Drag the corner out along the diagonal to 1.5x.
        let t = (0.9, 0.5625);
        let s = edge_resize_scale(h, size, (t.0, t.1));
        assert!((s - 1.5).abs() < 1e-5, "{s}");
        let np = edge_resized_pose(&pose, h, size, s);
        let nsize = (size.0 * s, size.1 * s);
        assert!((corner(&np, nsize, EdgeHandle { hx: -1, hy: -1 }) - anchor).length() < 1e-5);
        // The handle corner ends up at the dragged point.
        let want = pose.transform_point3a(Vec3A::new(t.0, t.1, 0.0));
        assert!((corner(&np, nsize, h) - want).length() < 1e-5);
        // Orientation untouched.
        assert!(np.matrix3.abs_diff_eq(pose.matrix3, 1e-6));
        // Dragging inside shrinks, and never goes negative.
        assert!(edge_resize_scale(h, size, (0.0, 0.0)) < 1.0);
        assert_eq!(edge_resize_scale(h, size, (-2.0, -2.0)), 0.0);
        // Edge handle: aspect kept (only the x distance matters), the
        // opposite edge's midpoint stays put.
        let e = EdgeHandle { hx: -1, hy: 0 };
        let s = edge_resize_scale(e, size, (-1.35, 0.2));
        assert!((s - 2.0).abs() < 1e-5, "{s}");
        let anchor = corner(&pose, size, EdgeHandle { hx: 1, hy: 0 });
        let np = edge_resized_pose(&pose, e, size, s);
        assert!((corner(&np, (size.0 * s, size.1 * s), EdgeHandle { hx: 1, hy: 0 }) - anchor).length() < 1e-5);
    }

    #[test]
    fn a_ray_maps_onto_the_panel_plane() {
        let pose = Affine3A::from_translation(Vec3A::new(0.0, 1.5, -2.0).into());
        let l = ray_panel_local(&pose, Vec3A::new(0.0, 1.5, 0.0), Vec3A::new(0.1, 0.0, -1.0).normalize()).unwrap();
        assert!((l.0 - 0.2).abs() < 1e-5 && l.1.abs() < 1e-5, "{l:?}");
        // Still resolves well outside the quad, never behind the hand.
        assert!(ray_panel_local(&pose, Vec3A::new(0.0, 1.5, 0.0), Vec3A::new(1.0, 0.0, -0.2).normalize()).is_some());
        assert!(ray_panel_local(&pose, Vec3A::new(0.0, 1.5, 0.0), Vec3A::Z).is_none());
    }

    #[test]
    fn size_preservation_keeps_the_chosen_side() {
        use rsoverlay_core::config::SizeKeep;
        let content = (960.0, 548.0);
        let fit = |w: f32, a: f32| {
            let (pw, ph) = rsoverlay_ui::window_panel::fit(a, content.0, content.1);
            (w * pw / content.0, w * ph / content.0)
        };
        // 16:9 monitor → a tall 9:16 window, panel 0.9 m wide.
        let (old, new) = (16.0 / 9.0, 9.0 / 16.0);
        for keep in [SizeKeep::Auto, SizeKeep::Height, SizeKeep::Width] {
            let w = kept_width(0.9, content, old, new, keep);
            let (b, a) = (fit(0.9, old), fit(w, new));
            match keep {
                // Same frame: the tall window fits inside the old one.
                SizeKeep::Auto => assert!((w - 0.9).abs() < 1e-6),
                SizeKeep::Height => assert!((a.1 - b.1).abs() < 1e-4, "{a:?} vs {b:?}"),
                SizeKeep::Width => assert!((a.0 - b.0).abs() < 1e-4, "{a:?} vs {b:?}"),
            }
        }
        // Unchanged shape: never resizes.
        for keep in [SizeKeep::Auto, SizeKeep::Height, SizeKeep::Width] {
            assert!((kept_width(0.7, content, 1.6, 1.6, keep) - 0.7).abs() < 1e-6);
        }
    }

    const EYE: Vec3A = Vec3A::new(0.0, 1.6, 0.0);
    /// Panel indices, as in the VR loop.
    const WRIST: usize = 0;
    const KEYBOARD: usize = 2;
    const WINDOW: usize = 3;

    fn ray_at(from: Vec3A, target: Vec3A) -> (Vec3A, Vec3A) {
        (from, (target - from).normalize())
    }

    /// The beta.1 bug report: a keyboard tilted in front of a window's
    /// lower edge. Where they overlap the laser must hit the keyboard
    /// (drawn on top), even though the window is nearer along the ray.
    #[test]
    fn keyboard_over_a_window_gets_the_laser_where_it_is_drawn() {
        let window = SimOverlay { pose: face(Vec3A::new(0.0, 1.3, -1.0), EYE), width: 1.2, aspect: 0.6 };
        // Keyboard behind the window's bottom edge, tilted up 40°.
        let kb_pos = Vec3A::new(0.0, 1.05, -1.15);
        let kb_pose = Affine3A::from_rotation_translation(Quat::from_rotation_x(-40f32.to_radians()), kb_pos.into());
        let keyboard = SimOverlay { pose: kb_pose, width: 0.75, aspect: 0.4 };
        let panels = [(WINDOW, window, true), (KEYBOARD, keyboard, true)];
        let hand = Vec3A::new(0.1, 1.2, -0.3);

        // Overlap: the ray crosses the window first, but the keyboard wins.
        let (o, d) = ray_at(hand, kb_pos);
        assert!(window.intersect(o, d).is_some_and(|(_, dw)| keyboard.intersect(o, d).is_some_and(|(_, dk)| dw < dk)), "scene sanity: window nearer");
        assert_eq!(pick(&panels, o, d).map(|p| p.0), Some(KEYBOARD));
        // Above the keyboard: plain window.
        let (o, d) = ray_at(hand, Vec3A::new(0.0, 1.5, -1.0));
        assert_eq!(pick(&panels, o, d).map(|p| p.0), Some(WINDOW));
        // Hidden panels never catch the laser.
        let hidden = [(WINDOW, window, true), (KEYBOARD, keyboard, false)];
        let (o, d) = ray_at(hand, kb_pos);
        assert_eq!(pick(&hidden, o, d).map(|p| p.0), Some(WINDOW));
    }

    #[test]
    fn uv_matches_steamvr_orientation() {
        let o = SimOverlay { pose: face(Vec3A::new(0.0, 1.6, -1.0), EYE), width: 1.0, aspect: 0.5 };
        // Centre.
        let (uv, d) = o.intersect(EYE, -Vec3A::Z).unwrap();
        assert!((uv[0] - 0.5).abs() < 1e-4 && (uv[1] - 0.5).abs() < 1e-4 && (d - 1.0).abs() < 1e-4);
        // Upper-left area: u small, v large (v counts up from the bottom).
        let (o2, d2) = ray_at(EYE, Vec3A::new(-0.4, 1.8, -1.0));
        let (uv, _) = o.intersect(o2, d2).unwrap();
        assert!(uv[0] < 0.2 && uv[1] > 0.8, "{uv:?}");
        // Off the edge: miss.
        let (o3, d3) = ray_at(EYE, Vec3A::new(0.8, 1.6, -1.0));
        assert!(o.intersect(o3, d3).is_none());
    }

    #[test]
    fn wrist_is_drawn_over_everything() {
        assert!(hit_beats((WRIST, 2.0), (KEYBOARD, 0.5)));
        assert!(hit_beats((KEYBOARD, 2.0), (WINDOW, 0.5)));
    }

    /// Carrying a panel with the controller: upright + facing you by
    /// default; with Tilt, it follows the hand's roll.
    #[test]
    fn grabbed_panel_follows_the_hand_only_with_tilt() {
        let hit = Vec3A::new(0.0, 1.5, -1.0);
        let rolled = Quat::from_rotation_z(30f32.to_radians());

        // Default: the hand rolls 30°, the panel stays level and faces you.
        let p = grab_target(hit, Vec3A::ZERO, 1.0, None, rolled, Some(EYE), Vec3A::Y);
        assert!(p.matrix3.x_axis.y.abs() < 1e-4, "no roll: {:?}", p.matrix3.x_axis);
        let to_eye = (EYE - p.translation).normalize();
        assert!(p.matrix3.z_axis.dot(to_eye) > 0.999);

        // Tilt on: grabbed level (rel = identity), the hand rolls 30° → the
        // panel rolls 30° with it.
        let p = grab_target(hit, Vec3A::ZERO, 1.0, Some(Quat::IDENTITY), rolled, Some(EYE), Vec3A::Y);
        let roll = p.matrix3.x_axis.y.atan2(p.matrix3.x_axis.x).to_degrees();
        assert!((roll - 30.0).abs() < 0.1, "roll {roll}");

        // The grab point stays under the laser: a panel held by its left
        // edge hangs to the right of the hit.
        let p = grab_target(hit, Vec3A::new(0.5, 0.0, 0.0), 1.0, None, Quat::IDENTITY, Some(EYE), Vec3A::Y);
        assert!(p.translation.x > hit.x + 0.45);
    }

    /// Stick while grabbing, frame by frame: with the lock, a sloppy
    /// diagonal push only resizes; after recentring it can push / pull.
    #[test]
    fn scripted_stick_session_with_the_axis_lock() {
        let frames = [(0.0, 0.0), (0.7, 0.3), (0.6, 0.8), (0.1, 0.9), (0.0, 0.0), (0.2, -0.9), (0.9, -0.5)];
        let mut axis = None;
        let out: Vec<(f32, f32)> = frames.iter().map(|&(x, y)| lock_axis(&mut axis, stick(x), stick(y))).collect();
        // Resizing frames: only x moves.
        assert!(out[1].1 == 0.0 && out[1].0 > 0.0);
        assert!(out[2].1 == 0.0 && out[2].0 > 0.0);
        // Back in the dead zone on x, still locked to resize: nothing.
        assert_eq!(out[3], (0.0, 0.0));
        // Recentred, then a pull: push/pull only, even when x creeps in.
        assert!(out[5].0 == 0.0 && out[5].1 < 0.0);
        assert!(out[6].0 == 0.0 && out[6].1 < 0.0);
    }

    /// The SteamVR menu, pins and the Windows button, over a session.
    #[test]
    fn what_windows_show_over_a_session() {
        // (steamvr menu, windows up, pinned, held, in view)
        assert!(window_shown(false, true, false, false, true), "up and in view");
        assert!(!window_shown(false, false, false, false, true), "Windows button hid them");
        assert!(window_shown(false, false, true, false, true), "pinned stays");
        assert!(!window_shown(true, true, true, false, true), "SteamVR menu hides everything");
        assert!(!window_shown(false, true, false, false, false), "out of view");
        assert!(window_shown(false, true, false, true, false), "held panels never fade");
    }

    /// Tester reports: closing the dashboard took the windows with it.
    /// Dashboard and Windows are independent: only the Windows button
    /// (or opening a new window) changes whether windows show.
    #[test]
    fn dashboard_and_windows_button_are_independent() {
        // window_shown has no dashboard input at all: a session of
        // dashboard open / close can't change the answer.
        let mut up = true;
        let shown = |up: bool| window_shown(false, up, false, false, true);
        assert!(shown(up), "reading Discord");
        // Dashboard opened and closed: nothing to do with windows.
        assert!(shown(up));
        // Windows button → hidden ("minimised"); dashboard still free.
        up = !up;
        assert!(!shown(up));
        // Windows button again → back, without the dashboard.
        up = !up;
        assert!(shown(up));
        // Hidden, then a new window is opened: everything comes back.
        up = false;
        up = windows_up_after(up, 1, 2);
        assert!(shown(up));
        // Closing one doesn't bring them back.
        assert!(!windows_up_after(false, 2, 1));
    }

    #[test]
    fn render_throttling_and_toolbar_auto_hide() {
        let bg = 0.2;
        assert!(should_render(true, false, false, 0.0, bg, false), "looked at: every frame");
        assert!(!should_render(false, false, false, 0.05, bg, false), "away: waits");
        assert!(should_render(false, false, false, 0.25, bg, false), "…until the unwatched interval");
        assert!(!should_render(true, true, false, 0.05, bg, false), "dimmed by Focus: throttled even in view");
        assert!(should_render(false, true, true, 0.0, bg, false), "Keep smooth: always");
        assert!(should_render(false, false, false, 0.0, bg, true), "input: always");

        assert!(toolbar_visible(false, 100.0, f64::NEG_INFINITY), "auto-hide off: always");
        assert!(!toolbar_visible(true, 100.0, f64::NEG_INFINITY), "never pointed at: hidden");
        assert!(toolbar_visible(true, 100.0, 99.0), "lingers after the laser leaves");
        assert!(!toolbar_visible(true, 100.0, 98.0));
    }

    /// Focus over a session: gaze moves between two windows, the laser
    /// lands on one, then leaves.
    #[test]
    fn scripted_focus_session() {
        let mut focus = None;
        // Looking at window 1 (angles: w1 5°, w2 30°).
        focus = pick_focus(focus, None, &[(1, 5.0), (2, 30.0)]);
        assert_eq!(focus, Some(1));
        // Glance slightly towards 2: not clearly nearer, focus holds.
        focus = pick_focus(focus, None, &[(1, 12.0), (2, 9.0)]);
        assert_eq!(focus, Some(1));
        // Point the laser at 2: it takes focus immediately.
        focus = pick_focus(focus, Some(2), &[(1, 12.0), (2, 9.0)]);
        assert_eq!(focus, Some(2));
        // Laser off, gaze back on 1 and clearly nearer: focus moves.
        focus = pick_focus(focus, None, &[(1, 3.0), (2, 25.0)]);
        assert_eq!(focus, Some(1));
    }

    /// Steam Frame-ish: ~16 px/deg at the centre (917 px/rad).
    const PPR: f32 = 917.0;

    /// The tester's 2560 x 1440 monitor in the 1920-texel panel was
    /// drawn ~1920 texels wide: resampled twice (here, then SteamVR),
    /// blurrier than XSOverlay. Native = exactly 2560 texels.
    #[test]
    fn monitor_capture_is_drawn_one_pixel_per_texel() {
        let k = native_render_k(1.0, 2560, 1920.0);
        assert!((k - 1.333).abs() < 1e-3);
        // Next frame the capture is 2560 texels wide: stays put.
        assert!((native_render_k(k, 2560, 1920.0 * k) - k).abs() < 1e-6);
        assert_eq!((1920.0 * k).round(), 2560.0, "a whole 2560 texels");
        // 4K fits; 8K is capped.
        assert!((native_render_k(1.0, 3840, 1920.0) - 2.0).abs() < 1e-3);
        assert_eq!(native_render_k(1.0, 7680, 1920.0), RENDER_K.1);
        // Tall window, height-limited: drawn 1000 texels wide for a
        // 1200-px window → 1.2x.
        assert!((native_render_k(1.0, 1200, 1000.0) - 1.2).abs() < 1e-3);
        // Small windows keep the base; nothing drawn yet → unchanged.
        assert_eq!(native_render_k(1.0, 800, 1500.0), 1.0);
        assert_eq!(native_render_k(1.3, 2560, 0.0), 1.3);
    }

    #[test]
    fn resolution_changes_wait_until_settled_and_released() {
        let mut s = ResSettle::default();
        assert_eq!(s.step(1.0, 1.0, 0.0, false), None, "nothing to do");
        assert_eq!(s.step(1.0, 1.41, 0.0, false), None, "just changed");
        assert_eq!(s.step(1.0, 1.41, 0.5, false), None, "not settled");
        assert_eq!(s.step(1.0, 1.41, 1.0, true), None, "held: wait");
        assert_eq!(s.step(1.0, 1.41, 1.1, false), Some(1.41));
        // Wobbling between two values restarts the clock.
        let mut s = ResSettle::default();
        s.step(1.0, 1.19, 0.0, false);
        s.step(1.0, 1.41, 0.5, false);
        assert_eq!(s.step(1.0, 1.41, 1.0, false), None);
        assert_eq!(s.step(1.0, 1.41, 1.3, false), Some(1.41));
        // Back to the current value cancels.
        let mut s = ResSettle::default();
        s.step(1.0, 1.41, 0.0, false);
        assert_eq!(s.step(1.0, 1.0, 0.5, false), None);
        assert_eq!(s.step(1.0, 1.41, 1.0, false), None, "clock restarted");
    }

    #[test]
    fn readable_size_for_a_window_and_a_big_monitor() {
        // A 1200-px Discord window at 1 m: ~1° per 16 px → ~58°.
        let (w, capped) = readable_width(1200, 1.0, 1.0, PPR);
        assert!(!capped);
        let angle = angular_width(w, 1.0).to_degrees();
        assert!((50.0..65.0).contains(&angle), "{angle}°");
        // Content is 80% of the panel width → panel 1/0.8 wider.
        let (w2, _) = readable_width(1200, 0.8, 1.0, PPR);
        assert!((w2 - w / 0.8).abs() < 1e-4);
        // The tester's 2560-px monitor would need ~123°: capped at 90°.
        let (w3, capped) = readable_width(2560, 1.0, 1.6, PPR);
        assert!(capped);
        assert!((angular_width(w3, 1.6).to_degrees() - 90.0).abs() < 0.5);
        // Readable means ≤ READ_RATIO source px per headset px.
        let px_on_screen = angular_width(w, 1.0) * PPR;
        assert!((1200.0 / px_on_screen - READ_RATIO).abs() < 0.01);
    }

    /// Tester: the keyboard cursor sat off from where the controller
    /// pointed. The cursor is on the beam itself now, at the hit.
    #[test]
    fn cursor_sits_on_the_beam_tip_facing_you() {
        let (o, d, eye) = (Vec3A::new(0.1, 1.0, -0.2), Vec3A::new(0.0, -0.6, -0.8), Vec3A::new(0.0, 1.6, 0.0));
        let c = cursor_pose(o, d, 0.45, eye);
        let p = c.translation;
        // On the ray, just short of the hit.
        let along = (p - o).dot(d.normalize());
        assert!((along - (0.45 - CURSOR_LIFT_M)).abs() < 1e-5);
        assert!(((p - o) - d.normalize() * along).length() < 1e-5, "off the beam");
        // Faces the eye; upright.
        assert!((c.matrix3.z_axis - (eye - p).normalize()).length() < 1e-5);
        assert!(c.matrix3.x_axis.y.abs() < 1e-5);
        // Same hit through a simulated keyboard (45 cm, tilted 40°):
        // the cursor is where SimOverlay says the ray lands.
        let kb = SimOverlay { pose: Affine3A::from_translation(glam::Vec3::new(0.1, 0.64, -0.68)) * Affine3A::from_rotation_x(-40f32.to_radians()), width: 0.75, aspect: 0.39 };
        let (_, dist) = kb.intersect(o, d.normalize()).expect("ray hits the keyboard");
        let hit = o + d.normalize() * dist;
        assert!((cursor_pose(o, d, dist, eye).translation - hit).length() <= CURSOR_LIFT_M + 1e-5);
    }

    /// Angle (degrees) between two directions.
    fn deg(a: Vec3A, b: Vec3A) -> f32 {
        a.normalize().dot(b.normalize()).clamp(-1.0, 1.0).acos().to_degrees()
    }

    /// Aim straight ahead plus a 10 Hz, ±0.6° tremor (a shaky hand).
    fn tremor(t: f32) -> Vec3A {
        let a = 0.6f32.to_radians() * (std::f32::consts::TAU * 10.0 * t).sin();
        Vec3A::new(a.sin(), 0.0, -a.cos())
    }

    #[test]
    fn steady_pointer_off_is_the_raw_ray() {
        let mut f = RayStabilizer::default();
        for i in 0..50 {
            let d = tremor(i as f32 / 90.0);
            let (_, out) = f.step(Vec3A::ZERO, d, 0.0, 1.0 / 90.0);
            assert!(deg(out, d) < 1e-3);
        }
    }

    /// Tester: shaky hands. Strong steadying cuts a 10 Hz tremor to a
    /// fraction; the default still takes most of it out.
    #[test]
    fn steady_pointer_takes_out_tremor() {
        let wobble = |strength: f32| {
            let mut f = RayStabilizer::default();
            let mut worst = 0f32;
            for i in 0..(90 * 3) {
                let t = i as f32 / 90.0;
                let (_, out) = f.step(Vec3A::ZERO, tremor(t), strength, 1.0 / 90.0);
                if t > 1.0 {
                    worst = worst.max(deg(out, -Vec3A::Z));
                }
            }
            worst
        };
        let raw = 0.6;
        assert!(wobble(1.0) < raw * 0.15, "strong: {}°", wobble(1.0));
        assert!(wobble(0.5) < raw * 0.5, "default: {}°", wobble(0.5));
    }

    /// …without making deliberate moves feel laggy: a 60°/s sweep stays
    /// within a few degrees, and it settles on the target once you stop.
    #[test]
    fn steady_pointer_keeps_up_with_deliberate_moves() {
        let mut f = RayStabilizer::default();
        let aim = |deg: f32| Vec3A::new(deg.to_radians().sin(), 0.0, -deg.to_radians().cos());
        let mut out = -Vec3A::Z;
        for i in 0..90 {
            let target = aim(60.0 * i as f32 / 90.0);
            out = f.step(Vec3A::ZERO, target, 1.0, 1.0 / 90.0).1;
            if i > 30 {
                assert!(deg(out, target) < 4.0, "lag {}° at frame {i}", deg(out, target));
            }
        }
        for _ in 0..90 {
            out = f.step(Vec3A::ZERO, aim(60.0), 1.0, 1.0 / 90.0).1;
        }
        assert!(deg(out, aim(60.0)) < 0.3, "settled {}°", deg(out, aim(60.0)));
    }

    /// Tester: with the laser resting on a window, the PC mouse couldn't
    /// be moved — the laser kept pulling it back.
    #[test]
    fn the_real_mouse_wins_over_a_resting_laser() {
        let mut m = MouseYield::default();
        // Laser drives the mouse; its own moves don't count as yours.
        m.observe(Some((100, 100)), 0.0);
        assert!(m.may_hover(0.0));
        m.moved((120, 100));
        m.observe(Some((120, 100)), 0.016);
        assert!(m.may_hover(0.016), "our own move isn't the user's");
        // You move the PC mouse: the laser yields.
        m.observe(Some((400, 300)), 0.032);
        assert!(!m.may_hover(0.5));
        assert!(!m.may_hover(0.032 + MOUSE_YIELD_S - 0.01));
        // Still moving it: the yield extends.
        m.observe(Some((420, 310)), 1.5);
        assert!(!m.may_hover(1.5 + MOUSE_YIELD_S - 0.01));
        // Hands off the mouse long enough: the laser may hover again.
        assert!(m.may_hover(1.5 + MOUSE_YIELD_S));
        // Hidden cursor (unknown): no false alarm.
        m.observe(None, 5.0);
        assert!(m.may_hover(5.0));
    }

    /// Tester (busy PC): the mouse sometimes stopped following the laser
    /// for a couple of seconds. Windows applies SendInput a frame or two
    /// late, so the next look still saw the old spot, or an earlier target.
    #[test]
    fn a_late_cursor_is_not_mistaken_for_the_pc_mouse() {
        let mut m = MouseYield::default();
        m.observe(Some((100, 100)), 0.0);
        m.moved((140, 100));
        // Not applied yet: still at the old spot.
        assert_eq!(m.observe(Some((100, 100)), 0.011), None);
        m.moved((180, 100));
        // Windows catches up with the first move, then the second.
        assert_eq!(m.observe(Some((140, 100)), 0.022), None);
        assert_eq!(m.observe(Some((180, 100)), 0.033), None);
        assert!(m.may_hover(0.033));
        // Long after, a jump to an old target is you again.
        assert_eq!(m.observe(Some((140, 100)), 2.0), Some((140, 100)));
        assert!(!m.may_hover(2.0));
    }

    #[test]
    fn tremor_inside_the_deadband_does_not_move_the_mouse() {
        assert!(beyond_deadband(None, (10, 10)));
        assert!(!beyond_deadband(Some((10, 10)), (12, 8)), "a couple of px of shake");
        assert!(beyond_deadband(Some((10, 10)), (10, 10 + MOUSE_DEADBAND_PX)));
    }

    /// Full swap: our ray starts SteamVR's laser; SteamVR's events then
    /// drive the panels until it reports leaving.
    #[test]
    fn steamvr_laser_takes_over_and_hands_back() {
        let mut l = SteamLaser::default();
        assert!(!l.step(None, &[], 0.0).engaged);
        // Our ray reaches the keyboard (2): engage, flag on it.
        let f = l.step(Some(2), &[], 1.0);
        assert!(f.engaged);
        assert_eq!(f.flag_panel, Some(2));
        // SteamVR: enter, move, a click inside one frame.
        let f = l.step(Some(2), &[(2, 1, LaserEv::Enter), (2, 1, LaserEv::Move(500.0, 200.0))], 1.02);
        assert_eq!((f.panel, f.pos, f.down), (Some(2), Some((500.0, 200.0)), None));
        let f = l.step(None, &[(2, 1, LaserEv::Down(510.0, 205.0, 1)), (2, 1, LaserEv::Up)], 1.04);
        assert_eq!(f.down, Some(1), "a fast click still presses");
        assert_eq!(l.step(None, &[], 1.06).down, None, "...and releases next frame");
        // Right click held, then released.
        l.step(None, &[(2, 1, LaserEv::Down(10.0, 10.0, 2))], 1.1);
        assert_eq!(l.step(None, &[], 1.2).down, Some(2));
        assert_eq!(l.step(None, &[(2, 1, LaserEv::Up)], 1.3).down, None);
        // Laser crosses to the dashboard (1): leave + enter, either order.
        let f = l.step(None, &[(1, 1, LaserEv::Enter), (2, 1, LaserEv::Leave)], 1.4);
        assert_eq!(f.panel, Some(1));
        // Scroll deltas come through.
        assert_eq!(l.step(None, &[(1, 1, LaserEv::Scroll(0.0, -0.5))], 1.5).scroll, (0.0, -0.5));
        // Leaves every panel: grace, then handed back.
        let f = l.step(None, &[(1, 1, LaserEv::Leave)], 2.0);
        assert!(f.engaged && f.panel.is_none(), "grace");
        assert!(!l.step(None, &[], 2.0 + STEAM_GRACE_S + 0.01).engaged);
    }

    /// Tester: switching "Use SteamVR's laser" off while it was on a
    /// panel left our lasers broken until a restart.
    #[test]
    fn turning_steamvrs_laser_off_hands_back_at_once() {
        let mut l = SteamLaser::default();
        l.step(Some(2), &[], 1.0);
        let f = l.step(Some(2), &[(2, 1, LaserEv::Enter), (2, 1, LaserEv::Move(500.0, 200.0)), (2, 1, LaserEv::Down(500.0, 200.0, 1))], 1.02);
        assert!(f.engaged && f.down.is_some());
        let f = l.off();
        assert!(!f.engaged && f.flag_panel.is_none() && f.down.is_none());
        // No events arrive any more (mouse input is off on the panels):
        // still ours, long after.
        assert!(!l.step(None, &[], 30.0).engaged);
        // Turned on again: SteamVR's laser starts as usual.
        assert!(l.step(Some(1), &[], 31.0).engaged);
    }

    /// Tester: "glitching between our cursor & SteamVR's". Engaged,
    /// SteamVR takes the controllers, our ray goes blind (None) while
    /// SteamVR's laser is still on the keyboard: that must not end it.
    #[test]
    fn our_ray_going_blind_does_not_end_steamvrs_laser() {
        let mut l = SteamLaser::default();
        l.step(Some(2), &[], 0.0);
        l.step(None, &[(2, 1, LaserEv::Enter)], 0.05);
        for i in 1..200 {
            let f = l.step(None, &[], 0.05 + i as f64 * 0.016);
            assert!(f.engaged && f.panel == Some(2), "dropped at frame {i}");
        }
    }

    /// SteamVR said "left" while our ray still sees a panel (edges where
    /// the two rays disagree): don't bounce straight back in.
    #[test]
    fn no_bouncing_at_panel_edges() {
        let mut l = SteamLaser::default();
        l.step(Some(3), &[], 0.0);
        l.step(Some(3), &[(3, 1, LaserEv::Enter)], 0.1);
        l.step(Some(3), &[(3, 1, LaserEv::Leave)], 0.2);
        assert!(!l.step(Some(3), &[], 0.2 + STEAM_GRACE_S + 0.01).engaged);
        for i in 0..20 {
            assert!(!l.step(Some(3), &[], 1.0 + i as f64 * 0.1).engaged, "bounced back in");
        }
        // Our ray leaves, then comes back: a fresh start is fine.
        l.step(None, &[], 4.0);
        assert!(l.step(Some(3), &[], 4.1).engaged);
    }

    /// If SteamVR's laser never answers, our laser takes over.
    #[test]
    fn falls_back_to_our_laser_if_steamvr_is_silent() {
        let mut l = SteamLaser::default();
        assert!(l.step(Some(2), &[], 0.0).engaged);
        assert!(l.step(Some(2), &[], STEAM_FALLBACK_S - 0.01).engaged);
        assert!(!l.step(Some(2), &[], STEAM_FALLBACK_S + 0.01).engaged);
        assert!(!l.step(Some(2), &[], 3.0).engaged, "stays on ours while still pointing");
    }

    /// A compact-wrist-like panel: three rows with gaps between them.
    const WRIST_PT: (f32, f32) = (600.0, 520.0);
    fn wrist_rows() -> Vec<[f32; 4]> {
        vec![[4.0, 4.0, 592.0, 80.0], [40.0, 92.0, 520.0, 220.0], [60.0, 320.0, 480.0, 56.4]]
    }

    #[test]
    fn mask_comes_from_what_the_panel_drew() {
        let m = mask_rects(&wrist_rows(), WRIST_PT).unwrap();
        assert_eq!(m.len(), 3);
        assert_eq!(m[2], [60.0, 320.0, 480.0, 57.0], "rounded outward");
        // A card covering the whole panel: no mask needed.
        assert_eq!(mask_rects(&[[0.0, 0.0, 600.0, 520.0]], WRIST_PT), None);
        // Nothing drawn: no mask (never make a panel unclickable).
        assert_eq!(mask_rects(&[], WRIST_PT), None);
        // Slivers and duplicates dropped; off-panel parts clipped.
        let m = mask_rects(&[[0.0, 0.0, 2.0, 50.0], [10.0, 10.0, 50.0, 50.0], [10.0, 10.0, 50.0, 50.0], [580.0, 500.0, 100.0, 100.0]], WRIST_PT).unwrap();
        assert_eq!(m, vec![[10.0, 10.0, 50.0, 50.0], [580.0, 500.0, 20.0, 20.0]]);
        // Too many for SteamVR: one box around them all.
        let many: Vec<[f32; 4]> = (0..40).map(|i| [i as f32 * 10.0, 100.0, 8.0, 8.0]).collect();
        assert_eq!(mask_rects(&many, WRIST_PT).unwrap(), vec![[0.0, 100.0, 398.0, 8.0]]);
    }

    /// A stand-in for SteamVR's masked intersection with a given (hidden)
    /// y convention: the check must find it either way, and switch masks
    /// off if SteamVR ignores them.
    #[test]
    fn mask_convention_is_checked_against_steamvr() {
        let rects = mask_rects(&wrist_rows(), WRIST_PT).unwrap();
        let probe = mask_probe(&rects, WRIST_PT).expect("the wrist has an asymmetric gap");
        for real_top_down in [true, false] {
            let current = std::cell::Cell::new(true);
            let origin = calibrate_mask(
                |top| current.set(top),
                |p| {
                    // SteamVR hits where the mask (as it reads it) covers p.
                    let y = if current.get() == real_top_down { p.1 } else { WRIST_PT.1 - p.1 };
                    rects.iter().any(|r| in_rect(r, (p.0, y), 0.0))
                },
                probe,
            );
            assert_eq!(origin, if real_top_down { MaskOrigin::TopDown } else { MaskOrigin::BottomUp });
        }
        // SteamVR ignoring masks (everything hits): off, safely.
        assert_eq!(calibrate_mask(|_| {}, |_| true, probe), MaskOrigin::Off);
        // A symmetric layout gives no usable probe: wait for another panel.
        assert_eq!(mask_probe(&[[0.0, 100.0, 600.0, 320.0]], WRIST_PT), None);
    }

    #[test]
    fn frames_are_paced_to_the_headset() {
        let p = 1.0 / 90.0;
        // 3 ms of work: start at period - 6 ms after vsync.
        let start = p - 0.003 - PACE_MARGIN_S;
        let w = pace_sleep(0.001, p, 0.003);
        assert!((0.001 + w - start).abs() < 1e-9, "wake at the start phase");
        // Already past the start phase: wait for the next one.
        let w = pace_sleep(start + 0.001, p, 0.003);
        assert!((w - (p - 0.001)).abs() < 1e-9);
        // Over a run of frames the update rate matches the headset.
        let (mut t, mut frames) = (0.0f64, 0);
        while t < 1.0 {
            t += 0.003; // work
            t += pace_sleep(t % p, p, 0.003);
            frames += 1;
        }
        assert!((88..=91).contains(&frames), "{frames} updates in 1 s at 90 Hz");
        // Work longer than a frame: never a zero / negative sleep.
        assert!(pace_sleep(0.0, p, 0.02) > 0.0);
    }

    /// Tester (Index): "I need to press the trigger all the way". A
    /// press now lands at the click point; release needs letting go to
    /// about half of it, so it doesn't chatter.
    #[test]
    fn trigger_clicks_at_the_click_point() {
        use rsoverlay_ui::laser::{PRESS, RELEASE};
        let point = CLICK_POINT;
        assert!(trigger_value(0.69, false, point) < PRESS);
        assert!(trigger_value(0.71, false, point) >= PRESS, "presses at 70%");
        assert!(trigger_value(0.4, false, point) > RELEASE, "still held at 40%");
        assert!(trigger_value(0.3, false, point) < RELEASE, "released below ~33%");
        assert_eq!(trigger_value(0.1, true, point), 1.0, "the hardware click always clicks");
        // 100% = only the physical click (old behaviour).
        assert!(trigger_value(0.99, false, 1.0) < PRESS);
    }

    #[test]
    fn laser_passes_through_what_a_panel_did_not_draw() {
        // Keyboard card inset from its panel; the margin lets the laser
        // through to the window behind (the taskbar).
        let card = [[10.0, 10.0, 1004.0, 380.0]];
        assert!(hit_allowed(&card, (500.0, 200.0)));
        assert!(hit_allowed(&card, (8.0, 200.0)), "a little slack at the edge");
        assert!(!hit_allowed(&card, (500.0, 2.0)), "top margin: passes through");
        assert!(hit_allowed(&[], (0.0, 0.0)), "nothing recorded: whole panel");
    }

    #[test]
    fn laser_fades_pops_and_flashes() {
        let mut a = LaserAnim::default();
        let dt = 1.0 / 90.0;
        let first = a.step(true, false, dt);
        assert!(first.beam_alpha > 0.0 && first.beam_alpha < 0.3, "fades in, not a jump: {first:?}");
        assert!(first.cursor_scale < 0.8, "cursor pops from small");
        let mut l = first;
        for _ in 0..30 {
            l = a.step(true, false, dt);
        }
        assert!((l.beam_alpha - 0.6).abs() < 0.02 && (l.cursor_scale - 1.0).abs() < 0.02, "settled: {l:?}");
        // Click: brighter, thicker beam; squeezed cursor; then settles.
        let c = a.step(true, true, dt);
        assert!(c.beam_alpha > 0.9 && c.beam_thick > 1.3 && c.cursor_scale < 0.8, "{c:?}");
        for _ in 0..60 {
            l = a.step(true, true, dt);
        }
        assert!((l.beam_thick - 1.0).abs() < 0.02, "flash decays");
        // Leaving a panel fades out within ~0.3 s, then hides fully.
        for _ in 0..30 {
            l = a.step(false, false, dt);
        }
        assert_eq!(l.beam_alpha, 0.0);
        // Coming back pops again.
        assert!(a.step(true, false, dt).cursor_scale < 0.8);
    }

    /// The beam's far end (local x = +0.5 on its 1 m quad) is the cursor's
    /// centre, for any length, so one transform each keeps them together.
    #[test]
    fn beam_tip_is_the_cursor_for_any_length() {
        let (o, d, eye) = (Vec3A::new(0.2, 1.1, -0.3), Vec3A::new(0.1, 0.4, -0.9), Vec3A::new(0.0, 1.6, 0.0));
        for len in [0.05, 0.3, 0.9, 2.5] {
            let beam = beam_transform(o, d, len, eye, 0.007, 0.125);
            let tip = beam.transform_point3a(Vec3A::new(0.5, 0.0, 0.0));
            let start = beam.transform_point3a(Vec3A::new(-0.5, 0.0, 0.0));
            assert!((start - o).length() < 1e-5, "starts at the controller");
            let cursor = cursor_transform(o, d, len, eye, 0.013);
            assert!((tip - cursor.translation).length() <= CURSOR_LIFT_M + 1e-5, "len {len}: tip {tip:?} vs cursor {:?}", cursor.translation);
            // Thickness: the 1 m quad's natural height scaled to 7 mm.
            let h = (beam.transform_vector3a(Vec3A::new(0.0, 0.125, 0.0))).length();
            assert!((h - 0.007).abs() < 1e-5);
            // Cursor 13 mm across, facing the eye.
            assert!((cursor.transform_vector3a(Vec3A::X).length() - 0.013).abs() < 1e-6);
        }
    }

    #[test]
    fn pinned_cursor_lands_on_the_hit() {
        // A 1.4 x 0.875 m monitor panel; hit near its bottom-left (taskbar).
        let m = cursor_on_panel([0.1, 0.05], 1.4, 0.875, 0.013);
        assert!((m.translation - Vec3A::new(-0.56, 0.39375, CURSOR_LIFT_M)).length() < 1e-5);
        assert!((m.transform_vector3a(Vec3A::X).length() - 0.013).abs() < 1e-6, "13 mm across");
        // Through SimOverlay: the same uv maps back to the same point.
        let panel = SimOverlay { pose: Affine3A::from_translation(glam::Vec3::new(0.0, 1.5, -1.0)), width: 1.4, aspect: 0.875 / 1.4 };
        let o = Vec3A::new(-0.3, 1.2, 0.0);
        let target = panel.pose.transform_point3a(Vec3A::new(-0.56, -0.39375, 0.0));
        let (uv, _) = panel.intersect(o, (target - o).normalize()).expect("hits");
        let flip = Affine3A::from_scale(glam::Vec3::new(1.0, -1.0, 1.0));
        let pinned = panel.pose * flip * cursor_on_panel(uv, 1.4, 0.875, 0.013);
        assert!((pinned.translation - target).length() < CURSOR_LIFT_M + 1e-4);
    }

    #[test]
    fn cursor_as_child_of_the_beam_stays_on_its_tip() {
        let (o, d, eye) = (Vec3A::new(0.2, 1.1, -0.3), Vec3A::new(0.1, 0.4, -0.9), Vec3A::new(0.0, 1.6, 0.0));
        for len in [0.1, 0.5, 1.7] {
            let beam = beam_transform(o, d, len, eye, 0.007, 0.125);
            let cursor = cursor_transform(o, d, len, eye, 0.013);
            let child = cursor_in_beam_frame(beam, cursor);
            // Composed back (what SteamVR does for overlay-relative): the
            // same place, and that place is the beam's tip.
            let back = beam * child;
            assert!((back.translation - cursor.translation).length() < 1e-5);
            let tip = beam.transform_point3a(Vec3A::new(0.5, 0.0, 0.0));
            assert!((back.translation - tip).length() <= CURSOR_LIFT_M + 1e-5, "len {len}");
            // In the beam's frame the ring sits at its tip end (x ~ +0.5).
            // (2 mm short of it, toward you: CURSOR_LIFT_M / len of the beam.)
            assert!((child.translation.x - 0.5).abs() <= CURSOR_LIFT_M / len + 1e-4, "len {len}: {:?}", child.translation);
        }
    }

    #[test]
    fn steamvr_square_uv_is_rescaled_to_the_panel() {
        // Logged pairs (SteamVR v, our own quad v) on the 1024x400 pt keyboard.
        let kb = (1024.0, 400.0);
        let v = |sv: f32| fix_square_uv([0.5, sv], kb).map(|u| u[1]);
        assert!((v(0.447).unwrap() - 0.363).abs() < 0.003);
        assert!((v(0.508).unwrap() - 0.520).abs() < 0.003);
        // Hits SteamVR reports off the drawn panel are dropped.
        assert_eq!(v(0.942), None);
        assert_eq!(v(0.020), None);
        // u untouched; a square panel unchanged.
        assert_eq!(fix_square_uv([0.3, 0.9], (500.0, 500.0)), Some([0.3, 0.9]));
    }
}

#[cfg(test)]
mod manifest_tests {
    use super::*;

    #[test]
    fn standby_is_only_when_nobody_wears_it() {
        assert!(is_standby(3) && is_standby(4));
        for l in [-1, 0, 1, 2] {
            assert!(!is_standby(l), "{l}");
        }
    }

    #[test]
    fn steam_links_processes_are_recognised() {
        assert!(is_stream_process("vrlink"));
        assert!(is_stream_process("vrlinkrunthread"));
        assert!(!is_stream_process("vrserver"));
        assert!(!is_stream_process("rsoverlay"));
    }

    #[test]
    fn manifest_binary_key_matches_the_platform() {
        assert_eq!(binary_path_key(true, false), "binary_path_windows");
        assert_eq!(binary_path_key(true, true), "binary_path_windows");
        assert_eq!(binary_path_key(false, false), "binary_path_linux");
        assert_eq!(binary_path_key(false, true), "binary_path_linux_arm");
    }
}

#[cfg(test)]
mod glide_tests {
    use super::*;

    #[test]
    fn glide_runs_from_start_to_end_and_finishes() {
        let from = Affine3A::from_translation(glam::Vec3::new(0.0, 1.0, -0.5));
        let to = Affine3A::from_rotation_translation(Quat::from_rotation_y(1.0), glam::Vec3::new(1.0, 0.8, -0.4));
        let g = Glide { from, to, w0: 0.75, w1: 1.5, t0: 10.0 };
        let (p, w, done) = g.at(10.0);
        assert!(!done && (w - 0.75).abs() < 1e-6 && (p.translation - from.translation).length() < 1e-5);
        let (p, w, done) = g.at(10.0 + GLIDE_S / 2.0);
        assert!(!done && (w - 1.125).abs() < 1e-4, "smoothstep midpoint is halfway: {w}");
        assert!((p.translation - Vec3A::new(0.5, 0.9, -0.45)).length() < 1e-4);
        let (p, w, done) = g.at(10.0 + GLIDE_S + 1.0);
        assert!(done && (w - 1.5).abs() < 1e-6 && (p.translation - to.translation).length() < 1e-5);
        // Before it starts it holds the start.
        assert!((g.at(5.0).1 - 0.75).abs() < 1e-6);
    }
}

#[cfg(test)]
mod crop_tests {
    use super::*;

    #[test]
    fn a_wide_crop_makes_a_panel_of_its_own_shape_plus_the_toolbar() {
        let (w, full_h, ppp, bar) = (1920u32, 1200u32, 1.5f32, 58.0f32);
        for aspect in [4.0f32, 6.0, 10.0] {
            let h = crop_panel_tex_h(aspect, w, full_h, ppp, bar);
            // Content box = everything above the toolbar strip.
            let content_h = h as f32 - bar * ppp;
            assert!((w as f32 / content_h - aspect).abs() / aspect < 0.01, "{aspect}: {h}");
            assert!(h < full_h / 2, "{aspect}: panel is flat");
        }
        // A 10:1 strip is a usable panel, not a sliver: toolbar + strip.
        assert!(crop_panel_tex_h(10.0, w, full_h, ppp, bar) > (bar * ppp) as u32 + 100);
    }

    #[test]
    fn panel_shape_limits_and_the_ordinary_panel() {
        let (w, full_h, ppp, bar) = (1920u32, 1200u32, 1.5f32, 58.0f32);
        // Wider than the limit: stops at the limit.
        assert_eq!(crop_panel_tex_h(40.0, w, full_h, ppp, bar), crop_panel_tex_h(CROP_MAX_ASPECT, w, full_h, ppp, bar));
        // Squarer than the ordinary content box (1280 x 742): the ordinary panel.
        for aspect in [1.7f32, 1.0, 0.4, f32::NAN] {
            assert_eq!(crop_panel_tex_h(aspect, w, full_h, ppp, bar), full_h, "{aspect}");
        }
        // Panel stays in proportion with the accessibility text scale.
        let big = crop_panel_tex_h(5.0, w, full_h, ppp * 1.5, bar);
        assert!((big as f32 - (w as f32 / 5.0 + bar * ppp * 1.5)).abs() < 1.0);
    }

    /// Metres one source pixel spans across a panel `width_m` wide that
    /// fits a `px` capture into `content` points.
    fn metres_per_px(width_m: f32, content: (f32, f32), px: (f32, f32)) -> f32 {
        let (drawn_w, _) = rsoverlay_ui::window_panel::fit(px.0 / px.1, content.0, content.1);
        width_m * drawn_w / content.0 / px.0
    }

    #[test]
    fn a_crop_keeps_the_size_of_what_it_shows() {
        let content = (1280.0, 742.0);
        let whole = (1920.0, 1080.0);
        // A wide strip (the waveforms), a tall one, and a tiny one.
        for part in [(1920.0, 270.0), (480.0, 1080.0), (192.0, 108.0), (1920.0, 1080.0)] {
            let w = crop_resized_width(0.9, content, whole, part);
            let (before, after) = (metres_per_px(0.9, content, whole), metres_per_px(w, content, part));
            assert!((before - after).abs() / before < 1e-4, "{part:?}: {before} vs {after}");
        }
    }

    #[test]
    fn entering_and_leaving_crop_mode_round_trips_the_width() {
        let content = (1280.0, 742.0);
        let (whole, part) = ((2560.0, 1440.0), (1100.0, 300.0));
        let in_edit = crop_resized_width(1.4, content, part, whole);
        let back = crop_resized_width(in_edit, content, whole, part);
        assert!((back - 1.4).abs() < 1e-4, "{back}");
        assert_eq!(crop_resized_width(0.9, content, whole, whole), 0.9);
    }

    #[test]
    fn the_dj_desk_faces_you_tilted_and_the_second_window_sits_to_the_right() {
        let eye = Vec3A::new(0.5, 1.6, -0.3);
        let (main, side) = dj_poses(eye, Vec3A::new(0.0, 0.0, -1.0));
        // Ahead, below the eyes, at the reading distance.
        let p = main.translation;
        assert!((p.x - 0.5).abs() < 1e-5 && (p.y - (1.6 + DJ_DROP_M)).abs() < 1e-5 && (p.z - (-0.3 - DJ_DISTANCE_M)).abs() < 1e-5, "{p:?}");
        // Its face points back at you and up: tilted, not upright, not flat.
        let n = main.matrix3.z_axis;
        assert!(n.z > 0.5 && n.y > 0.3, "{n:?}");
        assert!((n.y - DJ_TILT_DEG.to_radians().sin()).abs() < 1e-5);
        // Right-handed and orthonormal (no mirrored panel).
        let (x, y, z) = (main.matrix3.x_axis, main.matrix3.y_axis, main.matrix3.z_axis);
        assert!((x.cross(y) - z).length() < 1e-5 && x.dot(y).abs() < 1e-5 && (y.length() - 1.0).abs() < 1e-5);
        // The second window: to the right, same height and distance.
        assert!(side.translation.x > p.x + 0.8, "{:?}", side.translation);
        assert!((side.translation.y - p.y).abs() < 1e-5);
        let d = |a: Vec3A| ((a.x - eye.x).powi(2) + (a.z - eye.z).powi(2)).sqrt();
        assert!((d(side.translation) - DJ_DISTANCE_M).abs() < 1e-4);
        // It also looks back at you.
        assert!(side.matrix3.z_axis.dot(Vec3A::new(eye.x - side.translation.x, 0.0, eye.z - side.translation.z).normalize()) > 0.8);
    }

    #[test]
    fn the_dj_desk_follows_where_you_look() {
        // Facing +X: the desk is ahead of you there, not at -Z.
        let (main, _) = dj_poses(Vec3A::new(0.0, 1.6, 0.0), Vec3A::new(1.0, 0.0, 0.0));
        assert!((main.translation.x - DJ_DISTANCE_M).abs() < 1e-5 && main.translation.z.abs() < 1e-5);
    }
}

#[cfg(test)]
mod layout_recenter_tests {
    use super::*;

    fn close(a: Vec3A, b: Vec3A) -> bool {
        (a - b).length() < 1e-3
    }

    /// Three panels in an arc around the origin, facing it, at eye level.
    fn arc() -> Vec<Affine3A> {
        let eye = Vec3A::new(0.0, 1.6, 0.0);
        [-0.6f32, 0.0, 0.6]
            .iter()
            .map(|a| face(Vec3A::new(1.2 * a.sin(), 1.5, -1.2 * a.cos()), eye))
            .collect()
    }

    #[test]
    fn the_layout_comes_along_unchanged() {
        let before = arc();
        // You walked to (2, 3) and turned to face +X.
        let hmd = Affine3A::from_rotation_translation(Quat::from_rotation_y(-90f32.to_radians()), glam::Vec3::new(2.0, 1.6, 3.0));
        let view = view_frame(&hmd);
        let d = layout_recenter(&before, &view, 0.95, 1.6, None);
        let after: Vec<Affine3A> = before.iter().map(|p| d * *p).collect();
        // Each panel is where it was relative to you.
        let old_view = view_frame(&Affine3A::from_translation(glam::Vec3::new(0.0, 1.6, 0.0)));
        for (b, a) in before.iter().zip(&after) {
            let rel_b = old_view.inverse() * *b;
            let rel_a = view.inverse() * *a;
            assert!(close(rel_b.translation, rel_a.translation), "{rel_b:?} vs {rel_a:?}");
            assert!(close(rel_b.matrix3.z_axis, rel_a.matrix3.z_axis));
        }
        // And to each other.
        assert!(((after[0].translation - after[2].translation).length() - (before[0].translation - before[2].translation).length()).abs() < 1e-4);
    }

    #[test]
    fn a_lone_panel_lands_ahead_facing_you() {
        let p = face(Vec3A::new(5.0, 1.4, 5.0), Vec3A::new(5.0, 1.4, 7.0));
        let view = view_frame(&Affine3A::from_translation(glam::Vec3::new(0.0, 1.6, 0.0)));
        let q = layout_recenter(&[p], &view, 0.95, 1.6, None) * p;
        assert!(close(q.translation, Vec3A::new(0.0, 1.4, -0.95)), "{:?}", q.translation);
        assert!(close(q.matrix3.z_axis, Vec3A::Z));
    }

    #[test]
    fn standing_up_lifts_the_layout() {
        let before = arc();
        let view = view_frame(&Affine3A::from_translation(glam::Vec3::new(0.0, 1.6, 0.0)));
        let q = layout_recenter(&before, &view, 0.95, 1.1, None) * before[1];
        assert!(close(q.translation, before[1].translation + Vec3A::new(0.0, 0.5, 0.0)));
    }

    #[test]
    fn the_main_monitor_ends_up_straight_ahead() {
        // Main monitor ahead, the second one to its right.
        let eye = Vec3A::new(0.0, 1.6, 0.0);
        let main = face(Vec3A::new(0.0, 1.5, -1.2), eye);
        let second = face(Vec3A::new(1.0, 1.5, -0.8), eye);
        // You turned round to face +Z.
        let hmd = Affine3A::from_rotation_translation(Quat::from_rotation_y(180f32.to_radians()), glam::Vec3::new(0.0, 1.6, 0.0));
        let view = view_frame(&hmd);
        let d = layout_recenter(&[second, main], &view, 0.95, 1.6, Some(1));
        let (m, s2) = ((view.inverse() * (d * main)).translation, (view.inverse() * (d * second)).translation);
        assert!(m.x.abs() < 1e-3 && m.z < -1.0, "main ahead: {m:?}");
        assert!(s2.x > 0.5, "second still on the right: {s2:?}");
    }

    #[test]
    fn lying_down_the_layout_goes_up_where_you_look() {
        let eye = Vec3A::new(0.0, 1.6, 0.0);
        let main = face(Vec3A::new(0.0, 1.5, -1.2), eye);
        let second = face(Vec3A::new(1.0, 1.5, -0.8), eye);
        // On your back on a bed, eyes 0.6 m up, looking at the ceiling.
        let hmd = Affine3A::from_rotation_translation(Quat::from_rotation_x(90f32.to_radians()), glam::Vec3::new(0.0, 0.6, 0.0));
        let view = view_frame(&hmd);
        let d = layout_recenter(&[second, main], &view, 0.95, 1.6, Some(1));
        let m = d * main;
        assert!(m.translation.y > 1.5, "above you: {:?}", m.translation);
        assert!(m.matrix3.z_axis.y < -0.9, "facing down at you: {:?}", m.matrix3.z_axis);
        // Seen from your eyes, still as it was.
        let rel = (view.inverse() * m).translation;
        assert!(close(rel, Vec3A::new(0.0, -0.1, -1.2)), "{rel:?}");
    }
}
