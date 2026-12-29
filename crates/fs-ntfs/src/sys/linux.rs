use std::fs::File;
use std::io;
use std::os::fd::AsRawFd;
use std::path::Path;

/// Writes out the pending changes of the file system mounted at `dir`
/// (`syncfs`), so its device shows them.
pub(crate) fn sync_file_system(dir: &Path) -> io::Result<()> {
    let folder = File::open(dir)?;
    // SAFETY: `folder` is an open file for the whole call; syncfs reads
    // nothing but the descriptor.
    if unsafe { libc::syncfs(folder.as_raw_fd()) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}
