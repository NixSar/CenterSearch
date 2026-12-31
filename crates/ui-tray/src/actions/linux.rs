//! The default actions' Linux parts: files on the Wayland clipboard
//! (through this program started again as the `clipboard` helper), the
//! freedesktop trash, the network mounts that have no trash, Open with
//! from the freedesktop files, and the desktop's "Other program" and
//! Properties windows over D-Bus.

use std::collections::HashMap;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;

use super::Program;
use super::openwith::{self, DesktopEntry};

/// The helper's first argument; the second is `copy`, `cut` or `text`.
const CLIPBOARD_ARG: &str = "clipboard";
/// Where an Exec line's program is looked for when it gives no folder.
const PROGRAM_FOLDERS: [&str; 3] = ["/usr/local/bin", "/usr/bin", "/bin"];
/// The file types by name.
const GLOBS2: &str = "/usr/share/mime/globs2";
/// The system's program lists; the user's own comes after them.
const SYSTEM_APPLICATIONS: [&str; 2] = ["/usr/share/applications", "/usr/local/share/applications"];
/// Mounts whose files have no trash: network file systems.
const NO_BIN_TYPES: [&str; 5] = ["cifs", "smb3", "nfs", "nfs4", "fuse.centersearch"];

static CLIPBOARD: OnceLock<bool> = OnceLock::new();
static PROPERTIES: OnceLock<bool> = OnceLock::new();

/// The home folder: the user settings folder (`~/.config/centersearch`)
/// without its last two parts.
fn home() -> Option<PathBuf> {
    let settings = crate::folders::user_settings().ok()?;
    Some(settings.parent()?.parent()?.to_path_buf())
}

/// Asks once whether the Wayland clipboard and the file manager's
/// Properties window are there; until the answers come, both count as
/// not there.
pub fn probe() {
    let _ = std::thread::Builder::new()
        .name("clipboard-probe".into())
        .spawn(|| {
            use wl_clipboard_rs::paste::{ClipboardType, Error, Seat, get_mime_types};
            let there = !matches!(
                get_mime_types(ClipboardType::Regular, Seat::Unspecified),
                Err(Error::WaylandConnection(_) | Error::MissingProtocol { .. })
            );
            let _ = CLIPBOARD.set(there);
        });
    let _ = std::thread::Builder::new()
        .name("properties-probe".into())
        .spawn(|| {
            let there = ashpd::zbus::block_on(file_manager_there()).unwrap_or(false);
            let _ = PROPERTIES.set(there);
        });
}

pub fn clipboard_available() -> bool {
    CLIPBOARD.get().copied().unwrap_or(false)
}

pub fn properties_available() -> bool {
    PROPERTIES.get().copied().unwrap_or(false)
}

/// The file manager's D-Bus name.
const FILE_MANAGER: &str = "org.freedesktop.FileManager1";

/// Whether a program owns the file manager's name, or D-Bus can start
/// one for it.
async fn file_manager_there() -> ashpd::zbus::Result<bool> {
    let c = ashpd::zbus::Connection::session().await?;
    let ask = |method: &'static str| {
        c.call_method(
            Some("org.freedesktop.DBus"),
            "/org/freedesktop/DBus",
            Some("org.freedesktop.DBus"),
            method,
            &(),
        )
    };
    let owned = c
        .call_method(
            Some("org.freedesktop.DBus"),
            "/org/freedesktop/DBus",
            Some("org.freedesktop.DBus"),
            "NameHasOwner",
            &(FILE_MANAGER,),
        )
        .await?
        .body()
        .deserialize::<bool>()?;
    if owned {
        return Ok(true);
    }
    let startable = ask("ListActivatableNames")
        .await?
        .body()
        .deserialize::<Vec<String>>()?;
    Ok(startable.iter().any(|n| n == FILE_MANAGER))
}

/// Copy and Cut: this program started again as the clipboard helper, the
/// paths on its standard input, one per line. The helper holds the
/// clipboard until another program takes it.
pub fn copy_files(paths: &[PathBuf], cut: bool) -> io::Result<()> {
    hold_files(paths, cut, ())
}

