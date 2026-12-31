# Plugins

A plugin adds something to CenterSearch: rows of its own for a search, or
work on your files, such as reading the text in documents and pictures.

## Where plugins are

CenterSearch has a `plugins` folder inside the folder it is installed in
(Windows: `C:\Users\<account>\AppData\Local\Programs\CenterSearch\plugins`;
Linux: `~/.local/opt/centersearch/plugins`). Every plugin in that folder
is listed under Settings > Plugins; its file name may have English letters,
digits, `-`, `_` and `.`, at most 44 before `.csplugin`. A plugin put there,
changed or taken away is noticed within two seconds; nothing needs a restart.

A plugin is one file, `<name>.csplugin`. It is a zip archive that holds
everything the plugin needs: its program, its libraries and its models.
At the top of the archive is the manifest `plugin.toml`, by which
CenterSearch recognises a plugin:

    name = "OCR"
    version = "1.0.0"
    kind = "worker"            # "search" or "worker"
    program = "ai-ocr"         # the program in the archive
    protocol = 6               # the CenterSearch plugin version it is made for
    network = "none"           # "none", "local" or "internet"
    description = "Indexes the text in images and PDF files."
    tasks = ["ocr"]            # a worker: the work it does
    models = ["pp-ocrv5-mobile.csocr"]   # a worker: the models in the archive

A worker for documents has `tasks = ["text"]`, no models, and the endings of
the files it reads: `endings = ["pdf", "docx"]`. A text setting with the key
`endings` lets the user add more.

