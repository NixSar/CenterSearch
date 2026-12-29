//! The calls into the ncnn library (its C interface, `c_api.h`): one
//! model loaded from memory and run on one input.

use std::cell::Cell;
use std::ffi::{CString, c_char, c_int, c_void};
use std::ptr;
use std::sync::atomic::{AtomicUsize, Ordering};

type Handle = *mut c_void;

// Each library is its own `link` line; clippy takes their shared
// `kind = "static"` for a repeat.
#[allow(clippy::duplicated_attributes)]
#[link(name = "ncnn", kind = "static")]
#[link(name = "glslang", kind = "static")]
#[link(name = "SPIRV", kind = "static")]
#[link(name = "MachineIndependent", kind = "static")]
#[link(name = "GenericCodeGen", kind = "static")]
#[link(name = "OSDependent", kind = "static")]
#[link(name = "glslang-default-resource-limits", kind = "static")]
// On Linux ncnn is built with GCC: its C++ and OpenMP libraries are the
// system's.
#[cfg_attr(target_os = "linux", link(name = "stdc++"))]
#[cfg_attr(target_os = "linux", link(name = "gomp"))]
unsafe extern "C" {
    fn ncnn_option_create() -> Handle;
    fn ncnn_option_destroy(opt: Handle);
    fn ncnn_option_set_use_vulkan_compute(opt: Handle, enable: c_int);
    fn ncnn_option_set_use_fp16_arithmetic(opt: Handle, enable: c_int);
    fn ncnn_option_set_num_threads(opt: Handle, num_threads: c_int);
    fn ncnn_mat_create_3d(w: c_int, h: c_int, c: c_int, allocator: Handle) -> Handle;
    fn ncnn_mat_destroy(mat: Handle);
    fn ncnn_mat_get_dims(mat: Handle) -> c_int;
    fn ncnn_mat_get_w(mat: Handle) -> c_int;
    fn ncnn_mat_get_h(mat: Handle) -> c_int;
    fn ncnn_mat_get_c(mat: Handle) -> c_int;
    fn ncnn_mat_get_channel_data(mat: Handle, c: c_int) -> *mut c_void;
    fn ncnn_net_create() -> Handle;
    fn ncnn_net_destroy(net: Handle);
    fn ncnn_net_set_option(net: Handle, opt: Handle);
    fn ncnn_net_get_option(net: Handle) -> Handle;
    fn ncnn_option_get_use_vulkan_compute(opt: Handle) -> c_int;
    fn ncnn_net_load_param_memory(net: Handle, mem: *const c_char) -> c_int;
    fn ncnn_datareader_create() -> *mut DataReader;
    fn ncnn_datareader_destroy(dr: *mut DataReader);
    fn ncnn_net_load_model_datareader(net: Handle, dr: *mut DataReader) -> c_int;
    fn ncnn_extractor_create(net: Handle) -> Handle;
    fn ncnn_extractor_destroy(ex: Handle);
    fn ncnn_extractor_input(ex: Handle, name: *const c_char, mat: Handle) -> c_int;
    fn ncnn_extractor_extract(ex: Handle, name: *const c_char, mat: *mut Handle) -> c_int;
}

