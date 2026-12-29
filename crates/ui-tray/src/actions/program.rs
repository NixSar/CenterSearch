//! The programs and scripts of custom actions: finding one by its name,
//! what a script is run with, and reading the program out of a command
//! kept as one line.

use std::path::Path;

use super::custom::{PLACEHOLDERS, Shell, Step};

/// Commands `cmd` has built in: there is no file to find.
const CMD_WORDS: [&str; 34] = [
    "assoc", "break", "call", "cd", "chdir", "copy", "date", "del", "dir", "echo", "erase", "exit",
    "for", "ftype", "if", "md", "mkdir", "mklink", "move", "path", "pause", "popd", "pushd", "rd",
    "rem", "ren", "rename", "rmdir", "set", "start", "time", "type", "ver", "vol",
];

/// What a look for a program gave.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Found {
    /// The full path; the text as given when there is none.
    pub program: String,
    /// What it is run with, see [`run_with`].
    pub with: Vec<String>,
    pub warning: Option<String>,
}

/// `text` without the quotes around it, as Explorer's "Copy as path" gives.
pub fn unquoted(text: &str) -> &str {
    let text = text.trim();
    ['"', '\'']
        .iter()
        .find_map(|q| text.strip_prefix(*q)?.strip_suffix(*q))
        .filter(|inside| !inside.is_empty())
        .unwrap_or(text)
}

/// Looks for the program: a short name where the system finds programs, a
/// full path at its place. Asks the disk: not for the window's thread.
pub fn find(text: &str) -> Found {
    let given = unquoted(text);
    let as_given = |warning: Option<String>| Found {
        program: given.to_owned(),
        with: run_with(given),
        warning,
    };
    if given.is_empty() {
        return Found::default();
    }
    // `cmd` takes its own words before any file of that name.
    if cfg!(windows) && CMD_WORDS.contains(&given.to_lowercase().as_str()) {
        return as_given(None);
    }
    let path = match system::full_path(given) {
        Some(path) => path,
        None => {
            return as_given(Some(format!(
                "\"{given}\" was not found. Choose the program with Browse…"
            )));
        }
    };
    // A word of the shell itself, on Linux.
    if !path.contains(['/', '\\']) {
        return as_given(None);
    }
    let at = Path::new(&path);
    if !at.is_absolute() {
        return as_given(Some(
            "This is not a full path, so it is read as starting from the folder of the selected file. Enter the full path."
                .into(),
        ));
    }
    let with = run_with(&path);
    let warning = if at.is_dir() {
        Some("This is a folder, not a program.".into())
    } else if !system::is_there(at) {
        Some("There is no file at this path.".into())
    } else if with.is_empty() && !system::can_run(at) {
        Some("This file is not marked as executable. Allow it to run in its properties.".into())
    } else {
        None
    };
    Found {
        program: path,
        with,
        warning,
    }
}

/// Whether the program is at its full path; on Windows also when its ending
/// is left out, as `cmd` adds it.
pub fn is_there(program: &Path) -> bool {
    system::is_there(program)
}