A plugin that needs longer than 10 minutes for a single step (see "A plugin that
stands still") sets its own time: `hung_after_minutes = 30`, from 1 to 1440.
Loading its model has 5 minutes at most.

Settings the plugin offers follow as `[[setting]]` entries. A label that
ends in brackets shows what is in them as the setting's explanation. A plugin file
holds at most 10,000 files and 1 GB unpacked, and no links.

`documents.csplugin` and `ocr.csplugin` are installed there together with
CenterSearch.

## Enabled or disabled

Each plugin has a tick. An enabled plugin runs, a disabled one does not. The
status below its name is green while it works or has nothing to do, orange
while it waits or needs something from you, and red when it cannot run.

A plugin that cannot run is disabled by CenterSearch, and its row says
why, for example:

- "This is not a plugin file: it is not a zip archive. Copy
  the plugin file to the plugins folder again."
- "The plugin file contains no plugin.toml, so it is not one for CenterSearch."
- "Its program ai-ocr.exe is missing from the plugin file. Copy the plugin file
  to the plugins folder again."
- "Its model pp-ocrv5-mobile.csocr is missing from the plugin file. Copy the
  plugin file to the plugins folder again."
- "It is made for another version of CenterSearch. Install the plugin file made
  for this version."
- "It asks for network access, which a plugin that reads your files is not
  given."
- "It stopped 3 times within 10 minutes, the last time because …. Enable it
  to try again."

A plugin whose file is at fault cannot be enabled until the file is
replaced. Any other is enabled again with its tick.

## What a plugin is doing

The row of an enabled plugin says what it is doing:

- "Starting"
- "Idle", or for a plugin that works on files "Idle: no files to index"
- "Indexing: 1,240 of 52,000 files, 15 a second, about 56 minutes left, on
  AMD Radeon RX 9070 XT (GPU), 16 GB"
- "Waiting: drives are still being indexed. Done so far: 20 files": the files of a
  drive are read once the drive is indexed.
- "Done: 52,000 files, 12 failed, on AMD Radeon RX 9070 XT (GPU),
  16 GB"
- "Done: 9,000 files, 2 indexed only in part": of those files the first 10 MB of
  text or the first 2,000 pages of a PDF were read. The rest of their text is
  not found.
- "Done: 1,204 files, 3 failed, 284 no access, 228 online only":
  - failed: the plugin could not read the file.
  - no access: the system does not let CenterSearch open it.
  - online only: the file is in OneDrive, Proton Drive or the like and not on
    this computer. It is never downloaded, and is read by itself once it is on
    the disk.

  The same numbers stand in the row while files are being read.
- "Waiting: …" with the reason, such as a locked store or a drive that is
  still being indexed

## A plugin that stands still

A plugin is left alone as long as it goes forward, however slow the computer is:
each finished file, page of a long document, model or search is a step. When no
step comes for 10 minutes, or the time the plugin sets itself, it is ended and
started again; while it loads its model, after 5 minutes at most. The file it stood still on comes after the others; the third
time it stays failed. A plugin is not disabled for this. The time the computer
sleeps does not count. Steps within one file or search count up to 100,000;
after that only its result does.

A plugin whose program ends by itself is started again too, and so is one that
sends an answer that does not fit what it was asked for. Three such ends within
10 minutes disable it.

## Files to read

A plugin that works on files reads those of every location under Settings >
Indexing. Each location there has:

- "Exclude from plugins": a ticked plugin does not read the files of this
  location. Where one location lies in another, the inner one decides.
- "Excluded folders": folders that are not indexed, so no plugin reads them.

The files are taken from the index, so a plugin reads only what is
indexed. A file that is no longer read loses its stored text.
Files are opened with the rights of your account, also when CenterSearch is
installed with administrator rights. A file your account may not open is counted
under "no access".

## Encryption

Everything a plugin reads is stored by CenterSearch, encrypted, on this
computer. A plugin has no place of its own to keep anything: it hands what
it reads to the service, the folder it runs in is empty and read-only, and
on Windows its container is made anew at each start, so nothing it wrote
there is left. Only when a running plugin moves to the GPU or NPU after the
sign-in does it keep the container.

The key is guarded by two things together: this computer's key store, and
a password, a key file, or both, which you choose under "Encryption". The
password or key file does not open the stored text on another computer.
The key store also keeps a key made from the password, never the password
itself, unless you have it asked for at every start (see below); a key
file it never keeps. The first
time you enable a plugin that works on files, its tick asks for the
password or key file and enables the plugin once that is saved.

The key store's half is made with the first choice and sealed for your account
on this computer only: by CenterSearch Access when CenterSearch is installed with
administrator rights, else by the account's own key store (Windows: its data
protection; Linux: `systemd-creds`, with systemd 256 or later). Where a Linux
system has none, the half is in a file only your account reads, which the page
then says.

"Set up…" or "Change…" picks a password, a key file, or both, and keeps
what is stored. A change needs the current password, or the key file in
its place, also while the text is unlocked. A password has at least 8
characters; the page says how strong it is. After a change neither the old
password nor the old key file opens a copy of the stored text with what is
kept on this computer now. If a step of it fails, everything stays as it was. A first
setup that a power failure interrupts is cleared at the next start, and
encryption is "Not set up" again.

- With a password, stored text unlocks by itself after every start of the
  service: the key made from it is kept, sealed as above. With administrator
  rights and on Linux the computer's security chip (TPM) is used where there is
  one: a disk taken out of the computer does not open then. When the chip is
  cleared, you type the password once. Someone with administrator rights on this
  computer can get at the text.
- After a wrong password the next try waits: 1 second, then twice as long
  each time, up to about a minute.
- "Ask for the password every time the service starts" deletes the kept
  password. Stored text then stays locked after every start until you type
  it. Clear the box and type the password once to have it kept again.
- On Linux with user rights and a systemd older than 256 a password is never
  kept, and is always asked for.
- "Lock now" locks stored text until you type the password or the service
  starts again. With "Ask for the password every time the service starts" only
  the password unlocks it.
- While stored text is locked, the search window says so under the search
  box and takes the password there. "Not now" hides that until the text is
  locked again. When a key file is missing, it says that instead.
