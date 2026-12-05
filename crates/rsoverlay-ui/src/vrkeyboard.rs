//! VR keyboard — behaves like a physical keyboard.
//!
//! - Keys are **scan codes** with real down/up: the OS applies the
//!   user's layout (dead keys, AltGr, IME) exactly as for hardware.
//! - Key caps are **labelled from the foreground window's layout**
//!   (`ToUnicodeEx`), refreshed as focus / modifiers change.
//! - **Both hands** type at once — each laser is its own finger; no
//!   single egui pointer.
//! - **Real holding**: one key-down on press, one key-up on release,
//!   nothing in between — a held key reads as *held* to games (raw input
//!   / GetAsyncKeyState), not as a burst of presses. Typing-style
//!   auto-repeat is an opt-in toggle on the bar.
//! - **Modifiers**: tap = sticky for the next key, double-tap = locked
//!   until tapped again.

use crate::laser::Hand;
use crate::theme;
use rsoverlay_input::physical::{self, LabelMods, ScanKey};
use std::collections::HashMap;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Mod {
    Shift,
    Ctrl,
    Alt,
    Win,
    AltGr,
}

#[derive(Copy, Clone, Debug, PartialEq)]
enum Kind {
    /// Printable: label comes from the live layout.
    Char,
    /// Fixed label (Esc, Tab, arrows…).
    Named(&'static str),
    Mod(Mod, &'static str),
    /// Ctrl + this scan code in one press (Cut / Copy / Paste). The key's
    /// own `k` is a private id, so it never lights up with X / C / V.
    Chord(u16, &'static str),
    /// Empty space between key blocks (never drawn, never hit).
    Gap,
}

#[derive(Copy, Clone, Debug)]
struct Key {
    k: ScanKey,
    w: f32,
    /// Rows tall (the numpad's + and Enter are 2).
    h: f32,
    kind: Kind,
}

const fn ch(scan: u16) -> Key {
    Key { k: ScanKey::new(scan), w: 1.0, h: 1.0, kind: Kind::Char }
}
const fn named(k: ScanKey, w: f32, l: &'static str) -> Key {
    Key { k, w, h: 1.0, kind: Kind::Named(l) }
}
const fn modk(k: ScanKey, w: f32, m: Mod, l: &'static str) -> Key {
    Key { k, w, h: 1.0, kind: Kind::Mod(m, l) }
}
const fn gap(w: f32) -> Key {
    Key { k: ScanKey::new(0), w, h: 1.0, kind: Kind::Gap }
}
const fn tall(k: ScanKey, l: &'static str) -> Key {
    Key { k, w: 1.0, h: 2.0, kind: Kind::Named(l) }
}
const fn chord(scan: u16, l: &'static str) -> Key {
    Key { k: ScanKey::new(0x100 | scan), w: 1.0, h: 1.0, kind: Kind::Chord(scan, l) }
}

const ISO_KEY: ScanKey = ScanKey::new(0x56);

/// 60 % ANSI-ish matrix, 15 units wide. The ISO extra key (0x56) is
/// spliced in next to left Shift when the active layout defines it.
/// The full-size keyboard, like a desktop one: an F-key row, the main
/// block, navigation keys over an arrow block, and a numpad (hideable).
/// Cut / Copy / Paste sit over the navigation keys.
fn full_rows(iso: bool, numpad: bool) -> Vec<Vec<Key>> {
    let n = |s: u16, l: &'static str| named(ScanKey::new(s), 1.0, l);
    let e = |s: u16, l: &'static str| named(ScanKey::ext(s), 1.0, l);
    let mut f = vec![n(0x01, "Esc"), gap(1.0)];
    let sc = [0x3B, 0x3C, 0x3D, 0x3E, 0x3F, 0x40, 0x41, 0x42, 0x43, 0x44, 0x57, 0x58];
    let fk = ["F1", "F2", "F3", "F4", "F5", "F6", "F7", "F8", "F9", "F10", "F11", "F12"];
    for (i, (s, l)) in sc.iter().zip(fk).enumerate() {
        if i == 4 || i == 8 {
            f.push(gap(0.5));
        }
        f.push(n(*s, l));
    }
    let [r0, r2, r3, r4, _] = rows(iso);
    // The main block's number row has ` where the compact one has Esc.
    let r1: Vec<Key> = std::iter::once(ch(0x29)).chain(r0.into_iter().skip(1)).collect();
    let bottom = vec![
        modk(ScanKey::new(0x1D), 1.25, Mod::Ctrl, "Ctrl"),
        modk(ScanKey::ext(0x5B), 1.25, Mod::Win, "Win"),
        modk(ScanKey::new(0x38), 1.25, Mod::Alt, "Alt"),
        named(ScanKey::new(0x39), 6.25, ""),
        modk(ScanKey::ext(0x38), 1.25, Mod::AltGr, "AltGr"),
        modk(ScanKey::ext(0x5C), 1.25, Mod::Win, "Win"),
        named(ScanKey::ext(0x5D), 1.25, "Menu"),
        modk(ScanKey::ext(0x1D), 1.25, Mod::Ctrl, "Ctrl"),
    ];
    let nav: [Vec<Key>; 6] = [
        vec![chord(0x2D, "Cut"), chord(0x2E, "Copy"), chord(0x2F, "Paste")],
        vec![e(0x52, "Ins"), e(0x47, "Home"), e(0x49, "PgUp")],
        vec![e(0x53, "Del"), e(0x4F, "End"), e(0x51, "PgDn")],
        vec![gap(3.0)],
        vec![gap(1.0), e(0x48, "↑"), gap(1.0)],
        vec![e(0x4B, "←"), e(0x50, "↓"), e(0x4D, "→")],
    ];
    let pad: [Vec<Key>; 6] = [
        vec![e(0x37, "PrtSc"), n(0x46, "ScrLk"), gap(2.0)],
        vec![e(0x45, "Num"), e(0x35, "/"), n(0x37, "*"), n(0x4A, "-")],
        vec![n(0x47, "7"), n(0x48, "8"), n(0x49, "9"), tall(ScanKey::new(0x4E), "+")],
        vec![n(0x4B, "4"), n(0x4C, "5"), n(0x4D, "6"), gap(1.0)],
        vec![n(0x4F, "1"), n(0x50, "2"), n(0x51, "3"), tall(ScanKey::ext(0x1C), "⏎")],
        vec![named(ScanKey::new(0x52), 2.0, "0"), n(0x53, "."), gap(1.0)],
    ];
    [f, r1, r2, r3, r4, bottom]
        .into_iter()
        .zip(nav)
        .zip(pad)
        .map(|((mut row, nav), pad)| {
            row.push(gap(0.5));
            row.extend(nav);
            if numpad {
                row.push(gap(0.5));
                row.extend(pad);
            }
            row
        })
        .collect()
}

/// Width of the full-size keyboard in key units.
fn full_units(numpad: bool) -> f32 {
    if numpad {
        23.0
    } else {
        18.5
    }
}

/// The keyboard panel's size for a layout, relative to the compact one
/// (width, height). Keys keep their size: the full-size keyboard's
/// panel is wider (and a row taller); minimal shrinks its card instead.
pub fn panel_scale(layout: KbLayout, numpad: bool) -> (f32, f32) {
    if layout != KbLayout::Full {
        return (1.0, 1.0);
    }
    // Compact panel: 1024 x 400 points, 15 units of (1024 - 32) / 15 points
    // across, five rows in 400 - 74 points (see `frame`).
    let unit = (1024.0 - 32.0) / 15.0;
    let row = (400.0 - 74.0) / 5.0;
    ((full_units(numpad) * unit + 32.0) / 1024.0, (400.0 + row) / 400.0)
}

/// Keyboard size (bar toggle cycles Compact → Full → Minimal).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Default)]
pub enum KbLayout {
    #[default]
    Compact,
    /// Full size: F-keys, navigation and arrow blocks, numpad.
    Full,
    /// 12 units wide: numbers, letters, Shift, space, Enter, ⌫, ← →.
    Minimal,
}

impl KbLayout {
    pub fn next(self) -> Self {
        match self {
            Self::Compact => Self::Full,
            Self::Full => Self::Minimal,
            Self::Minimal => Self::Compact,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Compact => "Compact",
            Self::Full => "Full",
            Self::Minimal => "Minimal",
        }
    }
    /// Width in key units.
    pub fn units(self) -> f32 {
        if self == Self::Minimal {
            MINIMAL_UNITS
        } else {
            15.0
        }
    }
    /// From the saved toggles (`kb_full`, `kb_minimal`).
    pub fn from_flags(full: bool, minimal: bool) -> Self {
        if minimal {
            Self::Minimal
        } else if full {
            Self::Full
        } else {
            Self::Compact
        }
    }
}

impl From<rsoverlay_core::kbfav::KbSize> for KbLayout {
    fn from(s: rsoverlay_core::kbfav::KbSize) -> Self {
        use rsoverlay_core::kbfav::KbSize;
        match s {
            KbSize::Compact => Self::Compact,
            KbSize::Full => Self::Full,
            KbSize::Minimal => Self::Minimal,
        }
    }
}

impl From<KbLayout> for rsoverlay_core::kbfav::KbSize {
    fn from(l: KbLayout) -> Self {
        match l {
            KbLayout::Compact => Self::Compact,
            KbLayout::Full => Self::Full,
            KbLayout::Minimal => Self::Minimal,
        }
    }
}

const MINIMAL_UNITS: f32 = 12.0;

/// One favourite as the keyboard's list shows it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FavRow {
    pub name: String,
    /// "Compact · 75 cm · 100%".
    pub summary: String,
}

/// What a tap in the favourites list asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FavAction {
    /// Save the keyboard as it is now.
    Save,
    Apply(usize),
    Delete(usize),
}

/// The favourites list, laid out in the keys' area: a row per favourite
/// (apply, delete) then the save row. Pure geometry.
#[derive(Clone, Debug)]
struct FavLayout {
    rows: Vec<(egui::Rect, egui::Rect)>,
    save: egui::Rect,
}

fn fav_layout(area: egui::Rect, n: usize, max: usize) -> FavLayout {
    // Room for the full list plus the save row, so nothing moves as it fills.
    let row_h = (area.height() / (max + 1) as f32).min(48.0);
    let gap = 6.0;
    let w = area.width().min(900.0);
    let left = area.center().x - w / 2.0;
    let row = |i: usize| egui::Rect::from_min_size(egui::pos2(left, area.top() + i as f32 * row_h), egui::vec2(w, row_h - gap));
    FavLayout {
        rows: (0..n)
            .map(|i| {
                let r = row(i);
                (egui::Rect::from_min_max(r.min, egui::pos2(r.right() - r.height() - gap, r.max.y)), egui::Rect::from_min_max(egui::pos2(r.right() - r.height(), r.min.y), r.max))
            })
            .collect(),
        save: row(n),
    }
}

fn rows_for(iso: bool, layout: KbLayout, numpad: bool) -> Vec<Vec<Key>> {
    match layout {
        KbLayout::Minimal => minimal_rows().into_iter().collect(),
        KbLayout::Full => full_rows(iso, numpad),
        KbLayout::Compact => rows(iso).into_iter().collect(),
    }
}

/// The minimal keyboard: the compact one without Esc / Tab / Caps / Win,
/// the backslash and = keys, and ↑ ↓. Labels still come from the live
/// layout, so ü ö ä (DE) or é è (FR) stay on their keys.
fn minimal_rows() -> [Vec<Key>; 5] {
    [
        (0x02..=0x0C).map(ch).chain(std::iter::once(named(ScanKey::new(0x0E), 1.0, "⌫"))).collect(),
        (0x10..=0x1B).map(ch).collect(),
        (0x1E..=0x28).map(ch).chain(std::iter::once(named(ScanKey::new(0x1C), 1.0, "⏎"))).collect(),
        std::iter::once(modk(ScanKey::new(0x2A), 2.0, Mod::Shift, "Shift")).chain((0x2C..=0x35).map(ch)).collect(),
        vec![
            modk(ScanKey::new(0x1D), 1.5, Mod::Ctrl, "Ctrl"),
            modk(ScanKey::new(0x38), 1.25, Mod::Alt, "Alt"),
            named(ScanKey::new(0x39), 6.0, ""),
            modk(ScanKey::ext(0x38), 1.25, Mod::AltGr, "AltGr"),
            named(ScanKey::ext(0x4B), 1.0, "←"),
            named(ScanKey::ext(0x4D), 1.0, "→"),
        ],
    ]
}

fn rows(iso: bool) -> [Vec<Key>; 5] {
    let mut r3 = vec![modk(ScanKey::new(0x2A), if iso { 1.25 } else { 2.25 }, Mod::Shift, "Shift")];
    if iso {
        r3.push(ch(ISO_KEY.scan));
    }
    r3.extend((0x2C..=0x35).map(ch));
    r3.push(modk(ScanKey::new(0x36), 2.75, Mod::Shift, "Shift"));
    [
        std::iter::once(named(ScanKey::new(0x01), 1.0, "Esc"))
            .chain((0x02..=0x0D).map(ch))
            .chain(std::iter::once(named(ScanKey::new(0x0E), 2.0, "⌫")))
            .collect(),
        std::iter::once(named(ScanKey::new(0x0F), 1.5, "Tab"))
            .chain((0x10..=0x1B).map(ch))
            .chain(std::iter::once(Key { w: 1.5, ..ch(0x2B) }))
            .collect(),
        std::iter::once(named(ScanKey::new(0x3A), 1.75, "Caps"))
            .chain((0x1E..=0x28).map(ch))
            .chain(std::iter::once(named(ScanKey::new(0x1C), 2.25, "⏎")))
            .collect(),
        r3,
        vec![
            modk(ScanKey::new(0x1D), 1.5, Mod::Ctrl, "Ctrl"),
            modk(ScanKey::ext(0x5B), 1.25, Mod::Win, "Win"),
            modk(ScanKey::new(0x38), 1.25, Mod::Alt, "Alt"),
            named(ScanKey::new(0x39), 5.75, ""),
            modk(ScanKey::ext(0x38), 1.25, Mod::AltGr, "AltGr"),
            named(ScanKey::ext(0x4B), 1.0, "←"),
            named(ScanKey::ext(0x50), 1.0, "↓"),
            named(ScanKey::ext(0x48), 1.0, "↑"),
            named(ScanKey::ext(0x4D), 1.0, "→"),
        ],
    ]
}

pub const TOP_BAR: f32 = 44.0;
const BACKSPACE: ScanKey = ScanKey::new(0x0E);
const REPEAT_DELAY: f64 = 0.45;

/// Holding backspace, like an iPhone: a pause, then letters one by one,
/// then whole words, speeding up. One step per delete; step 0 is the
/// press itself. Pure: how many deletes `held` seconds of holding has
/// earned in total.
pub(crate) fn backspace_steps(held: f64) -> u32 {
    const DELAY: f64 = 0.5;
    const CHAR_EVERY: f64 = 0.1;
    const CHARS: u32 = 12;
    const WORDS_AT: f64 = DELAY + CHAR_EVERY * CHARS as f64;
    const WORD_EVERY: f64 = 0.22;
    const FAST_AT: f64 = WORDS_AT + 2.0;
    const FAST_EVERY: f64 = 0.12;
    if held < DELAY {
        return 1;
    }
    if held < WORDS_AT {
        return 1 + (((held - DELAY) / CHAR_EVERY) as u32 + 1).min(CHARS);
    }
    let slow = 1 + CHARS;
    if held < FAST_AT {
        return slow + ((held - WORDS_AT) / WORD_EVERY) as u32 + 1;
    }
    let slow_words = ((FAST_AT - WORDS_AT) / WORD_EVERY) as u32 + 1;
    slow + slow_words + ((held - FAST_AT) / FAST_EVERY) as u32
}

/// Whether delete step `i` (see [`backspace_steps`]) removes a whole
/// word rather than one character.
pub(crate) fn backspace_is_word(i: u32) -> bool {
    i > 12
}

/// Remove the last word (and the spaces after it) from `buf`.
fn pop_word(buf: &mut String) {
    while buf.ends_with(char::is_whitespace) {
        buf.pop();
    }
    while buf.chars().last().is_some_and(|c| !c.is_whitespace()) {
        buf.pop();
    }
}
const REPEAT_EVERY: f64 = 0.035;
const DOUBLE_TAP: f64 = 0.40;
const PRESS: f32 = 0.75;
const RELEASE: f32 = 0.35;

#[derive(Copy, Clone, Debug, Default)]
struct ModState {
    /// Latched (sticky) or held.
    down: bool,
    /// The OS has seen a key-down for it (internal typing never does).
    os: bool,
    locked: bool,
    last_tap: f64,
}

/// Voice typing as the keyboard shows it (the app runs the recording
/// and the transcription and sets this every frame).
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Dictation {
    #[default]
    Idle,
    /// Listening: mic level 0..1 and seconds so far.
    Recording { level: f32, secs: f32 },
    /// Downloading the model / transcribing: a status line.
    Working(String),
    /// Last attempt failed: why (shown until the next press).
    Failed(String),
}

/// A program's name as the keyboard bar shows it: "Discord.exe" →
/// "Discord", "msedge.exe" → "Edge".
pub fn target_name(exe: &str) -> String {
    let stem = exe.strip_suffix(".exe").or_else(|| exe.strip_suffix(".EXE")).unwrap_or(exe);
    let known = [
        ("msedge", "Edge"), ("chrome", "Chrome"), ("firefox", "Firefox"), ("explorer", "Explorer"),
        ("windowsterminal", "Terminal"), ("rsoverlay", "RSOverlay"), ("vrchat", "VRChat"), ("vrmonitor", "SteamVR"),
    ];
    if let Some((_, n)) = known.iter().find(|(k, _)| stem.eq_ignore_ascii_case(k)) {
        return n.to_string();
    }
    // Long exe names are cut so the bar keeps room for suggestions.
    let mut c = stem.chars().take(18);
    c.next().map_or_else(String::new, |f| f.to_uppercase().chain(c).collect())
}

#[derive(Default)]
pub struct VrKeyboard {
    mods: HashMap<ScanKey, (Mod, ModState)>,
    /// Per hand: char/named key currently held, (key, down-at, last repeat).
    held: [Option<(ScanKey, f64, f64)>; 2],
    /// Per hand: backspace held since, and deletes done so far (iPhone
    /// style repeat, every mode).
    bs_hold: [Option<(f64, u32)>; 2],
    /// Per hand: when it last pressed a key; and the hand that pressed
    /// last. Only typing hands light keys up (see [`hand_highlights`]).
    pressed_at: [Option<f64>; 2],
    last_hand: Option<usize>,
    latched: [bool; 2],
    labels: HashMap<ScanKey, String>,
    label_key: Option<(isize, LabelMods)>,
    label_at: f64,
    iso: bool,
    /// Pinned: can't be grabbed/moved.
    pub locked_pos: bool,
    /// Opt-in typematic repeat for typing. Off = real hold (games).
    pub auto_repeat: bool,
    /// Compact / Full / Minimal.
    pub layout: KbLayout,
    /// Full layout without its numpad (a narrower panel).
    pub hide_numpad: bool,
    /// Per hand: a modifier the trigger is still holding, and whether the
    /// other hand typed while it was held (then letting go releases it:
    /// hold Alt with one hand, tap Tab with the other).
    mod_hold: [Option<(ScanKey, bool)>; 2],
    /// Word suggestions on (Settings › Keyboard; set by the app).
    pub suggestions: bool,
    /// The word being typed, as far as the keyboard knows (its own keys
    /// since the last space / Enter / click elsewhere).
    word: String,
    /// Completions shown for `word`.
    shown: Vec<String>,
    shown_for: String,
    /// Words finished this session, by lowercase: they rank higher.
    /// Memory only.
    used: std::collections::HashMap<String, u16>,
    /// Swipe typing on (Settings › Keyboard; set by the app).
    pub swipe_typing: bool,
    /// Per hand: a press on a letter that may turn into a swipe.
    swipe: [Option<Swipe>; 2],
    /// The word the last swipe typed and its other readings: the bar
    /// shows those, and tapping one swaps it in.
    swiped: Option<Swiped>,
    /// Preview harness: draw a swipe of this word (see
    /// [`VrKeyboard::set_swipe_for_preview`]).
    preview_swipe: Option<String>,
    /// Tests: letter key centres last frame (panel pixels).
    #[cfg(test)]
    last_letters: HashMap<char, egui::Pos2>,
    /// Labels under the *opposite* Shift state — drawn small in the
    /// key's corner as the secondary legend.
    alt_labels: HashMap<ScanKey, String>,
    /// VRChat mode: keys build a message here; Enter sends it to the
    /// chatbox (OSC) instead of typing into the desktop.
    pub vrchat: bool,
    vrc_buf: String,
    /// Several layouts installed: show the language pill.
    multi_layout: bool,
    /// Current layout's language ("en-US").
    lang: String,
    /// The program keys go to ("Discord"), set by the app; the bar
    /// always names it so typing never lands in a window you can't see.
    pub target: Option<String>,
    /// Focused window is elevated and we aren't (cached, 0.5 s).
    blocked: bool,
    blocked_at: f64,
    /// Voice typing state (set by the app).
    pub dictation: Dictation,
    /// The star was tapped: the favourites list replaces the keys.
    pub fav_open: bool,
    /// Saved favourites (set by the app when they change).
    pub favs: Vec<FavRow>,
    /// The favourite last applied (marked in the list).
    pub fav_current: Option<usize>,
}

/// Corner radius of keys and bar buttons: blocky, like an office keyboard.
const KEY_RADIUS: f32 = 5.0;

/// A numpad digit's other job (Num Lock off), printed under it.
fn numpad_sub(k: ScanKey) -> Option<&'static str> {
    if k.ext {
        return None;
    }
    Some(match k.scan {
        0x47 => "home",
        0x48 => "↑",
        0x49 => "pg up",
        0x4B => "←",
        0x4D => "→",
        0x4F => "end",
        0x50 => "↓",
        0x51 => "pg dn",
        0x52 => "insert",
        0x53 => "delete",
        _ => return None,
    })
}

