//! Keeping overlays still while RSPlayspace pauses its playspace offset.
//!
//! On headsets whose SteamVR refuses room saves (Steam Frame), RSPlayspace
//! shows its offset as a preview and drops it while SteamVR's dashboard is
//! open. The standing universe then moves by the offset at once, and every
//! overlay placed with an absolute transform jumps with it. RSPlayspace
//! publishes the correction `D` (live standing <- standing with offset) in
//! IVRSettings, section `rsvr_apps` (also on other headsets while its
//! lying-down tilt is on); while it is active this module keeps
//! RSOverlay working in the *virtual* room (the one with the offset):
//!
//! ```text
//! in  (poses from SteamVR):      p_V = D⁻¹ · p_E
//! out (absolute transforms):     p_E = D  · p_V
//! ```
//!
//! `D` is a translation, a yaw about +Y and (lying down) a tilt about a
//! level axis. The in/out choke points are
//! all in this crate: `System::tracking`, `Input::poll`,
//! `Overlay::point_pose`, `System::space_to_standing` (in) and
//! `Overlay::set_transform_absolute`, `Overlay::intersect` (out). Every
//! absolute transform sent is remembered (as the virtual pose) so it can
//! be sent again when `D` changes.

use crate::sys::{self, HmdMatrix34_t};
use std::collections::BTreeMap;
use std::sync::Mutex;

pub const SECTION: &str = "rsvr_apps";
pub const KEY_ACTIVE: &str = "roomPauseActive";
pub const KEY_X: &str = "roomPauseX";
pub const KEY_Y: &str = "roomPauseY";
pub const KEY_Z: &str = "roomPauseZ";
pub const KEY_YAW: &str = "roomPauseYaw";
/// Only from RSPlayspace beta.11 on; missing = level.
pub const KEY_TILT_X: &str = "roomPauseTiltX";
pub const KEY_TILT_Z: &str = "roomPauseTiltZ";
pub const KEY_BEAT: &str = "roomPauseBeat";

/// A heartbeat that hasn't changed for this long means RSPlayspace died.
const STALE_S: f64 = 3.0;
/// While active, the numbers and the heartbeat are read this often (the
/// offset can't change while it's paused, so the numbers rarely do).
const ACTIVE_READ_S: f64 = 0.25;

/// `D = T(x, y, z) · Ry(yaw) · tilt`, metres and radians, in the live
/// standing frame.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct Correction {
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub yaw: f32,
    /// A turn about a level axis: (x, z) of axis · radians.
    pub tilt: [f32; 2],
}

impl Correction {
    fn rot(&self) -> [[f32; 3]; 3] {
        let (s, c) = self.yaw.sin_cos();
        let yaw = [[c, 0.0, s], [0.0, 1.0, 0.0], [-s, 0.0, c]];
        let a = self.tilt[0].hypot(self.tilt[1]);
        if a < 1e-6 {
            return yaw;
        }
        // Rodrigues, axis (x, 0, z).
        let (x, z) = (self.tilt[0] / a, self.tilt[1] / a);
        let (s, c) = a.sin_cos();
        let k = 1.0 - c;
        let tilt = [[c + x * x * k, -z * s, x * z * k], [z * s, c, -x * s], [x * z * k, x * s, c + z * z * k]];
        std::array::from_fn(|i| std::array::from_fn(|j| (0..3).map(|n| yaw[i][n] * tilt[n][j]).sum()))
    }

    fn t(&self) -> [f32; 3] {
        [self.x, self.y, self.z]
    }

    /// `D · p`.
    pub fn point_to_live(&self, p: [f32; 3]) -> [f32; 3] {
        let r = mul(&self.rot(), p);
        let t = self.t();
        [r[0] + t[0], r[1] + t[1], r[2] + t[2]]
    }

    /// `D⁻¹ · p`.
    pub fn point_to_virtual(&self, p: [f32; 3]) -> [f32; 3] {
        let t = self.t();
        mul_t(&self.rot(), [p[0] - t[0], p[1] - t[1], p[2] - t[2]])
    }

    /// Rotate a direction by `D`.
    pub fn dir_to_live(&self, d: [f32; 3]) -> [f32; 3] {
        mul(&self.rot(), d)
    }

