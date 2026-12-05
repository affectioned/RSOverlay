//! The Linux mirror of a shared screen or window: PipeWire frames (from
//! the desktop portal, see `rsoverlay-capture`) copied into a texture the
//! panel samples. Same face as the Windows `GpuMirror` in `mirror_source`.
//! Frames come one of two ways (`rsoverlay_capture::dmabuf::CapturePath`):
//! as DMA-BUFs imported into Vulkan and drawn on the GPU (`dmabuf_import`,
//! no CPU copy), or through shared memory (one CPU copy per new frame).
//! The first is asked for whenever the Vulkan device can do it; the
//! stream falls back to the second by itself.

use anyhow::{bail, Context, Result};
use crate::dmabuf_import::{self, DmaBlit};
use rsoverlay_capture::dmabuf::ImportFailures;
use rsoverlay_capture::{shared, LinuxCapture};
use rsoverlay_capture::portal::SourceKind;
use rsoverlay_input::MonitorGeom;
use rsoverlay_render::mips::MipMirror;
use rsoverlay_render::shared::{ReadLease, SharedMirror};
use rsoverlay_render::GpuCtx;
use rsoverlay_ui::views::{CaptureSource, MirrorHandle};
use rsoverlay_ui::EguiPanel;
use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicU64, Ordering};
use tracing::info;

/// The biggest picture a stream may deliver (8K); larger frames are cut.
const MAX_FRAME: (usize, usize) = (7680, 4320);
/// A window's texture is at least this big and at most [`WINDOW_MAX`], so
/// the window can grow after the first frame without a new texture.
const WINDOW_MIN: (u32, u32) = (1920, 1080);
const WINDOW_MAX: u32 = 4096;

pub struct GpuMirror {
    pub source: CaptureSource,
    mirror: SharedMirror,
    mips: MipMirror,
    tex_id: egui::TextureId,
    cap: LinuxCapture,
    /// Generation of the last frame uploaded (render thread only).
    seen: Cell<u64>,
    first: Cell<bool>,
    /// Size of the newest frame, `w << 32 | h`.
    live: AtomicU64,
    /// Draws DMA-BUF frames; `None` when the GPU can't import them.
    dma: Option<DmaBlit>,
    failures: RefCell<ImportFailures>,
}

/// The shared stream a source stands for: screens are numbered in the
/// order they were shared, windows carry their share id.
fn resolve(source: &CaptureSource) -> Option<rsoverlay_capture::Shared> {
    match source {
        CaptureSource::Monitor(i) => shared().into_iter().filter(|s| s.kind != SourceKind::Window).nth(*i as usize),
        CaptureSource::Window { hwnd, .. } => shared().into_iter().find(|s| s.id == *hwnd),
    }
}

/// Texture size for a first frame of `first`: a screen's own size; a
/// window gets room to grow.
fn texture_size(window: bool, first: (u32, u32)) -> (u32, u32) {
    let (w, h) = (first.0.max(1), first.1.max(1));
    if window {
        (w.max(WINDOW_MIN.0).min(WINDOW_MAX.max(w)), h.max(WINDOW_MIN.1).min(WINDOW_MAX.max(h)))
    } else {
        (w, h)
    }
}

impl GpuMirror {
    pub fn start(gpu: &GpuCtx, panel: &mut EguiPanel, source: CaptureSource) -> Result<Self> {
        let Some(stream) = resolve(&source) else { bail!("that screen or window isn't shared any more") };
        let caps = dmabuf_import::caps(gpu);
        let dma = caps.is_some().then(|| DmaBlit::new(gpu));
        let cap = LinuxCapture::start(stream.id, MAX_FRAME, caps).context("starting the PipeWire capture")?;
        let (tw, th) = texture_size(stream.kind == SourceKind::Window, cap.first_size);
        let mirror = SharedMirror::new_uploaded(gpu, tw, th);
        let mips = MipMirror::new(gpu, tw, th);
        let tex_id = panel.renderer.register_native_texture_with_sampler_options(&gpu.device, &mips.view, MipMirror::sampler());
        info!("mirror source: {} ({}x{} texture, PipeWire)", source.label(), tw, th);
        let live = AtomicU64::new(u64::from(cap.first_size.0) << 32 | u64::from(cap.first_size.1));
        Ok(Self { source, mirror, mips, tex_id, cap, seen: Cell::new(0), first: Cell::new(true), live, dma, failures: RefCell::new(ImportFailures::default()) })
    }