/// A bar button: key-coloured with a hairline; switched on, an accent
/// outline (its label turns accent too).
fn bar_button(p: &egui::Painter, r: egui::Rect, hover: bool, on: bool, accent: egui::Color32) {
    p.rect_filled(r, KEY_RADIUS, theme::palette().key);
    if hover {
        p.rect_filled(r, KEY_RADIUS, theme::veil(0x0C));
    }
    p.rect_stroke(r, KEY_RADIUS, egui::Stroke::new(1.0_f32, if on { accent } else { theme::stroke_card() }));
}

/// A letter press that may become a swipe./// A letter press that may become a swipe.
struct Swipe {
    /// The key it started on (leaving it makes this a swipe).
    start: egui::Rect,
    /// The letter as typed (case and all) and as matched (lowercase).
    typed: String,
    first: char,
    /// Laser points so far (panel pixels).
    path: Vec<egui::Pos2>,
    active: bool,
}

/// What the last swipe typed.
struct Swiped {
    /// As typed (without the space after it).
    word: String,
    /// Other readings, best first.
    alts: Vec<String>,
}

/// Is a punctuation mark that sits right after a word (a swipe's
/// automatic space goes before it).
fn hugs_word(t: &str) -> bool {
    matches!(t, "." | "," | "?" | "!" | ";" | ":" | "'")
}

