//! The operating system's light / dark preference, for the "System"
//! colour theme.

/// `Some(true)`: the system uses a light theme; `Some(false)`: dark;
/// `None`: can't tell (then RSOverlay stays dark).
#[cfg(windows)]
pub fn prefers_light() -> Option<bool> {
    use windows::core::HSTRING;
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
    let mut value: u32 = 0;
    let mut len = std::mem::size_of::<u32>() as u32;
    // SAFETY: a u32 out-value and its byte length; read-only query.
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            &HSTRING::from(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
            &HSTRING::from("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some((&mut value as *mut u32).cast()),
            Some(&mut len),
        )
    };
    r.is_ok().then_some(value != 0)
}

/// GNOME's (and many others') colour-scheme setting, else the GTK theme's
/// name ("Adwaita-dark").
#[cfg(not(windows))]
pub fn prefers_light() -> Option<bool> {
    let get = |key: &str| {
        let out = std::process::Command::new("gsettings").args(["get", "org.gnome.desktop.interface", key]).output().ok()?;
        out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().trim_matches('\'').to_string())
    };
    match get("color-scheme").as_deref() {
        Some("prefer-dark") => Some(false),
        Some("prefer-light") => Some(true),
        _ => {
            let theme = std::env::var("GTK_THEME").ok().or_else(|| get("gtk-theme"))?;
            Some(!theme.to_lowercase().contains("dark"))
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    #[cfg(windows)]
    fn windows_reports_its_app_theme() {
        let v = super::prefers_light();
        eprintln!("system prefers light: {v:?}");
        assert!(v.is_some(), "AppsUseLightTheme is set on every Windows 10/11 install");
    }
}