    /// `D · M`.
    pub fn to_live(&self, m: &HmdMatrix34_t) -> HmdMatrix34_t {
        let r = self.rot();
        let mut out = [[0.0f32; 4]; 3];
        for col in 0..3 {
            let v = mul(&r, [m.m[0][col], m.m[1][col], m.m[2][col]]);
            for row in 0..3 {
                out[row][col] = v[row];
            }
        }
        let t = self.point_to_live([m.m[0][3], m.m[1][3], m.m[2][3]]);
        for row in 0..3 {
            out[row][3] = t[row];
        }
        HmdMatrix34_t { m: out }
    }

    /// `D⁻¹ · M`.
    pub fn to_virtual(&self, m: &HmdMatrix34_t) -> HmdMatrix34_t {
        let r = self.rot();
        let mut out = [[0.0f32; 4]; 3];
        for col in 0..3 {
            let v = mul_t(&r, [m.m[0][col], m.m[1][col], m.m[2][col]]);
            for row in 0..3 {
                out[row][col] = v[row];
            }
        }
        let t = self.point_to_virtual([m.m[0][3], m.m[1][3], m.m[2][3]]);
        for row in 0..3 {
            out[row][3] = t[row];
        }
        HmdMatrix34_t { m: out }
    }
}

fn mul(r: &[[f32; 3]; 3], v: [f32; 3]) -> [f32; 3] {
    std::array::from_fn(|i| r[i][0] * v[0] + r[i][1] * v[1] + r[i][2] * v[2])
}

/// `Rᵀ · v`.
fn mul_t(r: &[[f32; 3]; 3], v: [f32; 3]) -> [f32; 3] {
    std::array::from_fn(|i| r[0][i] * v[0] + r[1][i] * v[1] + r[2][i] * v[2])
}

struct State {
    corr: Option<Correction>,
    /// Absolute transforms we sent, as virtual poses, by overlay handle.
    placed: BTreeMap<u64, HmdMatrix34_t>,
}

static STATE: Mutex<State> = Mutex::new(State { corr: None, placed: BTreeMap::new() });

fn state() -> std::sync::MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// The correction in force, if RSPlayspace has the offset paused.
pub fn current() -> Option<Correction> {
    state().corr
}

/// Set the correction; `true` when it changed.
pub fn set(c: Option<Correction>) -> bool {
    let mut s = state();
    let changed = s.corr != c;
    s.corr = c;
    changed
}

/// Pose from SteamVR (live standing) -> the virtual room.
pub fn pose_in(m: HmdMatrix34_t) -> HmdMatrix34_t {
    match current() {
        Some(d) => d.to_virtual(&m),
        None => m,
    }
}

/// Pose in the virtual room -> what SteamVR needs (live standing).
pub fn pose_out(m: &HmdMatrix34_t) -> HmdMatrix34_t {
    match current() {
        Some(d) => d.to_live(m),
        None => *m,
    }
}

/// Remember an absolute placement (virtual pose) and give back what to
/// send to SteamVR for it.
pub fn place(handle: u64, virt: &HmdMatrix34_t) -> HmdMatrix34_t {
    let mut s = state();
    s.placed.insert(handle, *virt);
    match s.corr {
        Some(d) => d.to_live(virt),
        None => *virt,
    }
}

/// The overlay is no longer placed absolutely (device-relative now, or
/// destroyed).
pub fn forget(handle: u64) {
    state().placed.remove(&handle);
}

/// Every absolute placement with the transform to send for it now.
pub fn placements() -> Vec<(u64, HmdMatrix34_t)> {
    let s = state();
    s.placed.iter().map(|(h, m)| (*h, s.corr.map_or(*m, |d| d.to_live(m)))).collect()
}

/// What the settings said at one look.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Reading {
    pub active: bool,
    pub corr: Correction,
    pub beat: f32,
}

/// Decides whether a reading counts: the heartbeat must keep changing.
#[derive(Debug, Default)]
pub struct Watcher {
    last_beat: Option<f32>,
    fresh_at: Option<f64>,
    seen_inactive: bool,
}

