//! Updates (non-Steam builds): asks GitHub Releases whether a newer
//! RSOverlay exists, downloads the new exe, checks its SHA-256 against
//! the release's checksum file and swaps it in. With "Install updates
//! automatically" on (the default) that happens in the background; the
//! new version starts the next time RSOverlay starts (it never restarts
//! itself). Steam builds don't use this (Steam updates them).
//!
//! Privacy: anonymous HTTPS GETs to github.com with a generic User-Agent.
//! Nothing about the user or their machine is sent.

/// GitHub `owner/repo` the releases come from.
pub const REPO: &str = "rsvr-apps/RSOverlay";

/// Every release page link must start with this (it's opened in the
/// browser, so never trust a URL from the response blindly).
pub const RELEASES_URL: &str = "https://github.com/rsvr-apps/RSOverlay/releases";

/// Where testers report problems.
pub const ISSUES_URL: &str = "https://github.com/rsvr-apps/RSOverlay/issues";

/// This build's version: the release tag the build was made from (set
/// by the release workflow, e.g. "0.1.0-beta.3"), else the Cargo version
/// with "-dev" for local builds. Used for display *and* the update
/// check, so a beta build is told about the next beta.
pub const CURRENT: &str = match option_env!("RSO_VERSION") {
    Some(v) => v,
    None => concat!(env!("CARGO_PKG_VERSION"), "-dev"),
};

/// A build compiled locally (not by the release workflow): it never
/// checks for or installs updates, so it can't be "updated" over.
pub fn is_dev_build() -> bool {
    CURRENT.ends_with("-dev")
}

/// Short commit the build came from (release builds), if known.
pub const COMMIT: Option<&str> = option_env!("RSO_COMMIT");

/// This version's release notes (Markdown), built in by the release
/// workflow so "What's new" works offline after an update.
pub const NOTES: Option<&str> = option_env!("RSO_NOTES");


/// Owners whose release pages and downloads are trusted: the original
/// account, and the rsvr-apps organization the repository moves to.
/// Builds from before the move ask the old address, which GitHub
/// redirects; the releases it returns live under rsvr-apps.
pub const OWNERS: [&str; 2] = ["affectioned", "rsvr-apps"];

/// The systems a release has a build for.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Os {
    Windows,
    Linux,
}

/// ELF `e_machine` of this build's CPU (x86-64 / aarch64).
const ELF_MACHINE: u8 = if cfg!(target_arch = "aarch64") { 0xB7 } else { 0x3E };

/// What this build runs on (and so which release asset it updates from).
pub const THIS_OS: Os = if cfg!(windows) { Os::Windows } else { Os::Linux };

impl Os {
    /// Suffix of the bare program's asset name.
    pub fn program_suffix(self) -> &'static str {
        match self {
            Os::Windows => "-windows-x64.exe",
            // ARM Linux (the Steam Frame) has its own build.
            Os::Linux if cfg!(target_arch = "aarch64") => "-linux-arm64",
            Os::Linux => "-linux-x64",
        }
    }

    /// Does `bytes` look like a program of this OS (PE / ELF header)?
    pub fn is_program(self, bytes: &[u8]) -> bool {
        match self {
            Os::Windows => bytes.starts_with(b"MZ"),
            // ELF, built for this CPU: e_machine (byte 18) is 0xB7 for
            // aarch64, 0x3E for x86-64. Swapping in the other one would
            // leave a program that can't start.
            Os::Linux => bytes.starts_with(b"\x7fELF") && bytes.get(18) == Some(&ELF_MACHINE),
        }
    }
}

fn repo_name() -> &'static str {
    REPO.rsplit('/').next().unwrap_or(REPO)
}

/// This repository's releases list or one of its release pages, under
/// either owner.
pub fn is_release_page(u: &str) -> bool {
    OWNERS.iter().any(|o| {
        let base = format!("https://github.com/{o}/{}/releases", repo_name());
        u == base || u.starts_with(&format!("{base}/"))
    })
}

/// A release download of this repository, under either owner.
pub fn is_download(u: &str) -> bool {
    OWNERS
        .iter()
        .any(|o| u.starts_with(&format!("https://github.com/{o}/{}/releases/download/", repo_name())))
}

/// "RSOverlay 0.1.0-beta.3 (d8843e6)" — what to quote in a bug report.
pub fn version_line() -> String {
    match COMMIT {
        Some(c) => format!("RSOverlay {CURRENT} ({c})"),
        None => format!("RSOverlay {CURRENT}"),
    }
}

/// Issue tracker "new issue" page with the version filled in.
pub fn new_issue_url() -> String {
    let body = format!("**Version:** {}%0A**Headset:** %0A%0A**What happened:**%0A%0A**What I expected:**%0A", version_line().replace(' ', "%20"));
    format!("{ISSUES_URL}/new?body={body}")
}

/// A published release newer than this build.
#[derive(Clone, Debug, PartialEq)]
pub struct Release {
    /// Tag as published, e.g. "v0.2.0" or "v0.2.0-beta.1".
    pub tag: String,
    /// Release page (always passes [`is_release_page`]).
    pub url: String,
    /// A tester (pre-release) build.
    pub prerelease: bool,
    /// Release notes (Markdown), shown as "What's new".
    pub notes: String,
    /// The bare exe + its `.sha256` (releases from v0.2.0-beta.2 on).
    /// `None` → the update can only be fetched from the release page.
    pub exe_url: Option<String>,
    pub sha_url: Option<String>,
}

/// Semver-ish version: major.minor.patch plus an optional pre-release
/// suffix. A pre-release sorts *before* its final release
/// (0.2.0-beta.1 < 0.2.0), and pre-releases compare by their dotted
/// parts, numerically where both are numbers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Version {
    pub core: (u64, u64, u64),
    pub pre: Vec<String>,
}

