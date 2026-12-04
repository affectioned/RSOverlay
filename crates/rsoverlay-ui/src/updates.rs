//! Settings › Updates: finds a newer RSOverlay on GitHub, shows what's
//! new, and downloads, verifies and swaps in the new version: by itself
//! in the background with "Install updates automatically" on (the
//! default), else when you click Install. The new version starts the
//! next time RSOverlay starts, or on "Restart now"; it never restarts on
//! its own. After an update, the new version's notes are shown once.
//! Steam builds hide the updater (Steam updates them) but still show
//! what's new.

use crate::{icons, theme};
use rsoverlay_core::config::UpdatesCfg;
use rsoverlay_core::update::{self, Release};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Re-check this often while RSOverlay runs.
const RECHECK: Duration = Duration::from_secs(6 * 60 * 60);

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Status {
    #[default]
    Idle,
    Checking,
    UpToDate,
    Available(Release),
    Failed(String),
}

/// In-app install, step by step.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Install {
    #[default]
    Idle,
    Downloading { done: u64, total: Option<u64> },
    Installing,
    /// Installed; takes effect on restart.
    Ready(String),
    Failed(String),
}

/// What one check looks for, and whether to install what it finds.
#[derive(Clone, Debug, Default, PartialEq)]
struct CheckReq {
    prereleases: bool,
    auto_install: bool,
    /// "Skip this version": never installed automatically.
    skipped: String,
}

/// A toast worth showing once.
#[derive(Clone, Debug, PartialEq)]
pub enum Announce {
    /// Found, waiting for a click (automatic installs off, or a release
    /// without an in-app download).
    Available(Release),
    /// Installed in the background; starts next time (tag).
    Installed(String),
}

#[derive(Default)]
struct Shared {
    status: Mutex<Status>,
    request: Mutex<Option<CheckReq>>,
    install: Mutex<Install>,
    install_request: Mutex<Option<Release>>,
}

/// Background worker: checks at startup, every [`RECHECK`], on "Check
/// now"; installs what it finds (automatic installs on) or when asked.
pub struct UpdateWorker {
    shared: Arc<Shared>,
    last_request: Option<Instant>,
}

impl UpdateWorker {
    fn spawn() -> Self {
        let shared = Arc::new(Shared::default());
        let weak = Arc::downgrade(&shared);
        let _ = std::thread::Builder::new().name("rso-updates".into()).spawn(move || {
            while let Some(s) = weak.upgrade() {
                let req = s.request.lock().ok().and_then(|mut r| r.take());
                if let Some(req) = req {
                    run_check_with(&s, &req, update::check, update::download, update::install);
                }
                let install = s.install_request.lock().ok().and_then(|mut r| r.take());
                if let Some(r) = install {
                    run_install(&s, &r);
                }
                drop(s);
                std::thread::sleep(Duration::from_millis(300));
            }
        });
        Self { shared, last_request: None }
    }

    fn request(&mut self, req: CheckReq) {
        self.last_request = Some(Instant::now());
        if let Ok(mut r) = self.shared.request.lock() {
            *r = Some(req);
        }
    }

    fn status(&self) -> Status {
        self.shared.status.lock().map(|s| s.clone()).unwrap_or_default()
    }

    fn install_state(&self) -> Install {
        self.shared.install.lock().map(|s| s.clone()).unwrap_or_default()
    }

    fn start_install(&self, r: Release) {
        set(&self.shared.install, Install::Downloading { done: 0, total: None });
        if let Ok(mut q) = self.shared.install_request.lock() {
            *q = Some(r);
        }
    }
}

fn set<T>(slot: &Mutex<T>, v: T) {
    if let Ok(mut s) = slot.lock() {
        *s = v;
    }
}

/// One check, then (automatic installs on) the install of what it found.
/// A failed install is left as `Failed` and retried at the next check.
fn run_check_with(
    s: &Shared,
    req: &CheckReq,
    check: impl FnOnce(bool) -> anyhow::Result<Option<Release>>,
    download: impl FnOnce(&Release, &mut dyn FnMut(u64, Option<u64>)) -> anyhow::Result<Vec<u8>>,
    install: impl FnOnce(&[u8]) -> anyhow::Result<()>,
) {
    set(&s.status, Status::Checking);
    let result = match check(req.prereleases) {
        Ok(Some(r)) => Status::Available(r),
        Ok(None) => Status::UpToDate,
        Err(e) => {
            tracing::info!("update check failed: {e:#}");
            Status::Failed(e.to_string())
        }
    };
    set(&s.status, result.clone());
    let Status::Available(r) = result else { return };
    let state = s.install.lock().map(|i| i.clone()).unwrap_or_default();
    if should_auto_install(req, &r, &state) {
        tracing::info!("installing update {} automatically", r.tag);
        set(&s.install, Install::Downloading { done: 0, total: None });
        run_install_with(s, &r, download, install);
    }
}