#[derive(Debug, Default)]
pub struct KbFrame {
    /// A favourites list tap (the app saves / applies / deletes).
    pub fav: Option<FavAction>,
    pub haptic: Vec<Hand>,
    pub close: bool,
    /// Typing into an RSOverlay text field: events for that panel.
    pub text: Vec<egui::Event>,
    /// VRChat mode: message to send to the chatbox (Enter pressed).
    pub chat: Option<String>,
    /// Key presses this frame, as typing-sound kinds.
    pub sounds: Vec<rsoverlay_audio::typing::KeySound>,
    /// Diagnostics: per hand on the keyboard, (hand, key under it, point).
    pub hovered: Vec<(Hand, String, egui::Pos2)>,
    /// Mic button pressed: start / stop voice typing.
    pub mic: bool,
}

/// What the suggestion strip shows (pure geometry, for drawing and hits).
fn chip_layout(painter: &egui::Painter, area: egui::Rect, words: &[String]) -> Vec<egui::Rect> {
    let font = egui::FontId::proportional(theme::SIZE_BODY);
    let (gap, pad) = (8.0, 14.0);
    let mut x = area.left();
    let mut out = Vec::new();
    for w in words {
        let tw = painter.layout_no_wrap(w.clone(), font.clone(), theme::fg_primary()).size().x;
        let r = egui::Rect::from_min_max(egui::pos2(x, area.center().y - 16.0), egui::pos2(x + tw + pad * 2.0, area.center().y + 16.0));
        if r.right() > area.right() {
            break;
        }
        x = r.right() + gap;
        out.push(r);
    }
    out
}

/// Which typing click a key makes.
fn key_sound(kind: Kind, scan: u16) -> rsoverlay_audio::typing::KeySound {
    use rsoverlay_audio::typing::KeySound as S;
    match (kind, scan) {
        (Kind::Mod(..), _) => S::Modifier,
        (_, 0x39) => S::Space,
        (_, 0x1C) => S::Enter,
        (_, 0x0E) => S::Backspace,
        _ => S::Key,
    }
}

/// Seconds a hand keeps lighting keys after its last press while the
/// other hand is the one typing.
const OTHER_HAND_S: f64 = 3.0;

/// Does hand `s` light up the key under its laser? Before anything is
/// typed, every hand does; after that the hand that typed last always
/// does, and the other only within [`OTHER_HAND_S`] of its own last
/// press (two-handed typing keeps both lit; a resting hand goes dark).
/// Pure.
pub(crate) fn hand_highlights(s: usize, last_hand: Option<usize>, pressed_at: Option<f64>, now: f64) -> bool {
    match last_hand {
        None => true,
        Some(l) => l == s || pressed_at.is_some_and(|t| now - t < OTHER_HAND_S),
    }
}

fn slot(h: Hand) -> usize {
    match h {
        Hand::Left => 0,
        Hand::Right => 1,
    }
}

impl VrKeyboard {
    /// Typing went somewhere else (a click into a window, dictation):
    /// the keyboard no longer knows the word under the cursor.
    pub fn reset_word(&mut self) {
        self.word.clear();
        self.swiped = None;
    }

    /// Preview harness: show a swipe of `w` (its trail and the bar).
    pub fn set_swipe_for_preview(&mut self, w: &str) {
        self.preview_swipe = Some(w.to_string());
    }

    /// Delete `n` characters before the cursor, wherever typing goes.
    fn delete_chars(&mut self, n: usize, internal: bool, out: &mut KbFrame) {
        for _ in 0..n {
            if self.vrchat {
                self.vrc_buf.pop();
            } else if internal {
                for pressed in [true, false] {
                    out.text.push(egui::Event::Key { key: egui::Key::Backspace, physical_key: None, pressed, repeat: false, modifiers: egui::Modifiers::NONE });
                }
            } else {
                let _ = physical::send_scan(BACKSPACE, true);
                let _ = physical::send_scan(BACKSPACE, false);
            }
        }
    }

    /// Letter key centres in key units (1.0 = a key's width / a row's
    /// height), from this frame's geometry and labels.
    fn letter_positions(&self, keys: &[(egui::Rect, Key)], unit: f32, row_h: f32) -> HashMap<char, crate::swipe::P> {
        let mut m = HashMap::new();
        for (r, k) in keys.iter().filter(|(_, k)| k.kind == Kind::Char) {
            let Some(l) = self.labels.get(&k.k) else { continue };
            let mut cs = l.chars().flat_map(char::to_lowercase);
            if let (Some(c), None) = (cs.next(), cs.next()) {
                if c.is_alphabetic() {
                    m.insert(c, (r.center().x / unit, r.center().y / row_h));
                }
            }
        }
        m
    }

    /// Readings of a swipe, best first, spelled like its first letter.
    fn read_swipe(&self, sw: &Swipe, letters: &HashMap<char, crate::swipe::P>, unit: f32, row_h: f32) -> Vec<String> {
        let Some(list) = crate::suggest::for_language(&self.lang) else { return Vec::new() };
        let path: Vec<crate::swipe::P> = sw.path.iter().map(|p| (p.x / unit, p.y / row_h)).collect();
        crate::swipe::decode(list, letters, &path, sw.first, crate::suggest::MAX, &self.used)
            .into_iter()
            .map(|w| crate::suggest::match_case(&sw.typed, &w))
            .collect()
    }

    /// A swipe ended: type its best reading (its first letter is already
    /// typed) and offer the others.
    fn finish_swipe(&mut self, sw: Swipe, readings: Vec<String>, internal: bool, out: &mut KbFrame) {
        let Some(best) = readings.first().cloned() else { return };
        self.word = sw.typed;
        self.accept(&best, internal, out);
        self.swiped = Some(Swiped { word: best, alts: readings.into_iter().skip(1).collect() });
    }

    /// Swap the last swiped word for `alt` (a tap on the bar).
    fn swap_swiped(&mut self, alt: &str, internal: bool, out: &mut KbFrame) {
        let Some(sw) = self.swiped.take() else { return };
        self.delete_chars(sw.word.chars().count() + 1, internal, out);
        self.word.clear();
        self.accept(alt, internal, out);
        let alts = std::iter::once(sw.word).chain(sw.alts.into_iter().filter(|w| w != alt)).collect();
        self.swiped = Some(Swiped { word: alt.to_string(), alts });
    }

    /// Preview harness: pretend `w` was typed on the keys.
    pub fn set_word_for_preview(&mut self, w: &str) {
        self.word = w.to_string();
    }

    /// Track the word being typed after a key press.
    fn track_word(&mut self, k: &Key) {
        let ctrl_alt = self.mod_active(Mod::Ctrl) || self.mod_active(Mod::Alt);
        match k.kind {
            Kind::Mod(..) => {}
            Kind::Char if !ctrl_alt => match self.labels.get(&k.k) {
                Some(t) if t.chars().all(crate::suggest::is_word_char) => self.word.push_str(t),
                _ => self.finish_word(),
            },
            _ if k.k == BACKSPACE => {
                self.word.pop();
            }
            _ => self.finish_word(),
        }
    }

    /// The word ended (space, Enter, punctuation): remember it if it's a
    /// real word, so it ranks higher next time.
    fn finish_word(&mut self) {
        let w = std::mem::take(&mut self.word);
        if let Some(list) = crate::suggest::for_language(&self.lang) {
            if w.chars().count() > 1 && list.contains(&w) {
                let n = self.used.entry(w.to_lowercase()).or_insert(0);
                *n = (*n + 15).min(120);
            }
        }
    }

    /// Completions for the current word (cached per word).
    fn completions(&mut self) -> &[String] {
        if let Some(sw) = self.swiped.as_ref().filter(|_| !self.fav_open) {
            self.shown.clone_from(&sw.alts);
            // Recompute once the swipe is done with.
            self.shown_for = "\0".into();
            return &self.shown;
        }
        let on = self.suggestions && !self.fav_open && !self.word.is_empty();
        if !on {
            self.shown.clear();
            self.shown_for.clear();
        } else if self.shown_for != self.word {
            self.shown = crate::suggest::for_language(&self.lang).map(|l| l.complete(&self.word, crate::suggest::MAX, &self.used)).unwrap_or_default();
            self.shown_for = self.word.clone();
        }
        &self.shown
    }