impl Watcher {
    /// The correction to use at `now` (seconds, any steady clock).
    pub fn judge(&mut self, r: Option<Reading>, now: f64) -> Option<Correction> {
        let Some(r) = r.filter(|r| r.active) else {
            self.fresh_at = None;
            self.seen_inactive = true;
            return None;
        };
        if self.last_beat != Some(r.beat) {
            // A first look at an already-active section proves nothing
            // (it may be left over from a crash): wait for a change.
            if self.last_beat.is_some() || self.seen_inactive {
                self.fresh_at = Some(now);
            }
            self.last_beat = Some(r.beat);
        }
        self.fresh_at.filter(|t| now - t <= STALE_S).map(|_| r.corr)
    }
}

/// Reads the settings and applies the result.
pub struct Reader<'a> {
    pub(crate) table: *const sys::IVRSettingsFnTable,
    pub(crate) _parent: std::marker::PhantomData<&'a crate::OpenVr>,
    start: std::time::Instant,
    watcher: Watcher,
    last: Option<Reading>,
    read_at: f64,
}

impl<'a> Reader<'a> {
    pub(crate) fn new(table: *const sys::IVRSettingsFnTable) -> Self {
        Reader {
            table,
            _parent: std::marker::PhantomData,
            start: std::time::Instant::now(),
            watcher: Watcher::default(),
            last: None,
            read_at: f64::NEG_INFINITY,
        }
    }

    fn get_bool(&self, key: &str) -> bool {
        let (Ok(s), Ok(k)) = (std::ffi::CString::new(SECTION), std::ffi::CString::new(key)) else { return false };
        let mut err = sys::EVRSettingsError_None;
        // SAFETY: slot 5 of the runtime's table (pinned in sys.rs).
        let v = unsafe { ((*self.table).GetBool)(s.as_ptr(), k.as_ptr(), &mut err) };
        v && err == sys::EVRSettingsError_None
    }

    fn get_f32(&self, key: &str) -> Option<f32> {
        let (s, k) = (std::ffi::CString::new(SECTION).ok()?, std::ffi::CString::new(key).ok()?);
        let mut err = sys::EVRSettingsError_None;
        // SAFETY: slot 7 of the runtime's table (pinned in sys.rs).
        let v = unsafe { ((*self.table).GetFloat)(s.as_ptr(), k.as_ptr(), &mut err) };
        (err == sys::EVRSettingsError_None && v.is_finite()).then_some(v)
    }

    fn read_all(&self) -> Option<Reading> {
        Some(Reading {
            active: true,
            corr: Correction {
                x: self.get_f32(KEY_X)?,
                y: self.get_f32(KEY_Y)?,
                z: self.get_f32(KEY_Z)?,
                yaw: self.get_f32(KEY_YAW)?,
                tilt: [self.get_f32(KEY_TILT_X).unwrap_or(0.0), self.get_f32(KEY_TILT_Z).unwrap_or(0.0)],
            },
            beat: self.get_f32(KEY_BEAT)?,
        })
    }