/// The program and its options a script is given to; nothing for what runs
/// by itself.
pub fn run_with(program: &str) -> Vec<String> {
    system::run_with(program)
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod system {
    use std::path::Path;

    use windows_sys::Win32::System::Registry::{
        HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW,
    };

    const ENDINGS: [&str; 4] = [".com", ".exe", ".bat", ".cmd"];

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain([0]).collect()
    }

    pub fn full_path(given: &str) -> Option<String> {
        let has_ending = Path::new(given).extension().is_some();
        let with_endings = ENDINGS.iter().map(|e| format!("{given}{e}"));
        let mut names: Vec<String> = with_endings.collect();
        // A name that has an ending is meant as it is.
        names.insert(if has_ending { 0 } else { names.len() }, given.to_owned());
        if given.contains(['\\', '/']) {
            let there = |n: &&String| Path::new(n).is_file();
            let found = names.iter().find(there).cloned();
            return Some(found.unwrap_or_else(|| given.to_owned()));
        }
        if !has_ending {
            names.pop();
        }
        names
            .iter()
            .find_map(|n| on_search_path(n))
            .or_else(|| names.iter().find_map(|n| registered(n)))
    }

    /// Asks `cmd`, which will run it, for the file in the folders of the
    /// search path, and in no other.
    fn on_search_path(name: &str) -> Option<String> {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        // None of these is in a file's name but `%`, `&` and `^`.
        if name.contains(['%', '&', '^', '"', '<', '>', '|', '*', '?']) {
            return None;
        }
        let cmd = crate::folders::windows_folder()
            .ok()?
            .join(r"System32\cmd.exe");
        let out = std::process::Command::new(cmd)
            .raw_arg(format!(
                r#"/d /u /v:off /s /c "for %i in ("{name}") do @echo(%~$PATH:i""#
            ))
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(std::process::Stdio::null())
            .output()
            .ok()?;
        // `/u`: in UTF-16.
        let text: Vec<u16> = out
            .stdout
            .chunks_exact(2)
            .map(|b| u16::from_le_bytes([b[0], b[1]]))
            .collect();
        let path = String::from_utf16(&text).ok()?.trim().to_owned();
        (!path.is_empty()).then_some(path)
    }

    /// Where an installed program said it is ("App Paths"), as the Run
    /// window of Windows finds it.
    fn registered(name: &str) -> Option<String> {
        let key = wide(&format!(
            r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\{name}"
        ));
        [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE]
            .into_iter()
            .find_map(|root| {
                let mut path = [0u16; 1024];
                let mut bytes = size_of_val(&path) as u32;
                // SAFETY: the key's name ends in a zero; the buffer holds
                // `bytes` bytes; null asks for the unnamed value.
                let r = unsafe {
                    RegGetValueW(
                        root,
                        key.as_ptr(),
                        std::ptr::null(),
                        RRF_RT_REG_SZ,
                        std::ptr::null_mut(),
                        path.as_mut_ptr().cast(),
                        &mut bytes,
                    )
                };
                let end = path.iter().position(|c| *c == 0)?;
                let path = String::from_utf16_lossy(&path[..end]);
                let path = super::unquoted(&path);
                (r == 0 && Path::new(path).is_file()).then(|| path.to_owned())
            })
    }

    pub fn is_there(program: &Path) -> bool {
        let there = |p: &Path| std::fs::symlink_metadata(p).is_ok();
        there(program)
            || ENDINGS.iter().any(|ending| {
                let mut whole = program.as_os_str().to_owned();
                whole.push(ending);
                there(Path::new(&whole))
            })
    }

    pub fn can_run(_: &Path) -> bool {
        true
    }

    /// Windows itself runs programs and `.bat` and `.cmd` files; the user
    /// enters what runs any other script.
    pub fn run_with(_: &str) -> Vec<String> {
        Vec::new()
    }
}

#[cfg(not(windows))]
mod system {
    use std::io::Read;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;
    use std::process::{Command, Stdio};

