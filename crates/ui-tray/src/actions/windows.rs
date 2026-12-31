//! The default actions' Windows parts: files on the clipboard, the
//! Recycle Bin, the programs registered for a file type, the "Open with"
//! window and the Properties window. All through `windows-sys`.

#![allow(unsafe_code)]

use std::ffi::{OsStr, c_void};
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{ERROR_NO_MORE_ITEMS, GlobalFree};
use windows_sys::Win32::Storage::FileSystem::{GetDriveTypeW, GetTempPath2W, GetVolumePathNameW};
use windows_sys::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, RegisterClipboardFormatW,
    SetClipboardData,
};
use windows_sys::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows_sys::Win32::System::Ole::CF_HDROP;
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CLASSES_ROOT, HKEY_CURRENT_USER, KEY_READ, RRF_RT_REG_SZ, RegCloseKey,
    RegEnumKeyExW, RegEnumValueW, RegGetValueW, RegOpenKeyExW,
};
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::Shell::Common::ITEMIDLIST;
use windows_sys::Win32::UI::Shell::{
    ASSOCF_NONE, ASSOCSTR_APPID, ASSOCSTR_COMMAND, ASSOCSTR_DELEGATEEXECUTE,
    ASSOCSTR_FRIENDLYAPPNAME, AssocQueryStringW, DROPFILES, DragQueryFileW, FO_DELETE,
    FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FOF_WANTNUKEWARNING, ILFree,
    OAIF_ALLOW_REGISTRATION, OAIF_EXEC, OPENASINFO, SEE_MASK_CLASSNAME, SEE_MASK_FLAG_NO_UI,
    SEE_MASK_NOASYNC, SHCreateShellItemArrayFromIDLists, SHELLEXECUTEINFOW, SHFILEOPSTRUCTW,
    SHFileOperationW, SHMultiFileProperties, SHOP_FILEPATH, SHObjectProperties, SHOpenWithDialog,
    SHParseDisplayName, ShellExecuteExW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, MSG, PM_NOREMOVE, PeekMessageW, PostThreadMessageW,
    SW_SHOWNORMAL, TranslateMessage, WM_APP, WM_USER,
};

use super::Program;

/// `GetDriveTypeW` answers (in the WindowsProgramming part of the API).
const DRIVE_REMOVABLE: u32 = 2;
const DRIVE_REMOTE: u32 = 4;
/// What a paste does with the files: copy (with link) or move.
const EFFECT_COPY: u32 = 5;
const EFFECT_MOVE: u32 = 2;
/// The `IDataObject` interface.
const IID_IDATAOBJECT: windows_sys::core::GUID =
    windows_sys::core::GUID::from_u128(0x0000010e_0000_0000_c000_000000000046);
/// `BHID_DataObject`: asks a shell item array for its items as an
/// `IDataObject`.
const BHID_DATAOBJECT: windows_sys::core::GUID =
    windows_sys::core::GUID::from_u128(0xb8c0bd9f_ed24_455c_83e6_d5390c4fe8c4);

fn wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain([0]).collect()
}

