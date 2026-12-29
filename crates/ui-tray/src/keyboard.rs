//! Windows: a shortcut's key by what the keyboard in use has on it, not by
//! its place on an English one.
#![cfg(windows)]
#![allow(unsafe_code)]

use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyboardLayout, HKL, MAPVK_VK_TO_CHAR, MAPVK_VK_TO_VSC, MAPVK_VSC_TO_VK, MapVirtualKeyExW,
    ToUnicodeEx, VK_CONTROL, VK_MENU, VK_SHIFT, VkKeyScanExW,
};

use crate::shortcut::{KEYS, Shortcut};

/// The keys that type characters, by what an English keyboard has on them,
/// from each of these scan codes on.
const PLACES: [(u32, &str); 4] = [
    (0x02, "1234567890-="),
    (0x10, "QWERTYUIOP[]"),
    (0x1E, "ASDFGHJKL;'`"),
    (0x2B, "\\ZXCVBNM,./"),
];

fn scan_code(english: &str) -> Option<u32> {
    PLACES
        .iter()
        .find_map(|(first, keys)| Some(first + keys.find(english)? as u32))
}

fn in_use() -> HKL {
    // SAFETY: plain call; 0 is this thread.
    unsafe { GetKeyboardLayout(0) }
}

fn mapped(code: u32, how: u32) -> u32 {
    // SAFETY: takes numbers and a layout the system gave.
    unsafe { MapVirtualKeyExW(code, how, in_use()) }
}

/// What the key that has `english` on an English keyboard has on the one in
/// use; `None` when no shortcut can have that key. A key that types nothing
/// is the same on both.
pub fn name_here(english: &str) -> Option<&'static str> {
    let known = |name: &str| KEYS.iter().copied().find(|k| *k == name);
    let Some(place) = scan_code(english) else {
        return known(english);
    };
    let key = mapped(place, MAPVK_VSC_TO_VK);
    // Letters and digits have the number of their character, also where the
    // digits need Shift or the letters are not Latin.
    let c = match u8::try_from(key) {
        Ok(k) if k.is_ascii_uppercase() || k.is_ascii_digit() => u32::from(k),
        // The highest bit marks an accent that waits for its letter.
        _ => mapped(key, MAPVK_VK_TO_CHAR) & 0xFFFF,
    };
    known(char::from_u32(c)?.to_string().as_str())
}

/// Windows' number for the key that types this character without another
/// key held.
pub fn key_here(name: &str) -> Option<u16> {
    let mut chars = name.chars();
    let (Some(c), None) = (chars.next(), chars.next()) else {
        return None;
    };
    if c.is_ascii_uppercase() || c.is_ascii_digit() {
        return Some(c as u16);
    }
    // SAFETY: takes a character and a layout the system gave.
    let found = unsafe { VkKeyScanExW(u16::try_from(u32::from(c)).ok()?, in_use()) };
    let [key, held] = found.to_le_bytes();
    (held == 0).then_some(u16::from(key))
}

/// The character the shortcut also types: Windows takes Ctrl+Alt and AltGr
/// for the same.
pub fn also_types(shortcut: Shortcut) -> Option<String> {
    if !(shortcut.ctrl && shortcut.alt) {
        return None;
    }
    let key = u32::from(key_here(shortcut.key)?);
    let mut held = [0u8; 256];
    held[usize::from(VK_CONTROL)] = 0x80;
    held[usize::from(VK_MENU)] = 0x80;
    if shortcut.shift {
        held[usize::from(VK_SHIFT)] = 0x80;
    }
    /// Leaves an accent typed just before as it is.
    const CHANGES_NOTHING: u32 = 1 << 2;
    let mut typed = [0u16; 8];
    // SAFETY: the keys and the buffer are as long as said and live through
    // the call.
    let count = unsafe {
        ToUnicodeEx(
            key,
            mapped(key, MAPVK_VK_TO_VSC),
            held.as_ptr(),
            typed.as_mut_ptr(),
            typed.len() as i32,
            CHANGES_NOTHING,
            in_use(),
        )
    };
    // Below zero: an accent that waits for its letter.
    let count = if count < 0 { 1 } else { count as usize };
    let text = String::from_utf16_lossy(typed.get(..count)?);
    (!text.is_empty() && !text.contains(char::is_control)).then_some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_character_key_has_its_place() {
        assert_eq!(scan_code("1"), Some(0x02));
        assert_eq!(scan_code("P"), Some(0x19));
        assert_eq!(scan_code("`"), Some(0x29));
        assert_eq!(scan_code("/"), Some(0x35));
        assert_eq!(scan_code("F5"), None);
    }

    #[test]
    fn a_key_is_named_and_registered_as_the_same_key() {
        assert_eq!(name_here("F5"), Some("F5"));
        assert_eq!(name_here("Escape"), None);
        for (_, keys) in PLACES {
            for english in keys.chars().map(|c| c.to_string()) {
                let Some(name) = name_here(&english) else {
                    continue;
                };
                let place = scan_code(&english).unwrap();
                let key = mapped(place, MAPVK_VSC_TO_VK);
                assert_eq!(key_here(name).map(u32::from), Some(key), "{english}");
            }
        }
        let s = |ctrl, alt| Shortcut {
            ctrl,
            alt,
            shift: false,
            key: "E",
        };
        assert_eq!(also_types(s(true, false)), None);
        assert_eq!(also_types(s(false, true)), None);
    }
}
