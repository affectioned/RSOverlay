//! Headset brightness and warmth for everything in the headset, games
//! included (tester: "the display dimming Advanced Settings lets me do").
//!
//! SteamVR's colour gain (`steamvr/hmdDisplayColorGainR/G/B`) scales the
//! pixels as the compositor draws them. It's a software dim like a dark
//! filter: the panel's own backlight is untouched, so it stacks with the
//! headset's own low brightness (tester: dims further at night that way).
//!
//! We only touch the gains while dimming or warming. The first change
//! remembers the gains in effect (in config.toml) and turning it off puts
//! exactly those back (no entry at all when they were SteamVR's default),
//! so a colour correction set elsewhere survives and is scaled, not
//! replaced. The settings store sits behind [`Store`] so this is tested
//! without SteamVR.

use serde::{Deserialize, Serialize};

pub const SECTION: &str = "steamvr";
pub const KEYS: [&str; 3] = ["hmdDisplayColorGainR", "hmdDisplayColorGainG", "hmdDisplayColorGainB"];

/// The darkest the dim filter goes. Very low on purpose: it's stacked on
/// a headset already at its lowest brightness for sleeping (tester), and
/// Advanced Settings' filter goes about this dark too.
pub const MIN_BRIGHTNESS: f32 = 0.01;

/// SteamVR's float settings, as far as we need them.
pub trait Store {
    /// The value in effect (unset reads as 1.0); `None` if SteamVR can't say.
    fn get(&self, key: &str) -> Option<f32>;
    fn set(&self, key: &str, v: f32) -> bool;
    fn remove(&self, key: &str) -> bool;
}

/// What we know about one gain we changed, in thousandths (exact compares).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Remembered {
    /// The gain in effect before our first change.
    pub original: Option<i32>,
    /// The gain we last wrote.
    pub ours: Option<i32>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HeadsetCfg {
    /// Whole-headset brightness, 1 = as SteamVR has it.
    pub brightness: f32,
    /// Night light also warms the whole headset (games too), not just
    /// RSOverlay's windows.
    pub warm_everything: bool,
    /// Tables last (TOML).
    pub gain_r: Remembered,
    pub gain_g: Remembered,
    pub gain_b: Remembered,
}

impl Default for HeadsetCfg {
    fn default() -> Self {
        HeadsetCfg { brightness: 1.0, warm_everything: false, gain_r: Remembered::default(), gain_g: Remembered::default(), gain_b: Remembered::default() }
    }
}

impl HeadsetCfg {
    /// Brightness, clamped (a hand-edited file can't black out the headset).
    pub fn brightness(&self) -> f32 {
        if self.brightness.is_finite() { self.brightness.clamp(MIN_BRIGHTNESS, 1.0) } else { 1.0 }
    }

    /// Per-channel multiplier given the night light's current tint
    /// (`None`: not active); `None` when nothing changes.
    pub fn factors(&self, warm: Option<[f32; 3]>) -> Option<[f32; 3]> {
        let b = self.brightness();
        let w = if self.warm_everything { warm.unwrap_or([1.0; 3]) } else { [1.0; 3] };
        let f = w.map(|c| (c.clamp(0.0, 1.0) * b).max(0.0));
        f.iter().any(|c| (c - 1.0).abs() > 0.0005).then_some(f)
    }
}

fn milli(v: f32) -> i32 {
    (v * 1000.0).round() as i32
}

/// What switching off would give back, `now` being the gain in effect.
/// A value that is neither ours nor the remembered one was changed in
/// SteamVR since: that is now the user's. SteamVR's default (1.0) after a
/// reset keeps the original.
fn original_of(now: i32, mem: &Remembered) -> i32 {
    match (mem.original, mem.ours) {
        (Some(o), Some(ours)) if now == ours || now == o || now == 1000 => o,
        _ => now,
    }
}