    /// Finish the current word as `word` (+ a space), wherever typing goes.
    fn accept(&mut self, word: &str, internal: bool, out: &mut KbFrame) {
        let rest = crate::suggest::rest_of(&self.word, word);
        // A sticky Shift would capitalise the rest.
        self.release_sticky();
        if self.vrchat {
            self.vrc_buf.push_str(&rest);
        } else if internal {
            out.text.push(egui::Event::Text(rest));
        } else {
            let _ = rsoverlay_input::type_text(&rest);
        }
        self.word = word.to_string();
        self.finish_word();
        self.label_at = f64::NEG_INFINITY;
    }

    /// Add dictated text to the VRChat message being composed (Enter
    /// still sends it, so it can be checked first).
    pub fn append_vrc(&mut self, text: &str) {
        let t = text.trim();
        self.word.clear();
        self.swiped = None;
        if t.is_empty() {
            return;
        }
        if !self.vrc_buf.is_empty() && !self.vrc_buf.ends_with(' ') {
            self.vrc_buf.push(' ');
        }
        self.vrc_buf.push_str(t);
    }

    fn mod_active(&self, m: Mod) -> bool {
        self.mods.values().any(|(mm, s)| *mm == m && (s.down || s.locked))
    }

    fn refresh_labels(&mut self, time: f64) {
        // Off layouts Windows loaded on its own (tester: "shows British
        // English" with only US + Czech set up).
        let hkl = physical::ensure_user_layout();
        let mods = LabelMods {
            shift: self.mod_active(Mod::Shift),
            altgr: self.mod_active(Mod::AltGr),
            caps: physical::caps_lock_on(),
        };
        if self.label_key == Some((hkl, mods)) && time - self.label_at < 0.5 {
            return;
        }
        self.label_key = Some((hkl, mods));
        self.label_at = time;
        self.multi_layout = physical::layout_count() > 1;
        self.lang = physical::layout_name(hkl);
        // ISO layouts give the extra key its own character (DE "<" vs "#",
        // UK "\\" vs "#"); ANSI layouts like US merely alias it to the
        // backslash key, so only show it when it differs.
        let iso_label = physical::key_label(ISO_KEY, LabelMods::default(), hkl);
        self.iso = iso_label.is_some() && iso_label != physical::key_label(ScanKey::new(0x2B), LabelMods::default(), hkl);
        self.labels.clear();
        self.alt_labels.clear();
        let alt = LabelMods { shift: !mods.shift, ..mods };
        for row in rows(self.iso).into_iter().chain(std::iter::once(vec![ch(0x29)])) {
            for k in row.into_iter().filter(|k| k.kind == Kind::Char) {
                if let Some(l) = physical::key_label(k.k, mods, hkl) {
                    self.labels.insert(k.k, l);
                }
                if let Some(l) = physical::key_label(k.k, alt, hkl) {
                    self.alt_labels.insert(k.k, l);
                }
            }
        }
    }

    /// Release every sticky (not locked) modifier — called when a normal
    /// key is released.
    fn release_sticky(&mut self) {
        let held: Vec<ScanKey> = self.mod_hold.iter().flatten().map(|h| h.0).collect();
        for (k, (_, s)) in self.mods.iter_mut() {
            if s.down && !s.locked && !held.contains(k) {
                if s.os {
                    let _ = physical::send_scan(*k, false);
                    s.os = false;
                }
                s.down = false;
            }
        }
    }

    fn press_mod(&mut self, k: ScanKey, m: Mod, time: f64, internal: bool) {
        let s = &mut self.mods.entry(k).or_insert((m, ModState::default())).1;
        let up = |s: &mut ModState| {
            if s.os {
                let _ = physical::send_scan(k, false);
                s.os = false;
            }
        };
        if s.locked {
            s.locked = false;
            s.down = false;
            up(s);
        } else if s.down && time - s.last_tap < DOUBLE_TAP {
            s.locked = true;
        } else if s.down {
            s.down = false;
            up(s);
        } else {
            s.down = true;
            s.last_tap = time;
            if !internal {
                let _ = physical::send_scan(k, true);
                s.os = true;
            }
        }
    }

    fn egui_mods(&self) -> egui::Modifiers {
        egui::Modifiers {
            shift: self.mod_active(Mod::Shift),
            ctrl: self.mod_active(Mod::Ctrl),
            command: self.mod_active(Mod::Ctrl),
            alt: self.mod_active(Mod::Alt),
            mac_cmd: false,
        }
    }

