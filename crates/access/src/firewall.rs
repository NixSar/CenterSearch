//! The rules of Windows' firewall that let other computers on a private
//! network reach one user's CenterSearch.

use std::ffi::OsStr;
use std::io;
use std::os::windows::process::CommandExt;
use std::path::{Component, Path, Prefix};
use std::process::Command;

use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
use windows_sys::Win32::UI::Shell::{FOLDERID_System, FOLDERID_Windows};

use crate::list::is_user;
use crate::sys::known_folder;

/// The rules of `user`: paired computers' connections, and finding
/// computers on the network.
fn names(user: &str) -> [String; 2] {
    ["computers", "discovery"].map(|what| format!("CenterSearch {what} ({user})"))
}

/// Whether `program` is a user's CenterSearch, at a full path on a drive that
/// reads the same for `netsh`.
fn is_program(program: &Path) -> bool {
    let mut parts = program.components();
    let drive =
        matches!(parts.next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_)));
    let odd = |c: char| c == '"' || c.is_control();
    drive
        && parts.next() == Some(Component::RootDir)
        && parts.all(|p| matches!(p, Component::Normal(_)))
        && program.file_name() == Some(OsStr::new("centersearch-service.exe"))
        && program.to_str().is_some_and(|p| !p.contains(odd))
}

/// What `netsh.exe` is given to add the rules: nothing is opened on public
/// networks or to another program.
fn rules(user: &str, program: &Path) -> [Vec<String>; 2] {
    let [computers, discovery] = names(user);
    let rule = |name: String, protocol: &str| {
        let mut args = ["advfirewall", "firewall", "add", "rule"]
            .map(str::to_owned)
            .to_vec();
        args.push(format!("name={name}"));
        args.extend(["dir=in", "action=allow", "profile=private"].map(str::to_owned));
        args.push(format!("protocol={protocol}"));
        args.push(format!("program={}", program.display()));
        args
    };
    let mut found = rule(discovery, "UDP");
    found.push("localport=5353".into());
    [rule(computers, "TCP"), found]
}

/// Runs the system's own `netsh.exe`, never one found through the search
/// path, with nothing of the caller's environment but the Windows folder.
fn netsh(args: &[String]) -> io::Result<()> {
    let done = Command::new(known_folder(&FOLDERID_System, None)?.join("netsh.exe"))
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .env_clear()
        .env("SystemRoot", known_folder(&FOLDERID_Windows, None)?)
        .output()?;
    match done.status.success() {
        true => Ok(()),
        // Its own message is in the language and code page of the console.
        false => Err(io::Error::other(format!(
            "Windows Firewall did not accept the rule (netsh ended with {})",
            done.status
        ))),
    }
}

/// Lets paired computers reach `program`, the CenterSearch of `user`. Needs
/// administrator rights.
pub fn allow(user: &str, program: &Path) -> io::Result<()> {
    if !is_user(user) || !is_program(program) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a user and that user's CenterSearch",
        ));
    }
    forget(user);
    rules(user, program).iter().try_for_each(|rule| netsh(rule))
}

/// Takes the rules of `user` away. Fine if they are not there.
pub fn forget(user: &str) {
    for name in names(user) {
        let mut args = ["advfirewall", "firewall", "delete", "rule"]
            .map(str::to_owned)
            .to_vec();
        args.push(format!("name={name}"));
        // It refuses when there is no such rule.
        let _ = netsh(&args);
    }
}

/// Whether `user` has the rules. Any account may ask.
pub fn is_allowed(user: &str) -> bool {
    names(user).into_iter().all(|name| {
        let mut args = ["advfirewall", "firewall", "show", "rule"]
            .map(str::to_owned)
            .to_vec();
        args.push(format!("name={name}"));
        netsh(&args).is_ok()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const ANNE: &str = "S-1-5-21-1-2-3-1001";

    #[test]
    fn the_rules_let_only_private_networks_reach_only_the_program() {
        let program =
            Path::new(r"C:\Users\a b\AppData\Local\Programs\CenterSearch\centersearch-service.exe");
        let rules = rules(ANNE, program);
        for rule in &rules {
            assert_eq!(rule[..4], ["advfirewall", "firewall", "add", "rule"]);
            assert!(rule.contains(&"profile=private".to_owned()));
            assert!(rule.contains(&format!("program={}", program.display())));
            assert!(rule[4].ends_with(&format!("({ANNE})")));
        }
        assert!(rules[0].contains(&"protocol=TCP".to_owned()));
        assert_eq!(rules[1].last().unwrap(), "localport=5353");
        assert_ne!(rules[0][4], rules[1][4]);
    }

    #[test]
    fn only_a_users_centersearch_gets_rules() {
        assert!(is_program(Path::new(r"D:\x\centersearch-service.exe")));
        for odd in [
            r"C:\Windows\System32\svchost.exe",
            r"centersearch-service.exe",
            r"\\server\share\centersearch-service.exe",
            r"C:\a\..\centersearch-service.exe",
            "C:\\a\" enable=no\\centersearch-service.exe",
        ] {
            assert!(!is_program(Path::new(odd)), "{odd}");
        }
    }
}
