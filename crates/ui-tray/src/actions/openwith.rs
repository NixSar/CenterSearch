//! Open with on Linux, read from the freedesktop files as text: a file's
//! type from `globs2`, the programs from their `.desktop` files, the
//! user's choices from `mimeapps.list`, and a program's command line from
//! its Exec line. Plain text in, plain values out, so it is tested on every
//! system.

use std::collections::HashMap;

/// A file's type by its name: the matching pattern of the highest weight,
/// among equals a case-sensitive one, then the longest. Patterns are
/// `*.ext` or whole names.
pub fn mime_for(globs2: &str, name: &str) -> Option<String> {
    let lower = name.to_lowercase();
    let mut best: Option<((u32, bool, usize), &str)> = None;
    for line in globs2.lines() {
        if line.starts_with('#') {
            continue;
        }
        let mut f = line.split(':');
        let (Some(weight), Some(mime), Some(pattern)) = (f.next(), f.next(), f.next()) else {
            continue;
        };
        let Ok(weight) = weight.parse::<u32>() else {
            continue;
        };
        let case_sensitive = f.any(|flag| flag == "cs");
        let matches = match pattern.strip_prefix('*') {
            Some(tail) if !tail.contains(['*', '?', '[']) => {
                if case_sensitive {
                    name.ends_with(tail)
                } else {
                    lower.ends_with(&tail.to_lowercase())
                }
            }
            Some(_) => false,
            None if pattern.contains(['*', '?', '[']) => false,
            None => {
                if case_sensitive {
                    name == pattern
                } else {
                    lower == pattern.to_lowercase()
                }
            }
        };
        let rank = (weight, case_sensitive, pattern.len());
        if matches && best.is_none_or(|(r, _)| rank > r) {
            best = Some((rank, mime));
        }
    }
    best.map(|(_, m)| m.to_owned())
}

/// What a `.desktop` file says, from its `[Desktop Entry]` group.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DesktopEntry {
    pub name: String,
    pub exec: String,
    pub mime_types: Vec<String>,
    /// Not to be listed: NoDisplay, Hidden, or not an application.
    pub hidden: bool,
    /// It runs in a terminal.
    pub terminal: bool,
}

pub fn parse_desktop(text: &str) -> Option<DesktopEntry> {
    let mut in_entry = false;
    let mut e = DesktopEntry::default();
    let mut kind = String::new();
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_entry = line == "[Desktop Entry]";
            continue;
        }
        if !in_entry {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        match key.trim() {
            "Name" => e.name = value.trim().to_owned(),
            "Exec" => e.exec = value.trim().to_owned(),
            "Type" => kind = value.trim().to_owned(),
            "MimeType" => {
                e.mime_types = value
                    .split(';')
                    .map(str::trim)
                    .filter(|m| !m.is_empty())
                    .map(str::to_owned)
                    .collect();
            }
            "Terminal" => e.terminal = value.trim() == "true",
            "NoDisplay" | "Hidden" if value.trim() == "true" => e.hidden = true,
            _ => {}
        }
    }
    if kind != "Application" {
        e.hidden = true;
    }
    (!e.name.is_empty() && !e.exec.is_empty()).then_some(e)
}

/// `mimeapps.list`: by file type, the default program, the programs added
/// and the programs removed, each by desktop file name.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct MimeApps {
    pub default: HashMap<String, Vec<String>>,
    pub added: HashMap<String, Vec<String>>,
    pub removed: HashMap<String, Vec<String>>,
}

pub fn parse_mimeapps(text: &str) -> MimeApps {
    let mut m = MimeApps::default();
    let mut group = "";
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            group = line;
            continue;
        }
        let Some((mime, ids)) = line.split_once('=') else {
            continue;
        };
        let target = match group {
            "[Default Applications]" => &mut m.default,
            "[Added Associations]" => &mut m.added,
            "[Removed Associations]" => &mut m.removed,
            _ => continue,
        };
        target.entry(mime.trim().to_owned()).or_default().extend(
            ids.split(';')
                .map(str::trim)
                .filter(|i| !i.is_empty())
                .map(str::to_owned),
        );
    }
    m
}