/// Bring the gains to `cfg` with the night light's tint `warm`. Cheap to
/// call repeatedly: it writes only when something differs.
pub fn apply(store: &dyn Store, cfg: &mut HeadsetCfg, warm: Option<[f32; 3]>) {
    let factors = cfg.factors(warm);
    let mems = [&mut cfg.gain_r, &mut cfg.gain_g, &mut cfg.gain_b];
    for (i, mem) in mems.into_iter().enumerate() {
        let key = KEYS[i];
        let Some(now) = store.get(key).map(milli) else { continue };
        match factors {
            Some(f) => {
                let original = original_of(now, mem);
                let want = (original as f32 * f[i]).round() as i32;
                if now != want && !store.set(key, want as f32 / 1000.0) {
                    continue;
                }
                *mem = Remembered { original: Some(original), ours: Some(want) };
            }
            None => {
                if let (Some(orig), Some(ours)) = (mem.original, mem.ours) {
                    // Changed in SteamVR since we wrote it: it's theirs now.
                    if now == ours && now != orig {
                        let gone = orig == 1000 && store.remove(key) && store.get(key).map(milli) == Some(1000);
                        if !gone {
                            store.set(key, orig as f32 / 1000.0);
                        }
                    }
                }
                *mem = Remembered::default();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::HashMap;

    #[derive(Default)]
    struct Fake {
        user: RefCell<HashMap<&'static str, f32>>,
        writes: RefCell<u32>,
    }

    impl Fake {
        fn entry(&self, i: usize) -> Option<f32> {
            self.user.borrow().get(KEYS[i]).copied()
        }
        fn gains(&self) -> [i32; 3] {
            [0, 1, 2].map(|i| milli(self.get(KEYS[i]).unwrap()))
        }
    }

    impl Store for Fake {
        fn get(&self, k: &str) -> Option<f32> {
            Some(self.user.borrow().iter().find(|(n, _)| **n == k).map_or(1.0, |(_, v)| *v))
        }
        fn set(&self, k: &str, v: f32) -> bool {
            *self.writes.borrow_mut() += 1;
            let k = KEYS.into_iter().find(|n| *n == k).unwrap();
            self.user.borrow_mut().insert(k, v);
            true
        }
        fn remove(&self, k: &str) -> bool {
            *self.writes.borrow_mut() += 1;
            self.user.borrow_mut().retain(|n, _| *n != k);
            true
        }
    }

    #[test]
    fn untouched_by_default() {
        let f = Fake::default();
        let mut c = HeadsetCfg::default();
        apply(&f, &mut c, Some([1.0, 0.8, 0.5]));
        assert_eq!(*f.writes.borrow(), 0, "warmth stays on RSOverlay's windows unless asked");
        assert_eq!(c, HeadsetCfg::default());
    }

    #[test]
    fn dimming_and_back_leaves_no_entries() {
        let f = Fake::default();
        let mut c = HeadsetCfg { brightness: 0.4, ..Default::default() };
        apply(&f, &mut c, None);
        assert_eq!(f.gains(), [400; 3]);
        let n = *f.writes.borrow();
        apply(&f, &mut c, None);
        assert_eq!(*f.writes.borrow(), n, "nothing rewritten while it stays");
        c.brightness = 0.7;
        apply(&f, &mut c, None);
        assert_eq!(f.gains(), [700; 3], "from the original, not compounded");
        c.brightness = 1.0;
        apply(&f, &mut c, None);
        assert_eq!(f.entry(0), None, "SteamVR's default, no entry left");
        assert_eq!(c, HeadsetCfg::default());
    }

    #[test]
    fn night_light_warms_everything_only_when_asked_and_active() {
        let f = Fake::default();
        let mut c = HeadsetCfg { warm_everything: true, ..Default::default() };
        apply(&f, &mut c, Some([1.0, 0.8, 0.5]));
        assert_eq!(f.gains(), [1000, 800, 500]);
        // Schedule ends.
        apply(&f, &mut c, None);
        assert_eq!(f.gains(), [1000; 3]);
        assert_eq!(f.entry(2), None);
    }

    #[test]
    fn the_users_own_gains_are_scaled_and_come_back() {
        let f = Fake::default();
        f.user.borrow_mut().insert(KEYS[2], 0.9);
        let mut c = HeadsetCfg { brightness: 0.5, ..Default::default() };
        apply(&f, &mut c, None);
        assert_eq!(f.gains(), [500, 500, 450]);
        // Saved and reloaded.
        let mut c: HeadsetCfg = toml::from_str(&toml::to_string_pretty(&c).unwrap()).unwrap();
        c.brightness = 1.0;
        apply(&f, &mut c, None);
        assert_eq!(f.entry(2), Some(0.9));
        assert_eq!(f.entry(0), None);
    }

    #[test]
    fn a_change_made_in_steamvr_meanwhile_is_kept() {
        let f = Fake::default();
        let mut c = HeadsetCfg { brightness: 0.5, ..Default::default() };
        apply(&f, &mut c, None);
        f.user.borrow_mut().insert(KEYS[0], 0.8);
        c.brightness = 1.0;
        apply(&f, &mut c, None);
        assert_eq!(f.entry(0), Some(0.8));
    }

    #[test]
    fn a_hand_edited_file_cant_black_out_the_headset() {
        let c = HeadsetCfg { brightness: 0.0, ..Default::default() };
        assert_eq!(c.factors(None), Some([MIN_BRIGHTNESS; 3]));
        let c = HeadsetCfg { brightness: f32::NAN, ..Default::default() };
        assert_eq!(c.factors(None), None);
    }
}
