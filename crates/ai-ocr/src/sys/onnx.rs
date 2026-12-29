//! The calls into ONNX Runtime (its C interface, `onnxruntime_c_api.h`)
//! with Qualcomm's provider: a model loaded from memory for one size of
//! input and run on the NPU of a Snapdragon, never on the CPU.
//!
//! Both libraries and Qualcomm's own lie beside the program. They are
//! loaded only here, so the program also starts without them.

use std::ffi::{CStr, c_char, c_void};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::{Mutex, PoisonError};

use super::ncnn::{Tensor, all_numbers};
use crate::fixed::Model;

type Handle = *mut c_void;
type Text = *const c_char;
type Status = *mut c_void;

const RUNTIME: &str = "onnxruntime.dll";
const PROVIDER: &str = "onnxruntime_providers_qnn.dll";
/// The version of the interface asked for: ONNX Runtime 1.32.
const API_VERSION: u32 = 32;
/// The names every PP-OCRv5 model gives its input and its answer.
const INPUT: &CStr = c"x";
const OUTPUT: &CStr = c"fetch_name_0";

/// `ORT_LOGGING_LEVEL_FATAL`.
const FATAL_ONLY: i32 = 4;
/// `ONNX_TENSOR_ELEMENT_DATA_TYPE_FLOAT`.
const FLOAT: i32 = 1;
/// `OrtArenaAllocator` and `OrtMemTypeDefault`.
const ARENA: i32 = 1;
const DEFAULT_MEMORY: i32 = 0;
/// `OrtHardwareDeviceType_NPU`.
const IS_NPU: i32 = 2;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn LoadLibraryExW(name: *const u16, file: Handle, flags: u32) -> Handle;
    fn GetProcAddress(library: Handle, name: Text) -> *const c_void;
}

/// The library's own folder and the system's, and no other.
const OWN_FOLDER_AND_SYSTEM: u32 = 0x100 | 0x800;

/// ONNX Runtime's `OrtApiBase`.
#[repr(C)]
struct ApiBase {
    api: extern "system" fn(u32) -> *const *const c_void,
    version: extern "system" fn() -> Text,
}

/// The places of the functions used here in ONNX Runtime's table `OrtApi`,
/// which only ever grows at its end.
mod place {
    pub const GET_ERROR_MESSAGE: usize = 2;
    pub const CREATE_ENV: usize = 3;
    pub const CREATE_SESSION_FROM_ARRAY: usize = 8;
    pub const RUN: usize = 9;
    pub const CREATE_SESSION_OPTIONS: usize = 10;
    pub const SET_INTRA_OP_NUM_THREADS: usize = 24;
    pub const CREATE_TENSOR_WITH_DATA: usize = 49;
    pub const GET_TENSOR_MUTABLE_DATA: usize = 51;
    pub const GET_TENSOR_ELEMENT_TYPE: usize = 60;
    pub const GET_DIMENSIONS_COUNT: usize = 61;
    pub const GET_DIMENSIONS: usize = 62;
    pub const GET_TENSOR_TYPE_AND_SHAPE: usize = 65;
    pub const CREATE_CPU_MEMORY_INFO: usize = 69;
    pub const RELEASE_STATUS: usize = 93;
    pub const RELEASE_MEMORY_INFO: usize = 94;
    pub const RELEASE_SESSION: usize = 95;
    pub const RELEASE_VALUE: usize = 96;
    pub const RELEASE_TENSOR_TYPE_AND_SHAPE_INFO: usize = 99;
    pub const RELEASE_SESSION_OPTIONS: usize = 100;
    pub const ADD_FREE_DIMENSION_OVERRIDE_BY_NAME: usize = 124;
    pub const ADD_SESSION_CONFIG_ENTRY: usize = 130;
    pub const REGISTER_EXECUTION_PROVIDER_LIBRARY: usize = 301;
    pub const UNREGISTER_EXECUTION_PROVIDER_LIBRARY: usize = 302;
    pub const GET_EP_DEVICES: usize = 303;
    pub const APPEND_EXECUTION_PROVIDER: usize = 304;
    pub const HARDWARE_DEVICE_TYPE: usize = 307;
    pub const EP_DEVICE_EP_NAME: usize = 312;
    pub const EP_DEVICE_DEVICE: usize = 316;
}

/// ONNX Runtime with the NPU, for as long as the program runs.
pub struct Npu {
    api: *const *const c_void,
    env: Handle,
    device: Handle,
}

// ONNX Runtime's environment and tables may be used by any thread; the
// device is an entry of the environment's own list.
unsafe impl Send for Npu {}
unsafe impl Sync for Npu {}

