//! VR Preview: the headset view, on the desktop.
//!
//! What this is for: design decisions without putting the headset on.
//! A perspective-correct 3D scene places every RSOverlay panel the way
//! the VR shell does (wrist on the off hand, dashboard in front,
//! keyboard low and tilted, windows and widgets around you), each one
//! rendered through the same `EguiPanel` pipeline and the same UI code
//! as VR mode, so what you see here is what the headset shows.
//!
//! Layout presets show RSOverlay the way people actually use it (keys
//! 1-6 switch live, `--scene` picks one at launch):
//!
//! 1. work       editor + notes + terminal arc, stats widget, keyboard
//! 2. gaming     game guide to the side, media / battery widgets, wrist up
//! 3. social     dashboard on Chat, keyboard, notifications + media
//! 4. dashboard  the dashboard with the wrist and a popped-out widget
//! 5. wrist-compact   wrist close-up, compact set (laser on More)
//! 6. wrist-expanded  wrist close-up, everything shown (laser on Less)
//!
//! Window contents are mock apps (`preview_mock`) and media is a demo
//! track, so screenshots never contain the user's real desktop or
//! listening history. Mouse drag looks around, scroll dollies, R resets
//! the view, Esc exits.

use crate::preview_mock::MockApp;
use crate::vr_logic::{edge_handle_angle, edge_handle_draw_point, EdgeHandle, EDGE_HANDLE_SIZE_M};
use anyhow::{Context, Result};
use glam::{Mat4, Vec3};
use rsoverlay_core::RuntimeMode;
use rsoverlay_notify::NotifyChannel;
use rsoverlay_render::{GpuCtx, OverlayTarget};
use rsoverlay_ui::{
    laser::Hand,
    shell::Page,
    views::DevView,
    vrkeyboard::VrKeyboard,
    widgets::WidgetKind,
    window_panel::{self, Attach},
    EguiPanel,
};
use std::sync::Arc;
use std::time::Instant;
use tracing::{info, warn};
use wgpu::util::DeviceExt;
use winit::{
    event::{ElementState, Event, MouseButton, MouseScrollDelta, WindowEvent},
    event_loop::{ControlFlow, EventLoop},
    keyboard::{Key, NamedKey},
    window::WindowBuilder,
};

/// Physical pixels, so `--screenshot` is exactly 1920×1080 on any
/// display scaling (Steam store screenshot size).
const INITIAL_WIN_W: u32 = 1920;
const INITIAL_WIN_H: u32 = 1080;
/// Standing eye height; the viewer faces -Z.
const HEAD: Vec3 = Vec3::new(0.0, 1.6, 0.0);

// Panel textures, pixels-per-point and widths: the VR shell's values
// (`vr.rs`), so text and layout match the headset exactly.
const DASH: PanelSize = PanelSize { tex: (2048, 1280), ppp: 2.0 };
const WRIST: PanelSize = PanelSize { tex: (1200, 1300), ppp: 2.0 };
const WIN: PanelSize = PanelSize { tex: (1920, 1200), ppp: 1.5 };
const WID: PanelSize = PanelSize { tex: (1200, 1000), ppp: 2.0 };
const KB: PanelSize = PanelSize { tex: (2048, 800), ppp: 2.0 };
const TUTORIAL: PanelSize = PanelSize { tex: (800, 540), ppp: 2.0 };
const BEAM_TEX: (u32, u32) = (256, 16);
const BEAM_THICKNESS_M: f32 = 0.0035;

#[derive(Copy, Clone)]
struct PanelSize {
    tex: (u32, u32),
    ppp: f32,
}

#[derive(Clone)]
enum Content {
    Dashboard(Page),
    Wrist { expanded: bool },
    Keyboard,
    Widgets(Vec<WidgetKind>),
    Window(MockApp),
    /// A window cropped to part of it (`[u0, v0, u1, v1]`), or, `true`,
    /// in crop mode: the whole window with that crop outlined.
    CropWindow(MockApp, [f32; 4], bool),
    /// The first-run card, on this step (1-based).
    Tutorial(u8),
}

/// One panel in a preset: what it shows, where it is, and where the
/// laser points on it (uv), if anywhere.
struct Spec {
    content: Content,
    size: PanelSize,
    width_m: f32,
    pose: Mat4,
    laser: Option<(f32, f32)>,
    /// Window resize handle shown outside the window: (hx, hy, pressed).
    /// The laser rests on the handle (outside the panel).
    edge: Option<(i8, i8, bool)>,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Preset {
    Work,
    Gaming,
    Social,
    Dashboard,
    WristCompact,
    WristExpanded,
    /// Wrist close-up with the mic muted (not in `ALL`).
    WristMuted,
    /// Wrist close-up with the session-stat chips on (not in `ALL`).
    WristSession,
    /// Keyboard close-up with the favourites list open (not in `ALL`).
    KeyboardFavs,
    /// Keyboard close-up mid-swipe: the trail and the other readings (not in `ALL`).
    KeyboardSwipe,
    /// Keyboard close-up with a word half typed: suggestions in the bar
    /// (not in `ALL`).
    KeyboardTyping,
    /// The full-size keyboard close-up, with / without its numpad (not in `ALL`).
    KeyboardFull,
    KeyboardFullNoPad,
    /// Dashboard Audio page: volume + the device pickers (not in `ALL`).
    Audio,
    AudioOutputs,
    /// A window cropped to its middle band, big (`--scene crop`), and
    /// crop mode on the same window (`--scene crop-edit`); not in `ALL`.
    Crop,
    CropEdit,
    /// Window edge resize handle: hovered / being dragged (not in `ALL`).
    Resize,
    ResizeDrag,
    /// The handle at the bottom-right corner, beside the toolbar's X (not in `ALL`).
    ResizeX,
    /// The same handle outside the dashboard's corner (not in `ALL`).
    DashResize,
    /// The first-run tutorial card on step 1-6 (`--scene tutorial-3`), with
    /// what that step is about around it (not in `ALL`).
    Tutorial(u8),
}

impl Preset {
    const ALL: [Preset; 6] = [Preset::Work, Preset::Gaming, Preset::Social, Preset::Dashboard, Preset::WristCompact, Preset::WristExpanded];

