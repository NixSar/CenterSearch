use std::path::Path;

use crate::ignore::Ignored;

/// The list for the drive at `top`, with the system on `C:\` or `/`.
fn list(top: &str) -> Ignored {
    let system = Path::new(if cfg!(windows) { r"C:\" } else { "/" });
    Ignored::new(Path::new(top), system)
}

/// The guide and the help in the window name every place on the list.
#[test]
fn the_guide_and_the_help_name_everything_on_the_list() {
    let texts = [
        include_str!("../../../docs/getting-started.md"),
        include_str!("../../ui-tray/help/help.md"),
    ];
    for place in crate::ignore::as_written() {
        let quoted = format!("`{place}`");
        for (name, text) in ["guide", "help"].iter().zip(texts) {
            assert!(text.contains(&quoted), "{place} is missing in the {name}");
        }
    }
}

fn names(path: &str) -> impl Iterator<Item = &str> {
    path.split(['\\', '/']).filter(|name| !name.is_empty())
}

#[cfg(windows)]
#[test]
fn the_system_drive_leaves_out_what_is_listed_and_not_its_neighbours() {
    let c = list(r"C:\");
    for listed in [
        r"$Recycle.Bin",
        r"$RECYCLE.BIN\S-1-5\a.txt",
        r"System Volume Information",
        r"pagefile.sys",
        r"Users\a\AppData\Local\Temp",
        r"users\B C\appdata\local\temp\x\y.txt",
        r"Windows\Temp\a",
        r"Program Files\WindowsApps\x",
        r"Windows.old",
        r"Windows\WinSxS\x",
        r"ProgramData\Package Cache",
        r"Users\a\AppData\Local\Google\Chrome\User Data\Default\Cache\f_1",
        r"Users\a\AppData\Local\Microsoft\Edge\User Data\Profile 1\Code Cache",
        r"Users\a\AppData\Local\Mozilla\Firefox\Profiles\x.default\cache2",
        r"Users\a\AppData\Local\Microsoft\Windows\INetCache",
        r"Users\a\AppData\Local\Microsoft\Windows\Explorer\thumbcache_96.db",
        r"Users\a\AppData\Local\NVIDIA\DXCache",
        r"ProgramData\NVIDIA Corporation\NV_Cache",
        r"Users\a\AppData\Local\CrashDumps",
        r"ProgramData\Microsoft\Windows\WER",
        r"Windows\MEMORY.DMP",
        r"code\app\node_modules",
        r"code\Node_Modules\x\y.js",
        r"code\__pycache__\x.pyc",
        r"code\.git\HEAD",
        r"code\.git\objects\aa",
    ] {
        assert!(c.leaves_out(names(listed)), "{listed}");
    }
    for kept in [
        r"Users\a\AppData\Local\Temporary",
        r"Users\a\Temp",
        r"Users\a\AppData\Local",
        r"Windows",
        r"Windows\System32\a.dll",
        r"Program Files\WindowsAppsX",
        r"Users\a\AppData\Local\Google\Chrome\User Data\Default\Bookmarks",
        r"Users\a\AppData\Local\Microsoft\Windows\Explorer\other.db",
        r"sub\pagefile.sys",
        r"sub\$Recycle.Bin",
        r"code\.git",
        r"code\.gitignore",
        r"code\.github\x.yml",
        r"code\node_modules2",
    ] {
        assert!(!c.leaves_out(names(kept)), "{kept}");
    }
}

#[cfg(windows)]
#[test]
fn other_drives_have_their_own_part_of_the_list() {
    let d = list(r"D:\");
    assert!(d.leaves_out(names(r"$Recycle.Bin")));
    assert!(d.leaves_out(names(r"x\node_modules")));
    assert!(!d.leaves_out(names(r"Windows\Temp")));
    assert!(!d.leaves_out(names(r"Users\a\AppData\Local\Temp")));
}

#[cfg(windows)]
#[test]
fn a_folder_that_holds_nothing_listed_is_told() {
    let c = list(r"C:\");
    assert!(c.holds_nothing_of(names(r"code\.git")));
    assert!(c.holds_nothing_of(names(r"Windows\Temp")));
    assert!(!c.holds_nothing_of(names(r"code")));
}

#[cfg(not(windows))]
#[test]
fn linux_leaves_out_temporary_files_caches_and_the_trash() {
    let root = list("/");
    for listed in [
        "tmp",
        "tmp/a",
        "var/tmp/a",
        "var/cache",
        "home/a/.cache",
        "root/.cache/x",
        "home/a/.local/share/Trash/files",
        "root/.local/share/Trash",
    ] {
        assert!(root.leaves_out(names(listed)), "{listed}");
    }
    for kept in [
        "home/a/tmp",
        "home/a/.local/share",
        "home/a/.Cache",
        "var/log",
        "home/a/node_modules",
        "home/a/.git/HEAD",
        "srv/tmp",
    ] {
        assert!(!root.leaves_out(names(kept)), "{kept}");
    }
    // A drive of its own for the accounts, and one that holds nothing listed.
    assert!(list("/home").leaves_out(names("a/.cache")));
    assert!(list("/mnt/data").is_empty());
}

#[test]
fn no_list_leaves_out_nothing() {
    let none = Ignored::default();
    assert!(none.is_empty());
    assert!(!none.leaves_out(names("Windows/Temp/node_modules/.git/HEAD")));
}