/// As [`copy_files`]; `kept` is dropped once another program has taken the
/// clipboard.
pub fn hold_files(paths: &[PathBuf], cut: bool, kept: impl Send + 'static) -> io::Result<()> {
    let mut list = String::new();
    for p in paths {
        let text = p.to_str().ok_or_else(|| {
            io::Error::other(format!(
                "the name of {} is not valid text; rename it first",
                p.display()
            ))
        })?;
        if text.contains(['\n', '\r']) {
            return Err(io::Error::other(format!(
                "the name of {} contains a line break; rename it first",
                p.display()
            )));
        }
        list.push_str(text);
        list.push('\n');
    }
    to_helper(if cut { "cut" } else { "copy" }, list, kept)
}

/// Text on the clipboard, held by the helper as files are.
pub fn copy_text(text: &str) -> io::Result<()> {
    to_helper("text", text.to_owned(), ())
}

fn to_helper(what: &str, input: String, kept: impl Send + 'static) -> io::Result<()> {
    let me = std::env::current_exe()?;
    let mut child = Command::new(me)
        .arg(CLIPBOARD_ARG)
        .arg(what)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let written = child
        .stdin
        .take()
        .ok_or_else(|| io::Error::other("the clipboard helper has no input"))
        .and_then(|mut pipe| pipe.write_all(input.as_bytes()));
    // The helper runs until another program takes the clipboard; a thread
    // waits for it, so no finished process is left behind.
    std::thread::spawn(move || {
        let _ = child.wait();
        drop(kept);
    });
    written
}

/// The clipboard helper: started as `centersearch-tray clipboard
/// copy|cut|text`.
pub fn clipboard_helper() -> Option<i32> {
    let mut args = std::env::args().skip(1);
    if args.next().as_deref() != Some(CLIPBOARD_ARG) {
        return None;
    }
    let cut = match args.next().as_deref() {
        Some("cut") => true,
        Some("copy") => false,
        Some("text") => return Some(serve_text()),
        _ => return Some(2),
    };
    let paths: Vec<String> = io::stdin()
        .lock()
        .lines()
        .map_while(Result::ok)
        .filter(|l| !l.is_empty())
        .collect();
    if paths.is_empty() {
        return Some(2);
    }
    Some(match serve_clipboard(&paths, cut) {
        Ok(()) => 0,
        Err(_) => 1,
    })
}

/// Serves the text on standard input until another program takes the
/// clipboard; the exit code.
fn serve_text() -> i32 {
    use wl_clipboard_rs::copy::{MimeType, Options, Source};
    let mut text = Vec::new();
    if io::Read::read_to_end(&mut io::stdin().lock(), &mut text).is_err() {
        return 2;
    }
    let mut options = Options::new();
    options.foreground(true);
    let served = options.copy(Source::Bytes(text.into_boxed_slice()), MimeType::Text);
    i32::from(served.is_err())
}

/// What Copy and Cut put on the clipboard: the URI list, and for Cut the
/// two ways file managers read "move these".
pub fn clipboard_offers(paths: &[String], cut: bool) -> Vec<(String, Vec<u8>)> {
    let uris: Vec<String> = paths.iter().map(|p| openwith::file_uri(p)).collect();
    let mut list = String::new();
    for u in &uris {
        list.push_str(u);
        list.push_str("\r\n");
    }
    let mut offers = vec![("text/uri-list".to_owned(), list.into_bytes())];
    if cut {
        let gnome = format!("cut\n{}", uris.join("\n"));
        offers.push(("x-special/gnome-copied-files".into(), gnome.into_bytes()));
        offers.push(("application/x-kde-cutselection".into(), b"1".to_vec()));
    }
    offers
}

/// Serves the clipboard with the offers of [`clipboard_offers`] until
/// another program takes it.
pub fn serve_clipboard(paths: &[String], cut: bool) -> Result<(), wl_clipboard_rs::copy::Error> {
    use wl_clipboard_rs::copy::{MimeSource, MimeType, Options, Source};
    let sources = clipboard_offers(paths, cut)
        .into_iter()
        .map(|(mime, bytes)| MimeSource {
            source: Source::Bytes(bytes.into_boxed_slice()),
            mime_type: MimeType::Specific(mime),
        })
        .collect();
    let mut options = Options::new();
    options.foreground(true);
    options.copy_multi(sources)
}

