//! Windows calls: change reports for a whole drive, volume serial numbers
//! and sizes, and the list of drives.

use std::ffi::OsStr;
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
    CM_NOTIFY_ACTION, CM_NOTIFY_ACTION_DEVICECUSTOMEVENT, CM_NOTIFY_ACTION_DEVICEQUERYREMOVE,
    CM_NOTIFY_ACTION_DEVICEQUERYREMOVEFAILED, CM_NOTIFY_ACTION_DEVICEREMOVECOMPLETE,
    CM_NOTIFY_ACTION_DEVICEREMOVEPENDING, CM_NOTIFY_EVENT_DATA, CM_NOTIFY_FILTER,
    CM_NOTIFY_FILTER_TYPE_DEVICEHANDLE, CM_Register_Notification, CM_Unregister_Notification,
    CR_SUCCESS, HCMNOTIFICATION,
};
use windows_sys::Win32::Foundation::ERROR_SUCCESS;
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_IO_INCOMPLETE, ERROR_NOTIFY_ENUM_DIR, GetLastError, HANDLE,
    INVALID_HANDLE_VALUE, STATUS_PENDING, WAIT_TIMEOUT,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OVERLAPPED, FILE_LIST_DIRECTORY,
    FILE_NOTIFY_CHANGE_ATTRIBUTES, FILE_NOTIFY_CHANGE_CREATION, FILE_NOTIFY_CHANGE_DIR_NAME,
    FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_CHANGE_SIZE,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, GetDiskFreeSpaceExW, GetDriveTypeW,
    GetLogicalDrives, GetLongPathNameW, GetVolumeInformationW, GetVolumePathNameW, OPEN_EXISTING,
    ReadDirectoryChangesW,
};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResultEx, OVERLAPPED};
use windows_sys::Win32::System::Threading::CreateEventW;
use windows_sys::Win32::UI::WindowsAndMessaging::{GUID_IO_VOLUME_DISMOUNT, GUID_IO_VOLUME_LOCK};

/// `GetDriveTypeW`: a drive with removable media.
pub(crate) const DRIVE_REMOVABLE: u32 = 2;
/// `GetDriveTypeW`: a fixed drive.
pub(crate) const DRIVE_FIXED: u32 = 3;

fn wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(Some(0)).collect()
}

fn from_wide(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    std::ffi::OsString::from_wide(&buf[..end])
        .to_string_lossy()
        .into_owned()
}