    /// The egui events a key produces when typing into RSOverlay itself.
    fn internal_events(&self, k: &Key) -> Vec<egui::Event> {
        let key = |key: egui::Key| {
            let m = self.egui_mods();
            vec![
                egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: m },
                egui::Event::Key { key, physical_key: None, pressed: false, repeat: false, modifiers: m },
            ]
        };
        match (k.kind, k.k.scan, k.k.ext) {
            (Kind::Char, ..) if !self.mod_active(Mod::Ctrl) => {
                self.labels.get(&k.k).map(|t| vec![egui::Event::Text(t.clone())]).unwrap_or_default()
            }
            (Kind::Char, ..) => {
                // Ctrl+letter shortcuts (copy/paste/select-all).
                let l = self.labels.get(&k.k).and_then(|t| egui::Key::from_name(&t.to_uppercase()));
                l.map(key).unwrap_or_default()
            }
            (_, 0x39, false) => vec![egui::Event::Text(" ".into())],
            (_, 0x0E, false) => key(egui::Key::Backspace),
            (_, 0x1C, false) => key(egui::Key::Enter),
            (_, 0x0F, false) => key(egui::Key::Tab),
            (_, 0x01, false) => key(egui::Key::Escape),
            (_, 0x4B, true) => key(egui::Key::ArrowLeft),
            (_, 0x4D, true) => key(egui::Key::ArrowRight),
            (_, 0x48, true) => key(egui::Key::ArrowUp),
            (_, 0x50, true) => key(egui::Key::ArrowDown),
            (_, 0x47, true) => key(egui::Key::Home),
            (_, 0x4F, true) => key(egui::Key::End),
            (_, 0x49, true) => key(egui::Key::PageUp),
            (_, 0x51, true) => key(egui::Key::PageDown),
            (_, 0x53, true) => key(egui::Key::Delete),
            (_, 0x52, true) => key(egui::Key::Insert),
            (_, 0x1C, true) => key(egui::Key::Enter),
            (Kind::Named(l), ..) if l.len() == 1 && "0123456789/*-+.".contains(l) => vec![egui::Event::Text(l.to_string())],
            _ => Vec::new(),
        }
    }

    /// Lay out, draw and drive the keyboard for one frame. `hands`:
    /// (hand, laser point on this panel, trigger pull).
    pub fn frame(
        &mut self,
        ctx: &egui::Context,
        hands: &[(Hand, Option<egui::Pos2>, f32)],
        time: f64,
        accent: egui::Color32,
        internal: bool,
    ) -> KbFrame {
        self.refresh_labels(time);
        if time - self.blocked_at > 0.5 {
            self.blocked_at = time;
            self.blocked = rsoverlay_input::elevation::foreground_input_blocked();
        }
        let mut out = KbFrame::default();
        // The space left after any panels (in VR: the whole texture; in
        // the desktop dev harness: below the dev bar).
        let screen = ctx.available_rect();
        let painter = ctx.layer_painter(egui::LayerId::background());

        // Card + top bar. Keys keep the compact size in every layout: the
        // minimal card is just narrower (the rest of the panel is
        // transparent and lets the laser through).
        let full_card = screen.shrink(4.0);
        let numpad = !self.hide_numpad;
        let span = if self.layout == KbLayout::Full { full_units(numpad) } else { 15.0 };
        let unit = (full_card.width() - 24.0) / span;
        let units = if self.layout == KbLayout::Full { span } else { self.layout.units() };
        let card = egui::Rect::from_center_size(full_card.center(), egui::vec2(unit * units + 24.0, full_card.height()));
        theme::surface(&painter, card.shrink(6.0), 12.0);
        let bar = egui::Rect::from_min_size(card.min + egui::vec2(16.0, 6.0), egui::vec2(card.width() - 32.0, TOP_BAR));
        // Bar buttons, right to left; the minimal bar drops Copy / Paste /
        // repeat. `Rect::NOTHING` = not shown (never hit).
        let minimal = self.layout == KbLayout::Minimal;
        let mut right = bar.right();
        let full = self.layout == KbLayout::Full;
        let mut place = |w: f32, shown: bool| {
            if !shown {
                return egui::Rect::NOTHING;
            }
            let r = egui::Rect::from_min_max(egui::pos2(right - w, bar.center().y - 16.0), egui::pos2(right, bar.center().y + 16.0));
            right -= w + 8.0;
            r
        };
        let close_r = place(36.0, true);
        let lock_r = place(36.0, true);
        let mic_r = place(44.0, true);
        let fav_r = place(44.0, true);
        let repeat_r = place(100.0, !minimal);
        let vrc_r = place(84.0, true);
        // Swipe typing on / off right here (owner: not deep in Settings).
        let swipe_r = place(72.0, !minimal);
        // Full has Cut / Copy / Paste keys, and a numpad switch here instead.
        let paste_r = place(62.0, !minimal && !full);
        let copy_r = place(62.0, !minimal && !full);
        let numpad_r = place(92.0, full);
        let size_r = place(84.0, true);
        let lang_r = place(72.0, self.multi_layout);
        // Bar text never runs under the buttons.
        let painter_bar = painter.with_clip_rect(egui::Rect::from_min_max(bar.min, egui::pos2(right, bar.max.y)));
        // Suggestions take the caption's place (VRChat mode: after the
        // message, which keeps the left part of the bar).
        let busy_caption = !matches!(self.dictation, Dictation::Idle) || self.blocked;
        let words: Vec<String> = if busy_caption { Vec::new() } else { self.completions().to_vec() };
        // Where keys go, always named at the bar's left (owner typed into
        // a window they couldn't see); suggestions follow it.
        let label_font = egui::FontId::proportional(theme::SIZE_CAPTION + 1.0);
        let target = if internal { Some("RSOverlay") } else { self.target.as_deref() };
        let target_r = target.filter(|_| !self.vrchat && !busy_caption).map(|t| {
            let t = t.to_uppercase();
            let s = if words.is_empty() { format!("TYPING INTO {t}") } else { format!("→ {t}") };
            let clip = egui::Rect::from_min_max(bar.min, egui::pos2(bar.left() + (right - bar.left()) * 0.7, bar.max.y));
            painter_bar.with_clip_rect(clip).text(bar.left_center(), egui::Align2::LEFT_CENTER, s, label_font.clone(), accent).intersect(clip)
        });
        let chip_left = if self.vrchat {
            bar.left() + (right - bar.left()) * 0.45
        } else {
            target_r.map_or(bar.left(), |r| r.right() + 14.0)
        };
        let strip = egui::Rect::from_min_max(egui::pos2(chip_left, bar.top()), egui::pos2(right - 8.0, bar.bottom()));
        let chips = chip_layout(&painter, strip, &words);
        let chips_on = !chips.is_empty();
        let caption = |t: &str, c: egui::Color32| {
            painter_bar.text(bar.left_center(), egui::Align2::LEFT_CENTER, t, egui::FontId::proportional(theme::SIZE_CAPTION + 1.0), c);
        };
        if let Dictation::Recording { secs, .. } = self.dictation {
            caption(&format!("LISTENING {secs:.0}s · press the mic again when you're done"), theme::DANGER);
        } else if let Dictation::Working(t) = &self.dictation {
            caption(&t.to_uppercase(), accent);
        } else if let Dictation::Failed(t) = &self.dictation {
            caption(&format!("Voice typing failed: {t}"), theme::DANGER);
        } else if (chips_on || target_r.is_some()) && !self.vrchat {
            // The target label (drawn above) and chips say it all.
        } else if self.vrchat {
            let shown = if self.vrc_buf.is_empty() { "VRChat message… (Enter sends)".to_string() } else { format!("{}|", self.vrc_buf) };
            painter_bar.text(bar.left_center(), egui::Align2::LEFT_CENTER, shown,
                egui::FontId::proportional(theme::SIZE_BODY), if self.vrc_buf.is_empty() { theme::fg_muted() } else { theme::fg_primary() });
        } else if internal && !chips_on {
            painter_bar.text(bar.left_center(), egui::Align2::LEFT_CENTER, "TYPING INTO RSOVERLAY",
                egui::FontId::proportional(theme::SIZE_CAPTION + 1.0), accent);
        } else if self.blocked {
            painter_bar.text(bar.left_center(), egui::Align2::LEFT_CENTER,
                "Focused window runs as administrator — Windows (UAC) blocks VR typing; use your PC keyboard",
                egui::FontId::proportional(theme::SIZE_CAPTION + 2.0), theme::DANGER);
        } else {
            painter_bar.text(bar.left_center(), egui::Align2::LEFT_CENTER, "KEYBOARD", label_font.clone(), theme::fg_muted());
        }

        let area = egui::Rect::from_min_max(egui::pos2(card.left() + 12.0, bar.bottom() + 4.0), card.max - egui::vec2(12.0, 12.0));
        let all_rows = rows_for(self.iso, self.layout, numpad);
        let row_h = area.height() / all_rows.len() as f32;
        let gap = (unit * 0.08).max(3.0);

        // Geometry this frame (no keys while the favourites list is up).
        let favs = fav_layout(area, self.favs.len(), rsoverlay_core::kbfav::MAX_FAVOURITES);
        let mut keys: Vec<(egui::Rect, Key)> = Vec::with_capacity(70);
        for (r, row) in all_rows.iter().enumerate().filter(|_| !self.fav_open) {
            let mut x = area.left();
            for k in row {
                if k.kind != Kind::Gap {
                    let rect = egui::Rect::from_min_size(egui::pos2(x, area.top() + r as f32 * row_h), egui::vec2(k.w * unit, k.h * row_h)).shrink(gap / 2.0);
                    keys.push((rect, *k));
                }
                x += k.w * unit;
            }
        }
        let key_at = |p: egui::Pos2| keys.iter().find(|(r, _)| r.contains(p)).copied();
        let swipe_on = self.swipe_typing && !self.fav_open && crate::suggest::for_language(&self.lang).is_some();
        #[cfg(test)]
        {
            self.last_letters = self.letter_positions(&keys, unit, row_h).into_iter().map(|(c, p)| (c, egui::pos2(p.0 * unit, p.1 * row_h))).collect();
        }
        if let Some(w) = self.preview_swipe.clone() {
            // A drawn swipe of `w`, through its letters with a hand's wobble
            // (every frame: the first one's geometry isn't the panel's).
            let letters = self.letter_positions(&keys, unit, row_h);
            let pts: Vec<crate::swipe::P> = w.chars().filter_map(|c| letters.get(&c).copied()).collect();
            let fine = crate::swipe::resample(&pts, 48);
            let path: Vec<egui::Pos2> = fine.iter().enumerate().map(|(i, p)| egui::pos2((p.0 + 0.12 * (i as f32 * 0.9).sin()) * unit, (p.1 + 0.12 * (i as f32 * 1.3).cos()) * row_h)).collect();
            if let Some(first) = w.chars().next() {
                let sw = Swipe { start: egui::Rect::NOTHING, typed: first.to_string(), first, path, active: true };
                let alts = self.read_swipe(&sw, &letters, unit, row_h);
                self.swiped = Some(Swiped { word: w.clone(), alts: alts.into_iter().filter(|a| *a != w).collect() });
                self.swipe[0] = Some(sw);
            }
        }

        // Input, per hand.
        for &(hand, pos, trigger) in hands {
            let s = slot(hand);
            let was = self.latched[s];
            let now = if was { trigger > RELEASE } else { trigger >= PRESS };
            self.latched[s] = now;
            if !now {
                self.bs_hold[s] = None;
            }
            if now && was {
                if let (Some(sw), Some(p)) = (self.swipe[s].as_mut(), pos) {
                    if sw.path.last().is_none_or(|l| l.distance(p) > unit * 0.04) {
                        sw.path.push(p);
                    }
                    let travelled: f32 = sw.path.windows(2).map(|w| w[0].distance(w[1])).sum();
                    if !sw.active && !sw.start.expand(unit * 0.1).contains(p) && travelled > unit * 0.6 {
                        sw.active = true;
                        // The first letter is typed; stop holding its key
                        // (no repeat, nothing held for games mid-swipe).
                        if let Some((k, _, _)) = self.held[s].take() {
                            let _ = physical::send_scan(k, false);
                        }
                        self.release_sticky();
                        self.label_at = f64::NEG_INFINITY;
                        out.haptic.push(hand);
                    }
                }
            }
            if now && !was {
                let Some(p) = pos else { continue };
                if close_r.contains(p) {
                    out.close = true;
                    out.haptic.push(hand);
                    continue;
                }
                if lock_r.contains(p) {
                    self.locked_pos = !self.locked_pos;
                    out.haptic.push(hand);
                    continue;
                }
                if mic_r.contains(p) {
                    out.mic = true;
                    out.haptic.push(hand);
                    continue;
                }
                if fav_r.contains(p) {
                    self.fav_open = !self.fav_open;
                    out.haptic.push(hand);
                    continue;
                }
                if self.fav_open && !(size_r.contains(p) || vrc_r.contains(p) || copy_r.contains(p) || paste_r.contains(p) || repeat_r.contains(p)) {
                    // The list: apply / delete a favourite, or save this one.
                    let hit = favs
                        .rows
                        .iter()
                        .enumerate()
                        .find_map(|(i, (apply, del))| if del.contains(p) { Some(FavAction::Delete(i)) } else { apply.contains(p).then_some(FavAction::Apply(i)) })
                        .or_else(|| (favs.save.contains(p) && self.favs.len() < rsoverlay_core::kbfav::MAX_FAVOURITES).then_some(FavAction::Save));
                    if let Some(a) = hit {
                        out.fav = Some(a);
                        out.haptic.push(hand);
                        // Switching or saving closes the list; deleting keeps it.
                        self.fav_open = matches!(a, FavAction::Delete(_));
                    }
                    continue;
                }
                if numpad_r.contains(p) {
                    self.hide_numpad = !self.hide_numpad;
                    out.haptic.push(hand);
                    continue;
                }
                if swipe_r.contains(p) {
                    self.swipe_typing = !self.swipe_typing;
                    self.swipe = [None, None];
                    out.haptic.push(hand);
                    continue;
                }
                if repeat_r.contains(p) {
                    self.auto_repeat = !self.auto_repeat;
                    out.haptic.push(hand);
                    continue;
                }
                if self.multi_layout && lang_r.contains(p) {
                    // Next input language for the focused window; labels follow.
                    physical::next_layout();
                    self.label_at = f64::NEG_INFINITY;
                    out.haptic.push(hand);
                    continue;
                }
                if size_r.contains(p) {
                    self.layout = self.layout.next();
                    out.haptic.push(hand);
                    continue;
                }
                if vrc_r.contains(p) {
                    self.vrchat = !self.vrchat;
                    out.haptic.push(hand);
                    continue;
                }
                if copy_r.contains(p) || paste_r.contains(p) {
                    out.haptic.push(hand);
                    ctrl_chord(if paste_r.contains(p) { 0x2F } else { 0x2E }, internal, &mut out.text);
                    continue;
                }
                if let Some(i) = chips.iter().position(|r| r.contains(p)) {
                    let w = words[i].clone();
                    if self.swiped.is_some() {
                        self.swap_swiped(&w, internal, &mut out);
                    } else {
                        self.accept(&w, internal, &mut out);
                    }
                    self.pressed_at[s] = Some(time);
                    self.last_hand = Some(s);
                    out.haptic.push(hand);
                    out.sounds.push(rsoverlay_audio::typing::KeySound::Key);
                    continue;
                }
                if let Some((rect, k)) = key_at(p) {
                    let label = self.labels.get(&k.k).cloned().unwrap_or_default();
                    if self.swiped.take().is_some() && k.kind == Kind::Char && hugs_word(&label) {
                        self.delete_chars(1, internal, &mut out);
                    }
                    let plain = !(self.mod_active(Mod::Ctrl) || self.mod_active(Mod::Alt) || self.mod_active(Mod::Win));
                    let mut letter = label.chars();
                    self.swipe[s] = match (letter.next(), letter.next()) {
                        (Some(c), None) if swipe_on && plain && k.kind == Kind::Char && c.is_alphabetic() => {
                            Some(Swipe { start: rect, typed: label.clone(), first: c.to_lowercase().next().unwrap_or(c), path: vec![p], active: false })
                        }
                        _ => None,
                    };
                    self.track_word(&k);
                    self.pressed_at[s] = Some(time);
                    self.last_hand = Some(s);
                    out.haptic.push(hand);
                    out.sounds.push(key_sound(k.kind, k.k.scan));
                    if k.k == BACKSPACE {
                        self.bs_hold[s] = Some((time, 1));
                    }
                    // The other hand typing while a modifier is held.
                    if !matches!(k.kind, Kind::Mod(..)) {
                        if let Some(h) = self.mod_hold[1 - s].as_mut() {
                            h.1 = true;
                        }
                    }
                    match k.kind {
                        Kind::Mod(m, _) => {
                            self.press_mod(k.k, m, time, internal || self.vrchat);
                            let down = self.mods.get(&k.k).is_some_and(|(_, st)| st.down && !st.locked);
                            self.mod_hold[s] = down.then_some((k.k, false));
                        }
                        Kind::Chord(scan, _) => {
                            ctrl_chord(scan, internal, &mut out.text);
                            self.release_sticky();
                        }
                        _ if self.vrchat => {
                            // Compose a chatbox message locally.
                            match (k.kind, k.k.scan) {
                                (Kind::Char, _) => {
                                    if let Some(t) = self.labels.get(&k.k) {
                                        self.vrc_buf.push_str(t);
                                    }
                                }
                                (_, 0x39) => self.vrc_buf.push(' '),
                                (_, 0x0E) => {
                                    self.vrc_buf.pop();
                                }
                                (_, 0x1C) => out.chat = Some(std::mem::take(&mut self.vrc_buf)),
                                (_, 0x01) => self.vrc_buf.clear(),
                                _ => {}
                            }
                            self.release_sticky();
                            self.label_at = f64::NEG_INFINITY;
                        }
                        _ if internal => {
                            // RSOverlay text field focused: type into it,
                            // never into the desktop.
                            out.text.extend(self.internal_events(&k));
                            self.release_sticky();
                            self.label_at = f64::NEG_INFINITY;
                        }
                        _ => {
                            let _ = physical::send_scan(k.k, true);
                            self.held[s] = Some((k.k, time, time));
                        }
                    }
                }
            } else if !now && was {
                // A modifier held while the other hand typed: let it go now.
                if let Some((mk, true)) = self.mod_hold[s].take() {
                    if let Some((_, st)) = self.mods.get_mut(&mk) {
                        if st.os {
                            let _ = physical::send_scan(mk, false);
                        }
                        *st = ModState::default();
                    }
                    self.label_at = f64::NEG_INFINITY;
                }
                if let Some((k, _, _)) = self.held[s].take() {
                    let _ = physical::send_scan(k, false);
                    self.release_sticky();
                    // Shift/AltGr may have dropped: relabel now.
                    self.label_at = f64::NEG_INFINITY;
                }
                if let Some(sw) = self.swipe[s].take().filter(|sw| sw.active) {
                    let letters = self.letter_positions(&keys, unit, row_h);
                    let readings = self.read_swipe(&sw, &letters, unit, row_h);
                    if !readings.is_empty() {
                        out.haptic.push(hand);
                        out.sounds.push(rsoverlay_audio::typing::KeySound::Key);
                    }
                    self.finish_swipe(sw, readings, internal, &mut out);
                }
            } else if let Some((t0, done)) = self.bs_hold[s] {
                // Backspace held: letters, then words (iPhone style).
                let total = backspace_steps(time - t0);
                for i in done..total {
                    let word = backspace_is_word(i);
                    if self.vrchat {
                        if word {
                            pop_word(&mut self.vrc_buf);
                        } else {
                            self.vrc_buf.pop();
                        }
                    } else if internal {
                        let mut m = self.egui_mods();
                        if word {
                            m.ctrl = true;
                            m.command = true;
                        }
                        for pressed in [true, false] {
                            out.text.push(egui::Event::Key { key: egui::Key::Backspace, physical_key: None, pressed, repeat: false, modifiers: m });
                        }
                    } else if word {
                        // Ctrl+Backspace: delete the previous word.
                        let ctrl = ScanKey::new(0x1D);
                        let _ = physical::send_scan(ctrl, true);
                        let _ = physical::send_scan(BACKSPACE, true);
                        let _ = physical::send_scan(ctrl, false);
                    } else {
                        // Typematic: key-down again (it's still held).
                        let _ = physical::send_scan(BACKSPACE, true);
                    }
                    if word || i % 2 == 0 {
                        out.sounds.push(key_sound(Kind::Named("⌫"), BACKSPACE.scan));
                    }
                }
                if total > done {
                    self.bs_hold[s] = Some((t0, total));
                }
            } else if let Some((k, down_at, last)) = self.held[s].filter(|_| self.auto_repeat) {
                // Opt-in typematic repeat: key-down again, no key-up.
                if time - down_at > REPEAT_DELAY && time - last > REPEAT_EVERY {
                    let _ = physical::send_scan(k, true);
                    self.held[s] = Some((k, down_at, time));
                }
            }
        }

        // Draw keys.
        // A resting hand's laser doesn't light keys (tester): only the
        // hand that typed last, or one that typed in the last few seconds.
        let hovered: Vec<egui::Pos2> = hands
            .iter()
            .filter(|h| hand_highlights(slot(h.0), self.last_hand, self.pressed_at[slot(h.0)], time))
            .filter_map(|h| h.1)
            .collect();
        for (rect, k) in &keys {
            let held = self.held.iter().flatten().any(|(hk, _, _)| hk == &k.k);
            let (mod_on, mod_locked) = match k.kind {
                Kind::Mod(..) => self.mods.get(&k.k).map_or((false, false), |(_, s)| (s.down, s.locked)),
                _ => (false, false),
            };
            let hover = hovered.iter().any(|p| rect.contains(*p));
            for &(hand, pos, _) in hands {
                if let Some(p) = pos.filter(|p| rect.contains(*p)) {
                    let name = self.labels.get(&k.k).cloned().unwrap_or_else(|| format!("{:?}", k.kind));
                    out.hovered.push((hand, name, p));
                }
            }
            // Low-profile keys in the theme's key colour, squared off,
            // outlined by a hairline; the key you point at brightens its
            // outline, held keys and modifiers fill with the accent.
            let pal = theme::palette();
            let lit = held || mod_on || mod_locked;
            let face = *rect;
            painter.rect_filled(face, KEY_RADIUS, pal.key);
            if lit {
                painter.rect_filled(face, KEY_RADIUS, accent.gamma_multiply(if mod_locked { 0.55 } else { 0.32 }));
            } else if hover {
                painter.rect_filled(face, KEY_RADIUS, theme::veil(0x0C));
            }
            let edge = if mod_locked { egui::Stroke::new(2.0_f32, accent) } else { egui::Stroke::new(1.0_f32, if hover && !lit { theme::fg_faint() } else { theme::stroke_card() }) };
            painter.rect_stroke(face, KEY_RADIUS, edge);
            // Legends printed like an office keyboard: letters in the case
            // a press types, lowercase word labels with arrows. Sizes from the smaller key
            // dimension, so they fit at any panel aspect.
            let em = row_h.min(unit);
            let text = match k.kind {
                Kind::Char => self.labels.get(&k.k).cloned().unwrap_or_default(),
                Kind::Named(l) | Kind::Mod(_, l) | Kind::Chord(_, l) => l.to_string(),
                Kind::Gap => continue,
            };
            let num_on = k.k == ScanKey::ext(0x45) && physical::num_lock_on();
            let caps_on = k.k == ScanKey::new(0x3A) && physical::caps_lock_on();
            let color = if caps_on || num_on { accent } else { pal.legend };
            let pad = em * 0.14;
            if let Some(sub) = numpad_sub(k.k) {
                // Numpad: the digit, and its other job small below.
                painter.text(face.center() - egui::vec2(0.0, em * 0.1), egui::Align2::CENTER_CENTER, &text, egui::FontId::proportional(em * 0.34), color);
                painter.text(face.center() + egui::vec2(0.0, em * 0.22), egui::Align2::CENTER_CENTER, sub, egui::FontId::proportional(em * 0.18), theme::fg_muted());
                continue;
            }
            if k.kind == Kind::Char {
                // Symbols: both legends stacked and centred ("!" over
                // "1"), the one a press types brighter.
                let alt = self.alt_labels.get(&k.k).filter(|a| a.to_lowercase() != text.to_lowercase());
                if let Some(alt) = alt {
                    let shifted = self.mod_active(Mod::Shift);
                    let (up, down) = if shifted { (text.clone(), alt.clone()) } else { (alt.clone(), text.clone()) };
                    painter.text(face.center() - egui::vec2(0.0, em * 0.15), egui::Align2::CENTER_CENTER, up, egui::FontId::proportional(em * 0.27), if shifted { color } else { theme::fg_muted() });
                    painter.text(face.center() + egui::vec2(0.0, em * 0.16), egui::Align2::CENTER_CENTER, down, egui::FontId::proportional(em * 0.3), if shifted { theme::fg_muted() } else { color });
                    continue;
                }
                // Letters show what a press types, like a phone: lowercase,
                // capitals while Shift or Caps Lock is on (owner: always-
                // capital legends hid both states).
                painter.text(face.center(), egui::Align2::CENTER_CENTER, text, egui::FontId::proportional(em * 0.32), color);
                continue;
            }
            // Wide keys: a small word in the bottom corner on the
            // keyboard's outer side (not the numpad's wide 0).
            let word = match text.as_str() {
                "⌫" if k.w >= 1.25 => Some("← backspace".to_string()),
                "⏎" if k.w >= 1.25 => Some("enter".to_string()),
                "Shift" => Some("↑ shift".to_string()),
                "Caps" => Some("caps lock".to_string()),
                t if k.w >= 1.25 && t.chars().count() > 1 => Some(t.to_lowercase()),
                _ => None,
            };
            if let Some(word) = word {
                let left = face.center().x < card.center().x;
                let (pos, align) = if left { (face.left_bottom() + egui::vec2(pad, -pad), egui::Align2::LEFT_BOTTOM) } else { (face.right_bottom() + egui::vec2(-pad, -pad), egui::Align2::RIGHT_BOTTOM) };
                painter.text(pos, align, word, egui::FontId::proportional(em * 0.22), color);
                continue;
            }
            // Other named keys (F-keys, Esc, Home …): lowercase, small.
            if crate::glyphs::Glyph::from_label(&text).is_none() && text.chars().count() > 1 {
                let t = match text.as_str() {
                    "PgUp" => "pg up".to_string(),
                    "PgDn" => "pg dn".to_string(),
                    "Ins" => "insert".to_string(),
                    "Del" => "delete".to_string(),
                    "PrtSc" => "prt sc".to_string(),
                    "ScrLk" => "scr lk".to_string(),
                    "Num" => "num lk".to_string(),
                    t => t.to_lowercase(),
                };
                painter.text(face.center(), egui::Align2::CENTER_CENTER, t, egui::FontId::proportional(em * 0.24), color);
                continue;
            }
            match crate::glyphs::Glyph::from_label(&text) {
                Some(g) => crate::glyphs::draw(&painter, g, face.center(), em * 0.28, color),
                None => {
                    painter.text(face.center(), egui::Align2::CENTER_CENTER, text, egui::FontId::proportional(em * 0.32), color);
                }
            }
        }

        // Swipe trails: the accent colour, fading towards the start.
        for sw in self.swipe.iter().flatten().filter(|sw| sw.active) {
            let pts = &sw.path[sw.path.len().saturating_sub(60)..];
            let n = pts.len().max(2) as f32;
            for (i, w) in pts.windows(2).enumerate() {
                let a = (i as f32 + 1.0) / n;
                painter.line_segment([w[0], w[1]], egui::Stroke::new(unit * 0.09 * (0.4 + 0.6 * a), accent.gamma_multiply(0.25 + 0.65 * a)));
            }
        }
        if self.fav_open {
            self.draw_favs(&painter, &favs, &hovered, accent);
        }
        // Bar buttons — vector-drawn so they never depend on font coverage.
        for (r, on) in [(fav_r, self.fav_open), (lock_r, self.locked_pos), (close_r, false), (repeat_r, self.auto_repeat), (vrc_r, self.vrchat), (swipe_r, self.swipe_typing), (copy_r, false), (paste_r, false), (size_r, self.layout != KbLayout::Compact), (numpad_r, numpad)] {
            if !r.is_positive() {
                continue;
            }
            bar_button(&painter, r, hovered.iter().any(|p| r.contains(*p)), on, accent);
        }
        // Mic: red while listening, with the level as a ring.
        {
            let hover = hovered.iter().any(|p| mic_r.contains(*p));
            // Listening: solid red; transcribing: an accent outline.
            let ink = match &self.dictation {
                Dictation::Recording { .. } => {
                    painter.rect_filled(mic_r, KEY_RADIUS, theme::DANGER.gamma_multiply(0.85));
                    egui::Color32::WHITE
                }
                Dictation::Working(_) => {
                    bar_button(&painter, mic_r, hover, true, accent);
                    accent
                }
                _ => {
                    bar_button(&painter, mic_r, hover, false, accent);
                    theme::fg_primary()
                }
            };
            if let Dictation::Recording { level, .. } = self.dictation {
                let r = 8.0 + 8.0 * level.clamp(0.0, 1.0).sqrt();
                painter.circle_stroke(mic_r.center(), r, egui::Stroke::new(1.5_f32, egui::Color32::WHITE.gamma_multiply(0.6)));
            }
            draw_mic(&painter, mic_r.center(), egui::Stroke::new(2.0_f32, ink));
        }
        let stroke = egui::Stroke::new(2.0_f32, theme::fg_primary());
        let star = if self.fav_open || !self.favs.is_empty() { crate::icons::STAR } else { crate::icons::STAR_OUTLINE };
        crate::icons::paint(&painter, star, egui::Rect::from_center_size(fav_r.center(), egui::vec2(22.0, 22.0)), if self.fav_open { accent } else { theme::fg_primary() });
        draw_lock(&painter, lock_r.center(), self.locked_pos, if self.locked_pos { egui::Stroke::new(2.0_f32, accent) } else { stroke });
        draw_close(&painter, close_r.center(), stroke);
        for (r, t, on) in [(vrc_r, "VRChat", self.vrchat), (swipe_r, "Swipe", self.swipe_typing), (copy_r, "Copy", false), (paste_r, "Paste", false), (size_r, self.layout.label(), self.layout != KbLayout::Compact), (numpad_r, "Numpad", numpad)] {
            if !r.is_positive() {
                continue;
            }
            painter.text(r.center(), egui::Align2::CENTER_CENTER, t,
                egui::FontId::proportional(theme::SIZE_CAPTION + 2.0), if on { accent } else { theme::fg_primary() });
        }
        if self.multi_layout {
            let hover = hovered.iter().any(|p| lang_r.contains(*p));
            bar_button(&painter, lang_r, hover, false, accent);
            painter.text(lang_r.center(), egui::Align2::CENTER_CENTER, &self.lang,
                egui::FontId::proportional(theme::SIZE_CAPTION + 2.0), theme::fg_primary());
        }
        if repeat_r.is_positive() {
            painter.text(repeat_r.center(), egui::Align2::CENTER_CENTER,
                if self.auto_repeat { "repeat: on" } else { "hold: real" },
                egui::FontId::proportional(theme::SIZE_CAPTION + 2.0), if self.auto_repeat { accent } else { theme::fg_primary() });
        }

        for (r, w) in chips.iter().zip(&words) {
            bar_button(&painter, *r, hovered.iter().any(|p| r.contains(*p)), false, accent);
            painter.text(r.center(), egui::Align2::CENTER_CENTER, w, egui::FontId::proportional(theme::SIZE_BODY), theme::fg_primary());
        }

        // No cursor of its own: in VR the laser's ring is the cursor
        // (tester: two cursors on the keyboard).
        out
    }

    /// The favourites list over the keys' area.
    fn draw_favs(&self, painter: &egui::Painter, l: &FavLayout, hovered: &[egui::Pos2], accent: egui::Color32) {
        let hover = |r: egui::Rect| hovered.iter().any(|p| r.contains(*p));
        let font = egui::FontId::proportional(theme::SIZE_BODY + 2.0);
        let small = egui::FontId::proportional(theme::SIZE_CAPTION + 2.0);
        for (i, (f, (apply, del))) in self.favs.iter().zip(&l.rows).enumerate() {
            let now = self.fav_current == Some(i);
            let row = egui::Rect::from_min_max(apply.min, del.max);
            painter.rect_filled(row, 12.0, if hover(*apply) { crate::theme::veil(0x24) } else { crate::theme::veil(0x10) });
            if now {
                painter.rect_stroke(row, 12.0, egui::Stroke::new(2.0_f32, accent));
            }
            crate::icons::paint(painter, if now { crate::icons::STAR } else { crate::icons::STAR_OUTLINE }, egui::Rect::from_center_size(egui::pos2(row.left() + 28.0, row.center().y), egui::vec2(22.0, 22.0)), if now { accent } else { theme::fg_muted() });
            painter.text(egui::pos2(row.left() + 56.0, row.center().y), egui::Align2::LEFT_CENTER, &f.name, font.clone(), theme::fg_primary());
            painter.text(egui::pos2(del.left() - 16.0, row.center().y), egui::Align2::RIGHT_CENTER, &f.summary, small.clone(), theme::fg_muted());
            painter.rect_filled(*del, 12.0, if hover(*del) { theme::DANGER.gamma_multiply(0.5) } else { crate::theme::veil(0x10) });
            crate::icons::paint(painter, crate::icons::TRASH, egui::Rect::from_center_size(del.center(), egui::vec2(22.0, 22.0)), if hover(*del) { egui::Color32::WHITE } else { theme::fg_muted() });
        }
        let full = self.favs.len() >= rsoverlay_core::kbfav::MAX_FAVOURITES;
        painter.rect_filled(l.save, 12.0, if !full && hover(l.save) { accent.gamma_multiply(0.35) } else { crate::theme::veil(if full { 0x08 } else { 0x10 }) });
        crate::icons::paint(painter, crate::icons::PLUS, egui::Rect::from_center_size(egui::pos2(l.save.left() + 28.0, l.save.center().y), egui::vec2(22.0, 22.0)), if full { theme::fg_faint() } else { accent });
        let text = if full { "Full. Delete one to save another".to_string() } else { format!("Save this keyboard as Favourite {}", self.favs.len() + 1) };
        painter.text(egui::pos2(l.save.left() + 56.0, l.save.center().y), egui::Align2::LEFT_CENTER, text, font, if full { theme::fg_faint() } else { theme::fg_primary() });
    }

    /// Release everything held (keyboard closed / app exiting) so no key
    /// stays stuck down in the OS.
    pub fn release_all(&mut self) {
        for (k, _, _) in self.held.iter_mut().filter_map(|h| h.take()) {
            let _ = physical::send_scan(k, false);
        }
        for (k, (_, s)) in self.mods.iter_mut() {
            if s.os {
                let _ = physical::send_scan(*k, false);
            }
            *s = ModState::default();
        }
        self.latched = [false; 2];
        self.mod_hold = [None; 2];
        self.swipe = [None, None];
    }
}