/// Install `r` without a click? Only with automatic installs on, not a
/// skipped version, only with an in-app download, and not while one is
/// running or already installed (a failed one is retried).
fn should_auto_install(req: &CheckReq, r: &Release, state: &Install) -> bool {
    req.auto_install && r.tag != req.skipped && r.exe_url.is_some() && matches!(state, Install::Idle | Install::Failed(_))
}

fn run_install(s: &Shared, r: &Release) {
    run_install_with(s, r, update::download, update::install);
}

/// The install steps, with the download / swap passed in (tests fake
/// them; the app uses the real ones).
fn run_install_with(
    s: &Shared,
    r: &Release,
    download: impl FnOnce(&Release, &mut dyn FnMut(u64, Option<u64>)) -> anyhow::Result<Vec<u8>>,
    install: impl FnOnce(&[u8]) -> anyhow::Result<()>,
) {
    let result = download(r, &mut |done, total| set(&s.install, Install::Downloading { done, total })).and_then(|bytes| {
        set(&s.install, Install::Installing);
        install(&bytes)
    });
    match result {
        Ok(()) => {
            tracing::info!("update {} installed; restart to finish", r.tag);
            set(&s.install, Install::Ready(r.tag.clone()));
        }
        Err(e) => {
            tracing::warn!("update {} failed: {e:#}", r.tag);
            set(&s.install, Install::Failed(e.to_string()));
        }
    }
}

/// Update state on the DevView.
#[derive(Default)]
pub struct Updates {
    /// This build may check / install (false for Steam builds and tests).
    pub supported: bool,
    /// Screenshots: show the real card (and defaults) but never go online.
    pub offline: bool,
    pub prefs: UpdatesCfg,
    worker: Option<UpdateWorker>,
    pub status: Status,
    pub install: Install,
    /// Tag already announced with a toast (once per version per run).
    announced: String,
    /// "Check now" pressed.
    check_now: bool,
    /// Prefs used for the last check, (test builds, auto install):
    /// re-check when they change.
    checked_with: Option<(bool, bool)>,
    /// Installed version already announced with a toast.
    announced_installed: String,
    /// The current install was started with a click (no toast needed).
    manual_install: bool,
    /// "Restart RSOverlay" clicked after an install; the app relaunches.
    pub restart_requested: bool,
    /// Just updated to this build: show its notes open, once.
    whats_new_open: bool,
    after_update_checked: bool,
}

impl Updates {
    /// First run after an update? Returns the new version once, and
    /// opens "What's new" in the card. Local dev builds never announce.
    pub fn take_updated_notice(&mut self) -> Option<String> {
        if std::mem::replace(&mut self.after_update_checked, true) || update::CURRENT.ends_with("-dev") {
            return None;
        }
        let last = std::mem::replace(&mut self.prefs.last_version, update::CURRENT.to_string());
        (!last.is_empty() && last != update::CURRENT).then(|| {
            self.whats_new_open = true;
            update::CURRENT.to_string()
        })
    }

    /// Drive the worker. Returns something to announce at most once per
    /// version: a found release waiting for a click, or one installed in
    /// the background. Failures are never announced (the card shows them).
    pub fn tick(&mut self) -> Option<Announce> {
        if let Some(w) = &self.worker {
            self.install = w.install_state();
        }
        if matches!(self.install, Install::Failed(_)) {
            // A retry at the next check is automatic, so it's announced.
            self.manual_install = false;
        }
        if !self.supported || self.offline || update::is_dev_build() || (!self.prefs.check && !self.check_now) {
            return None;
        }
        let key = (self.prefs.prereleases, self.prefs.auto_install);
        let w = self.worker.get_or_insert_with(UpdateWorker::spawn);
        let due = w.last_request.is_none_or(|t| t.elapsed() >= RECHECK);
        if std::mem::take(&mut self.check_now) || due || self.checked_with != Some(key) {
            self.checked_with = Some(key);
            w.request(CheckReq { prereleases: key.0, auto_install: key.1, skipped: self.prefs.skipped.clone() });
        }
        self.status = w.status();
        self.announcement()
    }

