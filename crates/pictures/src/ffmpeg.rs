//! The FFmpeg libraries, loaded at run time from the program's folder, and
//! a video file read with them: pictures and sound from any place in it.
//!
//! The places of the few fields used are those of the libraries' main
//! versions named in [`Library::load`]; within one they do not move. Other
//! versions are refused.

#![allow(unsafe_code)]

use std::collections::VecDeque;
use std::ffi::{CStr, CString, c_char, c_int, c_uint, c_void};
use std::io::SeekFrom;
use std::path::Path;
use std::ptr::{null, null_mut};
use std::rc::Rc;

use core_protocol::videos::{MAX_VIDEO_SIDE, VideoFacts};
use image::{RgbImage, imageops};
use libloading::Library as Loaded;

use crate::Bytes;

const NO_LIBRARY: &str = "Videos and music cannot be played: the FFmpeg library could not be loaded. Install CenterSearch again.";
const DAMAGED: &str = "The file is damaged or incomplete.";
const NOT_SUPPORTED: &str = "The file is in a format that is not supported.";
const NOTHING: &str = "The file contains neither video nor sound.";

/// Samples a second of the sound given out: 16 bits, left and right.
pub const RATE: i32 = 48_000;
/// Packets waiting for the other track, at most, in bytes.
const MAX_WAITING: usize = 64 * 1024 * 1024;
/// What the file is read in.
const BUFFER: usize = 64 * 1024;
/// Damaged pieces passed over in a row, at most.
const MAX_BAD: u32 = 500;
/// Counted for each packet beside its contents.
const PACKET: usize = 512;
/// The times of a recording that go on this far behind the last one, or
/// ahead of it, in microseconds, were begun anew.
const BACK: i64 = 1_000_000;
const AHEAD: i64 = 10_000_000;
/// Of a container: its times may begin anew (`AVFMT_TS_DISCONT`).
const MAY_JUMP: c_int = 0x0200;

const NO_TIME: i64 = i64::MIN;
const END: c_int = -541_478_725;
const NOT_WRITTEN: c_int = -1_163_346_256;
/// A decoder that only works with a GPU (`ENOSYS`).
const NOT_HERE: c_int = if cfg!(windows) { -40 } else { -38 };
const AGAIN: c_int = -11;
const IO_ERROR: c_int = -5;
const NO_MEMORY: c_int = -12;
const PICTURE: c_int = 0;
const SOUND: c_int = 1;
const RGB24: c_int = 2;
const S16: c_int = 1;
const BACKWARD: c_int = 1;
const SIZE_ASKED: c_int = 0x10000;
const DISPLAY_MATRIX: c_int = 5;
/// Of a stream: it is the cover (`AV_DISPOSITION_ATTACHED_PIC`).
const COVER: c_int = 0x0400;
/// Of a cover: it is the picture of a chapter.
const CHAPTER: c_int = 0x0800;
const QUIET: c_int = -8;
/// Bicubic, with the colours at full width.
const SCALING: c_int = 4 | 0x2000 | 0x4_0000;
/// Bilinear, for a picture that is seen for a moment.
const FAST_SCALING: c_int = 2;
/// The containers that are opened: none that names other files.
const CONTAINERS: &CStr =
    c"mov,mp4,m4a,3gp,3g2,mj2,matroska,webm,avi,flv,live_flv,mpegts,mpeg,mpegvideo,h264,hevc,m4v,ogg,asf,asf_o,wtv,dv,mp3,flac,wav,w64,aac,aiff,ape,wv";

/// `AVRational`.
#[repr(C)]
#[derive(Clone, Copy)]
struct Ratio {
    num: c_int,
    den: c_int,
}

/// `AVChannelLayout`.
#[repr(C)]
#[derive(Clone, Copy)]
struct Channels {
    order: c_int,
    count: c_int,
    mask: u64,
    opaque: *mut c_void,
}

type Ptr = *mut c_void;
type ReadFn = unsafe extern "C" fn(Ptr, *mut u8, c_int) -> c_int;
type SeekFn = unsafe extern "C" fn(Ptr, i64, c_int) -> i64;

macro_rules! functions {
    ($($name:ident: fn($($arg:ty),*) $(-> $ret:ty)?;)*) => {
        #[allow(non_snake_case)]
        struct Functions {
            $($name: unsafe extern "C" fn($($arg),*) $(-> $ret)?,)*
            /// Unloaded after the last use of what is above.
            _libraries: Vec<Loaded>,
        }

        impl Functions {
            #[allow(non_snake_case)]
            /// SAFETY: the libraries are FFmpeg's of the versions checked,
            /// whose functions have these types.
            unsafe fn from(libraries: Vec<Loaded>) -> Option<Self> {
                $(let $name = libraries.iter().find_map(|library| {
                    unsafe { library.get(concat!(stringify!($name), "\0").as_bytes()) }
                        .ok()
                        .map(|f| *f)
                })?;)*
                Some(Self { $($name,)* _libraries: libraries })
            }
        }
    };
}