    fn from_arg(s: Option<&str>) -> Self {
        match s.unwrap_or("dashboard") {
            "work" => Self::Work,
            "gaming" => Self::Gaming,
            "social" => Self::Social,
            "wrist" | "wrist-compact" => Self::WristCompact,
            "wrist-expanded" => Self::WristExpanded,
            "wrist-muted" => Self::WristMuted,
            "wrist-session" => Self::WristSession,
            "keyboard-favs" => Self::KeyboardFavs,
            "keyboard-swipe" => Self::KeyboardSwipe,
            "keyboard-full" => Self::KeyboardFull,
            "keyboard-full-nopad" => Self::KeyboardFullNoPad,
            "audio" => Self::Audio,
            "audio-outputs" => Self::AudioOutputs,
            "crop" => Self::Crop,
            "crop-edit" => Self::CropEdit,
            "resize" => Self::Resize,
            "resize-drag" => Self::ResizeDrag,
            "resize-x" => Self::ResizeX,
            "dash-resize" => Self::DashResize,
            "keyboard-typing" => Self::KeyboardTyping,
            t if t.starts_with("tutorial") => {
                let step = t.rsplit('-').next().and_then(|n| n.parse().ok()).unwrap_or(1);
                Self::Tutorial(step.clamp(1, rsoverlay_ui::tutorial::STEPS as u8))
            }
            _ => Self::Dashboard,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Work => "work",
            Self::Gaming => "gaming",
            Self::Social => "social",
            Self::Dashboard => "dashboard",
            Self::WristCompact => "wrist-compact",
            Self::WristExpanded => "wrist-expanded",
            Self::WristMuted => "wrist-muted",
            Self::WristSession => "wrist-session",
            Self::KeyboardFavs => "keyboard-favs",
            Self::KeyboardSwipe => "keyboard-swipe",
            Self::KeyboardTyping => "keyboard-typing",
            Self::KeyboardFull => "keyboard-full",
            Self::KeyboardFullNoPad => "keyboard-full-nopad",
            Self::Audio => "audio",
            Self::AudioOutputs => "audio-outputs",
            Self::Crop => "crop",
            Self::CropEdit => "crop-edit",
            Self::Resize => "resize",
            Self::ResizeDrag => "resize-drag",
            Self::ResizeX => "resize-x",
            Self::DashResize => "dash-resize",
            Self::Tutorial(_) => "tutorial",
        }
    }

    /// (yaw, pitch, dolly) the preset is framed from.
    fn camera(self) -> (f32, f32, f32) {
        match self {
            Self::Work | Self::Crop | Self::CropEdit | Self::Resize | Self::ResizeDrag | Self::ResizeX => (0.0, -0.20, -0.42),
            Self::DashResize => (-0.10, -0.16, -0.18),
            Self::Gaming => (-0.02, -0.32, -0.05),
            Self::Social => (0.0, -0.30, -0.36),
            Self::Dashboard => (-0.10, -0.16, -0.18),
            Self::WristCompact => (-0.46, -0.60, 0.25),
            // Taller (three rows of status chips): look a little lower, step back.
            Self::WristExpanded | Self::WristMuted | Self::WristSession => (-0.42, -0.70, 0.17),
            Self::KeyboardFavs | Self::KeyboardSwipe | Self::KeyboardTyping => (0.0, -0.46, -0.55),
            Self::KeyboardFull | Self::KeyboardFullNoPad => (0.0, -0.46, -0.8),
            Self::Audio | Self::AudioOutputs => (-0.0, -0.16, -0.18),
            Self::Tutorial(2) => (-0.10, -0.45, -0.25),
            Self::Tutorial(_) => (0.08, -0.22, -0.28),
        }
    }

