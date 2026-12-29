# Credits

CenterSearch exists because of the work of many others. Thank you.

The full licence texts are installed with CenterSearch, in its `licenses`
folder; those of FFmpeg and the libraries in it are in
`preview/ffmpeg-licenses`.

## Inspiration

[Everything](https://www.voidtools.com) by voidtools showed that every file
on a computer can be found the moment you type its name.

## Text in documents

| What | Used for | Licence |
| --- | --- | --- |
| [anydoc](https://crates.io/crates/anydoc) | Office, OpenDocument, RTF and EPUB files | MIT |
| [PDFium](https://pdfium.googlesource.com/pdfium/) by Google, built by [bblanchon](https://github.com/bblanchon/pdfium-binaries) | PDF documents | BSD-3-Clause and Apache-2.0 |
| [encoding_rs](https://github.com/hsivonen/encoding_rs) and [chardetng](https://github.com/hsivonen/chardetng) | text files in every encoding | MIT, Apache-2.0 and BSD-3-Clause |

## Text in images and PDFs

| What | Used for | Licence |
| --- | --- | --- |
| [PaddleOCR](https://github.com/PaddlePaddle/PaddleOCR) by PaddlePaddle | the PP-OCRv5 AI models that find and read text | Apache-2.0 |
| [ncnn](https://github.com/Tencent/ncnn) by Tencent, with its converter [pnnx](https://github.com/pnnx/pnnx) | running the models on the graphics card and the processor | BSD-3-Clause |
| [glslang](https://github.com/KhronosGroup/glslang) by Khronos | preparing ncnn's work for the graphics card | BSD-3-Clause and others |
| [ONNX Runtime](https://github.com/microsoft/onnxruntime) by Microsoft, with its [QNN part](https://github.com/onnxruntime/onnxruntime-qnn) | running the models on the NPU | MIT |
| [Qualcomm AI Engine Direct](https://www.qualcomm.com/developer/software/qualcomm-ai-engine-direct-sdk) | the NPU's own libraries | Qualcomm's own licence terms; not open source |

The last two are only in the OCR plugin that reads on the NPU, which the
installer for Windows on ARM offers. Their licence texts are inside that
plugin, in its folder `npu-licenses`.

## Preview

| What | Used for | Licence |
| --- | --- | --- |
| [PDFium](https://pdfium.googlesource.com/pdfium/) by Google, built by [bblanchon](https://github.com/bblanchon/pdfium-binaries) | PDF documents | BSD-3-Clause and Apache-2.0 |
| [FFmpeg](https://ffmpeg.org), built by [alpha2-sh](https://github.com/alpha2-sh/ffmpeg-builds) and, for Windows on ARM, [BtbN](https://github.com/BtbN/FFmpeg-Builds) | videos and music | LGPL-2.1 or later; LGPL-3.0 or later on Windows on ARM |
| [dav1d](https://code.videolan.org/videolan/dav1d) by VideoLAN | AV1 videos | BSD-2-Clause |
| [image](https://github.com/image-rs/image) | JPEG, PNG and other pictures | MIT or Apache-2.0 |
| [Heifer](https://github.com/HarpeLm/Heifer) | HEIC and AVIF pictures | MIT or Apache-2.0 |
| [pulldown-cmark](https://github.com/raphlinus/pulldown-cmark) | Markdown | MIT |

## The window

| What | Used for | Licence |
| --- | --- | --- |
| [egui](https://github.com/emilk/egui) | everything you see in the window | MIT or Apache-2.0 |
| [winit](https://github.com/rust-windowing/winit) | the window itself | Apache-2.0 |
| The fonts Ubuntu, Hack, Noto Emoji and emoji-icon-font, with egui | the letters and symbols | UFL-1.0, MIT, OFL-1.1 |
| [tray-icon](https://github.com/tauri-apps/tray-icon), [global-hotkey](https://github.com/tauri-apps/global-hotkey) | the tray icon and the keyboard shortcut | MIT or Apache-2.0 |
| [rfd](https://github.com/PolyMeilex/rfd), [trash](https://github.com/ArturKovacs/trash), [wayland-rs](https://github.com/smithay/wayland-rs), [ashpd](https://github.com/bilelmoussaoui/ashpd) | dialogs, the trash and the Linux desktop | MIT |

## Security

| What | Used for | Licence |
| --- | --- | --- |
| [RustCrypto](https://github.com/RustCrypto) (argon2, chacha20poly1305, blake2, sha2, zeroize) | encrypting the text read from your files | MIT or Apache-2.0 |
| RustCrypto (aes, aes-gcm, hmac, md-5) | the connection to Windows shares on Linux | MIT or Apache-2.0 |
| [redb](https://github.com/cberner/redb) | the file that text is kept in | MIT or Apache-2.0 |
| [snow](https://github.com/mcginty/snow), after the [Noise Protocol](https://noiseprotocol.org) | the connection between paired computers | MIT or Apache-2.0 |
| [curve25519-dalek](https://github.com/dalek-cryptography/curve25519-dalek) | pairing computers by a code | BSD-3-Clause |

## Searching

| What | Used for | Licence |
| --- | --- | --- |
| [regex](https://github.com/rust-lang/regex), [memchr](https://github.com/BurntSushi/memchr), [rayon](https://github.com/rayon-rs/rayon) | fast searching on every processor core | MIT, Apache-2.0 or Unlicense |
| [ICU4X](https://github.com/unicode-org/icu4x) by Unicode | searching in every alphabet | Unicode-3.0 |

## Windows

The packages for Windows hold Microsoft's
[Visual C++ runtime](https://learn.microsoft.com/cpp/windows/redistributing-visual-cpp-files),
unchanged and under Microsoft's own licence terms.

CenterSearch is written in [Rust](https://www.rust-lang.org) and uses many
more of its community's libraries. All of them are named, with their
licences, in `rust-libraries.txt` in the `licenses` folder.