functions! {
    av_log_set_level: fn(c_int);
    av_malloc: fn(usize) -> Ptr;
    av_free: fn(Ptr);
    av_dict_set: fn(*mut Ptr, *const c_char, *const c_char, c_int) -> c_int;
    av_dict_get: fn(Ptr, *const c_char, *const c_void, c_int) -> *const c_void;
    av_dict_free: fn(*mut Ptr);
    av_frame_alloc: fn() -> Ptr;
    av_frame_free: fn(*mut Ptr);
    av_frame_unref: fn(Ptr);
    av_frame_move_ref: fn(Ptr, Ptr);
    av_display_rotation_get: fn(*const i32) -> f64;
    av_channel_layout_default: fn(*mut Channels, c_int);
    av_packet_alloc: fn() -> Ptr;
    av_packet_free: fn(*mut Ptr);
    av_packet_side_data_get: fn(*const c_void, c_int, c_int) -> *const c_void;
    avio_alloc_context: fn(*mut u8, c_int, c_int, Ptr, Option<ReadFn>, Option<ReadFn>, Option<SeekFn>) -> Ptr;
    avio_context_free: fn(*mut Ptr);
    avformat_alloc_context: fn() -> Ptr;
    avformat_open_input: fn(*mut Ptr, *const c_char, *const c_void, *mut Ptr) -> c_int;
    avformat_find_stream_info: fn(Ptr, *mut Ptr) -> c_int;
    avformat_close_input: fn(*mut Ptr);
    av_find_best_stream: fn(Ptr, c_int, c_int, c_int, *mut Ptr, c_int) -> c_int;
    av_read_frame: fn(Ptr, Ptr) -> c_int;
    av_seek_frame: fn(Ptr, c_int, i64, c_int) -> c_int;
    av_guess_sample_aspect_ratio: fn(Ptr, Ptr, Ptr) -> Ratio;
    avcodec_find_decoder: fn(c_int) -> *const c_void;
    avcodec_get_name: fn(c_int) -> *const c_char;
    avcodec_alloc_context3: fn(*const c_void) -> Ptr;
    avcodec_parameters_to_context: fn(Ptr, *const c_void) -> c_int;
    avcodec_open2: fn(Ptr, *const c_void, *mut Ptr) -> c_int;
    avcodec_free_context: fn(*mut Ptr);
    avcodec_send_packet: fn(Ptr, *const c_void) -> c_int;
    avcodec_receive_frame: fn(Ptr, Ptr) -> c_int;
    avcodec_flush_buffers: fn(Ptr);
    sws_getCachedContext: fn(Ptr, c_int, c_int, c_int, c_int, c_int, c_int, c_int, Ptr, Ptr, *const f64) -> Ptr;
    sws_getCoefficients: fn(c_int) -> *const c_int;
    sws_setColorspaceDetails: fn(Ptr, *const c_int, c_int, *const c_int, c_int, c_int, c_int, c_int) -> c_int;
    sws_scale: fn(Ptr, *const *const u8, *const c_int, c_int, c_int, *const *mut u8, *const c_int) -> c_int;
    sws_freeContext: fn(Ptr);
    swr_alloc_set_opts2: fn(*mut Ptr, *const Channels, c_int, c_int, *const Channels, c_int, c_int, c_int, Ptr) -> c_int;
    swr_init: fn(Ptr) -> c_int;
    swr_get_out_samples: fn(Ptr, c_int) -> c_int;
    swr_convert: fn(Ptr, *const *mut u8, c_int, *const *const u8, c_int) -> c_int;
    swr_free: fn(*mut Ptr);
}

// Where the fields used are, in bytes.
mod at {
    pub const FORMAT_INPUT: usize = 8;
    pub const INPUT_FLAGS: usize = 16;
    pub const FORMAT_PB: usize = 32;
    pub const FORMAT_STREAM_COUNT: usize = 44;
    pub const FORMAT_STREAMS: usize = 48;
    pub const FORMAT_START: usize = 96;
    pub const FORMAT_LENGTH: usize = 104;
    pub const FORMAT_TAGS: usize = 192;
    pub const STREAM_CODEC: usize = 16;
    pub const STREAM_BASE: usize = 32;
    pub const STREAM_IS: usize = 64;
    pub const STREAM_TAGS: usize = 80;
    pub const STREAM_COVER: usize = 96;
    pub const CODEC_ID: usize = 4;
    pub const CODEC_SIDE_DATA: usize = 32;
    pub const CODEC_SIDE_DATA_COUNT: usize = 40;
    pub const CODEC_BIT_RATE: usize = 48;
    pub const CODEC_BITS: usize = 56;
    pub const CODEC_RAW_BITS: usize = 60;
    pub const CODEC_WIDTH: usize = 72;
    pub const CODEC_HEIGHT: usize = 76;
    pub const CODEC_RATE: usize = 152;
    pub const SIDE_DATA_SIZE: usize = 8;
    pub const PACKET_TIME: usize = 8;
    pub const PACKET_DATA: usize = 24;
    pub const PACKET_SIZE: usize = 32;
    pub const PACKET_STREAM: usize = 36;
    pub const FRAME_LINES: usize = 64;
    pub const FRAME_DATA: usize = 96;
    pub const FRAME_WIDTH: usize = 104;
    pub const FRAME_HEIGHT: usize = 108;
    pub const FRAME_SAMPLES: usize = 112;
    pub const FRAME_FORMAT: usize = 116;
    pub const FRAME_RATE: usize = 180;
    pub const FRAME_RANGE: usize = 280;
    pub const FRAME_COLORS: usize = 292;
    pub const FRAME_TIME: usize = 304;
    pub const FRAME_CHANNELS: usize = 384;
    pub const FRAME_LENGTH: usize = 408;
    pub const IO_BUFFER: usize = 8;
}