impl Version {
    /// Parse "v1.2.3", "1.2.3" or "1.2.3-beta.4" (build metadata after
    /// `+` is ignored). `None` if it isn't a version.
    pub fn parse(s: &str) -> Option<Self> {
        let s = s.trim().trim_start_matches(['v', 'V']);
        let s = s.split('+').next()?;
        let (core, pre) = match s.split_once('-') {
            Some((c, p)) => (c, p.split('.').map(str::to_string).collect()),
            None => (s, Vec::new()),
        };
        let mut it = core.split('.').map(|n| n.parse::<u64>().ok());
        let v = (it.next()??, it.next()??, it.next()??);
        if it.next().is_some() {
            return None;
        }
        Some(Self { core: v, pre })
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        use std::cmp::Ordering::*;
        self.core.cmp(&other.core).then_with(|| match (self.pre.is_empty(), other.pre.is_empty()) {
            (true, true) => Equal,
            (true, false) => Greater,
            (false, true) => Less,
            (false, false) => {
                for (a, b) in self.pre.iter().zip(&other.pre) {
                    let o = match (a.parse::<u64>(), b.parse::<u64>()) {
                        (Ok(x), Ok(y)) => x.cmp(&y),
                        (Ok(_), Err(_)) => Less,
                        (Err(_), Ok(_)) => Greater,
                        (Err(_), Err(_)) => a.cmp(b),
                    };
                    if o != Equal {
                        return o;
                    }
                }
                self.pre.len().cmp(&other.pre.len())
            }
        })
    }
}

/// From a GitHub `/releases` response (JSON array), the newest release
/// above `current`. Drafts are skipped; pre-releases only when
/// `prereleases` is on. Links that fail [`is_release_page`] are rejected.
pub fn newest_from_json(json: &str, current: &str, prereleases: bool) -> Option<Release> {
    newest_for(THIS_OS, json, current, prereleases)
}

/// [`newest_from_json`] for the build of any OS.
pub fn newest_for(os: Os, json: &str, current: &str, prereleases: bool) -> Option<Release> {
    #[derive(serde::Deserialize)]
    struct Asset {
        name: String,
        browser_download_url: String,
    }
    #[derive(serde::Deserialize)]
    struct Gh {
        tag_name: String,
        html_url: String,
        #[serde(default)]
        draft: bool,
        #[serde(default)]
        prerelease: bool,
        #[serde(default)]
        body: Option<String>,
        #[serde(default)]
        assets: Vec<Asset>,
    }
    let list: Vec<Gh> = serde_json::from_str(json).ok()?;
    let current = Version::parse(current)?;
    list.into_iter()
        .filter(|r| !r.draft && (prereleases || !r.prerelease))
        .filter(|r| is_release_page(&r.html_url))
        .filter_map(|r| Version::parse(&r.tag_name).map(|v| (v, r)))
        .filter(|(v, _)| *v > current)
        .max_by(|a, b| a.0.cmp(&b.0))
        .map(|(_, r)| {
            let asset = |suffix: &str| {
                r.assets
                    .iter()
                    .find(|a| a.name.ends_with(suffix) && is_download(&a.browser_download_url))
                    .map(|a| a.browser_download_url.clone())
            };
            let suffix = os.program_suffix();
            let (exe_url, sha_url) = (asset(suffix), asset(&format!("{suffix}.sha256")));
            let both = exe_url.is_some() && sha_url.is_some();
            Release {
                notes: r.body.unwrap_or_default(),
                exe_url: exe_url.filter(|_| both),
                sha_url: sha_url.filter(|_| both),
                tag: r.tag_name,
                url: r.html_url,
                prerelease: r.prerelease,
            }
        })
}

/// Ask GitHub for the newest release above this build. Blocking (run it
/// off the UI thread); ~1 request, 10 s timeout.
pub fn check(prereleases: bool) -> anyhow::Result<Option<Release>> {
    let body = http_get("api.github.com", &format!("/repos/{REPO}/releases?per_page=20"), MAX_BODY, &mut |_, _| {})?;
    Ok(newest_from_json(&String::from_utf8(body)?, CURRENT, prereleases))
}

/// Largest exe we'll download. The Windows exe passed 64 MB with
/// voice typing on the GPU (beta.10, ~71 MB): leave lots of room.
const MAX_EXE: usize = 256 << 20;

/// Download `r`'s exe, reporting (bytes so far, total if known), and
/// check it against the release's SHA-256 file. Returns the verified
/// bytes; nothing is written to disk.
pub fn download(r: &Release, progress: &mut dyn FnMut(u64, Option<u64>)) -> anyhow::Result<Vec<u8>> {
    download_via(r, &mut |url, max, p| get_url(url, max, p), progress)
}

/// A download transport: (url, max bytes, progress) → body. Real
/// downloads use HTTPS to GitHub; tests pass a fake.
pub type Transport<'a> = dyn FnMut(&str, usize, &mut dyn FnMut(u64, Option<u64>)) -> anyhow::Result<Vec<u8>> + 'a;

