//! The files of paired computers for File Explorer: their names when it
//! pastes or takes a drop, their contents while it reads them.
//!
//! Each copy or drag has a thread of its own, on which its object lives: a
//! computer that answers slowly holds neither the window nor another paste.

#![allow(unsafe_code)]

use std::cell::{Cell, RefCell, RefMut};
use std::collections::{HashSet, VecDeque};
use std::ffi::c_void;
use std::io;
use std::mem::{ManuallyDrop, size_of};
use std::ptr::null_mut;
use std::rc::Rc;
use std::sync::mpsc;

use windows::Win32::Foundation::{
    DATA_S_SAMEFORMATETC, DV_E_FORMATETC, DV_E_LINDEX, E_ACCESSDENIED, E_FAIL, E_NOTIMPL,
    ERROR_FILE_NOT_FOUND, ERROR_SHARING_VIOLATION, ERROR_UNEXP_NET_ERR, FILETIME, HGLOBAL,
    OLE_E_ADVISENOTSUPPORTED, S_FALSE, S_OK, STG_E_INVALIDFUNCTION,
};
use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL};
use windows::Win32::System::Com::{
    DATADIR_GET, DVASPECT_CONTENT, FORMATETC, IAdviseSink, IBindCtx, IDataObject, IDataObject_Impl,
    IEnumFORMATETC, IEnumSTATDATA, ISequentialStream_Impl, IStream, IStream_Impl, LOCKTYPE,
    STATFLAG, STATSTG, STGC, STGMEDIUM, STGMEDIUM_0, STGTY_STREAM, STREAM_SEEK, STREAM_SEEK_CUR,
    STREAM_SEEK_END, STREAM_SEEK_SET, TYMED_HGLOBAL, TYMED_ISTREAM,
};
use windows::Win32::System::DataExchange::RegisterClipboardFormatW;
use windows::Win32::System::Ole::{OleInitialize, OleSetClipboard, OleUninitialize};
use windows::Win32::UI::Shell::{
    CFSTR_ZONEIDENTIFIER, FD_ATTRIBUTES, FD_FILESIZE, FD_PROGRESSUI, FD_UNICODE, FD_WRITESTIME,
    FILEDESCRIPTORW, IDataObjectAsyncCapability, IDataObjectAsyncCapability_Impl,
    SHCreateStdEnumFmtEtc,
};
use windows::core::{AgileReference, BOOL, HRESULT, PCWSTR, Ref, Result, implement, w};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, MSG, PostQuitMessage, TranslateMessage,
};

use crate::actions::windows::global;
use crate::copying::reading::{MOST, Reader, Remote};
use crate::copying::{Item, Why, names};

/// The longest path File Explorer is told, without the zero after it.
const LONGEST: usize = 259;
/// Of so many chosen files the size is asked for before the paste begins;
/// File Explorer waits for it.
const ASKED: usize = 64;
/// A paste copies.
const COPY: u32 = 1;
/// Of another computer: Windows warns before it runs such a file, as after
/// "Copy to folder…".
const FOREIGN: u32 = 3;

/// An item as File Explorer is told of it, below the folder pasted into.
struct Laid {
    path: String,
    item: Item,
}

/// The items and everything in their folders, each folder before what is in
/// it. What cannot be given stands there as a file that is not read: so File
/// Explorer names it and goes on with the others.
fn laid_out(remote: &Remote, items: &[Item]) -> Vec<Laid> {
    let mut out: Vec<Laid> = Vec::new();
    let mut taken = HashSet::new();
    let mut waiting: VecDeque<(String, Item)> = items
        .iter()
        .map(|item| (String::new(), item.clone()))
        .collect();
    while let Some((folder, mut item)) = waiting.pop_front() {
        let mut path = free_path(&mut taken, &folder, &item.name);
        if path.encode_utf16().count() > LONGEST {
            item.refused = Some(Why::CannotSave);
            path = free_path(&mut taken, "", &item.name);
        }
        // Its size, for the progress File Explorer shows.
        if out.len() < ASKED && item.refused.is_none() {
            match remote.sized(item.clone()) {
                Ok(now) => item = now,
                Err(why) => item.refused = Some(why),
            }
        }
        if item.folder && out.len() + waiting.len() >= MOST {
            item.refused = Some(Why::NotAvailable);
        }
        if item.folder && item.refused.is_none() {
            match remote.list(&item) {
                Ok(entries) => {
                    let below = format!("{path}\\");
                    let entries = entries.iter().map(|e| (below.clone(), item.child(e)));
                    waiting.extend(entries);
                }
                Err(why) => item.refused = Some(why),
            }
        }
        item.folder &= item.refused.is_none();
        out.push(Laid { path, item });
    }
    out
}