    fn panels(self) -> Vec<Spec> {
        let wrist = |expanded: bool, pos: Vec3, laser| Spec {
            content: Content::Wrist { expanded },
            size: WRIST,
            width_m: rsoverlay_core::config::WRIST_WIDTH_M,
            pose: face_head(pos),
            laser,
            edge: None,
        };
        let keyboard = |pos: Vec3, laser| Spec { content: Content::Keyboard, size: KB, width_m: 0.75, pose: tilted(pos, -40.0), laser, edge: None };
        let window = |app, yaw, dist, h, w, laser| Spec {
            content: Content::Window(app),
            size: WIN,
            width_m: w,
            pose: face_head(arc(yaw, dist, h)),
            laser,
            edge: None,
        };
        let widget = |tabs: Vec<WidgetKind>, yaw, dist, h| Spec {
            content: Content::Widgets(tabs),
            size: WID,
            width_m: 0.34,
            pose: face_head(arc(yaw, dist, h)),
            laser: None,
            edge: None,
        };
        let dash = |page, yaw, dist, h, laser| Spec {
            content: Content::Dashboard(page),
            size: DASH,
            width_m: 0.85,
            pose: face_head(arc(yaw, dist, h)),
            laser,
            edge: None,
        };
        // The tutorial card where the VR shell puts it: ahead, a little to
        // the right and below eye level. The laser rests on Next, unless the
        // step shows something else being pointed at.
        let card = |step: u8, laser: Option<(f32, f32)>| Spec {
            content: Content::Tutorial(step),
            size: TUTORIAL,
            width_m: 0.5,
            pose: face_head(arc(18.0, 0.8, 1.50)),
            laser,
            edge: None,
        };
        const NEXT: Option<(f32, f32)> = Some((0.81, 0.87));
        match self {
            // A workday in VR: code front and centre, notes and a
            // terminal either side, keyboard under hand.
            Self::Work => vec![
                window(MockApp::Notes, -37.0, 1.15, 1.58, 0.56, None),
                window(MockApp::Editor, 0.0, 1.05, 1.60, 0.9, Some((0.46, 0.34))),
                window(MockApp::Terminal, 37.0, 1.15, 1.54, 0.56, None),
                keyboard(arc(0.0, 0.48, 1.16), None),
            ],
            // Mid-game: a guide pinned off to the side, glanceable
            // widgets, the wrist up for a quick check.
            Self::Gaming => vec![
                window(MockApp::Guide, 30.0, 1.0, 1.50, 0.62, None),
                widget(vec![WidgetKind::NowPlaying, WidgetKind::Macros], -27.0, 0.80, 1.40),
                wrist(true, Vec3::new(-0.02, 1.42, -0.31), Some((0.70, 0.11))),
            ],
            // Social VR: chatting through the dashboard and keyboard,
            // notifications and music to the sides.
            Self::Social => vec![
                dash(Page::Chat, 0.0, 0.78, 1.52, None),
                widget(vec![WidgetKind::Notifications], -40.0, 0.80, 1.58),
                widget(vec![WidgetKind::NowPlaying], 40.0, 0.80, 1.55),
                keyboard(arc(0.0, 0.46, 1.17), Some((0.42, 0.55))),
            ],
            Self::Dashboard => vec![
                widget(vec![WidgetKind::System, WidgetKind::NowPlaying], -40.0, 0.75, 1.52),
                dash(Page::Home, 0.0, 0.72, 1.48, Some((0.07, 0.27))),
            ],
            // The editor cropped to its code band: the same window as in
            // crop-edit, big, beside the whole notes window for scale.
            Self::Crop => {
                let c = CROP_DEMO;
                let mut editor = window(MockApp::Editor, 0.0, 1.05, 1.60, crop_scene_width(c), Some((0.62, 0.42)));
                editor.content = Content::CropWindow(MockApp::Editor, c, false);
                // The panel takes the crop's shape: the toolbar sits right under the strip.
                let crop = rsoverlay_core::crop::CropRect::from_array(c);
                let h = crate::vr_logic::crop_panel_tex_h(crop.aspect_px(CROP_SRC.0, CROP_SRC.1), WIN.tex.0, WIN.tex.1, WIN.ppp, window_panel::TOOLBAR_H + 6.0);
                editor.size = PanelSize { tex: (WIN.tex.0, h), ppp: WIN.ppp };
                editor.laser = Some((0.62, 0.30));
                vec![window(MockApp::Notes, -40.0, 1.15, 1.58, 0.56, None), editor]
            }
            Self::CropEdit => {
                let mut editor = window(MockApp::Editor, 0.0, 1.05, 1.60, 0.9, Some((0.30, 0.72)));
                editor.content = Content::CropWindow(MockApp::Editor, CROP_DEMO, true);
                vec![window(MockApp::Notes, -40.0, 1.15, 1.58, 0.56, None), editor]
            }
            Self::Tutorial(step) => match step {
                1 => vec![card(1, NEXT)],
                // Looking down at the wrist; the laser on More.
                2 => vec![card(2, None), wrist(false, Vec3::new(-0.30, 1.28, -0.40), Some((0.90, 0.07)))],
                3 => vec![card(3, NEXT), window(MockApp::Editor, -24.0, 1.0, 1.55, 0.7, None)],
                4 => {
                    let mut editor = window(MockApp::Editor, -22.0, 1.0, 1.55, 0.8, None);
                    with_handle(&mut editor, 1, 1, false);
                    vec![editor, card(4, None)]
                }
                5 => vec![card(5, NEXT), keyboard(arc(-6.0, 0.48, 1.16), None)],
                _ => vec![card(6, NEXT), dash(Page::Home, -42.0, 0.72, 1.48, None)],
            },
            Self::DashResize => {
                let mut d = dash(Page::Home, 0.0, 0.72, 1.48, None);
                with_handle(&mut d, 1, 1, false);
                vec![widget(vec![WidgetKind::System, WidgetKind::NowPlaying], -40.0, 0.75, 1.52), d]
            }
            Self::ResizeX => {
                let mut editor = window(MockApp::Editor, 0.0, 1.05, 1.60, 0.9, None);
                with_handle(&mut editor, 1, -1, false);
                vec![window(MockApp::Notes, -40.0, 1.15, 1.58, 0.56, None), editor]
            }
            Self::Resize | Self::ResizeDrag => {
                let drag = self == Self::ResizeDrag;
                let mut editor = window(MockApp::Editor, 0.0, 1.05, 1.60, if drag { 1.15 } else { 0.9 }, None);
                with_handle(&mut editor, 1, 1, drag);
                vec![window(MockApp::Notes, -40.0, 1.15, 1.58, 0.56, None), editor]
            }
            Self::WristCompact => vec![wrist(false, Vec3::new(-0.15, 1.30, -0.30), Some((0.90, 0.07)))],
            Self::WristExpanded | Self::WristMuted => vec![wrist(true, Vec3::new(-0.15, 1.30, -0.30), Some((0.90, 0.07)))],
            Self::WristSession => vec![wrist(false, Vec3::new(-0.15, 1.30, -0.30), None)],
            Self::KeyboardFavs => vec![keyboard(arc(0.0, 0.48, 1.16), Some((0.56, 0.07)))],
            Self::KeyboardSwipe => vec![keyboard(arc(0.0, 0.48, 1.16), Some((0.69, 0.47)))],
            Self::KeyboardTyping => vec![keyboard(arc(0.0, 0.48, 1.16), Some((0.42, 0.62)))],
            Self::KeyboardFull | Self::KeyboardFullNoPad => {
                // The panel widens (and gains a row) so keys keep their size.
                let (w, h) = rsoverlay_ui::vrkeyboard::panel_scale(rsoverlay_ui::vrkeyboard::KbLayout::Full, self == Self::KeyboardFull);
                let mut k = keyboard(arc(0.0, 0.48, 1.16), Some((0.62, 0.62)));
                k.size = PanelSize { tex: ((KB.tex.0 as f32 * w).round() as u32, (KB.tex.1 as f32 * h).round() as u32), ppp: KB.ppp };
                k.width_m *= w;
                vec![k]
            }
            Self::Audio | Self::AudioOutputs => vec![dash(Page::Audio, 0.0, 0.72, 1.48, None)],
        }
    }
}

/// The crop the `crop` / `crop-edit` scenes show: a wide band of the
/// editor's middle.
const CROP_DEMO: [f32; 4] = [0.0, 0.30, 1.0, 0.66];
/// Size of the mock window the crop scenes pretend to capture.
const CROP_SRC: (u32, u32) = (1920, 1080);

/// Panel width for the cropped editor in the `crop` scene: the same
/// metres per source pixel as the whole window at 0.9 m (what the VR
/// shell does when a crop is applied).
fn crop_scene_width(c: [f32; 4]) -> f32 {
    let crop = rsoverlay_core::crop::CropRect::from_array(c);
    let content = (WIN.tex.0 as f32 / WIN.ppp, WIN.tex.1 as f32 / WIN.ppp - window_panel::TOOLBAR_H - 6.0);
    let (w, h) = crop.size_px(CROP_SRC.0, CROP_SRC.1);
    crate::vr_logic::crop_resized_width(0.9, content, (CROP_SRC.0 as f32, CROP_SRC.1 as f32), (w as f32, h as f32))
}

/// A mock window as the VR shell draws it with a crop: only the cropped
/// part of the (virtual 1920 x 1080) window, filling the panel's content
/// box at its own proportions; in crop mode, the whole window with the
/// crop outlined.
fn paint_crop_window(ui: &mut egui::Ui, body: egui::Rect, app: MockApp, c: [f32; 4], edit: bool, accent: egui::Color32) {
    use rsoverlay_core::crop::CropRect;
    let crop = CropRect::from_array(c);
    let aspect = if edit { CROP_SRC.0 as f32 / CROP_SRC.1 as f32 } else { crop.aspect_px(CROP_SRC.0, CROP_SRC.1) };
    let (w, h) = window_panel::fit(aspect, body.width(), body.height());
    let shown = egui::Rect::from_center_size(body.center(), egui::vec2(w, h));
    if edit {
        app.paint(ui, shown);
        window_panel::paint_crop_overlay(ui.painter(), shown, crop, false, accent);
        return;
    }
    let (vw, vh) = (shown.width() / crop.width(), shown.height() / crop.height());
    let full = egui::Rect::from_min_size(shown.min - egui::vec2(crop.u0 * vw, crop.v0 * vh), egui::vec2(vw, vh));
    let mut clipped = ui.child_ui(shown, egui::Layout::default());
    clipped.set_clip_rect(shown);
    app.paint(&clipped, full);
}

/// Shows the resize handle `(hx, hy)` outside `spec`'s window, with the
/// laser resting on it (in the ring around the window, beside the
/// toolbar's X for a bottom corner).
fn with_handle(spec: &mut Spec, hx: i8, hy: i8, pressed: bool) {
    let (w, h) = (spec.width_m, spec.width_m * spec.size.tex.1 as f32 / spec.size.tex.0 as f32);
    let (x, y) = edge_handle_draw_point(EdgeHandle { hx, hy }, (w, h));
    spec.laser = Some((x / w + 0.5, 0.5 - y / h));
    spec.edge = Some((hx, hy, pressed));
}

/// A point on a circle around the head: `yaw_deg` right of straight
/// ahead, `dist` metres out, at `height`.
fn arc(yaw_deg: f32, dist: f32, height: f32) -> Vec3 {
    let a = yaw_deg.to_radians();
    Vec3::new(a.sin() * dist, height, -a.cos() * dist)
}

/// Upright panel at `pos` facing the head (no roll).
fn face_head(pos: Vec3) -> Mat4 {
    let z = (HEAD - pos).normalize();
    let x = Vec3::Y.cross(z).normalize();
    let y = z.cross(x);
    Mat4::from_cols(x.extend(0.0), y.extend(0.0), z.extend(0.0), pos.extend(1.0))
}

/// Facing the head, then pitched about its own horizontal axis
/// (keyboard tilted up, wrist turned toward the face).
fn tilted(pos: Vec3, pitch_deg: f32) -> Mat4 {
    let flat = (HEAD - pos) * Vec3::new(1.0, 0.0, 1.0);
    let z = flat.normalize();
    let x = Vec3::Y.cross(z).normalize();
    let y = z.cross(x);
    Mat4::from_cols(x.extend(0.0), y.extend(0.0), z.extend(0.0), pos.extend(1.0)) * Mat4::from_rotation_x(pitch_deg.to_radians())
}

/// A live panel: its own egui context + texture + GPU quad.
struct Panel {
    spec: Spec,
    egui: EguiPanel,
    target: OverlayTarget,
    points: egui::Vec2,
    quad: Quad,
}

impl Panel {
    fn height_m(&self) -> f32 {
        self.spec.width_m * self.spec.size.tex.1 as f32 / self.spec.size.tex.0 as f32
    }

