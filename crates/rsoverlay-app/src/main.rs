//! RSOverlay application entry point.
//!
//! Run modes:
//! - no flag (default): VR when SteamVR and a headset are available,
//!   otherwise the desktop window — so double-clicking the exe just works.
//! - `--vr`: VR only (fails without SteamVR / a headset).
//! - `--desktop` (alias `--preview`): the desktop window, no HMD needed.
//! - `--vr-preview`: every VR panel in 3D on the desktop.
//!
//! A tokio runtime is started once in `main` and lives for the entire
//! process. It hosts the notification websocket server (and any other async
//! work later), independent of the UI mode.

// A GUI app: double-clicking never opens a console window. Run from a
// terminal, it re-attaches to that console (see `attach_console`).
#![cfg_attr(windows, windows_subsystem = "windows")]

mod mirror_source;
#[cfg(not(windows))]
mod mirror_linux;
#[cfg(not(windows))]
mod gpu_vulkan;
#[cfg(not(windows))]
mod dmabuf_import;
mod device_icons;
mod dictation;
mod discord_mute;
mod preview;
mod preview_dev;
mod preview_mock;
mod preview_vr;
mod selftest;
mod snapshot;
mod vr;
mod vr_logic;

/// GitHub builds tell users about new releases; the Steam build doesn't
/// (Steam updates it).
pub(crate) const UPDATE_CHECKS: bool = !cfg!(feature = "steam");

use anyhow::Result;
use clap::Parser;
use rsoverlay_core::RuntimeMode;
use rsoverlay_notify::{spawn as spawn_notify, NotifyConfig};
use rsoverlay_osc::spawn as spawn_osc;
use std::net::SocketAddr;
use tracing::info;
use tracing_subscriber::EnvFilter;

#[derive(Parser, Debug)]
#[command(name = "rsoverlay", version = rsoverlay_core::update::CURRENT, about = "Open-source SteamVR overlay")]
struct Args {
    /// Desktop window (no headset needed). Without any mode flag,
    /// RSOverlay picks VR when SteamVR and a headset are available.
    #[arg(long, alias = "desktop", conflicts_with_all = ["vr", "vr_preview"])]
    preview: bool,

    /// Internal: started by the updater; wait for the old process (this
    /// pid) to exit before starting.
    #[arg(long, hide = true, value_name = "PID")]
    after_update: Option<u32>,

    /// VR only: fail instead of falling back to the desktop window.
    #[arg(long, conflicts_with_all = ["preview", "vr_preview"])]
    vr: bool,

    /// Render a SteamVR-style 3D preview of the overlay — floor grid,
    /// 100° FOV camera, overlay quad at a wrist position. Mouse drag
    /// looks around. No HMD required.
    #[arg(long, conflicts_with_all = ["preview", "vr"])]
    vr_preview: bool,

    /// Linux: print what the audio (pactl), Now playing (MPRIS) and typing
    /// (uinput) backends see and exit. `--linux-selftest type "hello"`
    /// also types the text through the virtual keyboard after a second.
    #[arg(long, num_args = 0.., value_name = "type TEXT", conflicts_with_all = ["preview", "vr", "vr_preview"])]
    linux_selftest: Option<Vec<String>>,

    /// Notification server bind address.
    #[arg(long, default_value = "127.0.0.1:42069")]
    notify_bind: SocketAddr,

    /// Disable the notification server entirely.
    #[arg(long)]
    no_notify: bool,

    /// Desktop monitor index to mirror into the preview overlay. Use
    /// `--list-monitors` to see the enumeration. Default: 0.
    #[arg(long, default_value_t = 0)]
    monitor: u32,

    /// Disable desktop capture.
    #[arg(long)]
    no_mirror: bool,

    /// Force the CPU readback capture path instead of the default
    /// GPU-to-GPU shared-handle path. Useful for A/B latency comparison
    /// and for working around driver bugs we haven't shaken out yet.
    #[arg(long)]
    no_gpu_mirror: bool,