/// Names that Windows takes for the same one are numbered.
fn free_path(taken: &mut HashSet<String>, folder: &str, name: &str) -> String {
    let name = names::safe_name(name);
    let mut n = 1;
    loop {
        let path = format!("{folder}{}", names::numbered(&name, n));
        if taken.insert(path.to_lowercase()) {
            return path;
        }
        n += 1;
    }
}

/// Its date modified: from 1601 on, in steps of 100 nanoseconds.
fn modified(item: &Item) -> Option<FILETIME> {
    let since = item.modified.0.checked_add(11_644_473_600)?;
    let steps = u64::try_from(since).ok()?.checked_mul(10_000_000)?;
    Some(FILETIME {
        dwLowDateTime: steps as u32,
        dwHighDateTime: (steps >> 32) as u32,
    })
}

fn descriptor(laid: &Laid) -> FILEDESCRIPTORW {
    let item = &laid.item;
    let mut flags = FD_ATTRIBUTES.0 | FD_PROGRESSUI.0 | FD_UNICODE.0;
    let mut told = FILEDESCRIPTORW {
        dwFileAttributes: if item.folder {
            FILE_ATTRIBUTE_DIRECTORY.0
        } else {
            FILE_ATTRIBUTE_NORMAL.0
        },
        ..Default::default()
    };
    if !item.folder {
        if item.exact {
            flags |= FD_FILESIZE.0;
            told.nFileSizeHigh = (item.size >> 32) as u32;
            told.nFileSizeLow = item.size as u32;
        }
        if let Some(modified) = modified(item) {
            flags |= FD_WRITESTIME.0;
            told.ftLastWriteTime = modified;
        }
    }
    told.dwFlags = flags as u32;
    let mut name = [0u16; LONGEST + 1];
    for (to, unit) in name.iter_mut().zip(laid.path.encode_utf16().take(LONGEST)) {
        *to = unit;
    }
    told.cFileName = name;
    told
}

/// The clipboard formats, by the numbers Windows gave them.
#[derive(Clone, Copy)]
struct Formats {
    names: u16,
    contents: u16,
    effect: u16,
    zone: u16,
}

impl Formats {
    fn get() -> Self {
        // SAFETY: the names end in a zero.
        let number = |name: PCWSTR| unsafe { RegisterClipboardFormatW(name) } as u16;
        Self {
            names: number(w!("FileGroupDescriptorW")),
            contents: number(w!("FileContents")),
            effect: number(w!("Preferred DropEffect")),
            zone: number(CFSTR_ZONEIDENTIFIER),
        }
    }

    fn all(self) -> [FORMATETC; 4] {
        let of = |format, tymed| FORMATETC {
            cfFormat: format,
            ptd: null_mut(),
            dwAspect: DVASPECT_CONTENT.0,
            lindex: -1,
            tymed,
        };
        [
            of(self.names, TYMED_HGLOBAL.0 as u32),
            of(self.contents, TYMED_ISTREAM.0 as u32),
            of(self.effect, TYMED_HGLOBAL.0 as u32),
            of(self.zone, TYMED_HGLOBAL.0 as u32),
        ]
    }
}

/// Kept by the object and by each of its streams; the last one ends their
/// thread.
struct Alive;

impl Drop for Alive {
    fn drop(&mut self) {
        // SAFETY: only tells the thread's message loop to end.
        unsafe { PostQuitMessage(0) };
    }
}