    /// World point under panel uv (u right, v down).
    fn world_at(&self, (u, v): (f32, f32)) -> Vec3 {
        self.spec.pose.transform_point3(Vec3::new((u - 0.5) * self.spec.width_m, (0.5 - v) * self.height_m(), 0.0))
    }
}

struct Quad {
    buf: wgpu::Buffer,
    bg: wgpu::BindGroup,
}

pub fn run(
    _notify: Option<NotifyChannel>,
    test: crate::preview::TestHooks,
    app_config: rsoverlay_core::Config,
    _config_path: std::path::PathBuf,
) -> Result<()> {
    let event_loop = EventLoop::new().context("event loop")?;
    // Store shots need the exact size; otherwise fit the monitor's work
    // area (never under the taskbar), centred.
    let want = winit::dpi::PhysicalSize::new(INITIAL_WIN_W, INITIAL_WIN_H);
    let mut builder = WindowBuilder::new();
    builder = match &test.screenshot {
        Some(_) => builder.with_inner_size(want),
        None => {
            let scale = event_loop.primary_monitor().map_or(1.0, |m| m.scale_factor());
            let l = want.to_logical::<f64>(scale);
            let (size, pos) = crate::preview::fit_to_monitor(&event_loop, (l.width, l.height));
            let b = builder.with_inner_size(size);
            match pos {
                Some(p) => b.with_position(p),
                None => b,
            }
        }
    };
    let window = Arc::new(
        builder
            .with_title("RSOverlay — VR Preview  (1 work · 2 gaming · 3 social · 4 dashboard · 5 wrist · 6 wrist expanded · R reset view)")
            .with_min_inner_size(winit::dpi::LogicalSize::new(800u32, 600u32))
            .build(&event_loop)
            .context("creating VR preview window")?,
    );

    let gpu = pollster::block_on(GpuCtx::new(RuntimeMode::Preview))?;
    let surface = gpu.instance.create_surface(window.clone()).context("creating wgpu surface")?;
    let size = window.inner_size();
    let caps = surface.get_capabilities(&gpu.adapter);
    let surface_format = caps.formats.iter().copied().find(|f| f.is_srgb()).unwrap_or(caps.formats[0]);
    let mut config = wgpu::SurfaceConfiguration {
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        format: surface_format,
        width: size.width.max(1),
        height: size.height.max(1),
        present_mode: wgpu::PresentMode::AutoVsync,
        alpha_mode: caps.alpha_modes[0],
        view_formats: vec![],
        desired_maximum_frame_latency: 2,
    };
    surface.configure(&gpu.device, &config);

    // The preview has no headset to read batteries or a media session
    // from: demo data stands in (and keeps screenshots private).
    let mut hooks = test.clone();
    hooks.demo_batteries = true;
    let mut dev_view = DevView::default();
    crate::preview::seed_dev_view(&mut dev_view, &app_config, &hooks);
    if let Some(t) = &hooks.theme {
        rsoverlay_ui::theme::set_mode(rsoverlay_ui::theme::Mode::from_key(t));
    }
    dev_view.dock_layout = true;
    dev_view.set_demo_media("Northern Lights", "Ambient Works");
    // A made-up cover for the Media theme (shown on the wrist scenes).
    dev_view.set_demo_art();
    // The volume mixer lists the PC's real audio apps; keep it out.
    dev_view.show_volume = false;
    let mut keyboard = VrKeyboard::default();

    let scene = SceneRenderer::new(&gpu, surface_format)?;
    let beam_tex = OverlayTarget::new(&gpu, BEAM_TEX.0, BEAM_TEX.1);
    {
        let mut e = EguiPanel::new(&gpu.device, beam_tex.format, BEAM_TEX.0, BEAM_TEX.1);
        e.set_pixels_per_point(1.0);
        e.set_clear(wgpu::Color::TRANSPARENT);
        let raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(BEAM_TEX.0 as f32, BEAM_TEX.1 as f32))),
            ..Default::default()
        };
        e.render(&gpu.device, &gpu.queue, &beam_tex.view, raw, rsoverlay_ui::shell::paint_beam);
    }
    let beam = scene.quad(&gpu, &beam_tex.view);
    let grip_tex = OverlayTarget::new(&gpu, 256, 256);
    let mut grip_egui = EguiPanel::new(&gpu.device, grip_tex.format, 256, 256);
    grip_egui.set_pixels_per_point(1.0);
    grip_egui.set_clear(wgpu::Color::TRANSPARENT);
    let grip = scene.quad(&gpu, &grip_tex.view);

    let mut preset = Preset::from_arg(test.scene.as_deref());
    // Wrist close-ups show the Media theme's album cover; the wide scenes
    // keep the default accent so the overview reads as one product.
    let media_theme = |p: Preset| matches!(p, Preset::WristCompact | Preset::WristExpanded | Preset::WristMuted | Preset::WristSession);
    dev_view.media_theme = media_theme(preset);
    // The preview never touches the real microphone: the Mic button shows
    // a made-up state (muted in the wrist-muted scene).
    dev_view.demo_mic = Some(preset == Preset::WristMuted);
    // Made-up session stats (a wired headset an hour in).
    dev_view.session = Some(rsoverlay_core::session::SessionStats {
        turns: Some(1.5),
        walked_m: 842.0,
        frames: Some(rsoverlay_core::session::FrameCounts { presents: 412_000, dropped: 38, reprojected: 5_150 }),
    });
    if preset == Preset::WristSession {
        use rsoverlay_ui::wrist::compact as wc;
        dev_view.wrist_compact = rsoverlay_core::config::DEFAULT_WRIST_COMPACT | wc::TURNS | wc::WALKED | wc::FRAMES;
    }
    if matches!(preset, Preset::KeyboardFull | Preset::KeyboardFullNoPad) {
        keyboard.layout = rsoverlay_ui::vrkeyboard::KbLayout::Full;
        keyboard.hide_numpad = preset == Preset::KeyboardFullNoPad;
        keyboard.suggestions = true;
        keyboard.set_word_for_preview("keyb");
    }
    if preset == Preset::KeyboardTyping {
        keyboard.suggestions = true;
        keyboard.target = Some("Discord".into());
        keyboard.set_word_for_preview("keyb");
    }
    if preset == Preset::KeyboardSwipe {
        keyboard.swipe_typing = true;
        keyboard.set_swipe_for_preview("hello");
    }
    if preset == Preset::KeyboardFavs {
        keyboard.fav_open = true;
        keyboard.fav_current = Some(0);
        keyboard.favs = [("Desk", "Compact · 75 cm · 100%"), ("Couch, big", "Full · 120 cm · 70%"), ("Chatbox", "Minimal · 60 cm · 100%")]
            .into_iter()
            .map(|(n, s)| rsoverlay_ui::vrkeyboard::FavRow { name: n.into(), summary: s.into() })
            .collect();
    }
    if matches!(preset, Preset::Audio | Preset::AudioOutputs) {
        dev_view.set_demo_audio((preset == Preset::AudioOutputs).then_some(rsoverlay_audio::devices::Flow::Output));
    }
    let mut panels = build(&gpu, &scene, preset);
    let mut camera = OrbitCamera::framing(preset);
    let mut input = InputState::default();
    let started = Instant::now();
    let mut last = Instant::now();
    let mut frame_counter: u64 = 0;
    let screenshot_path = test.screenshot.clone();
    let exit_after = test.exit_after;

    info!("VR preview: scene '{}' — 1-6 switch presets, drag to look, scroll to dolly, R resets, Esc exits", preset.name());

    event_loop.set_control_flow(ControlFlow::Poll);
    event_loop.run(move |event, elwt| match event {
        Event::WindowEvent { event, window_id } if window_id == window.id() => match event {
            WindowEvent::CloseRequested => elwt.exit(),
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => match event.logical_key {
                Key::Named(NamedKey::Escape) => elwt.exit(),
                Key::Character(ref c) => {
                    let c = c.as_str();
                    if let Some(p) = c.parse::<usize>().ok().and_then(|n| n.checked_sub(1)).and_then(|i| Preset::ALL.get(i)) {
                        preset = *p;
                        dev_view.media_theme = media_theme(preset);
                        panels = build(&gpu, &scene, preset);
                        camera = OrbitCamera::framing(preset);
                        info!("VR preview: scene '{}'", preset.name());
                    } else if c.eq_ignore_ascii_case("r") {
                        camera = OrbitCamera::framing(preset);
                    }
                }
                _ => {}
            },
            WindowEvent::Resized(new_size) => {
                config.width = new_size.width.max(1);
                config.height = new_size.height.max(1);
                surface.configure(&gpu.device, &config);
            }
            WindowEvent::MouseInput { state, button: MouseButton::Left, .. } => {
                input.dragging = state == ElementState::Pressed;
            }
            WindowEvent::CursorMoved { position, .. } => {
                let new = (position.x as f32, position.y as f32);
                if input.dragging {
                    camera.orbit(new.0 - input.last.0, new.1 - input.last.1);
                }
                input.last = new;
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let dy = match delta {
                    MouseScrollDelta::LineDelta(_, y) => y,
                    MouseScrollDelta::PixelDelta(p) => (p.y as f32) / 50.0,
                };
                camera.dolly(dy);
            }
            WindowEvent::RedrawRequested => {
                let time = started.elapsed().as_secs_f64();
                let dt = last.elapsed().as_secs_f32();
                last = Instant::now();
                dev_view.frame = dev_view.frame.wrapping_add(1);
                dev_view.last_fps = 1.0 / dt.max(1e-5);
                dev_view.show_keyboard = panels.iter().any(|p| matches!(p.spec.content, Content::Keyboard));
                // Pop-up toasts land on top of whatever card is there; the
                // scenes show notifications in their widget instead.
                dev_view.dismiss_toasts();
                let accent = dev_view.effective_accent();

                // 1. Every panel draws its real UI into its texture.
                for p in panels.iter_mut() {
                    let cursor = p.spec.laser.map(|(u, v)| egui::pos2(u * p.points.x, v * p.points.y));
                    let raw = egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, p.points)),
                        time: Some(time),
                        predicted_dt: dt.clamp(1.0 / 240.0, 0.1),
                        events: cursor.map(egui::Event::PointerMoved).into_iter().collect(),
                        ..Default::default()
                    };
                    let content = p.spec.content.clone();
                    let (edge, width_m) = (p.spec.edge, p.spec.width_m);
                    p.egui.render(&gpu.device, &gpu.queue, &p.target.view, raw, |ctx| {
                        match content {
                            Content::Dashboard(page) => {
                                dev_view.page = page;
                                dev_view.ui_with(ctx, None);
                            }
                            Content::Wrist { expanded } => {
                                dev_view.wrist_expanded = expanded;
                                let _ = dev_view.wrist_ui(ctx);
                            }
                            Content::Tutorial(step) => {
                                let mut t = rsoverlay_ui::tutorial::Tutorial::default();
                                t.start();
                                for _ in 1..step {
                                    t.next();
                                }
                                t.controller = rsoverlay_ui::tutorial::Controller::Index;
                                t.wrist_side = "left";
                                t.ui(ctx, accent);
                            }
                            Content::Keyboard => {
                                let hands = [(Hand::Right, cursor, 0.0)];
                                let _ = keyboard.frame(ctx, &hands, time, accent, false);
                            }
                            Content::Widgets(tabs) => {
                                let _ = dev_view.widget_ui(ctx, &tabs, 0, Attach::World, false, None, None);
                            }
                            Content::CropWindow(app, crop, edit) => {
                                egui::CentralPanel::default().frame(egui::Frame::none()).show(ctx, |ui| {
                                    let full = ui.max_rect();
                                    let bar = egui::Rect::from_min_max(egui::pos2(full.left(), full.bottom() - window_panel::TOOLBAR_H), full.max);
                                    let body = egui::Rect::from_min_max(full.min, egui::pos2(full.right(), bar.top() - 6.0));
                                    paint_crop_window(ui, body, app, crop, edit, accent);
                                    if edit {
                                        let _ = window_panel::crop_bar(ui, bar, true, accent);
                                    } else {
                                        let mut opacity = 1.0;
                                        let menu = window_panel::WindowMenu { resizable: true, resize_note: None, smooth: false, tilt: Some(false), snap: Some(true), switch: true, crop: Some(true) };
                                        let _ = window_panel::toolbar(ui, bar, app.title(), None, Attach::World, false, None, Some(menu), Some(&mut opacity), accent);
                                    }
                                });
                            }
                            Content::Window(app) => {
                                egui::CentralPanel::default().frame(egui::Frame::none()).show(ctx, |ui| {
                                    let full = ui.max_rect();
                                    let bar = egui::Rect::from_min_max(egui::pos2(full.left(), full.bottom() - window_panel::TOOLBAR_H), full.max);
                                    let body = egui::Rect::from_min_max(full.min, egui::pos2(full.right(), bar.top() - 6.0));
                                    app.paint(ui, body);
                                    let mut opacity = 1.0;
                                    let _ = window_panel::toolbar(ui, bar, app.title(), None, Attach::World, false, None, Some(window_panel::WindowMenu { resizable: true, resize_note: None, smooth: false, tilt: Some(false), snap: Some(true), switch: true, crop: Some(false) }), Some(&mut opacity), accent);
                                });
                            }
                        }
                        if let Some((_, _, pressed)) = edge {
                            if pressed {
                                rsoverlay_ui::shell::paint_grab_hud(ctx, rsoverlay_ui::shell::GrabHud { width_m, dist_m: 0.0, resizing: true }, accent);
                            }
                        }
                        rsoverlay_ui::laser::paint_cursor(ctx, cursor.map(|c| (c, false)), accent);
                    });
                }

                // 2. The 3D scene: floor, panels far-to-near, beams.
                let frame = match surface.get_current_texture() {
                    Ok(f) => f,
                    Err(wgpu::SurfaceError::Lost | wgpu::SurfaceError::Outdated) => {
                        surface.configure(&gpu.device, &config);
                        return;
                    }
                    Err(e) => {
                        warn!("surface error: {e:?}");
                        return;
                    }
                };
                let view = frame.texture.create_view(&wgpu::TextureViewDescriptor::default());
                let eye = camera.eye();
                let mut order: Vec<usize> = (0..panels.len()).collect();
                let dist = |p: &Panel| p.spec.pose.w_axis.truncate().distance(eye);
                order.sort_by(|&a, &b| dist(&panels[b]).total_cmp(&dist(&panels[a])));
                let mut draws: Vec<&Quad> = Vec::new();
                for &i in &order {
                    let p = &panels[i];
                    scene.write_quad(&gpu, &p.quad, p.spec.pose, p.spec.width_m, p.height_m(), [1.0; 4]);
                    draws.push(&p.quad);
                }
                // The resize handle floats outside its window's edge.
                let raw = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(256.0, 256.0))),
                    time: Some(time),
                    ..Default::default()
                };
                grip_egui.render(&gpu.device, &gpu.queue, &grip_tex.view, raw, rsoverlay_ui::shell::paint_resize_handle);
                for p in panels.iter() {
                    if let Some((hx, hy, pressed)) = p.spec.edge {
                        let h = EdgeHandle { hx, hy };
                        let (x, y) = edge_handle_draw_point(h, (p.spec.width_m, p.height_m()));
                        let pose = p.spec.pose * Mat4::from_translation(Vec3::new(x, y, 0.004)) * Mat4::from_rotation_z(edge_handle_angle(h));
                        let a = accent;
                        let tint = if pressed { [a.r() as f32 / 255.0, a.g() as f32 / 255.0, a.b() as f32 / 255.0, 1.0] } else { [1.0; 4] };
                        scene.write_quad(&gpu, &grip, pose, EDGE_HANDLE_SIZE_M, EDGE_HANDLE_SIZE_M, tint);
                        draws.push(&grip);
                    }
                }
                // One beam, from the right hand to whatever it points at.
                if let Some(p) = panels.iter().find(|p| p.spec.laser.is_some()) {
                    let to = p.world_at(p.spec.laser.unwrap_or_default());
                    let from = Vec3::new(0.20, 1.12, -0.22);
                    let (pose, len) = beam_pose(from, to, eye);
                    let a = accent;
                    let tint = [a.r() as f32 / 255.0, a.g() as f32 / 255.0, a.b() as f32 / 255.0, 0.9];
                    scene.write_quad(&gpu, &beam, pose, len, BEAM_THICKNESS_M, tint);
                    draws.push(&beam);
                }
                let aspect = config.width as f32 / config.height.max(1) as f32;
                scene.render(&gpu, &camera, accent, aspect, &view, &draws);

                frame_counter = frame_counter.wrapping_add(1);
                if exit_after == Some(frame_counter) {
                    if let Some(path) = &screenshot_path {
                        match crate::preview::save_surface_as_png(&gpu, &frame.texture, config.width, config.height, path) {
                            Ok(n) => info!("wrote screenshot {} ({} bytes)", path.display(), n),
                            Err(e) => warn!("screenshot failed: {e:#}"),
                        }
                    }
                    info!("--exit-after {frame_counter} reached; clean exit");
                    elwt.exit();
                }
                frame.present();
            }
            _ => {}
        },
        Event::AboutToWait => window.request_redraw(),
        _ => {}
    })?;
    Ok(())
}

