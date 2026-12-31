//! The search window's parts that need no window: the connection to the
//! service ([`link`]), what the window shows ([`model`]), how numbers and
//! dates read ([`format`]), opening files ([`open`]), the columns
//! ([`columns`]), keyboard movement ([`keys`]), `window.toml`
//! ([`window_file`]), the single copy ([`single`]), the icon ([`icon`]),
//! the user's folders ([`folders`]), the selected rows ([`selection`]),
//! the right-click menu's actions ([`actions`]), dragging rows out
//! ([`drag_out`]), copying files of paired computers ([`copying`]), giving
//! them to a paste or a drop ([`peer_files`]), the work the program ends
//! after ([`unfinished`]) and, on Linux, the tray
//! process telling the window process what to do ([`window_link`]). The
//! drawing, the tray icon and the hotkey are in the `centersearch-tray`
//! program.

pub mod actions;
pub mod appearance;
pub mod columns;
pub mod copying;
pub mod drag_out;
pub mod folders;
pub mod format;
pub mod help;
pub mod help_view;
pub mod history;
pub mod history_view;
pub mod icon;
pub mod icons;
#[cfg(windows)]
pub mod installed;
pub mod keyboard;
pub mod keys;
pub mod link;
pub mod model;
pub mod open;
pub mod peer_files;
pub mod peer_table;
pub mod placement;
pub mod player;
pub mod preview_pane;
pub mod preview_scroll;
pub mod rows;
pub mod saved;
pub mod saved_view;
pub mod say;
pub mod search_box;
pub mod secret_text;
pub mod selection;
pub mod settings_find;
#[cfg(target_os = "linux")]
pub mod setup;
pub mod share_sign_in;
pub mod shortcut;
pub mod single;
pub mod sound;
pub mod unfinished;
pub mod update_download;
pub mod updates;
pub mod user_file;
pub mod window_file;
pub mod window_link;

use std::path::{Component, Path, PathBuf};

/// The top folder of the drive that holds `path`, for "Add drive": on
/// Windows `E:\` for anything on E:. On Linux the folder chosen is taken as
/// it is; the service refuses it if it is not where a drive is mounted.
pub fn drive_top(path: &Path) -> PathBuf {
    if cfg!(windows) {
        let mut top = PathBuf::new();
        for c in path.components() {
            match c {
                Component::Prefix(_) | Component::RootDir => top.push(c),
                _ => break,
            }
        }
        if !top.as_os_str().is_empty() {
            return top;
        }
    }
    path.to_path_buf()
}

/// The path given to "Add network folder": on Windows a path on a mapped
/// network drive (`Z:\photos`) becomes its share's (`\\nas\share\photos`),
/// as the service reads shares by their own name; any other path is kept
/// as typed. On Linux the path is kept as typed.
pub fn network_path(typed: &str) -> String {
    let typed = typed.trim();
    #[cfg(windows)]
    if let Some(unc) = unc::universal_name(typed) {
        return unc;
    }
    typed.to_owned()
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod unc {
    use std::ffi::OsString;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};

    use windows_sys::Win32::Foundation::NO_ERROR;
    use windows_sys::Win32::NetworkManagement::WNet::{
        UNIVERSAL_NAME_INFO_LEVEL, UNIVERSAL_NAME_INFOW, WNetGetUniversalNameW,
    };

    /// The share path of a path on a mapped drive; `None` for any other.
    pub(super) fn universal_name(path: &str) -> Option<String> {
        let wide: Vec<u16> = std::ffi::OsStr::new(path)
            .encode_wide()
            .chain(Some(0))
            .collect();
        // The answer: the structure, then the text it points to. Kept in
        // `u64`s so the structure's pointer is aligned.
        let mut buf = vec![0u64; 1024];
        let mut size = (buf.len() * 8) as u32;
        // SAFETY: `wide` ends in a 0; `buf` is writable for `size` bytes;
        // `size` is a valid in-out pointer.
        let r = unsafe {
            WNetGetUniversalNameW(
                wide.as_ptr(),
                UNIVERSAL_NAME_INFO_LEVEL,
                buf.as_mut_ptr().cast(),
                &mut size,
            )
        };
        if r != NO_ERROR {
            return None;
        }
        // SAFETY: the call filled `buf`, aligned for it, with the structure,
        // whose pointer points into `buf`.
        let p = unsafe { (*buf.as_ptr().cast::<UNIVERSAL_NAME_INFOW>()).lpUniversalName };
        if p.is_null() {
            return None;
        }
        let mut len = 0;
        // SAFETY: the text ends in a 0, inside `buf`.
        while unsafe { *p.add(len) } != 0 {
            len += 1;
        }
        // SAFETY: `len` characters were just read.
        let name = OsString::from_wide(unsafe { std::slice::from_raw_parts(p, len) });
        Some(name.to_string_lossy().into_owned())
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn network_paths_on_windows() {
        // Not on a mapped drive: kept as typed.
        assert_eq!(network_path(r" \\nas\photos "), r"\\nas\photos");
        assert_eq!(network_path(r"C:\Windows"), r"C:\Windows");
    }

    #[test]
    fn drive_top_on_windows() {
        assert_eq!(
            drive_top(Path::new(r"E:\Photos\2024")),
            PathBuf::from(r"E:\")
        );
        assert_eq!(drive_top(Path::new(r"E:\")), PathBuf::from(r"E:\"));
    }
}