/// One of ONNX Runtime's functions, by its place in the table.
macro_rules! call {
    ($api:expr, $place:ident, fn($($kind:ty),* $(,)?) $(-> $back:ty)?, $($given:expr),* $(,)?) => {
        // The function at this place has these arguments (onnxruntime_c_api.h).
        (std::mem::transmute::<*const c_void, unsafe extern "system" fn($($kind),*) $(-> $back)?>(
            *$api.add(place::$place),
        ))($($given),*)
    };
}

/// The NPU. Once found it is kept; until then each call looks for it.
pub fn npu() -> Result<&'static Npu, String> {
    static NPU: Mutex<Option<&'static Npu>> = Mutex::new(None);
    let mut found = NPU.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(npu) = *found {
        return Ok(npu);
    }
    let program = std::env::current_exe().map_err(|e| e.to_string())?;
    let npu = Npu::open(program.parent().ok_or("the program has no folder")?)?;
    Ok(found.insert(Box::leak(Box::new(npu))))
}

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}

/// An object of ONNX Runtime's, given back when it goes.
struct Owned {
    api: *const *const c_void,
    object: Handle,
    release: usize,
}

impl Drop for Owned {
    fn drop(&mut self) {
        if !self.object.is_null() {
            // SAFETY: `release` is the place of the function that takes
            // back this kind of object, which is not used again.
            unsafe {
                let release = std::mem::transmute::<*const c_void, unsafe extern "system" fn(Handle)>(
                    *self.api.add(self.release),
                );
                release(self.object);
            }
        }
    }
}

impl Npu {
    fn open(folder: &Path) -> Result<Self, String> {
        let file = |name: &str| -> Result<PathBuf, String> {
            let file = folder.join(name);
            file.is_file()
                .then_some(file)
                .ok_or(format!("{name} is not there"))
        };
        let (runtime, provider) = (wide(&file(RUNTIME)?), wide(&file(PROVIDER)?));
        // SAFETY: the paths are NUL-ended; the library stays loaded; each
        // function is called as its header declares it.
        unsafe {
            let library = LoadLibraryExW(runtime.as_ptr(), ptr::null_mut(), OWN_FOLDER_AND_SYSTEM);
            if library.is_null() {
                let why = std::io::Error::last_os_error();
                return Err(format!("{RUNTIME} could not be loaded: {why}"));
            }
            let base = GetProcAddress(library, c"OrtGetApiBase".as_ptr());
            if base.is_null() {
                return Err(format!("{RUNTIME} is not ONNX Runtime"));
            }
            let base = std::mem::transmute::<
                *const c_void,
                unsafe extern "system" fn() -> *const ApiBase,
            >(base)();
            if base.is_null() {
                return Err(format!("{RUNTIME} is not ONNX Runtime"));
            }
            let api = ((*base).api)(API_VERSION);
            if api.is_null() {
                return Err(format!("{RUNTIME} is too old"));
            }
            let mut npu = Self {
                api,
                env: ptr::null_mut(),
                device: ptr::null_mut(),
            };
            let made = call!(
                api,
                CREATE_ENV,
                fn(i32, Text, *mut Handle) -> Status,
                FATAL_ONLY,
                c"ocr".as_ptr(),
                &mut npu.env
            );
            npu.check(made)?;
            npu.check(call!(
                api,
                REGISTER_EXECUTION_PROVIDER_LIBRARY,
                fn(Handle, Text, *const u16) -> Status,
                npu.env,
                c"QNN".as_ptr(),
                provider.as_ptr()
            ))?;
            let (mut devices, mut count) = (ptr::null::<Handle>(), 0usize);
            let listed = npu.check(call!(
                api,
                GET_EP_DEVICES,
                fn(Handle, *mut *const Handle, *mut usize) -> Status,
                npu.env,
                &mut devices,
                &mut count
            ));
            if listed.is_err() {
                count = 0;
            }
            for i in 0..count {
                let device = *devices.add(i);
                let name = call!(api, EP_DEVICE_EP_NAME, fn(Handle) -> Text, device);
                let hardware = call!(api, EP_DEVICE_DEVICE, fn(Handle) -> Handle, device);
                if !name.is_null()
                    && !hardware.is_null()
                    && CStr::from_ptr(name).to_bytes().starts_with(b"QNN")
                    && call!(api, HARDWARE_DEVICE_TYPE, fn(Handle) -> i32, hardware) == IS_NPU
                {
                    npu.device = device;
                    return Ok(npu);
                }
            }
            // The next look registers the provider again, which then finds
            // the devices there are by then.
            npu.check(call!(
                api,
                UNREGISTER_EXECUTION_PROVIDER_LIBRARY,
                fn(Handle, Text) -> Status,
                npu.env,
                c"QNN".as_ptr()
            ))?;
            listed.and(Err("no NPU is there".into()))
        }
    }