fn build(gpu: &GpuCtx, scene: &SceneRenderer, preset: Preset) -> Vec<Panel> {
    preset
        .panels()
        .into_iter()
        .map(|spec| {
            let (w, h) = spec.size.tex;
            let target = OverlayTarget::new(gpu, w, h);
            let mut egui = EguiPanel::new(&gpu.device, target.format, w, h);
            egui.set_pixels_per_point(spec.size.ppp);
            // Transparent like the VR panels: rounded corners show the
            // world behind.
            egui.set_clear(wgpu::Color::TRANSPARENT);
            let points = egui::vec2(w as f32, h as f32) / spec.size.ppp;
            let quad = scene.quad(gpu, &target.view);
            Panel { spec, egui, target, points, quad }
        })
        .collect()
}

/// A camera-facing strip from `from` to `to`; returns (pose, length).
fn beam_pose(from: Vec3, to: Vec3, eye: Vec3) -> (Mat4, f32) {
    let d = to - from;
    let len = d.length().max(1e-4);
    let x = d / len;
    let mid = from + d * 0.5;
    let to_eye = eye - mid;
    let z = (to_eye - x * to_eye.dot(x)).normalize_or_zero();
    let z = if z == Vec3::ZERO { Vec3::Z } else { z };
    let y = z.cross(x);
    (Mat4::from_cols(x.extend(0.0), y.extend(0.0), z.extend(0.0), mid.extend(1.0)), len)
}