- With a key file alone, work goes on by itself while the file is where
  you said. When the computer's half was sealed by the security chip and the chip
  is cleared, the stored text cannot be opened and your files have to be read
  again. With both, the key file has to be there beside the password. The file is
  read as your account, is a plain file on this computer, and a link is not
  taken.
- "Create…" writes a new key file of 32 random bytes. Keep a copy: without
  it the stored text cannot be opened.

A password is overwritten in memory once it was used, in the window, in
the service and in the messages between them. While stored text is
unlocked, its key is kept out of the page file and of crash reports.

## Plugins and the index

A plugin adds nothing to the index and has no index of its own.

- A plugin that reads files gets them from the index, one at a time.
  CenterSearch stores the text it returns, encrypted, in one file shared by
  all such plugins. A search looks in both and shows one list; without the
  text, or while it is locked, files are still found by name.
- A plugin that answers searches gets what you type and returns rows,
  shown under its name. It keeps nothing.

Settings > Indexing > Storage shows the size of the index and of the text.

## Stored text

- "Retry failed files" has every file that failed or gave no access wait again.
- "Delete stored text…" removes the stored text, not your files. Used
  while the stored text is locked it removes the key as well: the way on
  after a lost password or key file, which cannot be recovered.

Stored text is compressed. After an update that changes how it is stored, it
is converted by itself once it is unlocked: no file is read again, and the
password and key file stay the same. Until that is done, files are found by
name only, and the plugin's row shows how far it is. If the drive has too
little free space, the row says so and the text stays as it is.

## How files are worked on

- One file at a time for each plugin, at below-normal priority.
- Files of at most 256 MB: for the Documents plugin those listed below, for
  the OCR plugin files ending in jpg, jpeg, png, webp, bmp, gif, tif,
  tiff, avif, heic or heif, PDF documents (pdf), and camera RAW files
  (arw, cr2, cr3, nef, dng, raf, orf, rw2, pef, srw).
- The files are taken from the index when the plugin is enabled, after a
  change of "Exclude from plugins", as soon as a drive or folder is indexed, and
  every 10 minutes. A changed file is read
  again once it stays unchanged for a minute; a removed file loses what was read from it; a moved one keeps it.
- A file may take as long as it needs. One the plugin fails on, or crashes on, is
  tried once more and then stays failed.
- A file another program has open is tried again at the next look.

## What a plugin can reach

Each plugin runs with few rights (Windows: in an AppContainer of its own;
Linux: shut in by Landlock, without which no plugin is started, and by a filter
on system calls). It reads its own unpacked files and nothing else, keeps
nothing, and reaches the network only as its manifest says; a plugin that works
on files has no network at all.

The service opens each file itself and hands the open file to the plugin.
The plugin is sent no path and no folder of yours, and it cannot open
your files on its own. A link is never followed.