    /// What went wrong, if anything did; the status is given back.
    fn check(&self, status: Status) -> Result<(), String> {
        if status.is_null() {
            return Ok(());
        }
        let status = self.own(status, place::RELEASE_STATUS);
        // SAFETY: a status that is not null has a NUL-ended message, which
        // lives as long as it.
        let message = unsafe {
            CStr::from_ptr(call!(
                self.api,
                GET_ERROR_MESSAGE,
                fn(Handle) -> Text,
                status.object
            ))
        };
        Err(message.to_string_lossy().into_owned())
    }

    fn own(&self, object: Handle, release: usize) -> Owned {
        Owned {
            api: self.api,
            object,
            release,
        }
    }

    /// Loads a model from its file's contents for inputs of this width and
    /// height. The NPU's own form of it is made here, which takes seconds.
    pub fn load(
        &'static self,
        model: &[u8],
        width: usize,
        height: usize,
    ) -> Result<Session, String> {
        let (width, height) = (size(width)?, size(height)?);
        // A model names the sizes it leaves open: how many inputs at once,
        // then the finder's height and width, or a reader's width.
        let sizes: &[(&CStr, i64)] = if height == i64::from(crate::read::LINE_HEIGHT) {
            &[(c"DynamicDimension.0", 1), (c"DynamicDimension.1", width)]
        } else {
            &[
                (c"DynamicDimension.0", 1),
                (c"DynamicDimension.1", height),
                (c"DynamicDimension.2", width),
            ]
        };
        const ENTRIES: [(&CStr, &CStr); 2] = [
            (c"session.disable_cpu_ep_fallback", c"1"),
            (c"session.intra_op.allow_spinning", c"0"),
        ];
        // At half precision, as the NPU calculates; made ready with the
        // most care, as it is made once and run often.
        const OPTIONS: [(&CStr, &CStr); 3] = [
            (c"htp_performance_mode", c"balanced"),
            (c"enable_htp_fp16_precision", c"1"),
            (c"htp_graph_finalization_optimization_mode", c"3"),
        ];
        let api = self.api;
        // SAFETY: all texts are NUL-ended and all arrays as long as told;
        // ONNX Runtime copies the model.
        unsafe {
            let mut options = ptr::null_mut();
            self.check(call!(
                api,
                CREATE_SESSION_OPTIONS,
                fn(*mut Handle) -> Status,
                &mut options
            ))?;
            let options = self.own(options, place::RELEASE_SESSION_OPTIONS);
            self.check(call!(
                api,
                SET_INTRA_OP_NUM_THREADS,
                fn(Handle, i32) -> Status,
                options.object,
                1
            ))?;
            for (name, to) in sizes {
                self.check(call!(
                    api,
                    ADD_FREE_DIMENSION_OVERRIDE_BY_NAME,
                    fn(Handle, Text, i64) -> Status,
                    options.object,
                    name.as_ptr(),
                    *to
                ))?;
            }
            for (key, value) in ENTRIES {
                self.check(call!(
                    api,
                    ADD_SESSION_CONFIG_ENTRY,
                    fn(Handle, Text, Text) -> Status,
                    options.object,
                    key.as_ptr(),
                    value.as_ptr()
                ))?;
            }
            let (keys, values) = (OPTIONS.map(|o| o.0.as_ptr()), OPTIONS.map(|o| o.1.as_ptr()));
            self.check(call!(
                api,
                APPEND_EXECUTION_PROVIDER,
                fn(Handle, Handle, *const Handle, usize, *const Text, *const Text, usize) -> Status,
                options.object,
                self.env,
                &self.device,
                1,
                keys.as_ptr(),
                values.as_ptr(),
                OPTIONS.len()
            ))?;
            let mut session = ptr::null_mut();
            self.check(call!(
                api,
                CREATE_SESSION_FROM_ARRAY,
                fn(Handle, *const c_void, usize, Handle, *mut Handle) -> Status,
                self.env,
                model.as_ptr().cast(),
                model.len(),
                options.object,
                &mut session
            ))?;
            Ok(Session {
                npu: self,
                session: self.own(session, place::RELEASE_SESSION),
                size: (width, height),
            })
        }
    }
}

fn size(n: usize) -> Result<i64, String> {
    i64::try_from(n).map_err(|_| "The model's input is too large.".into())
}

/// One model, ready on the NPU for one size of input.
pub struct Session {
    npu: &'static Npu,
    session: Owned,
    size: (i64, i64),
}

// ONNX Runtime lets several threads run one session at the same time.
unsafe impl Send for Session {}
unsafe impl Sync for Session {}

