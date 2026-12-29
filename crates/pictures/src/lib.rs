//! Image files and PDF pages to pixels. The OCR plugin reads what this
//! gives, and `centersearch-preview` draws it for the preview pane.

pub mod decode;
pub mod encoding;
pub mod heic;
pub mod pdf;
pub mod psd;
pub mod raw;