/// The field at `offset` of the FFmpeg object at `object`.
///
/// SAFETY: `object` is a live one of the kind the offset is of, and `T` the
/// field's type.
unsafe fn field<T: Copy>(object: *const c_void, offset: usize) -> T {
    unsafe { object.cast::<u8>().add(offset).cast::<T>().read() }
}

#[derive(Clone)]
pub struct Library(Rc<Functions>);

impl Library {
    /// Loads the libraries from the folder the running program is in.
    pub fn beside_the_program() -> Result<Self, String> {
        let program = std::env::current_exe().map_err(|_| NO_LIBRARY)?;
        Self::load(program.parent().unwrap_or(Path::new("."))).ok_or_else(|| NO_LIBRARY.into())
    }

    fn load(folder: &Path) -> Option<Self> {
        // Each needs those before it, which are found as they are loaded.
        const PARTS: [(&str, u32); 5] = [
            ("avutil", 60),
            ("swresample", 6),
            ("avcodec", 62),
            ("avformat", 62),
            ("swscale", 9),
        ];
        let mut libraries = Vec::new();
        for (name, version) in PARTS {
            let file = if cfg!(windows) {
                format!("{name}-{version}.dll")
            } else {
                format!("lib{name}.so.{version}")
            };
            // SAFETY: FFmpeg's libraries, from the program's own folder.
            let library = unsafe { Loaded::new(folder.join(file)) }.ok()?;
            let version_of = format!("{name}_version\0");
            // SAFETY: each has this function, of this type.
            let found = unsafe {
                library
                    .get::<unsafe extern "C" fn() -> c_uint>(version_of.as_bytes())
                    .ok()?()
            };
            if found >> 16 != version {
                return None;
            }
            libraries.push(library);
        }
        // SAFETY: the versions were checked.
        let functions = unsafe { Functions::from(libraries) }?;
        // SAFETY: takes any level.
        unsafe { (functions.av_log_set_level)(QUIET) };
        Some(Self(Rc::new(functions)))
    }
}

/// The file as FFmpeg reads it.
struct Input {
    file: Box<dyn Bytes>,
    size: i64,
    /// What was read last.
    read: Vec<u8>,
}

unsafe extern "C" fn read_input(input: Ptr, to: *mut u8, size: c_int) -> c_int {
    // SAFETY: `input` is the `Input` given with this function, used by
    // nothing else meanwhile.
    let input = unsafe { &mut *input.cast::<Input>() };
    input.read.resize(usize::try_from(size).unwrap_or(0), 0);
    match input.file.read(&mut input.read) {
        // What `to` holds stays: at the end FFmpeg still goes back in it.
        Ok(0) => END,
        Ok(n) => {
            // SAFETY: `to` has room for `size` bytes, and `n` is no more.
            unsafe { std::ptr::copy_nonoverlapping(input.read.as_ptr(), to, n) };
            n as c_int
        }
        Err(_) => IO_ERROR,
    }
}

unsafe extern "C" fn seek_input(input: Ptr, to: i64, from: c_int) -> i64 {
    // SAFETY: as above.
    let input = unsafe { &mut *input.cast::<Input>() };
    let place = match from & 0xFFFF {
        _ if from & SIZE_ASKED != 0 => return input.size,
        0 => u64::try_from(to).ok().map(SeekFrom::Start),
        1 => Some(SeekFrom::Current(to)),
        2 => Some(SeekFrom::End(to)),
        _ => None,
    };
    let place = place.and_then(|place| input.file.seek(place).ok());
    place.map_or(i64::from(IO_ERROR), |at| at as i64)
}