    /// Asked of the shell that will run it.
    const LOOK: &str = r#"p=$1
case $p in "~/"*) p=$HOME/${p#"~/"} ;; esac
case $p in */*) printf %s "$p" ;; *) command -v -- "$p" ;; esac"#;

    pub fn full_path(given: &str) -> Option<String> {
        let out = Command::new("/bin/sh")
            .args(["-c", LOOK, "sh", given])
            .stdin(Stdio::null())
            .output()
            .ok()?;
        let path = String::from_utf8(out.stdout).ok()?;
        let path = path.strip_suffix('\n').unwrap_or(&path);
        (out.status.success() && !path.is_empty()).then(|| path.to_owned())
    }

    pub fn is_there(program: &Path) -> bool {
        std::fs::symlink_metadata(program).is_ok()
    }

    pub fn can_run(program: &Path) -> bool {
        std::fs::metadata(program).is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
    }

    pub fn run_with(program: &str) -> Vec<String> {
        let path = Path::new(program);
        if !path.is_absolute() || !path.is_file() || can_run(path) {
            return Vec::new();
        }
        let mut start = Vec::new();
        if let Ok(file) = std::fs::File::open(path) {
            let _ = file.take(256).read_to_end(&mut start);
        }
        let start = String::from_utf8_lossy(&start);
        let first = start.lines().next().unwrap_or_default();
        if let Some(named) = first.strip_prefix("#!") {
            // The program and at most one option, as the system reads it.
            let words = named.trim().splitn(2, [' ', '\t']);
            return words
                .map(|w| w.trim().to_owned())
                .filter(|w| !w.is_empty())
                .collect();
        }
        if path.extension().is_some_and(|e| e == "sh") {
            return vec!["/bin/sh".into()];
        }
        Vec::new()
    }
}

/// Whether the shell takes the text as one word that means itself.
pub fn is_plain(text: &str, shell: Shell) -> bool {
    let also = match shell {
        Shell::Cmd => r"_-.:\+",
        Shell::Sh => "_-.:/+,@",
    };
    !text.is_empty()
        && text
            .chars()
            .all(|c| c.is_alphanumeric() || also.contains(c))
}

/// A command line as a program and its arguments; put together again it is
/// the same line. One that starts with something else than a program is
/// all arguments.
pub fn split(command: &str, shell: Shell) -> Step {
    let all = || Step {
        program: String::new(),
        arguments: command.to_owned(),
        ..Step::default()
    };
    let quote = command
        .chars()
        .next()
        .filter(|c| *c == '"' || (*c == '\'' && shell == Shell::Sh));
    let (program, rest) = match quote {
        Some(q) => match command[1..].split_once(q) {
            Some(both) => both,
            None => return all(),
        },
        None => command.split_at(command.find(' ').unwrap_or(command.len())),
    };
    let means_more: &[char] = match (shell, quote) {
        (Shell::Cmd, _) => &['%'],
        (Shell::Sh, Some('"')) => &['$', '`', '\\'],
        (Shell::Sh, _) => &[],
    };
    let is_program = match quote {
        Some(_) => !program.is_empty() && !program.contains(means_more) && !program.contains('"'),
        None => is_plain(program, shell),
    };
    if !is_program
        || PLACEHOLDERS.iter().any(|(p, ..)| program.contains(p))
        || !(rest.is_empty() || rest.starts_with(' '))
    {
        return all();
    }
    Step {
        program: program.to_owned(),
        arguments: rest.strip_prefix(' ').unwrap_or_default().to_owned(),
        ..Step::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_is_split_and_is_the_same_line_again() {
        for (command, program, arguments) in [
            ("7zFM.exe {paths}", "7zFM.exe", "{paths}"),
            ("zip", "zip", ""),
            ("tool  {path}", "tool", " {path}"),
            ("for %f in ({paths}) do x", "for", "%f in ({paths}) do x"),
            // Not a program first: the whole line is kept.
            ("{path}", "", "{path}"),
            ("(a & b)", "", "(a & b)"),
            ("a&b {path}", "", "a&b {path}"),
            ("A=1 x {path}", "", "A=1 x {path}"),
            ("\"{folder}\\x\" a", "", "\"{folder}\\x\" a"),
            ("\"open", "", "\"open"),
            (" x", "", " x"),
        ] {
            for shell in [Shell::Cmd, Shell::Sh] {
                let step = split(command, shell);
                assert_eq!(
                    (step.program.as_str(), step.arguments.as_str()),
                    (program, arguments),
                    "{command}"
                );
                assert_eq!(step.command(&[], shell), command);
            }
        }
        let line = r#""C:\Program Files\a & b\x.exe" -i {path}"#;
        let step = split(line, Shell::Cmd);
        assert_eq!(step.program, r"C:\Program Files\a & b\x.exe");
        assert_eq!(step.command(&[], Shell::Cmd), line);
        let line = "'/opt/my tool/x' {path}";
        let step = split(line, Shell::Sh);
        assert_eq!(step.program, "/opt/my tool/x");
        assert_eq!(step.command(&[], Shell::Sh), line);
        for (line, shell) in [
            (r#""%ProgramFiles%\x.exe" {path}"#, Shell::Cmd),
            ("dir/b {path}", Shell::Cmd),
            (r#""$HOME/x" {path}"#, Shell::Sh),
            ("~/x {path}", Shell::Sh),
            (r#"'/opt/a"b' {path}"#, Shell::Sh),
        ] {
            let step = split(line, shell);
            assert_eq!((step.program.as_str(), step.arguments.as_str()), ("", line));
        }
    }

    #[test]
    fn quotes_around_a_pasted_path_go() {
        assert_eq!(unquoted(" \"C:\\a b\\x.exe\" "), r"C:\a b\x.exe");
        assert_eq!(unquoted("x"), "x");
        assert_eq!(unquoted("\"\""), "\"\"");
    }

    #[test]
    fn a_program_is_found_by_its_name() {
        let name = if cfg!(windows) { "cmd" } else { "ls" };
        let found = find(name);
        assert!(Path::new(&found.program).is_absolute(), "{found:?}");
        assert_eq!((found.warning.clone(), found.with.len()), (None, 0));
        // Its full path is found as it is.
        assert_eq!(find(&found.program), found);
        // A word of the shell has no file, and needs none.
        let word = if cfg!(windows) { "copy" } else { "cd" };
        let found = find(word);
        assert_eq!((found.program.as_str(), found.warning), (word, None));
        if cfg!(windows) {
            // `cmd` finds the program without its ending.
            assert!(is_there(Path::new(r"C:\Windows\System32\cmd")));
            assert!(!is_there(Path::new(r"C:\Windows\System32\no-such")));
            // Not in the folder the tests run in.
            assert!(find("Cargo.toml").warning.is_some());
        }
        let gone = find("no-such-program-of-centersearch");
        assert!(gone.warning.unwrap().contains("was not found"));
        assert_eq!(gone.program, "no-such-program-of-centersearch");
        let nowhere = if cfg!(windows) {
            r"C:\no such folder\x.exe"
        } else {
            "/no such folder/x"
        };
        assert!(find(nowhere).warning.unwrap().contains("no file"));
        let folder = if cfg!(windows) { r"C:\Windows" } else { "/usr" };
        assert!(find(folder).warning.unwrap().contains("folder"));
        assert_eq!(find(" "), Found::default());
    }

    #[cfg(windows)]
    #[test]
    fn nothing_is_added_to_a_script() {
        for script in ["resize.ps1", "pack.bat", "x.py"] {
            assert!(run_with(&format!(r"C:\Tools\{script}")).is_empty());
        }
    }

    #[cfg(not(windows))]
    #[test]
    fn a_script_that_is_not_executable_is_given_to_its_program() {
        let dir = &test_folders::small()
            .join("unit")
            .join("ui-tray")
            .join("scripts");
        let _ = std::fs::remove_dir_all(dir);
        std::fs::create_dir_all(dir).unwrap();
        let with = |name: &str, text: &str| {
            let p = dir.join(name);
            std::fs::write(&p, text).unwrap();
            run_with(p.to_str().unwrap())
        };
        assert_eq!(with("a.sh", "echo\n"), ["/bin/sh"]);
        assert_eq!(with("b.sh", "#!/bin/bash\n"), ["/bin/bash"]);
        assert_eq!(
            with("c.py", "#!/usr/bin/env python3\n"),
            ["/usr/bin/env", "python3"]
        );
        assert!(with("d.txt", "text").is_empty());
        let e = dir.join("e.sh");
        std::fs::write(&e, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&e, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        assert!(run_with(e.to_str().unwrap()).is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
