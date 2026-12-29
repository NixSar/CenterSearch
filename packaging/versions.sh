# The libraries a release is built with: the release each comes from and the
# SHA-256 of its files. The build stops when a download is any other file.
NCNN=https://github.com/Tencent/ncnn/releases/download/20261020
NCNN_WINDOWS=ncnn-20261020-windows-vs2022.zip
NCNN_WINDOWS_SHA=ef9fe4463e5db0f41484ad25e91686e709b91e400858639aed631c280dfa91d4
NCNN_LINUX=ncnn-20261020-ubuntu-2204.zip
NCNN_LINUX_SHA=0e364326f6b6e225f1d1886e2127898c9d3383811a894e2680d156f589fe2641
NCNN_LICENSE_SHA=7c974bac98848df46be1af5bdaa3c3c9c01f6082a90f55caeb7f60c6208aa255
# The licence of glslang, which is built into ncnn, at the version ncnn has.
GLSLANG_LICENSE=https://raw.githubusercontent.com/nihui/glslang/780b6a209132dc74e99458f62ebe5fa7e57c41cf/LICENSE.txt
GLSLANG_LICENSE_SHA=17e70c676e1521ff3e4686f04a2053d93a7e28a33be8de7ec37ab0ff72feb677

PDFIUM=https://github.com/bblanchon/pdfium-binaries/releases/download/chromium%2F8218
PDFIUM_WINDOWS_X64_SHA=b2618ee0062c49b784d42457f8ec9a7fa600f2068f3a3da29abed81966eae6ec
PDFIUM_WINDOWS_ARM64_SHA=72514821b33ee659bbd7715ccfdd8764130045255a3220bf3081b2181d9a16de
PDFIUM_LINUX_SHA=56a043d7a70a28d990a6dad6a72c84f7587d41c5ed763c830da58e06e3fcbc3b

FFMPEG=https://github.com/alpha2-sh/ffmpeg-builds/releases/download/ffmpeg-8.1.3-shared-build1
FFMPEG_WINDOWS_X64=ffmpeg-8.1.3-shared-win-x64.zip
FFMPEG_WINDOWS_X64_SHA=be238adbd1ca872c460d98d6b56ce1867f97d2de76a267922657b9f5a8078102
FFMPEG_LINUX=ffmpeg-8.1.3-shared-linux-x64.tar.gz
FFMPEG_LINUX_SHA=805d67c744542cd912d4c37d7b8c4e4072edd516f3ad110ee7b44c626586951c
FFMPEG_ARM64=https://github.com/BtbN/FFmpeg-Builds/releases/download/autobuild-2026-11-30-12-45
FFMPEG_WINDOWS_ARM64=ffmpeg-n8.1.3-1018-g945159fc5b-winarm64-lgpl-shared-8.1.zip
FFMPEG_WINDOWS_ARM64_SHA=dde12c5d3b03a9c1d6aa1084fd792f3071da7009b4b518e51c34e5cddaaee503

# The OCR models, packed into one file (docs/building.md).
MODELS=https://github.com/NixSar/CenterSearch/releases/download/ocr-models-1
MODELS_FILE=pp-ocrv5-mobile.csocr
MODELS_SHA=3fcca21d872e8f22a4a36db15906acf0a3c277fd2d82e60cf10c82e71bca7917

# The OCR plugin for the NPU that the one of a release is made from: its
# libraries and models are taken over (docs/building.md).
NPU_PLUGIN=https://github.com/NixSar/CenterSearch/releases/download/ocr-npu-1
NPU_PLUGIN_FILE=ocr-npu.csplugin
NPU_PLUGIN_SHA=4f9f3592d1efa0499aa231b1cfe7f556a4869815cb9f2b6b5b84215cd3cc786a