/// The pictures or the sound of a file.
struct Track {
    f: Rc<Functions>,
    stream: c_int,
    base: Ratio,
    codec: Ptr,
    /// Read while the other track was wanted.
    waiting: VecDeque<Ptr>,
    waiting_bytes: usize,
    /// The last thing decoded.
    frame: Ptr,
    /// Its time and length, in microseconds from the video's beginning.
    time: i64,
    length: i64,
    /// Everything was given to the decoder.
    all_given: bool,
    /// It cannot be decoded: no more of it is kept.
    given_up: bool,
    /// Added to the times of the file, which may begin anew.
    offset: i64,
    /// Nothing was decoded since the last seek.
    fresh: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Next {
    /// Its time and the time it ends, in microseconds.
    At(i64, i64),
    End,
    /// Too much of the other track lies before it.
    NotNear,
}

impl Track {
    fn forget(&mut self) {
        for mut packet in self.waiting.drain(..) {
            // SAFETY: each is a live packet that nothing else holds.
            unsafe { (self.f.av_packet_free)(&mut packet) };
        }
        self.waiting_bytes = 0;
    }
}

impl Drop for Track {
    fn drop(&mut self) {
        self.forget();
        // SAFETY: both belong to this track; null is passed over.
        unsafe {
            (self.f.av_frame_free)(&mut self.frame);
            (self.f.avcodec_free_context)(&mut self.codec);
        }
    }
}

/// How the sound of a file is kept.
pub struct Kept {
    /// FFmpeg's name for it.
    pub codec: String,
    /// Samples a second.
    pub rate: u32,
    /// Bits of a sample; 0 when it has no such number.
    pub bits: u32,
    /// Bits a second; 0 when that is not known.
    pub bit_rate: u64,
}

/// An open file: a video, or sound alone.
pub struct Film {
    picture: Option<Track>,
    sound: Option<Track>,
    scaler: Ptr,
    resampler: Ptr,
    /// What the resampler was made for: rate, format, channels.
    sound_was: (c_int, c_int, c_int),
    /// The last picture decoded, kept to be drawn again.
    kept: Ptr,
    has_picture: bool,
    /// Quarter turns to the right.
    turns: u32,
    /// `None`: it holds sound alone.
    pub facts: Option<VideoFacts>,
    /// In milliseconds; 0 when the file does not say.
    pub length: u64,
    not_written: bool,
    container: Container,
}

/// The opened container. Dropped last: the tracks are parts of it.
struct Container {
    f: Rc<Functions>,
    format: Ptr,
    io: Ptr,
    input: *mut Input,
    /// Where its time begins, in microseconds.
    start: i64,
    /// Its times may begin anew.
    may_jump: bool,
    ended: bool,
}

impl Drop for Container {
    fn drop(&mut self) {
        // SAFETY: each was made in `open` or is null; the buffer may have
        // been exchanged for another by FFmpeg, so it is asked for.
        unsafe {
            (self.f.avformat_close_input)(&mut self.format);
            if !self.io.is_null() {
                (self.f.av_free)(field(self.io, at::IO_BUFFER));
                (self.f.avio_context_free)(&mut self.io);
            }
            drop(Box::from_raw(self.input));
        }
    }
}

impl Drop for Film {
    fn drop(&mut self) {
        let f = &self.container.f;
        // SAFETY: each belongs to this film; null is passed over.
        unsafe {
            (f.av_frame_free)(&mut self.kept);
            (f.sws_freeContext)(self.scaler);
            (f.swr_free)(&mut self.resampler);
        }
    }
}

/// Options in FFmpeg's own list, and its end.
fn with_options<T>(
    f: &Functions,
    options: &[(&CStr, &CStr)],
    run: impl FnOnce(*mut Ptr) -> T,
) -> T {
    let mut list = null_mut();
    for (name, value) in options {
        // SAFETY: texts that end in a zero; the list is ours.
        unsafe { (f.av_dict_set)(&mut list, name.as_ptr(), value.as_ptr(), 0) };
    }
    let done = run(&mut list);
    // SAFETY: what the call left of it.
    unsafe { (f.av_dict_free)(&mut list) };
    done
}

fn scaled(time: i64, base: Ratio) -> i64 {
    let den = i128::from(base.den.max(1));
    let time = i128::from(time) * 1_000_000 * i128::from(base.num) / den;
    time.clamp(i128::from(i64::MIN / 4), i128::from(i64::MAX / 4)) as i64
}

impl Container {
    fn open(library: &Library, mut file: Box<dyn Bytes>, ending: &str) -> Result<Self, String> {
        // The name helps to tell what is behind a large tag. It opens nothing.
        let name = CString::new(format!("a.{ending}")).unwrap_or_default();
        let f = Rc::clone(&library.0);
        let size = file.seek(SeekFrom::End(0)).map_err(|_| crate::NOT_READ)?;
        file.seek(SeekFrom::Start(0)).map_err(|_| crate::NOT_READ)?;
        let input = Box::into_raw(Box::new(Input {
            file,
            size: i64::try_from(size).unwrap_or(i64::MAX),
            read: Vec::new(),
        }));
        let mut container = Self {
            f: Rc::clone(&f),
            format: null_mut(),
            io: null_mut(),
            input,
            start: 0,
            may_jump: false,
            ended: false,
        };
        // SAFETY: the buffer and the context become the container's, which
        // frees them; `input` lives as long as they do. A failed open frees
        // the format and sets it to null.
        let opened = unsafe {
            let buffer = (f.av_malloc)(BUFFER);
            if buffer.is_null() {
                return Err(preview::STOPPED.into());
            }
            container.io = (f.avio_alloc_context)(
                buffer.cast(),
                BUFFER as c_int,
                0,
                input.cast(),
                Some(read_input),
                None,
                Some(seek_input),
            );
            container.format = (f.avformat_alloc_context)();
            if container.io.is_null() || container.format.is_null() {
                return Err(preview::STOPPED.into());
            }
            container
                .format
                .cast::<u8>()
                .add(at::FORMAT_PB)
                .cast::<Ptr>()
                .write(container.io);
            let options = [
                (c"format_whitelist", CONTAINERS),
                (c"protocol_whitelist", c"none"),
            ];
            with_options(&f, &options, |options| {
                (f.avformat_open_input)(&mut container.format, name.as_ptr(), null(), options)
            })
        };
        if opened < 0 {
            return Err(DAMAGED.into());
        }
        // SAFETY: an open format.
        unsafe {
            if (f.avformat_find_stream_info)(container.format, null_mut()) < 0 {
                return Err(DAMAGED.into());
            }
            let start: i64 = field(container.format, at::FORMAT_START);
            container.start = if start == NO_TIME { 0 } else { start };
            let input: Ptr = field(container.format, at::FORMAT_INPUT);
            container.may_jump = field::<c_int>(input, at::INPUT_FLAGS) & MAY_JUMP != 0;
        }
        Ok(container)
    }