// ncnn's C interface does not tell the GPU's name or memory;
// these are its C++ functions, by the names the MSVC build gives them on
// Windows and GCC elsewhere.
unsafe extern "C" {
    #[cfg_attr(windows, link_name = "?get_gpu_count@ncnn@@YAHXZ")]
    #[cfg_attr(not(windows), link_name = "_ZN4ncnn13get_gpu_countEv")]
    fn gpu_count() -> c_int;
    #[cfg_attr(windows, link_name = "?get_default_gpu_index@ncnn@@YAHXZ")]
    #[cfg_attr(not(windows), link_name = "_ZN4ncnn21get_default_gpu_indexEv")]
    fn default_gpu_index() -> c_int;
    #[cfg_attr(windows, link_name = "?get_gpu_info@ncnn@@YAAEBVGpuInfo@1@H@Z")]
    #[cfg_attr(not(windows), link_name = "_ZN4ncnn12get_gpu_infoEi")]
    fn gpu_info(index: c_int) -> *const c_void;
    #[cfg_attr(windows, link_name = "?device_name@GpuInfo@ncnn@@QEBAPEBDXZ")]
    #[cfg_attr(not(windows), link_name = "_ZNK4ncnn7GpuInfo11device_nameEv")]
    fn gpu_device_name(info: *const c_void) -> *const c_char;
    #[cfg_attr(
        windows,
        link_name = "?physicalDeviceMemoryProperties@GpuInfo@ncnn@@QEBAAEBUVkPhysicalDeviceMemoryProperties@@XZ"
    )]
    #[cfg_attr(
        not(windows),
        link_name = "_ZNK4ncnn7GpuInfo30physicalDeviceMemoryPropertiesEv"
    )]
    fn gpu_memory(info: *const c_void) -> *const VkMemory;
    #[cfg_attr(windows, link_name = "?type@GpuInfo@ncnn@@QEBAHXZ")]
    #[cfg_attr(not(windows), link_name = "_ZNK4ncnn7GpuInfo4typeEv")]
    fn gpu_type(info: *const c_void) -> c_int;
    #[cfg_attr(windows, link_name = "?destroy_gpu_instance@ncnn@@YAXXZ")]
    #[cfg_attr(not(windows), link_name = "_ZN4ncnn20destroy_gpu_instanceEv")]
    fn destroy_gpu_instance();
}

/// The models loaded on the GPU now.
static ON_THE_GPU: AtomicUsize = AtomicUsize::new(0);

/// Lets go of the GPUs found, so that the next question finds those that can
/// be used then. Does nothing while a model is loaded on one.
pub fn look_anew() {
    if ON_THE_GPU.load(Ordering::SeqCst) == 0 {
        // SAFETY: no model uses what is let go; ncnn makes it again when it
        // is asked for a GPU.
        unsafe { destroy_gpu_instance() }
    }
}

/// `GpuInfo::type` of a Vulkan device that computes on the CPU
/// (such as llvmpipe): not a GPU.
const ON_THE_PROCESSOR: c_int = 3;

/// Vulkan's `VkPhysicalDeviceMemoryProperties`.
#[repr(C)]
struct VkMemory {
    type_count: u32,
    types: [[u32; 2]; 32],
    heap_count: u32,
    heaps: [VkHeap; 16],
}

#[repr(C)]
struct VkHeap {
    size: u64,
    flags: u32,
}

/// The GPU ncnn runs on: its name and its own memory in MB.
/// `None` where there is none ncnn can use.
pub fn gpu() -> Option<(String, u64)> {
    // SAFETY: ncnn gives pointers into its own list of cards, which lives
    // until `look_anew`, called by the one thread that also loads the
    // models; the name is NUL-ended.
    unsafe {
        if gpu_count() <= 0 {
            return None;
        }
        let info = gpu_info(default_gpu_index());
        if info.is_null() || gpu_type(info) == ON_THE_PROCESSOR {
            return None;
        }
        let name = gpu_device_name(info);
        if name.is_null() {
            return None;
        }
        let name = std::ffi::CStr::from_ptr(name)
            .to_string_lossy()
            .into_owned();
        let memory = gpu_memory(info);
        let mut bytes = 0u64;
        if !memory.is_null() {
            let memory = &*memory;
            for heap in memory.heaps.iter().take(memory.heap_count.min(16) as usize) {
                // Bit 1: the card's own memory.
                if heap.flags & 1 != 0 {
                    bytes += heap.size;
                }
            }
        }
        Some((name, bytes / (1024 * 1024)))
    }
}

/// Whether the GPU of this name calculates faster in full
/// precision than in half: Qualcomm's Adreno.
fn slow_in_half_precision(card: &str) -> bool {
    card.contains("Adreno")
}

/// Numbers in planes: `channels` planes of `height` rows of `width`.
#[derive(Debug, Clone, PartialEq)]
pub struct Tensor {
    pub width: usize,
    pub height: usize,
    pub channels: usize,
    pub data: Vec<f32>,
}

/// One loaded model.
pub struct Net {
    net: Handle,
    gpu: bool,
}

// ncnn lets several threads run one loaded model at the same time, each
// with an extractor of its own, as `run` makes.
unsafe impl Send for Net {}
unsafe impl Sync for Net {}