/// The files on the clipboard (its URI list) and whether a paste moves
/// them (Cut), as Dolphin reads them.
pub fn clipboard_files() -> io::Result<(Vec<PathBuf>, bool)> {
    use std::io::Read;

    use wl_clipboard_rs::paste::{ClipboardType, MimeType, Seat, get_contents, get_mime_types};
    let fail = |e: wl_clipboard_rs::paste::Error| io::Error::other(e.to_string());
    let types = get_mime_types(ClipboardType::Regular, Seat::Unspecified).map_err(fail)?;
    let (mut pipe, _) = get_contents(
        ClipboardType::Regular,
        Seat::Unspecified,
        MimeType::Specific("text/uri-list"),
    )
    .map_err(fail)?;
    let mut text = String::new();
    pipe.read_to_string(&mut text)?;
    let files = text
        .lines()
        .filter_map(|l| l.trim().strip_prefix("file://"))
        .map(|p| PathBuf::from(percent_decoded(p)))
        .collect();
    Ok((files, types.contains("application/x-kde-cutselection")))
}

/// `%XX` written back as the byte.
fn percent_decoded(text: &str) -> String {
    let b = text.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let Ok(hex) = std::str::from_utf8(&b[i + 1..i + 3])
            && let Ok(v) = u8::from_str_radix(hex, 16)
        {
            out.push(v);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Whether a path can go to the trash (not on a network mount), with the
/// mount table read once for all the calls.
pub fn bin_check() -> impl FnMut(&Path) -> bool {
    let mounts = std::fs::read("/proc/self/mountinfo").unwrap_or_default();
    let mounts = mount_table(&String::from_utf8_lossy(&mounts));
    move |path| match fs_type_in(&mounts, path) {
        Some(kind) => !NO_BIN_TYPES.contains(&kind),
        None => true,
    }
}

/// A mount: its mount point, how many parts that path has, and its file
/// system type.
struct Mount {
    point: PathBuf,
    depth: usize,
    kind: String,
}

/// The mounts in text of the form of `/proc/self/mountinfo`, in its order.
fn mount_table(mountinfo: &str) -> Vec<Mount> {
    let mut table = Vec::new();
    for line in mountinfo.lines() {
        let fields: Vec<&str> = line.split(' ').collect();
        let Some(dash) = fields.iter().position(|f| *f == "-") else {
            continue;
        };
        let (Some(point), Some(kind)) = (fields.get(4), fields.get(dash + 1)) else {
            continue;
        };
        let point = PathBuf::from(unescape_mount(point));
        table.push(Mount {
            depth: point.components().count(),
            point,
            kind: (*kind).to_owned(),
        });
    }
    table
}

/// The file system type of the mount `path` is on: the mount whose mount
/// point is the longest leading part of the path, the later of two alike.
fn fs_type_in<'a>(mounts: &'a [Mount], path: &Path) -> Option<&'a str> {
    let mut best: Option<&Mount> = None;
    for m in mounts {
        if path.starts_with(&m.point) && best.is_none_or(|b| m.depth >= b.depth) {
            best = Some(m);
        }
    }
    best.map(|m| m.kind.as_str())
}

/// The file system type of the mount `path` is on, from text in the form
/// of `/proc/self/mountinfo`.
pub fn fs_type_of(mountinfo: &str, path: &Path) -> Option<String> {
    fs_type_in(&mount_table(mountinfo), path).map(str::to_owned)
}

/// Mount points write space, tab, line end and `\` as `\040`, `\011`,
/// `\012` and `\134`.
fn unescape_mount(text: &str) -> String {
    text.replace("\\040", " ")
        .replace("\\011", "\t")
        .replace("\\012", "\n")
        .replace("\\134", "\\")
}

/// The temp folder.
pub fn temp_folder() -> io::Result<PathBuf> {
    Ok(PathBuf::from("/tmp"))
}