    /// Opens the decoder of the best track of a kind; `None` without one.
    /// A cover is none.
    fn track(&self, kind: c_int) -> Result<Option<Track>, String> {
        let f = &self.f;
        // SAFETY: an open format; the stream's number is one it gave.
        unsafe {
            let stream = (f.av_find_best_stream)(self.format, kind, -1, -1, null_mut(), 0);
            if stream < 0 {
                return Ok(None);
            }
            let of = self.stream(stream);
            if field::<c_int>(of, at::STREAM_IS) & COVER != 0 {
                return Ok(None);
            }
            let codec: Ptr = field(of, at::STREAM_CODEC);
            let decoder = (f.avcodec_find_decoder)(field(codec, at::CODEC_ID));
            if decoder.is_null() {
                return Err(NOT_SUPPORTED.into());
            }
            let track = Track {
                f: Rc::clone(f),
                stream,
                base: field(of, at::STREAM_BASE),
                codec: (f.avcodec_alloc_context3)(decoder),
                waiting: VecDeque::new(),
                waiting_bytes: 0,
                frame: (f.av_frame_alloc)(),
                time: 0,
                length: 0,
                all_given: false,
                given_up: false,
                offset: 0,
                fresh: true,
            };
            if track.codec.is_null() || track.frame.is_null() {
                return Err(preview::STOPPED.into());
            }
            let threads = std::thread::available_parallelism().map_or(1, |n| n.get().min(8));
            let threads = CString::new(threads.to_string()).unwrap_or_default();
            let options = [
                (c"threads", threads.as_c_str()),
                // Room for 16K.
                (c"max_pixels", c"142606336"),
            ];
            let opened = with_options(f, &options, |options| {
                match (f.avcodec_parameters_to_context)(track.codec, codec) {
                    0.. => (f.avcodec_open2)(track.codec, decoder, options),
                    failed => failed,
                }
            });
            if opened < 0 {
                let why = if matches!(opened, NOT_WRITTEN | NOT_HERE) {
                    NOT_SUPPORTED
                } else {
                    DAMAGED
                };
                return Err(why.into());
            }
            Ok(Some(track))
        }
    }

    /// What the file tells of its pictures, and how they are turned. Their
    /// first packet is read and put by.
    fn begin(
        &mut self,
        picture: &mut Track,
        sound: Option<&mut Track>,
        length: u64,
    ) -> Result<(VideoFacts, u32), String> {
        // The beginning that is told may be the sound's, which begins later.
        if let Ok(packet) = self.packet(picture, sound) {
            // SAFETY: a live packet.
            let (time, size): (i64, c_int) = unsafe {
                (
                    field(packet, at::PACKET_TIME),
                    field(packet, at::PACKET_SIZE),
                )
            };
            if time != NO_TIME {
                self.start = self.start.min(scaled(time, picture.base));
            }
            picture.waiting_bytes += size.max(0) as usize + PACKET;
            picture.waiting.push_front(packet);
        }
        // SAFETY: an open format and one of its streams; the side data is a
        // matrix of nine numbers when it is that long.
        let (width, height, shape, turns) = unsafe {
            let stream = self.stream(picture.stream);
            let codec: Ptr = field(stream, at::STREAM_CODEC);
            let side = (self.f.av_packet_side_data_get)(
                field(codec, at::CODEC_SIDE_DATA),
                field(codec, at::CODEC_SIDE_DATA_COUNT),
                DISPLAY_MATRIX,
            );
            let mut turns = 0;
            if !side.is_null() && field::<usize>(side, at::SIDE_DATA_SIZE) >= 36 {
                let matrix: *const c_void = field(side, 0);
                let mut numbers = [0i32; 9];
                for (i, number) in numbers.iter_mut().enumerate() {
                    *number = matrix.cast::<i32>().add(i).read_unaligned();
                }
                // Told to the left, in degrees.
                let angle = (self.f.av_display_rotation_get)(numbers.as_ptr());
                if angle.is_finite() {
                    turns = (-angle / 90.0).round().rem_euclid(4.0) as u32;
                }
            }
            (
                field::<c_int>(codec, at::CODEC_WIDTH),
                field::<c_int>(codec, at::CODEC_HEIGHT),
                (self.f.av_guess_sample_aspect_ratio)(self.format, stream, null_mut()),
                turns,
            )
        };
        let sides = 1..=MAX_VIDEO_SIDE as c_int;
        if !sides.contains(&width) || !sides.contains(&height) {
            return Err(DAMAGED.into());
        }
        // Points that are not square: the width makes up for it.
        let mut wide = f64::from(width);
        if shape.num > 0 && shape.den > 0 {
            wide *= f64::from(shape.num) / f64::from(shape.den);
        }
        let wide = wide.round().clamp(1.0, f64::from(MAX_VIDEO_SIDE)) as u32;
        let (width, height) = match turns % 2 {
            0 => (wide, height as u32),
            _ => (height as u32, wide),
        };
        let facts = VideoFacts {
            length,
            width,
            height,
        };
        Ok((facts, turns))
    }

    /// SAFETY: `number` is that of a stream of the format.
    unsafe fn stream(&self, number: c_int) -> Ptr {
        unsafe {
            let streams: *const Ptr = field(self.format, at::FORMAT_STREAMS);
            streams.add(number as usize).read()
        }
    }