/// [`download`] over any transport: URLs are checked against this repo's
/// release downloads *before* the transport is asked for them.
pub fn download_via(r: &Release, get: &mut Transport<'_>, progress: &mut dyn FnMut(u64, Option<u64>)) -> anyhow::Result<Vec<u8>> {
    let (Some(exe_url), Some(sha_url)) = (&r.exe_url, &r.sha_url) else {
        anyhow::bail!("this release has no in-app download");
    };
    for u in [exe_url, sha_url] {
        anyhow::ensure!(is_download(u), "refusing to download from {u}");
    }
    let sha_text = String::from_utf8(get(sha_url, 4096, &mut |_, _| {})?)?;
    let want = parse_sha256(&sha_text).ok_or_else(|| anyhow::anyhow!("checksum file unreadable"))?;
    let bytes = get(exe_url, MAX_EXE, progress)?;
    let got = sha256(&bytes)?;
    anyhow::ensure!(got == want, "download is damaged (checksum mismatch)");
    anyhow::ensure!(
        THIS_OS.is_program(&bytes),
        "download isn't a {} program for this computer",
        if cfg!(windows) { "Windows" } else { "Linux" }
    );
    Ok(bytes)
}

/// First 64-hex-digit token of a `sha256sum` / `certutil` style file.
fn parse_sha256(text: &str) -> Option<[u8; 32]> {
    let hex = text.split_whitespace().find(|t| t.len() == 64 && t.chars().all(|c| c.is_ascii_hexdigit()))?;
    let mut out = [0u8; 32];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

/// Swap the running exe for `bytes`: the current one is renamed to
/// `rsoverlay.old.exe` (Windows allows renaming a running exe) and the new
/// the new one written in its place. On any failure the original is put back.
/// Linux: the new program is written next to it, made executable and
/// renamed over the running one (Linux lets a running program's file be
/// replaced; the old copy lives on until it exits).
pub fn install(bytes: &[u8]) -> anyhow::Result<()> {
    install_at(&strip_deleted(std::env::current_exe()?), bytes)
}

/// `/proc/self/exe` reads "<path> (deleted)" after the file was replaced
/// by an update; the path itself is what a second update must replace.
pub fn strip_deleted(p: std::path::PathBuf) -> std::path::PathBuf {
    match p.to_str().and_then(|s| s.strip_suffix(" (deleted)")) {
        Some(clean) => std::path::PathBuf::from(clean),
        None => p,
    }
}

/// Where the new program is written before it replaces the running one:
/// next to it (a rename needs the same filesystem).
#[cfg(not(windows))]
fn staging_path(exe: &std::path::Path) -> std::path::PathBuf {
    let mut name = exe.file_name().unwrap_or_default().to_os_string();
    name.push(".new");
    exe.with_file_name(name)
}

#[cfg(not(windows))]
pub fn install_at(exe: &std::path::Path, bytes: &[u8]) -> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let tmp = staging_path(exe);
    let write = || -> std::io::Result<()> {
        std::fs::write(&tmp, bytes)?;
        // Keep the old file's mode, and always executable by the owner.
        let mode = std::fs::metadata(exe).map(|m| m.permissions().mode()).unwrap_or(0o755);
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(mode | 0o700))
    };
    if let Err(e) = write() {
        let _ = std::fs::remove_file(&tmp);
        anyhow::bail!("can't write next to {}: {e}", exe.display());
    }
    if let Err(e) = std::fs::rename(&tmp, exe) {
        let _ = std::fs::remove_file(&tmp);
        anyhow::bail!("can't install the new version: {e}");
    }
    Ok(())
}

/// [`install`] for any exe path (tests use a throwaway copy).
#[cfg(windows)]
pub fn install_at(exe: &std::path::Path, bytes: &[u8]) -> anyhow::Result<()> {
    let exe = exe.to_path_buf();
    let old = exe.with_extension("old.exe");
    let tmp = exe.with_extension("new.exe");
    std::fs::write(&tmp, bytes).map_err(|e| anyhow::anyhow!("can't write next to {}: {e}", exe.display()))?;
    let _ = std::fs::remove_file(&old);
    if let Err(e) = std::fs::rename(&exe, &old) {
        let _ = std::fs::remove_file(&tmp);
        anyhow::bail!("can't replace {}: {e}", exe.display());
    }
    if let Err(e) = std::fs::rename(&tmp, &exe) {
        let _ = std::fs::rename(&old, &exe);
        let _ = std::fs::remove_file(&tmp);
        anyhow::bail!("can't install the new version: {e}");
    }
    Ok(())
}

/// Remove the previous exe left by an update (call at startup).
pub fn cleanup_after_update() {
    if let Ok(exe) = std::env::current_exe() {
        cleanup_at(&exe);
    }
}

/// [`cleanup_after_update`] for any exe path.
pub fn cleanup_at(exe: &std::path::Path) {
    #[cfg(windows)]
    {
        let _ = std::fs::remove_file(exe.with_extension("old.exe"));
        let _ = std::fs::remove_file(exe.with_extension("new.exe"));
    }
    #[cfg(not(windows))]
    let _ = std::fs::remove_file(staging_path(exe));
}

/// Start the (new) exe with this process's arguments plus
/// `--after-update <pid>`, so it waits for us to exit before starting
/// (two copies would fight over the SteamVR overlay keys).
pub fn spawn_updated() -> anyhow::Result<()> {
    let exe = strip_deleted(std::env::current_exe()?);
    std::process::Command::new(exe).args(restart_args(std::env::args().skip(1), std::process::id())).spawn()?;
    Ok(())
}

/// The arguments the restarted copy gets: ours, minus any earlier
/// `--after-update <pid>`, plus `--after-update <our pid>`.
pub fn restart_args(args: impl IntoIterator<Item = String>, pid: u32) -> Vec<String> {
    let mut out = Vec::new();
    let mut it = args.into_iter();
    while let Some(a) = it.next() {
        if a == "--after-update" {
            it.next();
        } else {
            out.push(a);
        }
    }
    out.push("--after-update".into());
    out.push(pid.to_string());
    out
}