/// Ctrl + `scan` (X / C / V) as one real chord, or egui's cut / copy when
/// typing into RSOverlay itself.
fn ctrl_chord(scan: u16, internal: bool, text: &mut Vec<egui::Event>) {
    if internal {
        match scan {
            0x2D => text.push(egui::Event::Cut),
            0x2E => text.push(egui::Event::Copy),
            _ => {}
        }
        return;
    }
    let (ctrl, key) = (ScanKey::new(0x1D), ScanKey::new(scan));
    let _ = physical::send_scan(ctrl, true);
    let _ = physical::send_scan(key, true);
    let _ = physical::send_scan(key, false);
    let _ = physical::send_scan(ctrl, false);
}

/// Padlock (Tabler lock / lock-open), tinted with the stroke colour.
pub fn draw_lock(p: &egui::Painter, c: egui::Pos2, closed: bool, s: egui::Stroke) {
    let src = if closed { crate::icons::LOCK } else { crate::icons::LOCK_OPEN };
    crate::icons::paint(p, src, egui::Rect::from_center_size(c, egui::vec2(22.0, 22.0)), s.color);
}

/// Microphone (Tabler).
pub fn draw_mic(p: &egui::Painter, c: egui::Pos2, s: egui::Stroke) {
    crate::icons::paint(p, crate::icons::MIC, egui::Rect::from_center_size(c, egui::vec2(22.0, 22.0)), s.color);
}

