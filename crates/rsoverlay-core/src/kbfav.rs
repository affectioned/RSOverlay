//! Keyboard favourites: saved keyboard set-ups (where it floats, how
//! big, which layout and look) to switch between from the keyboard's own
//! bar. Up to [`MAX_FAVOURITES`], stored in `config.toml`.
//!
//! The pose is a world pose, like a layout slot's keyboard (M53): a
//! favourite that sits on your desk stays on your desk.

use serde::{Deserialize, Serialize};

pub const MAX_FAVOURITES: usize = 5;
/// Longest name kept (renames are cut to this).
pub const MAX_NAME: usize = 24;
/// Keyboard width limits, metres.
pub const MIN_WIDTH_M: f32 = 0.2;
pub const MAX_WIDTH_M: f32 = 3.0;
pub const MIN_OPACITY: f32 = 0.2;

/// The keyboard's size mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum KbSize {
    #[default]
    Compact,
    Full,
    Minimal,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct KbFavourite {
    pub name: String,
    /// World pose, row-major 3x4.
    pub pose: [[f32; 4]; 3],
    /// Panel width, metres.
    pub width: f32,
    pub size: KbSize,
    /// Keyboard opacity (0.2-1.0).
    pub opacity: f32,
    /// Pinned: can't be grabbed.
    pub pinned: bool,
    pub auto_repeat: bool,
    /// VRChat chatbox mode.
    pub vrchat: bool,
}

impl Default for KbFavourite {
    fn default() -> Self {
        Self {
            name: String::new(),
            pose: [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 1.0], [0.0, 0.0, 1.0, -0.5]],
            width: 0.75,
            size: KbSize::Compact,
            opacity: 1.0,
            pinned: false,
            auto_repeat: false,
            vrchat: false,
        }
    }
}

impl KbFavourite {
    /// "Compact · 75 cm · 100%" for lists.
    pub fn summary(&self) -> String {
        let size = match self.size {
            KbSize::Compact => "Compact",
            KbSize::Full => "Full",
            KbSize::Minimal => "Minimal",
        };
        format!("{size} · {:.0} cm · {:.0}%", self.width * 100.0, self.opacity * 100.0)
    }