impl Model for Session {
    fn run(&self, input: &Tensor) -> Result<Tensor, String> {
        let (width, height, channels) = (
            size(input.width)?,
            size(input.height)?,
            size(input.channels)?,
        );
        if (width, height) != self.size
            || input.data.len() != input.width * input.height * input.channels
        {
            return Err("The model's input has the wrong size.".into());
        }
        let (npu, api) = (self.npu, self.npu.api);
        let shape = [1, channels, height, width];
        // SAFETY: the input's numbers are only read, and live through the
        // run, as the tensor made of them does; every object is given back;
        // the answer's numbers are as many as its shape says.
        unsafe {
            let mut memory = ptr::null_mut();
            npu.check(call!(
                api,
                CREATE_CPU_MEMORY_INFO,
                fn(i32, i32, *mut Handle) -> Status,
                ARENA,
                DEFAULT_MEMORY,
                &mut memory
            ))?;
            let memory = npu.own(memory, place::RELEASE_MEMORY_INFO);
            let mut tensor = ptr::null_mut();
            npu.check(call!(
                api,
                CREATE_TENSOR_WITH_DATA,
                fn(Handle, Handle, usize, *const i64, usize, i32, *mut Handle) -> Status,
                memory.object,
                input.data.as_ptr().cast_mut().cast(),
                size_of_val(&input.data[..]),
                shape.as_ptr(),
                shape.len(),
                FLOAT,
                &mut tensor
            ))?;
            let tensor = npu.own(tensor, place::RELEASE_VALUE);
            let mut answer = ptr::null_mut();
            npu.check(call!(
                api,
                RUN,
                fn(
                    Handle,
                    Handle,
                    *const Text,
                    *const Handle,
                    usize,
                    *const Text,
                    usize,
                    *mut Handle,
                ) -> Status,
                self.session.object,
                ptr::null_mut(),
                &INPUT.as_ptr(),
                &tensor.object,
                1,
                &OUTPUT.as_ptr(),
                1,
                &mut answer
            ))?;
            let answer = npu.own(answer, place::RELEASE_VALUE);
            let mut info = ptr::null_mut();
            npu.check(call!(
                api,
                GET_TENSOR_TYPE_AND_SHAPE,
                fn(Handle, *mut Handle) -> Status,
                answer.object,
                &mut info
            ))?;
            let info = npu.own(info, place::RELEASE_TENSOR_TYPE_AND_SHAPE_INFO);
            let (mut kind, mut count) = (0i32, 0usize);
            npu.check(call!(
                api,
                GET_TENSOR_ELEMENT_TYPE,
                fn(Handle, *mut i32) -> Status,
                info.object,
                &mut kind
            ))?;
            npu.check(call!(
                api,
                GET_DIMENSIONS_COUNT,
                fn(Handle, *mut usize) -> Status,
                info.object,
                &mut count
            ))?;
            let mut shape = vec![0i64; count];
            npu.check(call!(
                api,
                GET_DIMENSIONS,
                fn(Handle, *mut i64, usize) -> Status,
                info.object,
                shape.as_mut_ptr(),
                count
            ))?;
            let (width, height, channels) = planes(&shape)
                .filter(|_| kind == FLOAT)
                .ok_or("The model gave no answer.")?;
            let mut data = ptr::null_mut();
            npu.check(call!(
                api,
                GET_TENSOR_MUTABLE_DATA,
                fn(Handle, *mut Handle) -> Status,
                answer.object,
                &mut data
            ))?;
            if data.is_null() {
                return Err("The model gave no answer.".into());
            }
            let data = std::slice::from_raw_parts(data.cast::<f32>(), width * height * channels);
            if !all_numbers(data) {
                return Err("The model's answer is damaged.".into());
            }
            Ok(Tensor {
                width,
                height,
                channels,
                data: data.to_vec(),
            })
        }
    }
}

/// An answer's shape as width, height and planes; `None` when it is empty.
/// Its last number is the width, the one before the height.
fn planes(shape: &[i64]) -> Option<(usize, usize, usize)> {
    let mut sizes = shape.iter().rev().map(|n| usize::try_from(*n).ok());
    let width = sizes.next()??;
    let height = sizes.next().unwrap_or(Some(1))?;
    let mut channels = 1usize;
    for size in sizes {
        channels = channels.checked_mul(size?)?;
    }
    let all = width.checked_mul(height)?.checked_mul(channels)?;
    (all > 0).then_some((width, height, channels))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_without_the_libraries_has_no_npu() {
        let empty = Path::new(r"C:\Windows\Fonts");
        assert_eq!(
            Npu::open(empty).err().unwrap(),
            "onnxruntime.dll is not there"
        );
    }

    #[test]
    fn an_answers_shape_is_read_from_its_end() {
        assert_eq!(planes(&[1, 1, 960, 640]), Some((640, 960, 1)));
        assert_eq!(planes(&[1, 80, 838]), Some((838, 80, 1)));
        assert_eq!(planes(&[5]), Some((5, 1, 1)));
        for none in [&[][..], &[1, 0, 5], &[1, -1, 5], &[i64::MAX, i64::MAX, 2]] {
            assert_eq!(planes(none), None, "{none:?}");
        }
    }
}