    /// Print detected monitors and exit.
    #[arg(long)]
    list_monitors: bool,

    /// Mirror a single window instead of a monitor — first window whose
    /// title contains this text (case-insensitive). Uses Windows
    /// Graphics Capture, so occluded windows still mirror. Switchable
    /// at runtime from the Desktop card's source picker.
    #[arg(long, value_name = "TITLE")]
    window: Option<String>,

    /// Print capturable windows and exit.
    #[arg(long)]
    list_windows: bool,

    /// VRChat OSC input address (UDP). Default matches VRChat's listener.
    #[arg(long, default_value = "127.0.0.1:9000")]
    osc_addr: SocketAddr,

    /// Disable the OSC sender entirely.
    #[arg(long)]
    no_osc: bool,

    /// Force Discord Rich Presence off even if `--discord-app-id` is
    /// given. (It's already off by default.)
    #[arg(long)]
    no_discord: bool,

    /// Turn on Discord Rich Presence with this Discord application ID
    /// (register one at discord.com/developers). Off when not given.
    #[arg(long, value_name = "ID")]
    discord_app_id: Option<String>,

    /// Save a PNG screenshot of the preview window N frames after
    /// launch. Combined with --exit-after this gives a headless
    /// render-to-PNG flow so automated runs can verify the UI without
    /// an interactive window.
    #[arg(long, value_name = "PATH")]
    screenshot: Option<std::path::PathBuf>,

    /// Exit cleanly after this many frames. Pair with --screenshot for
    /// a non-interactive capture.
    #[arg(long, value_name = "N")]
    exit_after: Option<u64>,

    /// Override the overlay position as x,y,z metres. Letting LLMs
    /// test placement variants without a real click.
    #[arg(long, value_name = "X,Y,Z", value_parser = parse_vec3)]
    overlay_pos: Option<(f32, f32, f32)>,

    /// Override the overlay size as w,h metres.
    #[arg(long, value_name = "W,H", value_parser = parse_vec2)]
    overlay_size: Option<(f32, f32)>,

    /// Override the overlay anchor: wrist / hmd / world.
    #[arg(long, value_name = "ANCHOR")]
    overlay_anchor: Option<String>,

    /// Show the virtual keyboard card at launch.
    #[arg(long)]
    show_keyboard: bool,

    /// Show the notifications history card at launch.
    #[arg(long)]
    show_history: bool,

    /// Fill the battery card with sample devices (one low, one
    /// charging) so the widget can be screenshot-tested without an HMD.
    #[arg(long)]
    demo_batteries: bool,

    /// A made-up track and album cover instead of what's really playing
    /// (screenshots: nobody's listening history).
    #[arg(long)]
    demo_media: bool,

    /// Test hook: request a live switch to the window matching TITLE
    /// at frame 30, exercising the pipeline teardown/rebuild path the
    /// Desktop card's source picker uses.
    #[arg(long, value_name = "TITLE")]
    switch_to_window: Option<String>,

    /// Open the dashboard on this page (home / desktop / audio / chat /
    /// macros / notifications / settings). Handy with --screenshot.
    #[arg(long, value_name = "PAGE")]
    page: Option<String>,

    /// Preview the VR dashboard layout (bottom dock instead of side rail).
    #[arg(long)]
    dock: bool,

    /// Preview the VR wrist watch-face instead of the dashboard.
    #[arg(long)]
    wrist: bool,

    /// Preview the VR wrist in edit mode (implies --wrist).
    #[arg(long)]
    wrist_edit: bool,

    /// Preview a VR widget group, e.g. `--widgets system,volume`.
    #[arg(long, value_name = "KINDS")]
    widgets: Option<String>,

    /// Preview the VR keyboard panel (labels from the live layout).
    #[arg(long)]
    vr_keyboard: bool,

    /// Pre-fill the global search box (screenshot the results list).
    #[arg(long, value_name = "QUERY")]
    search: Option<String>,