/// Delete: the items to the freedesktop trash.
pub fn to_bin(paths: &[PathBuf]) -> io::Result<()> {
    trash::delete_all(paths).map_err(|e| io::Error::other(e.to_string()))
}

/// The programs' desktop files: the system's lists, then the user's, a
/// later one replacing an earlier one of the same name.
fn desktop_entries() -> Vec<(String, DesktopEntry)> {
    let mut folders: Vec<PathBuf> = SYSTEM_APPLICATIONS.iter().map(PathBuf::from).collect();
    if let Some(home) = home() {
        folders.push(home.join(".local/share/applications"));
    }
    let mut by_id: HashMap<String, DesktopEntry> = HashMap::new();
    for folder in folders {
        let Ok(list) = std::fs::read_dir(&folder) else {
            continue;
        };
        for item in list.flatten() {
            let name = item.file_name().to_string_lossy().into_owned();
            if !name.ends_with(".desktop") {
                continue;
            }
            if let Some(entry) = std::fs::read_to_string(item.path())
                .ok()
                .and_then(|t| openwith::parse_desktop(&t))
            {
                by_id.insert(name, entry);
            }
        }
    }
    by_id.into_iter().collect()
}

/// For each item (a path and whether it is a folder), the programs for its
/// type: folders are `inode/directory`, files typed by their name. The
/// type table, the desktop files and `mimeapps.list` are read once.
pub fn program_lists(items: &[(PathBuf, bool)]) -> Vec<Vec<Program>> {
    let globs = std::fs::read_to_string(GLOBS2).unwrap_or_default();
    let entries = desktop_entries();
    let apps = home()
        .and_then(|h| std::fs::read_to_string(h.join(".config/mimeapps.list")).ok())
        .map(|t| openwith::parse_mimeapps(&t))
        .unwrap_or_default();
    items
        .iter()
        .map(|(path, is_dir)| {
            let mime = if *is_dir {
                Some("inode/directory".to_owned())
            } else {
                path.file_name()
                    .and_then(|n| openwith::mime_for(&globs, &n.to_string_lossy()))
            };
            let Some(mime) = mime else {
                return Vec::new();
            };
            openwith::programs_for_mime(&mime, &apps, &entries)
                .into_iter()
                .filter_map(|id| {
                    let (_, e) = entries.iter().find(|(i, _)| *i == id)?;
                    Some(Program {
                        name: e.name.clone(),
                        id,
                    })
                })
                .collect()
        })
        .collect()
}

/// An Exec line's program: a full path as given, a bare name from
/// [`PROGRAM_FOLDERS`].
fn find_program(word: &str) -> Option<PathBuf> {
    if word.starts_with('/') {
        let p = PathBuf::from(word);
        return p.is_file().then_some(p);
    }
    if word.contains('/') {
        return None;
    }
    PROGRAM_FOLDERS
        .iter()
        .map(|f| Path::new(f).join(word))
        .find(|p| p.is_file())
}

pub fn open_with(program: &Program, paths: &[PathBuf]) -> io::Result<()> {
    let entries = desktop_entries();
    let (_, entry) = entries
        .iter()
        .find(|(id, _)| *id == program.id)
        .ok_or_else(|| io::Error::other(format!("{} is no longer there", program.name)))?;
    let files: Vec<String> = paths
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    let commands = openwith::exec_commands(&entry.exec, &files).ok_or_else(|| {
        io::Error::other(format!("the command of {} cannot be read", program.name))
    })?;
    for words in commands {
        let exe = find_program(&words[0])
            .ok_or_else(|| io::Error::other(format!("the program {} was not found", words[0])))?;
        let mut command = if entry.terminal {
            super::custom::in_terminal(&exe, &words[1..])?
        } else {
            let mut command = Command::new(exe);
            command.args(&words[1..]);
            command
        };
        let mut child = command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        std::thread::spawn(move || {
            let _ = child.wait();
        });
    }
    Ok(())
}

/// The OpenURI portal, asked to let the user choose the program.
pub fn other_program(path: &Path) -> io::Result<()> {
    let file = std::fs::File::open(path)?;
    ashpd::zbus::block_on(open_file_portal(file)).map_err(|e| io::Error::other(e.to_string()))
}

