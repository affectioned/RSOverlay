//! SteamVR runtime path — XSO-style presentation:
//!
//! - **Wrist watch** parented to the left controller: time, battery,
//!   and Menu / Keyboard / Play / Alerts buttons. Always there when you
//!   glance at your hand.
//! - **Dashboard**, hidden until summoned (wrist Menu button or the left
//!   B / menu button). Spawns in front of you facing you; hold grip
//!   while pointing at it to carry it. SteamVR-style bottom dock.
//! - **Lasers** from both hands, routed to whichever panel each ray hits
//!   first; trigger clicks with a haptic tick, stick scrolls.
//!
//! Each panel is an egui context rendering into a wgpu texture that
//! OpenVR samples directly (no readback): DX12 on Windows, Vulkan on
//! Linux (`gpu_vulkan.rs`).

mod imp {
    #[cfg(windows)]
    use anyhow::anyhow;
    use anyhow::{Context, Result};
    use rsoverlay_notify::NotifyChannel;
    use glam::{Affine3A, Vec3A};
    use crate::vr_logic::*;
    use rsoverlay_openvr::{pose_offset_pitch, DeviceBattery, DeviceKind, Hand, HmdMatrix34_t, OpenVr};
    use rsoverlay_ui::laser::{self, HandSample, LaserInput};
    use rsoverlay_render::GpuCtx;
    use crate::mirror_source::{fetch_icons, list_sources, GpuMirror};
    use rsoverlay_ui::widgets::WidgetKind;
    use rsoverlay_ui::window_panel::{self, Attach};
    use rsoverlay_ui::{battery::BatteryReading, views::DevView, EguiPanel};
    #[cfg(windows)]
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant};
    use tokio::runtime::Handle;
    use tracing::{debug, info, warn};

    /// RSO_PROFILE=1: per-section loop timing, logged every 10 s. Off, `mark`
    /// is one branch.
    struct LoopProfile {
        on: bool,
        last: Instant,
        sections: Vec<(&'static str, f64, f64)>,
        frames: u32,
        total: f64,
        since_log: Instant,
    }

    impl LoopProfile {
        fn new() -> Self {
            Self { on: std::env::var_os("RSO_PROFILE").is_some_and(|v| v != "0"), last: Instant::now(), sections: Vec::new(), frames: 0, total: 0.0, since_log: Instant::now() }
        }

        fn begin(&mut self) {
            if self.on {
                self.last = Instant::now();
            }
        }

        /// Time since the previous mark goes to `name`.
        fn mark(&mut self, name: &'static str) {
            if !self.on {
                return;
            }
            let now = Instant::now();
            let ms = now.duration_since(self.last).as_secs_f64() * 1000.0;
            self.last = now;
            self.total += ms;
            match self.sections.iter_mut().find(|s| s.0 == name) {
                Some(s) => {
                    s.1 += ms;
                    s.2 = s.2.max(ms);
                }
                None => self.sections.push((name, ms, ms)),
            }
        }

        fn end(&mut self) {
            if !self.on {
                return;
            }
            self.frames += 1;
            if self.since_log.elapsed() >= Duration::from_secs(10) {
                let n = f64::from(self.frames.max(1));
                let mut parts: Vec<_> = self.sections.iter().filter(|s| s.1 / n >= 0.005).collect();
                parts.sort_by(|a, b| b.1.total_cmp(&a.1));
                let text: Vec<String> = parts.iter().map(|s| format!("{} {:.3} (max {:.2})", s.0, s.1 / n, s.2)).collect();
                info!("profile: {} frames; ms/frame incl. pace sleep {:.3}; {}", self.frames, self.total / n, text.join(", "));
                self.sections.clear();
                self.frames = 0;
                self.total = 0.0;
                self.since_log = Instant::now();
            }
            self.last = Instant::now();
        }
    }

    /// Click tick length. Short enough to read as a "detent", not a buzz.
    const CLICK_HAPTIC_US: u16 = 1200;

    /// Wrist watch: small texture, 2 texels/pt → 512 × 256 pt face.
    /// Wrist toolbar stack: 600 × 650 pt at 2 texels/pt (room for every
    /// module at once in edit mode, including three rows of status chips).
    const WRIST_TEX: (u32, u32) = (1200, 1300);
    const WRIST_PPP: f32 = 2.0;
    /// Default wrist width (100% in Settings › VR › Wrist size); was 24 cm
    /// (tester's friend: too big).
    use rsoverlay_core::config::WRIST_WIDTH_M;
    /// Wrist mount, in the left controller's frame (−Z = pointing
    /// direction, +Y = top of the controller, +Z = back toward the
    /// wrist): just above the back of the hand, face pitched 60° up
    /// toward the wearer — glance at your wrist and it's there.
    const WRIST_OFFSET: [f32; 3] = [0.0, 0.03, 0.12];
    const WRIST_PITCH_DEG: f32 = -60.0;

    /// Summoned dashboard: 1024 × 640 pt at 2 texels/pt, 85 cm wide,
    /// placed 70 cm ahead and 15 cm below eye line.
    const DASH_TEX: (u32, u32) = (2048, 1280);
    const DASH_PPP: f32 = 2.0;
    const DASH_WIDTH_M: f32 = 0.85;
    const DASH_DISTANCE_M: f32 = 0.70;
    const DASH_DROP_M: f32 = -0.15;

    /// Floating window overlays: 1280 × 800 pt at 1.5 texels/pt, 90 cm
    /// wide, opened 90 cm ahead (behind the dashboard), fanned sideways.
    const WIN_TEX: (u32, u32) = (1920, 1200);
    const WIN_PPP: f32 = 1.5;
    const WIN_WIDTH_M: f32 = 0.90;
    const MAX_WINDOWS: usize = 6;
    /// Monitor wall: panel width, arc radius (eye to panel) and the gap
    /// between neighbours along the arc.
    const WALL_WIDTH_M: f32 = 1.1;
    const WALL_RADIUS_M: f32 = 1.25;
    const WALL_GAP_M: f32 = 0.04;
    /// Big screen: main monitor, wide and gently curved, a little further.
    const BIG_WIDTH_M: f32 = 2.2;
    const BIG_DISTANCE_M: f32 = 1.6;
    const BIG_CURVATURE: f32 = 0.15;
    /// Widget panels (popped-out cards): 600 × 500 pt, 34 cm wide.
    const WID_TEX: (u32, u32) = (1200, 1000);
    const WID_PPP: f32 = 2.0;
    const WID_WIDTH_M: f32 = 0.34;
    const MAX_FLOATING: usize = 14;
    /// Drop a widget within this distance of another to merge them.
    const MERGE_DIST_M: f32 = 0.18;
    /// Window edge docking: a dropped window whose edge lands within
    /// this distance of a neighbour's opposite edge snaps flush to it.
    const SNAP_DIST_M: f32 = 0.20;
    /// …only if the two are roughly coplanar (depth apart, in the
    /// neighbour's frame) and facing the same way (cos of max angle).
    const SNAP_DEPTH_M: f32 = 0.30;
    /// Up to ~52 degrees apart: carried windows turn to face you, so two
    /// side by side are already ~45 degrees apart (tester: joining was
    /// hard; it allowed 30).
    const SNAP_COS: f32 = 0.62;
    /// Centre-align along the shared edge when this close to aligned.
    const SNAP_ALIGN_M: f32 = 0.08;
    /// Seam left between docked windows.
    const SNAP_GAP_M: f32 = 0.008;
    /// Panel indices: 0 wrist, 1 dashboard, 2 keyboard, WIN0.. windows.
    const WIN0: usize = 3;
    /// Edge-resize keys of the dashboard and the keyboard (windows use their `seq`).
    const DASH_KEY: u32 = u32::MAX;
    const KB_KEY: u32 = u32::MAX - 1;
    /// Notification toasts: 600 × 400 pt at 2 texels/pt, head-locked.
    const TOAST_TEX: (u32, u32) = (1200, 800);
    const TOAST_PPP: f32 = 2.0;
    /// First-run tutorial card: 400 × 270 pt at 2 texels/pt, 50 cm wide.
    const TUTORIAL_TEX: (u32, u32) = (800, 540);
    const TUTORIAL_PPP: f32 = 2.0;
    const TUTORIAL_WIDTH_M: f32 = 0.50;
    /// VR keyboard: 1024 × 400 pt at 2 texels/pt, 75 cm wide, summoned
    /// 45 cm ahead and 40 cm below eye line, tilted up toward you.
    const KB_TEX: (u32, u32) = (2048, 800);
    const KB_PPP: f32 = 2.0;
    const KB_WIDTH_M: f32 = 0.75;
    /// The keyboard panel's texture for a layout: the full-size keyboard
    /// is wider (keys keep their size).
    fn kb_shape(k: &rsoverlay_ui::vrkeyboard::VrKeyboard) -> (u32, u32) {
        let (w, h) = rsoverlay_ui::vrkeyboard::panel_scale(k.layout, !k.hide_numpad);
        ((KB_TEX.0 as f32 * w).round() as u32, (KB_TEX.1 as f32 * h).round() as u32)
    }
    /// Panel width per "compact" width: saved widths (settings, favourites,
    /// layouts) are compact ones, so a keyboard keeps its key size across
    /// layouts and older saves.
    fn kb_factor(base_tex: (u32, u32)) -> f32 {
        base_tex.0 as f32 / KB_TEX.0 as f32
    }
    const KB_DISTANCE_M: f32 = 0.45;
    const KB_DROP_M: f32 = -0.40;
    const KB_TILT_DEG: f32 = -40.0;

    /// XSO-style manipulation while gripping a panel.
    /// Stick Y: push/pull, exponential (×e per second at full deflection
    /// × rate) so it's fine up close and quick far away.
    const PUSH_RATE: f32 = 1.4;
    /// Stick X: scale, same exponential feel.
    const SCALE_RATE: f32 = 1.2;
    const GRAB_DIST: (f32, f32) = (0.20, 8.0);
    const PANEL_WIDTH: (f32, f32) = (0.15, 4.0);
    // Panels outside your view cone re-render at Settings › VR panels ›
    // Unwatched panels fps instead of every frame (XSO: "active"
    // overlays are the ones you look at).

    /// Laser beam strip: 256 × 16 texels, 3.5 mm thick at any length.
    const BEAM_TEX: (u32, u32) = (1024, 64);
    /// Laser: one overlay per hand, the beam and its cursor ring drawn in
    /// one texture (the ring is the beam's end). Bright core thickness
    /// and ring diameter, metres (x Settings › Pointer size).
    const BEAM_CORE_M: f32 = 0.0025;
    const CURSOR_M: f32 = 0.013;
    const CURSOR_TEX: (u32, u32) = (128, 128);
    /// Grab / release haptic: a firmer tick than a click.
    const GRAB_HAPTIC_S: f32 = 0.025;

    /// View-angle fade time constant (XSO-style auto-hide).
    const FADE_TAU: f32 = 0.08;
    /// Focus mode: opacity of the windows you aren't working in.
    const FOCUS_DIM: f32 = 0.3;

    /// How often to re-check which controller the wrist is parented to
    /// (controllers connect late / swap roles).
    const ATTACH_POLL: Duration = Duration::from_secs(1);

    /// Battery props change slowly; polling 64 device slots every
    /// frame would be wasted IPC to vrserver.
    const BATTERY_POLL: Duration = Duration::from_secs(5);

    /// One SteamVR overlay with its own texture, egui context and laser
    /// state. The wrist watch and the dashboard are two of these.
    struct VrPanel {
        handle: rsoverlay_openvr::VROverlayHandle_t,
        _tex: wgpu::Texture,
        view: wgpu::TextureView,
        raw: RawTarget,
        egui: EguiPanel,
        laser: LaserInput,
        /// Panel size in egui points.
        points: egui::Vec2,
        visible: bool,
        applied_tint: [f32; 4],
        width_m: f32,
        /// 0..1 view-angle fade (multiplies alpha).
        fade: f32,
        /// Texture size now (base size x render scale).
        tex: (u32, u32),
        base_tex: (u32, u32),
        base_ppp: f32,
        scale: f32,
        /// Settings > VR panels > Resolution: texels multiplier.
        render_k: f32,
        /// The texture replaced by the last resolution change, kept alive
        /// a few frames so the compositor never samples a freed one.
        retired: Option<(wgpu::Texture, u32)>,
        /// Inside the view-angle cone this frame.
        in_view: bool,
        last_render: f64,
        /// Surfaces drawn on the last render (x, y, w, h points): where
        /// the laser may hit (SteamVR intersection mask).
        hits: Vec<[f32; 4]>,
        /// Mask last sent to SteamVR (None = never sent).
        applied_mask: Option<Option<Vec<[f32; 4]>>>,
        /// How long egui said it can wait before the next frame (seconds).
        repaint_after: f64,
        /// Input / laser activity keeps the panel drawing every frame until
        /// this time (hover fades, scroll, key-up after a press settle).
        busy_until: f64,
    }

    /// An idle panel (no laser on it, no input, egui settled) still redraws
    /// this often: clocks, meters, state changed elsewhere.
    const IDLE_REDRAW_S: f64 = 0.25;
    /// After the last activity a panel keeps drawing every frame this long.
    const BUSY_TAIL_S: f64 = 0.6;

    impl VrPanel {
        #[allow(clippy::too_many_arguments)]
        fn new(
            overlay: &rsoverlay_openvr::Overlay<'_>,
            gpu: &GpuCtx,
            key: &str,
            name: &str,
            tex: (u32, u32),
            ppp: f32,
            width_m: f32,
            curvature: f32,
        ) -> Result<Self> {
            let handle = overlay.create(key, name).with_context(|| format!("CreateOverlay {key}"))?;
            overlay.set_width(handle, width_m).context("SetOverlayWidthInMeters")?;
            if let Err(e) = overlay.set_curvature(handle, curvature) {
                warn!("SetOverlayCurvature: {e:#}");
            }
            let (t, view, raw) = build_shared_overlay_texture(gpu, tex.0, tex.1)?;
            let mut egui = EguiPanel::new(&gpu.device, t.format(), tex.0, tex.1);
            egui.set_pixels_per_point(ppp);
            // Transparent clear: rounded corners show the world behind.
            egui.set_clear(wgpu::Color::TRANSPARENT);
            Ok(Self {
                handle,
                _tex: t,
                view,
                raw,
                egui,
                laser: LaserInput::default(),
                points: egui::vec2(tex.0 as f32 / ppp, tex.1 as f32 / ppp),
                visible: false,
                applied_tint: [f32::NAN; 4],
                width_m,
                fade: 1.0,
                tex,
                base_tex: tex,
                base_ppp: ppp,
                scale: 1.0,
                render_k: 1.0,
                retired: None,
                in_view: true,
                last_render: f64::NEG_INFINITY,
                hits: Vec::new(),
                applied_mask: None,
                repaint_after: 0.0,
                busy_until: f64::NEG_INFINITY,
            })
        }

        /// Accessibility text size: fewer, bigger egui points per texel.
        fn apply_scale(&mut self, scale: f32) {
            if (scale - self.scale).abs() > 1e-3 {
                self.scale = scale;
                self.apply_ppp();
            }
        }

        /// Same layout in points, `render_k` x the texels: sharper text
        /// on high-resolution headsets.
        fn apply_ppp(&mut self) {
            let ppp = self.base_ppp * self.scale * self.render_k;
            self.egui.set_pixels_per_point(ppp);
            self.points = egui::vec2(self.tex.0 as f32 / ppp, self.tex.1 as f32 / ppp);
        }

        /// Rebuild the shared texture at `k` x the base size (0.5..=2).
        fn set_render_scale(&mut self, gpu: &GpuCtx, k: f32) {
            let k = k.clamp(RENDER_K.0, RENDER_K.1);
            if (k - self.render_k).abs() < 1e-3 {
                return;
            }
            self.rebuild(gpu, k);
        }

        /// Change the panel's shape (a cropped window's panel follows the
        /// crop): the base texture size, rebuilt at the current scale. The
        /// points, hit size and overlay height all follow from the texture.
        fn set_base_tex(&mut self, gpu: &GpuCtx, base: (u32, u32)) {
            if base != self.base_tex {
                self.base_tex = base;
                self.rebuild(gpu, self.render_k);
            }
        }

        fn rebuild(&mut self, gpu: &GpuCtx, k: f32) {
            let tex = ((self.base_tex.0 as f32 * k).round() as u32, (self.base_tex.1 as f32 * k).round() as u32);
            match build_shared_overlay_texture(gpu, tex.0, tex.1) {
                Ok((t, view, raw)) => {
                    let old = std::mem::replace(&mut self._tex, t);
                    self.retired = Some((old, 0));
                    self.view = view;
                    self.raw = raw;
                    self.tex = tex;
                    self.render_k = k;
                    self.egui.resize(tex.0, tex.1);
                    self.apply_ppp();
                    // Redraw now, not at the background rate.
                    self.last_render = f64::NEG_INFINITY;
                }
                Err(e) => warn!("panel resolution {k}x: {e:#}"),
            }
        }

        /// Width, height (metres) of the quad.
        fn size_m(&self) -> (f32, f32) {
            (self.width_m, self.width_m * self.tex.1 as f32 / self.tex.0.max(1) as f32)
        }

        fn set_width(&mut self, overlay: &rsoverlay_openvr::Overlay<'_>, w: f32) {
            let w = w.clamp(PANEL_WIDTH.0, PANEL_WIDTH.1);
            if (w - self.width_m).abs() > self.width_m * 0.002 {
                if let Err(e) = overlay.set_width(self.handle, w) {
                    warn!("resize panel: {e:#}");
                }
                self.width_m = w;
            }
        }

        fn set_visible(&mut self, overlay: &rsoverlay_openvr::Overlay<'_>, on: bool) {
            if on != self.visible {
                let r = if on { overlay.show(self.handle) } else { overlay.hide(self.handle) };
                if let Err(e) = r {
                    warn!("show/hide overlay: {e:#}");
                }
                self.visible = on;
            }
        }

        /// Does the panel need a frame now? Always while `busy` (laser on it,
        /// input queued, grabbed) and shortly after; otherwise only when egui
        /// asked for one (animation) or the idle refresh is due. An unchanged
        /// panel keeps its texture, so SteamVR needs nothing from us.
        fn due(&mut self, time: f64, busy: bool) -> bool {
            if busy {
                self.busy_until = time + BUSY_TAIL_S;
            }
            time < self.busy_until || time - self.last_render >= self.repaint_after.min(IDLE_REDRAW_S)
        }

        /// Run one egui frame + hand the texture to the compositor.
        fn render(
            &mut self,
            gpu: &GpuCtx,
            overlay: &rsoverlay_openvr::Overlay<'_>,
            time: f64,
            dt: f32,
            events: Vec<egui::Event>,
            build: impl FnOnce(&egui::Context),
        ) {
            self.last_render = time;
            let raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, self.points)),
                // Explicit clock: motion + toast timers read ctx time.
                time: Some(time),
                predicted_dt: dt.clamp(1.0 / 240.0, 0.1),
                events,
                ..Default::default()
            };
            self.repaint_after = self.egui.render(&gpu.device, &gpu.queue, &self.view, raw, build).as_secs_f64();
            self.hits = rsoverlay_ui::theme::take_hit_areas(&self.egui.ctx)
                .iter()
                .map(|r| [r.min.x, r.min.y, r.width(), r.height()])
                .collect();
            after_draw(gpu, &self._tex, &self.raw);
            self.resubmit(overlay);
            // The compositor has had several frames on the new texture.
            if let Some((_, n)) = &mut self.retired {
                *n += 1;
                if *n > 8 {
                    self.retired = None;
                }
            }
        }

        /// Draw a panel that's drawn once and kept (beams), settled (see
        /// `EguiPanel::render_settled`), and hand it to SteamVR.
        fn render_static(&mut self, gpu: &GpuCtx, overlay: &rsoverlay_openvr::Overlay<'_>, build: impl Fn(&egui::Context)) {
            let raw = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, self.points)), ..Default::default() };
            self.egui.render_settled(&gpu.device, &gpu.queue, &self.view, raw, build);
            gpu.device.poll(wgpu::Maintain::Wait);
            after_draw(gpu, &self._tex, &self.raw);
            self.resubmit(overlay);
        }

        /// Hand the current texture to SteamVR again (static panels like
        /// the beams are drawn once; a copy taken before the GPU finished
        /// drawing would stay blank for the whole session).
        fn resubmit(&self, overlay: &rsoverlay_openvr::Overlay<'_>) {
            // SAFETY: same resource / queue (image) as `render` (owned by self).
            unsafe { submit_target(overlay, self.handle, &self.raw) }
        }

        /// Ease the view-angle fade toward shown/hidden.
        fn update_fade(&mut self, shown: bool, dt: f32) {
            self.in_view = shown;
            let target = if shown { 1.0 } else { 0.0 };
            let k = 1.0 - (-dt.max(0.0) / FADE_TAU).exp();
            self.fade += (target - self.fade) * k;
            if (self.fade - target).abs() < 0.01 {
                self.fade = target;
            }
        }

        /// Can the laser hit this panel? (Faded panels don't catch rays.)
        fn interactive(&self) -> bool {
            self.visible && self.fade > 0.5
        }

        /// Night light + opacity (× view-angle fade), re-sent only on
        /// change (IPC per call).
        fn apply_tint(&mut self, overlay: &rsoverlay_openvr::Overlay<'_>, tint: [f32; 4]) {
            let tint = [tint[0], tint[1], tint[2], tint[3] * self.fade];
            if tint.iter().zip(self.applied_tint).any(|(a, b)| (a - b).abs() > 1e-3 || b.is_nan()) {
                let _ = overlay.set_color(self.handle, [tint[0], tint[1], tint[2]]);
                let _ = overlay.set_alpha(self.handle, tint[3]);
                self.applied_tint = tint;
            }
        }

        fn destroy(&self, overlay: &rsoverlay_openvr::Overlay<'_>) {
            overlay.hide(self.handle).ok();
            overlay.clear_texture(self.handle).ok();
            overlay.destroy(self.handle).ok();
        }
    }

    /// The first-run tutorial's card: its own small panel, made when the
    /// tutorial starts and destroyed when it ends, so once it's done
    /// nothing exists or runs for it.
    #[derive(Default)]
    struct TutorialShell {
        panel: Option<VrPanel>,
        pose: Option<Affine3A>,
        /// When the card first fell out of your sight.
        lost_since: Option<f64>,
        /// What the card was last drawn for (step, controller, wrist side).
        drawn: Option<(usize, rsoverlay_ui::tutorial::Controller, &'static str)>,
        type_check: Option<Instant>,
        /// Making the panel failed: don't retry every frame.
        failed: bool,
    }

    impl TutorialShell {
        /// Where a controller's laser is on the card, if it is: (uv, distance).
        fn hit(&self, overlay: &rsoverlay_openvr::Overlay<'_>, c: &rsoverlay_openvr::Controller) -> Option<([f32; 2], f32)> {
            let p = self.panel.as_ref().filter(|p| p.interactive())?;
            let (uv, d) = overlay.intersect(p.handle, c.origin, c.dir)?;
            let uv = fix_square_uv(uv, (p.points.x, p.points.y))?;
            let pt = LaserInput::uv_to_points(uv, p.points);
            hit_allowed(&p.hits, (pt.x, pt.y)).then_some((uv, d))
        }

        /// One frame while the tutorial runs (a no-op once it's over).
        /// `hits` is `self.hit` per hand from the laser routing. Returns the
        /// hand that should get a click tick.
        #[allow(clippy::too_many_arguments)]
        fn frame(
            &mut self,
            overlay: &rsoverlay_openvr::Overlay<'_>,
            gpu: &GpuCtx,
            dev_view: &mut DevView,
            hmd: Option<&HmdMatrix34_t>,
            controllers: &[rsoverlay_openvr::Controller],
            system: Option<&rsoverlay_openvr::System<'_>>,
            wrist_on: Hand,
            hits: &[Option<([f32; 2], f32)>; 2],
            signals: rsoverlay_ui::tutorial::Signals,
            hidden: bool,
            time: f64,
            dt: f32,
        ) -> Option<laser::Hand> {
            if !dev_view.tutorial.is_active() {
                if let Some(p) = self.panel.take() {
                    p.destroy(overlay);
                    *self = Self::default();
                    info!("first-run tutorial over");
                }
                return None;
            }
            let h = to_affine(hmd?);
            if self.panel.is_none() {
                if self.failed {
                    return None;
                }
                match VrPanel::new(overlay, gpu, "rsoverlay.tutorial", "RSOverlay Tutorial", TUTORIAL_TEX, TUTORIAL_PPP, TUTORIAL_WIDTH_M, 0.0) {
                    Ok(p) => {
                        let _ = overlay.set_sort_order(p.handle, 70);
                        self.panel = Some(p);
                        info!("first-run tutorial shown");
                    }
                    Err(e) => {
                        warn!("tutorial panel: {e:#}");
                        self.failed = true;
                        return None;
                    }
                }
            }
            // Button names for the laser hand's controller; the wrist side.
            dev_view.tutorial.wrist_side = if wrist_on == Hand::Left { "left" } else { "right" };
            if self.type_check.is_none_or(|t| t.elapsed() >= Duration::from_secs(2)) {
                self.type_check = Some(Instant::now());
                let pointing = controllers.iter().find(|c| c.hand != wrist_on).or(controllers.first());
                if let Some(kind) = pointing.zip(system).and_then(|(c, s)| s.controller_type(c.index)) {
                    let c = rsoverlay_ui::tutorial::Controller::from_type(&kind);
                    if c != dev_view.tutorial.controller {
                        info!("tutorial: controller type {kind:?} -> {c:?}");
                        dev_view.tutorial.controller = c;
                    }
                }
            }
            if dev_view.tutorial.update(signals) && !dev_view.tutorial.is_active() {
                return None;
            }
            let p = self.panel.as_mut()?;
            // Placement: first time, and again when you've turned away for a moment.
            let place = match self.pose {
                None => true,
                Some(card) => {
                    if tutorial_in_sight(&h, &card, TUTORIAL_SIGHT_DEG) {
                        self.lost_since = None;
                        false
                    } else {
                        time - *self.lost_since.get_or_insert(time) > TUTORIAL_LOST_S
                    }
                }
            };
            if place {
                let pose = tutorial_pose(&h);
                self.pose = Some(pose);
                self.lost_since = None;
                if let Err(e) = overlay.set_transform_absolute(p.handle, &from_affine(&pose)) {
                    warn!("place tutorial: {e:#}");
                }
            }
            p.set_render_scale(gpu, dev_view.vr_render_scale);
            p.set_visible(overlay, !hidden);
            p.fade = 1.0;
            p.apply_tint(overlay, dev_view.overlay_tint());
            let samples: Vec<HandSample> = controllers
                .iter()
                .map(|c| {
                    let s = hand_slot(c.hand);
                    HandSample {
                        hand: if c.hand == Hand::Left { laser::Hand::Left } else { laser::Hand::Right },
                        hit: hits[s].map(|(uv, _)| LaserInput::uv_to_points(uv, p.points)),
                        trigger: c.trigger,
                        stick_x: 0.0,
                        stick_y: 0.0,
                        button: egui::PointerButton::Primary,
                    }
                })
                .collect();
            let lf = p.laser.update(&samples, dt);
            let key = (dev_view.tutorial.step(), dev_view.tutorial.controller, dev_view.tutorial.wrist_side);
            if self.drawn != Some(key) {
                p.last_render = f64::NEG_INFINITY;
            }
            let busy = !lf.events.is_empty() || sampled_busy(&samples);
            if p.visible && p.due(time, busy) {
                let accent = dev_view.effective_accent();
                p.render(gpu, overlay, time, dt, lf.events, |ctx| dev_view.tutorial.ui(ctx, accent));
                self.drawn = Some(key);
            }
            lf.haptic
        }

        fn destroy(&self, overlay: &rsoverlay_openvr::Overlay<'_>) {
            if let Some(p) = &self.panel {
                p.destroy(overlay);
            }
        }
    }

    /// Is any hand on / pressing / scrolling this panel this frame?
    /// The keyboard bar's name for the program owning `hwnd`.
    #[cfg(windows)]
    fn typing_app_name(hwnd: isize) -> Option<String> {
        rsoverlay_capture::window::window_app(hwnd).map(|exe| rsoverlay_ui::vrkeyboard::target_name(&exe))
    }

    fn sampled_busy(samples: &[HandSample]) -> bool {
        samples.iter().any(|s| s.hit.is_some() || s.trigger > 0.0 || s.stick_x != 0.0 || s.stick_y != 0.0)
    }

    fn to_affine(m: &HmdMatrix34_t) -> Affine3A {
        let m = &m.m;
        Affine3A::from_cols(
            Vec3A::new(m[0][0], m[1][0], m[2][0]),
            Vec3A::new(m[0][1], m[1][1], m[2][1]),
            Vec3A::new(m[0][2], m[1][2], m[2][2]),
            Vec3A::new(m[0][3], m[1][3], m[2][3]),
        )
    }

    fn from_affine(a: &Affine3A) -> HmdMatrix34_t {
        let (x, y, z, t) = (a.matrix3.x_axis, a.matrix3.y_axis, a.matrix3.z_axis, a.translation);
        HmdMatrix34_t {
            m: [[x.x, y.x, z.x, t.x], [x.y, y.y, z.y, t.y], [x.z, y.z, z.z, t.z]],
        }
    }

    /// How far behind the dashboard a window opened from it appears.
    const SPAWN_BEHIND_DASH_M: f32 = 0.45;

    /// Where a freshly summoned dashboard goes: ahead of the wearer, a
    /// little below eye line, facing them (overlays are visible from their
    /// +Z side). Upright, or tilted with the head when lying down
    /// ([`view_frame`]).
    fn summon_pose(hmd: &HmdMatrix34_t) -> Affine3A {
        view_frame(&to_affine(hmd)) * Affine3A::from_translation(glam::Vec3::new(0.0, DASH_DROP_M, -DASH_DISTANCE_M))
    }

    /// Where the keyboard opens: ahead and low, its face tilted up toward
    /// the wearer.
    fn keyboard_summon_pose(hmd: &HmdMatrix34_t) -> Affine3A {
        view_frame(&to_affine(hmd))
            * Affine3A::from_translation(glam::Vec3::new(0.0, KB_DROP_M, -KB_DISTANCE_M))
            * Affine3A::from_rotation_x(KB_TILT_DEG.to_radians())
    }

    /// A floating panel, dockable to world / head / hands: either a
    /// captured window (`mirror`) or a tab group of widgets (`widgets`).
    struct WinOverlay {
        panel: VrPanel,
        mirror: Option<GpuMirror>,
        widgets: Option<(Vec<WidgetKind>, usize)>,
        attach: Attach,
        /// World pose while docked to World.
        world: Affine3A,
        /// (device index, device-local pose) while docked to head/hand.
        rel: Option<(u32, Affine3A)>,
        last_hit: Option<(i32, i32)>,
        /// UIPI: target elevated and we aren't (re-checked every second).
        input_blocked: bool,
        blocked_checked: Option<Instant>,
        /// App icon, uploaded into this panel's own egui context.
        icon: Option<egui::TextureHandle>,
        /// Mouse button held down in the real window (press → drag → up).
        down: Option<rsoverlay_input::MouseButton>,
        /// Fractional wheel delta not yet sent (WHEEL_DELTA units).
        wheel_acc: f32,
        /// Same, horizontal (tilt-wheel).
        hwheel_acc: f32,
        /// Touch input: a finger is down on the real window.
        touching: bool,
        /// Last time the laser was on this window (toolbar auto-hide).
        toolbar_seen: f64,
        /// Stable id (survives index shifts when others close).
        seq: u32,
        /// Edge-docked group: members move together while one is grabbed.
        group: Option<u32>,
        /// Captured-content opacity (toolbar slider), 0.1..=1.
        opacity: f32,
        /// Stays up with the dashboard closed (XSO layout mode).
        pinned: bool,
        /// Overlay curvature (0 = flat).
        curvature: f32,
        /// Full frame rate even when not looked at (Window menu).
        smooth: bool,
        /// Snap off (toolbar): never edge-docks to other windows.
        no_snap: bool,
        /// Auto resolution: debounced texture-size changes.
        res: ResSettle,
        /// Share of the panel's width the capture filled last frame.
        content_frac: f32,
        /// Capture aspect (w/h) the panel was last sized for (Size
        /// preservation acts when it changes).
        aspect: Option<f32>,
        /// Until then, shape changes are adopted without resizing (a
        /// layout just put the real window back at its saved size).
        aspect_adopt_until: f64,
        /// The part of the capture this panel shows (whole window by default).
        crop: window_panel::CropRect,
        /// Crop mode: the panel shows the whole window with the crop outlined.
        crop_edit: bool,
    }

    impl WinOverlay {
        /// Panel size in metres (width, height): the overlay keeps its
        /// texture's aspect.
        fn size_m(&self) -> (f32, f32) {
            let (tw, th) = self.panel.tex;
            (self.panel.width_m, self.panel.width_m * th as f32 / tw.max(1) as f32)
        }

        /// The capture as this panel shows it: cropped, or the whole
        /// window while the crop is being edited. Pixel sizes are the
        /// shown part's; `crop.to_source_px` maps back to the window.
        fn shown_handle(&self) -> Option<rsoverlay_ui::views::MirrorHandle> {
            let h = self.mirror.as_ref()?.handle();
            Some(if self.crop_edit { h } else { window_panel::apply_crop(h, &self.crop) })
        }
    }

    /// An in-progress grab (XSO model): the panel rides the laser at
    /// `dist`, keeps the grabbed spot under the beam, faces the HMD.
    struct Grab {
        hand: Hand,
        /// 1 = dashboard, 2.. = window overlays.
        panel: usize,
        dist: f32,
        /// Panel centre minus grab point, in panel-local axes, per metre
        /// of panel width (so it scales with the panel).
        offset: Vec3A,
        /// Two-hand scale: (other hand, start hand-separation, start width).
        second: Option<(Hand, f32, f32)>,
        smoothed: Affine3A,
        /// Edge-docked windows riding along: (seq, pose relative to the
        /// grabbed panel).
        followers: Vec<(u32, Affine3A)>,
        /// Grabbed panel's size (m) at grab start: followers beyond its
        /// edges are pushed out / pulled in as it's resized.
        size0: (f32, f32),
        /// Settings > VR panels > Tilt with the controller: the panel's
        /// rotation relative to the controller at grab start.
        tilt: Option<glam::Quat>,
        /// Which way is up for the panel while it's held: the room's, or
        /// your head's when you grabbed it lying down.
        up: Vec3A,
        /// One-stick-action lock: Some(true) = scaling, Some(false) =
        /// push/pull, None = stick centred (nothing chosen yet).
        axis: Option<bool>,
    }











    /// A handle under the laser: panel index, handle, laser point on the
    /// panel, distance, panel pose, panel size.
    type EdgeFound = (usize, EdgeHandle, (f32, f32), f32, Affine3A, (f32, f32));

    /// An in-progress edge resize: the trigger is held on a panel's
    /// handle. The opposite rim point stays put, the handle follows the
    /// laser, the aspect is kept.
    struct EdgeDrag {
        hand: Hand,
        /// The panel's key: a window's stable id, or [`DASH_KEY`] / [`KB_KEY`].
        seq: u32,
        handle: EdgeHandle,
        /// Laser point minus the handle point at the press, per metre of
        /// width (the rim doesn't jump to the laser).
        off: (f32, f32),
        /// Edge-docked neighbours riding along (as in a grab).
        followers: Vec<(u32, Affine3A)>,
        size0: (f32, f32),
    }

    fn open_window(
        overlay: &rsoverlay_openvr::Overlay<'_>,
        gpu: &GpuCtx,
        seq: u32,
        src: rsoverlay_ui::views::CaptureSource,
        world: Affine3A,
        icons: &std::collections::HashMap<isize, egui::ColorImage>,
    ) -> Result<WinOverlay> {
        let key = format!("rsoverlay.win.{seq}");
        let mut panel = VrPanel::new(overlay, gpu, &key, &src.label(), WIN_TEX, WIN_PPP, WIN_WIDTH_M, 0.0)?;
        if let rsoverlay_ui::views::CaptureSource::Window { hwnd, .. } = &src {
            if rsoverlay_capture::window::restore_quietly(*hwnd) {
                info!("window was minimised (nothing to capture): restored behind the other windows, unfocused");
            }
        }
        let mirror = match GpuMirror::start(gpu, &mut panel.egui, src.clone()) {
            Ok(m) => m,
            Err(e) => {
                panel.destroy(overlay);
                return Err(e);
            }
        };
        let icon = match &src {
            rsoverlay_ui::views::CaptureSource::Window { hwnd, .. } => icons
                .get(hwnd)
                .map(|img| panel.egui.ctx.load_texture("window-icon", img.clone(), egui::TextureOptions::LINEAR)),
            _ => None,
        };
        let _ = overlay.set_transform_absolute(panel.handle, &from_affine(&world));
        panel.set_visible(overlay, true);
        info!("window overlay opened: {}", src.label());
        Ok(WinOverlay {
            panel,
            mirror: Some(mirror),
            widgets: None,
            attach: Attach::World,
            world,
            rel: None,
            last_hit: None,
            input_blocked: false,
            blocked_checked: None,
            icon,
            down: None,
            wheel_acc: 0.0,
            hwheel_acc: 0.0,
            touching: false,
            toolbar_seen: f64::NEG_INFINITY,
            seq,
            group: None,
            opacity: 1.0,
            pinned: false,
            curvature: 0.0,
            smooth: false,
            no_snap: false,
            res: ResSettle::default(),
            content_frac: 1.0,
            aspect: None,
            aspect_adopt_until: f64::NEG_INFINITY,
            crop: window_panel::CropRect::FULL,
            crop_edit: false,
        })
    }

    fn attach_slug(a: Attach) -> &'static str {
        match a {
            Attach::World => "world",
            Attach::Head => "head",
            Attach::LeftHand => "left",
            Attach::RightHand => "right",
        }
    }

    fn attach_from_slug(s: &str) -> Attach {
        match s {
            "head" => Attach::Head,
            "left" => Attach::LeftHand,
            "right" => Attach::RightHand,
            _ => Attach::World,
        }
    }

    /// Snapshot the floating arrangement into a layout.
    fn capture_layout(wins: &[WinOverlay], kb: Option<(Affine3A, f32)>) -> rsoverlay_core::layouts::Layout {
        use rsoverlay_core::layouts::{KeyboardPose, Layout, LayoutPanel};
        let panels = wins
            .iter()
            .map(|w| {
                let (kind, title, monitor, widgets) = match (&w.mirror, &w.widgets) {
                    (_, Some((tabs, _))) => ("widgets", String::new(), 0, tabs.iter().map(|k| k.slug().to_string()).collect()),
                    (Some(m), _) => match &m.source {
                        rsoverlay_ui::views::CaptureSource::Monitor(i) => ("monitor", String::new(), *i, Vec::new()),
                        rsoverlay_ui::views::CaptureSource::Window { title, .. } => ("window", title.clone(), 0, Vec::new()),
                    },
                    _ => ("widgets", String::new(), 0, Vec::new()),
                };
                let pose = match w.rel {
                    Some((_, rel)) => rel,
                    None => w.world,
                };
                LayoutPanel {
                    kind: kind.into(),
                    title,
                    monitor,
                    widgets,
                    attach: attach_slug(w.attach).into(),
                    pose: from_affine(&pose).m,
                    width: w.panel.width_m,
                    group: w.group,
                    opacity: (w.opacity < 1.0).then_some(w.opacity),
                    pinned: w.pinned,
                    curvature: (w.curvature > 0.0).then_some(w.curvature),
                    smooth: w.smooth,
                    no_snap: w.no_snap,
                    crop: (!w.crop.is_full()).then(|| w.crop.to_array()),
                    desktop: w
                        .mirror
                        .as_ref()
                        .and_then(|m| m.window_hwnd())
                        .and_then(rsoverlay_capture::window::window_placement)
                        .map(|(x, y, w, h, maximized)| rsoverlay_core::layouts::DesktopPlace { x, y, w, h, maximized }),
                }
            })
            .collect();
        Layout {
            name: String::new(),
            saved_unix: std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs()),
            panels,
            keyboard: kb.map(|(p, width)| KeyboardPose { pose: from_affine(&p).m, width }),
        }
    }

    fn new_widget(
        overlay: &rsoverlay_openvr::Overlay<'_>,
        gpu: &GpuCtx,
        seq: u32,
        tabs: Vec<WidgetKind>,
        world: Affine3A,
    ) -> Result<WinOverlay> {
        let key = format!("rsoverlay.widget.{seq}");
        let mut panel = VrPanel::new(overlay, gpu, &key, "RSOverlay Widget", WID_TEX, WID_PPP, WID_WIDTH_M, 0.0)?;
        overlay.set_transform_absolute(panel.handle, &from_affine(&world)).ok();
        panel.set_visible(overlay, true);
        Ok(WinOverlay {
            panel,
            mirror: None,
            widgets: Some((tabs, 0)),
            attach: Attach::World,
            world,
            rel: None,
            last_hit: None,
            input_blocked: false,
            blocked_checked: None,
            icon: None,
            down: None,
            wheel_acc: 0.0,
            hwheel_acc: 0.0,
            touching: false,
            toolbar_seen: f64::NEG_INFINITY,
            seq,
            group: None,
            opacity: 1.0,
            pinned: false,
            curvature: 0.0,
            smooth: false,
            no_snap: false,
            res: ResSettle::default(),
            content_frac: 1.0,
            aspect: None,
            aspect_adopt_until: f64::NEG_INFINITY,
            crop: window_panel::CropRect::FULL,
            crop_edit: false,
        })
    }

    /// Current world pose of a tracked device: 0 = HMD, else a controller.
    fn device_pose(dev: u32, hmd: Option<&HmdMatrix34_t>, controllers: &[rsoverlay_openvr::Controller]) -> Option<Affine3A> {
        if dev == 0 {
            hmd.map(to_affine)
        } else {
            controllers.iter().find(|c| c.index == dev).map(|c| to_affine(&c.pose))
        }
    }

    fn win_world(w: &WinOverlay, hmd: Option<&HmdMatrix34_t>, controllers: &[rsoverlay_openvr::Controller]) -> Affine3A {
        match w.rel {
            None => w.world,
            Some((dev, rel)) => device_pose(dev, hmd, controllers).map_or(w.world, |d| d * rel),
        }
    }

    /// Where a dropped panel should snap so one of its edges sits flush
    /// against a neighbour's opposite edge (left / right / top / bottom).
    /// `others` = (index, pose, (width, height) m). Returns the chosen
    /// neighbour and the snapped pose (the neighbour's orientation, so
    /// docked windows form one flat surface). O(n) over `others`.
    fn snap_pose(moving: &Affine3A, size: (f32, f32), others: &[(usize, Affine3A, (f32, f32))]) -> Option<(usize, Affine3A)> {
        let (mw, mh) = size;
        let mut best: Option<(f32, usize, Affine3A)> = None;
        for &(j, o, (ow, oh)) in others {
            if moving.matrix3.z_axis.dot(o.matrix3.z_axis) < SNAP_COS {
                continue;
            }
            let local = o.inverse().transform_point3a(moving.translation);
            if local.z.abs() > SNAP_DEPTH_M {
                continue;
            }
            // Along the shared edge: snap to centred when close, else keep
            // the offset as long as the edges still overlap.
            let align = |v: f32, limit: f32| -> Option<f32> {
                if v.abs() < SNAP_ALIGN_M {
                    Some(0.0)
                } else if v.abs() < limit {
                    Some(v)
                } else {
                    None
                }
            };
            let sx = (ow + mw) / 2.0 + SNAP_GAP_M;
            let sy = (oh + mh) / 2.0 + SNAP_GAP_M;
            let along_y = align(local.y, (oh + mh) / 2.0);
            let along_x = align(local.x, (ow + mw) / 2.0);
            let candidates = [along_y.map(|y| (sx, y)), along_y.map(|y| (-sx, y)), along_x.map(|x| (x, sy)), along_x.map(|x| (x, -sy))];
            for (tx, ty) in candidates.into_iter().flatten() {
                let d = ((local.x - tx).powi(2) + (local.y - ty).powi(2)).sqrt();
                if d < SNAP_DIST_M && best.as_ref().is_none_or(|b| d < b.0) {
                    let pose = Affine3A { translation: o.transform_point3a(Vec3A::new(tx, ty, 0.0)), ..o };
                    best = Some((d, j, pose));
                }
            }
        }
        best.map(|(_, j, p)| (j, p))
    }

    /// A docked neighbour's pose (relative to the grabbed panel) after the
    /// grabbed panel resized from `old` to `new` (w, h m) about its centre:
    /// anything beyond an edge moves by that edge's shift, so seams stay
    /// flush; anything overlapping the panel's span on an axis stays put.
    fn push_follower(rel: Affine3A, old: (f32, f32), new: (f32, f32)) -> Affine3A {
        let shift = |v: f32, half_old: f32, half_new: f32| {
            if v.abs() >= half_old - 1e-3 {
                v + v.signum() * (half_new - half_old)
            } else {
                v
            }
        };
        let t = rel.translation;
        Affine3A {
            translation: Vec3A::new(shift(t.x, old.0 / 2.0, new.0 / 2.0), shift(t.y, old.1 / 2.0, new.1 / 2.0), t.z),
            ..rel
        }
    }

    /// Dissolve edge-dock groups left with a single member. O(n²), n ≤ 14.
    fn prune_groups(wins: &mut [WinOverlay]) {
        for k in 0..wins.len() {
            if let Some(g) = wins[k].group {
                if wins.iter().filter(|w| w.group == Some(g)).count() < 2 {
                    wins[k].group = None;
                }
            }
        }
    }

    /// SteamVR Input manifest + default bindings (XSOverlay-compatible
    /// layout), written next to config.toml so SteamVR can read them and
    /// users can rebind in SteamVR's controller-binding UI.
    const MANIFEST: &[(&str, &str)] = &[
        ("actions.json", include_str!("../steamvr/actions.json")),
        ("bindings_knuckles.json", include_str!("../steamvr/bindings_knuckles.json")),
        ("bindings_oculus_touch.json", include_str!("../steamvr/bindings_oculus_touch.json")),
        ("bindings_vive_controller.json", include_str!("../steamvr/bindings_vive_controller.json")),
        ("bindings_holographic_controller.json", include_str!("../steamvr/bindings_holographic_controller.json")),
    ];

    /// The icon SteamVR shows for RSOverlay in its app lists (it had none:
    /// a "?"). The copy running on the headset itself (ARM Linux: the
    /// Steam Frame) gets a headset badge so it can be told apart from the
    /// PC's at a glance (tester). Made by tools/make-headset-icon.py.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    const ICON: &[u8] = include_bytes!("../steamvr/icon-headset.png");
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    const ICON: &[u8] = include_bytes!("../steamvr/icon.png");

    /// SteamVR app key RSOverlay registers under.
    const APP_KEY: &str = "rsoverlay.overlay";

    /// The .vrmanifest that makes RSOverlay a SteamVR overlay app (the
    /// same mechanism XSOverlay uses): SteamVR lists it under startup
    /// overlay apps and launches this exe with `--vr` alongside itself.
    fn app_manifest(exe: &std::path::Path, actions: &std::path::Path) -> String {
        let mut app = serde_json::json!({
            "app_key": APP_KEY,
            "launch_type": "binary",
            "arguments": "--vr",
            "is_dashboard_overlay": true,
            "action_manifest_path": actions.to_string_lossy(),
            "image_path": actions.with_file_name("icon.png").to_string_lossy(),
            "strings": { "en_us": {
                "name": "RSOverlay",
                "description": "Open-source desktop, window and widget overlay for SteamVR"
            } }
        });
        app[binary_path_key(cfg!(windows), cfg!(target_arch = "aarch64"))] = exe.to_string_lossy().into();
        let doc = serde_json::json!({ "source": "builtin", "applications": [app] });
        serde_json::to_string_pretty(&doc).unwrap_or_default()
    }

    /// Write + register the app manifest. Failures only cost auto-launch.
    fn register_with_steamvr(vr: &OpenVr, dir: &std::path::Path, actions: &std::path::Path) {
        let exe = match std::env::current_exe() {
            Ok(p) => p,
            Err(e) => return warn!("auto-launch: can't locate our exe: {e}"),
        };
        let path = dir.join("rsoverlay.vrmanifest");
        if let Err(e) = rsoverlay_core::steamvr::write_if_changed(&path, app_manifest(&exe, actions).as_bytes()) {
            return warn!("auto-launch: writing {}: {e}", path.display());
        }
        match vr.register_app(&path, APP_KEY) {
            Ok(r) if r.newly_installed => info!("registered with SteamVR; auto-launch {}", if r.auto_launch { "on" } else { "off" }),
            Ok(r) => info!("SteamVR app registration refreshed; auto-launch {}", if r.auto_launch { "on" } else { "off (SteamVR › Settings › Startup)" }),
            Err(e) => warn!("auto-launch: SteamVR registration failed: {e}"),
        }
    }

    fn write_manifest(dir: &std::path::Path) -> std::io::Result<std::path::PathBuf> {
        std::fs::create_dir_all(dir)?;
        // Shipped files, with bindings imported from XSOverlay replacing the
        // defaults of their controller type: worked out first, then each
        // file written only if it changed (SteamVR reads them as we start).
        for (name, body) in rsoverlay_core::xso_import::steamvr_files(dir, MANIFEST) {
            rsoverlay_core::steamvr::write_if_changed(&dir.join(name), body.as_bytes())?;
        }
        rsoverlay_core::steamvr::write_if_changed(&dir.join("icon.png"), ICON)?;
        Ok(dir.join("actions.json"))
    }

    pub fn run(
        mut notify: Option<NotifyChannel>,
        rt: Handle,
        config: rsoverlay_core::Config,
        config_path: std::path::PathBuf,
        osc: Option<rsoverlay_osc::OscClient>,
    ) -> Result<()> {
        let vr = OpenVr::init().context("OpenVR init")?;
        let overlay = vr.overlay().context("acquiring IVROverlay")?;
        // RSPlayspace tells us when it pauses its offset for SteamVR's
        // dashboard; windows stay put through it (rsoverlay_openvr::room_pause).
        let mut room_pause = vr.room_pause_reader();
        // Headset brightness / warmth (SteamVR colour gain).
        let gain_store = vr.float_settings().map(super::GainStore);
        let mut headset_seen: Option<(u32, bool, Option<[u32; 3]>)> = None;
        let system = vr
            .system()
            .map_err(|e| warn!("IVRSystem unavailable — no controllers / battery: {e}"))
            .ok();

        // Windows: DX12 (the shared-handle path). Linux: a Vulkan device
        // with the extensions SteamVR asks for (needs OpenVR up already).
        #[cfg(windows)]
        let gpu = pollster::block_on(GpuCtx::new(rsoverlay_core::RuntimeMode::Vr)).context("building wgpu GpuCtx")?;
        #[cfg(not(windows))]
        let gpu = crate::gpu_vulkan::open(&vr).context("building the Vulkan device for SteamVR")?;

        let mut wrist = VrPanel::new(&overlay, &gpu, "rsoverlay.wrist", "RSOverlay Wrist", WRIST_TEX, WRIST_PPP, WRIST_WIDTH_M, 0.0)?;
        let mut dash = VrPanel::new(
            &overlay,
            &gpu,
            "rsoverlay.dashboard",
            "RSOverlay",
            DASH_TEX,
            DASH_PPP,
            DASH_WIDTH_M,
            config.placement.curvature,
        )?;

        let mut dev_view = DevView::default();
        crate::preview::seed_dev_view(&mut dev_view, &config, &crate::preview::TestHooks::default());
        dev_view.updates.supported = crate::UPDATE_CHECKS;
        crate::preview::xso_startup(&mut dev_view);
        info!("elevated: {}", dev_view.elevated);
        dev_view.dock_layout = true;
        // VR mode persists like the desktop modes: edits in the headset
        // survive a restart, hand-edits to config.toml hot-reload.
        let mut persister = crate::preview::ConfigPersister::new(config_path.clone(), config.clone());
        let config_base = config.clone();
        // Preferences shared with the other copy (Steam Frame <-> PC) while
        // the Frame streams the PC (rsoverlay_core::sync).
        let settings_sync = rsoverlay_core::sync::net::Service::start(
            Arc::new(rsoverlay_core::sync_schema::ConfigHub::new(
                &rsoverlay_core::sync_schema::SCHEMA,
                config_path.parent().unwrap_or_else(|| std::path::Path::new(".")),
            )),
            rsoverlay_core::sync::Role::this_build(),
            is_stream_process,
        );
        let mut sync_at = Instant::now();
        let mut sync_frame_headset = false;
        let injector = rsoverlay_input::InputInjector::new().ok();
        // SteamVR Input with XSO-style default bindings; the legacy
        // controller API is the fallback if the manifest can't load.
        let steamvr_dir = config_path.parent().map(|p| p.join("steamvr")).unwrap_or_else(|| "steamvr".into());
        let input = match write_manifest(&steamvr_dir) {
            Ok(path) => {
                register_with_steamvr(&vr, &steamvr_dir, &path);
                vr.input(&path)
            }
                .map_err(|e| warn!("SteamVR Input unavailable ({e}); using legacy controller input"))
                .ok(),
            Err(e) => {
                warn!("writing SteamVR action manifest: {e}");
                None
            }
        };
        if input.is_some() {
            info!("SteamVR Input active — bindings rebindable in SteamVR › Controller Settings › RSOverlay");
        }

        let running = Arc::new(AtomicBool::new(true));
        let r = running.clone();
        rt.spawn(async move {
            if tokio::signal::ctrl_c().await.is_ok() {
                r.store(false, Ordering::SeqCst);
            }
        });

        let mut fps = crate::preview::FpsCounter::new();
        let started = Instant::now();
        let mut last_frame = Instant::now();
        let mut last_battery_poll: Option<Instant> = None;
        let mut last_attach_check: Option<Instant> = None;
        let mut wrist_parent: Option<u32> = None;
        let mut wrist_on: Hand = Hand::Left;
        // Wrist pose relative to its controller; grabbing the wrist edits it.
        let mut wrist_rel = {
            let [x, y, z] = WRIST_OFFSET;
            to_affine(&pose_offset_pitch(x, y, z, WRIST_PITCH_DEG))
        };
        let mut dash_pose: Option<Affine3A> = None;
        // Dashboard docked to a device (head / hand): (device, pose in its
        // space). The compositor carries it; `dash_pose` follows each frame.
        let mut dash_rel: Option<(u32, Affine3A)> = None;
        let mut grab: Option<Grab> = None;
        // Resize handles on window edges: the drag, what each hand's laser
        // is on (window seq + handle, for the hover tick), trigger edges.
        let mut edge_drag: Option<EdgeDrag> = None;
        let mut edge_hover: [Option<(u32, EdgeHandle)>; 2] = [None, None];
        let mut prev_edge_down = [false; 2];
        // Monitor labels ("Q27G4", not "Monitor 0") before any window opens.
        crate::mirror_source::refresh_monitor_names();
        let mut wins: Vec<WinOverlay> = Vec::new();
        let layouts_path = rsoverlay_core::layouts::Layouts::path();
        dev_view.layouts = rsoverlay_core::layouts::Layouts::load(&layouts_path);
        // The favourite layout loads once controllers/HMD are tracked.
        let mut favorite_pending = dev_view.layouts.favorite;
        let mut kb = VrPanel::new(&overlay, &gpu, "rsoverlay.keyboard", "RSOverlay Keyboard", KB_TEX, KB_PPP, KB_WIDTH_M, 0.0)?;
        for (i, h) in [(0, wrist.handle), (1, dash.handle), (2, kb.handle)] {
            let _ = overlay.set_sort_order(h, layer(i));
        }
        // Laser beams: static white strip textures rendered once, tinted
        // and stretched per frame. Sorted above every panel.
        let mut beams = Vec::with_capacity(2);
        for side in ["left", "right"] {
            // 1 m wide, square texels: length / thickness are scales in its
            // transform (vr_logic::beam_transform).
            let mut b = VrPanel::new(&overlay, &gpu, &format!("rsoverlay.beam.{side}"), "RSOverlay Laser", BEAM_TEX, 1.0, 1.0, 0.0)?;
            // Tester: the beam never showed (SteamVR found it where it
            // belongs): its one-time texture was egui's unsettled first
            // frame, nearly transparent.
            b.render_static(&gpu, &overlay, rsoverlay_ui::shell::paint_beam);
            let _ = overlay.set_sort_order(b.handle, 100);
            beams.push(b);
        }
        let mut beam_tint = [[f32::NAN; 4]; 2];
        // Docking outline: shows where a carried window will snap, and
        // flashes when one docks / is unlinked (tester: no indication).
        let mut ghost = VrPanel::new(&overlay, &gpu, "rsoverlay.dockghost", "RSOverlay Dock", (512, 512), 1.0, 1.0, 0.0)?;
        ghost.render_static(&gpu, &overlay, rsoverlay_ui::shell::paint_dock_ghost);
        let _ = overlay.set_sort_order(ghost.handle, 99);
        let mut ghost_tint = [f32::NAN; 4];
        // The resize handle: a small overlay floating outside the window's
        // edge or corner while the laser is in the ring around it.
        let mut grip = VrPanel::new(&overlay, &gpu, "rsoverlay.edgegrip", "RSOverlay Resize Handle", (256, 256), 1.0, EDGE_HANDLE_SIZE_M, 0.0)?;
        grip.render_static(&gpu, &overlay, rsoverlay_ui::shell::paint_resize_handle);
        let _ = overlay.set_sort_order(grip.handle, 99);
        let mut grip_tint = [f32::NAN; 4];
        // (pose, size m, started) of a dock / unlink flash.
        let mut dock_flash: Option<(Affine3A, (f32, f32), f64)> = None;
        let mut snap_was = false;
        // Cursor rings: their own static overlays, placed by transform at
        // the hit (XSO's way). Nothing about the laser is re-rendered per
        // frame: a texture reaches SteamVR a frame or more after a
        // transform, so a ring painted into the beam slid along it whenever
        // the hit distance changed (tester: vertical drift, every panel).
        let mut cursors = Vec::with_capacity(2);
        for side in ["left", "right"] {
            let mut c = VrPanel::new(&overlay, &gpu, &format!("rsoverlay.cursor.{side}"), "RSOverlay Cursor", CURSOR_TEX, 1.0, CURSOR_M, 0.0)?;
            c.render_static(&gpu, &overlay, rsoverlay_ui::shell::paint_cursor_dot);
            let _ = overlay.set_sort_order(c.handle, 101);
            cursors.push(c);
        }
        let mut cursor_tint = [[f32::NAN; 4]; 2];
        // Measurement, logged every 10 s while a laser is on a panel: how
        // far the ring (attached to the controller, drawn by SteamVR with
        // its own pose) sits from the hit we computed (what lights up),
        // estimated with the pose SteamVR last drew; and our loop time.
        let mut meas = (0.0f32, 0.0f32, 0u32, 0.0f32, 0.0f32, 0u32);
        // (work ms sum, work ms max, sleep ms sum, frames that took > 1.5
        // headset frames, measurement's own SteamVR calls ms sum).
        let mut meas_work = (0.0f32, 0.0f32, 0.0f32, 0u32, 0.0f32);
        let mut meas_at = 0.0f64;
        // Fade / pop / click flash, and the last placement (so a laser
        // fades out where it was instead of vanishing). Per hand.
        let mut laser_anim = [LaserAnim::default(); 2];
        // (controller, beam pose, beam length m, cursor pose), poses
        // relative to the controller.
        let mut laser_last: [Option<(u32, Affine3A, f32, Affine3A)>; 2] = [None, None];
        let mut wrist_own_hit_logged = false;
        // What each hand's laser was on last frame (diagnostics).
        let mut laser_on: [Option<usize>; 2] = [None, None];
        let mut prev_trig = [false; 2];
        let mut keyboard = rsoverlay_ui::vrkeyboard::VrKeyboard::default();
        // Restore hands-on state from last session.
        {
            let st = &dev_view.vr_state;
            if let Some(m) = st.wrist_pose {
                wrist_rel = to_affine(&HmdMatrix34_t { m });
            }
            dev_view.vr_wrist_scale = st.wrist_scale();
            wrist.set_width(&overlay, WRIST_WIDTH_M * dev_view.vr_wrist_scale.clamp(0.5, 1.5));
            keyboard.locked_pos = st.kb_pinned;
            keyboard.auto_repeat = st.kb_auto_repeat;
            keyboard.layout = rsoverlay_ui::vrkeyboard::KbLayout::from_flags(st.kb_full, st.kb_minimal);
            keyboard.hide_numpad = st.kb_hide_numpad;
            kb.set_base_tex(&gpu, kb_shape(&keyboard));
            kb.set_width(&overlay, KB_WIDTH_M * kb_factor(kb.base_tex));
            keyboard.vrchat = st.kb_vrchat;
            if let Some(w) = st.dash_width {
                dash.set_width(&overlay, w.clamp(DASH_WIDTH_RANGE.0, DASH_WIDTH_RANGE.1));
            }
            if let Some(w) = st.kb_width {
                kb.set_width(&overlay, w.clamp(KB_WIDTH_RANGE.0, KB_WIDTH_RANGE.1) * kb_factor(kb.base_tex));
            }
            dev_view.dash_pinned = st.dash_pinned;
            if st.dash_pinned {
                dash_pose = st.dash_pose.map(|m| to_affine(&HmdMatrix34_t { m }));
            }
        }
        // Last session: reopened once tracking is up, unless a starred
        // layout is set (that wins). Autosaved every few seconds after.
        let mut session_pending = dev_view
            .layouts
            .last_session
            .clone()
            .filter(|l| favorite_pending.is_none() && dev_view.restore_session && !l.panels.is_empty());
        let mut session_checked = Instant::now();
        let mut kb_pose: Option<Affine3A> = None;
        // Eye height the window layout was made at (first headset pose,
        // then each recenter): a recenter lifts or lowers the layout with you.
        let mut layout_eye_y: Option<f32> = None;
        // The view at the last recenter and where it put each window.
        let mut last_recenter: Option<(Affine3A, Vec<(u32, Affine3A)>)> = None;
        // Keyboard favourites: the list the keyboard shows, and an applied
        // favourite gliding into place.
        let mut kb_favs_seen = rsoverlay_core::kbfav::KbFavourites::default();
        let mut kb_glide: Option<crate::vr_logic::Glide> = None;
        // VR keyboard → RSOverlay's own text fields: events typed this
        // frame go to the panel whose field has focus (1 = dashboard,
        // WIN0.. = widget groups), delivered on its next render.
        let mut typed: Vec<egui::Event> = Vec::new();
        let mut typed_target: Option<usize> = None;
        let mut prev_text_target: Option<usize> = None;
        // VRChat's log, tailed once a second off the main thread: lag-heavy
        // avatars other players load (Settings › Notifications).
        let avatar_alerts = {
            let (tx, rx) = std::sync::mpsc::channel();
            let _ = std::thread::Builder::new().name("rso-vrcwatch".into()).spawn(move || {
                let dirs = rsoverlay_core::vrcwatch::log_dirs();
                let mut follower = rsoverlay_core::vrcwatch::Follower::default();
                loop {
                    for a in follower.poll(&dirs) {
                        info!("heavy avatar: {} ({}) {}", a.player, a.user_id.as_deref().unwrap_or("?"), a.summary());
                        if tx.send(a).is_err() {
                            return;
                        }
                    }
                    std::thread::sleep(Duration::from_secs(1));
                }
            });
            rx
        };
        // The desktop window typed keys go to: (last poll, hwnd, name).
        #[cfg_attr(not(windows), allow(unused_mut))]
        let mut typing_fg: (f64, Option<isize>, Option<String>) = (f64::NEG_INFINITY, None, None);
        let mut win_seq = 0u32;
        let mut next_group = 0u32;
        let mut typing_sounds = rsoverlay_audio::typing::TypingSounds::new();
        // The system mic mute (wrist button, binding, voice typing). A mute
        // a crashed run left behind is undone on its first tick; the hold
        // modes put the mic back when `dev_view` drops at exit.
        dev_view.mic_start();
        let mut mic_down = [false; 2];
        // Voice typing (keyboard mic) and VRChat's mute state for it.
        let mut dictation = crate::dictation::Dictation::new();
        let mute_watch = osc
            .as_ref()
            .map(|_| rsoverlay_osc::watch_mute(&rt, rsoverlay_osc::VRCHAT_OUT_PORT, dev_view.kb_prefs.mute_vrchat));
        crate::mirror_source::restore_shares();
        let mut thumbs = crate::mirror_source::ThumbWorker::spawn();
        // Device icons from the user's SteamVR install (decoded once each).
        let mut device_icons = crate::device_icons::DeviceIcons::default();
        // Focus mode: the window being worked in (by seq).
        let mut focus_win: Option<u32> = None;
        // Were windows open last frame (Focus auto-off when the last closes).
        let mut had_windows = false;
        // Block game input: the panel whose overlay currently carries the
        // input-capture flag.
        let mut capture_on: Option<rsoverlay_openvr::VROverlayHandle_t> = None;
        // Gamepad shortcuts (only polled while enabled).
        let mut gamepads = rsoverlay_input::gamepad::Gamepads::default();
        let mut pad_prev: u16 = 0;
        // SteamVR frame timing (game fps, GPU time, reprojection). Only the
        // layout-verified compositor table is used; None = no VR stats.
        let compositor = vr.compositor().map_err(|e| info!("frame stats unavailable: {e}")).ok();
        let mut last_perf: Option<Instant> = None;
        // Lost monitor captures are made again once a second (owner: after
        // a UAC prompt every desktop window stayed empty).
        let mut capture_retry = Instant::now();
        // Session stats: cable turns, distance walked (raw tracking space,
        // sampled ~30 Hz), dropped / reprojected frames (read with the
        // frame timings above). Fixed-size state, nothing allocated.
        let mut session = rsoverlay_core::session::Session::default();
        // The performance log (only while it's on).
        let mut perf_log = rsoverlay_core::perflog::Recorder::new(rsoverlay_core::perflog::dir(), rsoverlay_ui::perflog::stamp);
        let mut last_head: Option<Instant> = None;
        let mut last_identity: Option<Instant> = None;
        let mut identity_logged = String::new();
        // Headset pixels per radian (auto resolution, Readable size).
        let mut px_per_rad: Option<f32> = None;
        // Head-locked toast panel, shown only while toasts are up.
        let mut toasts = VrPanel::new(&overlay, &gpu, "rsoverlay.toasts", "RSOverlay Notifications", TOAST_TEX, TOAST_PPP, 0.30, 0.0)?;
        let _ = overlay.set_sort_order(toasts.handle, 60);
        let mut toast_place: Option<(f32, f32, f32)> = None;
        let mut tutorial = TutorialShell::default();
        dev_view.toasts_external = true;
        let sounds_dir = rsoverlay_core::config::sounds_dir();
        let mut prev_menu = false;
        // Steady pointer filters, [left, right].
        let mut steady = [RayStabilizer::default(); 2];
        // The PC mouse: yields laser hover while you use it.
        let mut mouse_owner = MouseYield::default();
        let mut mouse_yield_logged = f64::NEG_INFINITY;
        let mut drawn_pose_logged = false;
        let mut predict_ema = 0.0f32;
        let mut kb_hover_logged: Option<String> = None;
        let mut battery_logged = String::new();
        let mut logged_space = -1i32;
        // SteamVR's own laser drives every panel (vr_logic::SteamLaser).
        let mut steam = SteamLaser::default();
        let mut mouse_scales: std::collections::HashMap<rsoverlay_openvr::VROverlayHandle_t, Option<egui::Vec2>> = Default::default();
        let mut steam_logged = (false, false);
        let mut steam_move_logged = f64::NEG_INFINITY;
        // Which way y runs in SteamVR's intersection masks (checked once).
        let mut mask_origin = MaskOrigin::Unknown;
        // Window count last frame (a new one shows the windows).
        let mut prev_win_count = 0usize;
        dev_view.windows_up = true;
        let mut prev_grip = [false; 2];
        let mut seen_hands: Vec<(Hand, u32)> = Vec::new();
        let mut seen_input = [(false, false, false, false, false, false, false); 2];
        let mut frame = 0u64;
        // Average frame work, seconds (pacing).
        let mut work_ema = 0.0f64;
        let mut prof = LoopProfile::new();
        // Streaming from a PC (Steam Link on a Steam Frame): checked once a
        // second; while it runs, this copy steps aside (the PC's RSOverlay
        // is the one in use).
        let mut last_activity = i32::MIN;
        let mut stream_checked: Option<Instant> = None;
        let mut streaming = false;
        info!("VR shell up — wrist on the off hand; double-press left A/X (or the wrist Menu button) shows the dashboard");

        while running.load(Ordering::SeqCst) {
            let frame_start = Instant::now();
            prof.begin();
            // SteamVR is shutting down: leave with it (auto-launched
            // overlays are expected to; a straggler blocks the exit).
            if system.as_ref().is_some_and(|s| s.quit_requested()) {
                info!("SteamVR is quitting; exiting");
                break;
            }
            if stream_checked.is_none_or(|t| t.elapsed() >= Duration::from_secs(1)) {
                stream_checked = Some(Instant::now());
                let now = pc_stream_running();
                if now != streaming {
                    streaming = now;
                    if now {
                        info!("streaming from a PC: hiding until it ends");
                        for p in [&mut wrist, &mut dash, &mut kb, &mut ghost, &mut grip, &mut toasts]
                            .into_iter()
                            .chain(beams.iter_mut())
                            .chain(cursors.iter_mut())
                            .chain(wins.iter_mut().map(|w| &mut w.panel))
                        {
                            p.set_visible(&overlay, false);
                        }
                        if let Some(h) = capture_on.take() {
                            let _ = overlay.set_input_capture(h, false);
                        }
                    } else {
                        info!("streaming ended: back");
                        // Floating windows are shown once when made; the
                        // rest re-apply their visibility every frame.
                        for w in wins.iter_mut() {
                            w.panel.set_visible(&overlay, true);
                        }
                    }
                }
            }
            if sync_at.elapsed() >= Duration::from_millis(250) {
                sync_at = Instant::now();
                let mut cfg = crate::preview::config_from_dev_view(&dev_view, &config_base);
                settings_sync.set_context(rsoverlay_core::sync::net::Wants {
                    enabled: cfg.sync.enabled,
                    streaming,
                    frame_headset: sync_frame_headset,
                });
                // The peer's changes come in through the same path as a
                // hand-edited config.toml, and are saved right away (also
                // while hidden for the stream).
                if settings_sync.hub().exchange(&mut cfg) {
                    crate::preview::seed_dev_view(&mut dev_view, &cfg, &crate::preview::TestHooks::default());
                    persister.tick(&crate::preview::config_from_dev_view(&dev_view, &config_base));
                }
                dev_view.sync_line = settings_sync.status_line();
            }
            if streaming {
                // Hidden for the stream, but settings taken from the PC
                // copy still get written (the debounce needs ticks).
                persister.tick(&crate::preview::config_from_dev_view(&dev_view, &config_base));
                std::thread::sleep(Duration::from_millis(200));
                continue;
            }
            frame = frame.wrapping_add(1);
            dev_view.frame = frame;
            dev_view.last_fps = fps.tick();
            let dt = last_frame.elapsed().as_secs_f32();
            last_frame = Instant::now();
            let time = started.elapsed().as_secs_f64();

            if let Some(sys) = &system {
                if last_battery_poll.is_none_or(|t| t.elapsed() >= BATTERY_POLL) {
                    last_battery_poll = Some(Instant::now());
                    let use_icons = dev_view.steamvr_icons;
                    let devices = sys.batteries();
                    // What SteamVR reports, logged on change (tester: the
                    // charging mark only showed at 100 %).
                    let summary: String = devices.iter().map(|d| if d.unknown { format!("{} ?% ", d.index) } else { format!("{} {:.0}%{} ", d.index, d.fraction * 100.0, if d.charging { " charging" } else { "" }) }).collect();
                    if summary != battery_logged {
                        info!("batteries (SteamVR): {summary}");
                        battery_logged = summary;
                    }
                    let readings = devices
                        .iter()
                        .map(|d| BatteryReading {
                            icon: if use_icons { device_icons.for_device(d.icon.as_deref(), d.resource_root.as_deref()) } else { None },
                            ..reading(d)
                        })
                        .collect();
                    dev_view.set_batteries(readings);

                }
            }

            prof.mark("battery");
            // ── Wrist parenting: the non-dominant hand; re-resolved each
            // second (late controllers, handedness switched in Settings).
            let want_hand = if dev_view.vr_left_handed { Hand::Right } else { Hand::Left };
            if want_hand != wrist_on {
                wrist_on = want_hand;
                wrist_parent = None;
                last_attach_check = None;
                // Mirror the mount across the controller's YZ plane.
                wrist_rel.translation.x = -wrist_rel.translation.x;
            }
            if last_attach_check.is_none_or(|t| t.elapsed() >= ATTACH_POLL) {
                last_attach_check = Some(Instant::now());
                let target = system.as_ref().and_then(|s| s.hand_index(wrist_on));
                if target != wrist_parent {
                    if let Some(dev) = target {
                        match overlay.set_transform_device_relative(wrist.handle, dev, &from_affine(&wrist_rel)) {
                            Ok(()) => info!("wrist attached to {wrist_on:?} controller (device {dev})"),
                            Err(e) => warn!("wrist attach: {e:#}"),
                        }
                    }
                    wrist_parent = target;
                }
            }
            // Settings › VR › Hide wrist toolbar applies immediately.
            wrist.set_visible(&overlay, wrist_parent.is_some() && !dev_view.vr_hide_wrist);

            prof.mark("wrist attach");
            // Poses predicted to when this frame reaches the eyes: the
            // time the compositor draws the controller-parented beam and
            // cursor at, so the laser clicks exactly where it's drawn
            // (SteamVR's own keyboard does the same).
            // Smoothed: the raw value jumped 13-41 ms frame to frame (our
            // phase against vsync), making the laser land a little ahead
            // one frame and behind the next on fast sweeps.
            let raw_predict = system.as_ref().map_or(0.0, |s| s.seconds_to_photons());
            predict_ema = if predict_ema == 0.0 { raw_predict } else { predict_ema * 0.95 + raw_predict * 0.05 };
            let predict = predict_ema;
            if let Some(p) = mouse_owner.observe(rsoverlay_capture::window::cursor_pos(), time) {
                if time - mouse_yield_logged >= 10.0 {
                    info!("mouse moved to {p:?} without the laser: hover leaves it alone for {MOUSE_YIELD_S} s");
                    mouse_yield_logged = time;
                }
            }
            // Before any pose is read: the room pause changes what they mean.
            if let Some(r) = room_pause.as_mut() {
                r.poll(&overlay);
            }
            let (hmd, mut controllers) = system.as_ref().map(|s| s.tracking(predict)).unwrap_or_default();
            // Buttons/axes from SteamVR Input (user's bindings), poses
            // from the tracking API. [left, right].
            let actions = input.as_ref().map(|i| i.poll(predict));
            // Diagnostics (hot-swapping controllers): which device is in
            // each hand, and every button change SteamVR Input gives us.
            let hands_now: Vec<(Hand, u32)> = controllers.iter().map(|c| (c.hand, c.index)).collect();
            if hands_now != seen_hands {
                for &(hand, idx) in &hands_now {
                    let model = system.as_ref().and_then(|s| s.model_name(idx)).unwrap_or_default();
                    info!("controller {hand:?}: device {idx} \"{model}\"");
                }
                if hands_now.is_empty() {
                    info!("controllers: none tracked");
                }
                seen_hands = hands_now;
            }
            if let Some(a) = &actions {
                for (s, h) in a.iter().enumerate() {
                    let state = (h.click, h.grab, h.right_mod, h.middle_mod, h.right_click, h.middle_click, h.aim.is_some());
                    // Debug only: a resting thumb flips the modifier
                    // touches several times a second (a quarter of the log).
                    if state != seen_input[s] {
                        tracing::debug!(
                            "input {}: click {} grab {} right-mod {} middle-mod {} right-click {} middle-click {} aim-pose {}",
                            if s == 0 { "left" } else { "right" },
                            state.0, state.1, state.2, state.3, state.4, state.5, state.6
                        );
                        seen_input[s] = state;
                    }
                }
            }
            let mut mods = [(false, false); 2];
            // Dedicated right / middle click buttons (pressed = clicking).
            let mut direct = [(false, false); 2];
            let mut toggle_edit = false;
            // Mic binding: its level drives toggle / push-to-talk; the hand
            // whose button just changed gets the haptic tick below.
            let mut mic_changed: Option<Hand> = None;
            if let Some(a) = &actions {
                for hand in [Hand::Left, Hand::Right] {
                    let down = a[hand_slot(hand)].mic;
                    if down != mic_down[hand_slot(hand)] {
                        mic_down[hand_slot(hand)] = down;
                        mic_changed = Some(hand);
                    }
                }
                dev_view.mic_set_held(mic_down.iter().any(|d| *d));
                for c in controllers.iter_mut() {
                    let h = &a[hand_slot(c.hand)];
                    // Clicks at the Click point of the pull (or the
                    // trigger's hardware click), like XSOverlay.
                    c.trigger = trigger_value(h.trigger, h.click, dev_view.pointer.click_point);
                    c.grip = h.grab;
                    c.stick = h.stick;
                    c.menu = false;
                    mods[hand_slot(c.hand)] = (h.right_mod, h.middle_mod);
                    direct[hand_slot(c.hand)] = (h.right_click, h.middle_click);
                    // Aim from SteamVR's tip pose: the intended pointing
                    // direction per controller model (raw pose points
                    // noticeably off on Index).
                    if let Some(aim) = h.aim {
                        let (o, d) = rsoverlay_openvr::ray_from_pose(&aim);
                        c.origin = o;
                        c.dir = d;
                    }
                }
                toggle_edit = a.iter().any(|h| h.toggle_edit);
                // Show / hide windows binding: what the wrist's Windows
                // button does (tester asked for a key for it).
                if a.iter().any(|h| h.toggle_windows) {
                    dev_view.toggle_windows();
                }
            }

            prof.mark("poses+input");
            // ── Summon / dismiss: left B / menu button edge.
            // User laser-angle fine-tune: pitch the ray about the
            // controller's right axis.
            if dev_view.vr_laser_angle.abs() > 0.01 {
                for c in controllers.iter_mut() {
                    let right = to_affine(&c.pose).matrix3.x_axis;
                    let rot = glam::Quat::from_axis_angle(glam::Vec3::from(right), dev_view.vr_laser_angle.to_radians());
                    let d = rot * glam::Vec3::from(c.dir);
                    c.dir = d.into();
                }
            }

            // Aim from the controller pose SteamVR last *drew* with (its
            // beam / controller model), not our own prediction: tester saw
            // the hit (cursor) off the drawn beam, worst moving up / down,
            // while our prediction jumped 13-41 ms frame to frame. The
            // pointing offset (tip vs body) is kept, carried onto it.
            // Off: with the laser placed in the world along our own ray,
            // aiming from where the controller will be at photon time
            // (the prediction above) lines it up with the hand; the last
            // drawn pose is a frame behind it (tester: drift up / down).
            const AIM_FROM_DRAWN_POSE: bool = false;
            if let (true, Some(comp), Some(sys)) = (AIM_FROM_DRAWN_POSE, compositor.as_ref(), system.as_ref()) {
                // The game's tracking space may not be standing (tester:
                // the further from the playspace centre, the further the
                // hit drifted off the beam): bring its poses into ours.
                let space = comp.tracking_space();
                if space != logged_space {
                    logged_space = space;
                    info!("laser: game tracking space {space} (0 seated, 1 standing, 2 raw)");
                }
                let to_standing = to_affine(&sys.space_to_standing(space));
                for c in controllers.iter_mut() {
                    if let Some(drawn) = comp.last_render_pose(c.index) {
                        let to_local = to_affine(&c.pose).inverse();
                        let drawn_a = to_standing * to_affine(&drawn);
                        let drawn = from_affine(&drawn_a);
                        let o = drawn_a.transform_point3a(to_local.transform_point3a(Vec3A::from(c.origin)));
                        let d = drawn_a.transform_vector3a(to_local.transform_vector3a(Vec3A::from(c.dir))).normalize_or_zero();
                        c.origin = o.into();
                        c.dir = d.into();
                        c.pose = drawn;
                        if !drawn_pose_logged {
                            drawn_pose_logged = true;
                            info!("laser: aiming from SteamVR's last drawn controller pose");
                        }
                    }
                }
            }

            // Steady pointer (Accessibility): the ray itself is smoothed,
            // so beam, cursor, keyboard and clicks agree.
            for c in controllers.iter_mut() {
                let s = hand_slot(c.hand);
                let (o, d) = steady[s].step(Vec3A::from(c.origin), Vec3A::from(c.dir), dev_view.cursor_smoothing, dt);
                c.origin = o.into();
                c.dir = d.into();
            }

            // Show/hide the dashboard: XSO's double-press left A / X via
            // SteamVR Input; legacy fallback = off-hand menu button.
            let menu_now = controllers.iter().any(|c| c.hand == wrist_on && c.menu);
            let mut toggle_dash = toggle_edit || (menu_now && !prev_menu);
            prev_menu = menu_now;

            if let Some((d, rel)) = dash_rel {
                if let Some(p) = device_pose(d, hmd.as_ref(), &controllers) {
                    dash_pose = Some(p * rel);
                }
            }

            prof.mark("aim");
            // ── View-angle auto-hide (XSO behaviour) for every panel; a
            // panel being grabbed never fades.
            // SteamVR's own menu open: everything of ours steps aside.
            let steamvr_menu = dev_view.vr_hide_with_steamvr && overlay.is_dashboard_visible();
            if steamvr_menu && grab.is_some() {
                grab = None;
            }
            // Windows button: independent of the dashboard; a newly
            // opened window brings them back up.
            dev_view.dashboard_open = dash.visible;
            dev_view.windows_up = windows_up_after(dev_view.windows_up, prev_win_count, wins.len());
            prev_win_count = wins.len();
            if let Some(h) = hmd.as_ref().map(to_affine) {
                let clip = dev_view.vr_clip_angle;
                let grabbed = grab.as_ref().map(|g| g.panel);
                let wrist_world = wrist_parent
                    .and_then(|d| device_pose(d, hmd.as_ref(), &controllers))
                    .map(|p| p * wrist_rel);
                let up = !steamvr_menu;
                wrist.update_fade(up && (grabbed == Some(0) || wrist_world.is_some_and(|w| in_view(&h, &w, clip))), dt);
                dash.update_fade(up && (grabbed == Some(1) || dash_pose.is_some_and(|p| in_view(&h, &p, clip))), dt);
                kb.update_fade(up && (grabbed == Some(2) || kb_pose.is_some_and(|p| in_view(&h, &p, clip))), dt);
                for (k, w) in wins.iter_mut().enumerate() {
                    let p = win_world(w, hmd.as_ref(), &controllers);
                    w.panel.update_fade(window_shown(steamvr_menu, dev_view.windows_up, w.pinned, grabbed == Some(k + WIN0), in_view(&h, &p, clip)), dt);
                }
            }

            prof.mark("fade");
            // ── Laser routing: each hand's ray goes to the nearest panel.
            // Panels: 0 = wrist (never the left hand — it wears it),
            // 1 = dashboard, 2.. = window overlays.
            let n = WIN0 + wins.len();
            let mut samples: Vec<Vec<HandSample>> = (0..n).map(|_| Vec::new()).collect();
            let mut hit_by: Vec<[bool; 2]> = vec![[false; 2]; n];
            // Per hand: nearest panel + hit distance (for grab start).
            let mut hand_hit: [Option<(usize, f32)>; 2] = [None, None];
            let mut hand_uv: [Option<[f32; 2]>; 2] = [None, None];
            // The tutorial card, when a laser is on it (uv, distance).
            let mut tut_hit: [Option<([f32; 2], f32)>; 2] = [None, None];
            for c in &controllers {
                let hand = match c.hand {
                    Hand::Left => laser::Hand::Left,
                    Hand::Right => laser::Hand::Right,
                };
                let target = |i: usize| -> (rsoverlay_openvr::VROverlayHandle_t, bool, egui::Vec2) {
                    match i {
                        0 => (wrist.handle, wrist.interactive() && c.hand != wrist_on, wrist.points),
                        1 => (dash.handle, dash.interactive(), dash.points),
                        2 => (kb.handle, kb.interactive(), kb.points),
                        k => (wins[k - WIN0].panel.handle, wins[k - WIN0].panel.interactive(), wins[k - WIN0].panel.points),
                    }
                };
                let mut best: Option<(usize, [f32; 2], f32)> = None;
                for i in 0..n {
                    let (h, visible, _) = target(i);
                    if !visible {
                        continue;
                    }
                    let (_, _, pts) = target(i);
                    let mut hit = overlay.intersect(h, c.origin, c.dir).and_then(|(uv, d)| fix_square_uv(uv, (pts.x, pts.y)).map(|uv| (uv, d)));
                    // The wrist rides a controller: also test it with our
                    // own ray-vs-quad math at the pose we mount it at, so
                    // a missed SteamVR intersection can't make it dead.
                    if hit.is_none() && i == 0 {
                        if let Some(p) = wrist_parent.and_then(|d| device_pose(d, hmd.as_ref(), &controllers)) {
                            let quad = SimOverlay { pose: p * wrist_rel, width: wrist.width_m, aspect: wrist.tex.1 as f32 / wrist.tex.0 as f32 };
                            hit = quad.intersect(Vec3A::from(c.origin), Vec3A::from(c.dir).normalize_or_zero());
                            if hit.is_some() && !wrist_own_hit_logged {
                                wrist_own_hit_logged = true;
                                warn!("wrist: SteamVR's intersection missed where the wrist is; using our own hit test");
                            }
                        }
                    }
                    // Only what the panel drew catches the laser (its
                    // margins / gaps pass through to what's behind).
                    let drawn = match i {
                        0 => &wrist.hits,
                        1 => &dash.hits,
                        2 => &kb.hits,
                        k => &wins[k - WIN0].panel.hits,
                    };
                    let hit = hit.filter(|(uv, _)| {
                        let p = LaserInput::uv_to_points(*uv, pts);
                        hit_allowed(drawn, (p.x, p.y))
                    });
                    if let Some((uv, d)) = hit {
                        if best.is_none_or(|b| hit_beats((i, d), (b.0, b.2))) {
                            best = Some((i, uv, d));
                        }
                    }
                }
                // The tutorial card takes the laser when it's the nearest
                // thing, so a click on it never reaches a panel behind it.
                if let Some((uv, d)) = tutorial.hit(&overlay, c) {
                    if best.is_none_or(|b| d <= b.2) {
                        best = None;
                        tut_hit[hand_slot(c.hand)] = Some((uv, d));
                    }
                }
                hand_hit[hand_slot(c.hand)] = best.map(|b| (b.0, b.2));
                hand_uv[hand_slot(c.hand)] = best.map(|b| b.1);
                // Diagnostics: where a keyboard press lands (panel points).
                let s = hand_slot(c.hand);
                let pressed = c.trigger > 0.5;
                if pressed && !prev_trig[s] {
                    if let Some((2, uv, d)) = best {
                        let p = LaserInput::uv_to_points(uv, kb.points);
                        debug!("keyboard press {:?}: uv ({:.3},{:.3}) d {d:.3} → ({:.0},{:.0}) pt of {:.0}x{:.0}", c.hand, uv[0], uv[1], p.x, p.y, kb.points.x, kb.points.y);
                    }
                }
                prev_trig[s] = pressed;
                // Diagnostics: what each laser is on, logged on change,
                // with the wrist / dashboard state (tester: no beam on
                // either).
                let now_on = best.map(|b| b.0);
                if now_on != laser_on[hand_slot(c.hand)] {
                    laser_on[hand_slot(c.hand)] = now_on;
                    let name = match now_on {
                        None => "nothing".to_string(),
                        Some(0) => "wrist".into(),
                        Some(1) => "dashboard".into(),
                        Some(2) => "keyboard".into(),
                        Some(k) => format!("window {}", k - WIN0 + 1),
                    };
                    // Geometry check: SteamVR's hit vs our own on the panel
                    // we placed, and where the cursor lands relative to its
                    // surface (+ = in front, toward you).
                    let panel_pose = match now_on {
                        Some(0) => wrist_parent.and_then(|d| device_pose(d, hmd.as_ref(), &controllers)).map(|p| (p * wrist_rel, wrist.width_m, wrist.tex)),
                        Some(1) => dash_pose.map(|p| (p, dash.width_m, dash.tex)),
                        Some(2) => kb_pose.map(|p| (p, kb.width_m, kb.tex)),
                        _ => None,
                    };
                    let geo = match (panel_pose, best, hmd.as_ref().map(|h| to_affine(h).translation)) {
                        (Some((p, w, tex)), Some((_, uv, d)), Some(e)) => {
                            let quad = SimOverlay { pose: p, width: w, aspect: tex.1 as f32 / tex.0 as f32 };
                            let ours = quad.intersect(Vec3A::from(c.origin), Vec3A::from(c.dir).normalize_or_zero());
                            let cur = cursor_pose(Vec3A::from(c.origin), Vec3A::from(c.dir), d, e).translation;
                            let front = (cur - p.translation).dot(p.matrix3.z_axis);
                            format!(
                                " | steamvr uv ({:.3},{:.3}) d {d:.3}; ours {:?}; cursor {:+.4} m off the surface",
                                uv[0], uv[1],
                                ours.map(|(u, dd)| format!("uv ({:.3},{:.3}) d {dd:.3}", u[0], u[1])),
                                front
                            )
                        }
                        _ => String::new(),
                    };
                    debug!(
                        "laser {:?} → {name} (wrist shown {} fade {:.2}; dashboard shown {} fade {:.2}){geo}",
                        c.hand, wrist.visible, wrist.fade, dash.visible, dash.fade
                    );
                }
                for (i, list) in samples.iter_mut().enumerate() {
                    let hit = best.filter(|b| b.0 == i).map(|b| LaserInput::uv_to_points(b.1, target(i).2));
                    hit_by[i][hand_slot(c.hand)] = hit.is_some();
                    let (rm, mm) = mods[hand_slot(c.hand)];
                    let (trigger, button) = match direct[hand_slot(c.hand)] {
                        // A dedicated button clicks on its own.
                        (true, _) => (1.0, egui::PointerButton::Secondary),
                        (_, true) => (1.0, egui::PointerButton::Middle),
                        _ if rm => (c.trigger, egui::PointerButton::Secondary),
                        _ if mm => (c.trigger, egui::PointerButton::Middle),
                        _ => (c.trigger, egui::PointerButton::Primary),
                    };
                    list.push(HandSample { hand, hit, trigger, stick_x: c.stick[0], stick_y: c.stick[1], button });
                }
            }
            prof.mark("route");
            // ── Resize handles on panel edges (windows, dashboard, keyboard).
            // The laser near a panel's rim shows a handle; the trigger on it
            // drags the panel's size (the click never reaches the mirrored
            // window). Panel index: 1 dashboard, 2 keyboard, WIN0+ windows.
            let mut edge_ui: Vec<Option<(EdgeHandle, bool)>> = vec![None; WIN0 + wins.len()];
            let mut edge_hud: Option<(usize, rsoverlay_ui::shell::GrabHud)> = None;
            if !dev_view.pointer.edge_resize {
                edge_drag = None;
                edge_hover = [None, None];
            }
            for c in controllers.iter().filter(|_| dev_view.pointer.edge_resize) {
                let s = hand_slot(c.hand);
                let lhand = if c.hand == Hand::Left { laser::Hand::Left } else { laser::Hand::Right };
                let down = c.trigger > 0.5;
                let rising = down && !prev_edge_down[s];
                prev_edge_down[s] = down;
                let (origin, dir) = (Vec3A::from(c.origin), Vec3A::from(c.dir).normalize_or_zero());
                // The hand's drag: follow the laser while the trigger holds.
                if let Some(d) = edge_drag.as_ref().filter(|d| d.hand == c.hand) {
                    let idx = match d.seq {
                        DASH_KEY => Some(1),
                        KB_KEY => Some(2),
                        q => wins.iter().position(|w| w.seq == q).map(|k| k + WIN0),
                    };
                    let geo = idx.and_then(|i| match i {
                        1 => dash_pose.map(|p| (p, dash.size_m())),
                        2 => kb_pose.map(|p| (p, kb.size_m())),
                        _ => Some((win_world(&wins[i - WIN0], hmd.as_ref(), &controllers), wins[i - WIN0].size_m())),
                    });
                    let local = geo.and_then(|(p, _)| ray_panel_local(&p, origin, dir));
                    let (Some(i), Some((pose, size)), true) = (idx, geo, down) else {
                        // Released (or the panel closed): done, with a tick.
                        edge_drag = None;
                        if let Some(i) = &input {
                            i.haptic(c.hand, GRAB_HAPTIC_S, 0.6 * dev_view.pointer.haptics);
                        }
                        continue;
                    };
                    let mut shown_w = size.0;
                    if let Some(l) = local {
                        let target = (l.0 - d.off.0 * size.0, l.1 - d.off.1 * size.0);
                        let range = match i {
                            1 => DASH_WIDTH_RANGE,
                            2 => (KB_WIDTH_RANGE.0 * kb_factor(kb.base_tex), KB_WIDTH_RANGE.1 * kb_factor(kb.base_tex)),
                            _ => PANEL_WIDTH,
                        };
                        let new_w = edge_resize_width(d.handle, size, target, range);
                        shown_w = new_w;
                        let np = edge_resized_pose(&pose, d.handle, size, new_w / size.0);
                        match i {
                            1 => {
                                dash.set_width(&overlay, new_w);
                                dash_pose = Some(np);
                                match dash_rel {
                                    Some((dev, _)) => {
                                        if let Some(dp) = device_pose(dev, hmd.as_ref(), &controllers) {
                                            let rel = dp.inverse() * np;
                                            dash_rel = Some((dev, rel));
                                            let _ = overlay.set_transform_device_relative(dash.handle, dev, &from_affine(&rel));
                                        }
                                    }
                                    None => {
                                        let _ = overlay.set_transform_absolute(dash.handle, &from_affine(&np));
                                    }
                                }
                            }
                            2 => {
                                kb_glide = None;
                                kb.set_width(&overlay, new_w);
                                kb_pose = Some(np);
                                let _ = overlay.set_transform_absolute(kb.handle, &from_affine(&np));
                            }
                            _ => {
                                let w = &mut wins[i - WIN0];
                                w.panel.set_width(&overlay, new_w);
                                match w.rel {
                                    Some((dev, _)) => {
                                        if let Some(dp) = device_pose(dev, hmd.as_ref(), &controllers) {
                                            let rel = dp.inverse() * np;
                                            w.rel = Some((dev, rel));
                                            let _ = overlay.set_transform_device_relative(w.panel.handle, dev, &from_affine(&rel));
                                        }
                                    }
                                    None => {
                                        w.world = np;
                                        let _ = overlay.set_transform_absolute(w.panel.handle, &from_affine(&np));
                                    }
                                }
                                let nsize = w.size_m();
                                let wp = win_world(w, hmd.as_ref(), &controllers);
                                for (seq, rel) in &d.followers {
                                    if let Some(f) = wins.iter_mut().find(|f| f.seq == *seq) {
                                        f.world = wp * push_follower(*rel, d.size0, nsize);
                                        let _ = overlay.set_transform_absolute(f.panel.handle, &from_affine(&f.world));
                                    }
                                }
                            }
                        }
                    }
                    edge_ui[i] = Some((d.handle, true));
                    edge_hud = Some((i, rsoverlay_ui::shell::GrabHud { width_m: shown_w, dist_m: 0.0, resizing: true }));
                    // No clicks anywhere while the handle is held.
                    for list in samples.iter_mut() {
                        for sm in list.iter_mut().filter(|sm| sm.hand == lhand) {
                            sm.trigger = 0.0;
                            sm.hit = None;
                        }
                    }
                    continue;
                }
                // Otherwise: is the laser on a handle? (Our own ray-vs-plane
                // at the panel's current pose; the handle ring lies just
                // outside the quad, so nothing on the panel itself, its
                // toolbar and X included, is ever a handle.)
                let mut found: Option<EdgeFound> = None;
                if grab.as_ref().is_none_or(|g| g.hand != c.hand) {
                    let mut cands: Vec<(usize, Affine3A, (f32, f32))> = Vec::new();
                    if dash.interactive() {
                        cands.extend(dash_pose.map(|p| (1, p, dash.size_m())));
                    }
                    // A pinned keyboard can't be moved, so not resized either.
                    if kb.interactive() && !keyboard.locked_pos {
                        cands.extend(kb_pose.map(|p| (2, p, kb.size_m())));
                    }
                    for (k, w) in wins.iter().enumerate().filter(|(_, w)| w.panel.interactive()) {
                        cands.push((k + WIN0, win_world(w, hmd.as_ref(), &controllers), w.size_m()));
                    }
                    for (i, pose, size) in cands {
                        let Some(local) = ray_panel_local(&pose, origin, dir) else { continue };
                        let d = (pose.translation - origin).dot(pose.matrix3.z_axis).abs() / dir.dot(pose.matrix3.z_axis).abs().max(1e-6);
                        // Something on the beam at or before this plane
                        // (a neighbouring window, a panel in front) keeps
                        // the laser.
                        if hand_hit[s].is_some_and(|(hi, hd)| hi != i && hd < d + 0.01) || found.is_some_and(|f| f.3 <= d) {
                            continue;
                        }
                        if let Some(h) = edge_handle_at(local, size) {
                            found = Some((i, h, local, d, pose, size));
                        }
                    }
                }
                let now = found.map(|f| {
                    let key = match f.0 {
                        1 => DASH_KEY,
                        2 => KB_KEY,
                        i => wins[i - WIN0].seq,
                    };
                    (key, f.1)
                });
                if now != edge_hover[s] {
                    if now.is_some() {
                        if let Some(i) = &input {
                            i.haptic(c.hand, 0.008, 0.3 * dev_view.pointer.haptics);
                        }
                    }
                    edge_hover[s] = now;
                }
                if let (Some((i, h, local, _, pose, size)), Some((key, _))) = (found, now) {
                    let rim = edge_handle_point(h, size);
                    let start = rising && edge_drag.is_none();
                    edge_ui[i] = Some((h, start));
                    if start {
                        // Edge-docked neighbours ride along, as in a grab.
                        let followers = match i.checked_sub(WIN0).and_then(|k| wins[k].group) {
                            Some(g) => wins
                                .iter()
                                .filter(|f| f.seq != key && f.group == Some(g) && f.attach == Attach::World)
                                .map(|f| (f.seq, pose.inverse() * f.world))
                                .collect(),
                            None => Vec::new(),
                        };
                        edge_drag = Some(EdgeDrag {
                            hand: c.hand,
                            seq: key,
                            handle: h,
                            off: ((local.0 - rim.0) / size.0, (local.1 - rim.1) / size.0),
                            followers,
                            size0: size,
                        });
                        if let Some(i) = &input {
                            i.haptic(c.hand, GRAB_HAPTIC_S, 0.6 * dev_view.pointer.haptics);
                        }
                        info!("edge resize: panel {key} {:?}", (h.hx, h.hy));
                        for list in samples.iter_mut() {
                            for sm in list.iter_mut().filter(|sm| sm.hand == lhand) {
                                sm.trigger = 0.0;
                                sm.hit = None;
                            }
                        }
                    }
                }
            }
            // The handle overlay: outside the hovered / dragged panel's
            // edge or corner, turned along the resize, white; accent while
            // held. Hidden when no hand is on a handle.
            {
                let shown = edge_ui.iter().enumerate().find_map(|(i, e)| e.map(|(h, pressed)| (i, h, pressed)));
                let geo = shown.and_then(|(i, ..)| match i {
                    1 => dash_pose.map(|p| (p, dash.size_m())),
                    2 => kb_pose.map(|p| (p, kb.size_m())),
                    _ => Some((win_world(&wins[i - WIN0], hmd.as_ref(), &controllers), wins[i - WIN0].size_m())),
                });
                match (shown, geo) {
                    (Some((_, h, pressed)), Some((pose, size))) => {
                        let (x, y) = edge_handle_draw_point(h, size);
                        let turn = Affine3A::from_rotation_z(edge_handle_angle(h));
                        let at = Affine3A { translation: pose.transform_point3a(Vec3A::new(x, y, 0.004)), ..pose * turn };
                        let _ = overlay.set_transform_absolute(grip.handle, &from_affine(&at));
                        let a = dev_view.effective_accent();
                        let t = if pressed {
                            [a.r() as f32 / 255.0, a.g() as f32 / 255.0, a.b() as f32 / 255.0, 1.0]
                        } else {
                            [1.0; 4]
                        };
                        if t.iter().zip(grip_tint).any(|(x, y)| (x - y).abs() > 0.01 || y.is_nan()) {
                            let _ = overlay.set_color(grip.handle, [t[0], t[1], t[2]]);
                            let _ = overlay.set_alpha(grip.handle, t[3]);
                            grip_tint = t;
                        }
                        if !grip.visible {
                            grip.resubmit(&overlay);
                        }
                        grip.set_visible(&overlay, true);
                    }
                    _ => grip.set_visible(&overlay, false),
                }
            }
            // ── SteamVR's laser: our ray only starts it (first reach of a
            // panel); SteamVR then draws the beam + dot, decides the hit
            // and sends mouse events, which replace our samples below.
            // (handle, size, takes the laser): only panels you can see and
            // use; a faded / hidden one still "shown" in SteamVR was an
            // invisible wall in front of the windows (tester).
            let panel_handles: Vec<(usize, rsoverlay_openvr::VROverlayHandle_t, egui::Vec2, bool)> = [
                (0, wrist.handle, wrist.points, wrist.interactive()),
                (1, dash.handle, dash.points, dash.interactive()),
                (2, kb.handle, kb.points, kb.interactive()),
            ]
            .into_iter()
            .chain(wins.iter().enumerate().map(|(k, w)| (k + WIN0, w.panel.handle, w.panel.points, w.panel.interactive())))
            .collect();
            let use_steam = dev_view.pointer.steamvr_laser;
            for &(_, h, pts, on) in &panel_handles {
                let want = (on && use_steam).then_some(pts);
                if mouse_scales.get(&h).copied() != Some(want) {
                    mouse_scales.insert(h, want);
                    let r = match want {
                        Some(p) => overlay.set_mouse_input(h, p.x, p.y),
                        None => overlay.set_mouse_off(h),
                    };
                    if let Err(e) = r {
                        warn!("SteamVR laser input: {e:#}");
                    }
                }
            }
            let mut steam_events: Vec<(usize, usize, LaserEv)> = Vec::new();
            for &(i, h, pts, _) in &panel_handles {
                for e in overlay.mouse_events(h, pts.y) {
                    let hand = controllers.iter().find(|c| c.index == e.device).map_or(1, |c| hand_slot(c.hand));
                    let ev = match e.kind {
                        rsoverlay_openvr::MouseKind::Move => LaserEv::Move(e.x, e.y),
                        rsoverlay_openvr::MouseKind::Down => LaserEv::Down(e.x, e.y, e.button.max(1)),
                        rsoverlay_openvr::MouseKind::Up => LaserEv::Up,
                        rsoverlay_openvr::MouseKind::Enter => LaserEv::Enter,
                        rsoverlay_openvr::MouseKind::Leave => LaserEv::Leave,
                        rsoverlay_openvr::MouseKind::Scroll(x, y) => LaserEv::Scroll(x, y),
                    };
                    steam_events.push((i, hand, ev));
                }
            }
            let ray_panel = hand_hit[1].or(hand_hit[0]).map(|(i, _)| i).filter(|_| use_steam);
            // Diagnostics: SteamVR's mouse position next to our ray's hit
            // on the same panel (tester: clicks miss, keyboard off).
            for &(i, hand, ev) in &steam_events {
                let ours = samples.get(i).and_then(|l| l.iter().find_map(|s| s.hit));
                let size = panel_handles.iter().find(|p| p.0 == i).map(|p| p.2);
                let log_it = !matches!(ev, LaserEv::Move(..)) || time - steam_move_logged >= 0.5;
                if log_it {
                    if matches!(ev, LaserEv::Move(..)) {
                        steam_move_logged = time;
                    }
                    info!("steamvr mouse panel {i} hand {hand}: {ev:?}; our ray at {ours:?}; panel size {size:?}");
                }
            }
            let sf = if use_steam { steam.step(ray_panel, &steam_events, time) } else { steam.off() };
            if sf.engaged && !steam_events.is_empty() && !steam_logged.0 {
                steam_logged.0 = true;
                info!("pointing: on SteamVR's laser");
            }
            if ray_panel.is_some() && !sf.engaged && !steam_logged.1 && time > 5.0 {
                steam_logged.1 = true;
                warn!("pointing: SteamVR's laser didn't answer (or left at an edge); RSOverlay's laser for now");
            }
            if sf.engaged {
                let hand = if sf.hand == 0 { laser::Hand::Left } else { laser::Hand::Right };
                let button = match sf.down {
                    Some(2) => egui::PointerButton::Secondary,
                    Some(4) => egui::PointerButton::Middle,
                    _ => egui::PointerButton::Primary,
                };
                // Smooth-scroll deltas → the stick the panels already
                // scroll with.
                let stick = |v: f32| (v * 4.0).clamp(-1.0, 1.0);
                for (i, list) in samples.iter_mut().enumerate() {
                    *list = vec![HandSample {
                        hand,
                        hit: sf.pos.filter(|_| sf.panel == Some(i)).map(|(x, y)| egui::pos2(x, y)),
                        trigger: if sf.down.is_some() { 1.0 } else { 0.0 },
                        stick_x: stick(sf.scroll.0),
                        stick_y: stick(sf.scroll.1),
                        button,
                    }];
                }
            }
            let mut samples = samples.into_iter();
            let mut wrist_samples = samples.next().unwrap_or_default();
            let mut dash_samples = samples.next().unwrap_or_default();
            let kb_samples = samples.next().unwrap_or_default();
            let mut win_samples: Vec<Vec<HandSample>> = samples.collect();

            prof.mark("svr laser");
            // ── Grab (XSO model). Grip on a panel: it rides the laser,
            // faces you, stays level. While held: stick Y push/pull,
            // stick X scale; a second hand gripping the same panel
            // scales by hand separation.
            let eye = hmd.as_ref().map(|h| to_affine(h).translation);
            let mut released: Option<usize> = None;
            let mut released_hand: Option<Hand> = None;
            let mut grabbed_hand: Option<Hand> = None;
            let mut hud = edge_hud;
            for c in &controllers {
                let s = hand_slot(c.hand);
                let pressed = c.grip && !prev_grip[s];
                prev_grip[s] = c.grip;
                if !pressed {
                    continue;
                }
                match (&mut grab, hand_hit[s]) {
                    // Second hand on the already-grabbed panel → two-hand scale.
                    (Some(g), Some((i, _))) if g.hand != c.hand && g.panel == i && g.second.is_none() => {
                        if let Some(other) = controllers.iter().find(|o| o.hand == g.hand) {
                            let sep = (to_affine(&c.pose).translation - to_affine(&other.pose).translation).length();
                            let w = match i {
                                0 => wrist.width_m,
                                1 => dash.width_m,
                                2 => kb.width_m,
                                k => wins[k - WIN0].panel.width_m,
                            };
                            g.second = Some((c.hand, sep.max(0.01), w));
                        }
                    }
                    (None, Some((i, dist))) => {
                        let current = if i == 0 {
                            wrist_parent
                                .and_then(|d| device_pose(d, hmd.as_ref(), &controllers))
                                .map(|p| p * wrist_rel)
                        } else if i == 1 {
                            // Like windows: grabbing a docked dashboard undocks it.
                            if dash_rel.take().is_some() {
                                dev_view.dash_attach = Attach::World;
                            }
                            dash_pose
                        } else if i == 2 {
                            // A pinned keyboard can't be moved.
                            kb_pose.filter(|_| !keyboard.locked_pos)
                        } else {
                            // Grabbing a docked window undocks it to World.
                            let w = &mut wins[i - WIN0];
                            let p = win_world(w, hmd.as_ref(), &controllers);
                            w.rel = None;
                            w.attach = Attach::World;
                            w.world = p;
                            Some(p)
                        };
                        if let Some(p) = current {
                            let hit = Vec3A::from(c.origin) + Vec3A::from(c.dir) * dist;
                            let width = match i {
                                0 => wrist.width_m,
                                1 => dash.width_m,
                                2 => kb.width_m,
                                k => wins[k - WIN0].panel.width_m,
                            };
                            let offset = p.matrix3.transpose() * (p.translation - hit) / width;
                            // Edge-docked neighbours ride along.
                            let followers = match i.checked_sub(WIN0).and_then(|k| wins[k].group.map(|g| (k, g))) {
                                Some((k, g)) => wins
                                    .iter()
                                    .enumerate()
                                    .filter(|&(j, w)| j != k && w.group == Some(g) && w.attach == Attach::World)
                                    .map(|(_, w)| (w.seq, p.inverse() * w.world))
                                    .collect(),
                                None => Vec::new(),
                            };
                            let size0 = i.checked_sub(WIN0).map_or((width, 0.0), |k| wins[k].size_m());
                            let tilt = dev_view.vr_grab_tilt.then(|| {
                                let (_, hand_rot, _) = to_affine(&c.pose).to_scale_rotation_translation();
                                let (_, panel_rot, _) = p.to_scale_rotation_translation();
                                hand_rot.inverse() * panel_rot
                            });
                            let up = hmd.as_ref().map_or(Vec3A::Y, |h| view_frame(&to_affine(h)).matrix3.y_axis);
                            grab = Some(Grab { hand: c.hand, panel: i, dist, offset, second: None, smoothed: p, followers, size0, tilt, up, axis: None });
                            grabbed_hand = Some(c.hand);
                        }
                    }
                    _ => {}
                }
            }
            if let Some(g) = &mut grab {
                let main = controllers.iter().find(|c| c.hand == g.hand).copied();
                match main {
                    Some(c) if c.grip => {
                        let panel_w = match g.panel {
                            0 => wrist.width_m,
                            1 => dash.width_m,
                            2 => kb.width_m,
                            k => wins[k - WIN0].panel.width_m,
                        };
                        let mut width = panel_w;
                        // Two-hand scale wins over stick scale while active.
                        let two = g.second.and_then(|(h2, sep0, w0)| {
                            controllers.iter().find(|o| o.hand == h2 && o.grip).map(|o| {
                                let sep = (to_affine(&c.pose).translation - to_affine(&o.pose).translation).length();
                                w0 * sep / sep0
                            })
                        });
                        let (sx, sy) = if dev_view.vr_stick_axis_lock {
                            lock_axis(&mut g.axis, stick(c.stick[0]), stick(c.stick[1]))
                        } else {
                            (stick(c.stick[0]), stick(c.stick[1]))
                        };
                        let resizing = two.is_some() || sx != 0.0;
                        match two {
                            Some(w) => width = w,
                            None => {
                                g.second = None;
                                width *= (sx * SCALE_RATE * dt).exp();
                                g.dist = (g.dist * (sy * PUSH_RATE * dt).exp()).clamp(GRAB_DIST.0, GRAB_DIST.1);
                            }
                        }
                        let width = width.clamp(PANEL_WIDTH.0, PANEL_WIDTH.1);
                        hud = Some((g.panel, rsoverlay_ui::shell::GrabHud { width_m: width, dist_m: g.dist, resizing }));
                        let hit = Vec3A::from(c.origin) + Vec3A::from(c.dir) * g.dist;
                        // Orient first (from the grab point), then hang the
                        // panel off it by the scaled grab offset.
                        let (_, hand_rot, _) = to_affine(&c.pose).to_scale_rotation_translation();
                        let target = grab_target(hit, g.offset, width, g.tilt, hand_rot, eye, g.up);
                        g.smoothed = smooth(g.smoothed, target, dt, dev_view.pointer.grab_smoothing);
                        let p = g.smoothed;
                        if g.panel == 0 {
                            // The wrist stays parented: store the new pose
                            // relative to its controller.
                            if let Some((dev, hand_pose)) =
                                wrist_parent.and_then(|d| device_pose(d, hmd.as_ref(), &controllers).map(|hp| (d, hp)))
                            {
                                wrist_rel = hand_pose.inverse() * p;
                                if let Err(e) = overlay.set_transform_device_relative(wrist.handle, dev, &from_affine(&wrist_rel)) {
                                    warn!("move wrist: {e:#}");
                                }
                            }
                            wrist.set_width(&overlay, width);
                            // Keep Settings › VR › Wrist size in step.
                            dev_view.vr_wrist_scale = width / WRIST_WIDTH_M;
                        } else if let Err(e) = overlay.set_transform_absolute(
                            match g.panel {
                                1 => dash.handle,
                                2 => kb.handle,
                                k => wins[k - WIN0].panel.handle,
                            },
                            &from_affine(&p),
                        ) {
                            warn!("move panel: {e:#}");
                        }
                        if g.panel == 0 {
                        } else if g.panel == 1 {
                            dash_pose = Some(p);
                            dash.set_width(&overlay, width);
                        } else if g.panel == 2 {
                            kb_pose = Some(p);
                            kb.set_width(&overlay, width);
                        } else {
                            let k = g.panel - WIN0;
                            wins[k].world = p;
                            wins[k].panel.set_width(&overlay, width);
                            let size = wins[k].size_m();
                            for (seq, rel) in &g.followers {
                                if let Some(f) = wins.iter_mut().find(|w| w.seq == *seq) {
                                    f.world = p * push_follower(*rel, g.size0, size);
                                    if let Err(e) = overlay.set_transform_absolute(f.panel.handle, &from_affine(&f.world)) {
                                        warn!("move docked window: {e:#}");
                                    }
                                }
                            }
                        }
                    }
                    _ => {
                        let g = grab.take();
                        released = g.as_ref().map(|g| g.panel);
                        released_hand = g.map(|g| g.hand);
                    }
                }
            }
            // Dropped a widget onto another widget → merge into one tab group.
            let mut merged = false;
            if let Some(i) = released.filter(|&i| i >= WIN0) {
                let k = i - WIN0;
                if wins.get(k).is_some_and(|w| w.widgets.is_some()) {
                    let here = win_world(&wins[k], hmd.as_ref(), &controllers).translation;
                    let target = (0..wins.len()).find(|&j| {
                        j != k
                            && wins[j].widgets.is_some()
                            && (win_world(&wins[j], hmd.as_ref(), &controllers).translation - here).length() < MERGE_DIST_M
                    });
                    if let Some(j) = target {
                        let mut w = wins.remove(k);
                        let j = if j > k { j - 1 } else { j };
                        if let (Some((moved, _)), Some((tabs, active))) = (w.widgets.take(), wins[j].widgets.as_mut()) {
                            for t in moved {
                                if !tabs.contains(&t) {
                                    tabs.push(t);
                                }
                            }
                            *active = tabs.len() - 1;
                        }
                        w.panel.destroy(&overlay);
                        merged = true;
                        info!("merged widget panels");
                    }
                }
            }
            // Dropped a window / widget beside another → snap edges flush and
            // link them (they move together until Unlink). Skipped after a
            // merge: the dropped panel is gone and indices have shifted.
            if let Some(k) = released.filter(|&i| i >= WIN0 && !merged).map(|i| i - WIN0) {
                if wins.get(k).is_some_and(|w| w.attach == Attach::World && !w.no_snap) {
                    let own = wins[k].group;
                    let others: Vec<_> = wins
                        .iter()
                        .enumerate()
                        .filter(|&(j, w)| j != k && w.attach == Attach::World && !w.no_snap && (own.is_none() || w.group != own))
                        .map(|(j, w)| (j, w.world, w.size_m()))
                        .collect();
                    if let Some((j, pose)) = snap_pose(&wins[k].world, wins[k].size_m(), &others) {
                        // Shift the dropped window's whole group by the snap.
                        let delta = pose * wins[k].world.inverse();
                        let gid = wins[j].group.unwrap_or_else(|| {
                            next_group += 1;
                            next_group
                        });
                        for (m, w) in wins.iter_mut().enumerate() {
                            if m == k || (own.is_some() && w.group == own) {
                                w.world = delta * w.world;
                                if let Err(e) = overlay.set_transform_absolute(w.panel.handle, &from_affine(&w.world)) {
                                    warn!("dock window: {e:#}");
                                }
                                w.group = Some(gid);
                            }
                        }
                        wins[j].group = Some(gid);
                        if let (Some(h), Some(i)) = (released_hand, &input) {
                            i.haptic(h, GRAB_HAPTIC_S, dev_view.pointer.haptics);
                        }
                        dock_flash = Some((wins[k].world, wins[k].size_m(), time));
                        info!("docked panel edges");
                    }
                }
            }
            prof.mark("grab");
            // ── Docking outline: while a carried window is close enough to
            // snap, show where it will land (+ a tick as it comes in
            // range); flash on dock / unlink.
            {
                let snap_now = grab.as_ref().filter(|g| g.panel >= WIN0).and_then(|g| {
                    let k = g.panel - WIN0;
                    let w = wins.get(k).filter(|w| w.attach == Attach::World && !w.no_snap)?;
                    let own = w.group;
                    let others: Vec<_> = wins
                        .iter()
                        .enumerate()
                        .filter(|&(j, o)| j != k && o.attach == Attach::World && !o.no_snap && (own.is_none() || o.group != own))
                        .map(|(j, o)| (j, o.world, o.size_m()))
                        .collect();
                    snap_pose(&w.world, w.size_m(), &others).map(|(_, p)| (p, w.size_m(), g.hand))
                });
                if let (Some((_, _, hand)), false) = (snap_now, snap_was) {
                    if let Some(i) = &input {
                        i.haptic(hand, 0.012, 0.5 * dev_view.pointer.haptics);
                    }
                }
                snap_was = snap_now.is_some();
                const FLASH_S: f64 = 0.45;
                let show = match (snap_now, dock_flash) {
                    (Some((p, size, _)), _) => Some((p, size, 0.85)),
                    (None, Some((p, size, t0))) if time - t0 < FLASH_S => Some((p, size, (1.0 - (time - t0) / FLASH_S) as f32)),
                    _ => None,
                };
                match show {
                    Some((p, (w, h), alpha)) => {
                        let m = 0.02;
                        let _ = overlay.set_width(ghost.handle, w + m);
                        let _ = overlay.set_texel_aspect(ghost.handle, (w + m) / (h + m));
                        let lifted = Affine3A { translation: p.translation + p.matrix3.z_axis * 0.004, ..p };
                        let _ = overlay.set_transform_absolute(ghost.handle, &from_affine(&lifted));
                        let a = dev_view.effective_accent();
                        let t = [a.r() as f32 / 255.0, a.g() as f32 / 255.0, a.b() as f32 / 255.0, alpha];
                        if t.iter().zip(ghost_tint).any(|(x, y)| (x - y).abs() > 0.01 || y.is_nan()) {
                            let _ = overlay.set_color(ghost.handle, [t[0], t[1], t[2]]);
                            let _ = overlay.set_alpha(ghost.handle, alpha);
                            ghost_tint = t;
                        }
                        if !ghost.visible {
                            ghost.resubmit(&overlay);
                        }
                        ghost.set_visible(&overlay, true);
                    }
                    None => {
                        ghost.set_visible(&overlay, false);
                        if dock_flash.is_some_and(|(_, _, t0)| time - t0 >= FLASH_S) {
                            dock_flash = None;
                        }
                    }
                }
            }

            // The grabbing hand's stick drives push/scale, not scrolling.
            if let Some(g) = &grab {
                let h = match g.hand {
                    Hand::Left => laser::Hand::Left,
                    Hand::Right => laser::Hand::Right,
                };
                for list in std::iter::once(&mut wrist_samples).chain(std::iter::once(&mut dash_samples)).chain(win_samples.iter_mut()) {
                    for smp in list.iter_mut().filter(|s| s.hand == h) {
                        smp.stick_x = 0.0;
                        smp.stick_y = 0.0;
                    }
                }
            }

            prof.mark("dock");
            // ── Block game input while the laser is on a panel (opt-in):
            // the flag sits only on the panel being pointed at.
            // SteamVR's laser engaged always needs the flag (on the panel
            // it started on).
            let want_capture = sf
                .flag_panel
                .or_else(|| dev_view.pointer.block_game_input.then(|| hand_hit.iter().flatten().next().map(|(i, _)| *i)).flatten())
                .map(|i| match i {
                    0 => wrist.handle,
                    1 => dash.handle,
                    2 => kb.handle,
                    k => wins[k - WIN0].panel.handle,
                });
            if want_capture != capture_on {
                if let Some(h) = capture_on {
                    let _ = overlay.set_input_capture(h, false);
                }
                if let Some(h) = want_capture {
                    if let Err(e) = overlay.set_input_capture(h, true) {
                        warn!("block game input: {e:#}");
                    }
                }
                capture_on = want_capture;
            }

            prof.mark("block");
            // ── Laser: a beam and a cursor ring per hand, both static
            // textures placed in the world along the exact ray we hit-test
            // with, in the same frame: the beam ends at the hit, the ring
            // sits on it facing the head. Fade / pop / click flash:
            // vr_logic::LaserAnim (alpha and size only).
            for s in 0..2 {
                let c = controllers.iter().find(|c| hand_slot(c.hand) == s);
                let hit = c.and(hand_hit[s].or(tut_hit[s].map(|(_, d)| (0, d)))).filter(|_| dev_view.vr_show_lasers && !sf.engaged);
                let pressed = c.is_some_and(|c| c.trigger > 0.5);
                let look = laser_anim[s].step(hit.is_some(), pressed, dt);
                if let (Some(c), Some((_, len)), Some(e)) = (c, hit, eye) {
                    let (o, d, len) = (Vec3A::from(c.origin), Vec3A::from(c.dir).normalize_or_zero(), len.max(0.05));
                    // The beam stops at the ring's edge as seen from the
                    // eye (it ran into the ring's middle; tester: ugly tip).
                    let ring_r = 0.5 * CURSOR_M * dev_view.vr_pointer_size * look.cursor_scale * 0.62;
                    let to_eye = (e - (o + d * len)).normalize_or_zero();
                    let foreshorten = (1.0 - d.dot(to_eye).powi(2)).max(0.0).sqrt().max(0.25);
                    let beam_len = (len - ring_r / foreshorten).max(len * 0.5);
                    // Orthonormal: SteamVR ignores scale in an overlay
                    // transform; length is the overlay width.
                    let scaled = beam_transform(o, d, beam_len, e, 1.0, 1.0);
                    let beam_pose = Affine3A::from_cols(
                        scaled.matrix3.x_axis.normalize_or_zero(),
                        scaled.matrix3.y_axis.normalize_or_zero(),
                        scaled.matrix3.z_axis,
                        scaled.translation,
                    );
                    // Attached to the controller: SteamVR re-poses both with
                    // its freshest pose every frame, so they follow the hand
                    // without our loop's delay (tester: laggy when they were
                    // world-placed); we only update length and ring spot.
                    let inv = to_affine(&c.pose).inverse();
                    laser_last[s] = Some((c.index, inv * beam_pose, beam_len, inv * cursor_pose(o, d, len, e)));
                    if let (Some(comp), Some(sys)) = (compositor.as_ref(), system.as_ref()) {
                        let t0 = Instant::now();
                        let drawn = comp.last_render_pose(c.index);
                        meas_work.4 += t0.elapsed().as_secs_f32() * 1000.0;
                        if let Some(drawn) = drawn {
                            let drawn = to_affine(&sys.space_to_standing(comp.tracking_space())) * to_affine(&drawn);
                            let hit_p = o + d * len;
                            let mm = (drawn.transform_point3a(inv.transform_point3a(hit_p)) - hit_p).length() * 1000.0;
                            meas.0 += mm;
                            meas.1 = meas.1.max(mm);
                            meas.2 += 1;
                        }
                    }
                }
                let (beam, cur) = (&mut beams[s], &mut cursors[s]);
                let Some((dev, beam_pose, len, cur_pose)) = laser_last[s].filter(|_| look.beam_alpha > 0.0 || look.cursor_alpha > 0.0) else {
                    beam.set_visible(&overlay, false);
                    cur.set_visible(&overlay, false);
                    continue;
                };
                // The beam is redrawn every frame for its pulses (its shape
                // holds no position, so a frame-late texture can't put
                // anything in the wrong place); the ring is static: hand it
                // over again as it appears.
                // Reduce motion (Accessibility): a still beam.
                let pulse_t = (!dev_view.reduce_motion).then_some(time as f32);
                beam.render(&gpu, &overlay, time, dt, Vec::new(), |ctx| rsoverlay_ui::shell::paint_beam_anim(ctx, pulse_t));
                if !cur.visible {
                    cur.resubmit(&overlay);
                }
                let size = dev_view.vr_pointer_size;
                // The strip's glow is about 3x its bright core.
                let thick = 3.0 * BEAM_CORE_M * size * look.beam_thick;
                let _ = overlay.set_width(beam.handle, len);
                let _ = overlay.set_texel_aspect(beam.handle, len * BEAM_TEX.1 as f32 / (BEAM_TEX.0 as f32 * thick));
                let _ = overlay.set_transform_device_relative(beam.handle, dev, &from_affine(&beam_pose));
                let _ = overlay.set_width(cur.handle, CURSOR_M * size * look.cursor_scale);
                let _ = overlay.set_transform_device_relative(cur.handle, dev, &from_affine(&cur_pose));
                let a = dev_view.effective_accent();
                let rgb = [a.r() as f32 / 255.0, a.g() as f32 / 255.0, a.b() as f32 / 255.0];
                let bt = [rgb[0], rgb[1], rgb[2], look.beam_alpha];
                if bt.iter().zip(beam_tint[s]).any(|(x, y)| (x - y).abs() > 0.004 || y.is_nan()) {
                    let _ = overlay.set_color(beam.handle, rgb);
                    let _ = overlay.set_alpha(beam.handle, look.beam_alpha);
                    beam_tint[s] = bt;
                }
                let ct = [rgb[0], rgb[1], rgb[2], look.cursor_alpha];
                if ct.iter().zip(cursor_tint[s]).any(|(x, y)| (x - y).abs() > 0.004 || y.is_nan()) {
                    let _ = overlay.set_color(cur.handle, rgb);
                    let _ = overlay.set_alpha(cur.handle, look.cursor_alpha);
                    cursor_tint[s] = ct;
                }
                beam.set_visible(&overlay, look.beam_alpha > 0.0);
                cur.set_visible(&overlay, look.cursor_alpha > 0.0);
            }

            meas.3 += dt * 1000.0;
            meas.4 = meas.4.max(dt * 1000.0);
            meas.5 += 1;
            if time - meas_at >= 10.0 {
                if meas.2 > 0 {
                    debug!(
                        "laser measure: ring vs hit ~{:.1} mm avg, {:.1} mm max over {} samples; loop {:.2} ms avg, {:.1} ms max; work {:.2} ms avg, {:.1} max; sleep {:.2} ms avg; {} of {} frames missed a vsync; measuring cost {:.3} ms/frame",
                        meas.0 / meas.2 as f32, meas.1, meas.2, meas.3 / meas.5.max(1) as f32, meas.4,
                        meas_work.0 / meas.5.max(1) as f32, meas_work.1, meas_work.2 / meas.5.max(1) as f32, meas_work.3, meas.5,
                        meas_work.4 / meas.5.max(1) as f32
                    );
                }
                meas = (0.0, 0.0, 0, 0.0, 0.0, 0);
                meas_work = (0.0, 0.0, 0.0, 0, 0.0);
                meas_at = time;
            }

            // Grab / release: a firmer haptic tick than a click.
            for h in grabbed_hand.into_iter().chain(released_hand) {
                match &input {
                    Some(i) => i.haptic(h, GRAB_HAPTIC_S, 0.6 * dev_view.pointer.haptics),
                    None => {
                        if let (Some(sys), Some(c)) = (&system, controllers.iter().find(|c| c.hand == h)) {
                            sys.haptic(c.index, (2500.0 * dev_view.pointer.haptics) as u16);
                        }
                    }
                }
            }

            // Pointer settings (Settings › Pointer) on every panel's laser.
            for p in [&mut wrist.laser, &mut dash.laser].into_iter().chain(wins.iter_mut().map(|w| &mut w.panel.laser)) {
                // The ray is already steadied (RayStabilizer): smoothing
                // here again would put clicks off the drawn cursor.
                p.smoothing = 0.0;
                p.steady = dev_view.cursor_smoothing;
                p.scroll_mult = dev_view.scroll_speed;
                p.long_press_s = dev_view.pointer.long_press_secs();
                p.double_click_s = dev_view.pointer.double_click_s;
            }

            // Accessibility text size.
            let scale = dev_view.vr_ui_scale.clamp(0.8, 1.6);
            wrist.apply_scale(scale);
            dash.apply_scale(scale);
            kb.apply_scale(scale);
            let k = dev_view.vr_render_scale;
            for p in [&mut wrist, &mut dash, &mut kb, &mut toasts] {
                p.set_render_scale(&gpu, k);
            }
            // Window captures: native resolution — one capture pixel
            // per texel (see vr_logic::native_render_k).
            let held = grab.as_ref().map(|g| g.panel);
            for (i, w) in wins.iter_mut().enumerate() {
                match w.shown_handle().map(|h| h.width) {
                    Some(src) => {
                        let drawn = w.content_frac * w.panel.tex.0 as f32;
                        let want = native_render_k(w.panel.render_k, src, drawn);
                        if let Some(nk) = w.res.step(w.panel.render_k, want, time, held == Some(i + WIN0)) {
                            info!("window {}: {} px capture → {:.0} texel panel", w.seq, src, w.panel.base_tex.0 as f32 * nk);
                            w.panel.set_render_scale(&gpu, nk);
                        }
                    }
                    None => w.panel.set_render_scale(&gpu, k),
                }
            }
            for w in &mut wins {
                w.panel.apply_scale(scale);
            }
            // A cropped window's panel takes the crop's shape (a wide strip
            // has its toolbar right under it); everything else is the
            // ordinary panel. Small changes are ignored while a window is
            // being resized.
            for w in &mut wins {
                let Some(h) = w.shown_handle() else { continue };
                let want = if w.crop_edit {
                    WIN_TEX.1
                } else {
                    crop_panel_tex_h(h.width as f32 / h.height.max(1) as f32, WIN_TEX.0, WIN_TEX.1, w.panel.base_ppp * w.panel.scale, window_panel::TOOLBAR_H + 6.0)
                };
                let cur = w.panel.base_tex.1;
                if want != cur && (want == WIN_TEX.1 || cur == WIN_TEX.1 || want.abs_diff(cur) > 3) {
                    w.panel.set_base_tex(&gpu, (WIN_TEX.0, want));
                }
            }
            // Size preservation: the capture changed shape (another window
            // shown here, or the window resized) → keep the chosen side.
            for (i, w) in wins.iter_mut().enumerate() {
                let Some(h) = w.shown_handle() else { continue };
                if h.width == 0 || h.height == 0 || held == Some(i + WIN0) {
                    continue;
                }
                let new = h.width as f32 / h.height as f32;
                if time < w.aspect_adopt_until {
                    w.aspect = Some(new);
                    continue;
                }
                match w.aspect {
                    Some(old) if (new / old - 1.0).abs() > 0.005 => {
                        let content = (w.panel.points.x, w.panel.points.x * WIN_TEX.1 as f32 / WIN_TEX.0 as f32 - window_panel::TOOLBAR_H - 6.0);
                        let width = kept_width(w.panel.width_m, content, old, new, dev_view.vr_size_keep);
                        if (width - w.panel.width_m).abs() > 1e-4 {
                            info!("window {}: {:.2} → {:.2} aspect, {:?}: {:.2} → {:.2} m", w.seq, old, new, dev_view.vr_size_keep, w.panel.width_m, width);
                            w.panel.set_width(&overlay, width);
                        }
                        w.aspect = Some(new);
                    }
                    None => w.aspect = Some(new),
                    _ => {}
                }
            }

            prof.mark("laser draw");
            // ── Wrist frame.
            let wf = wrist.laser.update(&wrist_samples, dt);
            let mut act = rsoverlay_ui::wrist::WristAction::default();
            let wrist_busy = !wf.events.is_empty() || sampled_busy(&wrist_samples) || hud.is_some_and(|h| h.0 == 0) || wrist.last_render == f64::NEG_INFINITY;
            if wrist.visible && wrist.due(time, wrist_busy) {
                let accent = dev_view.effective_accent();
                wrist.render(&gpu, &overlay, time, dt, wf.events, |ctx| {
                    act = dev_view.wrist_ui(ctx);
                    if let Some((0, h)) = hud {
                        rsoverlay_ui::shell::paint_grab_hud(ctx, h, accent);
                    }
                });
            }
            // Gamepad shortcuts drive the same actions as the wrist.
            let pad_now = if dev_view.gamepad.enabled { gamepads.poll() } else { 0 };
            dev_view.gamepad_held = pad_now;
            {
                use rsoverlay_input::gamepad::chord_pressed;
                let g = &dev_view.gamepad;
                act.toggle_dashboard |= chord_pressed(pad_prev, pad_now, g.dashboard);
                act.recenter |= chord_pressed(pad_prev, pad_now, g.recenter);
                act.toggle_keyboard ^= chord_pressed(pad_prev, pad_now, g.keyboard);
            }
            pad_prev = pad_now;
            toggle_dash |= act.toggle_dashboard;
            if act.toggle_keyboard {
                dev_view.show_keyboard = !dev_view.show_keyboard;
                // Your own choice wins over "bring it back with the windows".
                dev_view.kb_hidden_with_windows = false;
            }
            if std::mem::take(&mut dev_view.sources.open_picker) {
                dev_view.page = rsoverlay_ui::shell::Page::Desktop;
                if !dash.visible {
                    toggle_dash = true;
                }
            }
            if let Some(p) = act.open_page {
                if dash.visible && dev_view.page == p {
                    // Same button again: hide it (toggle, like XSO).
                    toggle_dash = true;
                } else {
                    dev_view.page = p;
                    if !dash.visible {
                        toggle_dash = true;
                    }
                }
            }
            if let Some(l) = act.layout {
                dev_view.layout_request = Some(l);
            }
            if act.popout_stats {
                // Toggle: close an open stats widget, else pop one out.
                match wins.iter().position(|w| w.widgets.as_ref().is_some_and(|(t, _)| t.contains(&WidgetKind::System))) {
                    Some(k) => {
                        let w = wins.remove(k);
                        if grab.as_ref().is_some_and(|g| g.panel >= WIN0) {
                            grab = None;
                        }
                        w.panel.destroy(&overlay);
                    }
                    None => rsoverlay_ui::widgets::request_popout(&dash.egui.ctx, WidgetKind::System),
                }
            }
            if act.close_all {
                grab = None;
                for mut w in wins.drain(..) {
                    if let Some(m) = w.mirror.take() {
                        m.shutdown(&mut w.panel.egui);
                    }
                    w.panel.destroy(&overlay);
                }
            }
            if let (true, Some(h)) = (act.recenter, &hmd) {
                // Bring the world-docked panels around you as one piece,
                // layout kept (tester: the old row lost it); hand/head-
                // docked ones stay put.
                let view = view_frame(&to_affine(h));
                let eye_y = view.translation.y;
                let world: Vec<usize> = (0..wins.len()).filter(|&k| wins[k].attach == Attach::World).collect();
                let poses: Vec<Affine3A> = world.iter().map(|&k| wins[k].world).collect();
                // Straight ahead: the window showing your main monitor
                // (Windows puts it at the desktop's 0,0), else the widest.
                let mons = crate::mirror_source::refresh_monitor_names();
                let main_mon = |k: usize| {
                    matches!(wins[k].mirror.as_ref().map(|m| &m.source),
                        Some(rsoverlay_ui::views::CaptureSource::Monitor(i)) if mons.iter().any(|m| m.index == *i && m.origin_x == 0 && m.origin_y == 0))
                };
                let anchor = world.iter().position(|&k| main_mon(k)).or_else(|| {
                    (0..world.len()).max_by(|&a, &b| wins[world[a]].panel.width_m.total_cmp(&wins[world[b]].panel.width_m))
                });
                // Nothing moved since the last recenter: follow your head
                // exactly from there (lying down the layout is tilted, and
                // reading it again would guess).
                let same = last_recenter.as_ref().filter(|(_, was)| {
                    was.len() == world.len() && world.iter().all(|&k| was.iter().any(|(seq, p)| *seq == wins[k].seq && p.abs_diff_eq(wins[k].world, 1e-4)))
                });
                let d = match same {
                    Some((prev, _)) => view * prev.inverse(),
                    None => layout_recenter(&poses, &view, DASH_DISTANCE_M + 0.25, layout_eye_y.unwrap_or(eye_y), anchor),
                };
                layout_eye_y = Some(eye_y);
                for &k in &world {
                    let p = d * wins[k].world;
                    let _ = overlay.set_transform_absolute(wins[k].panel.handle, &from_affine(&p));
                    wins[k].world = p;
                }
                last_recenter = Some((view, world.iter().map(|&k| (wins[k].seq, wins[k].world)).collect()));
                if kb.visible && !keyboard.locked_pos {
                    let p = keyboard_summon_pose(h);
                    let _ = overlay.set_transform_absolute(kb.handle, &from_affine(&p));
                    kb_pose = Some(p);
                }
            }

            prof.mark("wrist");
            // ── Dashboard bar: close + dock, the same as every window.
            if std::mem::take(&mut dev_view.dash_close) && dash.visible {
                toggle_dash = true;
            }
            if let (Some(a), Some(cur)) = (dev_view.dash_dock.take(), dash_pose) {
                let dev = match a {
                    Attach::World => None,
                    Attach::Head => Some(0),
                    Attach::LeftHand => controllers.iter().find(|c| c.hand == Hand::Left).map(|c| c.index),
                    Attach::RightHand => controllers.iter().find(|c| c.hand == Hand::Right).map(|c| c.index),
                };
                match dev.and_then(|d| device_pose(d, hmd.as_ref(), &controllers).map(|p| (d, p))) {
                    Some((d, p)) => {
                        let rel = p.inverse() * cur;
                        match overlay.set_transform_device_relative(dash.handle, d, &from_affine(&rel)) {
                            Ok(()) => {
                                dash_rel = Some((d, rel));
                                dev_view.dash_attach = a;
                            }
                            Err(e) => warn!("dock dashboard: {e:#}"),
                        }
                    }
                    None if a == Attach::World => match overlay.set_transform_absolute(dash.handle, &from_affine(&cur)) {
                        Ok(()) => {
                            dash_rel = None;
                            dev_view.dash_attach = a;
                        }
                        Err(e) => warn!("dock dashboard: {e:#}"),
                    },
                    None => warn!("dock dashboard to {}: device not tracked", a.label()),
                }
            }

            prof.mark("dashbar");
            // ── Summon / dismiss the dashboard.
            if toggle_dash {
                let show = !dash.visible;
                let stay = dev_view.dash_pinned && dash_pose.is_some();
                if show && dash_rel.is_none() && stay {
                    // Pinned: reopen right where it was left.
                    if let Some(p) = dash_pose {
                        if let Err(e) = overlay.set_transform_absolute(dash.handle, &from_affine(&p)) {
                            warn!("place dashboard: {e:#}");
                        }
                    }
                } else if show && dash_rel.is_none() {
                    // Re-summon in front of you every time, XSO-style; a
                    // grabbed position lasts until the next dismiss. A
                    // docked dashboard stays where it's docked.
                    if let Some(h) = &hmd {
                        let p = summon_pose(h);
                        if let Err(e) = overlay.set_transform_absolute(dash.handle, &from_affine(&p)) {
                            warn!("place dashboard: {e:#}");
                        }
                        dash_pose = Some(p);
                    }
                } else if grab.as_ref().is_some_and(|g| g.panel == 1) {
                    grab = None;
                }
                dash.set_visible(&overlay, show);
            }

            prof.mark("summon");
            // ── Dashboard frame (only while visible — hidden costs nothing).
            let mut df = dash.laser.update(&dash_samples, dt);
            if typed_target == Some(1) {
                df.events.append(&mut typed);
            }
            let dash_busy = !df.events.is_empty() || sampled_busy(&dash_samples) || hud.is_some_and(|h| h.0 == 1) || dash.last_render == f64::NEG_INFINITY;
            if dash.visible && dash.due(time, dash_busy) {
                let accent = dev_view.effective_accent();
                let inj = injector.as_ref();
                dash.render(&gpu, &overlay, time, dt, df.events, |ctx| {
                    dev_view.ui_with(ctx, inj);
                    if let Some((1, h)) = hud {
                        rsoverlay_ui::shell::paint_grab_hud(ctx, h, accent);
                    }
                });
            }

            prof.mark("dash");
            // ── Card ↗ pop-out → new widget panel left of the dashboard.
            if let Some(kind) = dev_view.take_widget_request(&dash.egui.ctx) {
                if wins.len() >= MAX_FLOATING {
                    warn!("floating panel limit ({MAX_FLOATING}) reached");
                } else if let Some(base) = dash_pose.or_else(|| hmd.as_ref().map(summon_pose)) {
                    let n = wins.iter().filter(|w| w.widgets.is_some()).count() as f32;
                    let world = Affine3A {
                        translation: base.translation - base.matrix3.x_axis * (DASH_WIDTH_M * 0.5 + WID_WIDTH_M * 0.6)
                            + base.matrix3.y_axis * (0.25 - 0.3 * (n % 3.0))
                            + base.matrix3.z_axis * 0.05,
                        ..base
                    };
                    win_seq += 1;
                    match new_widget(&overlay, &gpu, win_seq, vec![kind], world) {
                        Ok(w) => {
                            info!("widget popped out: {}", kind.label());
                            wins.push(w);
                        }
                        Err(e) => warn!("pop out widget: {e:#}"),
                    }
                }
            }

            prof.mark("popout");
            // ── Keyboard overlay (own panel, both hands type).
            let kb_back = std::mem::take(&mut dev_view.kb_back_with_windows);
            if dev_view.show_keyboard != kb.visible {
                if dev_view.show_keyboard {
                    // Back with the windows, or pinned: where it was.
                    // Otherwise it opens in front of you.
                    let stay = kb_pose.is_some() && (kb_back || keyboard.locked_pos);
                    if let (false, Some(h)) = (stay, &hmd) {
                        let p = keyboard_summon_pose(h);
                        let _ = overlay.set_transform_absolute(kb.handle, &from_affine(&p));
                        kb_pose = Some(p);
                    }
                } else {
                    keyboard.release_all();
                    if grab.as_ref().is_some_and(|g| g.panel == 2) {
                        grab = None;
                    }
                }
                kb.set_visible(&overlay, dev_view.show_keyboard);
            }
            // ── Keyboard favourites: the list follows the saved set (also
            // edited in Settings), and an applied favourite glides in.
            if dev_view.kb_favs != kb_favs_seen {
                kb_favs_seen = dev_view.kb_favs.clone();
                keyboard.favs = kb_favs_seen.list.iter().map(|f| rsoverlay_ui::vrkeyboard::FavRow { name: f.name.clone(), summary: f.summary() }).collect();
                if keyboard.fav_current.is_some_and(|i| i >= keyboard.favs.len()) {
                    keyboard.fav_current = None;
                }
                kb.last_render = f64::NEG_INFINITY;
            }
            if let Some(gl) = kb_glide {
                if grab.as_ref().is_some_and(|g| g.panel == 2) {
                    // Picked up mid-glide: it's yours now.
                    kb_glide = None;
                } else {
                    let (p, w, done) = gl.at(time);
                    let _ = overlay.set_transform_absolute(kb.handle, &from_affine(&p));
                    if done || (w - kb.width_m).abs() > 1e-4 {
                        kb.set_width(&overlay, w);
                    }
                    kb_pose = Some(p);
                    if done {
                        kb_glide = None;
                    }
                }
            }
            if released == Some(2) {
                keyboard.fav_current = None;
            }
            // Which RSOverlay panel has a focused text field (if any)?
            let text_target = if dash.visible && dash.egui.ctx.wants_keyboard_input() {
                Some(1)
            } else {
                wins.iter().position(|w| w.panel.egui.ctx.wants_keyboard_input()).map(|k| k + WIN0)
            };
            // Focusing a field opens the keyboard (once — closing it stays closed).
            if text_target.is_some() && text_target != prev_text_target && !dev_view.show_keyboard {
                dev_view.show_keyboard = true;
            }
            prev_text_target = text_target;
            let internal = text_target.is_some();
            // Where desktop typing goes, polled while the keyboard is up:
            // named on its bar, outlined on the window panel showing it.
            #[cfg(windows)]
            if kb.visible && time - typing_fg.0 > 0.3 {
                typing_fg.0 = time;
                let fg = rsoverlay_capture::window::foreground_window();
                if fg != typing_fg.1 {
                    typing_fg = (time, fg, fg.and_then(typing_app_name));
                }
            }
            let typing_into: Option<isize> = if kb.visible && !internal && !keyboard.vrchat { typing_fg.1 } else { None };
            let kb_target = typing_into.and(typing_fg.2.clone());
            let kb_target_changed = keyboard.target != kb_target;
            keyboard.target = kb_target;
            let mut kb_haptics = Vec::new();
            // Voice typing: progress / finished text, and the bar state.
            if let Some(w) = &mute_watch {
                w.set_enabled(dev_view.kb_prefs.mute_vrchat);
            }
            let osc_pair = osc.as_ref().zip(mute_watch.as_ref());
            if let Some(text) = dictation.update(dev_view.kb_prefs.voice_model, dev_view.kb_prefs.voice_compute, osc_pair) {
                if keyboard.vrchat {
                    keyboard.append_vrc(&text);
                } else if let Some(t) = text_target {
                    typed.push(egui::Event::Text(format!("{} ", text.trim())));
                    typed_target = Some(t);
                } else if let Some(inj) = injector.as_ref() {
                    // Into the focused desktop window, like the keys.
                    for c in text.trim().chars().chain(std::iter::once(' ')) {
                        let _ = inj.type_char(c);
                    }
                }
            }
            // Closing the keyboard ends a recording (it's transcribed).
            if !dev_view.show_keyboard && dictation.recording() {
                dictation.press(&mut dev_view, osc_pair);
            }
            // The system mic stays open exactly while a recording runs
            // (it also ends by itself at the time limit).
            dictation.sync_mic(&mut dev_view);
            keyboard.dictation = dictation.state();
            let kb_busy = sampled_busy(&kb_samples) || hud.is_some_and(|h| h.0 == 2) || kb.last_render == f64::NEG_INFINITY || internal || dictation.recording() || kb_target_changed;
            if kb.visible && kb.due(time, kb_busy) {
                let hands: Vec<(laser::Hand, Option<egui::Pos2>, f32)> =
                    kb_samples.iter().map(|s| (s.hand, s.hit, s.trigger)).collect();
                let accent = dev_view.effective_accent();
                let mut kf = rsoverlay_ui::vrkeyboard::KbFrame::default();
                kb.render(&gpu, &overlay, time, dt, Vec::new(), |ctx| {
                    keyboard.suggestions = dev_view.kb_prefs.suggestions;
                    keyboard.swipe_typing = dev_view.kb_prefs.swipe;
                    kf = keyboard.frame(ctx, &hands, time, accent, internal);
                    // The bar's Swipe button: saved like the Settings box.
                    dev_view.kb_prefs.swipe = keyboard.swipe_typing;
                    if let Some((2, h)) = hud {
                        rsoverlay_ui::shell::paint_grab_hud(ctx, h, accent);
                    }
                });
                // Diagnostics (tester: highlighted key off the beam's end
                // vertically, even holding still): what the hit maps to.
                let hov: Vec<String> = kf.hovered.iter().map(|(h, k, _)| format!("{h:?}={k}")).collect();
                let hov = Some(hov.join(" "));
                if hov != kb_hover_logged {
                    let detail: Vec<String> = kf.hovered.iter().map(|(h, k, p)| format!("{h:?} on {k:?} at ({:.0},{:.0})", p.x, p.y)).collect();
                    debug!("keyboard hover: {}", if detail.is_empty() { "none".to_string() } else { detail.join("; ") });
                    kb_hover_logged = hov;
                }
                kb_haptics = kf.haptic;
                if dev_view.kb_prefs.sounds && !kf.sounds.is_empty() {
                    let pack = Some(dev_view.kb_prefs.pack.as_str()).filter(|p| !p.is_empty());
                    typing_sounds.configure(&sounds_dir, pack, dev_view.kb_prefs.volume);
                    // One click per frame is plenty (two hands on one frame
                    // would just cut each other off).
                    if let Some(k) = kf.sounds.last() {
                        typing_sounds.play(*k);
                    }
                }
                if let Some(msg) = kf.chat.take() {
                    dev_view.send_chat(msg);
                }
                if kf.mic {
                    dictation.press(&mut dev_view, osc_pair);
                }
                if !kf.text.is_empty() {
                    typed.extend(kf.text);
                    typed_target = text_target;
                }
                if kf.close {
                    dev_view.show_keyboard = false;
                }
                // Size / numpad toggled on the bar: reshape, same key size.
                let shape = kb_shape(&keyboard);
                if shape != kb.base_tex {
                    let r = shape.0 as f32 / kb.base_tex.0 as f32;
                    kb.set_base_tex(&gpu, shape);
                    kb.set_width(&overlay, kb.width_m * r);
                }
                match kf.fav {
                    Some(rsoverlay_ui::vrkeyboard::FavAction::Save) => {
                        if let Some(p) = kb_pose {
                            let fav = rsoverlay_core::kbfav::KbFavourite {
                                name: String::new(),
                                pose: from_affine(&p).m,
                                width: kb.width_m / kb_factor(kb.base_tex),
                                size: keyboard.layout.into(),
                                opacity: dev_view.kb_prefs.opacity,
                                pinned: keyboard.locked_pos,
                                auto_repeat: keyboard.auto_repeat,
                                vrchat: keyboard.vrchat,
                            };
                            keyboard.fav_current = dev_view.kb_favs.add(fav);
                        }
                    }
                    Some(rsoverlay_ui::vrkeyboard::FavAction::Delete(i)) => {
                        dev_view.kb_favs.remove(i);
                        keyboard.fav_current = match keyboard.fav_current {
                            Some(c) if c == i => None,
                            Some(c) if c > i => Some(c - 1),
                            c => c,
                        };
                    }
                    // Never while it's being grabbed.
                    Some(rsoverlay_ui::vrkeyboard::FavAction::Apply(i)) if !grab.as_ref().is_some_and(|g| g.panel == 2) => {
                        if let Some(f) = dev_view.kb_favs.list.get(i) {
                            keyboard.layout = f.size.into();
                            // Reshape now, so the saved (compact) width scales once.
                            kb.set_base_tex(&gpu, kb_shape(&keyboard));
                            let f_width = f.width * kb_factor(kb.base_tex);
                            keyboard.locked_pos = f.pinned;
                            keyboard.auto_repeat = f.auto_repeat;
                            keyboard.vrchat = f.vrchat;
                            dev_view.kb_prefs.opacity = f.opacity.clamp(0.2, 1.0);
                            let to = to_affine(&HmdMatrix34_t { m: f.pose });
                            match kb_pose.filter(|_| !dev_view.reduce_motion) {
                                Some(from) => kb_glide = Some(crate::vr_logic::Glide { from, to, w0: kb.width_m, w1: f_width, t0: time }),
                                None => {
                                    let _ = overlay.set_transform_absolute(kb.handle, &from_affine(&to));
                                    kb.set_width(&overlay, f_width);
                                    kb_pose = Some(to);
                                }
                            }
                            keyboard.fav_current = Some(i);
                        }
                    }
                    _ => {}
                }
            }

            prof.mark("keyboard");
            // ── Desktop page: list refresh + open requests.
            crate::mirror_source::sync_shares(&mut dev_view.sources);
            if std::mem::take(&mut dev_view.sources.wants_refresh) {
                dev_view.sources.choices = list_sources();
                fetch_icons(&dev_view.sources.choices, &mut dev_view.sources.icons);
                crate::mirror_source::fetch_apps(&dev_view.sources.choices, &mut dev_view.sources.apps);
                thumbs.request(&dev_view.sources.choices);
            }
            thumbs.collect(&mut dev_view.sources);
            prof.mark("desktop");
            // ── Monitor wall: every monitor, arced around you, left to
            // right as they sit on the desk.
            if std::mem::take(&mut dev_view.sources.wall_request) {
                if let Some(h) = &hmd {
                    let monitors: Vec<_> = list_sources()
                        .into_iter()
                        .filter(|s| matches!(s, rsoverlay_ui::views::CaptureSource::Monitor(_)))
                        .collect();
                    let base = summon_pose(h);
                    for src in monitors {
                        let open = wins.iter().any(|w| w.mirror.as_ref().is_some_and(|m| m.source == src));
                        if open {
                            continue;
                        }
                        if wins.iter().filter(|w| w.mirror.is_some()).count() >= MAX_WINDOWS || wins.len() >= MAX_FLOATING {
                            warn!("monitor wall: window limit ({MAX_WINDOWS}) reached");
                            break;
                        }
                        win_seq += 1;
                        match open_window(&overlay, &gpu, win_seq, src, base, &dev_view.sources.icons) {
                            Ok(w) => wins.push(w),
                            Err(e) => warn!("monitor wall: {e:#}"),
                        }
                    }
                    // Arrange every open monitor panel, by desktop x.
                    let mut wall: Vec<(i32, usize)> = wins
                        .iter()
                        .enumerate()
                        .filter_map(|(k, w)| {
                            let m = w.mirror.as_ref()?;
                            matches!(m.source, rsoverlay_ui::views::CaptureSource::Monitor(_)).then(|| (m.geom().map_or(0, |g| g.origin_x), k))
                        })
                        .collect();
                    wall.sort();
                    let view = view_frame(&to_affine(h));
                    let widths = vec![WALL_WIDTH_M; wall.len()];
                    for (pose, (_, k)) in arc_poses(Vec3A::ZERO, Vec3A::NEG_Z, &widths, WALL_RADIUS_M, WALL_GAP_M, DASH_DROP_M).into_iter().zip(wall) {
                        let pose = view * pose;
                        let w = &mut wins[k];
                        w.rel = None;
                        w.attach = Attach::World;
                        w.group = None;
                        w.world = pose;
                        w.pinned = true;
                        w.panel.set_width(&overlay, WALL_WIDTH_M);
                        if let Err(e) = overlay.set_transform_absolute(w.panel.handle, &from_affine(&pose)) {
                            warn!("monitor wall: place: {e:#}");
                        }
                    }
                }
            }
            prof.mark("wall");
            // ── Big screen: the main monitor, large and curved, ahead.
            if std::mem::take(&mut dev_view.sources.big_screen_request) {
                if let Some(h) = &hmd {
                    let main = rsoverlay_ui::views::CaptureSource::Monitor(0);
                    let k = match wins.iter().position(|w| w.mirror.as_ref().is_some_and(|m| m.source == main)) {
                        Some(k) => Some(k),
                        None if wins.iter().filter(|w| w.mirror.is_some()).count() < MAX_WINDOWS && wins.len() < MAX_FLOATING => {
                            win_seq += 1;
                            match open_window(&overlay, &gpu, win_seq, main, summon_pose(h), &dev_view.sources.icons) {
                                Ok(w) => {
                                    wins.push(w);
                                    Some(wins.len() - 1)
                                }
                                Err(e) => {
                                    warn!("big screen: {e:#}");
                                    None
                                }
                            }
                        }
                        None => {
                            warn!("big screen: window limit ({MAX_WINDOWS}) reached");
                            None
                        }
                    };
                    if let Some(k) = k {
                        let pose = view_frame(&to_affine(h)) * arc_poses(Vec3A::ZERO, Vec3A::NEG_Z, &[BIG_WIDTH_M], BIG_DISTANCE_M, 0.0, DASH_DROP_M)[0];
                        let w = &mut wins[k];
                        w.rel = None;
                        w.attach = Attach::World;
                        w.group = None;
                        w.world = pose;
                        w.pinned = true;
                        w.curvature = BIG_CURVATURE;
                        w.panel.set_width(&overlay, BIG_WIDTH_M);
                        let _ = overlay.set_curvature(w.panel.handle, BIG_CURVATURE);
                        if let Err(e) = overlay.set_transform_absolute(w.panel.handle, &from_affine(&pose)) {
                            warn!("big screen: place: {e:#}");
                        }
                    }
                }
            }
            // ── DJ layout: rekordbox / Serato wide at deck height ahead of
            // you, its second window (the browser) to the right.
            if std::mem::take(&mut dev_view.dj_request) {
                dev_view.dj_note = Some(match &hmd {
                    None => "Put your headset on first".to_string(),
                    Some(h) => {
                        let sources = list_sources();
                        let found: Vec<(rsoverlay_ui::views::CaptureSource, Option<String>, u64, String)> = sources
                            .into_iter()
                            .filter_map(|src| {
                                let rsoverlay_ui::views::CaptureSource::Window { hwnd, .. } = &src else { return None };
                                let exe = rsoverlay_capture::window::window_app(*hwnd);
                                let area = rsoverlay_capture::window::window_frame_rect(*hwnd).map_or(0, |(_, _, w, h)| u64::from(w) * u64::from(h));
                                let title = src.label();
                                Some((src, exe, area, title))
                            })
                            .collect();
                        let cands: Vec<rsoverlay_core::dj::Candidate<'_>> = found
                            .iter()
                            .enumerate()
                            .map(|(id, (_, exe, area, title))| rsoverlay_core::dj::Candidate { id, exe: exe.as_deref(), title, area: *area })
                            .collect();
                        match rsoverlay_core::dj::pick(&cands) {
                            None => rsoverlay_core::dj::START_FIRST.to_string(),
                            Some(pick) => {
                                let eye = to_affine(h).translation;
                                let fwd = -to_affine(h).matrix3.z_axis;
                                let (main_pose, side_pose) = dj_poses(eye, fwd);
                                let mut placed = 0;
                                for (id, pose, width) in [(Some(pick.main), main_pose, DJ_MAIN_WIDTH_M), (pick.side, side_pose, DJ_SIDE_WIDTH_M)] {
                                    let Some(src) = id.map(|i| found[i].0.clone()) else { continue };
                                    let k = match wins.iter().position(|w| w.mirror.as_ref().is_some_and(|m| m.source == src)) {
                                        Some(k) => Some(k),
                                        None if wins.iter().filter(|w| w.mirror.is_some()).count() < MAX_WINDOWS && wins.len() < MAX_FLOATING => {
                                            win_seq += 1;
                                            match open_window(&overlay, &gpu, win_seq, src, pose, &dev_view.sources.icons) {
                                                Ok(w) => {
                                                    wins.push(w);
                                                    Some(wins.len() - 1)
                                                }
                                                Err(e) => {
                                                    warn!("DJ layout: {e:#}");
                                                    None
                                                }
                                            }
                                        }
                                        None => {
                                            warn!("DJ layout: window limit ({MAX_WINDOWS}) reached");
                                            None
                                        }
                                    };
                                    if let Some(k) = k {
                                        let w = &mut wins[k];
                                        w.rel = None;
                                        w.attach = Attach::World;
                                        w.group = None;
                                        w.world = pose;
                                        w.pinned = true;
                                        w.panel.set_width(&overlay, width);
                                        if let Err(e) = overlay.set_transform_absolute(w.panel.handle, &from_affine(&pose)) {
                                            warn!("DJ layout: place: {e:#}");
                                        }
                                        placed += 1;
                                    }
                                }
                                if placed == 0 {
                                    "Couldn't open the DJ window (too many windows open?)".to_string()
                                } else {
                                    format!("Placed {}{}", pick.app.label(), if placed > 1 { " and its second window" } else { "" })
                                }
                            }
                        }
                    }
                });
            }
            // A pick after "Show another window here" goes into that panel
            // (dropped once the dashboard is closed without picking).
            if !dash.visible {
                dev_view.sources.replace = None;
            }
            if capture_retry.elapsed() >= Duration::from_secs(1) {
                capture_retry = Instant::now();
                for w in wins.iter_mut() {
                    let Some(src) = w.mirror.as_ref().filter(|m| m.lost()).map(|m| m.source.clone()) else { continue };
                    // Fails while the secure desktop is still up; next second.
                    if let Ok(m) = GpuMirror::start(&gpu, &mut w.panel.egui, src.clone()) {
                        info!("window {}: {} capture back", w.seq, src.label());
                        if let Some(old) = w.mirror.replace(m) {
                            old.shutdown(&mut w.panel.egui);
                        }
                    }
                }
            }
            let replace = dev_view
                .sources
                .request
                .is_some()
                .then(|| dev_view.sources.replace.take())
                .flatten()
                .and_then(|(seq, _)| wins.iter().position(|w| w.seq == seq && w.mirror.is_some()));
            if let (Some(k), Some(src)) = (replace, dev_view.sources.request.clone()) {
                dev_view.sources.request = None;
                let w = &mut wins[k];
                if let rsoverlay_ui::views::CaptureSource::Window { hwnd, .. } = &src {
                    rsoverlay_capture::window::restore_quietly(*hwnd);
                }
                match GpuMirror::start(&gpu, &mut w.panel.egui, src.clone()) {
                    Ok(m) => {
                        info!("window {}: now shows {}", w.seq, src.label());
                        // Let go of anything held in the old window.
                        let geom = w.mirror.as_ref().and_then(|m| m.geom());
                        if let (Some(b), Some(inj), Some(g)) = (w.down.take(), injector.as_ref(), geom) {
                            let (x, y) = w.last_hit.unwrap_or((0, 0));
                            let _ = inj.button(&g, x, y, b, false);
                        }
                        if let Some(old) = w.mirror.replace(m) {
                            old.shutdown(&mut w.panel.egui);
                        }
                        w.last_hit = None;
                        w.icon = match &src {
                            rsoverlay_ui::views::CaptureSource::Window { hwnd, .. } => dev_view
                                .sources
                                .icons
                                .get(hwnd)
                                .map(|img| w.panel.egui.ctx.load_texture("window-icon", img.clone(), egui::TextureOptions::LINEAR)),
                            _ => None,
                        };
                        w.blocked_checked = None;
                    }
                    Err(e) => warn!("show another window: {e:#}"),
                }
            }
            if let Some(src) = dev_view.sources.request.take() {
                if wins.iter().filter(|w| w.mirror.is_some()).count() >= MAX_WINDOWS || wins.len() >= MAX_FLOATING {
                    warn!("window overlay limit ({MAX_WINDOWS}) reached");
                } else if let Some(h) = &hmd {
                    // Behind the dashboard, fanned to the right per
                    // already-open window. Far enough back that it isn't
                    // pressed against the dashboard (tester: 20 cm was
                    // "too close ... hard to move").
                    let base = summon_pose(h);
                    let fwd = -base.matrix3.z_axis;
                    let side = base.matrix3.x_axis * (0.25 * wins.len() as f32);
                    let world = Affine3A { translation: base.translation + fwd * SPAWN_BEHIND_DASH_M + side, ..base };
                    win_seq += 1;
                    match open_window(&overlay, &gpu, win_seq, src, world, &dev_view.sources.icons) {
                        Ok(w) => wins.push(w),
                        Err(e) => warn!("window overlay: {e:#}"),
                    }
                }
            }

            prof.mark("bigscreen");
            // ── Window overlays.
            let mut close: Vec<usize> = Vec::new();
            let mut splits: Vec<(usize, WidgetKind)> = Vec::new();
            let mut win_haptics = Vec::new();
            for (k, w) in wins.iter_mut().enumerate() {
                let mut lf = w.panel.laser.update(win_samples.get(k).map_or(&[][..], |v| v.as_slice()), dt);
                if typed_target == Some(k + WIN0) {
                    lf.events.append(&mut typed);
                }
                win_haptics.extend(lf.haptic);
                // Looked-away panels refresh ~5×/s: the GPU only works
                // hard for what you're looking at.
                let background_s = 1.0 / f64::from(dev_view.vr_background_fps.clamp(1.0, 90.0));
                // Focus mode: dimmed windows are background too.
                let dimmed = focus_win.is_some_and(|f| f != w.seq);
                if !should_render(w.panel.in_view, dimmed, w.smooth, time - w.panel.last_render, background_s, !lf.events.is_empty()) {
                    continue;
                }
                let accent = dev_view.effective_accent();
                let mut act = window_panel::WindowPanelAction::default();
                if let Some((tabs, active)) = w.widgets.clone() {
                    // Widget group: tabs + live card + dock bar.
                    let (attach, linked) = (w.attach, w.group.is_some());
                    let pinned = Some(w.pinned);
                    let inj = injector.as_ref();
                    let mut wa = rsoverlay_ui::widgets::WidgetAction::default();
                    w.panel.render(&gpu, &overlay, time, dt, lf.events, |ctx| {
                        wa = dev_view.widget_ui(ctx, &tabs, active, attach, linked, pinned, inj);
                        if let Some((_, h)) = hud.filter(|(i, _)| *i == k + WIN0) {
                            rsoverlay_ui::shell::paint_grab_hud(ctx, h, accent);
                        }
                    });
                    if let Some(i) = wa.select {
                        w.widgets = Some((tabs.clone(), i));
                    }
                    if wa.split && tabs.len() > 1 {
                        splits.push((k, tabs[active]));
                    }
                    act.attach = wa.attach;
                    act.close = wa.close;
                    act.unlink = wa.unlink;
                    act.toggle_pin = wa.toggle_pin;
                } else if let Some(mirror) = &w.mirror {
                    if w.blocked_checked.is_none_or(|t| t.elapsed() >= Duration::from_secs(1)) {
                        w.blocked_checked = Some(Instant::now());
                        w.input_blocked = mirror.window_hwnd().is_some_and(rsoverlay_input::elevation::input_blocked);
                    }
                    #[cfg_attr(not(windows), allow(unused_mut))]
                    let (title, mut handle_m, attach, blocked) =
                        (mirror.source.label(), mirror.handle(), w.attach, w.input_blocked);
                    #[cfg(windows)]
                    if let Some(fg) = typing_into {
                        handle_m.focus = mirror.focus_rect(fg);
                    }
                    // Cropped, the panel shows (and hit-tests) part of the
                    // window; in crop mode all of it, the crop outlined.
                    let crop_view = window_panel::CropView { crop: w.crop, editing: w.crop_edit };
                    let handle_shown = if w.crop_edit { handle_m } else { window_panel::apply_crop(handle_m, &w.crop) };
                    let touch_mode = dev_view.pointer.touch_input;
                    let icon = w.icon.as_ref().map(|t| t.id());
                    let (linked, opacity, pinned, smooth) = (w.group.is_some(), w.opacity, Some(w.pinned), w.smooth);
                    let tilt_on = dev_view.vr_grab_tilt;
                    let snap_on = !w.no_snap;
                    // Auto-hide: the toolbar shows while the laser is on the
                    // window or it's held, and lingers a moment after.
                    if lf.cursor.is_some() || grab.as_ref().is_some_and(|g| g.panel == k + WIN0) {
                        w.toolbar_seen = time;
                    }
                    let show_toolbar = toolbar_visible(dev_view.pointer.autohide_toolbars, time, w.toolbar_seen);
                    let events = lf.events.clone();
                    w.panel.render(&gpu, &overlay, time, dt, lf.events, |ctx| {
                        mirror.refresh(&gpu);
                        act = window_panel::show(ctx, &title, Some(handle_shown), attach, blocked, icon, linked, opacity, pinned, show_toolbar, smooth, Some(tilt_on), Some(snap_on), Some(crop_view), accent);
                        if let Some((_, h)) = hud.filter(|(i, _)| *i == k + WIN0) {
                            rsoverlay_ui::shell::paint_grab_hud(ctx, h, accent);
                        }
                    });
                    if let Some(r) = act.image_rect {
                        w.content_frac = (r.width() / w.panel.points.x).clamp(0.05, 1.0);
                    }
                    // Crop mode: the panel resizes so the shown part keeps
                    // its physical size (and the whole window, when editing,
                    // the scale the crop had), never stretched.
                    {
                        // The ordinary panel's content box (the cropped panel's
                        // own shape is not what the widths are measured in).
                        let content = (w.panel.points.x, w.panel.points.x * WIN_TEX.1 as f32 / WIN_TEX.0 as f32 - window_panel::TOOLBAR_H - 6.0);
                        let (fw, fh) = (handle_m.width, handle_m.height);
                        let part = |c: &window_panel::CropRect| {
                            let (cw, ch) = c.size_px(fw, fh);
                            (cw as f32, ch as f32)
                        };
                        let whole = (fw as f32, fh as f32);
                        if act.crop_start && !w.crop_edit {
                            let width = crop_resized_width(w.panel.width_m, content, part(&w.crop), whole);
                            w.panel.set_width(&overlay, width);
                            w.crop_edit = true;
                            w.aspect = Some(whole.0 / whole.1.max(1.0));
                        }
                        if let Some(c) = act.crop_set {
                            w.crop = c;
                        }
                        if act.crop_reset {
                            w.crop = window_panel::CropRect::FULL;
                        }
                        if act.crop_done && w.crop_edit {
                            let width = crop_resized_width(w.panel.width_m, content, whole, part(&w.crop));
                            w.panel.set_width(&overlay, width);
                            w.crop_edit = false;
                            let (cw, ch) = part(&w.crop);
                            w.aspect = Some(cw / ch.max(1.0));
                            info!("window {}: crop {:?} → {:.2} m wide", w.seq, w.crop.to_array(), w.panel.width_m);
                        }
                    }
                    // The laser is the real mouse on this window: moves,
                    // separate down/up (drag, select, hold), right/middle
                    // via the click modifiers, stick → wheel.
                    if let (Some(rect), Some(inj), Some(geom), false) = (act.image_rect, injector.as_ref(), mirror.geom(), blocked || w.crop_edit) {
                        // Panel point → the crop's own (u, v) → pixel of the
                        // whole real window (the one place the crop is undone).
                        let (crop, full) = (w.crop, handle_m);
                        let to_px = |p: egui::Pos2| {
                            let u = ((p.x - rect.left()) / rect.width()).clamp(0.0, 1.0);
                            let v = ((p.y - rect.top()) / rect.height()).clamp(0.0, 1.0);
                            crop.to_source_px((u, v), full.width, full.height)
                        };
                        for ev in &events {
                            match ev {
                                // Hover moves the real mouse only with "Mouse follows the
                                // laser"; a held button (drag) always does.
                                egui::Event::PointerMoved(p) if rect.contains(*p) || w.down.is_some() || w.touching => {
                                    let (x, y) = to_px(*p);
                                    if w.last_hit != Some((x, y)) {
                                        if w.touching {
                                            // The finger slides (drag / swipe).
                                            let _ = rsoverlay_input::touch::touch(&geom, x, y, rsoverlay_input::touch::Phase::Move);
                                        } else if w.down.is_some() {
                                            // Dragging: always follow.
                                            let _ = inj.move_to(&geom, x, y);
                                            mouse_owner.moved((geom.origin_x + x, geom.origin_y + y));
                                        } else if dev_view.pointer.mouse_follows && !touch_mode {
                                            // Hover: only past the tremor deadband,
                                            // and never while you use the PC mouse.
                                            if !beyond_deadband(w.last_hit, (x, y)) {
                                                continue;
                                            }
                                            if mouse_owner.may_hover(time) {
                                                let _ = inj.move_to(&geom, x, y);
                                                mouse_owner.moved((geom.origin_x + x, geom.origin_y + y));
                                            }
                                        }
                                        w.last_hit = Some((x, y));
                                    }
                                }
                                // Touch input: the trigger is a finger (right / middle
                                // clicks and the wheel stay on the mouse).
                                egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, .. } if touch_mode && (w.touching || rect.contains(*pos)) => {
                                    let (x, y) = to_px(*pos);
                                    if *pressed && !w.touching {
                                        if let Some(hwnd) = mirror.window_hwnd() {
                                            rsoverlay_capture::window::focus_window(hwnd);
                                        }
                                        w.touching = rsoverlay_input::touch::touch(&geom, x, y, rsoverlay_input::touch::Phase::Down)
                                            .map_err(|e| warn!("touch: {e:#}"))
                                            .is_ok();
                                    } else if !*pressed && w.touching {
                                        let _ = rsoverlay_input::touch::touch(&geom, x, y, rsoverlay_input::touch::Phase::Up);
                                        w.touching = false;
                                    }
                                }
                                egui::Event::PointerButton { pos, button, pressed, .. } => {
                                    let btn = match button {
                                        egui::PointerButton::Secondary => rsoverlay_input::MouseButton::Right,
                                        egui::PointerButton::Middle => rsoverlay_input::MouseButton::Middle,
                                        _ => rsoverlay_input::MouseButton::Left,
                                    };
                                    let (x, y) = to_px(*pos);
                                    if *pressed && rect.contains(*pos) {
                                        if let Some(hwnd) = mirror.window_hwnd() {
                                            rsoverlay_capture::window::focus_window(hwnd);
                                        }
                                        // The text cursor may have moved: a new word.
                                        keyboard.reset_word();
                                        let _ = inj.button(&geom, x, y, btn, true);
                                        w.down = Some(btn);
                                    } else if !*pressed {
                                        if let Some(held) = w.down.take() {
                                            let _ = inj.button(&geom, x, y, held, false);
                                        }
                                    }
                                }
                                egui::Event::Scroll(v) if w.last_hit.is_some() => {
                                    // The wheel goes where the real cursor is: bring
                                    // it to the laser first when it doesn't follow.
                                    if let (false, Some((x, y))) = (dev_view.pointer.mouse_follows, w.last_hit) {
                                        let _ = inj.move_to(&geom, x, y);
                                    }
                                    // ~2 wheel units per point: smooth in
                                    // modern apps, one notch per ~60 pt.
                                    w.wheel_acc += v.y * 2.0;
                                    let send = (w.wheel_acc / 30.0).trunc() * 30.0;
                                    if send != 0.0 {
                                        let _ = inj.wheel(send as i32);
                                        w.wheel_acc -= send;
                                    }
                                    // Sideways: egui's -x is "scroll right".
                                    w.hwheel_acc -= v.x * 2.0;
                                    let send = (w.hwheel_acc / 30.0).trunc() * 30.0;
                                    if send != 0.0 {
                                        let _ = inj.hwheel(send as i32);
                                        w.hwheel_acc -= send;
                                    }
                                }
                                egui::Event::PointerGone => w.last_hit = None,
                                _ => {}
                            }
                        }
                    }
                }
                if act.unlink {
                    w.group = None;
                    dock_flash = Some((w.world, w.size_m(), time));
                }
                w.pinned ^= act.toggle_pin;
                // Tilt is one setting for every window (Settings › VR
                // panels › Tilt panels with the controller).
                if act.toggle_tilt {
                    dev_view.vr_grab_tilt = !dev_view.vr_grab_tilt;
                }
                // Snap off also leaves any group it's in (flash = undocked).
                if act.toggle_snap {
                    w.no_snap = !w.no_snap;
                    if w.no_snap && w.group.take().is_some() {
                        dock_flash = Some((w.world, w.size_m(), time));
                    }
                }
                w.smooth ^= act.toggle_smooth;
                if act.switch {
                    let title = w.mirror.as_ref().map(|m| m.source.label()).unwrap_or_default();
                    dev_view.sources.replace = Some((w.seq, title));
                    dev_view.sources.open_picker = true;
                }
                // Readable size: widen (or shrink) the panel so the text
                // is legible from where you are (see vr_logic).
                if act.readable {
                    let src = w.shown_handle().map(|h| h.width);
                    let head = hmd.as_ref().map(to_affine);
                    if let (Some(src), Some(ppr), Some(h)) = (src, px_per_rad, head) {
                        let p = win_world(w, hmd.as_ref(), &controllers);
                        let dist = (p.translation - h.translation).length();
                        let (width, capped) = readable_width(src, w.content_frac, dist, ppr);
                        info!("readable size: {src} px at {dist:.2} m → {width:.2} m wide{}", if capped { " (capped at 90°)" } else { "" });
                        w.panel.set_width(&overlay, width);
                    }
                }
                if let Some(o) = act.opacity {
                    w.opacity = o.clamp(window_panel::MIN_CONTENT_OPACITY, 1.0);
                }
                if let (Some((rw, rh)), Some(hwnd)) = (act.resize, w.mirror.as_ref().and_then(|m| m.window_hwnd())) {
                    match rsoverlay_capture::window::resize_window(hwnd, rw, rh) {
                        Ok(()) => info!("resized window to {rw}x{rh}"),
                        Err(e) => warn!("resize window: {e:#}"),
                    }
                }
                if let Some(a) = act.attach {
                    // Docked to head / hand → no longer part of a window wall.
                    w.group = None;
                    let cur = win_world(w, hmd.as_ref(), &controllers);
                    let dev = match a {
                        Attach::World => None,
                        Attach::Head => Some(0),
                        Attach::LeftHand => controllers.iter().find(|c| c.hand == Hand::Left).map(|c| c.index),
                        Attach::RightHand => controllers.iter().find(|c| c.hand == Hand::Right).map(|c| c.index),
                    };
                    let res = match dev.and_then(|d| device_pose(d, hmd.as_ref(), &controllers).map(|p| (d, p))) {
                        Some((d, p)) => {
                            let rel = p.inverse() * cur;
                            w.rel = Some((d, rel));
                            overlay.set_transform_device_relative(w.panel.handle, d, &from_affine(&rel))
                        }
                        None if a == Attach::World => {
                            w.rel = None;
                            w.world = cur;
                            overlay.set_transform_absolute(w.panel.handle, &from_affine(&cur))
                        }
                        None => {
                            warn!("dock to {}: device not tracked", a.label());
                            continue;
                        }
                    };
                    match res {
                        Ok(()) => w.attach = a,
                        Err(e) => warn!("dock window: {e:#}"),
                    }
                }
                if act.close {
                    close.push(k);
                }
            }
            for k in close.into_iter().rev() {
                let mut w = wins.remove(k);
                if grab.as_ref().is_some_and(|g| g.panel >= WIN0) {
                    grab = None;
                }
                if let Some(m) = w.mirror.take() {
                    m.shutdown(&mut w.panel.egui);
                }
                w.panel.destroy(&overlay);
            }
            // Unlink / re-dock / close can leave a one-window "group".
            prune_groups(&mut wins);
            // Split: the active tab leaves its group as a new panel beside it.
            for (k, kind) in splits.into_iter().rev() {
                if wins.len() >= MAX_FLOATING {
                    break;
                }
                let Some((tabs, active)) = wins.get_mut(k).and_then(|w| w.widgets.as_mut()) else { continue };
                tabs.retain(|t| *t != kind);
                *active = (*active).min(tabs.len().saturating_sub(1));
                let base = win_world(&wins[k], hmd.as_ref(), &controllers);
                let world = Affine3A { translation: base.translation + base.matrix3.x_axis * (WID_WIDTH_M + 0.04), ..base };
                win_seq += 1;
                match new_widget(&overlay, &gpu, win_seq, vec![kind], world) {
                    Ok(w) => wins.push(w),
                    Err(e) => warn!("split widget: {e:#}"),
                }
            }
            dev_view.open_windows = wins.iter().filter_map(|w| w.mirror.as_ref().map(|m| m.source.clone())).collect();

            prof.mark("windows");
            // ── Layouts: save / load / favourite / clear. The favourite
            // loads once tracking is up.
            let mut load_now: Option<(String, rsoverlay_core::layouts::Layout)> = None;
            if hmd.is_some() {
                if let Some(i) = favorite_pending.take() {
                    if dev_view.layouts.slot(i).is_some() {
                        dev_view.layout_request = Some(rsoverlay_ui::layouts_page::LayoutAction::Load(i));
                    }
                }
                if let Some(l) = session_pending.take() {
                    load_now = Some(("last session".into(), l));
                }
            }
            if let Some(action) = dev_view.layout_request.take() {
                use rsoverlay_ui::layouts_page::LayoutAction;
                match action {
                    LayoutAction::Dj => dev_view.dj_request = true,
                    LayoutAction::Save(i) => {
                        let kbp = kb.visible.then_some(kb_pose).flatten().map(|p| (p, kb.width_m / kb_factor(kb.base_tex)));
                        let layout = capture_layout(&wins, kbp);
                        info!("layout saved to slot {} ({} panels)", i + 1, layout.panels.len());
                        dev_view.layouts.set(i, Some(layout));
                    }
                    LayoutAction::Clear(i) => dev_view.layouts.set(i, None),
                    LayoutAction::ToggleFavorite(i) => {
                        dev_view.layouts.favorite = if dev_view.layouts.favorite == Some(i) { None } else { Some(i) };
                    }
                    LayoutAction::Load(i) => {
                        load_now = dev_view.layouts.slot(i).cloned().map(|l| (format!("slot {}", i + 1), l));
                    }
                }
                if let Err(e) = dev_view.layouts.save(&layouts_path) {
                    warn!("saving layouts: {e:#}");
                }
            }
            if let Some((what, layout)) = load_now.take() {
                for mut w in wins.drain(..) {
                    if let Some(m) = w.mirror.take() {
                        m.shutdown(&mut w.panel.egui);
                    }
                    w.panel.destroy(&overlay);
                }
                grab = None;
                let sources = list_sources();
                fetch_icons(&sources, &mut dev_view.sources.icons);
                // Saved group ids are per-layout; offset them past
                // any id handed out this session.
                let group_base = next_group;
                for p in &layout.panels {
                    let pose = to_affine(&HmdMatrix34_t { m: p.pose });
                    let attach = attach_from_slug(&p.attach);
                    let dev = match attach {
                        Attach::World => None,
                        Attach::Head => Some(0),
                        Attach::LeftHand => system.as_ref().and_then(|s| s.hand_index(Hand::Left)),
                        Attach::RightHand => system.as_ref().and_then(|s| s.hand_index(Hand::Right)),
                    };
                    // Relative poses need a world fallback for
                    // the first frame / missing device.
                    let world = dev
                        .and_then(|d| device_pose(d, hmd.as_ref(), &controllers))
                        .map_or(pose, |d| d * pose);
                    win_seq += 1;
                    let opened = match p.kind.as_str() {
                        "widgets" => {
                            let tabs: Vec<WidgetKind> = p.widgets.iter().filter_map(|s| WidgetKind::from_slug(s)).collect();
                            (!tabs.is_empty()).then(|| new_widget(&overlay, &gpu, win_seq, tabs, world))
                        }
                        "monitor" => Some(open_window(&overlay, &gpu, win_seq, rsoverlay_ui::views::CaptureSource::Monitor(p.monitor), world, &dev_view.sources.icons)),
                        _ => {
                            // Exact title, else same leading text
                            // (titles change: "Discord — #general").
                            let head: String = p.title.chars().take(12).collect();
                            sources
                                .iter()
                                .find(|s| s.label() == p.title)
                                .or_else(|| sources.iter().find(|s| matches!(s, rsoverlay_ui::views::CaptureSource::Window { .. }) && !head.is_empty() && s.label().starts_with(&head)))
                                .map(|src| open_window(&overlay, &gpu, win_seq, src.clone(), world, &dev_view.sources.icons))
                        }
                    };
                    match opened {
                        Some(Ok(mut w)) => {
                            w.panel.set_width(&overlay, p.width);
                            if let (Some(d), false) = (dev, attach == Attach::World) {
                                if overlay.set_transform_device_relative(w.panel.handle, d, &from_affine(&pose)).is_ok() {
                                    w.rel = Some((d, pose));
                                    w.attach = attach;
                                }
                            }
                            w.world = world;
                            w.group = p.group.filter(|_| attach == Attach::World).map(|g| group_base + 1 + g);
                            w.opacity = p.opacity.unwrap_or(1.0).clamp(window_panel::MIN_CONTENT_OPACITY, 1.0);
                            w.pinned = p.pinned;
                            w.smooth = p.smooth;
                            w.no_snap = p.no_snap;
                            if let Some(c) = p.crop {
                                w.crop = window_panel::CropRect::from_array(c);
                            }
                            // The real window goes back to its saved spot;
                            // the panel keeps the saved width meanwhile.
                            if let (Some(d), Some(hwnd)) = (p.desktop, w.mirror.as_ref().and_then(|m| m.window_hwnd())) {
                                match rsoverlay_capture::window::set_window_placement(hwnd, d.x, d.y, d.w, d.h, d.maximized) {
                                    Ok(()) => w.aspect_adopt_until = time + 3.0,
                                    Err(e) => warn!("layout: put {} back on the desktop: {e:#}", p.title),
                                }
                            }
                            if let Some(c) = p.curvature.filter(|c| *c > 0.0) {
                                w.curvature = c.min(1.0);
                                let _ = overlay.set_curvature(w.panel.handle, w.curvature);
                            }
                            next_group = next_group.max(w.group.unwrap_or(0));
                            wins.push(w);
                        }
                        Some(Err(e)) => warn!("layout: reopening {:?}: {e:#}", p.title),
                        None => warn!("layout: window {:?} isn't open — skipped", p.title),
                    }
                }
                if let Some(k) = &layout.keyboard {
                    let p = to_affine(&HmdMatrix34_t { m: k.pose });
                    let _ = overlay.set_transform_absolute(kb.handle, &from_affine(&p));
                    kb.set_width(&overlay, k.width * kb_factor(kb.base_tex));
                    kb_pose = Some(p);
                    dev_view.show_keyboard = true;
                    kb.set_visible(&overlay, true);
                }
                // A docked partner whose window isn't open any more.
                prune_groups(&mut wins);
                info!("layout {what} loaded ({} panels)", wins.len());
            }

            prof.mark("layouts");
            // ── Session autosave: the open arrangement, every few seconds
            // when it changed (and once more at shutdown).
            if session_pending.is_none() && favorite_pending.is_none() && session_checked.elapsed() >= Duration::from_secs(3) {
                session_checked = Instant::now();
                let kbp = kb.visible.then_some(kb_pose).flatten().map(|p| (p, kb.width_m / kb_factor(kb.base_tex)));
                let now = capture_layout(&wins, kbp);
                if !dev_view.layouts.last_session.as_ref().is_some_and(|l| l.same_arrangement(&now)) {
                    dev_view.layouts.last_session = Some(now);
                    if let Err(e) = dev_view.layouts.save(&layouts_path) {
                        warn!("saving session: {e:#}");
                    }
                }
            }

            // Settings › VR › Wrist size (not while it's being held).
            {
                let want = WRIST_WIDTH_M * dev_view.vr_wrist_scale.clamp(0.5, 1.5);
                let held = grab.as_ref().is_some_and(|g| g.panel == 0);
                if !held && (want - wrist.width_m).abs() > 1e-4 {
                    wrist.set_width(&overlay, want);
                }
            }

            // Mirror hands-on state into the config (autosaved, debounced).
            dev_view.vr_state = rsoverlay_core::config::VrState {
                wrist_pose: Some(from_affine(&wrist_rel).m),
                wrist_width: Some(wrist.width_m),
                kb_pinned: keyboard.locked_pos,
                kb_auto_repeat: keyboard.auto_repeat,
                kb_full: keyboard.layout == rsoverlay_ui::vrkeyboard::KbLayout::Full,
                kb_minimal: keyboard.layout == rsoverlay_ui::vrkeyboard::KbLayout::Minimal,
                kb_hide_numpad: keyboard.hide_numpad,
                kb_vrchat: keyboard.vrchat,
                dash_pinned: dev_view.dash_pinned,
                dash_pose: dash_pose.filter(|_| dev_view.dash_pinned && dash_rel.is_none()).map(|p| from_affine(&p).m),
                dash_width: ((dash.width_m - DASH_WIDTH_M).abs() > 1e-3).then_some(dash.width_m),
                kb_width: ((kb.width_m / kb_factor(kb.base_tex) - KB_WIDTH_M).abs() > 1e-3).then_some(kb.width_m / kb_factor(kb.base_tex)),
            };

            prof.mark("autosave");
            // ── Laser masks: only the surfaces a panel drew catch the
            // laser, so gaps and rounded corners let it through.
            {
                let mut panels: Vec<&mut VrPanel> = vec![&mut wrist, &mut dash, &mut kb];
                panels.extend(wins.iter_mut().map(|w| &mut w.panel));
                for p in panels {
                    let size = (p.points.x, p.points.y);
                    let want = mask_rects(&p.hits, size);
                    let h = p.handle;
                    if mask_origin == MaskOrigin::Unknown && p.visible {
                        if let Some(probe) = want.as_deref().and_then(|r| mask_probe(r, size)) {
                            let rects = want.clone().unwrap_or_default();
                            mask_origin = calibrate_mask(
                                |top| {
                                    let _ = overlay.set_hit_mask(h, &rects, size.1, top);
                                },
                                |(x, y)| {
                                    let Some(m) = overlay.point_pose(h, x, y, size.1) else { return false };
                                    let a = to_affine(&m);
                                    let n = a.matrix3.z_axis;
                                    let o = a.translation + n * 0.3;
                                    overlay.intersect(h, o.into(), (-n).into()).is_some()
                                },
                                probe,
                            );
                            info!("laser masks: {:?}", mask_origin);
                            p.applied_mask = None;
                            if mask_origin == MaskOrigin::Off {
                                let _ = overlay.set_hit_mask(h, &[], size.1, true);
                            }
                        }
                    }
                    let top = match mask_origin {
                        MaskOrigin::TopDown => true,
                        MaskOrigin::BottomUp => false,
                        _ => continue,
                    };
                    if p.applied_mask.as_ref() != Some(&want) {
                        if let Err(e) = overlay.set_hit_mask(h, want.as_deref().unwrap_or(&[]), size.1, top) {
                            warn!("laser mask: {e:#}");
                        }
                        p.applied_mask = Some(want);
                    }
                }
            }

            prof.mark("masks");
            // ── First-run tutorial card (nothing here once it's over).
            let tut_signals = rsoverlay_ui::tutorial::Signals {
                pointed_at_wrist: hand_hit.iter().flatten().any(|(i, _)| *i == 0),
                windows: wins.len(),
                grabbing: grab.is_some(),
                keyboard_open: dev_view.show_keyboard,
            };
            let tut_haptic = tutorial.frame(
                &overlay,
                &gpu,
                &mut dev_view,
                hmd.as_ref(),
                &controllers,
                system.as_ref(),
                wrist_on,
                &tut_hit,
                tut_signals,
                steamvr_menu,
                time,
                dt,
            );
            // ── Haptic ticks for clicks on any panel. On SteamVR's laser
            // SteamVR plays them on whichever controller it's driving.
            let clicked = wf.haptic.is_some() || df.haptic.is_some() || !win_haptics.is_empty() || !kb_haptics.is_empty();
            let steam_panel = sf.panel.or(sf.flag_panel).filter(|_| sf.engaged);
            if let (true, Some(i)) = (clicked, steam_panel) {
                let h = match i {
                    0 => wrist.handle,
                    1 => dash.handle,
                    2 => kb.handle,
                    k => wins.get(k - WIN0).map_or(kb.handle, |w| w.panel.handle),
                };
                overlay.laser_haptic(h, 0.012, 0.35 * dev_view.pointer.haptics);
            }
            if let (Some(sys), None) = (&system, steam_panel) {
                for h in [wf.haptic, df.haptic].into_iter().flatten().chain(win_haptics).chain(kb_haptics).chain(tut_haptic) {
                    let want = match h {
                        laser::Hand::Left => Hand::Left,
                        laser::Hand::Right => Hand::Right,
                    };
                    match &input {
                        Some(i) => i.haptic(want, 0.012, 0.35 * dev_view.pointer.haptics),
                        None => {
                            if let Some(c) = controllers.iter().find(|c| c.hand == want) {
                                sys.haptic(c.index, (f32::from(CLICK_HAPTIC_US) * dev_view.pointer.haptics) as u16);
                            }
                        }
                    }
                }
            }

            prof.mark("haptic");
            // ── OSC out: chatbox + avatar parameters.
            if let Some(client) = &osc {
                for (name, value) in dev_view.take_pending_osc() {
                    if let Err(e) = client.send_param(name, value) {
                        warn!("osc: {e:#}");
                    }
                }
                if let Some(msg) = dev_view.take_pending_chat() {
                    if let Err(e) = client.send_chat(msg) {
                        warn!("osc: {e:#}");
                    }
                }
            }

            prof.mark("osc");
            // ── Settings lifecycle: reset, external edits, persistence,
            // elevated restart.
            if dev_view.reset_requested {
                crate::preview::seed_dev_view(&mut dev_view, &rsoverlay_core::Config::default(), &crate::preview::TestHooks::default());
                dev_view.reset_requested = false;
            }
            if std::mem::take(&mut dev_view.reset_bindings_requested) {
                // Config fields, imported files and SteamVR's remembered
                // choice; then the shipped manifest + defaults are written
                // again. SteamVR reads them when RSOverlay next starts.
                let cleared = crate::preview::reset_bindings(&mut dev_view, &config_base, &config_path, || rsoverlay_core::bindings::forget_steamvr_selection(APP_KEY, |s| vr.remove_settings_section(s)));
                if let Err(e) = write_manifest(&steamvr_dir) {
                    warn!("reset bindings: rewriting the manifest: {e}");
                }
                info!("bindings reset; SteamVR's remembered choice {}", if cleared { "cleared" } else { "could not be cleared" });
            }
            if std::mem::take(&mut dev_view.bindings_requested) {
                match &input {
                    Some(i) if i.open_binding_ui(APP_KEY, false) => info!("opened SteamVR's bindings screen"),
                    _ => warn!("SteamVR didn't open the bindings screen"),
                }
            }
            crate::preview::handle_xso_import(&mut dev_view, &config_base, &mut persister, &config_path);
            if let Some(cfg) = persister.poll_external_change() {
                crate::preview::seed_dev_view(&mut dev_view, &cfg, &crate::preview::TestHooks::default());
            }
            persister.tick(&crate::preview::config_from_dev_view(&dev_view, &config_base));
            if std::mem::take(&mut dev_view.updates.restart_requested) {
                persister.tick(&crate::preview::config_from_dev_view(&dev_view, &config_base));
                persister.flush();
                match rsoverlay_core::update::spawn_updated() {
                    Ok(()) => {
                        info!("restarting on the new version");
                        running.store(false, Ordering::SeqCst);
                    }
                    Err(e) => warn!("restart after update: {e:#}"),
                }
            }
            if std::mem::take(&mut dev_view.restart_elevated_requested) {
                persister.tick(&crate::preview::config_from_dev_view(&dev_view, &config_base));
                persister.flush();
                let args: Vec<String> = std::env::args().skip(1).collect();
                if rsoverlay_input::elevation::relaunch_elevated(&args) {
                    info!("relaunching elevated");
                    running.store(false, Ordering::SeqCst);
                } else {
                    warn!("elevated relaunch cancelled or failed");
                }
            }

            prof.mark("settings");
            // ── Notifications: drain the server, sounds, head-locked toasts.
            rsoverlay_notify::desktop::set_relay(dev_view.notif.desktop);
            if let Some(n) = notify.as_mut() {
                while let Ok(notif) = n.rx.try_recv() {
                    dev_view.push_notification(notif);
                }
            }
            while let Ok(a) = avatar_alerts.try_recv() {
                dev_view.add_avatar_alert(a);
            }
            crate::preview::play_alert_sounds(&mut dev_view);
            for e in crate::preview::play_mic_cues(&mut dev_view, injector.as_ref().map(|i| i as &dyn crate::discord_mute::KeySender)) {
                // A press of the binding ticks the hand that pressed it
                // (a wrist click already gets the usual click tick).
                if let (rsoverlay_audio::micmute::Cause::Input, Some(h), Some(i)) = (e.cause, mic_changed, &input) {
                    i.haptic(h, 0.012, 0.5 * dev_view.pointer.haptics);
                }
            }
            if last_perf.is_none_or(|t| t.elapsed() >= Duration::from_millis(500)) {
                last_perf = Some(Instant::now());
                if let Some(c) = compositor.as_ref() {
                    let r = c.cumulative_stats();
                    session.compositor(rsoverlay_core::session::Cumulative { pid: r.pid, presents: r.presents, dropped: r.dropped, reprojected: r.reprojected });
                }
                px_per_rad = system.as_ref().and_then(|s| s.pixels_per_radian());
                let hz = system.as_ref().and_then(|s| s.display_hz());
                // All SteamVR keeps while logging, so no frame slips past.
                let logging = dev_view.perf_log.enabled;
                let mut frames: Vec<(u32, rsoverlay_core::perf::Frame)> = compositor
                    .as_ref()
                    .map(|c| c.frame_samples(if logging { 128 } else { 90 }))
                    .unwrap_or_default()
                    .into_iter()
                    .map(|f| (f.index, rsoverlay_core::perf::Frame { interval_ms: f.interval_ms, gpu_ms: f.gpu_ms, cpu_ms: f.cpu_ms, presents: f.presents, dropped: f.dropped }))
                    .collect();
                frames.sort_unstable_by_key(|f| f.0);
                dev_view.vr_perf = hz.and_then(|hz| {
                    let recent: Vec<_> = frames[frames.len().saturating_sub(90)..].iter().map(|f| f.1).collect();
                    rsoverlay_core::perf::summarize(&recent, hz)
                });
                let ended = match (logging, compositor.as_ref()) {
                    (true, Some(c)) => {
                        let r = c.cumulative_stats();
                        let now = rsoverlay_core::perflog::Now {
                            time,
                            unix: std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs()),
                            hz: hz.unwrap_or(0.0),
                            counters: rsoverlay_core::session::Cumulative { pid: r.pid, presents: r.presents, dropped: r.dropped, reprojected: r.reprojected },
                            frames: &frames,
                            load: dev_view.system_load(),
                        };
                        // Not SteamVR's own rooms (Home, the void).
                        perf_log.tick(&now, |pid| vr.app_of_process(pid).filter(|(key, _)| !key.starts_with("openvr.")).map(|(_, name)| name))
                    }
                    _ => perf_log.stop(),
                };
                dev_view.perf_log.recording = perf_log.recording().map(str::to_string);
                if ended {
                    dev_view.perf_log.refresh();
                }
            }
            // Session stats.
            if dev_view.take_session_reset() {
                session.reset();
                info!("session stats reset");
            }
            if let Some(sys) = system.as_ref() {
                if last_head.is_none_or(|t| t.elapsed() >= Duration::from_millis(33)) {
                    last_head = Some(Instant::now());
                    session.head(time, sys.raw_hmd_pose().as_ref());
                }
                // Wireless or not: asked until the headset names itself, then rarely.
                if last_identity.is_none_or(|t| t.elapsed() >= Duration::from_secs(10)) {
                    last_identity = Some(Instant::now());
                    let id = sys.hmd_identity();
                    if !id.is_empty() {
                        sync_frame_headset = id.to_lowercase().contains("frame");
                        session.wireless = rsoverlay_core::session::wireless(&id);
                        if id != identity_logged {
                            info!("headset {id:?}: {}", if session.wireless { "wireless, no cable turn counter" } else { "wired, counting cable turns" });
                            identity_logged = id;
                        }
                    }
                }
            }
            dev_view.session = Some(session.snapshot());
            prof.mark("session");
            let want_toasts = dev_view.has_toasts() && hmd.is_some();
            if want_toasts {
                let place = (dev_view.notif.size_m, dev_view.notif.offset_y, dev_view.notif.distance_m);
                if toast_place != Some(place) {
                    toast_place = Some(place);
                    toasts.set_width(&overlay, place.0);
                    // Straight ahead of the eyes, facing them (+Z toward the HMD).
                    let pose = Affine3A::from_translation(glam::Vec3::new(0.0, place.1, -place.2));
                    if let Err(e) = overlay.set_transform_device_relative(toasts.handle, 0, &from_affine(&pose)) {
                        warn!("place toasts: {e:#}");
                    }
                }
                toasts.render(&gpu, &overlay, time, dt, Vec::new(), |ctx| dev_view.toasts_ui(ctx));
            }
            toasts.set_visible(&overlay, want_toasts);

            dev_view.record_frame_ms(frame_start.elapsed().as_secs_f32() * 1000.0);

            if let Some(store) = &gain_store {
                let warm = dev_view.headset_warmth();
                let h = &dev_view.night_light.headset;
                let want = (h.brightness().to_bits(), h.warm_everything, warm.map(|w| w.map(f32::to_bits)));
                if headset_seen != Some(want) {
                    headset_seen = Some(want);
                    rsoverlay_core::headset::apply(store, &mut dev_view.night_light.headset, warm);
                    use rsoverlay_core::headset::{Store, KEYS};
                    info!(
                        "headset: brightness {:.2}, warm {:?} -> SteamVR colour gain {:?}",
                        dev_view.night_light.headset.brightness(),
                        warm,
                        KEYS.map(|k| store.get(k))
                    );
                }
            }
            let tint = dev_view.overlay_tint();
            wrist.apply_tint(&overlay, [tint[0], tint[1], tint[2], tint[3] * dev_view.vr_wrist_opacity]);
            dash.apply_tint(&overlay, tint);
            kb.apply_tint(&overlay, [tint[0], tint[1], tint[2], tint[3] * dev_view.kb_prefs.opacity]);
            // Focus mode: everything but the window you work in steps back.
            // Nothing left to focus on (every window closed): Focus ends.
            if dev_view.focus_mode && wins.iter().all(|w| w.mirror.is_none()) && had_windows {
                dev_view.focus_mode = false;
                info!("focus mode off: no windows left");
            }
            had_windows = wins.iter().any(|w| w.mirror.is_some());
            focus_win = match (dev_view.focus_mode, hmd.as_ref().map(to_affine)) {
                (true, Some(h)) => {
                    let laser = hand_hit.iter().flatten().find_map(|(i, _)| i.checked_sub(WIN0)).and_then(|k| wins.get(k)).map(|w| w.seq);
                    let by_gaze: Vec<(u32, f32)> = wins
                        .iter()
                        .filter(|w| w.panel.visible && w.panel.fade > 0.5)
                        .map(|w| (w.seq, gaze_angle(&h, win_world(w, hmd.as_ref(), &controllers).translation)))
                        .collect();
                    pick_focus(focus_win, laser, &by_gaze)
                }
                _ => None,
            };
            for w in &mut wins {
                let dim = if focus_win.is_some_and(|f| f != w.seq) { FOCUS_DIM } else { 1.0 };
                w.panel.apply_tint(&overlay, [tint[0], tint[1], tint[2], tint[3] * dim]);
            }

            prof.mark("notif+tint");
            // One update per headset frame, finishing just before SteamVR
            // composes (vr_logic::pace_sleep); 11 ms without timing info.
            let work = frame_start.elapsed().as_secs_f64();
            work_ema = if work_ema == 0.0 { work } else { work_ema * 0.9 + work * 0.1 };
            let paced = system.as_ref().and_then(|s| Some((s.since_vsync()?, s.display_hz()?)));
            // Nobody wearing the headset: a few ticks a second instead of
            // every frame (it kept a core waking 90 times a second).
            let level = system.as_ref().map_or(1, |s| s.hmd_activity());
            if level != last_activity {
                info!("headset activity level {level} ({})", if is_standby(level) { "slowing down" } else { "full rate" });
                last_activity = level;
            }
            let wait = match paced {
                _ if is_standby(level) => STANDBY_TICK_S,
                Some((since, hz)) => pace_sleep(f64::from(since), 1.0 / f64::from(hz), work_ema.max(work)),
                None => 0.011,
            };
            meas_work.0 += work as f32 * 1000.0;
            meas_work.1 = meas_work.1.max(work as f32 * 1000.0);
            meas_work.2 += wait as f32 * 1000.0;
            if let Some((_, hz)) = paced {
                if dt > 1.5 / hz {
                    meas_work.3 += 1;
                }
            }
            prof.mark("pace");
            std::thread::sleep(Duration::from_secs_f64(wait));
            prof.end();
        }

        // Persist everything before tearing down: the debounced config
        // write may still be pending, and the session should be exact.
        persister.tick(&crate::preview::config_from_dev_view(&dev_view, &config_base));
        persister.flush();
        settings_sync.hub().flush();
        // Hold to talk / hold to mute: the mic goes back to how it was.
        dev_view.mic_shutdown();
        if session_pending.is_none() && favorite_pending.is_none() {
            let kbp = kb.visible.then_some(kb_pose).flatten().map(|p| (p, kb.width_m / kb_factor(kb.base_tex)));
            dev_view.layouts.last_session = Some(capture_layout(&wins, kbp));
            if let Err(e) = dev_view.layouts.save(&layouts_path) {
                warn!("saving session: {e:#}");
            }
        }
        for mut w in wins.drain(..) {
            if let Some(m) = w.mirror.take() {
                m.shutdown(&mut w.panel.egui);
            }
            w.panel.destroy(&overlay);
        }
        keyboard.release_all();
        kb.destroy(&overlay);
        for c in &cursors {
            c.destroy(&overlay);
        }
        ghost.destroy(&overlay);
        grip.destroy(&overlay);
        for b in &beams {
            b.destroy(&overlay);
        }
        wrist.destroy(&overlay);
        dash.destroy(&overlay);
        toasts.destroy(&overlay);
        tutorial.destroy(&overlay);
        info!("clean shutdown");
        Ok(())
    }

    fn hand_slot(h: Hand) -> usize {
        match h {
            Hand::Left => 0,
            Hand::Right => 1,
        }
    }

    fn reading(d: &DeviceBattery) -> BatteryReading {
        let label = match (d.kind, d.model.is_empty()) {
            (DeviceKind::Hmd, _) => "HMD".to_string(),
            (DeviceKind::LeftHand, _) => "Left hand".to_string(),
            (DeviceKind::RightHand, _) => "Right hand".to_string(),
            (DeviceKind::Controller, true) => "Controller".to_string(),
            (DeviceKind::Controller, false) => d.model.clone(),
            (DeviceKind::Tracker, true) => "Tracker".to_string(),
            (DeviceKind::Tracker, false) => format!("Tracker · {}", d.model),
        };
        BatteryReading {
            id: d.index,
            label,
            fraction: d.fraction,
            charging: d.charging,
            unknown: d.unknown,
            icon: None,
        }
    }

    /// What OpenVR needs to read a panel's texture: on Windows the raw
    /// `ID3D12Resource*` + `ID3D12CommandQueue*`, on Linux the Vulkan
    /// image and the handles of the device it lives on.
    #[cfg(windows)]
    #[derive(Copy, Clone)]
    struct RawTarget {
        resource: *mut c_void,
        queue: *mut c_void,
    }

    #[cfg(not(windows))]
    struct RawTarget {
        image: rsoverlay_openvr::VulkanImage,
        /// 4 bytes [`after_draw`] copies one pixel into.
        sync: wgpu::Buffer,
    }

    /// Hand the panel's texture to SteamVR.
    ///
    /// # Safety
    /// `raw` must belong to a live texture of the device SteamVR was given,
    /// with all drawing to it submitted (Linux: and the image left in
    /// `TRANSFER_SRC_OPTIMAL`, see [`after_draw`]).
    unsafe fn submit_target(overlay: &rsoverlay_openvr::Overlay<'_>, handle: rsoverlay_openvr::VROverlayHandle_t, raw: &RawTarget) {
        #[cfg(windows)]
        if let Err(e) = overlay.set_texture_d3d12(handle, raw.resource, raw.queue) {
            warn!("SetOverlayTexture (D3D12): {e:#}");
        }
        #[cfg(not(windows))]
        if let Err(e) = overlay.set_texture_vulkan(handle, &raw.image) {
            warn!("SetOverlayTexture (Vulkan): {e:#}");
        }
    }

    /// Windows: nothing to do, D3D12 resources are synchronised through
    /// the queue. Linux: SteamVR reads the image as TRANSFER_SRC_OPTIMAL.
    /// Copying one pixel makes wgpu leave it in that layout, and waiting
    /// for the queue means the drawing is done before SetOverlayTexture.
    #[cfg(windows)]
    fn after_draw(_gpu: &GpuCtx, _tex: &wgpu::Texture, _raw: &RawTarget) {}

    #[cfg(not(windows))]
    fn after_draw(gpu: &GpuCtx, tex: &wgpu::Texture, raw: &RawTarget) {
        let mut enc = gpu.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("steamvr sync") });
        enc.copy_texture_to_buffer(
            tex.as_image_copy(),
            wgpu::ImageCopyBuffer { buffer: &raw.sync, layout: wgpu::ImageDataLayout { offset: 0, bytes_per_row: None, rows_per_image: None } },
            wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
        );
        gpu.queue.submit(Some(enc.finish()));
        gpu.device.poll(wgpu::Maintain::Wait);
    }

    /// Create a BGRA8 texture that wgpu renders into and OpenVR
    /// consumes. The resource is built via `wgpu-hal::dx12` so we can
    /// retain the raw `ID3D12Resource*` + `ID3D12CommandQueue*`
    /// pointers for OpenVR submission.
    #[cfg(windows)]
    fn build_shared_overlay_texture(
        gpu: &GpuCtx,
        width: u32,
        height: u32,
    ) -> Result<(wgpu::Texture, wgpu::TextureView, RawTarget)> {
        use wgpu::{
            Extent3d, TextureDescriptor, TextureDimension, TextureFormat, TextureUsages,
        };

        // Access the raw D3D12 device + queue through wgpu-hal. Both
        // are needed: the device to create the committed resource, the
        // queue so OpenVR can sync with us.
        #[allow(clippy::type_complexity)]
        let built: Result<(d3d12::Resource, *mut c_void, *mut c_void)> = unsafe {
            gpu.device
                .as_hal::<wgpu_hal::api::Dx12, _, _>(|hal_device| -> Result<_> {
                    let hal_device = hal_device
                        .ok_or_else(|| anyhow!("wgpu is not on the DX12 backend"))?;
                    let raw_device = hal_device.raw_device(); // &d3d12::Device
                    let raw_queue = hal_device.raw_queue(); // &d3d12::CommandQueue

                    // CreateCommittedResource with a DEFAULT heap and
                    // RENDER_TARGET | SHADER_RESOURCE flags. OpenVR
                    // transitions state as needed on its own queue
                    // synchronization.
                    let mut raw_res: *mut winapi::um::d3d12::ID3D12Resource =
                        std::ptr::null_mut();
                    let heap_props = winapi::um::d3d12::D3D12_HEAP_PROPERTIES {
                        Type: winapi::um::d3d12::D3D12_HEAP_TYPE_DEFAULT,
                        CPUPageProperty:
                            winapi::um::d3d12::D3D12_CPU_PAGE_PROPERTY_UNKNOWN,
                        MemoryPoolPreference:
                            winapi::um::d3d12::D3D12_MEMORY_POOL_UNKNOWN,
                        CreationNodeMask: 1,
                        VisibleNodeMask: 1,
                    };
                    let desc = winapi::um::d3d12::D3D12_RESOURCE_DESC {
                        Dimension:
                            winapi::um::d3d12::D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                        Alignment: 0,
                        Width: width as u64,
                        Height: height,
                        DepthOrArraySize: 1,
                        MipLevels: 1,
                        Format: winapi::shared::dxgiformat::DXGI_FORMAT_B8G8R8A8_UNORM,
                        SampleDesc: winapi::shared::dxgitype::DXGI_SAMPLE_DESC {
                            Count: 1,
                            Quality: 0,
                        },
                        Layout:
                            winapi::um::d3d12::D3D12_TEXTURE_LAYOUT_UNKNOWN,
                        Flags: winapi::um::d3d12::D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET
                            | winapi::um::d3d12::D3D12_RESOURCE_FLAG_ALLOW_SIMULTANEOUS_ACCESS,
                    };
                    let iid = <winapi::um::d3d12::ID3D12Resource as winapi::Interface>::uuidof();
                    let hr = (*raw_device.as_mut_ptr()).CreateCommittedResource(
                        &heap_props,
                        winapi::um::d3d12::D3D12_HEAP_FLAG_NONE,
                        &desc,
                        winapi::um::d3d12::D3D12_RESOURCE_STATE_COMMON,
                        std::ptr::null(),
                        &iid,
                        &mut raw_res as *mut _ as *mut *mut c_void,
                    );
                    if hr < 0 || raw_res.is_null() {
                        return Err(anyhow!(
                            "CreateCommittedResource failed hr={hr:#x}"
                        ));
                    }
                    let res_void = raw_res as *mut c_void;
                    let queue_void = raw_queue.as_mut_ptr() as *mut c_void;
                    // `d3d12::Resource` is an alias for ComPtr<ID3D12Resource>.
                    let d3d12_resource: d3d12::Resource =
                        d3d12::ComPtr::from_raw(raw_res);
                    Ok((d3d12_resource, res_void, queue_void))
                })
                .ok_or_else(|| anyhow!("wgpu not on the wgpu-core backend"))?
        };
        let (d3d12_resource, res_void, queue_void) = built?;

        let hal_tex = unsafe {
            wgpu_hal::dx12::Device::texture_from_raw(
                d3d12_resource,
                TextureFormat::Bgra8Unorm,
                TextureDimension::D2,
                Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
                1,
                1,
            )
        };

        let desc = TextureDescriptor {
            label: Some("vr-overlay-target"),
            size: Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::Bgra8Unorm,
            usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        };
        let wgpu_tex = unsafe {
            gpu.device
                .create_texture_from_hal::<wgpu_hal::api::Dx12>(hal_tex, &desc)
        };
        let view = wgpu_tex.create_view(&wgpu::TextureViewDescriptor::default());

        Ok((wgpu_tex, view, RawTarget { resource: res_void, queue: queue_void }))
    }

    /// Linux: a plain Vulkan texture. SteamVR copies it with the transfer
    /// queue (`TRANSFER_SRC` = COPY_SRC, `SAMPLED` = TEXTURE_BINDING).
    #[cfg(not(windows))]
    fn build_shared_overlay_texture(gpu: &GpuCtx, width: u32, height: u32) -> Result<(wgpu::Texture, wgpu::TextureView, RawTarget)> {
        let tex = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("vr-overlay-target"),
            size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Bgra8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let image = crate::gpu_vulkan::image_for_steamvr(&gpu.device, &tex, [width, height])?;
        let sync = gpu.device.create_buffer(&wgpu::BufferDescriptor { label: Some("steamvr sync"), size: 4, usage: wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
        let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
        Ok((tex, view, RawTarget { image, sync }))
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use rsoverlay_openvr::pose_offset_pitch;

        #[test]
        fn attach_slugs_roundtrip() {
            for a in Attach::ALL {
                assert_eq!(attach_from_slug(attach_slug(a)), a);
            }
            assert_eq!(attach_from_slug("garbage"), Attach::World);
        }

        const W: (f32, f32) = (0.9, 0.5625);

        #[test]
        fn window_dropped_near_right_edge_snaps_flush_and_centred() {
            let anchor = Affine3A::IDENTITY;
            // Slightly overlapping, a bit low, a bit in front.
            let moving = Affine3A::from_translation(glam::Vec3::new(0.85, -0.05, 0.04));
            let (j, p) = snap_pose(&moving, W, &[(7, anchor, W)]).expect("should snap");
            assert_eq!(j, 7);
            assert!((p.translation.x - (0.9 + SNAP_GAP_M)).abs() < 1e-5);
            assert!(p.translation.y.abs() < 1e-5 && p.translation.z.abs() < 1e-5);
        }

        #[test]
        fn window_dropped_above_snaps_to_top_edge_keeping_offset() {
            let moving = Affine3A::from_translation(glam::Vec3::new(0.3, 0.60, 0.0));
            let (_, p) = snap_pose(&moving, W, &[(0, Affine3A::IDENTITY, W)]).expect("should snap");
            assert!((p.translation.y - (0.5625 + SNAP_GAP_M)).abs() < 1e-5);
            assert!((p.translation.x - 0.3).abs() < 1e-5, "offset along the edge is kept");
        }

        #[test]
        fn windows_turned_to_face_you_still_snap() {
            // Side by side, each facing the head: ~45 degrees apart.
            let beside = Affine3A::from_rotation_translation(glam::Quat::from_rotation_y(0.78), glam::Vec3::new(0.95, 0.0, 0.1));
            assert!(snap_pose(&beside, W, &[(0, Affine3A::IDENTITY, W)]).is_some());
        }

        #[test]
        fn far_away_or_angled_windows_do_not_snap() {
            let far = Affine3A::from_translation(glam::Vec3::new(1.4, 0.0, 0.0));
            assert!(snap_pose(&far, W, &[(0, Affine3A::IDENTITY, W)]).is_none());
            let deep = Affine3A::from_translation(glam::Vec3::new(0.9, 0.0, 0.4));
            assert!(snap_pose(&deep, W, &[(0, Affine3A::IDENTITY, W)]).is_none());
            let turned = Affine3A::from_rotation_translation(glam::Quat::from_rotation_y(1.0), glam::Vec3::new(0.9, 0.0, 0.0));
            assert!(snap_pose(&turned, W, &[(0, Affine3A::IDENTITY, W)]).is_none());
        }

        #[test]
        fn resizing_pushes_docked_neighbours_to_keep_seams_flush() {
            let at = |x: f32, y: f32| Affine3A::from_translation(glam::Vec3::new(x, y, 0.0));
            // Grabbed panel 0.9 × 0.5625 grows to 1.2 × 0.75.
            let (old, new) = (W, (1.2, 0.75));
            // Right neighbour: right edge moved +0.15.
            let right = push_follower(at(0.9, 0.0), old, new);
            assert!((right.translation.x - 1.05).abs() < 1e-5 && right.translation.y.abs() < 1e-5);
            // Neighbour below: bottom edge moved −0.09375; x within span stays.
            let below = push_follower(at(0.2, -0.5625), old, new);
            assert!((below.translation.y + 0.65625).abs() < 1e-5 && (below.translation.x - 0.2).abs() < 1e-5);
            // Shrinking pulls them back in.
            let back = push_follower(right, new, old);
            assert!((back.translation.x - 0.9).abs() < 1e-5);
        }

        #[test]
        fn snap_picks_the_nearest_neighbour() {
            let a = Affine3A::IDENTITY;
            let b = Affine3A::from_translation(glam::Vec3::new(2.0, 0.0, 0.0));
            let moving = Affine3A::from_translation(glam::Vec3::new(1.05, 0.0, 0.0));
            let (j, _) = snap_pose(&moving, W, &[(0, a, W), (1, b, W)]).expect("should snap");
            assert_eq!(j, 1, "1.05 is 0.04 from b's left slot, 0.14 from a's right");
        }

        #[test]
        fn affine_roundtrip() {
            let m = pose_offset_pitch(0.1, 0.2, 0.3, -37.0);
            let back = from_affine(&to_affine(&m));
            for r in 0..3 {
                for c in 0..4 {
                    assert!((m.m[r][c] - back.m[r][c]).abs() < 1e-6);
                }
            }
        }

        #[test]
        fn face_points_visible_side_at_eye_and_stays_level() {
            let p = face(Vec3A::new(1.0, 1.0, -2.0), Vec3A::new(0.0, 1.7, 0.0));
            let to_eye = (Vec3A::new(0.0, 1.7, 0.0) - p.translation).normalize();
            assert!((p.matrix3.z_axis - to_eye).length() < 1e-5);
            assert!(p.matrix3.x_axis.y.abs() < 1e-6, "no roll: x axis stays horizontal");
        }

        #[test]
        fn smoothing_converges_and_is_frame_rate_independent() {
            let a = Affine3A::IDENTITY;
            let b = Affine3A::from_translation(glam::Vec3::new(1.0, 0.0, 0.0));
            let one = smooth(a, b, 0.02, 0.3);
            let two = smooth(smooth(a, b, 0.01, 0.3), b, 0.01, 0.3);
            assert!((one.translation - two.translation).length() < 1e-5);
            let mut p = a;
            for _ in 0..200 {
                p = smooth(p, b, 1.0 / 90.0, 0.3);
            }
            assert!((p.translation - b.translation).length() < 1e-3);
        }

        #[test]
        fn monitor_wall_arcs_around_you_left_to_right() {
            let eye = Vec3A::new(0.0, 1.6, 0.0);
            let p = arc_poses(eye, Vec3A::NEG_Z, &[1.0, 1.0, 1.0], 1.25, 0.05, 0.0);
            assert_eq!(p.len(), 3);
            for q in &p {
                // Same distance, eye height, facing the viewer.
                assert!(((q.translation - eye).length() - 1.25).abs() < 1e-4);
                assert!((q.translation.y - 1.6).abs() < 1e-4);
                let to_eye = (eye - q.translation).normalize();
                assert!(q.matrix3.z_axis.dot(to_eye) > 0.999);
            }
            // Middle straight ahead; left then right, symmetric.
            assert!(p[1].translation.x.abs() < 1e-4 && p[1].translation.z < 0.0);
            assert!(p[0].translation.x < 0.0 && p[2].translation.x > 0.0);
            assert!((p[0].translation.x + p[2].translation.x).abs() < 1e-4);
        }

        #[test]
        fn focus_follows_laser_then_gaze_with_hysteresis() {
            // Laser on a window: that one, whatever the gaze says.
            assert_eq!(pick_focus(Some(1), Some(2), &[(1, 0.0), (2, 40.0)]), Some(2));
            // Gaze: stays on the current window unless another is clearly nearer.
            assert_eq!(pick_focus(Some(1), None, &[(1, 10.0), (2, 6.0)]), Some(1));
            assert_eq!(pick_focus(Some(1), None, &[(1, 20.0), (2, 6.0)]), Some(2));
            assert_eq!(pick_focus(None, None, &[(1, 20.0), (2, 6.0)]), Some(2));
            assert_eq!(pick_focus(Some(1), None, &[]), None);
        }

        #[test]
        fn laser_hits_the_panel_drawn_on_top() {
            // Keyboard (drawn over windows) wins even when a window is nearer.
            assert!(hit_beats((2, 1.2), (WIN0, 0.8)));
            assert!(!hit_beats((WIN0, 0.8), (2, 1.2)));
            // Same layer: nearest wins.
            assert!(hit_beats((WIN0, 0.5), (WIN0 + 1, 0.9)));
        }

        #[test]
        fn stick_does_one_thing_at_a_time() {
            let mut axis = None;
            // Mostly sideways first: scaling, even as it drifts vertical.
            assert_eq!(lock_axis(&mut axis, 0.6, 0.2), (0.6, 0.0));
            assert_eq!(lock_axis(&mut axis, 0.3, 0.9), (0.3, 0.0));
            // Recentred: the next push picks again.
            assert_eq!(lock_axis(&mut axis, 0.0, 0.0), (0.0, 0.0));
            assert_eq!(lock_axis(&mut axis, 0.1, -0.7), (0.0, -0.7));
        }

        #[test]
        fn stick_dead_zone_rescales() {
            assert_eq!(stick(0.1), 0.0);
            assert!((stick(1.0) - 1.0).abs() < 1e-6);
            assert!((stick(-0.6) + 0.5).abs() < 1e-6);
        }

        #[test]
        fn summoned_dashboard_faces_wearer() {
            // HMD at 1.7 m looking down −Z, pitched down 30° — the panel
            // must still be upright, ahead on the floor plane, below eyes.
            let hmd = to_affine(&pose_offset_pitch(0.0, 1.7, 0.0, -30.0));
            let p = summon_pose(&from_affine(&hmd));
            assert!((p.translation.z + DASH_DISTANCE_M).abs() < 1e-5);
            assert!((p.translation.y - (1.7 + DASH_DROP_M)).abs() < 1e-5);
            assert!((p.matrix3.y_axis - Vec3A::Y).length() < 1e-6, "upright");
            // Overlay normal (+Z) points back toward the wearer (+Z here).
            assert!((p.matrix3.z_axis - Vec3A::Z).length() < 1e-6);
        }
    }
}

pub use imp::run;

/// SteamVR's colour-gain settings for `rsoverlay_core::headset`.
struct GainStore<'a>(rsoverlay_openvr::FloatSettings<'a>);

impl rsoverlay_core::headset::Store for GainStore<'_> {
    fn get(&self, k: &str) -> Option<f32> {
        self.0.get_or(rsoverlay_core::headset::SECTION, k, 1.0)
    }
    fn set(&self, k: &str, v: f32) -> bool {
        self.0.set(rsoverlay_core::headset::SECTION, k, v)
    }
    fn remove(&self, k: &str) -> bool {
        self.0.remove(rsoverlay_core::headset::SECTION, k)
    }
}
