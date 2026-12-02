//! Crop a window panel to a region of its capture.
//!
//! The region is kept in normalised source coordinates (`0..1` across
//! the whole captured window or monitor, v down), so it follows the
//! window when it is resized. The panel draws only that part of the
//! capture, sized so the part keeps its proportions, and every laser
//! position on the cropped panel maps back through [`CropRect::to_source`]
//! to the right spot on the real window.

/// Smallest crop side, as a share of the source (5%): a drag that
/// collapses to a line or a dot still leaves something to aim at.
pub const MIN_SIDE: f32 = 0.05;

#[derive(Copy, Clone, Debug, PartialEq)]
pub struct CropRect {
    pub u0: f32,
    pub v0: f32,
    pub u1: f32,
    pub v1: f32,
}

impl Default for CropRect {
    fn default() -> Self {
        Self::FULL
    }
}

impl CropRect {
    pub const FULL: CropRect = CropRect { u0: 0.0, v0: 0.0, u1: 1.0, v1: 1.0 };

    /// From saved `[u0, v0, u1, v1]`; anything unusable (NaN, inverted,
    /// outside the window) becomes a valid rectangle or the full window.
    pub fn from_array(a: [f32; 4]) -> Self {
        Self { u0: a[0], v0: a[1], u1: a[2], v1: a[3] }.sanitized()
    }

    pub fn to_array(self) -> [f32; 4] {
        [self.u0, self.v0, self.u1, self.v1]
    }

    /// Nothing is cropped away (within a hair of the whole window).
    pub fn is_full(&self) -> bool {
        const E: f32 = 1e-4;
        self.u0 <= E && self.v0 <= E && self.u1 >= 1.0 - E && self.v1 >= 1.0 - E
    }

    pub fn width(&self) -> f32 {
        self.u1 - self.u0
    }

    pub fn height(&self) -> f32 {
        self.v1 - self.v0
    }

    /// Ordered, inside `0..1` and at least [`MIN_SIDE`] on both axes.
    /// Non-finite values give the full window.
    pub fn sanitized(self) -> Self {
        let a = self.to_array();
        if a.iter().any(|v| !v.is_finite()) {
            return Self::FULL;
        }
        let axis = |p: f32, q: f32| {
            let (lo, hi) = (p.min(q).clamp(0.0, 1.0), p.max(q).clamp(0.0, 1.0));
            if hi - lo >= MIN_SIDE {
                (lo, hi)
            } else {
                // Grow around the middle, then slide back inside.
                let lo = ((lo + hi) / 2.0 - MIN_SIDE / 2.0).clamp(0.0, 1.0 - MIN_SIDE);
                (lo, lo + MIN_SIDE)
            }
        };
        let (u0, u1) = axis(a[0], a[2]);
        let (v0, v1) = axis(a[1], a[3]);
        Self { u0, v0, u1, v1 }
    }

    /// The rectangle dragged from `a` to `b` (normalised source points,
    /// either corner first, may lie outside the window).
    pub fn from_drag(a: (f32, f32), b: (f32, f32)) -> Self {
        Self { u0: a.0, v0: a.1, u1: b.0, v1: b.1 }.sanitized()
    }

    /// The crop's own `(u, v)` (`0..1` across the cropped panel) as a
    /// point of the whole source, clamped to the crop.
    pub fn to_source(&self, local: (f32, f32)) -> (f32, f32) {
        let (u, v) = (local.0.clamp(0.0, 1.0), local.1.clamp(0.0, 1.0));
        (self.u0 + u * self.width(), self.v0 + v * self.height())
    }

    /// A source point as the crop's own `(u, v)`; `None` outside the crop.
    pub fn from_source(&self, p: (f32, f32)) -> Option<(f32, f32)> {
        let (u, v) = ((p.0 - self.u0) / self.width(), (p.1 - self.v0) / self.height());
        ((0.0..=1.0).contains(&u) && (0.0..=1.0).contains(&v)).then_some((u, v))
    }

    /// Source pixel under the crop's own `(u, v)`, for a source of
    /// `w` x `h` pixels (never past the last pixel).
    pub fn to_source_px(&self, local: (f32, f32), w: u32, h: u32) -> (i32, i32) {
        let (u, v) = self.to_source(local);
        let px = |t: f32, n: u32| ((t * n as f32) as i32).clamp(0, n.max(1) as i32 - 1);
        (px(u, w), px(v, h))
    }

    /// Size of the cropped part in source pixels (at least 1 x 1).
    pub fn size_px(&self, w: u32, h: u32) -> (u32, u32) {
        let s = |side: f32, n: u32| ((side * n as f32).round() as u32).clamp(1, n.max(1));
        (s(self.width(), w), s(self.height(), h))
    }

    /// Width over height of the cropped part, in pixels.
    pub fn aspect_px(&self, w: u32, h: u32) -> f32 {
        let (cw, ch) = self.size_px(w, h);
        cw as f32 / ch as f32
    }

    /// The sub-rectangle of a texture region `[min, max]` (its uv span)
    /// that holds the cropped part: `(u0, v0, u1, v1)`.
    pub fn in_uv(&self, min: (f32, f32), max: (f32, f32)) -> (f32, f32, f32, f32) {
        let at = |t: f32, lo: f32, hi: f32| lo + t * (hi - lo);
        (at(self.u0, min.0, max.0), at(self.v0, min.1, max.1), at(self.u1, min.0, max.0), at(self.v1, min.1, max.1))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-5
    }