The service log ([where it is](getting-started.md#the-log)) names each file
a plugin could not read, crashed on or stood still on, by its full path and
with the reason. It holds no text read from a file. The reason is logged in
the plugin's own words, so a plugin never puts text from a file or search
words in it. What a plugin that works on files prints as error output is not
logged, only how much of it there was. Files that are only online are not
listed.

## The Documents plugin

`documents.csplugin` reads the text in documents. It holds the program
`documents` and the PDFium library.

What it reads:

- PDF: the text of each page, not scanned pages, and no PDF that needs a
  password. While the OCR plugin is on, it reads the PDFs among its files,
  scanned pages included, and Documents leaves them to it: no PDF is read
  twice.
- Microsoft Office, old and new: doc, docx, docm, dot, dotx, dotm, xls, xlsx,
  xlsm, xlsb, xltx, xltm, ppt, pptx, pptm, pps, ppsx, ppsm, pot, potx, potm.
- OpenDocument: odt, ott, ods, ots, odp, otp.
- rtf, epub, htm, html, xhtml.
- Text files: txt, md, markdown, csv, in any encoding.

Its setting "Also read text files ending in" takes more endings, such as
`log, ini, xml`: such files are read as plain text.

Of each file up to 10 MB of text is read, of a PDF up to 2,000 pages. A document that needs a password
stays failed.

## The OCR plugin

`ocr.csplugin` reads the text in pictures and PDF documents. It holds the
program `ai-ocr`, which runs PP-OCRv5 models with the ncnn library on the
GPU (through Vulkan) or on the CPU, the PDFium library for PDF documents
(`pdfium.dll` on Windows, `libpdfium.so` on Linux), and its
models in one file, `pp-ocrv5-mobile.csocr`: the model that finds text
lines and one reading model per script: Latin (English and most
European languages), Cyrillic, Greek, Chinese with Japanese, and Korean.
No model is picked or downloaded. How the plugin file is made is in
[Building CenterSearch](building.md). There is one plugin file for Windows, one for
Windows on ARM and one for Linux, with the same models.

For Windows on ARM there is also one that reads on the NPU of the Snapdragon X
and X2. The installer downloads it when its box is ticked, and installs it as
`ocr.csplugin` in place of the usual one. It holds the same and, for the NPU, ONNX
Runtime with Qualcomm's libraries and the models in a second file,
`pp-ocrv5-mobile-npu.csocr`.

What it reads:

- JPEG, PNG, WebP, BMP, GIF (the first picture), TIFF, AVIF and HEIC
  pictures. A file's kind is told by its contents, not its ending. A
  photo taken with the camera on its side is turned upright first.
- Camera RAW files: the finished JPEG the camera puts inside the file is
  read; the sensor's data is not developed.
- PDF documents, page by page, at most 2000 pages: a page that holds text gives
  that text as it is; a page with fewer than 16 characters, such as a scan, is
  drawn at 200 dots per inch and read like a picture. The pages' texts are
  joined with a blank row between them. A PDF gives no places of its lines, and
  one that needs a password is not read.

How a picture is read:

1. The text lines are found; a line may lie at an angle. Text that is
   upside down, or runs from the bottom up, is not read.
2. Each line is read by every script you allow, and the best reading is
   taken: the one its model is surest of and that leaves the fewest
   characters out. So a picture with lines in several scripts is read line
   by line, each by its own model.
3. The lines are put in reading order, top to bottom and left to right.

Its settings:

- "Prefer NPU", only in the plugin that reads on the NPU: on unless turned off.
  OCR runs on the NPU, and the GPU and CPU stay free. The NPU's models are loaded
  with the first pictures, which takes up to half a minute. While the NPU cannot
  be used, OCR runs on the GPU or the CPU. With this off, the NPU is never used.
- "Prefer GPU": on unless turned off. While the GPU cannot be used, OCR runs on
  the CPU, about twenty times slower. With this off, the GPU is never used. A
  Vulkan device that computes on the CPU, such as llvmpipe on Linux, is not a
  GPU. The system gives the GPU only to a user who is signed in: when CenterSearch
  starts with the computer, OCR runs on the CPU until you sign in.

  The plugin looks for the preferred one again when you sign in, when it starts
  and every 5 minutes, and goes back to it.
- "Detect alphabets automatically": while on, every alphabet set to
  "Detect" is tried on each line.
- Per alphabet, "Detect", "Always use" or "Never use". One on "Never use"
  is not tried, which makes reading faster. One on "Always use" is tried
  even with the automatic choice off, and wins when two readings are as
  good as each other.

Measured on an AMD Radeon RX 9070 XT, with images of 12 text lines: about
18 to 28 images a second for Latin, 22 for Cyrillic and Greek, 11 for
Chinese and 8 for Korean with every script on "Detect"; a little under
one a second on the CPU. Before the reading, a 24-megapixel photo takes about
0.13 s to decode as AVIF, 0.65 s as HEIC and 0.15 to 0.3 s as RAW. A PDF
page with text takes about a millisecond, a scanned page about 70 ms.

The text read from a file is found by the search box: see "Text in
files" in [Searching](search.md).
