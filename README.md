<p align="center"><img src="docs/images/icon.png" width="96" height="96" alt="CenterSearch icon"></p>

<h1 align="center">CenterSearch</h1>

<p align="center"><strong>A one-stop center for searching your computer and the computers you connect to on your local network.</strong></p>

<div align="center" markdown="1">

[Install](#install) ·
[Features](#features) ·
[Document search](#how-document-text-indexing-works) ·
[Local AI OCR](#how-local-ai-ocr-indexing-works) ·
[Manual](docs/getting-started.md)

</div>

CenterSearch searches your computer and the computers on your local network that
you pair with it. It is written in Rust, built on very fast algorithms and
designed to handle millions of files. The actual speed depends on the file
system.

A keyboard shortcut of your choice (Ctrl+Alt+S by default) opens it and sends it
back to the tray. As you type, it finds files and folders by name. Turn on the
included Documents and OCR plugins, and it also searches the text inside your
documents and, with the help of local AI, inside your images. The AI is
PaddleOCR, which runs on your GPU, NPU (on Snapdragon X1 and X2 only) or CPU.
All three are perfectly usable on most systems, but the speed varies, and the
GPU is the fastest.

You can open and copy files from paired computers.

It is private: nothing ever leaves your computers, and the text read from your
files is encrypted at rest.

![Searching for "warranty" finds a photo of a receipt and two scanned documents. The line with the word is outlined in the preview.](docs/images/text-in-a-photo.png)

## Install

Download the file for your system from the
[latest release](https://github.com/NixSar/CenterSearch/releases/latest) and
open it.

| Your system | File |
| --- | --- |
| Windows | `…-windows-x64.exe` |
| Windows on ARM | `…-windows-arm64.exe` |
| Linux | `…-linux-x64.tar.gz`, then open `centersearch-setup` in it |

The installer asks how to install CenterSearch:

- **With administrator rights.** Finds all files on all drives by name, including
  other users' files. Starts with the computer, so paired computers can search
  it even when nobody is signed in. An administrator must confirm the
  installation.
- **With user rights.** Finds only the files your account can open. Runs only
  while you are signed in, so paired computers can search it only then. No
  administrator needed.

You need Windows 10 or later, or an x64 Linux with systemd and a Wayland
desktop. The [manual](docs/getting-started.md) explains everything else.

## Features

### Search

- **Near-instant search.** Results appear as you type, even with millions of
  files.
- **Extremely fast indexing.** Whole drives are indexed quickly, and the index
  then keeps itself up to date. The speed depends on the file system; NTFS is
  the fastest.
- **No clutter.** Temporary files, caches and the system's own files are left
  out, unless you want them.
- **Network shares.** Search shared folders on your network: SMB on Windows,
  SMB and NFS on Linux.
- **Everyone has their own.** Each user of a computer has a CenterSearch of their
  own, with an index nobody else sees.
- **Paired computers.** Search your other computers over the local network, and
  open and copy their files where you allow it.
  Pair them once with a code; the connection is encrypted.
  [Paired computers](docs/machines.md)

### Text in your files

- **Document search.** Finds PDF, Word, Excel, PowerPoint and many other
  documents by the text in them.
- **Local AI OCR.** Finds images by the text in them. It ships with PP-OCRv5 by
  [PaddleOCR](https://github.com/PaddlePaddle/PaddleOCR), AI models that are
  both fast and accurate.
- **Encrypted at rest.** The text read from your files is always stored
  encrypted.

### Preview

- **Fast, built-in preview.** Photos, camera RAW, Photoshop files, PDFs,
  videos, music, text and Markdown. FFmpeg is built in for video and music.

![Photos from two holiday folders, with a sunset shown in the preview](docs/images/photos-with-preview.png)

### Make it yours

- **Your own commands** in the right-click menu.
  [The right-click menu](docs/actions.md)
- **Saved searches.** Give a long search a short keyword, such as `holiday:`,
  and use it like any other filter. [Saved searches](docs/saved-searches.md)
- **Plugins with as few rights as possible.** The OCR plugin, for example, has
  no network access and gets only the files it has to read.
  [Plugins](docs/plugins.md)

![The right-click menu on three selected photos, with two commands of the user's own](docs/images/right-click-menu.png)

*"Resize for email" and "Pack with 7-Zip" are commands added by the user.*

### Works on

- **Systems.** Windows, Windows on ARM and Linux.
- **Drives.** NTFS, FAT32 and exFAT. On Linux also ext4, Btrfs and XFS.

## How document text indexing works

In Settings > Plugins, set up Encryption, then turn on Documents. It reads PDF,
Word, Excel, PowerPoint, OpenDocument, RTF, EPUB, HTML, Markdown, CSV and plain
text files, and CenterSearch stores their text encrypted on your computer.
Every word goes into an index, so a search looks the word up instead of reading
all the text again. New and changed files are read automatically.

## How local AI OCR indexing works

In Settings > Plugins, set up Encryption, then turn on OCR. The PP-OCRv5 models
ship with CenterSearch and run on your GPU or, where it cannot be used,
more slowly on the CPU. They read the text in your
photos, screenshots and scanned PDFs, and CenterSearch stores it encrypted on
your computer. Type a word and the image is found.

On computers with a Snapdragon X or X2, the installer offers to read on the NPU
instead, which keeps the GPU free for your other work.

## Credits

CenterSearch was inspired by [Everything](https://www.voidtools.com) by
voidtools. It is built on PaddleOCR, ncnn, PDFium, FFmpeg, egui and many more,
all named in [Credits](CREDITS.md).

## License

[MIT](LICENSE-MIT) or [Apache 2.0](LICENSE-APACHE), whichever you prefer.
Contributions are accepted under both.

The OCR plugin that reads on the NPU, offered by the installer for Windows on
ARM, contains libraries by Qualcomm that are not open source.