pub fn draw_close(p: &egui::Painter, c: egui::Pos2, s: egui::Stroke) {
    crate::icons::paint(p, crate::icons::CLOSE, egui::Rect::from_center_size(c, egui::vec2(20.0, 20.0)), s.color);
}

#[cfg(test)]
mod highlight_tests {
    use super::*;

    #[test]
    fn a_resting_hand_does_not_light_keys() {
        // Nothing typed yet: both hands aim freely.
        assert!(hand_highlights(0, None, None, 5.0));
        // Right typed last: right lights keys, the never-used left doesn't.
        assert!(hand_highlights(1, Some(1), Some(10.0), 20.0));
        assert!(!hand_highlights(0, Some(1), None, 20.0));
        // Two-handed typing: left typed a moment ago, still lit.
        assert!(hand_highlights(0, Some(1), Some(18.5), 20.0));
        // Left has rested for a while: dark.
        assert!(!hand_highlights(0, Some(1), Some(12.0), 20.0));
    }
}

#[cfg(test)]
mod backspace_tests {
    use super::*;

    #[test]
    fn holding_backspace_goes_letters_then_words_then_faster() {
        // Just the press until the pause is over.
        assert_eq!(backspace_steps(0.0), 1);
        assert_eq!(backspace_steps(0.49), 1);
        // Then letters, ten a second.
        assert_eq!(backspace_steps(0.5), 2);
        assert_eq!(backspace_steps(1.0), 7);
        assert!(!backspace_is_word(backspace_steps(1.5) - 1));
        // Then words.
        let w = backspace_steps(2.0);
        assert!(backspace_is_word(w - 1));
        // Words come slower than letters at first, then speed up.
        let slow = backspace_steps(3.0) - backspace_steps(2.5);
        let fast = backspace_steps(6.0) - backspace_steps(5.5);
        assert!(fast > slow, "{slow} then {fast} per half second");
        // Never goes backwards.
        let mut last = 0;
        for i in 0..800 {
            let n = backspace_steps(i as f64 * 0.01);
            assert!(n >= last);
            last = n;
        }
    }