/// The desktop file names of the programs for `mime`, in order: the
/// default, the added ones, then those whose `.desktop` file lists the
/// type, by name; none of those removed, none listed twice.
pub fn programs_for_mime(
    mime: &str,
    apps: &MimeApps,
    entries: &[(String, DesktopEntry)],
) -> Vec<String> {
    let removed = apps.removed.get(mime).cloned().unwrap_or_default();
    let mut out: Vec<String> = Vec::new();
    let mut push = |id: &str| {
        if !removed.iter().any(|r| r == id) && !out.iter().any(|o| o == id) {
            out.push(id.to_owned());
        }
    };
    let known = |id: &str| entries.iter().any(|(i, e)| i == id && !e.hidden);
    for id in apps.default.get(mime).into_iter().flatten() {
        if known(id) {
            push(id);
        }
    }
    for id in apps.added.get(mime).into_iter().flatten() {
        if known(id) {
            push(id);
        }
    }
    let mut listing: Vec<&(String, DesktopEntry)> = entries
        .iter()
        .filter(|(_, e)| !e.hidden && e.mime_types.iter().any(|m| m == mime))
        .collect();
    listing.sort_by_key(|(_, e)| e.name.to_lowercase());
    for (id, _) in listing {
        push(id);
    }
    out
}

/// The command lines an Exec line gives for `files` (full paths): one per
/// file for `%f` and `%u`, one for all with `%F` and `%U`; with no file
/// code the files are added at the end, one command per file. `None`:
/// the line cannot be read.
pub fn exec_commands(exec: &str, files: &[String]) -> Option<Vec<Vec<String>>> {
    let words = exec_words(exec)?;
    let single = words.iter().any(|w| w == "%f" || w == "%u");
    let all = words.iter().any(|w| w == "%F" || w == "%U");
    let fill = |files: &[String]| -> Vec<String> {
        let mut out = Vec::new();
        for w in &words {
            match w.as_str() {
                "%f" | "%F" => out.extend(files.iter().cloned()),
                "%u" | "%U" => out.extend(files.iter().map(|f| file_uri(f))),
                // Icons, names and the desktop file are left out.
                "%i" | "%c" | "%k" => {}
                _ => {
                    // Field codes inside a word: %% is a percent sign, any
                    // other is dropped.
                    let mut s = String::new();
                    let mut chars = w.chars();
                    while let Some(c) = chars.next() {
                        if c == '%' {
                            if chars.next() == Some('%') {
                                s.push('%');
                            }
                        } else {
                            s.push(c);
                        }
                    }
                    if !s.is_empty() {
                        out.push(s);
                    }
                }
            }
        }
        out
    };
    let commands = if all {
        vec![fill(files)]
    } else if single {
        files
            .iter()
            .map(|f| fill(std::slice::from_ref(f)))
            .collect()
    } else {
        files
            .iter()
            .map(|f| {
                let mut c = fill(&[]);
                c.push(f.clone());
                c
            })
            .collect()
    };
    (commands.iter().all(|c| !c.is_empty())).then_some(commands)
}

/// The words of an Exec line: split at spaces, a word in double quotes
/// kept whole, `\"`, `` \` ``, `\$` and `\\` inside quotes read as the
/// character.
fn exec_words(exec: &str) -> Option<Vec<String>> {
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut started = false;
    let mut chars = exec.chars();
    while let Some(c) = chars.next() {
        match c {
            ' ' | '\t' => {
                if started {
                    words.push(std::mem::take(&mut cur));
                    started = false;
                }
            }
            '"' => {
                started = true;
                loop {
                    match chars.next()? {
                        '"' => break,
                        '\\' => cur.push(chars.next()?),
                        other => cur.push(other),
                    }
                }
            }
            other => {
                started = true;
                cur.push(other);
            }
        }
    }
    if started {
        words.push(cur);
    }
    (!words.is_empty()).then_some(words)
}