    /// What [`Self::tick`] announces for the current status / install.
    fn announcement(&mut self) -> Option<Announce> {
        if let Install::Ready(tag) = &self.install {
            if *tag == self.announced_installed {
                return None;
            }
            self.announced_installed = tag.clone();
            self.announced = tag.clone();
            return (!self.manual_install).then(|| Announce::Installed(tag.clone()));
        }
        match &self.status {
            // Installs by itself: said once it's in, not before.
            Status::Available(r) if self.prefs.auto_install && r.exe_url.is_some() => None,
            Status::Available(r) if r.tag != self.prefs.skipped && r.tag != self.announced => {
                self.announced = r.tag.clone();
                Some(Announce::Available(r.clone()))
            }
            _ => None,
        }
    }

    /// Screenshots / docs: show a made-up update in `state`
    /// ("available", "downloading", "installed" or "failed").
    pub fn demo(&mut self, state: &str) {
        let tag = "v9.9.9-beta.1".to_string();
        let base = format!("{}/download/{tag}/RSOverlay-{tag}-windows-x64.exe", update::RELEASES_URL);
        let r = Release { tag: tag.clone(), url: format!("{}/tag/{tag}", update::RELEASES_URL), prerelease: true, notes: "## Fixed\n- Something".into(), exe_url: Some(base.clone()), sha_url: Some(format!("{base}.sha256")) };
        self.status = Status::Available(r);
        self.install = match state {
            "downloading" => Install::Downloading { done: 12 << 20, total: Some(30 << 20) },
            "installed" => Install::Ready(tag),
            "failed" => Install::Failed("download is damaged (checksum mismatch)".into()),
            _ => Install::Idle,
        };
    }

    /// Release to show (not skipped).
    pub fn available(&self) -> Option<&Release> {
        match &self.status {
            Status::Available(r) if r.tag != self.prefs.skipped => Some(r),
            _ => None,
        }
    }

