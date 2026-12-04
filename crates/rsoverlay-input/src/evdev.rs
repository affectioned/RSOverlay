//! Linux evdev / uinput vocabulary, platform-neutral so it is tested
//! everywhere: the `input_event` record, the ioctl numbers, and the
//! tables that turn what RSOverlay has (characters, Win32 virtual keys,
//! Set-1 scan codes) into Linux `KEY_*` codes for a US layout.
//!
//! The syscalls that use these are in `uinput.rs`.

use crate::VirtualKey;

pub const EV_SYN: u16 = 0x00;
pub const EV_KEY: u16 = 0x01;
pub const EV_REL: u16 = 0x02;
pub const EV_ABS: u16 = 0x03;
pub const SYN_REPORT: u16 = 0;

pub const KEY_ESC: u16 = 1;
pub const KEY_BACKSPACE: u16 = 14;
pub const KEY_TAB: u16 = 15;
pub const KEY_ENTER: u16 = 28;
pub const KEY_LEFTCTRL: u16 = 29;
pub const KEY_LEFTSHIFT: u16 = 42;
pub const KEY_RIGHTSHIFT: u16 = 54;
pub const KEY_LEFTALT: u16 = 56;
pub const KEY_SPACE: u16 = 57;
pub const KEY_CAPSLOCK: u16 = 58;
pub const KEY_RIGHTCTRL: u16 = 97;
pub const KEY_RIGHTALT: u16 = 100;
pub const KEY_HOME: u16 = 102;
pub const KEY_UP: u16 = 103;
pub const KEY_LEFT: u16 = 105;
pub const KEY_RIGHT: u16 = 106;
pub const KEY_END: u16 = 107;
pub const KEY_DOWN: u16 = 108;
pub const KEY_DELETE: u16 = 111;
pub const KEY_LEFTMETA: u16 = 125;
pub const KEY_RIGHTMETA: u16 = 126;

/// `struct input_event` on 64-bit Linux (x86-64, aarch64): a 64-bit
/// `timeval` then type / code / value. (`uinput.rs` checks this against
/// `libc::input_event` for the arch being built.) The kernel stamps the
/// time itself, so the fields stay zero.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InputEvent {
    pub sec: i64,
    pub usec: i64,
    pub kind: u16,
    pub code: u16,
    pub value: i32,
}

/// Bytes of one [`InputEvent`].
pub const EVENT_SIZE: usize = 24;

impl InputEvent {
    pub const fn new(kind: u16, code: u16, value: i32) -> Self {
        Self { sec: 0, usec: 0, kind, code, value }
    }

    /// A key press (`true`) or release.
    pub const fn key(code: u16, down: bool) -> Self {
        Self::new(EV_KEY, code, down as i32)
    }

    pub const fn sync() -> Self {
        Self::new(EV_SYN, SYN_REPORT, 0)
    }

    /// The bytes `write(2)` on /dev/uinput takes (native endian).
    pub fn to_bytes(self) -> [u8; EVENT_SIZE] {
        let mut b = [0u8; EVENT_SIZE];
        b[0..8].copy_from_slice(&self.sec.to_ne_bytes());
        b[8..16].copy_from_slice(&self.usec.to_ne_bytes());
        b[16..18].copy_from_slice(&self.kind.to_ne_bytes());
        b[18..20].copy_from_slice(&self.code.to_ne_bytes());
        b[20..24].copy_from_slice(&self.value.to_ne_bytes());
        b
    }
}

/// Key events for a batch of presses / releases, each followed by a
/// SYN_REPORT, as one buffer (one `write`, so nothing interleaves).
pub fn batch_bytes(keys: &[(u16, bool)]) -> Vec<u8> {
    let mut out = Vec::with_capacity(keys.len() * 2 * EVENT_SIZE);
    for &(code, down) in keys {
        out.extend_from_slice(&InputEvent::key(code, down).to_bytes());
        out.extend_from_slice(&InputEvent::sync().to_bytes());
    }
    out
}

/// `_IOC` for the generic layout x86 / arm / aarch64 share (nr: 8 bits,
/// type: 8, size: 14, direction: 2).
const fn ioc(dir: u32, ty: u8, nr: u8, size: u32) -> u32 {
    (dir << 30) | (size << 16) | ((ty as u32) << 8) | nr as u32
}

