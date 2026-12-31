//! The drag on Windows: the shell's own, with the file object Properties
//! uses too.

#![allow(unsafe_code)]

use crate::actions::windows::{Items, release};
use crate::peer_files;
use std::io;
use std::path::PathBuf;
use std::ptr::null_mut;
use windows::Win32::System::Ole::DROPEFFECT;
use windows::Win32::UI::Shell::SHDoDragDrop;
use windows_sys::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows_sys::Win32::System::Ole::{
    DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE, OleInitialize, OleUninitialize,
};
use windows_sys::Win32::UI::Shell as shell;

pub enum Files {
    Own(Items),
    /// Of paired computers.
    Paired(peer_files::Files),
}

impl From<peer_files::Files> for Files {
    fn from(files: peer_files::Files) -> Self {
        Self::Paired(files)
    }
}

/// Windows runs the drag; a program that takes these files copies them.
fn drag_paired(files: &peer_files::Files) -> io::Result<()> {
    let object = files.resolve()?;
    // SAFETY: a live object; without a drop source the shell uses its own.
    unsafe { SHDoDragDrop(None, &object, None, DROPEFFECT(DROPEFFECT_COPY)) }?;
    Ok(())
}

/// Called on the window's thread, which holds the mouse.
#[derive(Default)]
pub struct Starter;

impl super::Start for Starter {
    type Files = Files;

    fn find(paths: Vec<PathBuf>) -> io::Result<Option<Files>> {
        // SAFETY: no reserved pointer; undone below when it was done.
        let com = unsafe { CoInitializeEx(null_mut(), COINIT_APARTMENTTHREADED as u32) };
        let items = Items::there(&paths);
        if com >= 0 {
            // SAFETY: pairs the successful CoInitializeEx above.
            unsafe { CoUninitialize() };
        }
        Ok((!items.is_empty()).then_some(Files::Own(items)))
    }

    /// Windows runs the drag and this window's messages until the button
    /// is let go or Esc is pressed. The program dropped on moves or copies.
    fn start(&mut self, files: Files) -> io::Result<bool> {
        // SAFETY: no reserved pointer; undone below when it was done.
        let ole = unsafe { OleInitialize(null_mut()) };
        let result = match files {
            Files::Own(items) => drag_own(&items),
            Files::Paired(files) => drag_paired(&files),
        };
        if ole >= 0 {
            // SAFETY: pairs the successful OleInitialize above.
            unsafe { OleUninitialize() };
        }
        result.map(|()| true)
    }
}

fn drag_own(files: &Items) -> io::Result<()> {
    let object = files.object()?;
    let mut effect = 0;
    // SAFETY: a live file object, released once; without a drop source the
    // shell uses its own.
    let r = unsafe {
        let r = shell::SHDoDragDrop(
            null_mut(),
            object,
            null_mut(),
            DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK,
            &mut effect,
        );
        release(object);
        r
    };
    if r < 0 {
        return Err(io::Error::other(format!("Windows refused (code {r:#x})")));
    }
    Ok(())
}