    /// Render every Settings card to `DIR/NN-name.png` offscreen and
    /// exit (input for tools/make-settings-overview.py).
    #[arg(long, value_name = "DIR")]
    settings_cards: Option<std::path::PathBuf>,

    /// VR preview layout preset: work / gaming / social / dashboard /
    /// wrist-compact / wrist-expanded (keys 1-6 switch live).
    #[arg(long, value_name = "PRESET")]
    scene: Option<String>,

    /// Colour theme for this run only (amoled / dark / light; not saved).
    #[arg(long, value_name = "THEME")]
    theme: Option<String>,
}

fn parse_vec3(s: &str) -> Result<(f32, f32, f32), String> {
    let parts: Vec<&str> = s.split(',').collect();
    if parts.len() != 3 {
        return Err("expected X,Y,Z".into());
    }
    let x = parts[0].trim().parse().map_err(|e: std::num::ParseFloatError| e.to_string())?;
    let y = parts[1].trim().parse().map_err(|e: std::num::ParseFloatError| e.to_string())?;
    let z = parts[2].trim().parse().map_err(|e: std::num::ParseFloatError| e.to_string())?;
    Ok((x, y, z))
}

fn parse_vec2(s: &str) -> Result<(f32, f32), String> {
    let parts: Vec<&str> = s.split(',').collect();
    if parts.len() != 2 {
        return Err("expected W,H".into());
    }
    let w = parts[0].trim().parse().map_err(|e: std::num::ParseFloatError| e.to_string())?;
    let h = parts[1].trim().parse().map_err(|e: std::num::ParseFloatError| e.to_string())?;
    Ok((w, h))
}

impl Args {
    /// What to run; `None` when there is nothing to show (a gamescope
    /// session without VR).
    fn mode(&self) -> Option<RuntimeMode> {
        Some(if self.vr {
            RuntimeMode::Vr
        } else if self.vr_preview {
            RuntimeMode::VrPreview
        } else if self.preview || self.test_run() {
            RuntimeMode::Preview
        } else if vr_ready() {
            RuntimeMode::Vr
        } else if !cfg!(windows) && in_gamescope(|k| std::env::var(k).ok()) {
            // SteamOS's gamescope session (a Steam Frame running SteamVR
            // itself, a Steam Deck in game mode) turns every window into
            // its own dashboard tab: the desktop window would show up as a
            // second RSOverlay tab. VR is the UI there.
            info!("gamescope session and SteamVR isn't ready: no desktop window (start SteamVR first, it starts RSOverlay with it)");
            return None;
        } else {
            info!("SteamVR or a headset isn't available: opening the desktop window");
            RuntimeMode::Preview
        })
    }

    /// Screenshot / scripted runs stay on the desktop window.
    fn test_run(&self) -> bool {
        self.screenshot.is_some() || self.exit_after.is_some()
    }
}

/// Running inside SteamOS's gamescope session (`XDG_CURRENT_DESKTOP` or
/// `GAMESCOPE_WAYLAND_DISPLAY` say so). `env` reads the environment.
fn in_gamescope(env: impl Fn(&str) -> Option<String>) -> bool {
    env("XDG_CURRENT_DESKTOP").is_some_and(|d| d.eq_ignore_ascii_case("gamescope")) || env("GAMESCOPE_WAYLAND_DISPLAY").is_some_and(|d| !d.is_empty())
}

/// Two copies would fight over SteamVR's overlay keys: only the first one
/// runs VR. Linux: an exclusive `flock` on `$XDG_RUNTIME_DIR/rsoverlay.lock`
/// (else a file in the config folder), held for the process lifetime and
/// dropped by the kernel when we exit, however we exit. `None`: another
/// copy holds it.
#[cfg(not(windows))]
fn single_instance() -> Option<std::fs::File> {
    let dir = std::env::var_os("XDG_RUNTIME_DIR")
        .map(std::path::PathBuf::from)
        .filter(|p| p.is_absolute() && p.is_dir())
        .or_else(|| rsoverlay_core::Config::default_path().parent().map(std::path::Path::to_path_buf))
        .unwrap_or_else(|| ".".into());
    let _ = std::fs::create_dir_all(&dir);
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("rsoverlay.lock"))
        .map_err(|e| tracing::warn!("single-instance lock: {e}"))
        .ok()?;
    match file.try_lock() {
        Ok(()) => Some(file),
        Err(std::fs::TryLockError::WouldBlock) => None,
        // A filesystem without locks: better to run than to refuse.
        Err(e) => {
            tracing::warn!("single-instance lock unavailable: {e}");
            Some(file)
        }
    }
}