/// `--after-update <pid>`: wait (up to 15 s) for the old process to exit.
pub fn wait_for_previous(pid: u32) {
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::System::Threading::{OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE};
        // SAFETY: a process handle we own and close.
        unsafe {
            if let Ok(h) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
                WaitForSingleObject(h, 15_000);
                let _ = CloseHandle(h);
            }
        }
    }
    #[cfg(not(windows))]
    {
        // No pidfd without libc: /proc/<pid> exists until the process is gone.
        let proc = std::path::PathBuf::from(format!("/proc/{pid}"));
        let until = std::time::Instant::now() + std::time::Duration::from_secs(15);
        while proc.exists() && std::time::Instant::now() < until {
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }
}

/// GET a full https:// URL (only this repo's release downloads).
fn get_url(url: &str, max: usize, progress: &mut dyn FnMut(u64, Option<u64>)) -> anyhow::Result<Vec<u8>> {
    anyhow::ensure!(is_download(url), "refusing to download from {url}");
    let path = &url["https://github.com".len()..];
    http_get("github.com", path, max, progress)
}

/// Where voice-typing models come from: whisper.cpp's model repository.
pub const MODEL_HOST: &str = "huggingface.co";
pub const MODEL_PATH: &str = "/ggerganov/whisper.cpp/resolve/main/";

/// Download a speech model file (`ggml-*.bin`) and check its SHA-256
/// (hex) before handing it back.
pub fn download_model(file: &str, sha256_hex: &str, max: usize, progress: &mut dyn FnMut(u64, Option<u64>)) -> anyhow::Result<Vec<u8>> {
    anyhow::ensure!(
        file.starts_with("ggml-") && file.ends_with(".bin") && file.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c)),
        "not a model file: {file}"
    );
    let body = http_get(MODEL_HOST, &format!("{MODEL_PATH}{file}"), max, progress)?;
    let got = self::sha256_hex(&body)?;
    anyhow::ensure!(got.eq_ignore_ascii_case(sha256_hex), "{file}: checksum mismatch (got {got})");
    Ok(body)
}

/// SHA-256 of `data` as lowercase hex (as in a `.sha256` file).
pub fn sha256_hex(data: &[u8]) -> anyhow::Result<String> {
    Ok(sha256(data)?.iter().map(|b| format!("{b:02x}")).collect())
}

#[cfg(windows)]
fn sha256(data: &[u8]) -> anyhow::Result<[u8; 32]> {
    use windows::Win32::Security::Cryptography::{BCryptHash, BCRYPT_SHA256_ALG_HANDLE};
    let mut out = [0u8; 32];
    // SAFETY: CNG one-shot hash with the SHA-256 pseudo-handle (Win10+).
    let st = unsafe { BCryptHash(BCRYPT_SHA256_ALG_HANDLE, None, data, &mut out) };
    anyhow::ensure!(st.is_ok(), "SHA-256 failed: {st:?}");
    Ok(out)
}

#[cfg(not(windows))]
fn sha256(data: &[u8]) -> anyhow::Result<[u8; 32]> {
    use sha2::{Digest, Sha256};
    Ok(Sha256::digest(data).into())
}

/// Open a release page in the default browser. Refuses anything that
/// isn't one of RSOverlay's GitHub release pages.
pub fn open_release_page(url: &str) -> bool {
    if !is_release_page(url) {
        return false;
    }
    open_url(url)
}

/// Open a new issue in the browser, with this build's version filled in.
pub fn open_issues() -> bool {
    open_url(&new_issue_url())
}

/// Open the performance log's folder (created if missing).
pub fn open_performance_folder() -> bool {
    let dir = crate::perflog::dir();
    let _ = std::fs::create_dir_all(&dir);
    open_url(&dir.to_string_lossy())
}

/// Open a file or web page with its default program (a saved report in
/// Notepad, a form in the browser).
pub fn open_path(target: &str) -> bool {
    open_url(target)
}

/// Open RSOverlay's log folder in Explorer (created if missing).
pub fn open_logs_folder() -> bool {
    let dir = crate::config::logs_dir();
    let _ = std::fs::create_dir_all(&dir);
    open_url(&dir.to_string_lossy())
}

#[cfg(windows)]
fn open_url(url: &str) -> bool {
    use windows::core::{w, HSTRING, PCWSTR};
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    // SAFETY: valid, NUL-terminated wide strings for the call's duration.
    let r = unsafe { ShellExecuteW(HWND(0), w!("open"), &HSTRING::from(url), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL) };
    r.0 > 32
}

/// Linux: `xdg-open` (the desktop's default browser / file manager).
/// Gamescope has none of those; then this only logs.
#[cfg(not(windows))]
fn open_url(url: &str) -> bool {
    let url = url.to_string();
    let _ = std::thread::Builder::new().name("rso-open".into()).spawn(move || {
        // SteamVR starts overlay apps with its own runtime libraries on
        // LD_LIBRARY_PATH, which can break the browser we start.
        let r = std::process::Command::new("xdg-open")
            .arg(&url)
            .env_remove("LD_LIBRARY_PATH")
            .env_remove("LD_PRELOAD")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
        match r {
            // Reaped here so no zombie is left behind.
            Ok(mut child) => {
                let _ = child.wait();
            }
            Err(e) => tracing::warn!("couldn't open {url} (is xdg-open installed?): {e}"),
        }
    });
    true
}

/// Largest API response accepted (the release list is a few tens of KB).
const MAX_BODY: usize = 2 << 20;