const IOC_NONE: u32 = 0;
const IOC_WRITE: u32 = 1;

/// `struct uinput_setup`: input_id (4 x u16), name[80], ff_effects_max.
pub const UINPUT_SETUP_SIZE: usize = 92;

pub const UI_DEV_CREATE: u32 = ioc(IOC_NONE, b'U', 1, 0);
pub const UI_DEV_DESTROY: u32 = ioc(IOC_NONE, b'U', 2, 0);
pub const UI_DEV_SETUP: u32 = ioc(IOC_WRITE, b'U', 3, UINPUT_SETUP_SIZE as u32);
pub const UI_SET_EVBIT: u32 = ioc(IOC_WRITE, b'U', 100, 4);
pub const UI_SET_KEYBIT: u32 = ioc(IOC_WRITE, b'U', 101, 4);
pub const UI_SET_RELBIT: u32 = ioc(IOC_WRITE, b'U', 102, 4);
pub const UI_SET_ABSBIT: u32 = ioc(IOC_WRITE, b'U', 103, 4);
/// `struct uinput_abs_setup`: u16 code (+2 padding), then `input_absinfo`
/// (value, minimum, maximum, fuzz, flat, resolution: 6 x i32).
pub const UINPUT_ABS_SETUP_SIZE: usize = 28;
pub const UI_ABS_SETUP: u32 = ioc(IOC_WRITE, b'U', 4, UINPUT_ABS_SETUP_SIZE as u32);

// The virtual pointer: an absolute pad spanning the whole desktop.
pub const ABS_X: u16 = 0;
pub const ABS_Y: u16 = 1;
pub const REL_HWHEEL: u16 = 6;
pub const REL_WHEEL: u16 = 8;
pub const BTN_LEFT: u16 = 0x110;
pub const BTN_RIGHT: u16 = 0x111;
pub const BTN_MIDDLE: u16 = 0x112;
/// The absolute axes run `0..=ABS_RANGE`.
pub const ABS_RANGE: i32 = 65535;

/// One absolute move to a point given as fractions of the desktop
/// (`0..=1` each), as a single report.
pub fn abs_move_bytes(fx: f64, fy: f64) -> Vec<u8> {
    let v = |f: f64| (f.clamp(0.0, 1.0) * f64::from(ABS_RANGE)).round() as i32;
    let mut out = Vec::with_capacity(3 * EVENT_SIZE);
    out.extend_from_slice(&InputEvent::new(EV_ABS, ABS_X, v(fx)).to_bytes());
    out.extend_from_slice(&InputEvent::new(EV_ABS, ABS_Y, v(fy)).to_bytes());
    out.extend_from_slice(&InputEvent::sync().to_bytes());
    out
}

/// A wheel report of `notches` (positive = up / right).
pub fn wheel_bytes(notches: i32, horizontal: bool) -> Vec<u8> {
    let code = if horizontal { REL_HWHEEL } else { REL_WHEEL };
    let mut out = Vec::with_capacity(2 * EVENT_SIZE);
    out.extend_from_slice(&InputEvent::new(EV_REL, code, notches).to_bytes());
    out.extend_from_slice(&InputEvent::sync().to_bytes());
    out
}

/// Add `delta` wheel units (120 = one notch) to what is left over from
/// before and take the whole notches out of it: smooth scrolling sends
/// many small deltas, the kernel wheel only counts notches.
pub fn take_notches(rest: &mut i32, delta: i32) -> i32 {
    *rest += delta;
    let n = *rest / 120;
    *rest -= n * 120;
    n
}

/// `KEY_A`..`KEY_Z` (the keys aren't alphabetical).
const LETTERS: [u16; 26] = [
    30, 48, 46, 32, 18, 33, 34, 35, 23, 36, 37, 38, 50, 49, 24, 25, 16, 19, 31, 20, 22, 47, 17, 45, 21, 44,
];

/// Digit row: `KEY_1`..`KEY_9` then `KEY_0`.
const fn digit(d: u8) -> u16 {
    if d == 0 {
        11
    } else {
        d as u16 + 1
    }
}