    /// Look at the settings (one `GetBool` per call while inactive; a few
    /// more four times a second while active), apply the correction, and
    /// re-send every absolute placement when it changed. `true` = changed.
    pub fn poll(&mut self, overlay: &crate::Overlay<'_>) -> bool {
        let now = self.start.elapsed().as_secs_f64();
        if !self.get_bool(KEY_ACTIVE) {
            self.last = None;
            self.read_at = f64::NEG_INFINITY;
        } else if self.last.is_none() || now - self.read_at >= ACTIVE_READ_S {
            self.read_at = now;
            self.last = self.read_all();
        }
        let want = self.watcher.judge(self.last, now);
        let changed = set(want);
        if changed {
            tracing::info!("RSPlayspace room pause: {want:?}");
            overlay.resend_absolute();
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id() -> HmdMatrix34_t {
        HmdMatrix34_t { m: [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0]] }
    }

    fn yaw(a: f32, t: [f32; 3]) -> HmdMatrix34_t {
        let (s, c) = a.sin_cos();
        HmdMatrix34_t { m: [[c, 0.0, s, t[0]], [0.0, 1.0, 0.0, t[1]], [-s, 0.0, c, t[2]]] }
    }

    fn close(a: &HmdMatrix34_t, b: &HmdMatrix34_t) -> bool {
        a.m.iter().flatten().zip(b.m.iter().flatten()).all(|(x, y)| (x - y).abs() < 1e-5)
    }

    /// Same vector as RSPlayspace's `pause::tests::shared_test_vector`.
    #[test]
    fn matches_rsplayspace_math() {
        let d = Correction { x: -1.0, y: -0.3, z: -0.6, yaw: 0.5, tilt: [0.0; 2] };
        let p = d.point_to_live([1.0, 2.0, 3.0]);
        let (s, c) = 0.5f32.sin_cos();
        let want = [c + 3.0 * s - 1.0, 2.0 - 0.3, -s + 3.0 * c - 0.6];
        for i in 0..3 {
            assert!((p[i] - want[i]).abs() < 1e-5, "{p:?} vs {want:?}");
        }
    }

    /// Same vector as RSPlayspace's `shared_tilted_test_vector`.
    #[test]
    fn matches_rsplayspace_math_lying_down() {
        let d = Correction { x: -1.0, y: -0.3, z: -0.6, yaw: 0.5, tilt: [std::f32::consts::FRAC_PI_2, 0.0] };
        let p = d.point_to_live([1.0, 2.0, 3.0]);
        let (s, c) = 0.5f32.sin_cos();
        let want = [c + 2.0 * s - 1.0, -3.0 - 0.3, -s + 2.0 * c - 0.6];
        for i in 0..3 {
            assert!((p[i] - want[i]).abs() < 1e-5, "{p:?} vs {want:?}");
        }
    }

    #[test]
    fn out_of_in_is_the_identity() {
        let d = Correction { x: 0.7, y: 0.1, z: -0.4, yaw: -1.1, tilt: [1.3, -0.5] };
        let m = yaw(0.8, [1.0, 1.5, -2.0]);
        assert!(close(&d.to_live(&d.to_virtual(&m)), &m));
        assert!(close(&d.to_virtual(&d.to_live(&m)), &m));
        let p = [0.3, 1.2, -0.9];
        let q = d.point_to_virtual(d.point_to_live(p));
        assert!((0..3).all(|i| (p[i] - q[i]).abs() < 1e-5));
        assert!(close(&Correction::default().to_live(&m), &m));
        assert!(close(&Correction::default().to_virtual(&id()), &id()));
    }

    #[test]
    fn a_compensated_window_keeps_its_raw_position_when_d_toggles() {
        // The universe moves by D when the preview drops: a pose that is
        // `p_V` in the virtual room is `D · p_V` in the live one, which is
        // the same raw spot. Placing `D · p_V` therefore keeps the window
        // at the spot it had before the toggle.
        let d = Correction { x: -1.0, y: -0.3, z: -0.6, yaw: 0.5, tilt: [0.0; 2] };
        let window_v = yaw(0.2, [0.4, 1.4, -1.5]);
        let raw_before = window_v; // virtual room = what SteamVR showed (raw = Zv · p_V)
        // After the toggle SteamVR's live room is `Zl`, with Zv = Zl · D.
        // raw of what we send: Zl · (D · p_V) = Zv · p_V = raw_before.
        let sent = d.to_live(&window_v);
        let back = d.to_virtual(&sent);
        assert!(close(&back, &raw_before));
        // And placements remember the virtual pose across a change of D.
        set(None);
        forget(7_000_001);
        let first = place(7_000_001, &window_v);
        assert!(close(&first, &window_v));
        assert!(set(Some(d)));
        let again: Vec<_> = placements().into_iter().filter(|(h, _)| *h == 7_000_001).collect();
        assert!(close(&again[0].1, &d.to_live(&window_v)));
        set(None);
        forget(7_000_001);
    }

    fn reading(beat: f32) -> Option<Reading> {
        Some(Reading { active: true, corr: Correction { x: 1.0, ..Default::default() }, beat })
    }

    #[test]
    fn the_heartbeat_has_to_keep_changing() {
        let mut w = Watcher::default();
        // Already active at the first look (maybe a crash's leftover): ignored.
        assert_eq!(w.judge(reading(5.0), 0.0), None);
        assert_eq!(w.judge(reading(5.0), 1.0), None);
        // A beat arrives: honoured, until it stops for 3 s.
        assert!(w.judge(reading(5.5), 2.0).is_some());
        assert!(w.judge(reading(5.5), 4.5).is_some());
        assert_eq!(w.judge(reading(5.5), 5.1), None);
        // Inactive, then a fresh pause: honoured at once.
        assert_eq!(w.judge(None, 6.0), None);
        assert!(w.judge(reading(9.0), 7.0).is_some());
    }
}