/// HTTPS GET `host` + `path` (redirects followed, e.g. to GitHub's
/// download CDN), up to `max` bytes, reporting progress.
#[cfg(windows)]
fn http_get(host: &str, path: &str, max: usize, progress: &mut dyn FnMut(u64, Option<u64>)) -> anyhow::Result<Vec<u8>> {
    use windows::core::{w, HSTRING, PCWSTR};
    use windows::Win32::Networking::WinHttp::*;

    struct H(*mut core::ffi::c_void);
    impl Drop for H {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: a handle WinHTTP gave us, closed once.
                unsafe {
                    let _ = WinHttpCloseHandle(self.0);
                }
            }
        }
    }
    let nonnull = |h: *mut core::ffi::c_void, what: &str| -> anyhow::Result<H> {
        anyhow::ensure!(!h.is_null(), "{what}: {}", std::io::Error::last_os_error());
        Ok(H(h))
    };

    // SAFETY: plain WinHTTP calls; every handle is owned by an `H` and
    // closed in reverse order; buffers outlive the calls using them.
    unsafe {
        let session = nonnull(
            WinHttpOpen(w!("RSOverlay"), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, PCWSTR::null(), PCWSTR::null(), 0),
            "WinHttpOpen",
        )?;
        WinHttpSetTimeouts(session.0, 5_000, 5_000, 15_000, 15_000)?;
        let conn = nonnull(WinHttpConnect(session.0, &HSTRING::from(host), INTERNET_DEFAULT_HTTPS_PORT, 0), "WinHttpConnect")?;
        let req = nonnull(
            WinHttpOpenRequest(conn.0, w!("GET"), &HSTRING::from(path), PCWSTR::null(), PCWSTR::null(), std::ptr::null(), WINHTTP_FLAG_SECURE),
            "WinHttpOpenRequest",
        )?;
        let headers: Vec<u16> = "Accept: application/vnd.github+json\r\nX-GitHub-Api-Version: 2022-11-28\r\n".encode_utf16().collect();
        WinHttpSendRequest(req.0, Some(&headers), None, 0, 0, 0)?;
        WinHttpReceiveResponse(req.0, std::ptr::null_mut())?;
        let mut status = 0u32;
        let mut len = std::mem::size_of::<u32>() as u32;
        WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut status as *mut u32 as *mut _),
            &mut len,
            std::ptr::null_mut(),
        )?;
        anyhow::ensure!(status == 200, "{host} answered HTTP {status}");
        // Content-Length, when the server sends it (for the progress bar).
        let mut total = 0u32;
        let mut len = std::mem::size_of::<u32>() as u32;
        let total = WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_CONTENT_LENGTH | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut total as *mut u32 as *mut _),
            &mut len,
            std::ptr::null_mut(),
        )
        .ok()
        .map(|()| u64::from(total));
        let mut body = Vec::new();
        let mut buf = [0u8; 64 * 1024];
        progress(0, total);
        loop {
            let mut read = 0u32;
            WinHttpReadData(req.0, buf.as_mut_ptr() as *mut _, buf.len() as u32, &mut read)?;
            if read == 0 {
                break;
            }
            body.extend_from_slice(&buf[..read as usize]);
            anyhow::ensure!(body.len() <= max, "response too large");
            progress(body.len() as u64, total);
        }
        Ok(body)
    }
}

/// Linux: ureq over rustls with the bundled Mozilla roots. HTTPS only,
/// redirects followed (to GitHub's download CDN), 5 s to connect, 15 s
/// without data, 5 minutes in all.
#[cfg(not(windows))]
fn http_get(host: &str, path: &str, max: usize, progress: &mut dyn FnMut(u64, Option<u64>)) -> anyhow::Result<Vec<u8>> {
    use std::io::Read;
    use std::time::Duration;
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .user_agent("RSOverlay")
        .https_only(true)
        .max_redirects(5)
        .timeout_connect(Some(Duration::from_secs(5)))
        .timeout_per_read(Some(Duration::from_secs(15)))
        .timeout_global(Some(Duration::from_secs(300)))
        .build()
        .into();
    let mut resp = agent
        .get(format!("https://{host}{path}"))
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .call()
        .map_err(|e| anyhow::anyhow!("{host}: {e}"))?;
    anyhow::ensure!(resp.status().as_u16() == 200, "{host} answered HTTP {}", resp.status().as_u16());
    let total = resp.body().content_length();
    let mut reader = resp.body_mut().as_reader();
    let mut body = Vec::new();
    let mut buf = vec![0u8; 64 * 1024];
    progress(0, total);
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&buf[..n]);
        anyhow::ensure!(body.len() <= max, "response too large");
        progress(body.len() as u64, total);
    }
    Ok(body)
}

#[cfg(test)]
mod tests {

    #[test]
    fn both_owners_are_trusted_and_nobody_else() {
        let name = repo_name();
        for o in ["affectioned", "rsvr-apps"] {
            assert!(is_release_page(&format!("https://github.com/{o}/{name}/releases/tag/v1.0.0")));
            assert!(is_release_page(&format!("https://github.com/{o}/{name}/releases")));
            assert!(is_download(&format!("https://github.com/{o}/{name}/releases/download/v1.0.0/x.exe")));
        }
        assert!(!is_release_page(&format!("https://github.com/evil/{name}/releases/tag/v1.0.0")));
        assert!(!is_release_page(&format!("https://github.com/rsvr-apps/{name}Evil/releases/tag/v1")));
        assert!(!is_download(&format!("https://github.com/evil/{name}/releases/download/v1/x.exe")));
        assert!(!is_download("https://evil.example/x.exe"));
    }
    use super::*;

    fn v(s: &str) -> Version {
        Version::parse(s).unwrap()
    }

