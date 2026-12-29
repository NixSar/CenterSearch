//! PulseAudio's simple interface, which PipeWire has too, loaded when a
//! video is played: without it there is no sound.

#![allow(unsafe_code)]

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr::null;

use libloading::Library;

use super::{BLOCK, BLOCKS, RATE};

const LIBRARY: &str = "libpulse-simple.so.0";
const NAME: &CStr = c"CenterSearch";
const PLAYBACK: c_int = 1;
/// 16 bits, the low byte first.
const S16LE: c_int = 3;
/// Left to the server.
const ANY: u32 = u32::MAX;

/// `pa_sample_spec`.
#[repr(C)]
struct Format {
    format: c_int,
    rate: u32,
    channels: u8,
}

/// `pa_buffer_attr`.
#[repr(C)]
struct Room {
    most: u32,
    wanted: u32,
    before_start: u32,
    least_asked: u32,
    piece: u32,
}

type Open = unsafe extern "C" fn(
    *const c_char,
    *const c_char,
    c_int,
    *const c_char,
    *const c_char,
    *const Format,
    *const c_void,
    *const Room,
    *mut c_int,
) -> *mut c_void;
type Write = unsafe extern "C" fn(*mut c_void, *const c_void, usize, *mut c_int) -> c_int;
type Flush = unsafe extern "C" fn(*mut c_void, *mut c_int) -> c_int;
type Latency = unsafe extern "C" fn(*mut c_void, *mut c_int) -> u64;
type Free = unsafe extern "C" fn(*mut c_void);

pub struct Device {
    out: *mut c_void,
    write: Write,
    flush: Flush,
    latency: Latency,
    free: Free,
    /// Samples given to the server.
    given: u64,
    _library: Library,
}

impl Device {
    pub fn open() -> Option<Self> {
        let block = (BLOCK * 4) as u32;
        let format = Format {
            format: S16LE,
            rate: RATE,
            channels: 2,
        };
        let room = Room {
            most: ANY,
            wanted: block * BLOCKS as u32,
            before_start: block,
            least_asked: block,
            piece: ANY,
        };
        // SAFETY: the system's own library, whose functions have these
        // types; every pointer is to a value that lives through its call.
        unsafe {
            let library = Library::new(LIBRARY).ok()?;
            let open = *library.get::<Open>(b"pa_simple_new\0").ok()?;
            let write = *library.get::<Write>(b"pa_simple_write\0").ok()?;
            let flush = *library.get::<Flush>(b"pa_simple_flush\0").ok()?;
            let latency = *library.get::<Latency>(b"pa_simple_get_latency\0").ok()?;
            let free = *library.get::<Free>(b"pa_simple_free\0").ok()?;
            let mut error = 0;
            let out = open(
                null(),
                NAME.as_ptr(),
                PLAYBACK,
                null(),
                c"Video preview".as_ptr(),
                &format,
                null(),
                &room,
                &mut error,
            );
            if out.is_null() {
                return None;
            }
            Some(Self {
                out,
                write,
                flush,
                latency,
                free,
                given: 0,
                _library: library,
            })
        }
    }

    /// Waits for room and gives the server these samples; `false` when it
    /// is gone.
    pub fn play(&mut self, samples: &[u8], over: impl Fn() -> bool) -> bool {
        if over() {
            return true;
        }
        let mut error = 0;
        // SAFETY: an open connection and samples that live through the call.
        let written =
            unsafe { (self.write)(self.out, samples.as_ptr().cast(), samples.len(), &mut error) };
        self.given += samples.len() as u64 / 4;
        written == 0
    }

    /// Samples heard since it was opened; `None` when the server is gone.
    pub fn heard(&self) -> Option<u64> {
        let mut error = 0;
        // SAFETY: an open connection.
        let late = unsafe { (self.latency)(self.out, &mut error) };
        let late = late.saturating_mul(u64::from(RATE)) / 1_000_000;
        (error == 0).then(|| self.given.saturating_sub(late))
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        let mut error = 0;
        // SAFETY: an open connection, not used again.
        unsafe {
            (self.flush)(self.out, &mut error);
            (self.free)(self.out);
        }
    }
}