    pub fn card(&mut self, ui: &mut egui::Ui, accent: egui::Color32) {
        theme::card().show(ui, |ui| {
            ui.set_width(ui.available_width());
            crate::views::card_header(ui, icons::LOAD, "Updates", accent);
            ui.add_space(6.0);
            // Selectable, so it can be copied into a bug report.
            ui.horizontal(|ui| {
                ui.label(theme::body_muted("Version"));
                ui.add(egui::Label::new(egui::RichText::new(update::version_line()).monospace().color(theme::fg_primary())).selectable(true));
            });
            // This version's own notes (built in, so offline is fine).
            if let Some(notes) = update::NOTES.filter(|n| !n.trim().is_empty()) {
                egui::CollapsingHeader::new(theme::body_muted("What's new in this version"))
                    .id_source("whats-new-current")
                    .default_open(self.whats_new_open)
                    .show(ui, |ui| notes_ui(ui, notes, "notes-current"));
            }
            if update::is_dev_build() && !self.offline {
                ui.label(theme::body_muted("Local build: update checks are off (only release builds update)."));
                ui.add_space(6.0);
                if ui.button("Open logs").clicked() {
                    update::open_logs_folder();
                }
                return;
            }
            if !self.supported {
                ui.label(theme::body_muted("Updates are handled by Steam."));
                ui.add_space(6.0);
                if ui.button("Open logs").on_hover_text("Attach rsoverlay.log when you report a problem").clicked() {
                    update::open_logs_folder();
                }
                return;
            }
            ui.add_space(4.0);
            match self.status.clone() {
                // Installed: shown whatever later checks say.
                _ if matches!(self.install, Install::Ready(_)) => self.installed_ui(ui, accent),
                Status::Available(r) if r.tag != self.prefs.skipped => self.available_ui(ui, &r, accent),
                Status::Checking => {
                    ui.label(theme::body_muted("Checking…"));
                }
                Status::Failed(_) => {
                    ui.label(theme::body_muted("Couldn't reach GitHub. Try again later."));
                }
                Status::UpToDate | Status::Available(_) => {
                    ui.label(theme::body_muted("You're up to date."));
                }
                Status::Idle => {}
            }
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if ui.button("Check now").clicked() {
                    self.check_now = true;
                }
                if ui.button("All releases").clicked() {
                    update::open_release_page(update::RELEASES_URL);
                }
            });
            ui.checkbox(&mut self.prefs.check, "Check for updates automatically")
                .on_hover_text("Asks GitHub at startup and every few hours (one anonymous request).");
            ui.add_enabled(self.prefs.check, egui::Checkbox::new(&mut self.prefs.auto_install, "Install updates automatically")).on_hover_text(
                "Downloads the new version in the background, checks its SHA-256 and swaps it in. It starts the next time RSOverlay starts; nothing restarts on its own.",
            );
            ui.checkbox(&mut self.prefs.prereleases, "Include test builds")
                .on_hover_text("Also get pre-release builds for testers (may be less stable). On by default when you're running a test build.");
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if ui.button("Report a problem").on_hover_text("Opens a new bug report with your version filled in").clicked() {
                    update::open_issues();
                }
                if ui.button("Open logs").on_hover_text("The log files help us find bugs: attach rsoverlay.log to your report").clicked() {
                    update::open_logs_folder();
                }
            });
        });
    }

    /// A newer version: its notes, then Install (with progress) or the
    /// release page.
    fn available_ui(&mut self, ui: &mut egui::Ui, r: &Release, accent: egui::Color32) {
        let kind = if r.prerelease { "Test build" } else { "New version" };
        ui.label(egui::RichText::new(format!("{kind} {} is available", r.tag)).color(accent).size(theme::SIZE_BODY + 1.0));
        if !r.notes.trim().is_empty() {
            egui::CollapsingHeader::new(theme::body_muted(&format!("What's new in {}", r.tag)))
                .id_source(("whats-new", r.tag.as_str()))
                .show(ui, |ui| notes_ui(ui, &r.notes, "notes-available"));
        }
        match self.install.clone() {
            Install::Downloading { done, total } => {
                let mb = |b: u64| b as f32 / (1024.0 * 1024.0);
                let (frac, text) = match total.filter(|t| *t > 0) {
                    Some(t) => ((done as f32 / t as f32).clamp(0.0, 1.0), format!("Downloading {:.1} / {:.1} MB", mb(done), mb(t))),
                    None => (0.0, format!("Downloading {:.1} MB", mb(done))),
                };
                ui.add(egui::ProgressBar::new(frac).text(text).animate(total.is_none()));
            }
            Install::Installing => {
                ui.add(egui::ProgressBar::new(1.0).text("Checking and installing…"));
            }
            Install::Ready(_) => self.installed_ui(ui, accent),
            Install::Failed(e) if self.prefs.auto_install => {
                // Quiet: it tries again by itself at the next check.
                ui.label(theme::caption(&format!("Couldn't install it yet: {e}. Nothing was changed; it tries again at the next check.")));
                self.update_buttons(ui, r, true);
            }
            Install::Failed(e) => {
                ui.label(egui::RichText::new(format!("Update didn't finish: {e}")).color(theme::DANGER).size(theme::SIZE_CAPTION + 1.0));
                ui.label(theme::caption("Nothing was changed. You can get it from the release page instead."));
                self.update_buttons(ui, r, true);
            }
            Install::Idle => self.update_buttons(ui, r, false),
        }
    }

    /// Installed (by itself or by a click): starts next time, or now.
    fn installed_ui(&mut self, ui: &mut egui::Ui, accent: egui::Color32) {
        let Install::Ready(tag) = &self.install else { return };
        ui.label(egui::RichText::new(format!("{tag} is installed: it starts next time RSOverlay starts")).color(accent).size(theme::SIZE_BODY + 1.0));
        ui.add_space(2.0);
        if ui.button("Restart now").on_hover_text("Closes and reopens RSOverlay on the new version. Your settings and layouts are kept.").clicked() {
            self.restart_requested = true;
        }
    }

    fn update_buttons(&mut self, ui: &mut egui::Ui, r: &Release, failed: bool) {
        ui.horizontal(|ui| {
            if r.exe_url.is_some() {
                let label = if failed { "Try again" } else { "Install update" };
                if ui.button(label).on_hover_text("Downloads the new version, checks it, and swaps it in. You restart when it suits you.").clicked() {
                    if let Some(w) = &self.worker {
                        self.manual_install = true;
                        w.start_install(r.clone());
                        self.install = Install::Downloading { done: 0, total: None };
                    }
                }
            }
            if ui.button("Release page").on_hover_text("Opens the release in your browser").clicked() {
                update::open_release_page(&r.url);
            }
            if ui.button("Skip this version").clicked() {
                self.prefs.skipped = r.tag.clone();
            }
        });
        if r.exe_url.is_none() {
            ui.label(theme::caption("This release can only be downloaded from its page."));
        }
    }
}