    #[test]
    fn beta_builds_are_offered_the_next_beta() {
        // The bug this guards: comparing against the bare Cargo version
        // ("0.1.0") hid every 0.1.0-beta.N from beta testers.
        let list = r#"[{"tag_name":"v0.1.0-beta.3","html_url":"https://github.com/rsvr-apps/RSOverlay/releases/tag/v0.1.0-beta.3","draft":false,"prerelease":true}]"#;
        assert!(newest_from_json(list, "0.1.0-beta.2", true).is_some());
        assert!(newest_from_json(list, "0.1.0", true).is_none());
    }

    #[test]
    fn release_assets_and_notes_are_read_only_from_this_repo() {
        let list = r##"[{"tag_name":"v9.0.0","html_url":"https://github.com/rsvr-apps/RSOverlay/releases/tag/v9.0.0","body":"New\n- thing",
            "assets":[
              {"name":"RSOverlay-v9.0.0-windows-x64.exe","browser_download_url":"https://github.com/rsvr-apps/RSOverlay/releases/download/v9.0.0/RSOverlay-v9.0.0-windows-x64.exe"},
              {"name":"RSOverlay-v9.0.0-windows-x64.exe.sha256","browser_download_url":"https://github.com/rsvr-apps/RSOverlay/releases/download/v9.0.0/RSOverlay-v9.0.0-windows-x64.exe.sha256"}]},
          {"tag_name":"v8.0.0","html_url":"https://github.com/rsvr-apps/RSOverlay/releases/tag/v8.0.0",
            "assets":[
              {"name":"RSOverlay-v8.0.0-windows-x64.exe","browser_download_url":"https://evil.example/x.exe"},
              {"name":"RSOverlay-v8.0.0-windows-x64.exe.sha256","browser_download_url":"https://github.com/rsvr-apps/RSOverlay/releases/download/v8.0.0/x.sha256"}]}]"##;
        let r = newest_for(Os::Windows, list, "1.0.0", false).unwrap();
        assert_eq!(r.tag, "v9.0.0");
        assert!(r.notes.contains("thing"));
        assert!(r.exe_url.is_some() && r.sha_url.is_some());
        // An off-site exe means no in-app install at all for that release.
        let l8 = list.replace("v9.0.0", "v7.0.0");
        let r8 = newest_for(Os::Windows, &l8, "1.0.0", false).unwrap();
        assert_eq!(r8.tag, "v8.0.0");
        assert!(r8.exe_url.is_none() && r8.sha_url.is_none());
    }

    #[test]
    fn each_os_updates_from_its_own_asset() {
        let dl = "https://github.com/rsvr-apps/RSOverlay/releases/download/v9.0.0";
        let asset = |n: &str| format!(r#"{{"name":"{n}","browser_download_url":"{dl}/{n}"}}"#);
        let names = ["RSOverlay-v9.0.0-windows-x64.exe", "RSOverlay-v9.0.0-linux-x64", "RSOverlay-v9.0.0-linux-arm64"];
        let mut assets: Vec<String> = names.iter().map(|n| asset(n)).collect();
        assets.extend(names.iter().map(|n| asset(&format!("{n}.sha256"))));
        let list = format!(
            r#"[{{"tag_name":"v9.0.0","html_url":"https://github.com/rsvr-apps/RSOverlay/releases/tag/v9.0.0","assets":[{}]}}]"#,
            assets.join(",")
        );
        let w = newest_for(Os::Windows, &list, "1.0.0", false).unwrap();
        assert!(w.exe_url.unwrap().ends_with("-windows-x64.exe"));
        let l = newest_for(Os::Linux, &list, "1.0.0", false).unwrap();
        let want = if cfg!(target_arch = "aarch64") { "-linux-arm64" } else { "-linux-x64" };
        assert!(l.exe_url.as_deref().unwrap().ends_with(want));
        assert!(l.sha_url.unwrap().ends_with(&format!("{want}.sha256")));
        // A release with only the Windows build has no Linux download.
        let only_win = list.replace("-linux-x64", "-other").replace("-linux-arm64", "-other2");
        let none = newest_for(Os::Linux, &only_win, "1.0.0", false).unwrap();
        assert!(none.exe_url.is_none() && none.sha_url.is_none());
    }

    #[test]
    fn programs_are_told_apart_by_their_header() {
        assert!(Os::Windows.is_program(b"MZ\x90\0"));
        assert!(!Os::Windows.is_program(b"\x7fELF\x02"));
        let elf = |machine: u8| {
            let mut h = b"\x7fELF\x02\x01".to_vec();
            h.resize(20, 0);
            h[18] = machine;
            h
        };
        assert!(Os::Linux.is_program(&elf(ELF_MACHINE)));
        let other = if ELF_MACHINE == 0xB7 { 0x3E } else { 0xB7 };
        assert!(!Os::Linux.is_program(&elf(other)), "an ELF for the other CPU");
        assert!(!Os::Linux.is_program(b"MZ\x90\0"));
        assert!(!Os::Linux.is_program(b"<html>"));
    }

    #[test]
    fn a_replaced_exe_path_is_cleaned() {
        use std::path::PathBuf;
        assert_eq!(strip_deleted(PathBuf::from("/opt/rso/rsoverlay (deleted)")), PathBuf::from("/opt/rso/rsoverlay"));
        assert_eq!(strip_deleted(PathBuf::from("/opt/rso/rsoverlay")), PathBuf::from("/opt/rso/rsoverlay"));
    }

    #[test]
    fn checksum_files_parse() {
        let h = "a".repeat(64);
        assert_eq!(parse_sha256(&format!("{h}  RSOverlay.exe\n")).unwrap(), [0xaa; 32]);
        assert!(parse_sha256("nope").is_none());
    }

    #[cfg(windows)]
    #[test]
    fn sha256_matches_known_vector() {
        // SHA-256("abc").
        let d = sha256(b"abc").unwrap();
        assert_eq!(d[..4], [0xba, 0x78, 0x16, 0xbf]);
        assert_eq!(d[28..], [0xf2, 0x00, 0x15, 0xad]);
    }

    #[test]
    fn downloads_refuse_other_hosts() {
        assert!(get_url("https://evil.example/x.exe", 10, &mut |_, _| {}).is_err());
    }

    #[test]
    fn issue_link_carries_the_version() {
        assert!(new_issue_url().starts_with("https://github.com/rsvr-apps/RSOverlay/issues/new?body="));
        assert!(new_issue_url().contains(CURRENT));
    }

    #[test]
    fn versions_order_like_semver() {
        assert!(v("v0.2.0") > v("0.1.9"));
        assert!(v("0.2.0") > v("0.2.0-beta.3"));
        assert!(v("0.2.0-beta.10") > v("0.2.0-beta.9"));
        assert!(v("0.2.0-rc.1") > v("0.2.0-beta.9"));
        assert!(v("1.0.0") == v("v1.0.0+build.5"));
        assert!(Version::parse("nightly").is_none());
        assert!(Version::parse("1.2").is_none());
        assert!(Version::parse("1.2.3.4").is_none());
    }

    const LIST: &str = r#"[
        {"tag_name":"v0.3.0-beta.1","html_url":"https://github.com/rsvr-apps/RSOverlay/releases/tag/v0.3.0-beta.1","draft":false,"prerelease":true},
        {"tag_name":"v0.2.0","html_url":"https://github.com/rsvr-apps/RSOverlay/releases/tag/v0.2.0","draft":false,"prerelease":false},
        {"tag_name":"v9.0.0","html_url":"https://github.com/rsvr-apps/RSOverlay/releases/tag/v9.0.0","draft":true,"prerelease":false},
        {"tag_name":"v8.0.0","html_url":"https://evil.example/RSOverlay/releases/tag/v8.0.0","draft":false,"prerelease":false},
        {"tag_name":"v0.1.0","html_url":"https://github.com/rsvr-apps/RSOverlay/releases/tag/v0.1.0","draft":false,"prerelease":false}
    ]"#;

    #[test]
    fn picks_newest_stable_unless_testing() {
        assert_eq!(newest_from_json(LIST, "0.1.0", false).unwrap().tag, "v0.2.0");
        let beta = newest_from_json(LIST, "0.1.0", true).unwrap();
        assert_eq!(beta.tag, "v0.3.0-beta.1");
        assert!(beta.prerelease);
    }

    #[test]
    fn nothing_newer_drafts_and_foreign_links_ignored() {
        // v9 is a draft, v8 links off-site: neither is offered.
        assert_eq!(newest_from_json(LIST, "0.2.0", false), None);
        assert_eq!(newest_from_json("not json", "0.1.0", true), None);
    }
}