    #[test]
    fn word_delete_takes_the_word_and_its_spaces() {
        let mut b = String::from("hello there  world  ");
        pop_word(&mut b);
        assert_eq!(b, "hello there  ");
        pop_word(&mut b);
        assert_eq!(b, "hello ");
        pop_word(&mut b);
        pop_word(&mut b);
        assert_eq!(b, "");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bar_names_programs_plainly() {
        assert_eq!(target_name("Discord.exe"), "Discord");
        assert_eq!(target_name("msedge.exe"), "Edge");
        assert_eq!(target_name("notepad.exe"), "Notepad");
        assert_eq!(target_name("RSOverlay.EXE"), "RSOverlay");
    }

    #[test]
    fn every_row_is_fifteen_units() {
        for iso in [false, true] {
            for (i, r) in rows(iso).iter().enumerate() {
                let w: f32 = r.iter().map(|k| k.w).sum();
                assert!((w - 15.0).abs() < 1e-4, "row {i} iso={iso} is {w} units");
            }
        }
    }

    /// Every row of the full-size keyboard spans the panel, with or
    /// without the numpad; no key is there twice; tall keys sit over a gap.
    #[test]
    fn full_size_rows_fill_the_width_with_unique_keys() {
        for iso in [false, true] {
            for numpad in [true, false] {
                let r = rows_for(iso, KbLayout::Full, numpad);
                assert_eq!(r.len(), 6);
                for (i, row) in r.iter().enumerate() {
                    let w: f32 = row.iter().map(|k| k.w).sum();
                    assert!((w - full_units(numpad)).abs() < 1e-4, "row {i} iso={iso} numpad={numpad} is {w} units");
                }
                let keys: Vec<ScanKey> = r.iter().flatten().filter(|k| k.kind != Kind::Gap).map(|k| k.k).collect();
                let mut dedup = keys.clone();
                dedup.sort_by_key(|k| (k.scan, k.ext));
                dedup.dedup();
                assert_eq!(keys.len(), dedup.len(), "iso={iso} numpad={numpad}");
                // A 2-row key leaves a gap at its x in the row below.
                for (ri, row) in r.iter().enumerate() {
                    let mut x = 0.0f32;
                    for k in row {
                        if k.h > 1.0 {
                            let mut bx = 0.0;
                            let below = r[ri + 1].iter().find(|b| {
                                let hit = (bx - x).abs() < 1e-4;
                                bx += b.w;
                                hit
                            });
                            assert!(below.is_some_and(|b| b.kind == Kind::Gap), "under {:?}", k.kind);
                        }
                        x += k.w;
                    }
                }
            }
        }
        assert_eq!(rows_for(false, KbLayout::Compact, true).len(), 5);
    }

    #[test]
    fn the_full_panel_keeps_keys_their_compact_size() {
        assert_eq!(panel_scale(KbLayout::Compact, true), (1.0, 1.0));
        assert_eq!(panel_scale(KbLayout::Minimal, false), (1.0, 1.0));
        let (w, h) = panel_scale(KbLayout::Full, true);
        let (w2, _) = panel_scale(KbLayout::Full, false);
        // Unit width in points stays (1024 - 32) / 15 on the wider panel.
        let unit = |w: f32, units: f32| (1024.0 * w - 32.0) / units;
        assert!((unit(w, 23.0) - 992.0 / 15.0).abs() < 1e-3);
        assert!((unit(w2, 18.5) - 992.0 / 15.0).abs() < 1e-3);
        // A sixth row: same row height as the compact five.
        assert!(((400.0 * h - 74.0) / 6.0 - 326.0 / 5.0).abs() < 1e-3);
    }

    #[test]
    fn minimal_rows_fill_its_width_with_unique_keys() {
        for (i, r) in minimal_rows().iter().enumerate() {
            let w: f32 = r.iter().map(|k| k.w).sum();
            assert!((w - KbLayout::Minimal.units()).abs() < 1e-4, "minimal row {i} is {w} units");
        }
        let all: Vec<ScanKey> = minimal_rows().iter().flatten().map(|k| k.k).collect();
        let mut dedup = all.clone();
        dedup.sort_by_key(|k| (k.scan, k.ext));
        dedup.dedup();
        assert_eq!(all.len(), dedup.len());
        // Labels are looked up from the compact table: every minimal key
        // must be in it.
        let compact: Vec<ScanKey> = rows(true).iter().flatten().map(|k| k.k).collect();
        assert!(all.iter().all(|k| compact.contains(k)));
    }

    #[test]
    fn size_toggle_cycles_and_round_trips_the_saved_flags() {
        let mut l = KbLayout::Compact;
        for _ in 0..3 {
            let (full, minimal) = (l == KbLayout::Full, l == KbLayout::Minimal);
            assert_eq!(KbLayout::from_flags(full, minimal), l);
            l = l.next();
        }
        assert_eq!(l, KbLayout::Compact);
    }

    #[test]
    fn scan_codes_unique_per_layout() {
        let all: Vec<ScanKey> = rows(true).iter().flatten().map(|k| k.k).collect();
        let mut dedup = all.clone();
        dedup.sort_by_key(|k| (k.scan, k.ext));
        dedup.dedup();
        // Two Shifts share no code (0x2A / 0x36); Alt vs AltGr differ by E0.
        assert_eq!(all.len(), dedup.len());
    }
}

#[cfg(test)]
mod swipe_frame_tests {
    use super::*;

    /// Drives the real keyboard frame with one laser, typing into
    /// RSOverlay itself (egui events, nothing reaches the OS), and keeps
    /// the text those events would produce.
    struct Rig {
        kb: VrKeyboard,
        ctx: egui::Context,
        t: f64,
        text: String,
    }

    impl Rig {
        fn new() -> Self {
            let kb = VrKeyboard { swipe_typing: true, suggestions: true, ..Default::default() };
            let mut r = Rig { kb, ctx: egui::Context::default(), t: 0.0, text: String::new() };
            r.step(None, 0.0);
            r
        }

        fn step(&mut self, pos: Option<egui::Pos2>, trigger: f32) -> KbFrame {
            self.t += 1.0 / 90.0;
            let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1200.0, 440.0))), ..Default::default() };
            let mut out = None;
            let (kb, t) = (&mut self.kb, self.t);
            let _ = self.ctx.run(input, |ctx| out = Some(kb.frame(ctx, &[(Hand::Right, pos, trigger)], t, egui::Color32::RED, true)));
            let out = out.unwrap();
            for e in &out.text {
                match e {
                    egui::Event::Text(t) => self.text.push_str(t),
                    egui::Event::Key { key: egui::Key::Backspace, pressed: true, .. } => {
                        self.text.pop();
                    }
                    _ => {}
                }
            }
            out
        }

        fn at(&self, c: char) -> egui::Pos2 {
            self.kb.last_letters[&c]
        }

        /// Press on the first letter, drag through the rest, let go.
        fn swipe(&mut self, word: &str) -> KbFrame {
            let pts: Vec<egui::Pos2> = word.chars().map(|c| self.at(c)).collect();
            self.step(Some(pts[0]), 1.0);
            for w in pts.windows(2) {
                for i in 1..=8 {
                    self.step(Some(w[0] + (w[1] - w[0]) * (i as f32 / 8.0)), 1.0);
                }
            }
            self.step(pts.last().copied(), 0.0)
        }

        fn tap(&mut self, p: egui::Pos2) {
            self.step(Some(p), 1.0);
            self.step(Some(p), 0.0);
        }

        fn english(&self) -> bool {
            let ok = crate::suggest::for_language(&self.kb.lang).is_some() && self.kb.last_letters.len() >= 26;
            if !ok {
                eprintln!("skipped: keyboard layout {:?} isn't English", self.kb.lang);
            }
            ok
        }
    }

    #[test]
    fn a_swipe_types_its_word_and_a_space() {
        let mut r = Rig::new();
        if !r.english() {
            return;
        }
        r.swipe("hello");
        assert_eq!(r.text, "hello ");
        r.swipe("world");
        assert_eq!(r.text, "hello world ");
    }

    #[test]
    fn the_preview_swipe_has_a_trail() {
        let mut r = Rig::new();
        r.kb.set_swipe_for_preview("hello");
        r.step(None, 0.0);
        let sw = r.kb.swipe[0].as_ref().expect("preview swipe");
        eprintln!("path {} pts, first {:?}, active {}", sw.path.len(), sw.path.first(), sw.active);
        r.step(None, 0.0);
        assert!(r.kb.swipe[0].as_ref().is_some_and(|s| s.path.len() > 10));
    }

    #[test]
    fn a_tap_is_still_a_letter() {
        let mut r = Rig::new();
        if !r.english() {
            return;
        }
        let (h, i) = (r.at('h'), r.at('i'));
        r.tap(h);
        r.tap(i);
        assert_eq!(r.text, "hi");
        assert!(r.kb.swiped.is_none());
    }

    #[test]
    fn the_bar_swaps_in_another_reading() {
        let mut r = Rig::new();
        if !r.english() {
            return;
        }
        r.swipe("hello");
        let alts = r.kb.swiped.as_ref().map(|s| s.alts.clone()).unwrap_or_default();
        assert!(!alts.is_empty(), "other readings offered");
        // Tap the first chip: right after the "→ RSOVERLAY" target label
        // at the bar's left end, vertically centred.
        let font = egui::FontId::proportional(theme::SIZE_CAPTION + 1.0);
        let label = r.ctx.fonts(|f| f.layout_no_wrap("→ RSOVERLAY".into(), font, egui::Color32::RED).size().x) + 16.0;
        let chip = egui::pos2(16.0 + 4.0 + label + 20.0, 6.0 + 4.0 + TOP_BAR / 2.0);
        r.tap(chip);
        assert_eq!(r.text, format!("{} ", alts[0]));
    }

    #[test]
    fn punctuation_after_a_swipe_takes_its_space() {
        let mut r = Rig::new();
        if !r.english() {
            return;
        }
        r.swipe("hello");
        // The . key sits two keys right of m.
        let m = r.at('m');
        let unit = r.at('w').x - r.at('q').x;
        r.tap(m + egui::vec2(unit * 2.0, 0.0));
        assert_eq!(r.text, "hello.");
    }
}
