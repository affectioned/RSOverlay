//! The latest captured frame, handed from a capture thread (PipeWire on
//! Linux) to the render thread, plus the pixel-format work in between.
//!
//! The capture thread copies each frame into one reused BGRA buffer; the
//! render thread uploads it to a texture when a newer one is there. Only
//! the newest frame is kept: a slow render loop skips frames, never queues
//! them.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;

/// Pixel layouts a screencast stream can come in (4 bytes per pixel).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum PixelFormat {
    Bgra,
    Bgrx,
    Rgba,
    Rgbx,
}

impl PixelFormat {
    /// Red and blue swapped relative to BGRA.
    fn swaps_rb(self) -> bool {
        matches!(self, Self::Rgba | Self::Rgbx)
    }

    /// The fourth byte is padding, not alpha.
    fn opaque(self) -> bool {
        matches!(self, Self::Bgrx | Self::Rgbx)
    }
}

/// Copy one frame of `format` into `dst` as tightly packed BGRA, opaque
/// where the source has no alpha. `src` starts at the first pixel of the
/// first row and rows are `stride` bytes apart. Returns the size copied
/// `(w, h)`, which is smaller than asked when `src` is short or the
/// frame is larger than the `max_w` x `max_h` the texture can hold.
pub fn convert_frame(src: &[u8], stride: usize, w: usize, h: usize, format: PixelFormat, max: (usize, usize), dst: &mut Vec<u8>) -> (usize, usize) {
    let (cw, ch) = (w.min(max.0), h.min(max.1));
    let row = cw * 4;
    // Whole rows only: a truncated last row is dropped, not half drawn.
    let rows_avail = if stride < row || row == 0 { 0 } else { (src.len() + stride - row) / stride };
    let ch = ch.min(rows_avail);
    dst.clear();
    dst.reserve(row * ch);
    for y in 0..ch {
        let line = &src[y * stride..y * stride + row];
        let at = dst.len();
        dst.extend_from_slice(line);
        let out = &mut dst[at..];
        if format.swaps_rb() {
            for px in out.as_chunks_mut::<4>().0.iter_mut() {
                px.swap(0, 2);
            }
        }
        if format.opaque() {
            for px in out.as_chunks_mut::<4>().0.iter_mut() {
                px[3] = 255;
            }
        }
    }
    (cw, ch)
}

#[derive(Default)]
struct Latest {
    width: u32,
    height: u32,
    bgra: Vec<u8>,
}

/// The newest frame of one capture.
#[derive(Default)]
pub struct FrameSlot {
    latest: Mutex<Latest>,
    generation: AtomicU64,
    ended: AtomicBool,
}

impl FrameSlot {
    /// Capture thread: publish a frame (`bgra` rows tightly packed).
    pub fn publish(&self, f: impl FnOnce(&mut Vec<u8>) -> (usize, usize)) {
        let Ok(mut l) = self.latest.lock() else { return };
        let (w, h) = f(&mut l.bgra);
        l.width = w as u32;
        l.height = h as u32;
        drop(l);
        self.generation.fetch_add(1, Ordering::Release);
    }

    /// Render thread: the frame, when it is newer than `seen` (which is
    /// then updated). `read` gets `(width, height, bgra)`.
    pub fn take_newer<R>(&self, seen: &mut u64, read: impl FnOnce(u32, u32, &[u8]) -> R) -> Option<R> {
        let g = self.generation.load(Ordering::Acquire);
        if g == *seen {
            return None;
        }
        let l = self.latest.lock().ok()?;
        *seen = g;
        (l.width > 0 && l.height > 0).then(|| read(l.width, l.height, &l.bgra))
    }

    /// Size of the newest frame (0 x 0 before the first).
    pub fn size(&self) -> (u32, u32) {
        self.latest.lock().map(|l| (l.width, l.height)).unwrap_or((0, 0))
    }

    /// The capture ended (window closed, stream error).
    pub fn end(&self) {
        self.ended.store(true, Ordering::Release);
    }

    pub fn ended(&self) -> bool {
        self.ended.load(Ordering::Acquire)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_are_unpadded_and_opaque() {
        // 2x2 BGRx with a 12-byte stride (4 bytes of row padding).
        let src = [
            1, 2, 3, 0, 4, 5, 6, 0, 99, 99, 99, 99, //
            7, 8, 9, 0, 10, 11, 12, 0, 99, 99, 99, 99,
        ];
        let mut dst = Vec::new();
        let size = convert_frame(&src, 12, 2, 2, PixelFormat::Bgrx, (100, 100), &mut dst);
        assert_eq!(size, (2, 2));
        assert_eq!(dst, [1, 2, 3, 255, 4, 5, 6, 255, 7, 8, 9, 255, 10, 11, 12, 255]);
    }

    #[test]
    fn rgb_orders_are_swapped_and_alpha_kept() {
        let mut dst = Vec::new();
        convert_frame(&[10, 20, 30, 40], 4, 1, 1, PixelFormat::Rgba, (8, 8), &mut dst);
        assert_eq!(dst, [30, 20, 10, 40]);
        convert_frame(&[10, 20, 30, 0], 4, 1, 1, PixelFormat::Rgbx, (8, 8), &mut dst);
        assert_eq!(dst, [30, 20, 10, 255]);
        convert_frame(&[10, 20, 30, 40], 4, 1, 1, PixelFormat::Bgra, (8, 8), &mut dst);
        assert_eq!(dst, [10, 20, 30, 40]);
    }

    #[test]
    fn a_frame_bigger_than_the_texture_is_cut_not_overrun() {
        let src: Vec<u8> = (0..4 * 4 * 3).map(|i| i as u8).collect(); // 4x3
        let mut dst = Vec::new();
        let size = convert_frame(&src, 16, 4, 3, PixelFormat::Bgra, (2, 2), &mut dst);
        assert_eq!(size, (2, 2));
        assert_eq!(dst.len(), 16);
        assert_eq!(&dst[..8], &src[..8]);
        assert_eq!(&dst[8..], &src[16..24]);
    }

    #[test]
    fn a_short_buffer_gives_whole_rows_only() {
        let src = vec![1u8; 4 * 2 + 4 * 2 + 2]; // two full 2px rows and a stub
        let mut dst = Vec::new();
        let size = convert_frame(&src, 8, 2, 3, PixelFormat::Bgra, (9, 9), &mut dst);
        assert_eq!(size, (2, 2));
        let size = convert_frame(&[], 8, 2, 3, PixelFormat::Bgra, (9, 9), &mut dst);
        assert_eq!(size, (2, 0));
        assert!(dst.is_empty());
        // A zero stride is nothing to read, not a division by zero.
        assert_eq!(convert_frame(&src, 0, 2, 3, PixelFormat::Bgra, (9, 9), &mut dst).1, 0);
    }

    #[test]
    fn the_slot_hands_over_each_frame_once() {
        let slot = FrameSlot::default();
        let mut seen = 0;
        assert!(slot.take_newer(&mut seen, |_, _, _| ()).is_none());
        slot.publish(|b| {
            b.extend_from_slice(&[1, 2, 3, 4]);
            (1, 1)
        });
        assert_eq!(slot.size(), (1, 1));
        assert_eq!(slot.take_newer(&mut seen, |w, h, px| (w, h, px.to_vec())), Some((1, 1, vec![1, 2, 3, 4])));
        assert!(slot.take_newer(&mut seen, |_, _, _| ()).is_none());
        assert!(!slot.ended());
        slot.end();
        assert!(slot.ended());
    }
}