    #[test]
    fn full_is_the_default_and_maps_to_itself() {
        let c = CropRect::default();
        assert!(c.is_full());
        assert_eq!(c.to_source((0.25, 0.75)), (0.25, 0.75));
        assert_eq!(c.to_source_px((0.5, 0.5), 1920, 1080), (960, 540));
    }

    #[test]
    fn local_to_source_and_back() {
        let c = CropRect { u0: 0.25, v0: 0.5, u1: 0.75, v1: 1.0 };
        let (u, v) = c.to_source((0.5, 0.5));
        assert!(close(u, 0.5) && close(v, 0.75));
        assert_eq!(c.to_source((0.0, 0.0)), (0.25, 0.5));
        let (u, v) = c.to_source((1.0, 1.0));
        assert!(close(u, 0.75) && close(v, 1.0));
        let back = c.from_source((0.5, 0.75)).unwrap();
        assert!(close(back.0, 0.5) && close(back.1, 0.5));
        assert_eq!(c.from_source((0.1, 0.75)), None);
        assert_eq!(c.from_source((0.5, 0.2)), None);
    }

    #[test]
    fn click_on_the_cropped_panel_lands_on_the_real_window_pixel() {
        // The right half of a 2000 x 1000 window: the panel's centre is
        // the middle of that half, its corners the half's corners.
        let c = CropRect { u0: 0.5, v0: 0.0, u1: 1.0, v1: 1.0 };
        assert_eq!(c.to_source_px((0.5, 0.5), 2000, 1000), (1500, 500));
        assert_eq!(c.to_source_px((0.0, 0.0), 2000, 1000), (1000, 0));
        // The far corner stays on the last pixel, not one past it.
        assert_eq!(c.to_source_px((1.0, 1.0), 2000, 1000), (1999, 999));
        // A laser beyond the panel's edge sticks to the crop.
        assert_eq!(c.to_source_px((-3.0, 9.0), 2000, 1000), (1000, 999));
    }

    #[test]
    fn size_and_aspect_follow_the_crop() {
        let c = CropRect { u0: 0.0, v0: 0.5, u1: 1.0, v1: 0.75 };
        assert_eq!(c.size_px(1920, 1080), (1920, 270));
        assert!(close(c.aspect_px(1920, 1080), 1920.0 / 270.0));
        // Cropping never stretches: the aspect is the pixel ratio of the part.
        let half = CropRect { u0: 0.0, v0: 0.0, u1: 0.5, v1: 1.0 };
        assert!(close(half.aspect_px(1920, 1080), 960.0 / 1080.0));
        assert_eq!(CropRect::FULL.size_px(0, 0), (1, 1));
    }

    #[test]
    fn uv_window_inside_an_oversized_texture() {
        // Window capture fills the top-left 60% x 80% of the shared texture.
        let c = CropRect { u0: 0.5, v0: 0.25, u1: 1.0, v1: 0.75 };
        let (u0, v0, u1, v1) = c.in_uv((0.0, 0.0), (0.6, 0.8));
        assert!(close(u0, 0.3) && close(v0, 0.2) && close(u1, 0.6) && close(v1, 0.6));
    }

    #[test]
    fn drag_orders_clamps_and_keeps_a_minimum() {
        // Any corner first.
        let a = CropRect::from_drag((0.8, 0.9), (0.2, 0.1));
        assert_eq!(a, CropRect { u0: 0.2, v0: 0.1, u1: 0.8, v1: 0.9 });
        // Dragged past the window edge: clamped.
        let b = CropRect::from_drag((-0.5, 0.2), (1.7, 3.0));
        assert_eq!(b, CropRect { u0: 0.0, v0: 0.2, u1: 1.0, v1: 1.0 });
        // A click without a drag grows to the minimum around the point.
        let c = CropRect::from_drag((0.5, 0.5), (0.5, 0.5));
        assert!(close(c.width(), MIN_SIDE) && close(c.height(), MIN_SIDE));
        assert!(close(c.u0, 0.5 - MIN_SIDE / 2.0));
        // ...and slides back inside at an edge.
        let d = CropRect::from_drag((1.0, 0.0), (1.0, 0.01));
        assert!(close(d.u1, 1.0) && close(d.u0, 1.0 - MIN_SIDE) && close(d.v0, 0.0) && close(d.v1, MIN_SIDE));
    }

    #[test]
    fn unusable_saved_values_become_valid() {
        assert_eq!(CropRect::from_array([f32::NAN, 0.0, 1.0, 1.0]), CropRect::FULL);
        assert_eq!(CropRect::from_array([0.9, 0.9, 0.1, 0.1]), CropRect { u0: 0.1, v0: 0.1, u1: 0.9, v1: 0.9 });
        let c = CropRect::from_array([0.3, 0.3, 0.3, 0.3]);
        assert!(c.width() >= MIN_SIDE - 1e-6 && c.height() >= MIN_SIDE - 1e-6);
        assert_eq!(CropRect::from_array(CropRect { u0: 0.1, v0: 0.2, u1: 0.6, v1: 0.9 }.to_array()), CropRect { u0: 0.1, v0: 0.2, u1: 0.6, v1: 0.9 });
    }
}
