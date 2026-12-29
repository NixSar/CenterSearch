#!/bin/bash
# Downloads the libraries a release is built with into third_party, and the
# OCR models: each file is checked against packaging/versions.sh first.
# From the project folder:
#   bash packaging/fetch.sh windows-x64 | windows-arm64 | linux-x64
set -euo pipefail
target="${1:?which system: windows-x64, windows-arm64 or linux-x64}"
. packaging/versions.sh
work=target/fetch
mkdir -p "$work" third_party/ncnn third_party/pdfium third_party/ffmpeg/licenses

# get <address> <SHA-256> <file>
get() {
    curl -fsSL --retry 6 -o "$work/$3" "$1"
    echo "$2 *$work/$3" | sha256sum -c -
}
# unpacked <file> <folder>: its folder, freshly unpacked. Windows has no
# unzip: its own tar reads zip files, the one in Git Bash does not.
unpacked() {
    rm -rf "${work:?}/$2"
    mkdir -p "$work/$2"
    case "$1" in
        *.zip)
            case "$target" in
                windows-*) "$(cygpath "$SYSTEMROOT")/System32/tar.exe" -xf "$work/$1" -C "$work/$2" ;;
                *) unzip -q "$work/$1" -d "$work/$2" ;;
            esac
            ;;
        *) tar -xzf "$work/$1" -C "$work/$2" ;;
    esac
}
# only <pattern>: the one path that matches
only() {
    local found=($1)
    [ "${#found[@]}" = 1 ] && [ -e "${found[0]}" ] || { echo "not one $1" >&2; exit 1; }
    echo "${found[0]}"
}

case "$target" in
    windows-*)
        arch="${target#windows-}"
        get "$NCNN/$NCNN_WINDOWS" "$NCNN_WINDOWS_SHA" ncnn.zip
        unpacked ncnn.zip ncnn
        ncnn=$(only "$work/ncnn/*/$arch/lib")
        if [ "$arch" = x64 ]; then
            get "$PDFIUM/pdfium-win-x64.tgz" "$PDFIUM_WINDOWS_X64_SHA" pdfium.tgz
            get "$FFMPEG/$FFMPEG_WINDOWS_X64" "$FFMPEG_WINDOWS_X64_SHA" ffmpeg.zip
        else
            get "$PDFIUM/pdfium-win-arm64.tgz" "$PDFIUM_WINDOWS_ARM64_SHA" pdfium.tgz
            get "$FFMPEG_ARM64/$FFMPEG_WINDOWS_ARM64" "$FFMPEG_WINDOWS_ARM64_SHA" ffmpeg.zip
        fi
        unpacked ffmpeg.zip ffmpeg
        mkdir -p third_party/ffmpeg/win/bin
        cp "$(only "$work/ffmpeg/*/bin")"/*.dll third_party/ffmpeg/win/bin/
        ;;
    linux-x64)
        get "$NCNN/$NCNN_LINUX" "$NCNN_LINUX_SHA" ncnn.zip
        unpacked ncnn.zip ncnn
        ncnn=$(only "$work/ncnn/*/lib")
        get "$PDFIUM/pdfium-linux-x64.tgz" "$PDFIUM_LINUX_SHA" pdfium.tgz
        get "$FFMPEG/$FFMPEG_LINUX" "$FFMPEG_LINUX_SHA" ffmpeg.tar.gz
        unpacked ffmpeg.tar.gz ffmpeg
        mkdir -p third_party/ffmpeg/linux/lib
        # The links to a library's full version become the library itself.
        cp -L "$(only "$work/ffmpeg/*/lib")"/lib*.so.?? "$(only "$work/ffmpeg/*/lib")"/lib*.so.? \
            third_party/ffmpeg/linux/lib/
        ;;
    *) echo "unknown system $target" >&2; exit 2 ;;
esac

rm -rf third_party/ncnn/lib
cp -r "$ncnn" third_party/ncnn/lib
tar -xzf "$work/pdfium.tgz" -C third_party/pdfium
# FFmpeg's licence texts: a folder for each library, or one file.
for text in "$work"/ffmpeg/*/licenses/*/* "$work"/ffmpeg/*/LICENSE.txt; do
    [ -f "$text" ] || continue
    from=$(basename "$(dirname "$text")")
    case "$text" in */licenses/*) name="${from,,}-$(basename "$text")" ;; *) name=ffmpeg-LICENSE.txt ;; esac
    cp "$text" "third_party/ffmpeg/licenses/$name"
done
get "https://raw.githubusercontent.com/Tencent/ncnn/$(basename "$NCNN")/LICENSE.txt" "$NCNN_LICENSE_SHA" ncnn-LICENSE.txt
cp "$work/ncnn-LICENSE.txt" third_party/ncnn/LICENSE.txt
get "$GLSLANG_LICENSE" "$GLSLANG_LICENSE_SHA" glslang-LICENSE.txt
cp "$work/glslang-LICENSE.txt" third_party/ncnn/glslang-LICENSE.txt
# ours <release address> <file> <SHA-256>: a file of CenterSearch's own
# releases, into third_party
ours() {
    if [ "${GH_TOKEN:-}" ]; then
        # Signed in, as on GitHub: also while the repository is private.
        gh release download "${1##*/}" --repo "$GITHUB_REPOSITORY" --pattern "$2" --output "$work/$2" --clobber
        echo "$3 *$work/$2" | sha256sum -c -
    else
        get "$1/$2" "$3" "$2"
    fi
    cp "$work/$2" third_party/
}
ours "$MODELS" "$MODELS_FILE" "$MODELS_SHA"
if [ "$target" = windows-arm64 ]; then
    ours "$NPU_PLUGIN" "$NPU_PLUGIN_FILE" "$NPU_PLUGIN_SHA"
fi
echo "third_party is ready for $target"
