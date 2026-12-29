# Building CenterSearch

CenterSearch is written in Rust and needs Rust 1.95 or newer.

    cargo build --release
    cargo test --workspace

## Making the packages

On the system the packages are for, with Rust, Python, bash and curl, on
Windows also Visual Studio with its C++ tools, on Linux also `unzip`:

    bash packaging/fetch.sh windows-x64
    bash packaging/stage.sh windows-x64

`windows-arm64` and `linux-x64` stand for the other systems. `fetch.sh`
downloads the libraries named in `packaging/versions.sh` and checks each
one; `stage.sh` builds CenterSearch and gathers everything an installed
CenterSearch holds in `target/stage/CenterSearch`. The packages are then made
in `target/release-files`:

- Windows, with Inno Setup 6.7:
  `iscc /DVersion=1.0.0 /DArch=x64 packaging\windows\CenterSearch.iss`
- Linux: `bash packaging/linux/packages.sh`, which makes the `.tar.gz` with the
  installer `centersearch-setup` and the files it installs

GitHub does the same for every version: a pushed tag such as `v1.0.0` builds
the packages for all systems, installs and removes each one, and puts them in a
pre-release (`.github/workflows/release.yml`). The tag has to match the version in
`Cargo.toml`, and `CHANGELOG.md` needs a section for it (`## 1.0.0`). Neither the
download page nor the update check shows a pre-release; it becomes the latest
release once it is tested:
`gh release edit v1.0.0 --prerelease=false --latest`.

## The parts

The `ai-ocr` plugin links the ncnn library, so a build of the whole workspace
needs it in `third_party/ncnn` (`lib` of the `ncnn-*-windows-vs2022` release of
github.com/Tencent/ncnn, `x64` or `arm64`, on Windows; of the
`ncnn-*-ubuntu-2204` release on Linux, where it is linked with the system's
`libstdc++` and `libgomp`). To read PDF documents this plugin and `documents`
load the PDFium library from their own folders at run time (`pdfium.dll`,
`libpdfium.so`): the `pdfium-win-x64`, `pdfium-win-arm64` or `pdfium-linux-x64`
release of github.com/bblanchon/pdfium-binaries, unpacked into
`third_party/pdfium`. Its licence texts (`LICENSE` and `licenses` there) go
into every release and plugin file that holds the library. Its model file,
`pp-ocrv5-mobile.csocr`, is made from the six PP-OCRv5 mobile models of
PaddlePaddle on huggingface.co (`PP-OCRv5_mobile_det_onnx`, and
`PP-OCRv5_mobile_rec_onnx` with its `latin_`, `cyrillic_`, `el_` and `korean_`
kin), each in a folder of its name, with its `inference.yml`, and converted
with pnnx to `inference.ncnn.param` and `inference.ncnn.bin`:

    cargo run -p ai-ocr --release --bin ocr-pack -- <models folder> pp-ocrv5-mobile.csocr

The plugin file is made, on the system it is for, from a folder that
holds the program `ai-ocr` (from `target/release`), `plugin.toml` (from
`crates/ai-ocr`), the PDFium library with its licence texts, and
`pp-ocrv5-mobile.csocr`, the same file on both systems:

    cargo run -p plugin-file --release --bin plugin-pack -- <folder> ocr.csplugin

The plugin that reads on the NPU, for Windows on ARM, is made from the same folder
with these changes:

- `plugin-npu.toml` (from `crates/ai-ocr`) as `plugin.toml`;
- `onnxruntime.dll` 1.32.0 and `onnxruntime_providers_qnn.dll` 2.9.0, built
  without telemetry;
- from the `onnxruntime-qnn` 2.9.0 package on pypi.org: `QnnHtp.dll`,
  `QnnHtpPrepare.dll`, `QnnSystem.dll`, and for the Snapdragon X1 (V73) and X2
  (V81) `QnnHtpV73Stub.dll`, `libQnnHtpV73Skel.so`, `libqnnhtpv73.cat` and the
  same three for V81;