#[implement(IDataObject, IDataObjectAsyncCapability, Agile = false)]
struct Object {
    remote: Remote,
    items: Vec<Item>,
    formats: Formats,
    /// As told last: the contents are asked for by their place in it. It
    /// stays as it is while a paste reads.
    laid: RefCell<Vec<Laid>>,
    alive: Rc<Alive>,
    /// File Explorer reads in the background.
    in_background: Cell<bool>,
    /// How many pastes are reading.
    reading: Cell<u32>,
}

fn in_memory(bytes: &[u8]) -> Result<STGMEDIUM> {
    let memory = global(bytes).map_err(|_| E_FAIL)?;
    Ok(STGMEDIUM {
        tymed: TYMED_HGLOBAL.0 as u32,
        u: STGMEDIUM_0 {
            hGlobal: HGLOBAL(memory),
        },
        pUnkForRelease: ManuallyDrop::new(None),
    })
}

impl Object_Impl {
    fn names(&self) -> Result<STGMEDIUM> {
        let mut laid = self.laid.try_borrow_mut().map_err(|_| E_FAIL)?;
        let is_read = self.reading.get() > 0 || Rc::strong_count(&self.alive) > 1;
        if !is_read || laid.is_empty() {
            *laid = laid_out(&self.remote, &self.items);
        }
        let mut bytes = (laid.len() as u32).to_le_bytes().to_vec();
        for one in laid.iter() {
            let told = descriptor(one);
            // SAFETY: plain data without gaps, read as its bytes.
            bytes.extend_from_slice(unsafe {
                std::slice::from_raw_parts((&raw const told).cast(), size_of::<FILEDESCRIPTORW>())
            });
        }
        in_memory(&bytes)
    }

    fn contents(&self, place: i32) -> Result<STGMEDIUM> {
        let laid = self.laid.try_borrow().map_err(|_| E_FAIL)?;
        let one = usize::try_from(place).ok().and_then(|i| laid.get(i));
        let one = one.filter(|one| !one.item.folder).ok_or(DV_E_LINDEX)?;
        let stream: IStream = Stream {
            remote: self.remote.clone(),
            item: one.item.clone(),
            reader: RefCell::new(None),
            at: Cell::new(0),
            _alive: self.alive.clone(),
        }
        .into();
        Ok(STGMEDIUM {
            tymed: TYMED_ISTREAM.0 as u32,
            u: STGMEDIUM_0 {
                pstm: ManuallyDrop::new(Some(stream)),
            },
            pUnkForRelease: ManuallyDrop::new(None),
        })
    }

    fn has(&self, asked: &FORMATETC) -> bool {
        let has = |f: &FORMATETC| f.cfFormat == asked.cfFormat && f.tymed & asked.tymed != 0;
        asked.dwAspect == DVASPECT_CONTENT.0 && self.formats.all().iter().any(has)
    }
}

impl IDataObject_Impl for Object_Impl {
    fn GetData(&self, asked: *const FORMATETC) -> Result<STGMEDIUM> {
        // SAFETY: the caller gives a format, or nothing.
        let asked = unsafe { asked.as_ref() }.ok_or(E_FAIL)?;
        if !self.has(asked) {
            return Err(DV_E_FORMATETC.into());
        }
        match asked.cfFormat {
            f if f == self.formats.names => self.names(),
            f if f == self.formats.contents => self.contents(asked.lindex),
            f if f == self.formats.zone => in_memory(&FOREIGN.to_le_bytes()),
            _ => in_memory(&COPY.to_le_bytes()),
        }
    }

    fn GetDataHere(&self, _: *const FORMATETC, _: *mut STGMEDIUM) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn QueryGetData(&self, asked: *const FORMATETC) -> HRESULT {
        // SAFETY: the caller gives a format, or nothing.
        match unsafe { asked.as_ref() } {
            Some(asked) if self.has(asked) => S_OK,
            _ => DV_E_FORMATETC,
        }
    }

    fn GetCanonicalFormatEtc(&self, _: *const FORMATETC, out: *mut FORMATETC) -> HRESULT {
        // SAFETY: the caller gives room for a format, or nothing.
        if let Some(out) = unsafe { out.as_mut() } {
            out.ptd = null_mut();
        }
        DATA_S_SAMEFORMATETC
    }