    /// The next packet of `track`; those of `other` are put by.
    fn packet(&mut self, track: &mut Track, mut other: Option<&mut Track>) -> Result<Ptr, Next> {
        if let Some(packet) = track.waiting.pop_front() {
            // SAFETY: a live packet.
            let size: c_int = unsafe { field(packet, at::PACKET_SIZE) };
            track.waiting_bytes -= size.max(0) as usize + PACKET;
            return Ok(packet);
        }
        while !self.ended {
            if other
                .as_ref()
                .is_some_and(|o| o.waiting_bytes > MAX_WAITING)
            {
                return Err(Next::NotNear);
            }
            // SAFETY: a new packet, filled by the open format; it goes to
            // one owner or is freed.
            unsafe {
                let mut packet = (self.f.av_packet_alloc)();
                if packet.is_null() || (self.f.av_read_frame)(self.format, packet) < 0 {
                    (self.f.av_packet_free)(&mut packet);
                    self.ended = true;
                    break;
                }
                let stream: c_int = field(packet, at::PACKET_STREAM);
                if stream == track.stream {
                    return Ok(packet);
                }
                match &mut other {
                    Some(other) if stream == other.stream && !other.given_up => {
                        let size: c_int = field(packet, at::PACKET_SIZE);
                        other.waiting_bytes += size.max(0) as usize + PACKET;
                        other.waiting.push_back(packet);
                    }
                    _ => (self.f.av_packet_free)(&mut packet),
                }
            }
        }
        Err(Next::End)
    }

    /// Decodes the next picture or piece of sound into the track's frame.
    fn next(
        &mut self,
        track: &mut Track,
        mut other: Option<&mut Track>,
        not_written: &mut bool,
    ) -> Next {
        let f = Rc::clone(&self.f);
        if track.given_up {
            return Next::End;
        }
        let mut bad = 0;
        while bad < MAX_BAD {
            // SAFETY: the track's own decoder and frame.
            match unsafe { (f.avcodec_receive_frame)(track.codec, track.frame) } {
                0.. => {
                    // SAFETY: a frame that was just filled.
                    let (time, length, samples, rate): (i64, i64, c_int, c_int) = unsafe {
                        (
                            field(track.frame, at::FRAME_TIME),
                            field(track.frame, at::FRAME_LENGTH),
                            field(track.frame, at::FRAME_SAMPLES),
                            field(track.frame, at::FRAME_RATE),
                        )
                    };
                    track.time = match time {
                        NO_TIME => track.time + track.length,
                        time => {
                            let time = scaled(time, track.base) - self.start;
                            let due = track.time + track.length;
                            let off = time + track.offset - due;
                            let jumped = !(-BACK..=AHEAD).contains(&off);
                            if self.may_jump && !track.fresh && jumped {
                                track.offset = due - time;
                            }
                            time + track.offset
                        }
                    };
                    track.fresh = false;
                    // A piece of sound may be told as long as all it was
                    // packed with.
                    let length = if samples > 0 && rate > 0 {
                        i64::from(samples) * 1_000_000 / i64::from(rate)
                    } else {
                        scaled(length, track.base)
                    };
                    track.length = match length {
                        length @ 1..=10_000_000 => length,
                        _ => 40_000,
                    };
                    return Next::At(track.time, track.time + track.length);
                }
                AGAIN if track.all_given => return Next::End,
                AGAIN => {}
                END => return Next::End,
                failed => {
                    *not_written |= matches!(failed, NOT_WRITTEN | NOT_HERE);
                    bad += 1;
                    continue;
                }
            }
            let mut packet = match self.packet(track, other.as_deref_mut()) {
                Ok(packet) => packet,
                Err(Next::End) => {
                    track.all_given = true;
                    null_mut()
                }
                Err(next) => return next,
            };
            // SAFETY: the track's own decoder; the packet is ours and freed
            // here. Null tells the end.
            unsafe {
                let sent = (f.avcodec_send_packet)(track.codec, packet);
                if sent < 0 && sent != END {
                    *not_written |= matches!(sent, NOT_WRITTEN | NOT_HERE);
                    bad += 1;
                }
                (f.av_packet_free)(&mut packet);
                if sent == NO_MEMORY {
                    break;
                }
            }
        }
        track.given_up = true;
        track.forget();
        Next::End
    }
}

impl Film {
    pub fn open(library: &Library, file: Box<dyn Bytes>, ending: &str) -> Result<Self, String> {
        let mut container = Container::open(library, file, ending)?;
        let f = Rc::clone(&container.f);
        // SAFETY: an open format.
        let length: i64 = unsafe { field(container.format, at::FORMAT_LENGTH) };
        let length = if length == NO_TIME {
            0
        } else {
            length.max(0) as u64 / 1000
        };
        let mut picture = container.track(PICTURE)?;
        let sound = container.track(SOUND);
        // Without a decoder for the sound the pictures are shown.
        let mut sound = match picture {
            Some(_) => sound.ok().flatten(),
            None => Some(sound?.ok_or(NOTHING)?),
        };
        let (mut facts, mut turns) = (None, 0);
        if let Some(picture) = &mut picture {
            let (seen, turned) = container.begin(picture, sound.as_mut(), length)?;
            (facts, turns) = (Some(seen), turned);
        }
        // SAFETY: a new frame, freed with the film.
        let kept = unsafe { (f.av_frame_alloc)() };
        if kept.is_null() {
            return Err(preview::STOPPED.into());
        }
        Ok(Self {
            picture,
            sound,
            scaler: null_mut(),
            resampler: null_mut(),
            sound_was: (0, 0, 0),
            kept,
            has_picture: false,
            turns,
            facts,
            length,
            not_written: false,
            container,
        })
    }

    pub fn has_sound(&self) -> bool {
        self.sound.is_some()
    }

