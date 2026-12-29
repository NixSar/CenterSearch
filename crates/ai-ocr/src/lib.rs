//! ai-ocr: the text in an image. PP-OCRv5 models run by ncnn, on the GPU
//! through Vulkan or on the CPU, or by ONNX Runtime on a Snapdragon's NPU
//! ([`fixed`]); [`place`] decides on which. One model finds the
//! text lines ([`lines`]); one reading model per script turns a line into
//! text ([`read`]); [`script`] decides which reading model a line gets.
//! All models come in one file ([`pack`]).

pub mod engine;
pub mod fixed;
pub mod lines;
pub mod list;
pub mod pack;
pub mod pdf;
pub mod place;
pub mod read;
pub mod script;

pub use pictures::decode;

#[allow(unsafe_code)]
pub mod sys {
    pub mod ncnn;
    #[cfg(all(windows, target_arch = "aarch64"))]
    pub mod onnx;
}

#[cfg(test)]
mod real_tests;