/// The punctuation of a US layout: character, key, needs Shift.
const PUNCT: &[(char, u16, bool)] = &[
    ('-', 12, false),
    ('_', 12, true),
    ('=', 13, false),
    ('+', 13, true),
    ('[', 26, false),
    ('{', 26, true),
    (']', 27, false),
    ('}', 27, true),
    (';', 39, false),
    (':', 39, true),
    ('\'', 40, false),
    ('"', 40, true),
    ('`', 41, false),
    ('~', 41, true),
    ('\\', 43, false),
    ('|', 43, true),
    (',', 51, false),
    ('<', 51, true),
    ('.', 52, false),
    ('>', 52, true),
    ('/', 53, false),
    ('?', 53, true),
    ('!', 2, true),
    ('@', 3, true),
    ('#', 4, true),
    ('$', 5, true),
    ('%', 6, true),
    ('^', 7, true),
    ('&', 8, true),
    ('*', 9, true),
    ('(', 10, true),
    (')', 11, true),
];

/// The key (and whether Shift is needed) that types `c` on a US layout.
/// `None` for anything it can't produce (accents, emoji, non-Latin).
pub fn char_key(c: char) -> Option<(u16, bool)> {
    match c {
        'a'..='z' => Some((LETTERS[(c as u8 - b'a') as usize], false)),
        'A'..='Z' => Some((LETTERS[(c as u8 - b'A') as usize], true)),
        '0'..='9' => Some((digit(c as u8 - b'0'), false)),
        ' ' => Some((KEY_SPACE, false)),
        '\n' | '\r' => Some((KEY_ENTER, false)),
        '\t' => Some((KEY_TAB, false)),
        _ => PUNCT.iter().find(|p| p.0 == c).map(|p| (p.1, p.2)),
    }
}

/// What a printable key types on a US layout, for the VR keyboard's key
/// caps: `shift` and `caps` as the keyboard shows them (Caps Lock only
/// changes letters).
pub fn us_label(code: u16, shift: bool, caps: bool) -> Option<String> {
    (0x21u8..=0x7e).map(char::from).find_map(|c| {
        let (k, needs_shift) = char_key(c)?;
        let letter = c.is_ascii_alphabetic();
        (k == code && needs_shift == (shift ^ (letter && caps))).then(|| c.to_string())
    })
}

/// A hardware Set-1 scan code (the VR keyboard's key identity) as a Linux
/// key code. The plain range 0x01..=0x58 is the same number in both; the
/// E0-prefixed keys have their own.
pub fn scan_key(scan: u16, ext: bool) -> Option<u16> {
    if !ext {
        return (1..=0x58).contains(&scan).then_some(scan);
    }
    Some(match scan {
        0x1C => 96,  // keypad Enter
        0x1D => KEY_RIGHTCTRL,
        0x35 => 98,  // keypad /
        0x37 => 99,  // Print Screen (KEY_SYSRQ)
        0x38 => KEY_RIGHTALT, // AltGr
        0x45 => 69,  // Num Lock (extended in Windows' scan codes)
        0x47 => KEY_HOME,
        0x48 => KEY_UP,
        0x49 => 104, // Page Up
        0x4B => KEY_LEFT,
        0x4D => KEY_RIGHT,
        0x4F => KEY_END,
        0x50 => KEY_DOWN,
        0x51 => 109, // Page Down
        0x52 => 110, // Insert
        0x53 => KEY_DELETE,
        0x5B => KEY_LEFTMETA,
        0x5C => KEY_RIGHTMETA,
        0x5D => 127, // Menu (KEY_COMPOSE)
        _ => return None,
    })
}

/// A Win32 virtual-key code (what shortcut strings parse to) as a Linux
/// key code.
pub fn vk_key(vk: u16) -> Option<u16> {
    Some(match vk {
        0x41..=0x5A => LETTERS[(vk - 0x41) as usize],
        0x30..=0x39 => digit((vk - 0x30) as u8),
        0x70..=0x79 => 59 + (vk - 0x70), // F1..F10
        0x7A => 87,                      // F11
        0x7B => 88,                      // F12
        0x7C..=0x87 => 183 + (vk - 0x7C), // F13..F24
        0x08 => KEY_BACKSPACE,
        0x09 => KEY_TAB,
        0x0D => KEY_ENTER,
        0x10 | 0xA0 => KEY_LEFTSHIFT,
        0xA1 => KEY_RIGHTSHIFT,
        0x11 | 0xA2 => KEY_LEFTCTRL,
        0xA3 => KEY_RIGHTCTRL,
        0x12 | 0xA4 => KEY_LEFTALT,
        0xA5 => KEY_RIGHTALT,
        0x13 => 119, // Pause
        0x1B => KEY_ESC,
        0x20 => KEY_SPACE,
        0x21 => 104, // Page Up
        0x22 => 109, // Page Down
        0x23 => KEY_END,
        0x24 => KEY_HOME,
        0x25 => KEY_LEFT,
        0x26 => KEY_UP,
        0x27 => KEY_RIGHT,
        0x28 => KEY_DOWN,
        0x2C => 99, // Print Screen
        0x2D => 110,
        0x2E => KEY_DELETE,
        0x5B => KEY_LEFTMETA,
        0x5C => KEY_RIGHTMETA,
        0xAD => 113, // volume mute
        0xAE => 114,
        0xAF => 115,
        0xB0 => 163, // next track
        0xB1 => 165, // previous track
        0xB2 => 166, // stop
        0xB3 => 164, // play / pause
        _ => return None,
    })
}