    /// A text the file has under this name, of all of it or of its sound.
    pub fn tag(&self, name: &CStr) -> Option<String> {
        let c = &self.container;
        // SAFETY: an open format and one of its streams, whose lists of
        // texts may be null; an entry has its name and its value, texts
        // that end in a zero and stay as long as the file is open.
        unsafe {
            let of_file: Ptr = field(c.format, at::FORMAT_TAGS);
            let sound = self.sound.as_ref();
            let of_sound = sound.map(|t| field(c.stream(t.stream), at::STREAM_TAGS));
            [Some(of_file), of_sound]
                .into_iter()
                .flatten()
                .map(|tags| (c.f.av_dict_get)(tags, name.as_ptr(), null(), 0))
                .find(|entry| !entry.is_null())
                .map(|entry| field::<*const c_char>(entry, 8))
                .filter(|value| !value.is_null())
                .map(|value| CStr::from_ptr(value).to_string_lossy().into_owned())
        }
    }

    /// The covers' own files, as they lie in this one.
    pub fn covers(&self) -> Vec<Vec<u8>> {
        let c = &self.container;
        // SAFETY: an open format with this many streams; a cover's packet
        // is part of its stream and has as many bytes as it says.
        unsafe {
            let count: c_uint = field(c.format, at::FORMAT_STREAM_COUNT);
            (0..count as c_int)
                .map(|number| c.stream(number))
                .filter(|stream| {
                    field::<c_int>(*stream, at::STREAM_IS) & (COVER | CHAPTER) == COVER
                })
                .filter_map(|stream| {
                    let packet = stream.cast::<u8>().add(at::STREAM_COVER).cast::<c_void>();
                    let data: *const u8 = field(packet, at::PACKET_DATA);
                    let size: c_int = field(packet, at::PACKET_SIZE);
                    let size = usize::try_from(size).ok().filter(|size| *size > 0)?;
                    (!data.is_null()).then(|| std::slice::from_raw_parts(data, size).to_vec())
                })
                .collect()
        }
    }

    pub fn kept(&self) -> Option<Kept> {
        let c = &self.container;
        let sound = self.sound.as_ref()?;
        // SAFETY: an open format and one of its streams; a codec's name is a
        // text that always stays.
        let (codec, rate, bits, bit_rate) = unsafe {
            let codec: Ptr = field(c.stream(sound.stream), at::STREAM_CODEC);
            let name = (c.f.avcodec_get_name)(field(codec, at::CODEC_ID));
            let bits = match field::<c_int>(codec, at::CODEC_RAW_BITS) {
                0 => field::<c_int>(codec, at::CODEC_BITS),
                bits => bits,
            };
            (
                CStr::from_ptr(name).to_string_lossy().into_owned(),
                field::<c_int>(codec, at::CODEC_RATE),
                bits,
                field::<i64>(codec, at::CODEC_BIT_RATE),
            )
        };
        let bit_rate = match u64::try_from(bit_rate).unwrap_or(0) {
            // What the file has beside its covers, spread over its length.
            0 if self.length > 0 => {
                // SAFETY: the container's own, used by nothing else now.
                let size = unsafe { (*c.input).size } as u64;
                let covers: usize = self.covers().iter().map(Vec::len).sum();
                size.saturating_sub(covers as u64).saturating_mul(8000) / self.length
            }
            told => told,
        };
        Some(Kept {
            codec,
            rate: u32::try_from(rate).unwrap_or(0),
            bits: u32::try_from(bits).unwrap_or(0),
            bit_rate,
        })
    }

    pub fn has_picture(&self) -> bool {
        self.has_picture
    }

    /// Why no picture came, or no sound of a file that holds nothing else.
    pub fn why_none(&self) -> String {
        if self.not_written {
            NOT_SUPPORTED
        } else {
            DAMAGED
        }
        .into()
    }

    /// Goes to the last place at or before `time`, in microseconds, that
    /// can be read from.
    pub fn seek(&mut self, time: i64) -> bool {
        let c = &mut self.container;
        // Rounded down, the beginning would lie before the first place.
        let to = c.start.saturating_add(time).saturating_add(1);
        // SAFETY: an open format, then its open decoders.
        let gone = unsafe { (c.f.av_seek_frame)(c.format, -1, to, BACKWARD) } >= 0;
        let read = self.picture.as_ref().or(self.sound.as_ref());
        if !(gone || c.ended || read.is_some_and(|track| track.all_given)) {
            return false;
        }
        c.ended = c.ended && !gone;
        for track in self.picture.iter_mut().chain(&mut self.sound) {
            track.forget();
            track.all_given = false;
            track.given_up = false;
            track.offset = 0;
            track.fresh = true;
            // SAFETY: as above.
            unsafe { (track.f.avcodec_flush_buffers)(track.codec) };
        }
        // What the resampler holds is of the place before.
        // SAFETY: the film's own, or null.
        unsafe { (c.f.swr_free)(&mut self.resampler) };
        gone
    }

    /// The kept picture is of this time from now on, and all after it.
    pub fn is_at(&mut self, time: i64) {
        let Some(picture) = &mut self.picture else {
            return;
        };
        let by = time - picture.time;
        picture.time = time;
        for track in self.picture.iter_mut().chain(&mut self.sound) {
            track.offset += by;
        }
    }

    /// Decodes the next picture and keeps it.
    pub fn next_picture(&mut self) -> Next {
        let Some(track) = &mut self.picture else {
            return Next::End;
        };
        let next = self
            .container
            .next(track, self.sound.as_mut(), &mut self.not_written);
        if matches!(next, Next::At(..)) {
            let f = &self.container.f;
            // SAFETY: both frames are the film's.
            unsafe {
                (f.av_frame_unref)(self.kept);
                (f.av_frame_move_ref)(self.kept, track.frame);
            }
            self.has_picture = true;
        }
        next
    }

