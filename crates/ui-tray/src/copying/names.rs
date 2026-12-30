//! The names copies get here, and which files are not opened. The names come
//! from another computer, so nothing about them is taken for granted.

/// The longest name: Windows counts UTF-16 units, Linux bytes.
const LONGEST: usize = 255;

/// Endings of files that run something when they are opened.
const RUNS: &[&str] = &[
    "accda",
    "accdb",
    "accde",
    "accdr",
    "ade",
    "adp",
    "appimage",
    "application",
    "appinstaller",
    "appref-ms",
    "appx",
    "appxbundle",
    "bash",
    "bat",
    "bin",
    "chm",
    "cmd",
    "com",
    "command",
    "cpl",
    "csh",
    "deb",
    "deskthemepack",
    "desktop",
    "diagcab",
    "dll",
    "exe",
    "fish",
    "flatpak",
    "flatpakref",
    "gadget",
    "hlp",
    "hta",
    "inf",
    "ins",
    "isp",
    "jar",
    "jnlp",
    "js",
    "jse",
    "ksh",
    "library-ms",
    "lnk",
    "mda",
    "mdb",
    "mde",
    "mjs",
    "msc",
    "msi",
    "msix",
    "msixbundle",
    "msp",
    "mst",
    "msu",
    "pif",
    "pl",
    "ps1",
    "ps1xml",
    "psd1",
    "psm1",
    "py",
    "pyc",
    "pyo",
    "pyw",
    "pyz",
    "pyzw",
    "rb",
    "rbw",
    "rdp",
    "reg",
    "rpm",
    "run",
    "scf",
    "scr",
    "sct",
    "search-ms",
    "searchconnector-ms",
    "settingcontent-ms",
    "sh",
    "shb",
    "snap",
    "so",
    "sys",
    "theme",
    "themepack",
    "url",
    "vb",
    "vbe",
    "vbs",
    "vsto",
    "website",
    "wsb",
    "wsc",
    "wsf",
    "wsh",
    "xbap",
    "xll",
    "zsh",
];

/// Whether a file of this name runs something when it is opened.
pub fn is_program(name: &str) -> bool {
    let name = safe_name(name);
    name.rsplit_once('.')
        .is_some_and(|(_, ending)| RUNS.contains(&ending.to_ascii_lowercase().as_str()))
}

/// Whether a file with this beginning is a program or a script, whatever
/// its name says.
pub fn starts_as_program(bytes: &[u8]) -> bool {
    [&b"MZ"[..], b"\x7fELF", b"#!"]
        .iter()
        .any(|start| bytes.starts_with(start))
}

/// The name a copy gets on this system.
pub fn safe_name(name: &str) -> String {
    safe_name_for(name, cfg!(windows))
}

fn safe_name_for(name: &str, windows: bool) -> String {
    let allowed = |c: char| {
        let taken = if windows {
            matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
        } else {
            c == '/'
        };
        // The last ones turn the reading direction: a name would read as
        // another one than it is.
        !(taken
            || c.is_control()
            || matches!(c, '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'))
    };
    let mut name: String = name
        .chars()
        .map(|c| if allowed(c) { c } else { '_' })
        .collect();
    if windows {
        // Windows leaves these out itself.
        name.truncate(name.trim_end_matches(['.', ' ']).len());
        if is_device(&name) {
            name.insert(0, '_');
        }
    }
    match name.as_str() {
        "" | "." | ".." => "_".to_owned(),
        _ => fitted(&name, "", windows),
    }
}

/// Whether Windows takes the name for a device, with any ending.
fn is_device(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or_default().trim_end();
    let stem = stem.to_uppercase();
    if matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return true;
    }
    let digit = stem.strip_prefix("COM").or(stem.strip_prefix("LPT"));
    digit.is_some_and(|d| {
        let mut d = d.chars();
        let one = d.next();
        d.next().is_none() && matches!(one, Some('0'..='9' | '\u{B9}' | '\u{B2}' | '\u{B3}'))
    })
}