    /// How the paste went, which changes nothing here.
    fn SetData(&self, _: *const FORMATETC, _: *const STGMEDIUM, _: BOOL) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn EnumFormatEtc(&self, direction: u32) -> Result<IEnumFORMATETC> {
        if direction != DATADIR_GET.0 as u32 {
            return Err(E_NOTIMPL.into());
        }
        // SAFETY: the formats are copied by the call.
        unsafe { SHCreateStdEnumFmtEtc(&self.formats.all()) }
    }

    fn DAdvise(&self, _: *const FORMATETC, _: u32, _: Ref<'_, IAdviseSink>) -> Result<u32> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }

    fn DUnadvise(&self, _: u32) -> Result<()> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }

    fn EnumDAdvise(&self) -> Result<IEnumSTATDATA> {
        Err(OLE_E_ADVISENOTSUPPORTED.into())
    }
}

impl IDataObjectAsyncCapability_Impl for Object_Impl {
    fn SetAsyncMode(&self, on: BOOL) -> Result<()> {
        self.in_background.set(on.as_bool());
        Ok(())
    }

    fn GetAsyncMode(&self) -> Result<BOOL> {
        Ok(self.in_background.get().into())
    }

    fn StartOperation(&self, _: Ref<'_, IBindCtx>) -> Result<()> {
        self.reading.set(self.reading.get() + 1);
        Ok(())
    }

    fn InOperation(&self) -> Result<BOOL> {
        Ok((self.reading.get() > 0).into())
    }

    fn EndOperation(&self, _: HRESULT, _: Ref<'_, IBindCtx>, _: u32) -> Result<()> {
        self.reading.set(self.reading.get().saturating_sub(1));
        Ok(())
    }
}

/// The contents of one file. That computer is asked for it at the first
/// read.
#[implement(IStream, Agile = false)]
struct Stream {
    remote: Remote,
    item: Item,
    reader: RefCell<Option<Reader>>,
    at: Cell<u64>,
    _alive: Rc<Alive>,
}

fn code(why: Why) -> HRESULT {
    match why {
        Why::NotAllowed
        | Why::Program
        | Why::OnlineOnly
        | Why::CannotSave
        | Why::NoSpace
        | Why::NoFuse => E_ACCESSDENIED,
        Why::NotAvailable => ERROR_FILE_NOT_FOUND.to_hresult(),
        Why::Locked => ERROR_SHARING_VIOLATION.to_hresult(),
        Why::Interrupted => ERROR_UNEXP_NET_ERR.to_hresult(),
    }
}

impl Stream_Impl {
    /// The file, opened when it was not yet.
    fn reader(&self) -> std::result::Result<RefMut<'_, Reader>, HRESULT> {
        let mut reader = self.reader.try_borrow_mut().map_err(|_| E_FAIL)?;
        if reader.is_none() {
            let file = self.remote.open(&self.item).map_err(code)?;
            // Another size than the one told would be cut short unnoticed.
            if self.item.exact && file.size != self.item.size {
                return Err(code(Why::Interrupted));
            }
            *reader = Some(file);
        }
        RefMut::filter_map(reader, Option::as_mut).map_err(|_| E_FAIL)
    }

    /// Fills `to` unless the file ends before; how much of it.
    fn fill(&self, to: &mut [u8]) -> std::result::Result<usize, HRESULT> {
        let mut reader = self.reader()?;
        let mut done = 0;
        while done < to.len() {
            let bytes = reader.read(self.at.get(), to.len() - done);
            let bytes = bytes.map_err(code)?;
            if bytes.is_empty() {
                break;
            }
            to[done..done + bytes.len()].copy_from_slice(bytes);
            done += bytes.len();
            self.at.set(self.at.get() + bytes.len() as u64);
        }
        Ok(done)
    }

    fn size(&self) -> std::result::Result<u64, HRESULT> {
        if self.item.exact {
            return Ok(self.item.size);
        }
        Ok(self.reader()?.size)
    }
}