/// ncnn's `__ncnn_datareader_t`: how it asks for a model's bytes.
#[repr(C)]
struct DataReader {
    pthis: *mut c_void,
    scan: Option<unsafe extern "C" fn(*mut DataReader, *const c_char, *mut c_void) -> c_int>,
    read: Option<unsafe extern "C" fn(*mut DataReader, *mut c_void, usize) -> usize>,
}

thread_local! {
    /// The weights ncnn is loading on this thread, and how far it has got.
    static WEIGHTS: Cell<(*const u8, usize)> = const { Cell::new((ptr::null(), 0)) };
}

/// Gives ncnn the next bytes of the weights, and no more than there are:
/// weights that end early fail the load.
unsafe extern "C" fn read_weights(_: *mut DataReader, to: *mut c_void, size: usize) -> usize {
    let (from, left) = WEIGHTS.get();
    let take = size.min(left);
    if take > 0 && !to.is_null() {
        // SAFETY: `from` has `left` bytes (set by `Net::load`, which is
        // still running); ncnn gives room for `size`.
        unsafe {
            ptr::copy_nonoverlapping(from, to.cast::<u8>(), take);
            WEIGHTS.set((from.add(take), left - take));
        }
    }
    take
}

impl Net {
    /// Loads a model from its two files' contents (`.ncnn.param` and
    /// `.ncnn.bin`). `gpu`: run on the GPU through Vulkan;
    /// an error where that cannot be.
    pub fn load(param: &str, weights: &[u8], gpu: bool) -> Result<Self, String> {
        let param = CString::new(param).map_err(|_| "The model's description is damaged.")?;
        // SAFETY: every handle is made by ncnn and given back to ncnn; the
        // text is NUL-ended; ncnn copies the weights through
        // `read_weights` while `weights` is borrowed here.
        unsafe {
            let net = ncnn_net_create();
            let opt = ncnn_option_create();
            ncnn_option_set_use_vulkan_compute(opt, c_int::from(gpu));
            if gpu && self::gpu().is_some_and(|(card, _)| slow_in_half_precision(&card)) {
                ncnn_option_set_use_fp16_arithmetic(opt, 0);
            }
            // One thread for each run: the engine runs several at once on
            // threads of its own. ncnn's threads wait busily for each
            // other, which at the plugin's low priority stalls a run for
            // minutes while other programs work.
            ncnn_option_set_num_threads(opt, 1);
            ncnn_net_set_option(net, opt);
            ncnn_option_destroy(opt);
            let loaded = Self { net, gpu };
            ON_THE_GPU.fetch_add(usize::from(gpu), Ordering::SeqCst);
            if ncnn_net_load_param_memory(net, param.as_ptr()) != 0 {
                return Err("The model's description could not be loaded.".into());
            }
            // ncnn turns this off, and goes on with the CPU, when the GPU
            // it found cannot be opened. The option stays the model's own.
            if gpu && ncnn_option_get_use_vulkan_compute(ncnn_net_get_option(net)) == 0 {
                return Err("The GPU could not be used.".into());
            }
            let reader = ncnn_datareader_create();
            if reader.is_null() {
                return Err("The model's weights could not be loaded.".into());
            }
            (*reader).read = Some(read_weights);
            WEIGHTS.set((weights.as_ptr(), weights.len()));
            let failed = ncnn_net_load_model_datareader(net, reader) != 0;
            WEIGHTS.set((ptr::null(), 0));
            ncnn_datareader_destroy(reader);
            if failed {
                return Err("The model's weights could not be loaded.".into());
            }
            Ok(loaded)
        }
    }