#[derive(Default)]
struct InputState {
    dragging: bool,
    last: (f32, f32),
}

/// First-person look + dolly camera: a standing user turning their head.
struct OrbitCamera {
    yaw: f32,
    pitch: f32,
    dolly: f32,
}

impl OrbitCamera {
    fn framing(preset: Preset) -> Self {
        let (yaw, pitch, dolly) = preset.camera();
        Self { yaw, pitch, dolly }
    }

    fn orbit(&mut self, dx: f32, dy: f32) {
        // Typical SteamVR mouse-look sensitivity: ~0.3° per screen pixel.
        self.yaw -= dx.to_radians() * 0.3;
        self.pitch -= dy.to_radians() * 0.3;
        self.pitch = self.pitch.clamp(-1.4, 1.4);
    }

    fn dolly(&mut self, amount: f32) {
        self.dolly = (self.dolly - amount * 0.1).clamp(-0.6, 1.2);
    }

    fn eye(&self) -> Vec3 {
        HEAD + self.forward() * self.dolly
    }

    fn forward(&self) -> Vec3 {
        Vec3::new(self.pitch.cos() * self.yaw.sin(), self.pitch.sin(), -self.pitch.cos() * self.yaw.cos())
    }

    fn view(&self) -> Mat4 {
        let eye = self.eye();
        Mat4::look_at_rh(eye, eye + self.forward(), Vec3::Y)
    }