impl ISequentialStream_Impl for Stream_Impl {
    fn Read(&self, to: *mut c_void, count: u32, read: *mut u32) -> HRESULT {
        if to.is_null() {
            return E_FAIL;
        }
        // SAFETY: the caller gives room for `count` bytes; zeros first, as
        // they may hold anything.
        let room = unsafe {
            std::ptr::write_bytes(to.cast::<u8>(), 0, count as usize);
            std::slice::from_raw_parts_mut(to.cast::<u8>(), count as usize)
        };
        let filled = self.fill(room);
        // SAFETY: the caller gives room for the number, or nothing.
        if let Some(read) = unsafe { read.as_mut() } {
            *read = *filled.as_ref().unwrap_or(&0) as u32;
        }
        match filled {
            Ok(n) if n < count as usize => S_FALSE,
            Ok(_) => S_OK,
            Err(code) => code,
        }
    }

    fn Write(&self, _: *const c_void, _: u32, _: *mut u32) -> HRESULT {
        E_ACCESSDENIED
    }
}

impl IStream_Impl for Stream_Impl {
    fn Seek(&self, by: i64, from: STREAM_SEEK, now: *mut u64) -> Result<()> {
        let from = match from {
            STREAM_SEEK_SET => 0,
            STREAM_SEEK_CUR => self.at.get(),
            STREAM_SEEK_END => self.size()?,
            _ => return Err(STG_E_INVALIDFUNCTION.into()),
        };
        let at = from.checked_add_signed(by).ok_or(STG_E_INVALIDFUNCTION)?;
        self.at.set(at);
        // SAFETY: the caller gives room for the place, or nothing.
        if let Some(now) = unsafe { now.as_mut() } {
            *now = at;
        }
        Ok(())
    }

    fn Stat(&self, out: *mut STATSTG, _: &STATFLAG) -> Result<()> {
        // SAFETY: the caller gives room for the facts, or nothing.
        let out = unsafe { out.as_mut() }.ok_or(E_FAIL)?;
        *out = STATSTG {
            r#type: STGTY_STREAM.0 as u32,
            cbSize: self.size()?,
            mtime: modified(&self.item).unwrap_or_default(),
            ..Default::default()
        };
        Ok(())
    }

    fn SetSize(&self, _: u64) -> Result<()> {
        Err(E_ACCESSDENIED.into())
    }

    fn CopyTo(&self, _: Ref<'_, IStream>, _: u64, _: *mut u64, _: *mut u64) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn Commit(&self, _: &STGC) -> Result<()> {
        Ok(())
    }

    fn Revert(&self) -> Result<()> {
        Ok(())
    }

    fn LockRegion(&self, _: u64, _: u64, _: &LOCKTYPE) -> Result<()> {
        Err(STG_E_INVALIDFUNCTION.into())
    }

    fn UnlockRegion(&self, _: u64, _: u64, _: u32) -> Result<()> {
        Err(STG_E_INVALIDFUNCTION.into())
    }

    fn Clone(&self) -> Result<IStream> {
        Err(E_NOTIMPL.into())
    }
}

fn object(remote: Remote, items: Vec<Item>) -> IDataObject {
    Object {
        remote,
        items,
        formats: Formats::get(),
        laid: RefCell::default(),
        alive: Rc::new(Alive),
        in_background: Cell::new(true),
        reading: Cell::new(0),
    }
    .into()
}

/// Paired computers' files to be dragged.
pub type Files = AgileReference<IDataObject>;