    fn sane(&self) -> bool {
        self.pose.iter().flatten().all(|v| v.is_finite())
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct KbFavourites {
    pub list: Vec<KbFavourite>,
}

impl KbFavourites {
    /// Clean up what was read from disk (hand-edited, or from another
    /// build): at most [`MAX_FAVOURITES`], finite poses, widths and
    /// opacity in range, names trimmed, unique and never empty.
    pub fn sanitized(mut self) -> Self {
        self.list.retain(KbFavourite::sane);
        self.list.truncate(MAX_FAVOURITES);
        for i in 0..self.list.len() {
            let f = &mut self.list[i];
            f.width = if f.width.is_finite() { f.width.clamp(MIN_WIDTH_M, MAX_WIDTH_M) } else { 0.75 };
            f.opacity = if f.opacity.is_finite() { f.opacity.clamp(MIN_OPACITY, 1.0) } else { 1.0 };
            let name = clean_name(&f.name);
            let taken: Vec<&str> = self.list[..i].iter().map(|o| o.name.as_str()).collect();
            let name = if name.is_empty() || taken.contains(&name.as_str()) { auto_name(&taken) } else { name };
            self.list[i].name = name;
        }
        self
    }

    pub fn is_full(&self) -> bool {
        self.list.len() >= MAX_FAVOURITES
    }

    /// Save `fav` under the next free "Favourite N" name. `None` when full.
    pub fn add(&mut self, mut fav: KbFavourite) -> Option<usize> {
        if self.is_full() {
            return None;
        }
        let taken: Vec<&str> = self.list.iter().map(|f| f.name.as_str()).collect();
        fav.name = auto_name(&taken);
        self.list.push(fav);
        Some(self.list.len() - 1)
    }

    pub fn remove(&mut self, i: usize) {
        if i < self.list.len() {
            self.list.remove(i);
        }
    }

    /// Rename (trimmed, cut to [`MAX_NAME`]); an empty or taken name is refused.
    pub fn rename(&mut self, i: usize, name: &str) -> bool {
        let name = clean_name(name);
        if name.is_empty() || i >= self.list.len() || self.list.iter().enumerate().any(|(j, f)| j != i && f.name == name) {
            return false;
        }
        self.list[i].name = name;
        true
    }

    /// The favourite after `current` (wrapping); the first when none is current.
    pub fn next_after(&self, current: Option<usize>) -> Option<usize> {
        if self.list.is_empty() {
            None
        } else {
            Some(current.map_or(0, |c| (c + 1) % self.list.len()))
        }
    }
}

fn clean_name(s: &str) -> String {
    s.trim().chars().take(MAX_NAME).collect::<String>().trim().to_string()
}

/// The lowest free "Favourite N".
fn auto_name(taken: &[&str]) -> String {
    (1..).map(|n| format!("Favourite {n}")).find(|n| !taken.contains(&n.as_str())).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fav(width: f32) -> KbFavourite {
        KbFavourite { width, ..Default::default() }
    }

    #[test]
    fn save_names_deletes_and_caps() {
        let mut f = KbFavourites::default();
        assert_eq!(f.add(fav(0.7)), Some(0));
        assert_eq!(f.add(fav(0.8)), Some(1));
        assert_eq!(f.list[1].name, "Favourite 2");
        f.remove(0);
        // The freed name is reused, the survivor keeps its own.
        assert_eq!(f.add(fav(0.9)), Some(1));
        assert_eq!(f.list.iter().map(|x| x.name.as_str()).collect::<Vec<_>>(), ["Favourite 2", "Favourite 1"]);
        for _ in 0..10 {
            f.add(fav(1.0));
        }
        assert_eq!(f.list.len(), MAX_FAVOURITES);
        assert!(f.is_full());
        assert_eq!(f.add(fav(1.0)), None);
        f.remove(99);
        assert_eq!(f.list.len(), MAX_FAVOURITES);
    }

    #[test]
    fn renaming_keeps_names_unique_and_short() {
        let mut f = KbFavourites::default();
        f.add(fav(0.7));
        f.add(fav(0.8));
        assert!(f.rename(0, "  Desk  "));
        assert_eq!(f.list[0].name, "Desk");
        assert!(!f.rename(1, "Desk"), "taken");
        assert!(!f.rename(1, "   "), "empty");
        assert!(!f.rename(7, "x"), "no such favourite");
        assert!(f.rename(1, &"x".repeat(60)));
        assert_eq!(f.list[1].name.chars().count(), MAX_NAME);
        assert!(f.rename(0, "Desk"), "its own name is fine");
    }

    #[test]
    fn quick_switch_cycles() {
        let mut f = KbFavourites::default();
        assert_eq!(f.next_after(None), None);
        f.add(fav(0.7));
        f.add(fav(0.8));
        assert_eq!(f.next_after(None), Some(0));
        assert_eq!(f.next_after(Some(0)), Some(1));
        assert_eq!(f.next_after(Some(1)), Some(0));
    }

    #[test]
    fn roundtrips_through_toml_and_old_configs_have_none() {
        let mut f = KbFavourites::default();
        f.add(KbFavourite { size: KbSize::Minimal, opacity: 0.6, pinned: true, vrchat: true, ..fav(1.2) });
        f.add(fav(0.5));
        let text = toml::to_string_pretty(&f).unwrap();
        assert!(text.contains("size = \"minimal\""), "{text}");
        let back: KbFavourites = toml::from_str(&text).unwrap();
        assert_eq!(back, f);
        // Missing keys fall back to defaults (a favourite from an older build).
        let old: KbFavourites = toml::from_str("[[list]]\nname = \"Old\"\nwidth = 0.9\n").unwrap();
        assert_eq!(old.list[0].size, KbSize::Compact);
        assert_eq!(old.list[0].opacity, 1.0);
        assert_eq!(toml::from_str::<KbFavourites>("").unwrap(), KbFavourites::default());
    }

    #[test]
    fn sanitizing_repairs_a_hand_edited_file() {
        let bad = KbFavourite { name: "  ".into(), width: f32::INFINITY, opacity: 0.0, ..Default::default() };
        let nan = KbFavourite { pose: [[f32::NAN; 4]; 3], ..Default::default() };
        let dupe = KbFavourite { name: "A".into(), ..Default::default() };
        let list = vec![bad, nan, dupe.clone(), dupe, fav(0.5), fav(0.5), fav(0.5), fav(0.5)];
        let s = KbFavourites { list }.sanitized();
        assert_eq!(s.list.len(), MAX_FAVOURITES);
        assert_eq!(s.list[0].width, 0.75);
        assert_eq!(s.list[0].opacity, MIN_OPACITY);
        let names: Vec<&str> = s.list.iter().map(|f| f.name.as_str()).collect();
        let mut uniq = names.clone();
        uniq.sort();
        uniq.dedup();
        assert_eq!(uniq.len(), names.len(), "{names:?}");
        assert!(names.iter().all(|n| !n.is_empty()));
    }

    #[test]
    fn summary_reads_well() {
        let f = KbFavourite { size: KbSize::Full, width: 0.75, opacity: 0.8, ..Default::default() };
        assert_eq!(f.summary(), "Full · 75 cm · 80%");
    }
}