/// The name of the `n`th file that would have the same one: "plan (2).txt".
pub fn numbered(name: &str, n: u32) -> String {
    if n < 2 {
        return name.to_owned();
    }
    fitted(name, &format!(" ({n})"), cfg!(windows))
}

/// `name` with `number` before its ending, the part before it cut to what a
/// name may hold.
fn fitted(name: &str, number: &str, windows: bool) -> String {
    let long = |text: &str| {
        if windows {
            text.encode_utf16().count()
        } else {
            text.len()
        }
    };
    let (stem, ending) = match name.rfind('.') {
        // An ending as long as a name is none.
        Some(at) if at > 0 && long(&name[at..]) <= 32 => name.split_at(at),
        _ => (name, ""),
    };
    let room = LONGEST - long(number) - long(ending);
    let mut stem = stem.to_owned();
    while long(&stem) > room {
        stem.pop();
    }
    format!("{stem}{number}{ending}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_holds_no_path_and_nothing_windows_does_not_take() {
        for (given, windows, linux) in [
            ("plan.txt", "plan.txt", "plan.txt"),
            ("../../plan.txt", ".._.._plan.txt", ".._.._plan.txt"),
            (r"..\plan.txt", ".._plan.txt", r"..\plan.txt"),
            (r"C:\plan", "C__plan", r"C:\plan"),
            ("a.txt:b.exe", "a.txt_b.exe", "a.txt:b.exe"),
            ("a\0b\nc", "a_b_c", "a_b_c"),
            ("plan.exe. .", "plan.exe", "plan.exe. ."),
            ("..", "_", "_"),
            (".", "_", "_"),
            ("", "_", "_"),
            ("con", "_con", "con"),
            ("NUL.txt", "_NUL.txt", "NUL.txt"),
            ("com1 .log", "_com1 .log", "com1 .log"),
            ("common.log", "common.log", "common.log"),
            ("a\u{202E}txt.exe", "a_txt.exe", "a_txt.exe"),
        ] {
            assert_eq!(safe_name_for(given, true), windows, "{given:?}");
            assert_eq!(safe_name_for(given, false), linux, "{given:?}");
        }
    }

    #[test]
    fn a_long_name_is_cut_before_its_ending() {
        let given = format!("{}.txt", "ž".repeat(400));
        let windows = safe_name_for(&given, true);
        assert_eq!(windows.encode_utf16().count(), 255);
        assert!(windows.ends_with("ž.txt"));
        let linux = safe_name_for(&given, false);
        assert!(linux.len() <= 255 && linux.ends_with("ž.txt"));
        let second = numbered(&windows, 2);
        assert!(second.ends_with("ž (2).txt"));
        assert!(second.encode_utf16().count() <= 255);
    }

    #[test]
    fn the_number_goes_before_the_ending() {
        assert_eq!(numbered("plan.txt", 1), "plan.txt");
        assert_eq!(numbered("plan.txt", 2), "plan (2).txt");
        assert_eq!(numbered("plan", 3), "plan (3)");
        assert_eq!(numbered(".profile", 2), ".profile (2)");
    }

    #[test]
    fn programs_are_known_by_name_and_by_their_beginning() {
        for name in ["a.exe", "A.EXE", "a.pdf.Lnk", "a.sh", "a.desktop"] {
            assert!(is_program(name), "{name}");
        }
        // Their beginning does not tell what they are.
        for name in [
            "a.pyzw",
            "a.rbw",
            "a.wsb",
            "a.searchConnector-ms",
            "a.accde",
        ] {
            assert!(is_program(name), "{name}");
        }
        for name in ["a.pdf", "exe", "a.exe.txt", "a"] {
            assert!(!is_program(name), "{name}");
        }
        assert_eq!(is_program("a.exe. "), cfg!(windows));
        assert!(starts_as_program(b"MZ\x90"));
        assert!(starts_as_program(b"#!/bin/sh"));
        assert!(starts_as_program(b"\x7fELF\x02"));
        assert!(!starts_as_program(b"%PDF-1.7"));
        assert!(!starts_as_program(b""));
    }
}