/// Release notes (GitHub Markdown) as plain, readable text: headings
/// bold, bullets kept, emphasis markers dropped. Scrolls when long.
pub fn notes_ui(ui: &mut egui::Ui, md: &str, id: &str) {
    egui::ScrollArea::vertical().id_source(id).max_height(260.0).auto_shrink([false, true]).show(ui, |ui| {
        for line in md.lines() {
            let t = line.trim_end();
            // Screenshots are for the release page; the panel shows text.
            if t.trim_start().starts_with("![") {
                continue;
            }
            if t.is_empty() {
                ui.add_space(4.0);
                continue;
            }
            let clean = |s: &str| s.replace("**", "").replace('`', "");
            if let Some(h) = t.strip_prefix("## ").or_else(|| t.strip_prefix("### ")) {
                ui.add_space(4.0);
                ui.label(egui::RichText::new(clean(h)).strong().color(theme::fg_primary()));
            } else if let Some(b) = t.trim_start().strip_prefix("- ").or_else(|| t.trim_start().strip_prefix("* ")) {
                let indent = (t.len() - t.trim_start().len()) as f32 * 4.0;
                ui.horizontal_wrapped(|ui| {
                    ui.add_space(indent);
                    ui.label(theme::body_muted(&format!("• {}", clean(b))));
                });
            } else {
                ui.label(theme::body_muted(&clean(t)));
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release() -> Release {
        Release { tag: "v9.9.9".into(), url: String::new(), prerelease: true, notes: String::new(), exe_url: None, sha_url: None }
    }

    fn state(s: &Shared) -> Install {
        s.install.lock().unwrap().clone()
    }

    #[test]
    fn install_walks_download_progress_then_ready() {
        let s = Shared::default();
        let mut mid = None;
        run_install_with(
            &s,
            &release(),
            |_, progress| {
                progress(5, Some(10));
                mid = Some(state(&s));
                progress(10, Some(10));
                Ok(b"MZ new".to_vec())
            },
            |bytes| {
                assert_eq!(bytes, b"MZ new");
                assert_eq!(state(&s), Install::Installing, "installing shown while swapping");
                Ok(())
            },
        );
        assert_eq!(mid, Some(Install::Downloading { done: 5, total: Some(10) }), "progress reaches the card");
        assert_eq!(state(&s), Install::Ready("v9.9.9".into()));
    }

    #[test]
    fn install_failures_end_in_failed_and_skip_the_swap() {
        let s = Shared::default();
        let mut swapped = false;
        run_install_with(&s, &release(), |_, _| Err(anyhow::anyhow!("download is damaged (checksum mismatch)")), |_| {
            swapped = true;
            Ok(())
        });
        assert!(!swapped, "a bad download is never installed");
        assert!(matches!(state(&s), Install::Failed(e) if e.contains("checksum")));

        let s = Shared::default();
        run_install_with(&s, &release(), |_, _| Ok(b"MZ".to_vec()), |_| Err(anyhow::anyhow!("can't replace")));
        assert!(matches!(state(&s), Install::Failed(e) if e.contains("replace")));
    }

    #[test]
    fn notice_only_once_and_only_after_a_real_version_change() {
        let mut u = Updates::default();
        // Fresh install (no previous version): no notice, but remembered.
        assert_eq!(u.take_updated_notice(), None);
        if !update::CURRENT.ends_with("-dev") {
            assert_eq!(u.prefs.last_version, update::CURRENT);
        }
        // Asking again in the same run: nothing.
        assert_eq!(u.take_updated_notice(), None);
    }

    fn auto() -> CheckReq {
        CheckReq { prereleases: true, auto_install: true, skipped: String::new() }
    }

    #[test]
    fn auto_install_skips_skipped_running_and_installed_versions() {
        let mut r = release();
        r.exe_url = Some("x".into());
        assert!(should_auto_install(&auto(), &r, &Install::Idle));
        assert!(should_auto_install(&auto(), &r, &Install::Failed("x".into())), "failures are retried");
        assert!(!should_auto_install(&CheckReq { auto_install: false, ..auto() }, &r, &Install::Idle));
        assert!(!should_auto_install(&CheckReq { skipped: "v9.9.9".into(), ..auto() }, &r, &Install::Idle));
        assert!(!should_auto_install(&auto(), &r, &Install::Ready("v9.9.9".into())), "never installed twice");
        assert!(!should_auto_install(&auto(), &r, &Install::Installing));
        assert!(!should_auto_install(&auto(), &release(), &Install::Idle), "no in-app download");
    }

    #[test]
    fn auto_installs_announce_once_installed_not_when_found() {
        let mut r = release();
        r.exe_url = Some("x".into());
        let mut u = Updates { prefs: UpdatesCfg { auto_install: true, ..Default::default() }, status: Status::Available(r.clone()), ..Default::default() };
        assert_eq!(u.announcement(), None, "quiet while it installs");
        u.install = Install::Failed("checksum".into());
        assert_eq!(u.announcement(), None, "failures are never a popup");
        u.install = Install::Ready("v9.9.9".into());
        assert_eq!(u.announcement(), Some(Announce::Installed("v9.9.9".into())));
        assert_eq!(u.announcement(), None, "once");
        // Automatic installs off: offered with a toast, once.
        let mut u = Updates { prefs: UpdatesCfg { auto_install: false, ..Default::default() }, status: Status::Available(r.clone()), ..Default::default() };
        assert_eq!(u.announcement(), Some(Announce::Available(r)));
        assert_eq!(u.announcement(), None);
    }

    /// Every text drawn in one frame of the Updates card, with where it is.
    fn card_texts(ctx: &egui::Context, u: &mut Updates, input: egui::RawInput) -> Vec<(String, egui::Pos2)> {
        let out = ctx.run(input, |c| {
            egui::CentralPanel::default().show(c, |ui| u.card(ui, egui::Color32::LIGHT_BLUE));
        });
        fn walk(s: &egui::Shape, out: &mut Vec<(String, egui::Pos2)>) {
            match s {
                egui::Shape::Text(t) => out.push((t.galley.text().to_string(), t.pos + t.galley.rect.center().to_vec2())),
                egui::Shape::Vec(v) => v.iter().for_each(|s| walk(s, out)),
                _ => {}
            }
        }
        let mut texts = Vec::new();
        out.shapes.iter().for_each(|c| walk(&c.shape, &mut texts));
        texts
    }

    #[test]
    fn card_shows_the_installed_version_and_restart_now() {
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        let mut u = Updates { supported: true, offline: true, status: Status::Available(release()), install: Install::Ready("v9.9.9".into()), ..Default::default() };
        let screen = Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(600.0, 900.0)));
        let raw = |t: f64, events: Vec<egui::Event>| egui::RawInput { screen_rect: screen, time: Some(t), events, ..Default::default() };
        let texts = card_texts(&ctx, &mut u, raw(0.0, vec![]));
        assert!(texts.iter().any(|(t, _)| t == "v9.9.9 is installed: it starts next time RSOverlay starts"), "{texts:?}");
        assert!(!texts.iter().any(|(t, _)| t == "Install update"), "no Install button once installed");
        let at = texts.iter().find(|(t, _)| t == "Restart now").expect("Restart now button").1;
        // Click it: the app's existing restart flow takes over.
        let press = |pressed| egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
        card_texts(&ctx, &mut u, raw(0.1, vec![egui::Event::PointerMoved(at)]));
        card_texts(&ctx, &mut u, raw(0.2, vec![press(true)]));
        card_texts(&ctx, &mut u, raw(0.3, vec![press(false)]));
        assert!(u.restart_requested);
        // Still shown when a later check can't reach GitHub.
        u.status = Status::Failed("offline".into());
        let texts = card_texts(&ctx, &mut u, raw(0.4, vec![]));
        assert!(texts.iter().any(|(t, _)| t.ends_with("is installed: it starts next time RSOverlay starts")));
    }
}

/// The automatic install end to end: fake release server (transport),
/// real SHA-256 check, real swap of a throwaway exe. No click anywhere.
#[cfg(all(test, windows))]
mod auto_install {
    use super::*;

    const BASE: &str = "https://github.com/rsvr-apps/RSOverlay/releases/download/v9.9.9/";

    fn release() -> Release {
        Release {
            tag: "v9.9.9".into(),
            url: format!("{}/tag/v9.9.9", update::RELEASES_URL),
            prerelease: true,
            notes: String::new(),
            exe_url: Some(format!("{BASE}RSOverlay-v9.9.9-windows-x64.exe")),
            sha_url: Some(format!("{BASE}RSOverlay-v9.9.9-windows-x64.exe.sha256")),
        }
    }

    fn new_exe() -> (Vec<u8>, String) {
        let mut exe = b"MZ".to_vec();
        exe.extend((0..100_000u32).map(|i| (i % 251) as u8));
        let sha = format!("{} *RSOverlay-v9.9.9-windows-x64.exe\n", update::sha256_hex(&exe).unwrap());
        (exe, sha)
    }

    /// A throwaway installed exe in its own temp folder.
    fn temp_exe(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("rso-auto-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("rsoverlay.exe");
        std::fs::write(&exe, b"MZ old version").unwrap();
        exe
    }

    /// One check against the fake server: `served` is the exe it hands out.
    fn check_once(s: &Shared, req: &CheckReq, exe: &std::path::Path, served: &[u8], sha: &str, asked: &mut Vec<String>) {
        let mut server = |url: &str, max: usize, progress: &mut dyn FnMut(u64, Option<u64>)| -> anyhow::Result<Vec<u8>> {
            asked.push(url.to_string());
            let body = if url.ends_with(".sha256") { sha.as_bytes() } else { served };
            anyhow::ensure!(body.len() <= max, "too large");
            progress(body.len() as u64, Some(body.len() as u64));
            Ok(body.to_vec())
        };
        run_check_with(s, req, |_| Ok(Some(release())), |r, p| update::download_via(r, &mut server, p), |b| update::install_at(exe, b));
    }

    fn req(auto_install: bool) -> CheckReq {
        CheckReq { prereleases: true, auto_install, skipped: String::new() }
    }

    #[test]
    fn found_is_downloaded_verified_and_installed_without_a_click() {
        let (new, sha) = new_exe();
        let exe = temp_exe("found");
        let s = Shared::default();
        let mut asked = Vec::new();
        check_once(&s, &req(true), &exe, &new, &sha, &mut asked);
        assert_eq!(*s.status.lock().unwrap(), Status::Available(release()));
        assert_eq!(*s.install.lock().unwrap(), Install::Ready("v9.9.9".into()));
        assert_eq!(std::fs::read(&exe).unwrap(), new, "new version swapped in");
        assert_eq!(asked.len(), 2, "checksum + exe");
        // The next check finds the same version (still running the old
        // one): not downloaded again.
        check_once(&s, &req(true), &exe, &new, &sha, &mut asked);
        assert_eq!(asked.len(), 2);
        let _ = std::fs::remove_dir_all(exe.parent().unwrap());
    }

    #[test]
    fn with_auto_install_off_it_is_only_offered() {
        let (new, sha) = new_exe();
        let exe = temp_exe("off");
        let s = Shared::default();
        let mut asked = Vec::new();
        check_once(&s, &req(false), &exe, &new, &sha, &mut asked);
        assert_eq!(*s.status.lock().unwrap(), Status::Available(release()));
        assert_eq!(*s.install.lock().unwrap(), Install::Idle);
        assert!(asked.is_empty(), "nothing downloaded");
        assert_eq!(std::fs::read(&exe).unwrap(), b"MZ old version");
        let _ = std::fs::remove_dir_all(exe.parent().unwrap());
    }

    #[test]
    fn a_failed_verify_installs_nothing_and_is_retried_next_check() {
        let (new, sha) = new_exe();
        let mut damaged = new.clone();
        damaged[5000] ^= 1;
        let exe = temp_exe("retry");
        let s = Shared::default();
        let mut asked = Vec::new();
        check_once(&s, &req(true), &exe, &damaged, &sha, &mut asked);
        assert!(matches!(&*s.install.lock().unwrap(), Install::Failed(e) if e.contains("checksum")));
        assert_eq!(std::fs::read(&exe).unwrap(), b"MZ old version", "nothing installed");
        // Next check, good download: installed.
        check_once(&s, &req(true), &exe, &new, &sha, &mut asked);
        assert_eq!(*s.install.lock().unwrap(), Install::Ready("v9.9.9".into()));
        assert_eq!(std::fs::read(&exe).unwrap(), new);
        let _ = std::fs::remove_dir_all(exe.parent().unwrap());
    }
}
