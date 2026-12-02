//! The built-in DJ layout: which open windows are the DJ software.
//!
//! rekordbox and Serato DJ show up as ordinary top-level windows. A
//! window belongs to one of them by its program when that is known
//! (`rekordbox.exe`, `Serato DJ Pro.exe`, `Serato DJ Lite.exe`), and only
//! by its title (starts with "rekordbox" / "Serato DJ") when the program
//! couldn't be read: a browser tab titled "rekordbox tutorial" is not
//! the app. Matching ignores case.

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum DjApp {
    Rekordbox,
    Serato,
}

impl DjApp {
    pub fn label(self) -> &'static str {
        match self {
            Self::Rekordbox => "rekordbox",
            Self::Serato => "Serato DJ",
        }
    }
}

/// What the Layouts page says when nothing matched.
pub const START_FIRST: &str = "Start rekordbox or Serato first";

/// Smallest window that counts as a second panel (a settings dialog or
/// tooltip-sized window is not the browser): pixels.
pub const MIN_SIDE_AREA: u64 = 400 * 260;

/// Which DJ app a window is, from its program (`"rekordbox.exe"`) and
/// title. The program wins when present.
pub fn classify(exe: Option<&str>, title: &str) -> Option<DjApp> {
    let exe = exe.map(str::trim).filter(|e| !e.is_empty());
    match exe {
        Some(e) => {
            let e = e.to_lowercase();
            let name = e.strip_suffix(".exe").unwrap_or(&e);
            if name == "rekordbox" {
                Some(DjApp::Rekordbox)
            } else if name.starts_with("serato dj") {
                Some(DjApp::Serato)
            } else {
                None
            }
        }
        None => {
            let t = title.trim_start().to_lowercase();
            if t.starts_with("rekordbox") {
                Some(DjApp::Rekordbox)
            } else if t.starts_with("serato dj") {
                Some(DjApp::Serato)
            } else {
                None
            }
        }
    }
}

/// An open window, as far as matching needs it.
#[derive(Copy, Clone, Debug)]
pub struct Candidate<'a> {
    /// Caller's handle for the window (an index into its own list).
    pub id: usize,
    pub exe: Option<&'a str>,
    pub title: &'a str,
    /// Window size in pixels (width x height).
    pub area: u64,
}

/// The windows the DJ layout places.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct DjPick {
    pub app: DjApp,
    /// The big window: decks, waveforms, mixer.
    pub main: usize,
    /// A second window of the same app (rekordbox's undocked browser).
    pub side: Option<usize>,
}

/// The running DJ app's main window and, if it has one, its second
/// window. With both apps open, the one with the bigger window wins.
pub fn pick(cands: &[Candidate<'_>]) -> Option<DjPick> {
    let mut mine: Vec<(DjApp, &Candidate<'_>)> = cands.iter().filter_map(|c| classify(c.exe, c.title).map(|a| (a, c))).collect();
    // Biggest first; equal sizes keep the caller's order.
    mine.sort_by(|a, b| b.1.area.cmp(&a.1.area).then(a.1.id.cmp(&b.1.id)));
    let (app, main) = *mine.first()?;
    let side = mine.iter().skip(1).find(|(a, c)| *a == app && c.area >= MIN_SIDE_AREA).map(|(_, c)| c.id);
    Some(DjPick { app, main: main.id, side })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c<'a>(id: usize, exe: Option<&'a str>, title: &'a str, area: u64) -> Candidate<'a> {
        Candidate { id, exe, title, area }
    }

    #[test]
    fn programs_match_ignoring_case() {
        assert_eq!(classify(Some("rekordbox.exe"), "anything"), Some(DjApp::Rekordbox));
        assert_eq!(classify(Some("Rekordbox.EXE"), ""), Some(DjApp::Rekordbox));
        assert_eq!(classify(Some("Serato DJ Pro.exe"), "Serato DJ Pro"), Some(DjApp::Serato));
        assert_eq!(classify(Some("serato dj lite.exe"), ""), Some(DjApp::Serato));
        assert_eq!(classify(Some("SERATO DJ PRO.EXE"), ""), Some(DjApp::Serato));
    }

    #[test]
    fn helper_processes_and_other_apps_do_not_match() {
        assert_eq!(classify(Some("rekordboxAgent.exe"), "rekordbox agent"), None);
        assert_eq!(classify(Some("Serato Studio.exe"), "Serato Studio"), None);
        // A browser tab about rekordbox is not rekordbox.
        assert_eq!(classify(Some("chrome.exe"), "rekordbox tutorial - Google Chrome"), None);
    }

    #[test]
    fn titles_are_the_fallback_when_the_program_is_unknown() {
        assert_eq!(classify(None, "rekordbox 7.0.5"), Some(DjApp::Rekordbox));
        assert_eq!(classify(None, "REKORDBOX"), Some(DjApp::Rekordbox));
        assert_eq!(classify(Some(" "), "Serato DJ Pro - Library"), Some(DjApp::Serato));
        assert_eq!(classify(None, "Notes about rekordbox"), None);
        assert_eq!(classify(None, "Discord"), None);
    }

    #[test]
    fn picks_the_biggest_window_and_a_second_one() {
        let w = [
            c(0, Some("chrome.exe"), "Browser", 3_000_000),
            c(1, Some("rekordbox.exe"), "rekordbox", 2_000_000),
            c(2, Some("rekordbox.exe"), "rekordbox - browser", 900_000),
            c(3, Some("rekordbox.exe"), "tooltip", 5_000),
        ];
        assert_eq!(pick(&w), Some(DjPick { app: DjApp::Rekordbox, main: 1, side: Some(2) }));
    }

    #[test]
    fn a_single_window_has_no_side_and_tiny_ones_do_not_count() {
        let one = [c(4, Some("Serato DJ Pro.exe"), "Serato DJ Pro", 2_000_000)];
        assert_eq!(pick(&one), Some(DjPick { app: DjApp::Serato, main: 4, side: None }));
        let tiny = [c(0, Some("rekordbox.exe"), "rekordbox", 2_000_000), c(1, Some("rekordbox.exe"), "dialog", 10_000)];
        assert_eq!(pick(&tiny).and_then(|p| p.side), None);
    }

    #[test]
    fn nothing_running_picks_nothing_and_the_bigger_app_wins() {
        assert_eq!(pick(&[c(0, Some("chrome.exe"), "x", 1_000_000)]), None);
        assert_eq!(pick(&[]), None);
        let both = [c(0, Some("rekordbox.exe"), "rekordbox", 1_000_000), c(1, Some("Serato DJ Pro.exe"), "Serato DJ Pro", 2_000_000)];
        let p = pick(&both).unwrap();
        assert_eq!((p.app, p.main, p.side), (DjApp::Serato, 1, None));
    }
}