/// Hands the object of these items to `give` on a thread that is there for
/// as long as anybody has the object or reads one of its files.
fn on_its_thread<T: Send + 'static>(
    items: Vec<Item>,
    give: impl FnOnce(&IDataObject) -> Result<T> + Send + 'static,
) -> io::Result<T> {
    let (back, answer) = mpsc::channel();
    std::thread::Builder::new()
        .name("peer-files".into())
        .spawn(move || {
            // SAFETY: undone below.
            if unsafe { OleInitialize(None) }.is_err() {
                return;
            }
            let object = object(Remote::default(), items);
            let _ = back.send(give(&object));
            drop(object);
            let mut message = MSG::default();
            // SAFETY: the message is filled by GetMessageW before it is
            // handed on; the last line pairs the OleInitialize above.
            unsafe {
                while GetMessageW(&mut message, null_mut(), 0, 0) > 0 {
                    TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
                OleUninitialize();
            }
        })?;
    let given = answer.recv();
    given
        .map_err(|_| io::Error::other("Windows did not take the files"))?
        .map_err(io::Error::other)
}

/// Puts the files on the clipboard.
pub fn copy(items: Vec<Item>) -> io::Result<()> {
    // SAFETY: OLE runs on this thread, and the clipboard keeps the object.
    on_its_thread(items, |object| unsafe { OleSetClipboard(object) })
}

/// The files for a drag.
pub fn to_drag(items: Vec<Item>) -> io::Result<Files> {
    on_its_thread(items, AgileReference::new)
}

/// Windows always takes them.
pub fn missing() -> Option<Why> {
    None
}

#[cfg(test)]
mod tests {
    use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
    use windows::Win32::System::Ole::ReleaseStgMedium;

    use super::*;
    use crate::copying::reading::tests::{TEXT, computer, item, right};

    fn told(remote: &Remote, items: &[Item]) -> Vec<(String, bool, Option<Why>)> {
        let laid = laid_out(remote, items);
        let told = laid
            .into_iter()
            .map(|l| (l.path, l.item.folder, l.item.refused));
        told.collect()
    }

    #[test]
    fn everything_in_a_folder_is_told_below_it() {
        let c = computer(right());
        let items = [item("docs", true), item("plan.txt", false)];
        let of = |path: &str, folder| (path.to_owned(), folder, None);
        assert_eq!(
            told(&c.remote, &items),
            [
                of("docs", true),
                of("plan.txt", false),
                of(r"docs\a.txt", false),
                of(r"docs\sub", true),
                of(r"docs\sub\b.txt", false),
            ]
        );
    }

    #[test]
    fn what_cannot_be_given_is_told_as_a_file_that_fails() {
        let c = computer(right());
        let gone = [item("gone", true), item("PLAN.txt", false)];
        let plan = item("plan.txt", false);
        let items = [&gone[..], &[plan]].concat();
        assert_eq!(
            told(&c.remote, &items),
            [
                ("gone".into(), false, Some(Why::NotAvailable)),
                ("PLAN.txt".into(), false, None),
                ("plan (2).txt".into(), false, None),
            ]
        );
        let long = Item {
            name: "x".repeat(254),
            path: "/data/docs".into(),
            ..item("docs", true)
        };
        let all = told(&c.remote, &[long]);
        assert!(all.iter().all(|(path, ..)| path.len() <= LONGEST));
        // "a.txt" fits below it no more.
        assert_eq!(all[1], (r"a.txt".into(), false, Some(Why::CannotSave)));
    }

    #[test]
    fn folders_without_an_end_are_told_up_to_a_limit() {
        let c = computer(right());
        let all = told(&c.remote, &[item("endless", true)]);
        assert!(all.len() < 2 * MOST, "{}", all.len());
        let refused = |(_, _, why): &&(String, bool, Option<Why>)| why.is_some();
        assert!(all.iter().find(refused).is_some());
    }

    #[test]
    fn a_paste_keeps_its_places_while_another_one_begins() {
        let c = computer(right());
        let object = object(c.remote.clone(), vec![item("docs", true)]);
        let [names, mut contents, ..] = Formats::get().all();
        let asks = || {
            c.asked.lock().unwrap().clear();
            // SAFETY: the object lives on this thread; what it gives is
            // released once.
            unsafe { ReleaseStgMedium(&mut object.GetData(&names).unwrap()) };
            !c.asked.lock().unwrap().is_empty()
        };
        assert!(asks());
        assert!(asks(), "nothing is pasted: as it is now");
        contents.lindex = 1;
        // SAFETY: as above.
        let mut file = unsafe { object.GetData(&contents) }.unwrap();
        assert!(!asks(), "its first file is being read");
        // SAFETY: as above.
        unsafe { ReleaseStgMedium(&mut file) };
        assert!(asks());

        let paste: IDataObjectAsyncCapability = windows::core::Interface::cast(&object).unwrap();
        // SAFETY: as above.
        unsafe {
            paste.StartOperation(None).unwrap();
            assert!(!asks(), "between two files");
            paste.EndOperation(S_OK, None, COPY).unwrap();
        }
        assert!(asks());
    }

    #[test]
    fn a_file_of_another_size_than_told_is_not_read() {
        let c = computer(right());
        let grown = Item {
            size: 3,
            exact: true,
            ..item("plan.txt", false)
        };
        let object = object(c.remote.clone(), vec![grown]);
        let [names, mut contents, ..] = Formats::get().all();
        contents.lindex = 0;
        let mut room = [0u8; 100];
        // SAFETY: the object lives on this thread; what it gives is
        // released once.
        unsafe {
            ReleaseStgMedium(&mut object.GetData(&names).unwrap());
            let mut given = object.GetData(&contents).unwrap();
            let stream = given.u.pstm.as_ref().unwrap().clone();
            let read = stream.Read(room.as_mut_ptr().cast(), 100, None);
            assert_eq!(read, ERROR_UNEXP_NET_ERR.to_hresult());
            drop(stream);
            ReleaseStgMedium(&mut given);
        }
    }

    #[test]
    fn the_object_gives_names_first_and_contents_when_they_are_read() {
        let c = computer(right());
        let object = object(c.remote.clone(), vec![item("plan.txt", false)]);
        let [names, mut contents, effect, zone] = Formats::get().all();
        // SAFETY: the object lives on this thread; what it gives is read
        // within its size and released once.
        unsafe {
            for format in [&names, &contents, &effect, &zone] {
                assert_eq!(object.QueryGetData(format), S_OK);
            }
            let mut given = object.GetData(&zone).unwrap();
            let number = GlobalLock(given.u.hGlobal).cast::<u32>();
            assert_eq!(number.read_unaligned(), 3, "of another computer");
            let _ = GlobalUnlock(given.u.hGlobal);
            ReleaseStgMedium(&mut given);
            let mut given = object.GetData(&names).unwrap();
            let memory = given.u.hGlobal;
            let size = GlobalSize(memory);
            assert!(size >= 4 + size_of::<FILEDESCRIPTORW>());
            let bytes = GlobalLock(memory).cast::<u8>();
            assert_eq!(bytes.cast::<u32>().read_unaligned(), 1);
            let told = bytes.add(4).cast::<FILEDESCRIPTORW>().read_unaligned();
            let name = told.cFileName;
            let name = String::from_utf16_lossy(&name);
            assert_eq!(name.trim_end_matches('\0'), "plan.txt");
            assert_eq!({ told.nFileSizeLow }, TEXT.len() as u32);
            let _ = GlobalUnlock(memory);
            ReleaseStgMedium(&mut given);

            contents.lindex = 0;
            c.asked.lock().unwrap().clear();
            let mut given = object.GetData(&contents).unwrap();
            assert!(c.asked.lock().unwrap().is_empty(), "nothing before a read");
            let stream = given.u.pstm.as_ref().unwrap().clone();
            let mut facts = STATSTG::default();
            stream.Stat(&mut facts, STATFLAG(1)).unwrap();
            assert_eq!(facts.mtime, { told.ftLastWriteTime });
            assert_ne!(facts.mtime, FILETIME::default());
            let mut room = [0u8; 100];
            let mut read = 0;
            let done = stream.Read(room.as_mut_ptr().cast(), 100, Some(&mut read));
            assert_eq!((done, &room[..read as usize]), (S_FALSE, TEXT));
            stream.Seek(4, STREAM_SEEK_SET, None).unwrap();
            let done = stream.Read(room.as_mut_ptr().cast(), 5, Some(&mut read));
            assert_eq!((done, &room[..5]), (S_OK, &b"whole"[..]));
            drop(stream);
            ReleaseStgMedium(&mut given);

            contents.lindex = 1;
            assert!(object.GetData(&contents).is_err());
        }
    }
}