fn text(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

/// Paths one after another, each ending in a zero, the list ending in
/// another: the form the clipboard and `SHFileOperationW` take.
fn path_list(paths: &[PathBuf]) -> Vec<u16> {
    let mut list = Vec::new();
    for p in paths {
        list.extend(p.as_os_str().encode_wide());
        list.push(0);
    }
    list.push(0);
    list
}

/// Memory for the clipboard holding `bytes`.
pub(crate) fn global(bytes: &[u8]) -> io::Result<*mut c_void> {
    // SAFETY: the block is as large as asked; it is written only while
    // locked and then handed over (or freed by the caller on failure).
    unsafe {
        let h = GlobalAlloc(GMEM_MOVEABLE, bytes.len());
        if h.is_null() {
            return Err(io::Error::last_os_error());
        }
        let p = GlobalLock(h).cast::<u8>();
        if p.is_null() {
            GlobalFree(h);
            return Err(io::Error::last_os_error());
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
        GlobalUnlock(h);
        Ok(h)
    }
}

/// Copy and Cut: the files on the clipboard, as Explorer puts them, with
/// the paste told to copy or to move.
pub fn copy_files(paths: &[PathBuf], cut: bool) -> io::Result<()> {
    let head = std::mem::size_of::<DROPFILES>();
    let drop = DROPFILES {
        pFiles: head as u32,
        fWide: 1,
        ..Default::default()
    };
    let mut bytes = Vec::with_capacity(head);
    // SAFETY: DROPFILES is plain data; its bytes are copied as they are.
    bytes.extend_from_slice(unsafe {
        std::slice::from_raw_parts((&raw const drop).cast::<u8>(), head)
    });
    for unit in path_list(paths) {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    let effect = if cut { EFFECT_MOVE } else { EFFECT_COPY };

    // Another program may hold the clipboard for a moment.
    let mut opened = false;
    for _ in 0..10 {
        // SAFETY: no owner window; closed below.
        if unsafe { OpenClipboard(null_mut()) } != 0 {
            opened = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    if !opened {
        return Err(io::Error::other(
            "the clipboard is in use by another program",
        ));
    }
    let result = (|| {
        // SAFETY: the clipboard is open on this thread; each block given to
        // SetClipboardData belongs to the clipboard after a success, and is
        // freed here after a failure.
        unsafe {
            EmptyClipboard();
            let files = global(&bytes)?;
            if SetClipboardData(u32::from(CF_HDROP), files).is_null() {
                GlobalFree(files);
                return Err(io::Error::last_os_error());
            }
            let format = RegisterClipboardFormatW(text("Preferred DropEffect").as_ptr());
            let how = global(&effect.to_le_bytes())?;
            if format == 0 || SetClipboardData(format, how).is_null() {
                GlobalFree(how);
                return Err(io::Error::last_os_error());
            }
        }
        Ok(())
    })();
    // SAFETY: opened above.
    unsafe { CloseClipboard() };
    result
}

/// The files on the clipboard and whether a paste moves them (Cut), as
/// Explorer reads them.
pub fn clipboard_files() -> io::Result<(Vec<PathBuf>, bool)> {
    // SAFETY: no owner window; closed below.
    if unsafe { OpenClipboard(null_mut()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the clipboard is open; the handles it gives are only read,
    // the memory locked while read.
    let result = unsafe {
        let drop = GetClipboardData(u32::from(CF_HDROP));
        if drop.is_null() {
            Err(io::Error::other("no files on the clipboard"))
        } else {
            let count = DragQueryFileW(drop, u32::MAX, null_mut(), 0);
            let mut files = Vec::new();
            for i in 0..count {
                let len = DragQueryFileW(drop, i, null_mut(), 0) as usize;
                let mut buf = vec![0u16; len + 1];
                let got = DragQueryFileW(drop, i, buf.as_mut_ptr(), buf.len() as u32) as usize;
                files.push(PathBuf::from(String::from_utf16_lossy(&buf[..got])));
            }
            let format = RegisterClipboardFormatW(text("Preferred DropEffect").as_ptr());
            let how = GetClipboardData(format);
            let mut cut = false;
            if !how.is_null() {
                let p = GlobalLock(how).cast::<u32>();
                if !p.is_null() {
                    cut = p.read_unaligned() == EFFECT_MOVE;
                    GlobalUnlock(how);
                }
            }
            Ok((files, cut))
        }
    };
    // SAFETY: opened above.
    unsafe { CloseClipboard() };
    result
}

/// The user's temp folder, as Windows gives it.
pub fn temp_folder() -> io::Result<PathBuf> {
    let mut buf = [0u16; 512];
    // SAFETY: the buffer is as long as said.
    let n = unsafe { GetTempPath2W(buf.len() as u32, buf.as_mut_ptr()) } as usize;
    if n == 0 || n > buf.len() {
        return Err(io::Error::other("the temp folder is not known"));
    }
    Ok(PathBuf::from(String::from_utf16_lossy(&buf[..n])))
}

/// Whether a path can go to the Recycle Bin, asked once per drive.
pub fn bin_check() -> impl FnMut(&Path) -> bool {
    let mut drives: std::collections::HashMap<String, bool> = std::collections::HashMap::new();
    move |path| {
        // The drive: `C:` or `\\server\share`.
        let s = path.as_os_str().to_string_lossy();
        let drive = if s.starts_with(r"\\") {
            s.split('\\').take(4).collect::<Vec<_>>().join("\\")
        } else {
            s.chars().take(2).collect()
        };
        *drives
            .entry(drive.to_lowercase())
            .or_insert_with(|| has_bin(path))
    }
}

/// Whether deleting `path` can move it to the Recycle Bin: not on a
/// network share or a mapped network drive, not on a removable drive.
fn has_bin(path: &Path) -> bool {
    let s = path.as_os_str().to_string_lossy();
    if s.starts_with(r"\\") {
        return false;
    }
    let mut root = [0u16; 512];
    let name = wide(path.as_os_str());
    // SAFETY: both buffers are as long as said and end in a zero.
    let found =
        unsafe { GetVolumePathNameW(name.as_ptr(), root.as_mut_ptr(), root.len() as u32) != 0 };
    let root: Vec<u16> = if found {
        root.to_vec()
    } else {
        // No answer (a path longer than MAX_PATH, say): the drive root
        // from the path's own letter.
        match drive_root(&s) {
            Some(r) => text(&r),
            None => return false,
        }
    };
    // SAFETY: `root` ends in a zero.
    !matches!(
        unsafe { GetDriveTypeW(root.as_ptr()) },
        DRIVE_REMOTE | DRIVE_REMOVABLE
    )
}

/// `C:\` for a path that starts with a drive letter.
fn drive_root(path: &str) -> Option<String> {
    let b = path.as_bytes();
    (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':')
        .then(|| format!("{}:\\", b[0] as char))
}

/// Why nothing is done with these items: one has a name that Windows'
/// programs take for other files' names. `*` and `?` stand for any
/// characters, and a dot or a space at the end of a name is left out.
pub fn name_refusal(paths: &[PathBuf]) -> Option<String> {
    let misread = |path: &Path| {
        path.components().any(|c| match c {
            Component::Normal(part) => {
                let part = part.to_string_lossy();
                part.contains(['*', '?']) || part.ends_with(['.', ' '])
            }
            _ => false,
        })
    };
    let path = paths.iter().find(|p| misread(p))?;
    Some(format!(
        "Nothing was done: the name \"{}\" contains * or ?, or ends in a dot or a space, so Windows would use another file. Rename it first.",
        path.display()
    ))
}

/// The longest path the Recycle Bin takes, in UTF-16 units.
const MAX_BIN_PATH: usize = 259;

/// Why none of these items is moved to the bin: a path is too long for it.
pub fn bin_refusal(paths: &[PathBuf]) -> Option<String> {
    let path = paths
        .iter()
        .find(|p| p.as_os_str().encode_wide().count() > MAX_BIN_PATH)?;
    Some(format!(
        "Nothing was deleted: the path of \"{}\" is too long for the bin. Move it to a folder with a shorter path first.",
        path.display()
    ))
}

/// Moves the items to the Recycle Bin, with no Windows dialog except the
/// one Windows shows when an item is too large for the bin (it asks before
/// deleting that item permanently).
pub fn to_bin(paths: &[PathBuf]) -> io::Result<()> {
    if paths.is_empty() {
        return Ok(());
    }
    let from = path_list(paths);
    let mut op = SHFILEOPSTRUCTW {
        wFunc: FO_DELETE,
        pFrom: from.as_ptr(),
        fFlags: (FOF_ALLOWUNDO
            | FOF_NOCONFIRMATION
            | FOF_NOERRORUI
            | FOF_SILENT
            | FOF_WANTNUKEWARNING) as u16,
        ..Default::default()
    };
    // SAFETY: `from` is a list as the call needs and outlives it.
    let code = unsafe { SHFileOperationW(&mut op) };
    if code != 0 {
        Err(io::Error::other(format!(
            "Windows could not move the items to the bin (code {code:#x})"
        )))
    } else if op.fAnyOperationsAborted != 0 {
        Err(io::Error::other("moving the items to the bin was stopped"))
    } else {
        Ok(())
    }
}

/// A registry key opened for reading, closed when dropped.
struct Key(HKEY);

impl Key {
    fn open(root: HKEY, path: &str) -> Option<Key> {
        let mut key = null_mut();
        // SAFETY: the name ends in a zero; `key` receives the handle.
        let r = unsafe { RegOpenKeyExW(root, text(path).as_ptr(), 0, KEY_READ, &mut key) };
        (r == 0).then_some(Key(key))
    }

    /// The names of the key's values.
    fn value_names(&self) -> Vec<String> {
        let mut out = Vec::new();
        for i in 0.. {
            let mut name = [0u16; 512];
            let mut len = name.len() as u32;
            // SAFETY: the buffer is as long as said; no data is asked for.
            let r = unsafe {
                RegEnumValueW(
                    self.0,
                    i,
                    name.as_mut_ptr(),
                    &mut len,
                    null(),
                    null_mut(),
                    null_mut(),
                    null_mut(),
                )
            };
            if r == ERROR_NO_MORE_ITEMS {
                break;
            }
            if r == 0 {
                out.push(String::from_utf16_lossy(&name[..len as usize]));
            }
            if i > 1000 {
                break;
            }
        }
        out
    }

    /// The names of the key's subkeys.
    fn subkeys(&self) -> Vec<String> {
        let mut out = Vec::new();
        for i in 0.. {
            let mut name = [0u16; 512];
            let mut len = name.len() as u32;
            // SAFETY: the buffer is as long as said; the rest may be null.
            let r = unsafe {
                RegEnumKeyExW(
                    self.0,
                    i,
                    name.as_mut_ptr(),
                    &mut len,
                    null(),
                    null_mut(),
                    null_mut(),
                    null_mut(),
                )
            };
            if r == ERROR_NO_MORE_ITEMS {
                break;
            }
            if r == 0 {
                out.push(String::from_utf16_lossy(&name[..len as usize]));
            }
            if i > 1000 {
                break;
            }
        }
        out
    }

    /// A text value (`None`: the key's default value).
    fn text(&self, value: Option<&str>) -> Option<String> {
        let name = value.map(text);
        let name_ptr = name.as_ref().map_or(null(), |n| n.as_ptr());
        let mut buf = [0u16; 1024];
        let mut bytes = (buf.len() * 2) as u32;
        // SAFETY: the buffer is as large as said, in bytes.
        let r = unsafe {
            RegGetValueW(
                self.0,
                null(),
                name_ptr,
                RRF_RT_REG_SZ,
                null_mut(),
                buf.as_mut_ptr().cast(),
                &mut bytes,
            )
        };
        if r != 0 {
            return None;
        }
        let units = (bytes as usize / 2).saturating_sub(1);
        let s = String::from_utf16_lossy(&buf[..units.min(buf.len())]);
        (!s.is_empty()).then_some(s)
    }
}

impl Drop for Key {
    fn drop(&mut self) {
        // SAFETY: opened by `Key::open`.
        unsafe { RegCloseKey(self.0) };
    }
}

/// What the registry says about a program class.
fn assoc(class: &str, what: i32) -> Option<String> {
    let class = text(class);
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    // SAFETY: the buffer is as long as said, in characters.
    let r = unsafe {
        AssocQueryStringW(
            ASSOCF_NONE,
            what,
            class.as_ptr(),
            null(),
            buf.as_mut_ptr(),
            &mut len,
        )
    };
    if r != 0 {
        return None;
    }
    let s = String::from_utf16_lossy(&buf[..(len as usize).saturating_sub(1).min(buf.len())]);
    (!s.is_empty()).then_some(s)
}

const FILE_EXTS: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\FileExts\";

/// For each item, the programs for its type (by extension; folders have
/// none here).
pub fn program_lists(items: &[(PathBuf, bool)]) -> Vec<Vec<Program>> {
    items
        .iter()
        .map(|(p, is_dir)| if *is_dir { Vec::new() } else { programs_for(p) })
        .collect()
}

/// The programs registered for the file's type: its own class, the user's
/// choice, and the classes and programs listed to open it.
fn programs_for(path: &Path) -> Vec<Program> {
    let Some(ext) = path.extension().and_then(OsStr::to_str) else {
        return Vec::new();
    };
    let ext = format!(".{}", ext.to_lowercase());
    let mut classes: Vec<String> = Vec::new();
    if let Some(k) = Key::open(HKEY_CLASSES_ROOT, &ext) {
        classes.extend(k.text(None));
    }
    if let Some(k) = Key::open(HKEY_CURRENT_USER, &format!("{FILE_EXTS}{ext}\\UserChoice")) {
        classes.extend(k.text(Some("ProgId")));
    }
    for root in [HKEY_CLASSES_ROOT, HKEY_CURRENT_USER] {
        let base = if root == HKEY_CLASSES_ROOT {
            ext.clone()
        } else {
            format!("{FILE_EXTS}{ext}")
        };
        if let Some(k) = Key::open(root, &format!("{base}\\OpenWithProgids")) {
            classes.extend(k.value_names().into_iter().filter(|n| !n.is_empty()));
        }
    }
    if let Some(k) = Key::open(
        HKEY_CURRENT_USER,
        &format!("{FILE_EXTS}{ext}\\OpenWithList"),
    ) {
        for name in k.value_names() {
            if name.len() == 1
                && let Some(exe) = k.text(Some(&name))
            {
                classes.push(format!(r"Applications\{exe}"));
            }
        }
    }
    if let Some(k) = Key::open(HKEY_CLASSES_ROOT, &format!("{ext}\\OpenWithList")) {
        classes.extend(
            k.subkeys()
                .into_iter()
                .map(|e| format!(r"Applications\{e}")),
        );
    }
    let mut out: Vec<Program> = Vec::new();
    for class in classes {
        if out.iter().any(|p| p.id.eq_ignore_ascii_case(&class)) {
            continue;
        }
        // A command, or (Store programs) a delegate or an app id.
        if [ASSOCSTR_COMMAND, ASSOCSTR_DELEGATEEXECUTE, ASSOCSTR_APPID]
            .iter()
            .all(|&what| assoc(&class, what).is_none())
        {
            continue;
        }
        let Some(name) = assoc(&class, ASSOCSTR_FRIENDLYAPPNAME) else {
            continue;
        };
        if out.iter().any(|p| p.name == name) {
            continue;
        }
        out.push(Program { name, id: class });
    }
    out
}

/// Opens each file with the program of class `program.id`.
pub fn open_with(program: &Program, paths: &[PathBuf]) -> io::Result<()> {
    let class = text(&program.id);
    let verb = text("open");
    // Microsoft's documentation for ShellExecuteEx asks for COM first.
    // SAFETY: no reserved pointer.
    let com = unsafe { CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32) };
    let mut result = Ok(());
    for p in paths {
        let file = wide(p.as_os_str());
        let mut info = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_CLASSNAME | SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
            lpVerb: verb.as_ptr(),
            lpFile: file.as_ptr(),
            lpClass: class.as_ptr(),
            nShow: SW_SHOWNORMAL,
            ..Default::default()
        };
        // SAFETY: every string ends in a zero and lives through the call.
        if unsafe { ShellExecuteExW(&mut info) } == 0 {
            result = Err(io::Error::last_os_error());
        }
    }
    if com >= 0 {
        // SAFETY: pairs the successful CoInitializeEx above.
        unsafe { CoUninitialize() };
    }
    result
}

/// Windows' "Open with" window for one file. It waits for the user, so
/// the caller runs it on a thread of its own.
pub fn other_program(path: &Path) -> io::Result<()> {
    let file = wide(path.as_os_str());
    let info = OPENASINFO {
        pcszFile: file.as_ptr(),
        pcszClass: null(),
        oaifInFlags: OAIF_ALLOW_REGISTRATION | OAIF_EXEC,
    };
    // SAFETY: no reserved pointer; `file` lives through the call.
    let com = unsafe { CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32) };
    // SAFETY: as above.
    let r = unsafe { SHOpenWithDialog(null_mut(), &info) };
    if com >= 0 {
        // SAFETY: pairs the successful CoInitializeEx above.
        unsafe { CoUninitialize() };
    }
    // Closing the window without a choice is not an error.
    if r < 0 && r != 0x8007_04C7_u32 as i32 {
        return Err(io::Error::other(format!(
            "Windows did not open the window \"Open with\" (code {r:#x})"
        )));
    }
    Ok(())
}

/// Why the Properties window did not show, after "could not be shown: ".
const NO_PROPERTIES: &str =
    "Windows did not open it. Check that the files are still there, then try again";

/// The most folders Properties opens windows for at once.
pub const MAX_PROPERTY_FOLDERS: usize = 10;

/// The items by folder, the folders and each folder's items in the order
/// of the list.
fn by_folder(paths: &[PathBuf]) -> Vec<Vec<PathBuf>> {
    let mut places: std::collections::HashMap<Option<&Path>, usize> =
        std::collections::HashMap::new();
    let mut groups: Vec<Vec<PathBuf>> = Vec::new();
    for p in paths {
        let place = *places.entry(p.parent()).or_insert_with(|| {
            groups.push(Vec::new());
            groups.len() - 1
        });
        groups[place].push(p.clone());
    }
    groups
}

/// Why Properties does not open for these items: they are in more folders
/// than it opens windows for.
pub fn properties_refusal(paths: &[PathBuf]) -> Option<String> {
    (by_folder(paths).len() > MAX_PROPERTY_FOLDERS).then(|| {
        format!("Properties opens for items of at most {MAX_PROPERTY_FOLDERS} folders at a time. Select fewer.")
    })
}

/// One request to the Properties thread and where its answer goes.
struct PropertiesJob {
    paths: Vec<PathBuf>,
    answer: std::sync::mpsc::Sender<io::Result<()>>,
}

/// The Properties thread: where its jobs go and the thread's id, for the
/// message that wakes it.
struct PropertiesThread {
    jobs: std::sync::Mutex<std::sync::mpsc::Sender<PropertiesJob>>,
    id: u32,
}

static PROPERTIES_THREAD: std::sync::OnceLock<Option<PropertiesThread>> =
    std::sync::OnceLock::new();

/// Starts the Properties thread. It lives as long as the program and
/// keeps handling window messages, so what Windows needs from it to build
/// a Properties window is still there after the call has returned.
fn start_properties_thread() -> Option<PropertiesThread> {
    let (jobs, waiting) = std::sync::mpsc::channel::<PropertiesJob>();
    let (ready, started) = std::sync::mpsc::channel::<u32>();
    std::thread::Builder::new()
        .name("properties".into())
        .spawn(move || {
            // SAFETY: no reserved pointer; the message structure is ours;
            // PeekMessageW makes the thread's message queue before its id
            // is given out.
            let mut message: MSG = unsafe { std::mem::zeroed() };
            unsafe {
                CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32);
                PeekMessageW(&mut message, null_mut(), WM_USER, WM_USER, PM_NOREMOVE);
                let _ = ready.send(GetCurrentThreadId());
            }
            // SAFETY: the message structure is ours and filled by
            // GetMessageW before it is handed on.
            while unsafe { GetMessageW(&mut message, null_mut(), 0, 0) } > 0 {
                if message.hwnd.is_null() && message.message == WM_APP {
                    while let Ok(job) = waiting.try_recv() {
                        let _ = job.answer.send(show_properties(&job.paths));
                    }
                } else {
                    unsafe {
                        TranslateMessage(&message);
                        DispatchMessageW(&message);
                    }
                }
            }
        })
        .ok()?;
    let id = started.recv().ok()?;
    Some(PropertiesThread {
        jobs: std::sync::Mutex::new(jobs),
        id,
    })
}

/// Windows' Properties window: of one item, or of several together; for
/// items of several folders, one window per folder. Shown from the
/// Properties thread.
pub fn properties(paths: &[PathBuf]) -> io::Result<()> {
    let failed = || io::Error::other(NO_PROPERTIES);
    let thread = PROPERTIES_THREAD
        .get_or_init(start_properties_thread)
        .as_ref()
        .ok_or_else(failed)?;
    let (answer, answered) = std::sync::mpsc::channel();
    thread
        .jobs
        .lock()
        .map_err(|_| failed())?
        .send(PropertiesJob {
            paths: paths.to_vec(),
            answer,
        })
        .map_err(|_| failed())?;
    // SAFETY: the id is that of the Properties thread, which has a
    // message queue.
    if unsafe { PostThreadMessageW(thread.id, WM_APP, 0, 0) } == 0 {
        return Err(failed());
    }
    answered.recv().map_err(|_| failed())?
}

/// The Properties windows for the items, on the calling thread.
fn show_properties(paths: &[PathBuf]) -> io::Result<()> {
    let groups = by_folder(paths);
    if groups.len() > MAX_PROPERTY_FOLDERS {
        return Err(io::Error::other("the items are in too many folders"));
    }
    let mut result = Ok(());
    for group in &groups {
        let shown = match group.as_slice() {
            [] => Ok(()),
            [one] => {
                let name = wide(one.as_os_str());
                // SAFETY: the name ends in a zero and lives through the
                // call.
                let ok = unsafe {
                    SHObjectProperties(null_mut(), SHOP_FILEPATH as u32, name.as_ptr(), null())
                };
                if ok != 0 {
                    Ok(())
                } else {
                    Err(io::Error::other(NO_PROPERTIES))
                }
            }
            many => multi_properties(many),
        };
        if result.is_ok() {
            result = shown;
        }
    }
    result
}

/// One Properties window for several items of one folder.
fn multi_properties(paths: &[PathBuf]) -> io::Result<()> {
    let object = data_object(paths)?;
    // SAFETY: `object` is a live IDataObject.
    let r = unsafe { SHMultiFileProperties(object, 0) };
    // SAFETY: drops the reference `data_object` gave.
    unsafe { release(object) };
    if r < 0 {
        return Err(io::Error::other(NO_PROPERTIES));
    }
    Ok(())
}

/// Drops one reference of a COM object.
///
/// # Safety
/// `object` is a live COM object.
pub unsafe fn release(object: *mut c_void) {
    // SAFETY: IUnknown::Release is the third entry of every COM object's
    // table.
    unsafe {
        let table = *(object as *const *const [usize; 3]);
        let release: extern "system" fn(*mut c_void) -> u32 = std::mem::transmute((*table)[2]);
        release(object);
    }
}

/// Files and folders as the shell knows them. Made on one thread, they may
/// be used on another: they are plain memory.
pub struct Items(Vec<*mut ITEMIDLIST>);

// SAFETY: the lists are memory this value alone owns.
unsafe impl Send for Items {}

impl Items {
    /// The items of these paths; fails when one is not there.
    fn all(paths: &[PathBuf]) -> io::Result<Self> {
        let mut items = Self(Vec::with_capacity(paths.len()));
        for p in paths {
            let item = Self::item(p)
                .ok_or_else(|| io::Error::other(format!("{} was not found", p.display())))?;
            items.0.push(item);
        }
        Ok(items)
    }

    /// The items of those paths that are there.
    pub fn there(paths: &[PathBuf]) -> Self {
        Self(paths.iter().filter_map(|p| Self::item(p)).collect())
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    fn item(path: &Path) -> Option<*mut ITEMIDLIST> {
        let name = wide(path.as_os_str());
        let mut item = null_mut();
        // SAFETY: the name ends in a zero; `item` receives a list that is
        // freed with these items.
        let r = unsafe { SHParseDisplayName(name.as_ptr(), null_mut(), &mut item, 0, null_mut()) };
        (r >= 0 && !item.is_null()).then_some(item)
    }

    /// The items as one `IDataObject`, which the caller releases.
    pub fn object(&self) -> io::Result<*mut c_void> {
        let list: Vec<*const ITEMIDLIST> = self.0.iter().map(|i| i.cast_const()).collect();
        let mut array: *mut c_void = null_mut();
        // SAFETY: full item lists, as many as said; `array` receives an
        // IShellItemArray that is released below.
        let r = unsafe {
            SHCreateShellItemArrayFromIDLists(list.len() as u32, list.as_ptr(), &mut array)
        };
        let mut object: *mut c_void = null_mut();
        if r >= 0 && !array.is_null() {
            // SAFETY: IShellItemArray::BindToHandler is the fourth entry
            // of the array's table; `object` receives an IDataObject.
            unsafe {
                let table = *(array as *const *const [usize; 4]);
                let bind: extern "system" fn(
                    *mut c_void,
                    *mut c_void,
                    *const windows_sys::core::GUID,
                    *const windows_sys::core::GUID,
                    *mut *mut c_void,
                ) -> i32 = std::mem::transmute((*table)[3]);
                bind(
                    array,
                    null_mut(),
                    &BHID_DATAOBJECT,
                    &IID_IDATAOBJECT,
                    &mut object,
                );
                release(array);
            }
        }
        if object.is_null() {
            Err(io::Error::other("Windows gave no object for the files"))
        } else {
            Ok(object)
        }
    }
}

impl Drop for Items {
    fn drop(&mut self) {
        for item in &self.0 {
            // SAFETY: made by SHParseDisplayName, freed once.
            unsafe { ILFree(*item) };
        }
    }
}

/// The items as one `IDataObject`, which the caller releases.
fn data_object(paths: &[PathBuf]) -> io::Result<*mut c_void> {
    Items::all(paths)?.object()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_list_ends_in_two_zeros() {
        let list = path_list(&[PathBuf::from(r"C:\a"), PathBuf::from(r"D:\bc")]);
        let want: Vec<u16> = "C:\\a\0D:\\bc\0\0".encode_utf16().collect();
        assert_eq!(list, want);
    }

    /// What an `IDataObject` gives in one clipboard format, as memory handed
    /// to `read`; `None` when the object has nothing in that format.
    fn data_of<T>(
        object: *mut c_void,
        format: u16,
        read: impl FnOnce(*mut c_void) -> T,
    ) -> Option<T> {
        #[repr(C)]
        struct Format {
            format: u16,
            device: *mut c_void,
            aspect: u32,
            index: i32,
            medium: u32,
        }
        #[repr(C)]
        struct Medium {
            medium: u32,
            handle: *mut c_void,
            owner: *mut c_void,
        }
        // DVASPECT_CONTENT, no index, TYMED_HGLOBAL.
        let format = Format {
            format,
            device: null_mut(),
            aspect: 1,
            index: -1,
            medium: 1,
        };
        let mut medium = Medium {
            medium: 0,
            handle: null_mut(),
            owner: null_mut(),
        };
        // SAFETY: IDataObject::GetData is the fourth entry of the object's
        // table; both structures have the layout Windows gives them.
        let r = unsafe {
            let table = *(object as *const *const [usize; 4]);
            let get: extern "system" fn(*mut c_void, *const Format, *mut Medium) -> i32 =
                std::mem::transmute((*table)[3]);
            get(object, &format, &mut medium)
        };
        if r < 0 || medium.handle.is_null() {
            return None;
        }
        let got = read(medium.handle);
        // SAFETY: the memory is ours to free unless it names an owner.
        unsafe {
            if medium.owner.is_null() {
                GlobalFree(medium.handle);
            } else {
                release(medium.owner);
            }
        }
        Some(got)
    }

    /// The file list (`CF_HDROP`) an `IDataObject` gives.
    fn files_of(object: *mut c_void) -> Vec<PathBuf> {
        data_of(object, CF_HDROP, |handle| {
            let mut files = Vec::new();
            // SAFETY: the handle is a file list; the buffer is as long as
            // said.
            unsafe {
                let count = DragQueryFileW(handle, u32::MAX, null_mut(), 0);
                for i in 0..count {
                    let mut buf = [0u16; 1024];
                    let n = DragQueryFileW(handle, i, buf.as_mut_ptr(), buf.len() as u32);
                    files.push(PathBuf::from(String::from_utf16_lossy(&buf[..n as usize])));
                }
            }
            files
        })
        .unwrap_or_default()
    }

    /// The object's "Shell IDList Array": how many IDs its parent folder's
    /// list has, and how many each item's list has.
    fn id_lists_of(object: *mut c_void) -> Option<(usize, Vec<usize>)> {
        let name = text("Shell IDList Array");
        // SAFETY: the name ends in a zero.
        let format = unsafe { RegisterClipboardFormatW(name.as_ptr()) } as u16;
        data_of(object, format, |handle| {
            // SAFETY: the memory holds a count, that many offsets and one
            // more, and an ID list at each offset; every ID starts with its
            // own length and a list ends with a length of zero.
            unsafe {
                let base = GlobalLock(handle) as *const u8;
                let count = (base as *const u32).read_unaligned() as usize;
                let ids = |n: usize| {
                    let offset = (base.add(4 + 4 * n) as *const u32).read_unaligned() as usize;
                    let mut at = base.add(offset);
                    let mut ids = 0;
                    loop {
                        let len = (at as *const u16).read_unaligned() as usize;
                        if len == 0 {
                            break ids;
                        }
                        ids += 1;
                        at = at.add(len);
                    }
                };
                let got = (ids(0), (1..=count).map(ids).collect());
                GlobalUnlock(handle);
                got
            }
        })
    }

    #[test]
    fn the_data_object_of_two_files_lists_both() {
        let folder = temp_folder()
            .unwrap()
            .join(format!("centersearch-properties-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let paths = vec![folder.join("one.txt"), folder.join("two.txt")];
        for p in &paths {
            std::fs::write(p, b"").unwrap();
        }
        // SAFETY: no reserved pointer.
        let com = unsafe { CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32) };
        let object = data_object(&paths).unwrap();
        let mut files = files_of(object);
        let lists = id_lists_of(object);
        // SAFETY: drops the reference `data_object` gave; pairs the
        // CoInitializeEx above.
        unsafe {
            release(object);
            if com >= 0 {
                CoUninitialize();
            }
        }
        std::fs::remove_dir_all(&folder).unwrap();
        files.sort();
        assert_eq!(files, paths);
        // As Explorer names them: the folder (not the desktop) as the
        // parent, each item one ID below it.
        let (parent, items) = lists.expect("the object has no ID lists");
        assert!(parent > 0, "the parent is the desktop");
        assert_eq!(items, [1, 1]);
    }

    #[test]
    fn properties_groups_the_items_by_folder() {
        let p = |s: &str| PathBuf::from(s);
        let paths = [p(r"C:\b\1"), p(r"C:\a\2"), p(r"C:\b\3"), p(r"C:\a\4")];
        assert_eq!(
            by_folder(&paths),
            [
                vec![p(r"C:\b\1"), p(r"C:\b\3")],
                vec![p(r"C:\a\2"), p(r"C:\a\4")]
            ]
        );
        let folders =
            |n: usize| -> Vec<PathBuf> { (0..n).map(|i| p(&format!(r"C:\{i}\a.txt"))).collect() };
        assert_eq!(properties_refusal(&folders(MAX_PROPERTY_FOLDERS)), None);
        assert_eq!(
            properties_refusal(&folders(MAX_PROPERTY_FOLDERS + 1)).as_deref(),
            Some("Properties opens for items of at most 10 folders at a time. Select fewer.")
        );
    }

    #[test]
    fn names_windows_misreads_are_refused() {
        let refused = |s: &str| name_refusal(&[PathBuf::from(r"C:\a.txt"), PathBuf::from(s)]);
        for bad in [
            r"C:\a\what?.txt",
            r"C:\a\*.txt",
            r"C:\a\name.",
            r"C:\a\name ",
            r"C:\a.\b.txt",
            r"\\nas\share\b \c",
        ] {
            let said = refused(bad).unwrap_or_else(|| panic!("{bad} is taken"));
            assert!(said.contains(bad), "{said}");
        }
        for good in [r"C:\a\.git", r"C:\", r"\\nas\share\a b.c", r"E:\a..b\c"] {
            assert_eq!(refused(good), None);
        }
    }

    #[test]
    fn a_path_too_long_for_the_bin_is_named() {
        let of = |len: usize| PathBuf::from(format!(r"C:\{}", "x".repeat(len - 3)));
        assert_eq!(bin_refusal(&[of(259)]), None);
        let long = of(260);
        let said = bin_refusal(&[of(20), long.clone()]).unwrap();
        assert!(said.contains(&long.display().to_string()), "{said}");
    }

    #[test]
    fn network_paths_have_no_bin() {
        assert!(!has_bin(Path::new(r"\\server\share\a.txt")));
    }

    #[test]
    fn the_drive_root_comes_from_the_letter() {
        assert_eq!(drive_root(r"E:\a\b.txt").as_deref(), Some(r"E:\"));
        assert_eq!(drive_root("relative"), None);
    }
}