/// `file://` and the path, its bytes outside the unreserved ones and `/`
/// written as `%XX`.
pub fn file_uri(path: &str) -> String {
    let mut out = String::from("file://");
    for b in path.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~/".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const GLOBS: &str = "# globs2\n\
        50:text/plain:*.txt\n\
        50:text/x-csrc:*.c\n\
        50:text/x-c++src:*.C:cs\n\
        55:application/x-tar:*.tar\n\
        60:application/x-compressed-tar:*.tar.gz\n\
        50:text/x-makefile:Makefile:cs\n";

    #[test]
    fn a_files_type_by_its_name() {
        assert_eq!(mime_for(GLOBS, "notes.TXT").as_deref(), Some("text/plain"));
        assert_eq!(
            mime_for(GLOBS, "a.tar.gz").as_deref(),
            Some("application/x-compressed-tar")
        );
        assert_eq!(mime_for(GLOBS, "x.c").as_deref(), Some("text/x-csrc"));
        assert_eq!(mime_for(GLOBS, "x.C").as_deref(), Some("text/x-c++src"));
        assert_eq!(
            mime_for(GLOBS, "Makefile").as_deref(),
            Some("text/x-makefile")
        );
        assert_eq!(mime_for(GLOBS, "makefile"), None);
        assert_eq!(mime_for(GLOBS, "photo.jpg"), None);
    }

    const KATE: &str = "[Desktop Entry]\nType=Application\nName=Kate\n\
        Exec=kate -b %U\nMimeType=text/plain;text/x-csrc;\n\
        [Desktop Action new]\nName=New window\nExec=kate -n\n";

    #[test]
    fn a_desktop_file_read() {
        let e = parse_desktop(KATE).unwrap();
        assert_eq!(e.name, "Kate");
        assert_eq!(e.exec, "kate -b %U");
        assert_eq!(e.mime_types, ["text/plain", "text/x-csrc"]);
        assert!(!e.hidden && !e.terminal);
        let vim = "[Desktop Entry]\nType=Application\nName=Vim\nExec=vim %F\nTerminal=true\n";
        assert!(parse_desktop(vim).unwrap().terminal);
        let hidden =
            parse_desktop("[Desktop Entry]\nType=Application\nName=X\nExec=x\nNoDisplay=true\n");
        assert!(hidden.unwrap().hidden);
        assert!(
            parse_desktop("[Desktop Entry]\nType=Link\nName=X\nExec=x\n")
                .unwrap()
                .hidden
        );
        assert_eq!(parse_desktop("[Desktop Entry]\nName=X\n"), None);
    }

    #[test]
    fn programs_in_the_users_order() {
        let entry = |name: &str, mimes: &[&str]| DesktopEntry {
            name: name.into(),
            exec: "x".into(),
            mime_types: mimes.iter().map(|m| m.to_string()).collect(),
            hidden: false,
            terminal: false,
        };
        let entries = vec![
            (
                "org.kde.kate.desktop".to_string(),
                entry("Kate", &["text/plain"]),
            ),
            ("vim.desktop".to_string(), entry("Vim", &["text/plain"])),
            ("emacs.desktop".to_string(), entry("Emacs", &["text/plain"])),
            ("gimp.desktop".to_string(), entry("GIMP", &["image/png"])),
            ("mine.desktop".to_string(), entry("Mine", &[])),
        ];
        let apps = parse_mimeapps(
            "[Default Applications]\ntext/plain=vim.desktop;\n\
             [Added Associations]\ntext/plain=mine.desktop;gone.desktop;\n\
             [Removed Associations]\ntext/plain=emacs.desktop;\n",
        );
        assert_eq!(
            programs_for_mime("text/plain", &apps, &entries),
            ["vim.desktop", "mine.desktop", "org.kde.kate.desktop"]
        );
        assert_eq!(
            programs_for_mime("image/png", &apps, &entries),
            ["gimp.desktop"]
        );
    }

    #[test]
    fn exec_lines_filled_with_the_files() {
        let files = vec!["/a b/x.txt".to_string(), "/c/y.txt".to_string()];
        assert_eq!(
            exec_commands("kate -b %U", &files).unwrap(),
            [vec![
                "kate".to_string(),
                "-b".into(),
                "file:///a%20b/x.txt".into(),
                "file:///c/y.txt".into()
            ]]
        );
        assert_eq!(
            exec_commands("\"/opt/my app/run\" --open %f", &files).unwrap(),
            [
                vec![
                    "/opt/my app/run".to_string(),
                    "--open".into(),
                    "/a b/x.txt".into()
                ],
                vec![
                    "/opt/my app/run".to_string(),
                    "--open".into(),
                    "/c/y.txt".into()
                ]
            ]
        );
        assert_eq!(
            exec_commands("vlc --name 100%% %i", &files[..1]).unwrap(),
            [vec![
                "vlc".to_string(),
                "--name".into(),
                "100%".into(),
                "/a b/x.txt".into()
            ]]
        );
        assert_eq!(exec_commands("broken \"quote", &files), None);
    }
}