    fn live_size(&self) -> (u32, u32) {
        let v = self.live.load(Ordering::Relaxed);
        (((v >> 32) as u32).clamp(1, self.mirror.width), (v as u32).clamp(1, self.mirror.height))
    }

    pub fn handle(&self) -> MirrorHandle {
        let (w, h) = self.live_size();
        let uv = egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(w as f32 / self.mirror.width as f32, h as f32 / self.mirror.height as f32));
        // Portal streams carry the cursor in the picture; X11 sources
        // report where it is. A window's real size is ours to change only
        // where the desktop allows it (X11 EWMH, KWin on KDE Wayland).
        let hwnd = self.window_hwnd();
        let note = hwnd.and_then(rsoverlay_capture::window::move_note);
        let caveat = hwnd.and_then(rsoverlay_capture::window::move_caveat);
        MirrorHandle {
            id: self.tex_id,
            width: w,
            height: h,
            uv,
            cursor: self.cap.cursor().map(|(x, y)| egui::vec2(x, y)),
            resizable: hwnd.is_some() && note.is_none(),
            resize_note: note.or(caveat),
            focus: None,
        }
    }

    /// Where the laser's pixels land: the stream, in its own pixels.
    pub fn geom(&self) -> Option<MonitorGeom> {
        let (width, height) = self.live_size();
        // X11 sources sit at their own place on the screen (windows move).
        if self.cap.node_id & rsoverlay_capture::ewmh::X11_STREAM != 0 {
            let (x, y, _, _) = rsoverlay_capture::wm::source_rect(self.cap.id)?;
            return Some(MonitorGeom { origin_x: x, origin_y: y, width, height, stream: self.cap.node_id });
        }
        Some(MonitorGeom { origin_x: 0, origin_y: 0, width, height, stream: self.cap.node_id })
    }

    pub fn window_hwnd(&self) -> Option<isize> {
        match &self.source {
            CaptureSource::Window { hwnd, .. } => Some(*hwnd),
            CaptureSource::Monitor(_) => None,
        }
    }

    /// Copy the newest frame into the texture (and its mips) when there
    /// is one. Call before each render that draws [`Self::handle`].
    pub fn refresh(&self, gpu: &GpuCtx) {
        let mut seen = self.seen.get();
        let got = self.cap.slot.take_newer(
            &mut seen,
            |w, h, bgra| {
                self.mirror.upload(gpu, bgra, w, h);
                Some((w, h))
            },
            |frame| {
                let (w, h) = (frame.width, frame.height);
                let Some(blit) = &self.dma else { return None };
                match blit.draw(gpu, frame, &self.mirror.raw_view, (self.mirror.width, self.mirror.height)) {
                    Ok(()) => {
                        self.failures.borrow_mut().record(true);
                        Some((w, h))
                    }
                    Err(e) => {
                        tracing::warn!("capture: importing a DMA-BUF frame failed: {e:#}");
                        if self.failures.borrow_mut().record(false) {
                            tracing::warn!("capture: giving up on DMA-BUF for {}, using shared memory", self.source.label());
                            self.cap.slot.disable_dmabuf();
                        }
                        None
                    }
                }
            },
        );
        let got = got.flatten();
        self.seen.set(seen);
        if let Some((w, h)) = got {
            self.live.store(u64::from(w) << 32 | u64::from(h), Ordering::Relaxed);
        }
        if got.is_some() || self.first.replace(false) {
            self.mips.refresh(gpu, &self.mirror.texture);
        }
    }

    /// See the Windows mirror: PipeWire streams aren't lost this way.
    pub fn lost(&self) -> bool {
        false
    }

    pub fn acquire_read(&self, timeout_ms: u32) -> Option<ReadLease<'_>> {
        self.mirror.acquire_read(timeout_ms).ok()
    }

    /// Stop the capture and release the egui texture slot.
    pub fn shutdown(mut self, panel: &mut EguiPanel) {
        self.cap.stop();
        panel.renderer.free_texture(&self.tex_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_screen_gets_its_own_size_a_window_room_to_grow() {
        assert_eq!(texture_size(false, (2560, 1440)), (2560, 1440));
        assert_eq!(texture_size(true, (800, 600)), (1920, 1080));
        assert_eq!(texture_size(true, (5000, 700)), (5000, 1080));
        assert_eq!(texture_size(true, (0, 0)), (1920, 1080));
    }
}