    /// Decodes the next piece of sound: its time, and its samples added to
    /// `to`, left and right in turn.
    pub fn next_sound(&mut self, to: &mut Vec<i16>) -> Next {
        let Some(track) = &mut self.sound else {
            return Next::End;
        };
        // A fault of the sound is no reason to say so of the video.
        let not_written = match self.picture {
            Some(_) => &mut false,
            None => &mut self.not_written,
        };
        let next = self
            .container
            .next(track, self.picture.as_mut(), not_written);
        if matches!(next, Next::At(..)) {
            let frame = track.frame;
            self.resample(frame, to);
        }
        next
    }

    fn resample(&mut self, frame: Ptr, to: &mut Vec<i16>) {
        let f = Rc::clone(&self.container.f);
        // SAFETY: a frame of sound that was just filled, whose data has a
        // pointer for each of its planes; the room given is as large as is
        // said.
        unsafe {
            let rate: c_int = field(frame, at::FRAME_RATE);
            let format: c_int = field(frame, at::FRAME_FORMAT);
            let samples: c_int = field(frame, at::FRAME_SAMPLES);
            let mut from: Channels = field(frame, at::FRAME_CHANNELS);
            if rate <= 0 || samples <= 0 || from.count <= 0 {
                return;
            }
            let is = (rate, format, from.count);
            if self.resampler.is_null() || self.sound_was != is {
                (f.swr_free)(&mut self.resampler);
                if from.order == 0 {
                    (f.av_channel_layout_default)(&mut from, from.count);
                }
                let both = Channels {
                    order: 1,
                    count: 2,
                    mask: 3,
                    opaque: null_mut(),
                };
                let made = (f.swr_alloc_set_opts2)(
                    &mut self.resampler,
                    &both,
                    S16,
                    RATE,
                    &from,
                    format,
                    rate,
                    0,
                    null_mut(),
                );
                if made < 0 || (f.swr_init)(self.resampler) < 0 {
                    (f.swr_free)(&mut self.resampler);
                    return;
                }
                self.sound_was = is;
            }
            let room = (f.swr_get_out_samples)(self.resampler, samples);
            let Ok(room) = usize::try_from(room) else {
                return;
            };
            let begin = to.len();
            to.resize(begin + room * 2, 0);
            let out = to.as_mut_ptr().add(begin).cast::<u8>();
            let planes: *const *const u8 = field(frame, at::FRAME_DATA);
            let made = (f.swr_convert)(self.resampler, &out, room as c_int, planes, samples);
            to.truncate(begin + made.max(0) as usize * 2);
        }
    }

    /// The kept picture, drawn in this size. `fast`: it is one of many.
    pub fn draw(&mut self, width: u32, height: u32, fast: bool) -> Option<RgbImage> {
        if !self.has_picture {
            return None;
        }
        let (w, h) = match self.turns % 2 {
            0 => (width, height),
            _ => (height, width),
        };
        // Lines with room to spare: the scaler writes past their end.
        let line = (w as usize * 3).next_multiple_of(64) + 64;
        let mut lines = vec![0u8; line * h as usize + 64];
        let f = &self.container.f;
        // SAFETY: a kept picture with its lines, and room for the drawn one.
        let drawn = unsafe {
            let from_w: c_int = field(self.kept, at::FRAME_WIDTH);
            let from_h: c_int = field(self.kept, at::FRAME_HEIGHT);
            let format: c_int = field(self.kept, at::FRAME_FORMAT);
            self.scaler = (f.sws_getCachedContext)(
                self.scaler,
                from_w,
                from_h,
                format,
                w as c_int,
                h as c_int,
                RGB24,
                if fast { FAST_SCALING } else { SCALING },
                null_mut(),
                null_mut(),
                null(),
            );
            if self.scaler.is_null() {
                return None;
            }
            let colors = match field::<c_int>(self.kept, at::FRAME_COLORS) {
                known @ (1 | 4..=7 | 9 | 10) => known,
                _ if from_h >= 720 => 1,
                _ => 5,
            };
            let full = c_int::from(field::<c_int>(self.kept, at::FRAME_RANGE) == 2);
            (f.sws_setColorspaceDetails)(
                self.scaler,
                (f.sws_getCoefficients)(colors),
                full,
                (f.sws_getCoefficients)(5),
                1,
                0,
                1 << 16,
                1 << 16,
            );
            let to = [lines.as_mut_ptr(), null_mut(), null_mut(), null_mut()];
            let to_lines = [line as c_int, 0, 0, 0];
            (f.sws_scale)(
                self.scaler,
                self.kept.cast::<*const u8>(),
                self.kept.cast::<u8>().add(at::FRAME_LINES).cast(),
                0,
                from_h,
                to.as_ptr(),
                to_lines.as_ptr(),
            )
        };
        if drawn <= 0 {
            return None;
        }
        let rows = lines.chunks_exact(line).take(h as usize);
        let pixels: Vec<u8> = rows
            .flat_map(|row| &row[..w as usize * 3])
            .copied()
            .collect();
        let picture = RgbImage::from_raw(w, h, pixels)?;
        Some(match self.turns {
            1 => imageops::rotate90(&picture),
            2 => imageops::rotate180(&picture),
            3 => imageops::rotate270(&picture),
            _ => picture,
        })
    }
}