/// Can we run in VR right now? Probes OpenVR (runtime installed, a
/// headset present, an overlay session starts), then shuts the probe
/// down again; the real session is opened by `vr::run`.
fn vr_ready() -> bool {
    match rsoverlay_openvr::OpenVr::init() {
        Ok(vr) => {
            drop(vr);
            true
        }
        Err(e) => {
            info!("VR not available: {e}");
            false
        }
    }
}

/// Launched from a terminal: write to it (logs, `--list-*` output).
/// Double-clicked: there's no parent console and nothing is shown.
fn attach_console() -> bool {
    #[cfg(windows)]
    {
        use windows::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
        // SAFETY: plain Win32 call; fails harmlessly without a parent console.
        unsafe { AttachConsole(ATTACH_PARENT_PROCESS).is_ok() }
    }
    #[cfg(not(windows))]
    true
}

/// Logs go to `%APPDATA%\RSOverlay\logs\rsoverlay.log` (the previous
/// run is kept as `rsoverlay.prev.log`), and to the console when there
/// is one. Panics are logged too, so testers can attach the file.
fn init_logging(console: bool) {
    use tracing_subscriber::fmt::writer::MakeWriterExt;
    // wgpu prints whole generated shaders at info, and a multi-line
    // capabilities dump when the GPU lacks a WebGPU nicety we don't use.
    let filter = || EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info,wgpu_core=error,wgpu_hal=warn,naga=warn"));
    let dir = rsoverlay_core::config::logs_dir();
    // Renders / previews (docs, tests) get their own log, so they never
    // rotate away a running VR session's log.
    let tool = std::env::args().any(|a| matches!(a.as_str(), "--settings-cards" | "--screenshot" | "--vr-preview"));
    let name = if tool { "rsoverlay-tools" } else { "rsoverlay" };
    let file = std::fs::create_dir_all(&dir).ok().and_then(|()| {
        let log = dir.join(format!("{name}.log"));
        let _ = std::fs::rename(&log, dir.join(format!("{name}.prev.log")));
        std::fs::File::create(log).ok()
    });
    let builder = tracing_subscriber::fmt().with_env_filter(filter()).with_target(false).with_ansi(false);
    match (file, console) {
        (Some(f), true) => builder.with_writer(std::io::stdout.and(std::sync::Mutex::new(f))).init(),
        (Some(f), false) => builder.with_writer(std::sync::Mutex::new(f)).init(),
        (None, _) => builder.with_writer(std::io::stdout).init(),
    }
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        tracing::error!("panic: {info}");
        prev(info);
    }));
    info!("{} starting", rsoverlay_core::update::version_line());
}

/// A fatal error with no console to print it on: say so in a dialog.
fn report_fatal(e: &anyhow::Error, console: bool) {
    tracing::error!("fatal: {e:#}");
    #[cfg(windows)]
    if !console {
        use windows::core::{w, HSTRING};
        use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};
        let text = HSTRING::from(format!(
            "RSOverlay couldn't start:\n\n{e:#}\n\nDetails are in {}",
            rsoverlay_core::config::logs_dir().join("rsoverlay.log").display()
        ));
        // SAFETY: valid wide strings for the call's duration.
        unsafe { MessageBoxW(None, &text, w!("RSOverlay"), MB_OK | MB_ICONERROR) };
    }
    #[cfg(not(windows))]
    let _ = console;
}

