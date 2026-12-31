//! The rules of Windows' firewall that let other computers on the local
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
    ["local computers", "local discovery"].map(|what| format!("CenterSearch {what} ({user})"))
}

/// Every rule `user` may have: these, and those of CenterSearch 1.1.1 and
/// before, which hold on private networks only.
fn every_name(user: &str) -> impl Iterator<Item = String> {
    let older = ["computers", "discovery"].map(|what| format!("CenterSearch {what} ({user})"));
    names(user).into_iter().chain(older)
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

/// What `netsh.exe` is given to add the rules. They hold on every network,
/// whether Windows calls it public or private, and let in only computers of
/// the networks this one is itself in, and only to `program`.
fn rules(user: &str, program: &Path) -> [Vec<String>; 2] {
    let [computers, discovery] = names(user);
    let rule = |name: String, protocol: &str| {
        let mut args = ["advfirewall", "firewall", "add", "rule"]
            .map(str::to_owned)
            .to_vec();
        args.push(format!("name={name}"));
        args.extend(["dir=in", "action=allow", "profile=any"].map(str::to_owned));
        args.push("remoteip=localsubnet".into());
        args.push(format!("protocol={protocol}"));
        args.push(format!("program={}", program.display()));
        args
    };
    let mut found = rule(discovery, "UDP");
    found.push("localport=5353".into());
    [rule(computers, "TCP"), found]
}

/// What `netsh.exe` is given to take away every incoming rule for `program`,
/// whoever made it. On a public network Windows makes two that block it when
/// it first listens, and a rule that blocks beats one that allows.
fn unblock(program: &Path) -> Vec<String> {
    let mut args = ["advfirewall", "firewall", "delete", "rule"]
        .map(str::to_owned)
        .to_vec();
    args.extend(["name=all", "dir=in"].map(str::to_owned));
    args.push(format!("program={}", program.display()));
    args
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
    for args in changes(user, program) {
        let done = netsh(&args);
        // A rule that is not there cannot be taken away: that is fine.
        if args[2] == "add" {
            done?;
        }
    }
    Ok(())
}

/// All that [`allow`] has `netsh.exe` do: every rule there may be goes, then
/// the two are added.
fn changes(user: &str, program: &Path) -> Vec<Vec<String>> {
    let mut all = vec![unblock(program)];
    all.extend(every_name(user).map(delete));
    all.extend(rules(user, program));
    all
}

fn delete(name: String) -> Vec<String> {
    let mut args = ["advfirewall", "firewall", "delete", "rule"]
        .map(str::to_owned)
        .to_vec();
    args.push(format!("name={name}"));
    args
}

/// Takes every rule of `user` away. Fine if they are not there.
pub fn forget(user: &str) {
    for name in every_name(user) {
        // It refuses when there is no such rule.
        let _ = netsh(&delete(name));
    }
}

fn is_there(name: String) -> bool {
    let mut args = ["advfirewall", "firewall", "show", "rule"]
        .map(str::to_owned)
        .to_vec();
    args.push(format!("name={name}"));
    netsh(&args).is_ok()
}

/// Whether paired computers reach the CenterSearch of `user` on every
/// network. Any account may ask.
pub fn is_allowed(user: &str) -> bool {
    names(user).into_iter().all(is_there)
}

/// Whether `user` has any rule that [`forget`] would take away. Any account
/// may ask.
pub fn has_rules(user: &str) -> bool {
    every_name(user).any(is_there)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ANNE: &str = "S-1-5-21-1-2-3-1001";

    #[test]
    fn on_every_network_the_rules_let_only_the_local_one_reach_only_the_program() {
        let program =
            Path::new(r"C:\Users\a b\AppData\Local\Programs\CenterSearch\centersearch-service.exe");
        let rules = rules(ANNE, program);
        for rule in &rules {
            assert_eq!(rule[..4], ["advfirewall", "firewall", "add", "rule"]);
            assert!(rule.contains(&"profile=any".to_owned()));
            assert!(rule.contains(&"remoteip=localsubnet".to_owned()));
            assert!(rule.contains(&format!("program={}", program.display())));
            assert!(rule[4].ends_with(&format!("({ANNE})")));
        }
        assert!(rules[0].contains(&"protocol=TCP".to_owned()));
        assert_eq!(rules[1].last().unwrap(), "localport=5353");
        assert_ne!(rules[0][4], rules[1][4]);
    }

    #[test]
    fn the_rules_of_1_1_1_are_told_apart_and_removed_too() {
        let older = ["computers", "discovery"].map(|what| format!("CenterSearch {what} ({ANNE})"));
        let now = names(ANNE);
        assert!(now.iter().all(|name| !older.contains(name)));
        let every: Vec<String> = every_name(ANNE).collect();
        assert_eq!(every.len(), 4);
        assert!(now.iter().chain(&older).all(|name| every.contains(name)));
    }

    #[test]
    fn only_incoming_rules_of_the_program_itself_are_taken_away() {
        let program = Path::new(r"C:\Users\a b\CenterSearch\centersearch-service.exe");
        let expected = [
            "advfirewall",
            "firewall",
            "delete",
            "rule",
            "name=all",
            "dir=in",
            r"program=C:\Users\a b\CenterSearch\centersearch-service.exe",
        ];
        assert_eq!(unblock(program), expected);
        // All that is there goes first: after the adding, the new ones would
        // go too.
        let changes = changes(ANNE, program);
        assert_eq!(changes[0], expected);
        let verbs: Vec<&str> = changes.iter().map(|args| args[2].as_str()).collect();
        assert_eq!(
            verbs,
            [
                "delete", "delete", "delete", "delete", "delete", "add", "add"
            ]
        );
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
