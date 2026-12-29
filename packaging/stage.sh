#!/bin/bash
# Builds CenterSearch and gathers everything an installed CenterSearch holds
# in target/stage/CenterSearch. third_party is filled first
# (packaging/fetch.sh). From the project folder, on the system it is for:
#   bash packaging/stage.sh windows-x64 | windows-arm64 | linux-x64
set -euo pipefail
target="${1:?which system: windows-x64, windows-arm64 or linux-x64}"
case "$target" in
    linux-*) exe= ; pdfium=lib/libpdfium.so ; ffmpeg=(third_party/ffmpeg/linux/lib/lib{avutil,swresample,avcodec,avformat,swscale}.so.?*) ;;
    *) exe=.exe ; pdfium=bin/pdfium.dll ; ffmpeg=(third_party/ffmpeg/win/bin/{avutil,swresample,avcodec,avformat,swscale}-*.dll) ;;
esac
out=target/stage/CenterSearch
plugin=target/stage/ocr
documents=target/stage/documents
built="${CARGO_TARGET_DIR:-target}/release"

if [ "$exe" ]; then
    # The newest Visual C++ runtime with all the libraries needed: those of
    # the programs, and OpenMP for the OCR engine, whose folder is named
    # OPENMP for arm64.
    arch="${target#windows-}"
    runtime=
    for found in "/c/Program Files"*"/Microsoft Visual Studio"/*/*/VC/Redist/MSVC/*/"$arch"; do
        ls "$found"/Microsoft.VC*.CRT/msvcp140.dll "$found"/Microsoft.VC*.[Oo][Pp][Ee][Nn][Mm][Pp]/vcomp140.dll >/dev/null 2>&1 && runtime="$found"
    done
    if [ ! "$runtime" ]; then
        echo "the Visual C++ runtime for $arch is not whole on this computer; it has:" >&2
        find "/c/Program Files"*"/Microsoft Visual Studio"/*/*/VC/Redist /c/Windows/System32/vcomp140*.dll \
            \( -ipath "*$arch*" -o -iname "vcomp140*" \) >&2 2>/dev/null || true
        exit 1
    fi
fi

echo "1 of 5: building"
cargo build --release --locked -p service -p access -p ui-tray -p pictures -p ai-ocr -p documents -p plugin-file
access="$built/centersearch-access$exe"
if [ "$exe" ]; then
    # An administrator runs it from a folder other programs can write to: it
    # holds Microsoft's runtime itself and takes the system's libraries only.
    RUSTFLAGS="-C target-feature=+crt-static -C link-arg=-DEPENDENTLOADFLAG:0x800" \
        cargo build --release --locked -p access --target-dir "$built/static"
    access="$built/static/release/centersearch-access$exe"
fi
rm -rf target/stage
mkdir -p "$out/preview/ffmpeg-licenses" "$out/plugins" "$out/licenses" "$plugin/pdfium-licenses" "$documents/pdfium-licenses"

echo "2 of 5: the programs"
cp "$built/centersearch-service$exe" "$access" "$built/centersearch-tray$exe" "$out/"
if [ ! "$exe" ]; then
    # The installer, and what it puts in the applications menu.
    cp "$built/centersearch-setup" target/stage/
    cp packaging/linux/centersearch.desktop packaging/linux/centersearch.png "$out/"
fi
cp "$built/centersearch-preview$exe" "third_party/pdfium/$pdfium" "${ffmpeg[@]}" "$out/preview/"
cp third_party/ffmpeg/licenses/* "$out/preview/ffmpeg-licenses/"
notice=crates/pictures/FFMPEG-NOTICE.txt
[ "$target" = windows-arm64 ] && notice=crates/pictures/FFMPEG-NOTICE-ARM64.txt
cp "$notice" "$out/preview/ffmpeg-licenses/FFMPEG-NOTICE.txt"

echo "3 of 5: the plugins"
cp "$built/ai-ocr$exe" crates/ai-ocr/plugin.toml "third_party/pdfium/$pdfium" third_party/pp-ocrv5-mobile.csocr "$plugin/"
cp "$built/documents$exe" crates/documents/plugin.toml "third_party/pdfium/$pdfium" "$documents/"
for folder in "$plugin" "$documents"; do
    cp third_party/pdfium/LICENSE third_party/pdfium/licenses/* "$folder/pdfium-licenses/"
done
if [ "$exe" ]; then
    # Microsoft's runtime libraries, which a new Windows does not have,
    # beside every program: each folder is one the programs start from.
    for folder in "$out" "$out/preview" "$plugin" "$documents"; do
        cp "$runtime"/Microsoft.VC*.CRT/vcruntime140*.dll "$folder/"
    done
    # The OCR engine is written in C++ and works on several processor cores.
    cp "$runtime"/Microsoft.VC*.CRT/msvcp140*.dll "$runtime"/Microsoft.VC*.[Oo][Pp][Ee][Nn][Mm][Pp]/vcomp140.dll "$plugin/"
fi
"$built/plugin-pack$exe" "$plugin" "$out/plugins/ocr.csplugin"
"$built/plugin-pack$exe" "$documents" "$out/plugins/documents.csplugin"
if [ "$target" = windows-arm64 ]; then
    # The OCR plugin that reads on the NPU, which the installer downloads: a
    # copy of the one in third_party with this version's program, the
    # runtime libraries it is built for, and its description.
    npu=target/stage/ocr-npu
    mkdir -p "$npu" target/release-files
    "$(cygpath "$SYSTEMROOT")/System32/tar.exe" -xf third_party/ocr-npu.csplugin -C "$npu"
    [ -f "$npu/ai-ocr.exe" ] && [ -f "$npu/plugin.toml" ] && [ -f "$npu/onnxruntime.dll" ] ||
        { echo "third_party/ocr-npu.csplugin is not the OCR plugin for the NPU" >&2; exit 1; }
    cp "$plugin"/ai-ocr.exe "$plugin"/vcruntime140*.dll "$plugin"/msvcp140*.dll "$plugin"/vcomp140.dll "$npu/"
    cp crates/ai-ocr/plugin-npu.toml "$npu/plugin.toml"
    "$built/plugin-pack$exe" "$npu" target/release-files/ocr-npu.csplugin
    rm -rf "$npu"
fi

echo "4 of 5: the licences"
cp LICENSE-MIT LICENSE-APACHE CREDITS.md "$out/licenses/"
cp third_party/ncnn/LICENSE.txt "$out/licenses/ncnn-LICENSE.txt"
cp third_party/ncnn/glslang-LICENSE.txt "$out/licenses/glslang-LICENSE.txt"
mkdir "$out/licenses/pdfium"
cp third_party/pdfium/LICENSE third_party/pdfium/licenses/* "$out/licenses/pdfium/"
python="$(command -v python3 || command -v python)"
"$python" packaging/rust-licenses.py "$out/licenses/rust-libraries.txt"
echo "5 of 5: done"
rm -rf "$plugin" "$documents"
du -sh "$out"
