use std::fs::File;
use std::io;
use std::mem::size_of;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::Path;

use windows_sys::Win32::Foundation::ERROR_HANDLE_EOF;
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS, GetFileInformationByHandle,
};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::{
    CREATE_USN_JOURNAL_DATA, FSCTL_CREATE_USN_JOURNAL, FSCTL_ENUM_USN_DATA,
    FSCTL_GET_NTFS_FILE_RECORD, FSCTL_QUERY_USN_JOURNAL, FSCTL_READ_USN_JOURNAL, MFT_ENUM_DATA_V0,
    NTFS_FILE_RECORD_INPUT_BUFFER, READ_USN_JOURNAL_DATA_V0, USN_JOURNAL_DATA_V0,
};

/// Writes out what Windows holds of the volume `device` in memory
/// (`FlushFileBuffers` through a second handle with write access, sharing
/// reads and writes), so a read from the device sees every change made.
pub(crate) fn flush_volume(device: &Path) -> io::Result<()> {
    File::options()
        .read(true)
        .write(true)
        .open(device)?
        .sync_all()
}

/// The number of the folder's file reference (record and sequence number).
pub(crate) fn file_reference(folder: &Path) -> io::Result<u64> {
    let folder = File::options()
        .access_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(folder)?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the handle is open for the call and `info` is a structure of
    // the kind the call fills in, live for the call.
    if unsafe { GetFileInformationByHandle(folder.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(u64::from(info.nFileIndexHigh) << 32 | u64::from(info.nFileIndexLow))
}

/// One `DeviceIoControl` call with a plain input structure; the bytes
/// written to `out`.
fn control<T: Copy>(volume: &File, code: u32, input: &T, out: &mut [u8]) -> io::Result<usize> {
    let mut written = 0u32;
    // SAFETY: the handle is open for the call; `input` is a plain
    // structure of the size given and `out` a buffer of the length given,
    // both live for the call; no overlapped I/O, so nothing is kept.
    let ok = unsafe {
        DeviceIoControl(
            volume.as_raw_handle(),
            code,
            (input as *const T).cast(),
            size_of::<T>() as u32,
            out.as_mut_ptr().cast(),
            out.len() as u32,
            &mut written,
            std::ptr::null_mut(),
        )
    };
    if ok != 0 {
        Ok(written as usize)
    } else {
        Err(io::Error::last_os_error())
    }
}

/// One answer of `FSCTL_ENUM_USN_DATA` into `out`: the bytes written, or
/// `None` at the end of the list.
pub(crate) fn enum_usn_data(volume: &File, from: u64, out: &mut [u8]) -> io::Result<Option<usize>> {
    let input = MFT_ENUM_DATA_V0 {
        StartFileReferenceNumber: from,
        LowUsn: 0,
        HighUsn: i64::MAX,
    };
    match control(volume, FSCTL_ENUM_USN_DATA, &input, out) {
        Ok(n) => Ok(Some(n)),
        Err(e) if e.raw_os_error() == Some(ERROR_HANDLE_EOF as i32) => Ok(None),
        Err(e) => Err(e),
    }
}

/// The change journal's id, first readable position and next position.
pub(crate) fn query_usn_journal(volume: &File) -> io::Result<(u64, i64, i64)> {
    let mut out = [0u8; size_of::<USN_JOURNAL_DATA_V0>()];
    let n = control(volume, FSCTL_QUERY_USN_JOURNAL, &(), &mut out)?;
    if n < 24 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "short journal answer",
        ));
    }
    let id = u64::from_le_bytes(out[0..8].try_into().unwrap_or_default());
    let first = i64::from_le_bytes(out[8..16].try_into().unwrap_or_default());
    let next = i64::from_le_bytes(out[16..24].try_into().unwrap_or_default());
    Ok((id, first, next))
}

/// Switches a change journal on, or changes its sizes.
pub(crate) fn create_usn_journal(volume: &File, max: u64, delta: u64) -> io::Result<()> {
    let input = CREATE_USN_JOURNAL_DATA {
        MaximumSize: max,
        AllocationDelta: delta,
    };
    control(volume, FSCTL_CREATE_USN_JOURNAL, &input, &mut []).map(|_| ())
}

/// The journal's records from position `from` into `out`, without
/// waiting: the bytes written, the first eight being the next position.
pub(crate) fn read_usn_journal(
    volume: &File,
    journal: u64,
    from: i64,
    out: &mut [u8],
) -> io::Result<usize> {
    let input = READ_USN_JOURNAL_DATA_V0 {
        StartUsn: from,
        ReasonMask: u32::MAX,
        ReturnOnlyOnClose: 0,
        Timeout: 0,
        BytesToWaitFor: 0,
        UsnJournalID: journal,
    };
    control(volume, FSCTL_READ_USN_JOURNAL, &input, out)
}

/// File record `number` as NTFS holds it now, into `out`; the bytes
/// written. `out` then holds the record number answered (the nearest one
/// in use at or below the one asked; 8 bytes), the record's length (4
/// bytes) and the record.
pub(crate) fn ntfs_file_record(volume: &File, number: u64, out: &mut [u8]) -> io::Result<usize> {
    let input = NTFS_FILE_RECORD_INPUT_BUFFER {
        FileReferenceNumber: number as i64,
    };
    control(volume, FSCTL_GET_NTFS_FILE_RECORD, &input, out)
}