#[cfg(all(test, windows))]
mod live {
    /// Real request to api.github.com (run with --ignored).
    #[test]
    #[ignore]
    fn live_check_reaches_github() {
        let r = super::check(true).expect("GitHub reachable");
        println!("newest above {}: {r:?}", super::CURRENT);
    }

    /// Real release-asset download through GitHub's redirect (run with --ignored).
    #[test]
    #[ignore]
    fn live_download_follows_the_redirect() {
        let url = "https://github.com/rsvr-apps/RSOverlay/releases/download/v0.2.0-beta.1/RSOverlay-v0.2.0-beta.1-windows-x64.zip.sha256";
        let mut seen = Vec::new();
        let body = super::get_url(url, 4096, &mut |d, t| seen.push((d, t))).expect("downloaded");
        let text = String::from_utf8(body).unwrap();
        println!("{text}");
        assert!(super::parse_sha256(&text).is_some());
        assert!(!seen.is_empty());
    }
}


/// Sandbox tests for the whole updater: fake release server (transport),
/// throwaway exe in a temp folder, real hashing / swapping / waiting.
#[cfg(all(test, windows))]
mod sandbox {
    use super::*;
    use std::path::PathBuf;

    const BASE: &str = "https://github.com/rsvr-apps/RSOverlay/releases/download/v9.9.9/";

    fn release() -> Release {
        Release {
            tag: "v9.9.9".into(),
            url: format!("{RELEASES_URL}/tag/v9.9.9"),
            prerelease: true,
            notes: String::new(),
            exe_url: Some(format!("{BASE}RSOverlay-v9.9.9-windows-x64.exe")),
            sha_url: Some(format!("{BASE}RSOverlay-v9.9.9-windows-x64.exe.sha256")),
        }
    }

    /// A "new version": MZ header + filler, and its checksum file.
    fn new_exe() -> (Vec<u8>, String) {
        let mut exe = b"MZ".to_vec();
        exe.extend((0..200_000u32).map(|i| (i % 251) as u8));
        let hex: String = sha256(&exe).unwrap().iter().map(|b| format!("{b:02x}")).collect();
        (exe, format!("{hex} *RSOverlay-v9.9.9-windows-x64.exe\n"))
    }