    /// Runs the model: `input` goes in as `in0`, `out0` comes back.
    pub fn run(&self, input: &Tensor) -> Result<Tensor, String> {
        let plane = input.width * input.height;
        if plane == 0 || input.data.len() != plane * input.channels {
            return Err("The model's input has the wrong size.".into());
        }
        let size = |n: usize| c_int::try_from(n).map_err(|_| "The model's input is too large.");
        let (w, h, c) = (
            size(input.width)?,
            size(input.height)?,
            size(input.channels)?,
        );
        // SAFETY: the mats are made and freed here; each plane ncnn gives
        // holds `plane` numbers; the names are NUL-ended.
        unsafe {
            let mat = ncnn_mat_create_3d(w, h, c, ptr::null_mut());
            if mat.is_null() || ncnn_mat_get_channel_data(mat, 0).is_null() {
                if !mat.is_null() {
                    ncnn_mat_destroy(mat);
                }
                return Err("There is not enough memory to run the model.".into());
            }
            for (i, from) in input.data.chunks(plane).enumerate() {
                let to = ncnn_mat_get_channel_data(mat, i as c_int).cast::<f32>();
                ptr::copy_nonoverlapping(from.as_ptr(), to, plane);
            }
            let ex = ncnn_extractor_create(self.net);
            let mut out: Handle = ptr::null_mut();
            let failed = ncnn_extractor_input(ex, c"in0".as_ptr(), mat) != 0
                || ncnn_extractor_extract(ex, c"out0".as_ptr(), &mut out) != 0
                || out.is_null();
            let result = if failed {
                Err("The model could not be run.".to_owned())
            } else {
                copy_out(out)
            };
            if !out.is_null() {
                ncnn_mat_destroy(out);
            }
            ncnn_extractor_destroy(ex);
            ncnn_mat_destroy(mat);
            result
        }
    }
}

/// The numbers of an answer; an error when it is empty or holds something
/// that is no number, as after a fault of the GPU.
///
/// SAFETY: `mat` is a mat ncnn filled.
unsafe fn copy_out(mat: Handle) -> Result<Tensor, String> {
    unsafe {
        let dims = ncnn_mat_get_dims(mat);
        let width = ncnn_mat_get_w(mat).max(0) as usize;
        let height = if dims >= 2 {
            ncnn_mat_get_h(mat).max(0) as usize
        } else {
            1
        };
        let channels = if dims >= 3 {
            ncnn_mat_get_c(mat).max(0) as usize
        } else {
            1
        };
        let plane = width * height;
        if plane * channels == 0 {
            return Err("The model gave no answer.".into());
        }
        let mut data = Vec::with_capacity(plane * channels);
        for c in 0..channels {
            let from = ncnn_mat_get_channel_data(mat, c as c_int).cast::<f32>();
            if from.is_null() {
                return Err("The model gave no answer.".into());
            }
            data.extend_from_slice(std::slice::from_raw_parts(from, plane));
        }
        if !all_numbers(&data) {
            return Err("The model's answer is damaged.".into());
        }
        Ok(Tensor {
            width,
            height,
            channels,
            data,
        })
    }
}

/// Whether none is infinite or "not a number": told by the bits, many at
/// once.
pub(super) fn all_numbers(data: &[f32]) -> bool {
    const EXPONENT: u32 = 0x7f80_0000;
    !data
        .iter()
        .fold(false, |odd, v| odd | (v.to_bits() & EXPONENT == EXPONENT))
}

impl Drop for Net {
    fn drop(&mut self) {
        // SAFETY: the handle is ours and is not used again.
        unsafe { ncnn_net_destroy(self.net) }
        ON_THE_GPU.fetch_sub(usize::from(self.gpu), Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use super::{all_numbers, slow_in_half_precision};

    #[test]
    fn adreno_cards_are_told_by_their_name() {
        assert!(slow_in_half_precision("Qualcomm(R) Adreno(TM) X1-85 GPU"));
        assert!(slow_in_half_precision("Adreno (TM) 740"));
        assert!(!slow_in_half_precision("NVIDIA GeForce RTX 4070"));
        assert!(!slow_in_half_precision("Intel(R) Arc(TM) Graphics"));
        assert!(!slow_in_half_precision("AMD Radeon RX 7800 XT"));
        assert!(!slow_in_half_precision(""));
    }

    #[test]
    fn an_answer_with_something_that_is_no_number_is_told() {
        assert!(all_numbers(&[0.0, -1.5, f32::MAX, f32::MIN_POSITIVE]));
        assert!(!all_numbers(&[0.0, f32::NAN]));
        assert!(!all_numbers(&[f32::NEG_INFINITY, 1.0]));
    }
}