    fn proj(&self, aspect: f32) -> Mat4 {
        // Narrower than a headset's ~100°: a flat 16:9 shot at 100° makes
        // everything small and stretched at the edges.
        let hfov_rad = 80f32.to_radians();
        let vfov = 2.0 * ((hfov_rad * 0.5).tan() / aspect).atan();
        Mat4::perspective_rh(vfov, aspect, 0.05, 100.0)
    }
}

struct SceneRenderer {
    camera_buf: wgpu::Buffer,
    camera_bg: wgpu::BindGroup,
    quad_bgl: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    quad_pipeline: wgpu::RenderPipeline,
    grid_pipeline: wgpu::RenderPipeline,
}

impl SceneRenderer {
    fn new(gpu: &GpuCtx, surface_format: wgpu::TextureFormat) -> Result<Self> {
        let d = &gpu.device;
        let shader = d.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("vr-scene-shader"),
            source: wgpu::ShaderSource::Wgsl(include_str!("scene.wgsl").into()),
        });
        let camera_buf = d.create_buffer(&wgpu::BufferDescriptor {
            label: Some("vr-camera"),
            size: std::mem::size_of::<CameraGpu>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let uniform = |binding, visibility| wgpu::BindGroupLayoutEntry {
            binding,
            visibility,
            ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
            count: None,
        };
        let camera_bgl = d.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("vr-camera-bgl"),
            entries: &[uniform(0, wgpu::ShaderStages::VERTEX | wgpu::ShaderStages::FRAGMENT)],
        });
        let camera_bg = d.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("vr-camera-bg"),
            layout: &camera_bgl,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: camera_buf.as_entire_binding() }],
        });
        let quad_bgl = d.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("vr-quad-bgl"),
            entries: &[
                uniform(0, wgpu::ShaderStages::VERTEX | wgpu::ShaderStages::FRAGMENT),
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let sampler = d.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("vr-overlay-sampler"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::FilterMode::Nearest,
            ..Default::default()
        });
        let pipeline = |label, layouts: &[&wgpu::BindGroupLayout], vs, fs, blend| {
            let layout = d.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some(label), bind_group_layouts: layouts, push_constant_ranges: &[] });
            d.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(&layout),
                vertex: wgpu::VertexState { module: &shader, entry_point: vs, buffers: &[] },
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: fs,
                    targets: &[Some(wgpu::ColorTargetState { format: surface_format, blend: Some(blend), write_mask: wgpu::ColorWrites::ALL })],
                }),
                primitive: wgpu::PrimitiveState { cull_mode: None, ..Default::default() },
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                multiview: None,
            })
        };
        // Panel textures are premultiplied (egui output over a
        // transparent clear), so blend them as such.
        let quad_pipeline = pipeline("vr-quad", &[&camera_bgl, &quad_bgl], "vs_quad", "fs_quad", wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING);
        let grid_pipeline = pipeline("vr-grid", &[&camera_bgl], "vs_grid", "fs_grid", wgpu::BlendState::REPLACE);
        Ok(Self { camera_buf, camera_bg, quad_bgl, sampler, quad_pipeline, grid_pipeline })
    }

    fn quad(&self, gpu: &GpuCtx, texture: &wgpu::TextureView) -> Quad {
        let buf = gpu.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("vr-quad"),
            contents: bytemuck::bytes_of(&QuadGpu { model: Mat4::IDENTITY.to_cols_array_2d(), params: [0.0; 4], tint: [1.0; 4] }),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });
        let bg = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("vr-quad-bg"),
            layout: &self.quad_bgl,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: buf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(texture) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(&self.sampler) },
            ],
        });
        Quad { buf, bg }
    }

    fn write_quad(&self, gpu: &GpuCtx, q: &Quad, pose: Mat4, w: f32, h: f32, tint: [f32; 4]) {
        let data = QuadGpu { model: pose.to_cols_array_2d(), params: [0.0, w, h, 0.0], tint };
        gpu.queue.write_buffer(&q.buf, 0, bytemuck::bytes_of(&data));
    }

    fn render(&self, gpu: &GpuCtx, camera: &OrbitCamera, accent: egui::Color32, aspect: f32, view: &wgpu::TextureView, quads: &[&Quad]) {
        let vp = camera.proj(aspect) * camera.view();
        let eye = camera.eye();
        let cam = CameraGpu {
            view_proj: vp.to_cols_array_2d(),
            eye: [eye.x, eye.y, eye.z, 0.0],
            accent: [accent.r() as f32 / 255.0, accent.g() as f32 / 255.0, accent.b() as f32 / 255.0, 1.0],
        };
        gpu.queue.write_buffer(&self.camera_buf, 0, bytemuck::bytes_of(&cam));
        let mut enc = gpu.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("vr-scene-enc") });
        {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("vr-scene-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            pass.set_pipeline(&self.grid_pipeline);
            pass.set_bind_group(0, &self.camera_bg, &[]);
            pass.draw(0..6, 0..1);
            pass.set_pipeline(&self.quad_pipeline);
            for q in quads {
                pass.set_bind_group(1, &q.bg, &[]);
                pass.draw(0..6, 0..1);
            }
        }
        gpu.queue.submit(Some(enc.finish()));
    }
}