- the licence texts of all these in the folder `npu-licenses`;
- `pp-ocrv5-mobile-npu.csocr`, a pack like `pp-ocrv5-mobile.csocr`
  (`crates/ai-ocr/src/pack.rs`) with the unchanged `inference.onnx` of the same six
  models as `det.onnx` and `<script>.onnx`, and the `<script>.dict` of the other
  pack. `ocr-pack` does not make it.

One such file, `ocr-npu.csplugin`, lies in the release `ocr-npu-1` on GitHub, a
pre-release that is only used for building. `fetch.sh windows-arm64` downloads
and checks it, and `stage.sh` makes this version's plugin from it: the program,
Microsoft's runtime libraries and `plugin.toml` are new, everything else is taken
over. It is written to `target/release-files`, goes into the release beside the
installer, and the installer downloads it from there. To make the installer for
Windows on ARM, `iscc` is also given the file's SHA-256 and its size in bytes:
`/DNpuSum=… /DNpuBytes=…`. A file with other libraries or models goes into a
release of its own, `ocr-npu-2` and so on, named in `packaging/versions.sh`.

The `documents` plugin is made the same way, into `documents.csplugin`, from
its program, `plugin.toml` (from `crates/documents`) and the PDFium library
with its licence texts.

`ocr.csplugin` and `documents.csplugin` go into the `plugins` folder beside the
service's program. The plugin that reads on the NPU goes there as `ocr.csplugin`, in
place of the usual one.

The program that draws previews, `centersearch-preview` (`cargo build --release
-p pictures`), goes into the folder `preview` beside the service's program and
the search window, together with the PDFium library; its licence texts go into
`licenses/pdfium`. Without the library, PDFs have no preview.

Videos and music are read with FFmpeg 8.1, whose libraries stand beside the
preview program and are loaded when one is shown (`avutil`, `swresample`,
`avcodec`, `avformat` and `swscale`, as `avcodec-62.dll` or
`libavcodec.so.62`). They are those of the `win-x64` and `linux-x64` packages
of the release `ffmpeg-8.1.3-shared-build1` of
github.com/alpha2-sh/ffmpeg-builds, in `third_party/ffmpeg`: `win/bin`,
`linux/lib` and `licenses`. For Windows on ARM they are those of
github.com/BtbN/FFmpeg-Builds. Only a build under the LGPL may be used, and it
needs `libdav1d` for AV1. A release of CenterSearch includes:

- the libraries as separate files;
- a folder `ffmpeg-licenses` beside them, with the licence texts of FFmpeg and
  of the libraries built into it, and `FFMPEG-NOTICE.txt` from
  `crates/pictures` (for Windows on ARM made from `FFMPEG-NOTICE-ARM64.txt`);
- in that notice, links to the source of this FFmpeg version and to its
  build scripts. They must work as long as the release is offered.

The tests keep their files in `target/test-files`. Other folders are set in
`.cargo/config.toml`; one that is set must exist:

    [env]
    CENTERSEARCH_TEST_DIR = 'D:\tests'
    CENTERSEARCH_LARGE_TEST_DIR = 'F:\tests'
    CENTERSEARCH_OCR_MODELS = 'F:\models\pp-ocrv5-mobile.csocr'

The second is for the tests that make very many files. The third is the OCR
models, which are otherwise read from `third_party/pp-ocrv5-mobile.csocr`,
where `packaging/fetch.sh` puts them.

The videos and the music for the tests of the preview are in
`crates/pictures/tests/videos` and `crates/pictures/tests/music`.

The tests of the OCR plugin with the real models need Windows with its fonts,
the model file, a GPU, `third_party/pdfium`, and photos of the kinds
`.arw`, `.avif` and `.heic` in `ocr/samples` of the test folder:

    cargo test -p ai-ocr --release -- --ignored --nocapture --test-threads=1

The test of the plugin file in the real service, started with the rights a
release gives a plugin, needs `ocr.csplugin` and `documents.csplugin` in
`target\release\plugins`, and the files the tests above make:

    cargo test -p centersearch-tests --release --test ocr_real -- --ignored --nocapture

License check of all dependencies (needs `cargo install cargo-deny`):

    cargo deny check