/// The overlay's own key names as Linux key codes.
pub fn virtual_key(vk: VirtualKey) -> u16 {
    match vk {
        VirtualKey::Enter => KEY_ENTER,
        VirtualKey::Backspace => KEY_BACKSPACE,
        VirtualKey::Tab => KEY_TAB,
        VirtualKey::Escape => KEY_ESC,
        VirtualKey::Space => KEY_SPACE,
        VirtualKey::Shift => KEY_LEFTSHIFT,
        VirtualKey::Ctrl => KEY_LEFTCTRL,
        VirtualKey::Alt => KEY_LEFTALT,
        VirtualKey::Super => KEY_LEFTMETA,
        VirtualKey::ArrowUp => KEY_UP,
        VirtualKey::ArrowDown => KEY_DOWN,
        VirtualKey::ArrowLeft => KEY_LEFT,
        VirtualKey::ArrowRight => KEY_RIGHT,
        VirtualKey::Home => KEY_HOME,
        VirtualKey::End => KEY_END,
        VirtualKey::Delete => KEY_DELETE,
    }
}

/// Every key code the virtual keyboard declares (UI_SET_KEYBIT): all of
/// the above and the plain scan range, nothing like power or sleep keys.
pub fn supported_keys() -> Vec<u16> {
    let mut v: Vec<u16> = (1..=0x58).collect();
    v.extend([96, 97, 98, 99, 100, 102, 103, 104, 105, 106, 107, 108, 109, 110, 111, 113, 114, 115, 119, 125, 126, 127, 163, 164, 165, 166]);
    v.extend(183..=194);
    v.sort_unstable();
    v.dedup();
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_event_is_the_64_bit_kernel_layout() {
        assert_eq!(std::mem::size_of::<InputEvent>(), EVENT_SIZE);
        assert_eq!(std::mem::align_of::<InputEvent>(), 8);
        let b = InputEvent::new(EV_KEY, 30, 1).to_bytes();
        assert_eq!(b.len(), 24);
        // time (16 bytes of zero), type, code, value.
        assert!(b[..16].iter().all(|&x| x == 0));
        assert_eq!(u16::from_ne_bytes([b[16], b[17]]), EV_KEY);
        assert_eq!(u16::from_ne_bytes([b[18], b[19]]), 30);
        assert_eq!(i32::from_ne_bytes([b[20], b[21], b[22], b[23]]), 1);
    }

    #[test]
    fn a_batch_is_event_then_sync() {
        let b = batch_bytes(&[(KEY_LEFTSHIFT, true), (30, true)]);
        assert_eq!(b.len(), 4 * EVENT_SIZE);
        assert_eq!(u16::from_ne_bytes([b[16], b[17]]), EV_KEY);
        assert_eq!(u16::from_ne_bytes([b[EVENT_SIZE + 16], b[EVENT_SIZE + 17]]), EV_SYN);
        assert_eq!(u16::from_ne_bytes([b[2 * EVENT_SIZE + 18], b[2 * EVENT_SIZE + 19]]), 30);
        let release = batch_bytes(&[(30, false)]);
        assert_eq!(i32::from_ne_bytes(release[20..24].try_into().unwrap()), 0);
    }

    #[test]
    fn ioctl_numbers_match_linux_uinput_h() {
        assert_eq!(UI_DEV_CREATE, 0x5501);
        assert_eq!(UI_DEV_DESTROY, 0x5502);
        assert_eq!(UI_DEV_SETUP, 0x405c_5503);
        assert_eq!(UI_SET_EVBIT, 0x4004_5564);
        assert_eq!(UI_SET_KEYBIT, 0x4004_5565);
        assert_eq!(UI_SET_RELBIT, 0x4004_5566);
        assert_eq!(UI_SET_ABSBIT, 0x4004_5567);
        assert_eq!(UI_ABS_SETUP, 0x401c_5504);
    }

    #[test]
    fn letters_digits_and_space() {
        assert_eq!(char_key('a'), Some((30, false)));
        assert_eq!(char_key('A'), Some((30, true)));
        assert_eq!(char_key('q'), Some((16, false)));
        assert_eq!(char_key('z'), Some((44, false)));
        assert_eq!(char_key('m'), Some((50, false)));
        assert_eq!(char_key('1'), Some((2, false)));
        assert_eq!(char_key('0'), Some((11, false)));
        assert_eq!(char_key(' '), Some((57, false)));
        assert_eq!(char_key('\n'), Some((28, false)));
    }

    #[test]
    fn punctuation_and_shifted_symbols() {
        assert_eq!(char_key('-'), Some((12, false)));
        assert_eq!(char_key('_'), Some((12, true)));
        assert_eq!(char_key('/'), Some((53, false)));
        assert_eq!(char_key('?'), Some((53, true)));
        assert_eq!(char_key('!'), Some((2, true)));
        assert_eq!(char_key('@'), Some((3, true)));
        assert_eq!(char_key(')'), Some((11, true)));
        assert_eq!(char_key('"'), Some((40, true)));
        assert_eq!(char_key('\\'), Some((43, false)));
    }

    #[test]
    fn every_printable_ascii_char_has_a_key_and_they_are_distinct() {
        let mut seen = std::collections::HashSet::new();
        for c in (0x20u8..=0x7e).map(char::from) {
            let k = char_key(c).unwrap_or_else(|| panic!("{c:?} unmapped"));
            assert!(seen.insert(k), "{c:?} collides on {k:?}");
            assert!(supported_keys().contains(&k.0), "{c:?} key not declared");
        }
    }

    #[test]
    fn what_a_us_layout_cannot_type_is_none() {
        for c in ['é', 'ü', 'ß', 'ж', '€', '😀', '\u{7}'] {
            assert_eq!(char_key(c), None, "{c:?}");
        }
    }

    #[test]
    fn key_caps_follow_shift_and_caps_lock() {
        assert_eq!(us_label(30, false, false).as_deref(), Some("a"));
        assert_eq!(us_label(30, true, false).as_deref(), Some("A"));
        assert_eq!(us_label(30, false, true).as_deref(), Some("A"));
        assert_eq!(us_label(30, true, true).as_deref(), Some("a"));
        // Caps Lock leaves digits and symbols alone.
        assert_eq!(us_label(2, false, true).as_deref(), Some("1"));
        assert_eq!(us_label(2, true, false).as_deref(), Some("!"));
        assert_eq!(us_label(12, true, false).as_deref(), Some("_"));
        assert_eq!(us_label(KEY_ENTER, false, false), None);
    }

    #[test]
    fn scan_codes_map_to_linux_keys() {
        // The plain range is the same number.
        assert_eq!(scan_key(0x01, false), Some(KEY_ESC));
        assert_eq!(scan_key(0x1E, false), Some(30)); // A
        assert_eq!(scan_key(0x2A, false), Some(KEY_LEFTSHIFT));
        assert_eq!(scan_key(0x39, false), Some(KEY_SPACE));
        assert_eq!(scan_key(0x58, false), Some(88)); // F12
        assert_eq!(scan_key(0x56, false), Some(86)); // ISO key
        // E0 keys.
        assert_eq!(scan_key(0x38, true), Some(KEY_RIGHTALT));
        assert_eq!(scan_key(0x4B, true), Some(KEY_LEFT));
        assert_eq!(scan_key(0x53, true), Some(KEY_DELETE));
        assert_eq!(scan_key(0x5B, true), Some(KEY_LEFTMETA));
        assert_eq!(scan_key(0x37, true), Some(99));
        assert_eq!(scan_key(0x99, true), None);
        assert_eq!(scan_key(0x00, false), None);
        assert_eq!(scan_key(0x59, false), None);
    }

    #[test]
    fn every_key_the_vr_keyboard_has_is_declared() {
        let keys = supported_keys();
        for scan in (0x01..=0x58).chain([0x56]) {
            assert!(keys.contains(&scan_key(scan, false).unwrap()));
        }
        for scan in [0x37, 0x53, 0x4B, 0x4D, 0x48, 0x50, 0x5B, 0x38] {
            assert!(keys.contains(&scan_key(scan, true).unwrap()), "{scan:#x}");
        }
    }

    #[test]
    fn virtual_keys_map_to_linux_keys() {
        assert_eq!(vk_key(0x41), Some(30));
        assert_eq!(vk_key(0x5A), Some(44));
        assert_eq!(vk_key(0x30), Some(11));
        assert_eq!(vk_key(0x31), Some(2));
        assert_eq!(vk_key(0x70), Some(59)); // F1
        assert_eq!(vk_key(0x79), Some(68)); // F10
        assert_eq!(vk_key(0x7A), Some(87));
        assert_eq!(vk_key(0x7B), Some(88));
        assert_eq!(vk_key(0x7C), Some(183)); // F13
        assert_eq!(vk_key(0x87), Some(194)); // F24
        assert_eq!(vk_key(0xA2), Some(KEY_LEFTCTRL));
        assert_eq!(vk_key(0xA4), Some(KEY_LEFTALT));
        assert_eq!(vk_key(0xA0), Some(KEY_LEFTSHIFT));
        assert_eq!(vk_key(0x5B), Some(KEY_LEFTMETA));
        assert_eq!(vk_key(0xB3), Some(164));
        assert_eq!(vk_key(0x0E), None);
    }

    #[test]
    fn shortcut_strings_reach_declared_keys() {
        let keys = supported_keys();
        for s in ["ctrl+shift+m", "alt+tab", "win+d", "f13", "f24", "media_play_pause", "volume_mute", "ctrl+alt+delete", "shift+pgdn", "ctrl+1"] {
            let sc: crate::Shortcut = s.parse().unwrap();
            let k = vk_key(sc.key.vk()).unwrap_or_else(|| panic!("{s}: main key unmapped"));
            assert!(keys.contains(&k), "{s}");
            for m in sc.mods.vks() {
                assert!(keys.contains(&vk_key(m).unwrap()), "{s}: modifier");
            }
        }
    }

    #[test]
    fn overlay_key_names() {
        assert_eq!(virtual_key(VirtualKey::Enter), 28);
        assert_eq!(virtual_key(VirtualKey::Backspace), 14);
        assert_eq!(virtual_key(VirtualKey::Super), 125);
        assert_eq!(virtual_key(VirtualKey::ArrowDown), 108);
    }

    #[test]
    fn absolute_moves_span_the_whole_range() {
        let b = abs_move_bytes(0.5, 1.0);
        assert_eq!(b.len(), 3 * EVENT_SIZE);
        let value = |i: usize| i32::from_ne_bytes(b[i * EVENT_SIZE + 20..i * EVENT_SIZE + 24].try_into().unwrap());
        assert_eq!(value(0), 32768);
        assert_eq!(value(1), ABS_RANGE);
        // Out of range clamps instead of wrapping.
        let b = abs_move_bytes(-1.0, 2.0);
        let value = |i: usize| i32::from_ne_bytes(b[i * EVENT_SIZE + 20..i * EVENT_SIZE + 24].try_into().unwrap());
        assert_eq!((value(0), value(1)), (0, ABS_RANGE));
    }

    #[test]
    fn small_wheel_deltas_add_up_to_notches() {
        let mut rest = 0;
        assert_eq!(take_notches(&mut rest, 50), 0);
        assert_eq!(take_notches(&mut rest, 50), 0);
        assert_eq!(take_notches(&mut rest, 50), 1);
        assert_eq!(rest, 30);
        assert_eq!(take_notches(&mut rest, -150), -1);
        assert_eq!(rest, 0);
        assert_eq!(take_notches(&mut rest, 240), 2);
        let b = wheel_bytes(-2, true);
        assert_eq!(u16::from_ne_bytes(b[18..20].try_into().unwrap()), REL_HWHEEL);
        assert_eq!(i32::from_ne_bytes(b[20..24].try_into().unwrap()), -2);
    }
}