async fn open_file_portal(file: std::fs::File) -> ashpd::zbus::Result<()> {
    use std::os::fd::AsFd;

    use ashpd::zbus::{Connection, Fd, MatchRule, MessageStream, OwnedObjectPath, Variant};
    use futures_util::StreamExt;

    let c = Connection::session().await?;
    // Every answer of the portal is listened to before asking, so this
    // one cannot be missed; the connection stays open until it comes, as
    // the portal drops a request whose asker is gone.
    let rule = MatchRule::builder()
        .msg_type(ashpd::zbus::message::Type::Signal)
        .sender("org.freedesktop.portal.Desktop")
        .interface("org.freedesktop.portal.Request")
        .member("Response")
        .build()?;
    let mut answers = MessageStream::for_match_rule(rule, &c, None).await?;
    let options = HashMap::from([("ask", Variant::from(true))]);
    let reply = c
        .call_method(
            Some("org.freedesktop.portal.Desktop"),
            "/org/freedesktop/portal/desktop",
            Some("org.freedesktop.portal.OpenURI"),
            "OpenFile",
            &("", Fd::from(file.as_fd()), options),
        )
        .await?;
    let request: OwnedObjectPath = reply.body().deserialize()?;
    while let Some(m) = answers.next().await {
        let m = m?;
        if m.header().path().map(|p| p.as_str()) == Some(request.as_str()) {
            break;
        }
    }
    Ok(())
}

/// The file manager's Properties window for the items.
pub fn properties(paths: &[PathBuf]) -> io::Result<()> {
    let uris: Vec<String> = paths
        .iter()
        .map(|p| openwith::file_uri(&p.to_string_lossy()))
        .collect();
    ashpd::zbus::block_on(show_properties(uris)).map_err(|e| io::Error::other(e.to_string()))
}

async fn show_properties(uris: Vec<String>) -> ashpd::zbus::Result<()> {
    let c = ashpd::zbus::Connection::session().await?;
    c.call_method(
        Some("org.freedesktop.FileManager1"),
        "/org/freedesktop/FileManager1",
        Some("org.freedesktop.FileManager1"),
        "ShowItemProperties",
        &(uris, ""),
    )
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const MOUNTS: &str = "\
22 1 8:2 / / rw,relatime shared:1 - ext4 /dev/sda2 rw\n\
40 22 0:35 / /mnt/share rw,relatime shared:20 - cifs //server/share rw\n\
41 22 0:36 / /mnt/my\\040files rw - nfs4 server:/x rw\n\
42 40 8:3 / /mnt/share/local rw - ext4 /dev/sda3 rw\n";

    #[test]
    fn the_mount_a_path_is_on() {
        let kind = |p: &str| fs_type_of(MOUNTS, Path::new(p));
        assert_eq!(kind("/home/a.txt").as_deref(), Some("ext4"));
        assert_eq!(kind("/mnt/share/a.txt").as_deref(), Some("cifs"));
        assert_eq!(kind("/mnt/sharex/a.txt").as_deref(), Some("ext4"));
        assert_eq!(kind("/mnt/my files/a").as_deref(), Some("nfs4"));
        assert_eq!(kind("/mnt/share/local/a").as_deref(), Some("ext4"));
    }

    #[test]
    fn uris_read_back() {
        assert_eq!(percent_decoded("/a%20b/caf%C3%A9%"), "/a b/café%");
    }

    #[test]
    fn cut_offers_what_file_managers_read() {
        let paths = vec!["/a b/x.txt".to_string()];
        let copy = clipboard_offers(&paths, false);
        assert_eq!(copy.len(), 1);
        assert_eq!(copy[0].0, "text/uri-list");
        assert_eq!(copy[0].1, b"file:///a%20b/x.txt\r\n");
        let cut = clipboard_offers(&paths, true);
        assert_eq!(cut[1].1, b"cut\nfile:///a%20b/x.txt");
        assert_eq!(
            cut[2],
            ("application/x-kde-cutselection".into(), b"1".to_vec())
        );
    }
}
