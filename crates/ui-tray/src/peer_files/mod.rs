//! Files of paired computers for other programs: on the clipboard, and
//! dragged out of the window. Their contents are fetched when the program
//! they are pasted or dropped into reads them; they are only copied.

#[cfg(windows)]
#[path = "windows.rs"]
mod imp;
#[cfg(not(windows))]
#[path = "linux.rs"]
mod imp;

pub use imp::*;