#[repr(C)]
#[derive(Copy, Clone, bytemuck::Pod, bytemuck::Zeroable)]
struct CameraGpu {
    view_proj: [[f32; 4]; 4],
    eye: [f32; 4],
    accent: [f32; 4],
}

#[repr(C)]
#[derive(Copy, Clone, bytemuck::Pod, bytemuck::Zeroable)]
struct QuadGpu {
    model: [[f32; 4]; 4],
    // x = curvature in [0,1], y = width in metres, z = height in
    // metres, w reserved.
    params: [f32; 4],
    // rgb = colour multiplier (beam tint), a = opacity.
    tint: [f32; 4],
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panels_face_the_viewer() {
        for preset in Preset::ALL {
            for s in preset.panels() {
                let pos = s.pose.w_axis.truncate();
                let normal = s.pose.z_axis.truncate();
                assert!(normal.dot((HEAD - pos).normalize()) > 0.5, "{preset:?}: a panel faces away");
            }
        }
    }

    #[test]
    fn beam_spans_its_endpoints() {
        let (from, to) = (Vec3::new(0.2, 1.1, -0.2), Vec3::new(0.0, 1.5, -1.0));
        let (pose, len) = beam_pose(from, to, HEAD);
        assert!((pose.transform_point3(Vec3::new(-len / 2.0, 0.0, 0.0)) - from).length() < 1e-4);
        assert!((pose.transform_point3(Vec3::new(len / 2.0, 0.0, 0.0)) - to).length() < 1e-4);
    }
}