    /// Fake release server: serves `exe` / `sha` in 64 KB chunks with
    /// progress, records what was asked for.
    fn server<'a>(exe: &'a [u8], sha: &'a str, asked: &'a mut Vec<String>) -> Box<Transport<'a>> {
        Box::new(move |url: &str, max: usize, progress: &mut dyn FnMut(u64, Option<u64>)| {
            asked.push(url.to_string());
            let body = if url.ends_with(".sha256") { sha.as_bytes() } else { exe };
            anyhow::ensure!(body.len() <= max, "too large");
            let total = Some(body.len() as u64);
            for end in (0..=body.len()).step_by(64 * 1024).chain([body.len()]) {
                progress(end as u64, total);
            }
            Ok(body.to_vec())
        })
    }

    fn temp_install() -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("rso-updater-{}-{}", std::process::id(), rand_suffix()));
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("rsoverlay.exe");
        std::fs::write(&exe, b"MZ old version").unwrap();
        (dir, exe)
    }

    fn rand_suffix() -> u128 {
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
    }

    #[test]
    fn full_update_flow_download_verify_swap_cleanup() {
        let (exe_bytes, sha) = new_exe();
        let mut asked = Vec::new();
        let mut seen = Vec::new();
        let bytes = {
            let mut get = server(&exe_bytes, &sha, &mut asked);
            download_via(&release(), &mut *get, &mut |d, t| seen.push((d, t))).expect("verified download")
        };
        assert_eq!(bytes, exe_bytes);
        assert_eq!(asked.len(), 2, "checksum + exe");
        assert!(asked[0].ends_with(".sha256"), "checksum fetched first");
        // Progress ran from 0 to the full size, with the total known.
        assert_eq!(seen.first(), Some(&(0, Some(exe_bytes.len() as u64))));
        assert_eq!(seen.last(), Some(&(exe_bytes.len() as u64, Some(exe_bytes.len() as u64))));

        let (dir, exe) = temp_install();
        install_at(&exe, &bytes).expect("installed");
        assert_eq!(std::fs::read(&exe).unwrap(), exe_bytes, "new version in place");
        assert_eq!(std::fs::read(exe.with_extension("old.exe")).unwrap(), b"MZ old version", "old kept until restart");
        assert!(!exe.with_extension("new.exe").exists());
        // Next start tidies up.
        cleanup_at(&exe);
        assert!(!exe.with_extension("old.exe").exists());
        assert!(exe.exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn tampered_or_wrong_downloads_are_rejected() {
        let (exe_bytes, sha) = new_exe();
        // One byte changed in transit.
        let mut bad = exe_bytes.clone();
        bad[1000] ^= 1;
        let mut asked = Vec::new();
        let mut get = server(&bad, &sha, &mut asked);
        let e = download_via(&release(), &mut *get, &mut |_, _| {}).unwrap_err();
        assert!(e.to_string().contains("checksum"), "{e}");

        // Matching checksum, but not a Windows program.
        let junk = b"not an exe".to_vec();
        let hex: String = sha256(&junk).unwrap().iter().map(|b| format!("{b:02x}")).collect();
        let mut asked = Vec::new();
        let mut get = server(&junk, &hex, &mut asked);
        assert!(download_via(&release(), &mut *get, &mut |_, _| {}).is_err());

        // Unreadable checksum file.
        let mut asked = Vec::new();
        let mut get = server(&exe_bytes, "garbage", &mut asked);
        assert!(download_via(&release(), &mut *get, &mut |_, _| {}).is_err());
    }

    #[test]
    fn off_site_urls_never_reach_the_transport() {
        let mut r = release();
        r.exe_url = Some("https://evil.example/RSOverlay.exe".into());
        let called = std::cell::Cell::new(false);
        let mut get = |_: &str, _: usize, _: &mut dyn FnMut(u64, Option<u64>)| -> anyhow::Result<Vec<u8>> {
            called.set(true);
            Ok(Vec::new())
        };
        assert!(download_via(&r, &mut get, &mut |_, _| {}).is_err());
        // No assets at all: nothing to download.
        let mut r = release();
        r.exe_url = None;
        assert!(download_via(&r, &mut get, &mut |_, _| {}).is_err());
        assert!(!called.get(), "the transport was never asked");
    }

    #[test]
    fn failed_swap_leaves_the_original_untouched() {
        use std::os::windows::fs::OpenOptionsExt;
        let (dir, exe) = temp_install();
        // Hold the exe open without FILE_SHARE_DELETE: renaming it fails,
        // like an exe locked by antivirus or another process.
        let lock = std::fs::OpenOptions::new().read(true).share_mode(0).open(&exe).unwrap();
        let e = install_at(&exe, b"MZ new").unwrap_err();
        drop(lock);
        assert!(e.to_string().contains("can't replace"), "{e}");
        assert_eq!(std::fs::read(&exe).unwrap(), b"MZ old version", "original intact");
        assert!(!exe.with_extension("new.exe").exists(), "temp file removed");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn restart_args_carry_ours_and_replace_the_wait_pid() {
        let args = ["--vr", "--after-update", "111", "--no-osc"].map(String::from);
        assert_eq!(restart_args(args, 222), ["--vr", "--no-osc", "--after-update", "222"].map(String::from));
    }

    #[test]
    fn restarted_copy_waits_for_the_old_one_to_exit() {
        // A real process that lives ~1 s. Full path: cargo test's PATH can
        // grow past what cmd can search (native link dirs of every crate).
        let ping = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into())).join("System32").join("PING.EXE");
        let mut child = std::process::Command::new(ping).args(["-n", "2", "127.0.0.1"]).stdout(std::process::Stdio::null()).spawn().unwrap();
        let t = std::time::Instant::now();
        wait_for_previous(child.id());
        let waited = t.elapsed();
        let _ = child.wait();
        assert!(waited >= std::time::Duration::from_millis(500), "returned before the process exited: {waited:?}");
        assert!(waited < std::time::Duration::from_secs(10));
        // A pid that's gone: no wait at all.
        let t = std::time::Instant::now();
        wait_for_previous(u32::MAX - 7);
        assert!(t.elapsed() < std::time::Duration::from_millis(200));
    }
}