/// The top folder of the volume holding `path`, such as `E:\`.
pub(crate) fn volume_root(path: &Path) -> io::Result<PathBuf> {
    let name = wide(path.as_os_str());
    let mut buf = vec![0u16; 32_768];
    // SAFETY: `name` is zero-terminated; `buf` is writable for its length.
    let ok = unsafe { GetVolumePathNameW(name.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(PathBuf::from(from_wide(&buf)))
}

/// The volume's serial number and file system name.
pub(crate) fn volume_serial(root: &Path) -> io::Result<(u32, String)> {
    let root = wide(root.as_os_str());
    let mut serial = 0u32;
    let mut fs_name = [0u16; 64];
    // SAFETY: `root` is zero-terminated; the out pointers are valid and the
    // name buffers are given with their lengths (none for the label).
    let ok = unsafe {
        GetVolumeInformationW(
            root.as_ptr(),
            std::ptr::null_mut(),
            0,
            &mut serial,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            fs_name.as_mut_ptr(),
            fs_name.len() as u32,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((serial, from_wide(&fs_name)))
}

/// The volume's size in bytes.
pub(crate) fn volume_size(root: &Path) -> io::Result<u64> {
    let root = wide(root.as_os_str());
    let mut total = 0u64;
    // SAFETY: `root` is zero-terminated; `total` is a valid out pointer and
    // the other two may be null.
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            root.as_ptr(),
            std::ptr::null_mut(),
            &mut total,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(total)
}

/// One bit per drive letter in use, A in bit 0.
pub(crate) fn logical_drives() -> u32 {
    // SAFETY: takes nothing, returns a bit mask.
    unsafe { GetLogicalDrives() }
}

pub(crate) fn drive_type(root: &Path) -> u32 {
    let root = wide(root.as_os_str());
    // SAFETY: `root` is zero-terminated.
    unsafe { GetDriveTypeW(root.as_ptr()) }
}

/// What one wait for change reports brought.
pub(crate) enum Reported {
    /// This many bytes of reports are in the buffer.
    Bytes(usize),
    /// Reports were lost: more arrived than the buffer holds.
    Overflow,
    /// Nothing within the wait.
    Nothing,
}

/// Change reports for a folder and everything below it.
pub(crate) struct DirWatch {
    dir: HANDLE,
    event: HANDLE,
    /// Made by `Box::into_raw` and freed in `Drop`. Kept as a raw pointer:
    /// Windows writes to it while a read is under way, so no Rust reference
    /// to it may exist then.
    overlapped: *mut OVERLAPPED,
    /// Reports land here; `u64` keeps it aligned as Windows requires.
    buffer: Vec<u64>,
    pending: bool,
}

// SAFETY: the handles are plain kernel handles, usable from any thread; the
// watch is used by one thread at a time.
unsafe impl Send for DirWatch {}

impl DirWatch {
    pub(crate) fn open(path: &Path, buffer_bytes: usize) -> io::Result<Self> {
        let name = wide(path.as_os_str());
        // SAFETY: `name` is zero-terminated; null security attributes and
        // template are allowed.
        let dir = unsafe {
            CreateFileW(
                name.as_ptr(),
                FILE_LIST_DIRECTORY,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED,
                std::ptr::null_mut(),
            )
        };
        if dir == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: null attributes and name are allowed; manual reset, not
        // signalled.
        let event = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        if event.is_null() {
            let e = io::Error::last_os_error();
            // SAFETY: `dir` is a handle this function opened.
            unsafe { CloseHandle(dir) };
            return Err(e);
        }
        // SAFETY: OVERLAPPED is plain data; all zero is its documented
        // starting state.
        let mut overlapped: Box<OVERLAPPED> = Box::new(unsafe { std::mem::zeroed() });
        overlapped.hEvent = event;
        let overlapped = Box::into_raw(overlapped);
        Ok(Self {
            dir,
            event,
            overlapped,
            buffer: vec![0u64; buffer_bytes.div_ceil(8).max(1)],
            pending: false,
        })
    }

    /// The reports of the last [`Reported::Bytes`].
    pub(crate) fn bytes(&self, n: usize) -> Vec<u8> {
        self.buffer
            .iter()
            .flat_map(|w| w.to_ne_bytes())
            .take(n)
            .collect()
    }

    /// Begins a read unless one is under way. Windows notes the folder's
    /// changes from the first one on.
    pub(crate) fn begin(&mut self) -> io::Result<()> {
        if self.pending {
            return Ok(());
        }
        let filter = FILE_NOTIFY_CHANGE_FILE_NAME
            | FILE_NOTIFY_CHANGE_DIR_NAME
            | FILE_NOTIFY_CHANGE_SIZE
            | FILE_NOTIFY_CHANGE_LAST_WRITE
            | FILE_NOTIFY_CHANGE_CREATION
            | FILE_NOTIFY_CHANGE_ATTRIBUTES;
        // SAFETY: the buffer and OVERLAPPED stay in place (boxed, owned by
        // self) until the read completes or is cancelled and waited for in
        // `Drop`; the buffer is aligned and its length is given in bytes.
        let ok = unsafe {
            ReadDirectoryChangesW(
                self.dir,
                self.buffer.as_mut_ptr().cast(),
                (self.buffer.len() * 8).min(u32::MAX as usize) as u32,
                1,
                filter,
                std::ptr::null_mut(),
                self.overlapped,
                None,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        self.pending = true;
        Ok(())
    }

    /// Waits up to `wait_ms` for reports.
    pub(crate) fn wait(&mut self, wait_ms: u32) -> io::Result<Reported> {
        self.begin()?;
        let mut n = 0u32;
        // SAFETY: the OVERLAPPED belongs to the read started on this handle.
        let ok = unsafe { GetOverlappedResultEx(self.dir, self.overlapped, &mut n, wait_ms, 0) };
        if ok == 0 {
            // SAFETY: reads this thread's last error.
            let err = unsafe { GetLastError() };
            if err == WAIT_TIMEOUT || err == ERROR_IO_INCOMPLETE {
                return Ok(Reported::Nothing);
            }
            // The read is over only when Windows says so; until then the
            // buffer stays reserved for it, and `Drop` waits for it.
            // SAFETY: the OVERLAPPED is alive; its status is read without
            // making a reference, as Windows may still be writing to it.
            let status = unsafe { std::ptr::read_volatile(&raw const (*self.overlapped).Internal) };
            self.pending = status == STATUS_PENDING as usize;
            if err == ERROR_NOTIFY_ENUM_DIR {
                return Ok(Reported::Overflow);
            }
            return Err(io::Error::from_raw_os_error(err as i32));
        }
        self.pending = false;
        if n == 0 {
            // Success with nothing returned: the reports did not fit.
            return Ok(Reported::Overflow);
        }
        Ok(Reported::Bytes(n as usize))
    }
}

impl Drop for DirWatch {
    fn drop(&mut self) {
        if self.pending {
            let mut n = 0u32;
            // SAFETY: cancels the read started on this handle, then waits
            // for it to end, so the buffer is no longer written to once it
            // is freed.
            // The read ends either cancelled (ERROR_OPERATION_ABORTED) or
            // with reports that arrived meanwhile; both are fine here.
            unsafe {
                CancelIoEx(self.dir, self.overlapped);
                GetOverlappedResultEx(self.dir, self.overlapped, &mut n, u32::MAX, 0);
            }
        }
        // SAFETY: both handles were opened by `open` and are closed once; no
        // read is under way any more, so the OVERLAPPED made by
        // `Box::into_raw` is freed once.
        unsafe {
            CloseHandle(self.event);
            CloseHandle(self.dir);
            drop(Box::from_raw(self.overlapped));
        }
    }
}

/// The long form of a path that may hold short names (`LONGFO~1`). `None`
/// if the path no longer exists.
pub(crate) fn long_path(path: &Path) -> Option<PathBuf> {
    let name = wide(path.as_os_str());
    let mut buf = vec![0u16; 1024];
    loop {
        // SAFETY: `name` is zero-terminated; `buf` is writable for its
        // length.
        let n =
            unsafe { GetLongPathNameW(name.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) } as usize;
        if n == 0 {
            return None;
        }
        if n < buf.len() {
            return Some(PathBuf::from(std::ffi::OsString::from_wide(&buf[..n])));
        }
        // Too small: `n` is the room needed.
        buf.resize(n, 0);
    }
}

/// Windows' notices about removing the drive that holds a folder, through
/// the configuration manager (`CM_Register_Notification`), which works in
/// services as in programs. Registered for one handle to the folder;
/// Windows calls [`notice`] before a "Safely remove" and waits for it to
/// return. The handle is closed before it returns.
pub struct RemovalNotices {
    /// Boxed: Windows holds its address until the registration ends.
    state: Box<NoticeState>,
    registration: HCMNOTIFICATION,
}

// SAFETY: the registration is only a token given back to Windows (in
// `Drop`); the state is shared through its own locks.
unsafe impl Send for RemovalNotices {}

struct NoticeState {
    /// The handle registered for notices, as a number; 0 once closed.
    handle: std::sync::Mutex<usize>,
    on_removal: Box<dyn Fn() + Send + Sync>,
}

impl NoticeState {
    fn let_go(&self) {
        let mut handle = self
            .handle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *handle != 0 {
            // SAFETY: opened in `start`, closed once: set to 0 right after.
            unsafe { CloseHandle(*handle as HANDLE) };
            *handle = 0;
        }
    }
}

/// `CreateFileW` access: read attributes only.
const FILE_READ_ATTRIBUTES: u32 = 0x80;

impl RemovalNotices {
    /// `on_removal` runs on a thread of Windows' when it asks to remove the
    /// drive, removes it or locks it; Windows waits for it to return.
    pub fn start(root: &Path, on_removal: Box<dyn Fn() + Send + Sync>) -> io::Result<Self> {
        let name = wide(root.as_os_str());
        // SAFETY: `name` is zero-terminated; null security attributes and
        // template are allowed.
        let handle = unsafe {
            CreateFileW(
                name.as_ptr(),
                FILE_READ_ATTRIBUTES,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS,
                std::ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        let state = Box::new(NoticeState {
            handle: std::sync::Mutex::new(handle as usize),
            on_removal,
        });
        // SAFETY: CM_NOTIFY_FILTER is plain data, all zero a valid start.
        let mut filter: CM_NOTIFY_FILTER = unsafe { std::mem::zeroed() };
        filter.cbSize = std::mem::size_of::<CM_NOTIFY_FILTER>() as u32;
        filter.FilterType = CM_NOTIFY_FILTER_TYPE_DEVICEHANDLE;
        filter.u.DeviceHandle.hTarget = handle;
        let mut registration: HCMNOTIFICATION = std::ptr::null_mut();
        // SAFETY: `filter` is valid for the call; the state's address stays
        // valid until `Drop` ends the registration.
        let done = unsafe {
            CM_Register_Notification(
                &filter,
                (&raw const *state).cast(),
                Some(notice),
                &mut registration,
            )
        };
        if done != CR_SUCCESS {
            state.let_go();
            return Err(io::Error::other(format!(
                "CM_Register_Notification failed ({done})"
            )));
        }
        Ok(Self {
            state,
            registration,
        })
    }

    /// Whether the handle registered for notices is open.
    pub fn holds_drive(&self) -> bool {
        *self
            .state
            .handle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            != 0
    }

    /// Gives `notice` to the registration as Windows does; `true`: the
    /// drive may go.
    pub fn send(&self, given: crate::DeviceNotice) -> bool {
        use crate::DeviceNotice::*;
        let (action, event) = match given {
            RemovalAsked => (CM_NOTIFY_ACTION_DEVICEQUERYREMOVE, None),
            RemovalRefused => (CM_NOTIFY_ACTION_DEVICEQUERYREMOVEFAILED, None),
            RemovalPending => (CM_NOTIFY_ACTION_DEVICEREMOVEPENDING, None),
            Removed => (CM_NOTIFY_ACTION_DEVICEREMOVECOMPLETE, None),
            Locked => (
                CM_NOTIFY_ACTION_DEVICECUSTOMEVENT,
                Some(GUID_IO_VOLUME_LOCK),
            ),
            Dismounted => (
                CM_NOTIFY_ACTION_DEVICECUSTOMEVENT,
                Some(GUID_IO_VOLUME_DISMOUNT),
            ),
        };
        // SAFETY: CM_NOTIFY_EVENT_DATA is plain data, all zero a valid start.
        let mut data: CM_NOTIFY_EVENT_DATA = unsafe { std::mem::zeroed() };
        data.FilterType = CM_NOTIFY_FILTER_TYPE_DEVICEHANDLE;
        if let Some(g) = event {
            data.u.DeviceHandle.EventGuid = g;
            data.u.DeviceHandle.NameOffset = -1;
        }
        // SAFETY: the context is this registration's state, as Windows
        // passes it; `data` is valid for the call.
        let answer = unsafe {
            notice(
                self.registration,
                (&raw const *self.state).cast(),
                action,
                &data,
                std::mem::size_of::<CM_NOTIFY_EVENT_DATA>() as u32,
            )
        };
        answer == ERROR_SUCCESS
    }
}

impl Drop for RemovalNotices {
    fn drop(&mut self) {
        // SAFETY: registered in `start`; this waits for a running `notice`
        // to return, so the state outlives every call.
        unsafe { CM_Unregister_Notification(self.registration) };
        self.state.let_go();
    }
}

/// Windows' notices for one registration. Removal asked, pending or done,
/// or a lock or dismount of the volume: the drive is let go. The answer is
/// always yes: nothing of the drive is held when it returns.
unsafe extern "system" fn notice(
    _registration: HCMNOTIFICATION,
    context: *const core::ffi::c_void,
    action: CM_NOTIFY_ACTION,
    data: *const CM_NOTIFY_EVENT_DATA,
    _size: u32,
) -> u32 {
    // SAFETY: the context is the state given at registration, alive until
    // the registration ends.
    let Some(state) = (unsafe { context.cast::<NoticeState>().as_ref() }) else {
        return ERROR_SUCCESS;
    };
    let lets_go = match action {
        CM_NOTIFY_ACTION_DEVICEQUERYREMOVE
        | CM_NOTIFY_ACTION_DEVICEREMOVEPENDING
        | CM_NOTIFY_ACTION_DEVICEREMOVECOMPLETE => true,
        CM_NOTIFY_ACTION_DEVICECUSTOMEVENT => {
            // SAFETY: Windows' data for this notice, or `send`'s.
            match unsafe { data.as_ref() } {
                Some(d) if d.FilterType == CM_NOTIFY_FILTER_TYPE_DEVICEHANDLE => {
                    // SAFETY: a handle notice holds the DeviceHandle part.
                    let g = unsafe { d.u.DeviceHandle.EventGuid };
                    same_guid(&g, &GUID_IO_VOLUME_LOCK) || same_guid(&g, &GUID_IO_VOLUME_DISMOUNT)
                }
                _ => false,
            }
        }
        _ => false,
    };
    if lets_go {
        (state.on_removal)();
        state.let_go();
    }
    ERROR_SUCCESS
}

fn same_guid(a: &windows_sys::core::GUID, b: &windows_sys::core::GUID) -> bool {
    (a.data1, a.data2, a.data3, a.data4) == (b.data1, b.data2, b.data3, b.data4)
}
