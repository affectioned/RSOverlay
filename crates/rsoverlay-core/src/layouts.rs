//! VR layouts: save slots for the whole floating arrangement — every
//! window / widget overlay (source, pose, size, dock) plus the keyboard —
//! like XSOverlay's layouts. A favourite slot loads at startup.
//!
//! Stored in `%APPDATA%\RSOverlay\layouts.toml`, separate from
//! config.toml so a reset of settings never wipes saved layouts.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const SLOTS: usize = 8;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LayoutPanel {
    /// "window" | "monitor" | "widgets"
    pub kind: String,
    /// Window title at save time (matched on load: exact, then prefix).
    pub title: String,
    pub monitor: u32,
    /// Widget slugs for a tab group (`system`, `volume`, …).
    pub widgets: Vec<String>,
    /// "world" | "head" | "left" | "right"
    pub attach: String,
    /// Row-major 3×4 pose: world pose (attach = world) or device-local.
    pub pose: [[f32; 4]; 3],
    pub width: f32,
    /// Edge-docked group id (panels sharing one move together). Only
    /// meaningful within one layout; absent = not docked.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group: Option<u32>,
    /// Window content opacity. `None` (and layouts saved before this
    /// existed) = fully opaque — deliberately not a 0.0 default.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub opacity: Option<f32>,
    /// Stays visible while the dashboard is closed (XSO layout mode).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub pinned: bool,
    /// Full frame rate even when not looked at (Window menu).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub smooth: bool,
    /// Snap off: never edge-docks to other windows (toolbar Snap pill).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub no_snap: bool,
    /// Overlay curvature (0 = flat), e.g. the Big screen.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub curvature: Option<f32>,
    /// Where the real window sat on the desktop (windows only): loading
    /// the layout puts it back there at that size.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub desktop: Option<DesktopPlace>,
    /// Cropped to part of the window: `[u0, v0, u1, v1]`, normalised
    /// across the whole capture. Absent = the whole window.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub crop: Option<[f32; 4]>,
}

/// A real window's spot on the desktop: its restored (not maximised)
/// rect in Windows' workspace coordinates, and whether it was maximised.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopPlace {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub maximized: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Layout {
    pub name: String,
    pub saved_unix: u64,
    pub panels: Vec<LayoutPanel>,
    /// Keyboard world pose + width, if it was open.
    pub keyboard: Option<KeyboardPose>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct KeyboardPose {
    pub pose: [[f32; 4]; 3],
    pub width: f32,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Layouts {
    /// Keyed by slot number ("0".."7"): TOML has no null, so empty
    /// slots are simply absent.
    pub slots: std::collections::BTreeMap<String, Layout>,
    /// Slot loaded automatically when VR starts.
    pub favorite: Option<usize>,
    /// The arrangement open when VR last closed (autosaved), reopened at
    /// startup when no favourite is set and session restore is on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_session: Option<Layout>,
}

impl Layout {
    /// Same panels and keyboard, ignoring when it was saved.
    pub fn same_arrangement(&self, other: &Layout) -> bool {
        self.panels == other.panels && self.keyboard == other.keyboard
    }
}

impl Layouts {
    pub fn path() -> PathBuf {
        crate::Config::default_path().with_file_name("layouts.toml")
    }

    pub fn load(path: &Path) -> Self {
        let mut l: Self = std::fs::read_to_string(path)
            .ok()
            .and_then(|t| toml::from_str(&t).ok())
            .unwrap_or_default();
        l.slots.retain(|k, _| k.parse::<usize>().is_ok_and(|i| i < SLOTS));
        l
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).context("creating layouts dir")?;
        }
        let text = toml::to_string_pretty(self).context("serialize layouts")?;
        let tmp = path.with_extension("toml.tmp");
        std::fs::write(&tmp, text).context("write layouts")?;
        std::fs::rename(&tmp, path).context("commit layouts")?;
        Ok(())
    }

    pub fn slot(&self, i: usize) -> Option<&Layout> {
        self.slots.get(&i.to_string())
    }

    pub fn set(&mut self, i: usize, layout: Option<Layout>) {
        match layout {
            Some(l) => {
                self.slots.insert(i.to_string(), l);
            }
            None => {
                self.slots.remove(&i.to_string());
                if self.favorite == Some(i) {
                    self.favorite = None;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_with_empty_slots_and_favorite() {
        let mut l = Layouts { favorite: Some(2), ..Default::default() };
        l.set(2, Some(Layout {
            name: "Gaming".into(),
            saved_unix: 1,
            panels: vec![LayoutPanel {
                kind: "widgets".into(),
                widgets: vec!["system".into(), "volume".into()],
                attach: "left".into(),
                pose: [[1.0, 0.0, 0.0, 0.1], [0.0, 1.0, 0.0, 0.2], [0.0, 0.0, 1.0, 0.3]],
                width: 0.34,
                group: Some(3),
                pinned: true,
                ..Default::default()
            }, LayoutPanel {
                kind: "window".into(),
                title: "Notes".into(),
                width: 0.6,
                desktop: Some(DesktopPlace { x: -1900, y: 40, w: 1280, h: 720, maximized: true }),
                crop: Some([0.1, 0.55, 0.9, 0.95]),
                ..Default::default()
            }],
            keyboard: Some(KeyboardPose { pose: [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 1.0], [0.0, 0.0, 1.0, -0.5]], width: 0.75 }),
        }));
        let dir = std::env::temp_dir().join(format!("rso-layouts-{}", std::process::id()));
        let p = dir.join("layouts.toml");
        l.save(&p).unwrap();
        let back = Layouts::load(&p);
        assert_eq!(back, l);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn panels_saved_before_opacity_existed_load_fully_opaque() {
        let old = "[slots.0]
name = \"x\"

[[slots.0.panels]]
kind = \"window\"
title = \"Game\"
width = 0.9
";
        let l: Layouts = toml::from_str(old).unwrap();
        let p = &l.slot(0).unwrap().panels[0];
        assert_eq!(p.opacity, None);
        assert_eq!(p.group, None);
        assert_eq!(p.desktop, None);
        assert_eq!(p.crop, None);
    }

    #[test]
    fn crop_survives_a_layout_round_trip_and_stays_out_of_uncropped_panels() {
        let panel = |crop| LayoutPanel { kind: "window".into(), title: "rekordbox".into(), width: 1.5, crop, ..Default::default() };
        let layout = Layout { name: "DJ".into(), panels: vec![panel(Some([0.0, 0.4, 1.0, 0.8])), panel(None)], ..Default::default() };
        let text = toml::to_string_pretty(&Layouts { slots: [("0".to_string(), layout.clone())].into(), ..Default::default() }).unwrap();
        assert_eq!(text.matches("crop").count(), 1, "{text}");
        let back: Layouts = toml::from_str(&text).unwrap();
        assert_eq!(back.slot(0), Some(&layout));
        // The same panel list is the same arrangement only with the same crop.
        let mut other = layout.clone();
        other.panels[0].crop = Some([0.0, 0.4, 1.0, 0.9]);
        assert!(!layout.same_arrangement(&other));
    }

    #[test]
    fn missing_file_gives_empty_slots_and_clear_drops_favorite() {
        let mut l = Layouts::load(Path::new("Z:/definitely/not/here.toml"));
        assert!((0..SLOTS).all(|i| l.slot(i).is_none()));
        l.set(1, Some(Layout::default()));
        l.favorite = Some(1);
        l.set(1, None);
        assert_eq!(l.favorite, None);
    }
}
