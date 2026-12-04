//! Physical-keyboard emulation: keys are hardware **scan codes**, so the
//! OS applies the user's real layout (dead keys, AltGr, IME) exactly as
//! for a USB keyboard. Key-cap labels are asked of that same layout via
//! `ToUnicodeEx`, against the *foreground* window's HKL — the layout the
//! keystrokes will actually be interpreted with.

use anyhow::Result;

/// A physical key position: Set-1 scan code + E0 "extended" prefix.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct ScanKey {
    pub scan: u16,
    pub ext: bool,
}

impl ScanKey {
    pub const fn new(scan: u16) -> Self {
        Self { scan, ext: false }
    }
    pub const fn ext(scan: u16) -> Self {
        Self { scan, ext: true }
    }
}

/// Modifier state used when asking the layout for a key's label.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct LabelMods {
    pub shift: bool,
    pub altgr: bool,
    pub caps: bool,
}

#[cfg(windows)]
mod imp {
    use super::{LabelMods, ScanKey};
    use anyhow::{anyhow, Result};
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetKeyState, GetKeyboardLayout, MapVirtualKeyExW, SendInput, ToUnicodeEx, INPUT, INPUT_0, INPUT_KEYBOARD,
        KEYBDINPUT, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, MAPVK_VSC_TO_VK_EX, VIRTUAL_KEY,
    };
    use windows::Win32::UI::TextServices::HKL;
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

    pub fn send_scan(k: ScanKey, down: bool) -> Result<()> {
        let mut flags = KEYEVENTF_SCANCODE;
        if k.ext {
            flags |= KEYEVENTF_EXTENDEDKEY;
        }
        if !down {
            flags |= KEYEVENTF_KEYUP;
        }
        let input = INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT { wVk: VIRTUAL_KEY(0), wScan: k.scan, dwFlags: flags, time: 0, dwExtraInfo: 0 },
            },
        };
        let n = unsafe { SendInput(&[input], std::mem::size_of::<INPUT>() as i32) };
        if n != 1 {
            return Err(anyhow!("SendInput rejected scan code {:#x}", k.scan));
        }
        Ok(())
    }

    /// Every layout Windows has loaded, including ones the user never
    /// added (a UK system locale loads en-GB layouts behind your back).
    fn loaded_layouts() -> Vec<isize> {
        use windows::Win32::UI::Input::KeyboardAndMouse::GetKeyboardLayoutList;
        // SAFETY: count first, then a buffer of that size.
        unsafe {
            let n = GetKeyboardLayoutList(None).max(0) as usize;
            let mut v = vec![HKL::default(); n];
            let got = GetKeyboardLayoutList(Some(&mut v)).max(0) as usize;
            v.truncate(got);
            v.into_iter().map(|h| h.0).collect()
        }
    }

    fn reg_sz(key: &str, name: &str) -> Option<String> {
        use windows::core::HSTRING;
        use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_SZ};
        let mut buf = [0u16; 64];
        let mut len = std::mem::size_of_val(&buf) as u32;
        // SAFETY: buffer and its byte length.
        let r = unsafe {
            RegGetValueW(HKEY_CURRENT_USER, &HSTRING::from(key), &HSTRING::from(name), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr().cast()), Some(&mut len))
        };
        if r.is_err() {
            return None;
        }
        let n = (len as usize / 2).saturating_sub(1).min(buf.len());
        Some(String::from_utf16_lossy(&buf[..n]))
    }

    /// The layouts the user added in Settings (`Keyboard Layout\Preload`,
    /// with `Substitutes`), as KLIDs like 0x00000409 / 0x00010405.
    fn user_klids() -> Vec<u32> {
        (1..=32)
            .map_while(|i| reg_sz(r"Keyboard Layout\Preload", &i.to_string()))
            .filter_map(|k| {
                let k = reg_sz(r"Keyboard Layout\Substitutes", &k).unwrap_or(k);
                u32::from_str_radix(k.trim(), 16).ok()
            })
            .collect()
    }

    /// The loaded layouts the user actually set up (all of them if the
    /// list can't be read).
    fn user_layouts() -> Vec<isize> {
        let loaded = loaded_layouts();
        let klids = user_klids();
        let mine: Vec<isize> = loaded.iter().copied().filter(|h| super::is_user_layout(*h, &klids)).collect();
        if mine.is_empty() {
            loaded
        } else {
            mine
        }
    }

    pub fn layout_count() -> usize {
        user_layouts().len()
    }

    fn switch_to(hkl: isize) -> bool {
        use windows::Win32::Foundation::{LPARAM, WPARAM};
        use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_INPUTLANGCHANGEREQUEST};
        // SAFETY: posting a standard message to the foreground window.
        unsafe { PostMessageW(GetForegroundWindow(), WM_INPUTLANGCHANGEREQUEST, WPARAM(0), LPARAM(hkl)).is_ok() }
    }

    /// Ask the focused window to switch to the user's next layout,
    /// skipping layouts Windows loaded on its own.
    pub fn next_layout() -> bool {
        let mine = user_layouts();
        let cur = foreground_layout();
        let next = match mine.iter().position(|h| *h == cur) {
            Some(i) => mine[(i + 1) % mine.len()],
            None => match mine.first() {
                Some(h) => *h,
                None => return false,
            },
        };
        switch_to(next)
    }

    /// If the focused window is on a layout the user never added (e.g.
    /// en-GB from a UK system locale), move it to the user's first one.
    /// Returns the layout keys will now type with.
    pub fn ensure_user_layout() -> isize {
        let cur = foreground_layout();
        let mine = user_layouts();
        if mine.contains(&cur) {
            return cur;
        }
        match mine.first() {
            Some(&h) => {
                switch_to(h);
                h
            }
            None => cur,
        }
    }

    /// Short name of a layout's language, e.g. "en-US", "de-DE".
    pub fn layout_name(hkl: isize) -> String {
        use windows::Win32::Globalization::LCIDToLocaleName;
        let lcid = (hkl as usize & 0xFFFF) as u32;
        let mut buf = [0u16; 85];
        // SAFETY: buffer sized to LOCALE_NAME_MAX_LENGTH.
        let n = unsafe { LCIDToLocaleName(lcid, Some(&mut buf), 0) };
        if n <= 1 {
            return format!("{lcid:04x}");
        }
        String::from_utf16_lossy(&buf[..n as usize - 1])
    }

    /// The layout of whatever window keystrokes will land in.
    pub fn foreground_layout() -> isize {
        unsafe {
            let tid = GetWindowThreadProcessId(GetForegroundWindow(), None);
            GetKeyboardLayout(tid).0
        }
    }

    pub fn caps_lock_on() -> bool {
        unsafe { GetKeyState(0x14) & 1 != 0 }
    }

    pub fn num_lock_on() -> bool {
        unsafe { GetKeyState(0x90) & 1 != 0 }
    }

    pub fn key_label(k: ScanKey, m: LabelMods, hkl: isize) -> Option<String> {
        unsafe {
            let hkl = HKL(hkl);
            let code = u32::from(k.scan) | if k.ext { 0xE000 } else { 0 };
            let vk = MapVirtualKeyExW(code, MAPVK_VSC_TO_VK_EX, hkl);
            if vk == 0 {
                return None;
            }
            let mut state = [0u8; 256];
            if m.shift {
                state[0x10] = 0x80; // VK_SHIFT
            }
            if m.caps {
                state[0x14] = 0x01; // VK_CAPITAL toggled
            }
            if m.altgr {
                state[0x11] = 0x80; // VK_CONTROL
                state[0x12] = 0x80; // VK_MENU
            }
            let mut buf = [0u16; 8];
            // Flag 0x4: don't mutate the kernel's dead-key state while
            // probing (Windows 10 1607+), so labelling never eats a
            // pending accent the user is typing.
            let n = ToUnicodeEx(vk, code, &state, &mut buf, 0x4, hkl);
            let len = match n {
                0 => return None,
                n if n < 0 => 1, // dead key: the accent char is in buf[0]
                n => n as usize,
            };
            let s = String::from_utf16_lossy(&buf[..len.min(buf.len())]);
            // Control characters (Tab, Enter…) aren't printable labels.
            (!s.chars().any(char::is_control)).then_some(s)
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use super::{LabelMods, ScanKey};
    use anyhow::Result;
    /// Linux: a key on the uinput keyboard. Other platforms: nothing yet.
    pub fn send_scan(k: ScanKey, down: bool) -> Result<()> {
        crate::uinput::send_scan(k.scan, k.ext, down)
    }
    pub fn foreground_layout() -> isize {
        0
    }
    pub fn layout_count() -> usize {
        1
    }
    pub fn next_layout() -> bool {
        false
    }
    pub fn ensure_user_layout() -> isize {
        0
    }
    pub fn layout_name(_hkl: isize) -> String {
        String::new()
    }
    pub fn caps_lock_on() -> bool {
        crate::uinput::caps_lock_on()
    }
    /// Not tracked on Linux (the desktop owns the LED state).
    pub fn num_lock_on() -> bool {
        false
    }
    /// The keys are typed through a US layout, so that is what they say.
    pub fn key_label(k: ScanKey, m: LabelMods, _hkl: isize) -> Option<String> {
        if m.altgr {
            return None;
        }
        let code = crate::evdev::scan_key(k.scan, k.ext)?;
        crate::evdev::us_label(code, m.shift, m.caps)
    }
}

/// Press or release a physical key.
pub fn send_scan(k: ScanKey, down: bool) -> Result<()> {
    imp::send_scan(k, down)
}

/// HKL (as an integer) of the foreground window's keyboard layout.
pub fn foreground_layout() -> isize {
    imp::foreground_layout()
}

/// How many keyboard layouts (input languages) are installed.
pub fn layout_count() -> usize {
    imp::layout_count()
}

/// Switch the focused window to the user's next layout.
pub fn next_layout() -> bool {
    imp::next_layout()
}

/// Keep the focused window off layouts the user never added; returns the
/// layout typing will use.
pub fn ensure_user_layout() -> isize {
    imp::ensure_user_layout()
}

/// Is `hkl` one of the user's layouts (`klids` from `Keyboard
/// Layout\Preload`)? The HKL's low word is the language; the high word
/// is the layout: the KLID's low word for a plain layout, 0xFxxx for a
/// variant (KLID 0x0001_0405 = Czech QWERTY). 0x0409_0809 (US language,
/// UK keys) and 0x0809_0809 (en-GB) aren't the user's on a US + Czech
/// setup, even though Windows loaded them.
pub fn is_user_layout(hkl: isize, klids: &[u32]) -> bool {
    let lang = (hkl as usize & 0xFFFF) as u32;
    let dev = ((hkl as usize >> 16) & 0xFFFF) as u32;
    klids.iter().any(|&k| {
        (k & 0xFFFF) == lang
            && if k >> 16 == 0 {
                dev == (k & 0xFFFF)
            } else {
                dev & 0xF000 == 0xF000
            }
    })
}

/// "en-US", "de-DE", … for a layout handle.
pub fn layout_name(hkl: isize) -> String {
    imp::layout_name(hkl)
}

pub fn caps_lock_on() -> bool {
    imp::caps_lock_on()
}

pub fn num_lock_on() -> bool {
    imp::num_lock_on()
}

/// What this key produces under `mods` in layout `hkl`, if printable.
pub fn key_label(k: ScanKey, mods: LabelMods, hkl: isize) -> Option<String> {
    imp::key_label(k, mods, hkl)
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    /// Reads (never types) the live layout: Q's scan code should label
    /// as a letter in every Latin layout, and Shift should change it.
    #[test]
    #[ignore]
    fn live_layout_labels() {
        let hkl = foreground_layout();
        let lo = key_label(ScanKey::new(0x10), LabelMods::default(), hkl);
        let hi = key_label(ScanKey::new(0x10), LabelMods { shift: true, ..Default::default() }, hkl);
        println!("hkl={hkl:#x} Q-key: {lo:?} / {hi:?}; 2-key shifted: {:?}",
            key_label(ScanKey::new(0x03), LabelMods { shift: true, ..Default::default() }, hkl));
        assert!(lo.is_some() && lo != hi);
    }
}

#[cfg(test)]
mod layout_tests {
    use super::is_user_layout;

    #[test]
    fn layouts_windows_loaded_by_itself_are_not_the_users() {
        // Tester: Settings has US + Czech (QWERTY); a UK system locale
        // loaded two en-GB layouts too.
        let klids = [0x0000_0409, 0x0001_0405];
        assert!(is_user_layout(0x0409_0409, &klids), "US");
        assert!(is_user_layout(0xFFFF_FFFF_F005_0405_u64 as isize, &klids), "Czech QWERTY (variant)");
        assert!(!is_user_layout(0x0409_0809, &klids), "US language, UK keys");
        assert!(!is_user_layout(0x0809_0809, &klids), "en-GB");
    }
}
