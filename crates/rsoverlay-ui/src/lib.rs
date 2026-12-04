//! egui-backed UI for RSOverlay panels.
//!
//! One [`EguiPanel`] renders an egui scene into a wgpu texture view — the
//! same `OverlayTarget` the renderer hands to OpenVR / the preview blit.

use egui_wgpu::{Renderer, ScreenDescriptor};
use std::sync::Arc;

pub mod backgrounds;
pub mod battery;
pub mod glyphs;
pub mod i18n;
pub mod icons;
pub mod keyboard;
pub mod keyboard_layout;
pub mod laser;
pub mod layouts_page;
pub mod locale;
pub mod macros;
pub mod media;
pub mod motion;
pub mod mpris;
pub mod nightlight;
pub mod now_playing;
pub mod platform;
pub mod perflog;
pub mod search;
pub mod shell;
pub mod suggest;
pub mod swipe;
mod sysfonts;
pub mod system;
pub mod theme;
pub mod tutorial;
pub mod updates;
pub mod views;
pub mod volume;
pub mod widgets;
pub mod vrkeyboard;
pub mod window_panel;
pub mod wrist;
pub mod xso_import;

pub struct EguiPanel {
    pub ctx: egui::Context,
    pub renderer: Renderer,
    width: u32,
    height: u32,
    ppp: f32,
    /// `None`: the theme's background.
    clear: Option<wgpu::Color>,
}

impl EguiPanel {
    pub fn new(device: &wgpu::Device, output_format: wgpu::TextureFormat, width: u32, height: u32) -> Self {
        let renderer = Renderer::new(device, output_format, None, 1);
        let ctx = egui::Context::default();
        // Pixels-per-point: the trade-off here is logical vertical budget
        // vs icon rasterization sharpness. At 1.5 the dashboard's 6 left-
        // column cards fit in a 1360px window comfortably, and because
        // the icon SVGs are now authored on 48-64px viewBoxes with 3-5px
        // strokes, resvg still produces crisp output at 18px logical ×
        // 1.5 = 27 physical pixels per icon.
        let ppp = 1.5;
        ctx.set_pixels_per_point(ppp);
        theme::install(&ctx);
        icons::install_loaders(&ctx);
        Self { ctx, renderer, width, height, ppp, clear: None }
    }

    /// UI scale. VR uses a larger value than the desktop preview: the
    /// panel is small in the field of view, so fewer, bigger points.
    pub fn set_pixels_per_point(&mut self, ppp: f32) {
        self.ppp = ppp;
        self.ctx.set_pixels_per_point(ppp);
    }

    /// Background the target is cleared to before egui draws. VR panels
    /// clear to transparent so rounded corners show the world behind.
    pub fn set_clear(&mut self, clear: wgpu::Color) {
        self.clear = Some(clear);
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        self.width = width;
        self.height = height;
    }

    /// For panels drawn once and kept (the laser beams): egui applies
    /// some settings (pixels per point) only from the next frame, so a
    /// lone first frame comes out wrong — the beam's was nearly fully
    /// transparent (max alpha 15 of 255), an invisible laser. Draws two.
    pub fn render_settled(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, target: &wgpu::TextureView, raw: egui::RawInput, build_ui: impl Fn(&egui::Context)) {
        self.render(device, queue, target, raw.clone(), &build_ui);
        self.render(device, queue, target, raw, &build_ui);
    }

    /// Run a frame of egui and encode its render into the given texture view.
    /// Returns how long egui can wait before it wants another frame
    /// (animation, caret blink; `Duration::MAX` when it's settled).
    pub fn render<F: FnOnce(&egui::Context)>(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        target: &wgpu::TextureView,
        raw_input: egui::RawInput,
        build_ui: F,
    ) -> std::time::Duration {
        theme::sync(&self.ctx);
        let output = self.ctx.run(raw_input, build_ui);
        let repaint_in = output.viewport_output.get(&egui::ViewportId::ROOT).map_or(std::time::Duration::MAX, |v| v.repaint_delay);
        let clipped = self.ctx.tessellate(output.shapes, output.pixels_per_point);
        let desc = ScreenDescriptor {
            size_in_pixels: [self.width, self.height],
            pixels_per_point: self.ppp,
        };
        for (id, image_delta) in &output.textures_delta.set {
            self.renderer.update_texture(device, queue, *id, image_delta);
        }
        let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("egui-encoder"),
        });
        self.renderer.update_buffers(device, queue, &mut enc, &clipped, &desc);
        {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("egui-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: target,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        // Unset: the theme's background.
                        load: wgpu::LoadOp::Clear(self.clear.unwrap_or_else(|| {
                            let c = egui::Rgba::from(theme::bg_root());
                            wgpu::Color { r: c.r() as f64, g: c.g() as f64, b: c.b() as f64, a: 1.0 }
                        })),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            self.renderer.render(&mut pass, &clipped, &desc);
        }
        for id in &output.textures_delta.free {
            self.renderer.free_texture(id);
        }
        queue.submit(Some(enc.finish()));
        repaint_in
    }
}

/// Avoid leaking the wgpu `Arc<Device>` type through the public API by taking
/// it by reference above. Shared types live in `rsoverlay-core`.
#[allow(dead_code)]
type _Phantom = Arc<()>;

#[cfg(test)]
mod glyph_coverage {
    /// Every non-ASCII symbol still drawn as *text*. Anything egui's
    /// bundled fonts lack renders as an empty box — those are drawn as
    /// vectors via `glyphs` instead, and must not appear here.
    const TEXT_SYMBOLS: &[&str] = &["★", "☆", "×", "⚡", "▣", "🖵", "♪", "⏮", "⏭", "▶", "⏸", "🔇", "🔊", "—", "…", "·"];

    #[test]
    fn every_text_symbol_has_a_glyph() {
        let ctx = egui::Context::default();
        let _ = ctx.run(Default::default(), |_| {});
        let missing: Vec<&str> = ctx.fonts(|f| {
            TEXT_SYMBOLS.iter().copied().filter(|s| !f.has_glyphs(&egui::FontId::proportional(14.0), s)).collect()
        });
        assert!(missing.is_empty(), "draw these with crate::glyphs instead: {missing:?}");
    }

    /// Guard the other direction: the vector set really is needed.
    #[test]
    fn vector_glyphs_are_genuinely_missing_from_fonts() {
        let ctx = egui::Context::default();
        let _ = ctx.run(Default::default(), |_| {});
        for s in ["⌫", "✕", "←", "⏎"] {
            assert!(!ctx.fonts(|f| f.has_glyphs(&egui::FontId::proportional(14.0), s)), "{s} is covered now; text is fine");
        }
    }
}