fn main() -> Result<()> {
    let console = attach_console();
    init_logging(console);
    let result = run_main();
    if let Err(e) = &result {
        report_fatal(e, console);
    }
    result
}

fn run_main() -> Result<()> {

    let args = Args::parse();
    if let Some(a) = &args.linux_selftest {
        return selftest::run(a);
    }
    // Restarted by the updater: let the old copy close first (two copies
    // would fight over SteamVR's overlay keys), then drop its old exe.
    if let Some(pid) = args.after_update {
        rsoverlay_core::update::wait_for_previous(pid);
    }
    rsoverlay_core::update::cleanup_after_update();

    // Per-monitor DPI awareness before anything reads coordinates: on a
    // scaled display (125 %/150 %) an unaware process gets virtualised
    // cursor and screen metrics, so mirrored-window clicks and the drawn
    // cursor land off target. (VR mode has no window to do this for us.)
    #[cfg(windows)]
    unsafe {
        use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    // Load persistent config (accent / placement / toggles). Missing
    // file → defaults, plus the first-run tutorial (a brand-new install).
    // Malformed file → log and fall back so a corrupt config can never
    // brick launch.
    let config_path = rsoverlay_core::Config::default_path();
    let config = match rsoverlay_core::Config::load_first_run(&config_path) {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!("config load failed, using defaults: {e:#}");
            rsoverlay_core::Config::default()
        }
    };

    if let Some(dir) = &args.settings_cards {
        // Default config, not the user's: the overview shows RSOverlay as
        // shipped and stays the same on every machine.
        return snapshot::settings_cards(dir, &rsoverlay_core::Config::default());
    }

    if args.list_monitors {
        #[cfg(not(windows))]
        println!("{}", rsoverlay_capture::NOT_AVAILABLE);
        for m in rsoverlay_capture::enumerate_monitors()? {
            println!("[{}] {} {}x{} {:?}", m.index, m.device_name, m.width, m.height, m.name);
        }
        return Ok(());
    }

    #[cfg(windows)]
    if args.list_windows {
        for w in rsoverlay_capture::enumerate_windows()? {
            println!("[{:#x}] {}", w.hwnd, w.title);
        }
        return Ok(());
    }

    // Opt-in elevation (Settings → Administrator). Relaunch through the
    // UAC prompt; if the user declines, carry on unelevated.
    if config.vr.run_as_admin && !rsoverlay_input::elevation::current_process_elevated() {
        let argv: Vec<String> = std::env::args().skip(1).collect();
        if rsoverlay_input::elevation::relaunch_elevated(&argv) {
            info!("relaunched elevated; exiting this instance");
            return Ok(());
        }
        tracing::warn!("elevation declined — admin windows will be view-only");
    }

    let Some(mode) = args.mode() else { return Ok(()) };
    info!("starting RSOverlay in {:?} mode", mode);

    // Linux: only one copy drives VR (Windows has the overlay keys do it).
    // After an update the old copy may still be letting go of the lock.
    #[cfg(not(windows))]
    let _one = if mode == RuntimeMode::Vr {
        let mut tries = if args.after_update.is_some() { 40 } else { 1 };
        loop {
            match single_instance() {
                Some(f) => break Some(f),
                None if tries > 1 => {
                    tries -= 1;
                    std::thread::sleep(std::time::Duration::from_millis(250));
                }
                None => {
                    info!("RSOverlay is already running");
                    return Ok(());
                }
            }
        }
    } else {
        None
    };

    // One multi-thread tokio runtime owns the notification server and any
    // other async background work for the process. We hold a Handle so the
    // UI thread can hand things off without touching the runtime directly.
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .thread_name("rsoverlay-tokio")
        .build()?;
    let rt_handle = rt.handle().clone();

    let notify_rx = if args.no_notify {
        None
    } else {
        let cfg = NotifyConfig { bind: args.notify_bind };
        Some(spawn_notify(&rt_handle, cfg))
    };

    let capture_cfg = preview::CaptureCfg {
        enabled: !args.no_mirror,
        monitor_index: args.monitor,
        window: args.window.clone(),
        force_cpu: args.no_gpu_mirror,
    };

    let osc = if args.no_osc {
        None
    } else {
        Some(spawn_osc(&rt_handle, args.osc_addr))
    };

    // Discord Rich Presence: spawn once, carry the handle through the
    // chosen mode so it lives for the process lifetime. The handle's
    // Drop sends a tidy shutdown to the worker.
    let discord_mode = match mode {
        RuntimeMode::Preview => rsoverlay_discord::RuntimeMode::Preview,
        RuntimeMode::VrPreview => rsoverlay_discord::RuntimeMode::VrPreview,
        RuntimeMode::Vr => rsoverlay_discord::RuntimeMode::Vr,
    };
    // Toggle from Settings; the running UI keeps it in sync after this.
    rsoverlay_discord::set_enabled(config.appearance.discord_presence);
    let app_id = args.discord_app_id.as_deref().or(rsoverlay_discord::BUILTIN_APP_ID).filter(|id| !id.trim().is_empty());
    let _discord_handle = match (app_id, args.no_discord) {
        (Some(id), false) => Some(rsoverlay_discord::spawn(&rt_handle, id, discord_mode)),
        _ => None,
    };

    let test_cfg = preview::TestHooks {
        screenshot: args.screenshot.clone(),
        exit_after: args.exit_after,
        overlay_pos: args.overlay_pos,
        overlay_size: args.overlay_size,
        overlay_anchor: args.overlay_anchor.clone(),
        show_keyboard: args.show_keyboard,
        show_history: args.show_history,
        demo_batteries: args.demo_batteries,
        demo_media: args.demo_media,
        switch_to_window: args.switch_to_window.clone(),
        page: args.page.clone(),
        dock: args.dock,
        wrist: args.wrist || args.wrist_edit,
        wrist_edit: args.wrist_edit,
        widgets: args.widgets.clone(),
        vr_keyboard: args.vr_keyboard,
        search: args.search.clone(),
        scene: args.scene.clone(),
        theme: args.theme.clone(),
    };

    let result = match mode {
        RuntimeMode::Preview => preview::run(
            notify_rx,
            capture_cfg,
            osc,
            test_cfg,
            config.clone(),
            config_path.clone(),
        ),
        RuntimeMode::VrPreview => {
            // Screenshots use the default config, like --settings-cards:
            // docs / store images show RSOverlay as shipped, the same on
            // every machine (not the user's own wrist layout or accent).
            let cfg = if test_cfg.screenshot.is_some() { rsoverlay_core::Config::default() } else { config.clone() };
            preview_vr::run(notify_rx, test_cfg, cfg, config_path.clone())
        }
        RuntimeMode::Vr => vr::run(notify_rx, rt_handle.clone(), config.clone(), config_path.clone(), osc),
    };

    // Give the runtime a bounded shutdown window so background tasks drain.
    rt.shutdown_timeout(std::time::Duration::from_millis(250));
    result
}

#[cfg(test)]
mod gamescope_tests {
    use super::in_gamescope;

    fn env(pairs: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
        move |k| pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string())
    }

    #[test]
    fn spots_the_gamescope_session() {
        // What a Steam Frame's SteamVR gave the sibling apps (2026-12-01).
        assert!(in_gamescope(env(&[("XDG_CURRENT_DESKTOP", "gamescope"), ("GAMESCOPE_WAYLAND_DISPLAY", "gamescope-0")])));
        assert!(in_gamescope(env(&[("XDG_CURRENT_DESKTOP", "GameScope")])));
        assert!(in_gamescope(env(&[("GAMESCOPE_WAYLAND_DISPLAY", "gamescope-0")])));
        assert!(!in_gamescope(env(&[("GAMESCOPE_WAYLAND_DISPLAY", "")])));
        assert!(!in_gamescope(env(&[("XDG_CURRENT_DESKTOP", "KDE")])));
        assert!(!in_gamescope(env(&[])));
    }
}
