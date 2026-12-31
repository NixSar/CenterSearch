//! Whether there is a newer CenterSearch. The system's own `curl` asks
//! GitHub where the address of the latest release leads: its last part is
//! the version. Nothing else is asked, sent or read.

use std::path::PathBuf;
use std::process::{Command, Stdio};

/// The project's page.
pub const PROJECT: &str = "https://github.com/NixSar/CenterSearch";
pub const ISSUES: &str = "https://github.com/NixSar/CenterSearch/issues";
/// The latest release: the download page, and the address that is asked.
pub const DOWNLOAD: &str = "https://github.com/NixSar/CenterSearch/releases/latest";
/// This program's version.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// What a check gave.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Found {
    /// The newest version, also when it is this one.
    Version(String),
    /// The system has no `curl`.
    NoCurl,
    Failed(String),
}

/// `curl` where the system keeps it, never one found through the search
/// path.
pub fn curl() -> Option<PathBuf> {
    #[cfg(windows)]
    let program = crate::folders::windows_folder()
        .ok()?
        .join("System32")
        .join("curl.exe");
    #[cfg(not(windows))]
    let program = PathBuf::from("/usr/bin/curl");
    program.is_file().then_some(program)
}

/// Asks. Takes up to 20 seconds: not for the window's thread.
pub fn check() -> Found {
    curl().map_or(Found::NoCurl, |program| ask(Command::new(program)))
}

fn ask(mut curl: Command) -> Found {
    let nowhere = if cfg!(windows) { "NUL" } else { "/dev/null" };
    // `-q` first: no settings file of the user's is read.
    curl.args(["-q", "--silent", "--show-error", "--proto", "=https"])
        .args(["--max-time", "20", "--output", nowhere])
        .args(["--write-out", "%{redirect_url}", DOWNLOAD])
        .stdin(Stdio::null());
    without_console(&mut curl);
    match curl.output() {
        Ok(out) if out.status.success() => version_in(&String::from_utf8_lossy(&out.stdout))
            .map_or_else(
                || Found::Failed("GitHub did not give a version number".into()),
                Found::Version,
            ),
        Ok(out) => {
            let said = String::from_utf8_lossy(&out.stderr);
            let line = said.lines().next().unwrap_or("curl failed").trim();
            Found::Failed(line.chars().take(200).collect())
        }
        Err(e) => Found::Failed(e.to_string()),
    }
}

/// Windows opens no console window for the program.
pub(crate) fn without_console(program: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        program.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    let _ = program;
}

/// The version in the address of a release: `…/releases/tag/v1.2.3`.
fn version_in(address: &str) -> Option<String> {
    let version = address
        .trim()
        .strip_prefix(PROJECT)?
        .strip_prefix("/releases/tag/v")?;
    numbers(version).map(|_| version.to_owned())
}

fn numbers(version: &str) -> Option<[u32; 3]> {
    let mut parts = version.split('.').map(|part| part.parse().ok());
    let all = [parts.next()??, parts.next()??, parts.next()??];
    parts.next().is_none().then_some(all)
}

/// Whether `version` is newer than this program; not when it is no version.
pub fn is_newer(version: &str) -> bool {
    newer(version, VERSION)
}

fn newer(version: &str, than: &str) -> bool {
    matches!((numbers(version), numbers(than)), (Some(a), Some(b)) if a > b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_version_is_the_end_of_the_release_s_address() {
        let of = |end: &str| version_in(&format!("{PROJECT}{end}"));
        assert_eq!(of("/releases/tag/v1.2.3\n"), Some("1.2.3".into()));
        for other in [
            "/releases",
            "/releases/tag/ocr-models-1",
            "/releases/tag/v1.2",
            "/releases/tag/v1.2.3.4",
            "/releases/tag/v1.2.x",
            "",
        ] {
            assert_eq!(of(other), None, "{other}");
        }
        assert_eq!(version_in("https://example.com/releases/tag/v1.2.3"), None);
    }

    #[test]
    fn versions_are_compared_by_their_numbers() {
        for (version, than) in [("1.0.1", "1.0.0"), ("1.10.0", "1.9.9"), ("2.0.0", "1.99.0")] {
            assert!(newer(version, than), "{version} {than}");
            assert!(!newer(than, version), "{than} {version}");
        }
        assert!(!newer("1.0.0", "1.0.0"));
        assert!(!newer("", "1.0.0"));
        assert!(numbers(VERSION).is_some());
    }

    #[test]
    fn a_curl_that_cannot_run_is_told() {
        let gone = Command::new("no such program of centersearch");
        assert!(matches!(ask(gone), Found::Failed(_)));
    }
}
