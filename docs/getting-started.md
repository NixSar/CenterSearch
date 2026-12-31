# Getting started

## Installing on Windows

1. Download the installer from the
   [latest release](https://github.com/NixSar/CenterSearch/releases/latest):
   `windows-x64.exe`, or `windows-arm64.exe` for a computer with an ARM
   CPU.
2. Open it. Windows may say that it protected your PC, because the installer
   has no paid signature: click "More info", then "Run anyway".
3. Choose how to install it: [the two choices](#the-two-choices).
4. On a computer with a Snapdragon X or X2, a box offers to read the text in
   images on the NPU instead of the GPU, which stays free for your
   other work. Ticked, the installer downloads the plugin for it, 140 MB, from
   GitHub. To change this later, run the installer again. While the
   NPU cannot be used, OCR runs on the GPU or the CPU.

CenterSearch is then in the Start menu and starts when you sign in
(Settings > General turns that off).

## Installing on Linux

You need an x64 system with systemd and a Wayland desktop, such as KDE Plasma
or GNOME.

1. Download `linux-x64.tar.gz` from the [latest
   release](https://github.com/NixSar/CenterSearch/releases/latest) and unpack
   it.
2. Open `centersearch-setup` in the unpacked folder with a double click, or
   start it in a terminal, where it asks there.
3. Choose how to install it: [the two choices](#the-two-choices).

CenterSearch is then in the applications menu and starts when you sign in
(Settings > General turns that off).

The installer does not run as root: CenterSearch is installed for your own
account. Network folders with a password need FUSE (the package `fuse3`), the
update check needs curl; the installer says when one is missing.

In a terminal the installer also takes its answers as options:

    ./centersearch-setup --user-rights
    ./centersearch-setup --administrator-rights

`--delete-index` agrees to the question described under "Changing the choice".

## The two choices

The installer asks: "How do you want to install CenterSearch?"

- "Install with administrator rights": finds all files on all drives by name,
  including other users' files. It starts with the computer, so paired computers
  can search it even when nobody is signed in. An administrator must confirm the
  installation.
- "Install with user rights": finds only the files your account can open. It
  runs only while you are signed in, so paired computers can search it only then.
  No administrator is needed.

With both choices CenterSearch itself runs with the rights of your account, and
what is in a file is read only when your account may open it. For
administrator rights the installer adds a small service, CenterSearch Access,
which tells CenterSearch the names, sizes, dates and attributes of files and what
changes, and nothing of what is in them.

Everyone who installs CenterSearch on a computer has their own: program, index,
stored text, settings, log and paired computers. Each can choose differently.

### Changing the choice

Settings > About shows which choice is installed. To change it, run the installer
again. It asks first: "This deletes your current index and its settings.
Everything will be indexed again. Continue?" Your saved searches, search history
and commands stay. The same is asked when an older CenterSearch, which was
installed for the whole computer, is replaced.

## Updating

Settings > About checks for a new version when you click "Check now", and at
each start if you turn that on; nothing about you or your files is sent.
"Download and open installer" then downloads the installer from GitHub, checks
it and opens it; nothing is installed until you start it there. You can also
download it yourself. Install the new version over the old one, with the same
choice.
The index, the text read from your
files, and your settings are kept. What a new version stores in another way is
changed by itself after the first start; an older version cannot open it then.

## Removing

Removing takes away your CenterSearch only, not that of other users. You are
asked whether to delete the index, the text read from your files, the log and
all settings too, with the saved searches, search history and commands.

- Windows: Settings > Apps > Installed apps > CenterSearch > Uninstall.
- Linux: right-click CenterSearch in the applications menu and choose "Remove
  CenterSearch…", or start the installer again and choose it there. In a
  terminal: `~/.local/opt/centersearch/centersearch-setup --remove`.

Installed with administrator rights, an administrator must confirm it.
CenterSearch Access is removed with the last user who needs it.

Your own files and your key file are never touched.

## The log

CenterSearch writes down what happens to your drives and folders, and which
files a plugin could not read and why:

- Windows: `C:\Users\<account>\AppData\Local\CenterSearch\logs\service.log`
- Linux: `~/.local/state/centersearch/service.log`

It holds the full paths of files and folders, but no text from files, no
searches and no passwords. Only your account and administrators can read it. The
log takes up to five files of 1 MB; the oldest goes.

## The first start

The search window asks: "Index all hard drives and SSDs now?"

- Yes: every fixed drive (internal disk) connected now is indexed.
- No: nothing is indexed.

You can change this at any time in Settings > Indexing.

CenterSearch indexes nothing that you did not choose.

## Searching

Type in the search box. Results show Name, Type, Path, Size, Date modified and
Date created, each date in the local time that applied on that date (summer or winter
time). Double-click a result to open it. What can be typed:
[search.md](search.md).

The x at the right end of the search box clears it.

The icons beside the search box are, from the left: a star that saves the
search, once something is typed, "?" for help, History, Saved searches,
Preview and Settings; pointing at one shows its name. A click in the empty box lists the searches
made before: [history.md](history.md).

A path longer than the search window is given (32 KB) is shown cut short,
ending in "...", and cannot be opened from the search window.

The search window never waits for indexing. While a scan runs, the line
under the search box says what is being indexed and how many entries it
has found so far.

## Help

- The "?" beside the search box opens a quick reference below
  it: short examples of what can be typed. It stays open while you type;
  "?" again or Esc closes it.
- F1, "All help" in the quick reference, or "Help" in Settings opens the
  full help in the window. Its topics are listed on the left; "Find in
  help" keeps those that hold the words you type. Esc goes back.
- A click on an example puts it in the search box and runs it.

The help is part of the program and needs no internet connection.

## Preview

The Preview icon beside the search box, or Ctrl+P, shows the selected file to
the right of the results: its name, size, dates and folder and, for images,
PDFs, videos, music, documents and text files, what is in it. Drag the pane's
left edge to change its width. The pane, its width and the shortcut are
remembered.

- All image formats the OCR plugin reads are shown: JPEG, PNG, WebP, BMP,
  GIF, TIFF, AVIF, HEIC and RAW. So are Photoshop files (.psd): the finished
  picture in the file, or the small one when it was saved without. The colours
  of a CMYK file can look a little different. Text in a Photoshop file is not
  read.
- A video shows the picture from 10% into it, its length, width and height.
  Click the picture to play it with sound; another click pauses it. The bar
  below goes to any place in it, and the volume is remembered. Selecting
  another file, hiding the window, closing the pane or opening Settings or
  Help stops it. All types that `video:` finds are played. When one cannot
  be, the pane says whether it is damaged or in a format that is not
  supported. On Linux the sound needs PulseAudio or PipeWire. When the
  sound device is disconnected, it stops and says so; "Play" goes on.
- Music shows its cover, title, artist, album, year, length and format, as
  far as the file says; a note stands in for a missing cover. A click on the
  cover or the note plays it, with the bar, the volume and the stops of a
  video. All types that `audio:` finds are played but `mid` and `midi`, which
  hold notes and no sound. A video file that holds only sound is shown as
  music.
- CenterSearch uses the FFmpeg libraries for videos and music, under the GNU
  Lesser General Public License; their licence texts are in the folder
  `preview\ffmpeg-licenses` beside the program.
- Word, Excel, PowerPoint, OpenDocument, RTF and EPUB files are shown as the
  text the Documents plugin read from them. While stored text is locked, the
  pane says so.
- Any other file whose contents are text is shown as text, whatever its
  ending: notes, logs, CSV, code, settings files. You can select text and
  copy it with Ctrl+C. Of the remaining files the pane shows name, size,
  dates and folder.
- Markdown files (.md, .markdown) are shown formatted; "Source" shows the
  plain text, and the choice is remembered. One over 5 MB is always shown as
  source. A link is shown in full first and opens only when you click
  "Open". Images are replaced by their description: nothing is loaded from
  the internet.
- An image found by its text has the matching lines outlined. A PDF found by
  its text opens at the first page that holds it, with the words marked;
  "Previous match" and "Next match" go to the other pages. A scanned page is
  read again by the OCR plugin while it is shown, so its marks come a little
  later. A text file or document found by its text opens at the first match,
  with every match marked.
- Text files of any size are loaded, and pictures of up to 20,000 pixels a side
  (Photoshop files 30,000). Selecting another file ends the loading at once.
  When a file cannot be shown, the pane says why.
- Files of paired computers: click one in their table. See
  [machines.md](machines.md).

CenterSearch does not save previews to disk. On this computer the pane
opens only what your account may open.

## Actions

Right-click a result for its menu: Open, Open folder, Open with, Copy,
Cut, Share paths, Delete and Properties. Ctrl-click and Shift-click select
several results first. Your own commands are added in Settings > Right-click menu.

Results can be dragged into a folder or another program, as from the file
manager: [actions.md](actions.md#dragging-files-out).
The full description: [actions.md](actions.md).

## Settings

Click the gear next to the search box. Settings takes the place of the
search box and the results; "Back to search" returns to the search as you
left it.

The pages are listed on the left; one is open at a time. "Find a setting",
above the list, searches all of them: every setting that holds the text
gets a frame, and the page of the first one opens. Enter goes to the next
one, and after the last back to the first. A page's name finds the whole
page. Escape, or an empty box, clears the frames.

What a setting does stands below it in brackets. A description that starts with
"WARNING!" is about files or data that can be lost.

A status stands on a background of its own: green when all is
fine or working, orange for a warning, red for an error. The message below it says
what is wrong and what to do.

### General

- Appearance: Theme and Accent color.
- "Start CenterSearch with the system" opens it when you sign in. Turned off,
  the index is still kept up to date.
- "Start in the tray", off unless you turn it on: at sign-in only the tray icon
  appears. Click it to open the window. Opened from the menu, CenterSearch
  always shows its window.
- "Remember window size and position".
- "Keyboard shortcut" shows or hides CenterSearch from any program,
  Ctrl+Alt+S unless changed. "Change…", then press the new one: a key
  together with Ctrl or Alt, with Shift if wanted. Esc cancels. "Clear"
  leaves no shortcut. If another program uses the shortcut you press, the
  page says so and the one in use stays; choose another. A key goes by the
  letter it has on the keyboard in use. When a shortcut with Ctrl+Alt also
  types a character with AltGr, the page names the character. If another
  program already has your shortcut when CenterSearch starts, there is
  none until you choose another. On Linux the desktop sets this shortcut,
  in its own keyboard settings.
- "Preview shortcut" turns the preview pane on and off inside CenterSearch,
  Ctrl+P unless changed.
- "History shortcut" opens and closes the history pane inside CenterSearch,
  Ctrl+H unless changed.

### Indexing

"Indexed locations" lists each drive and folder being indexed, its status
(with the number of folders that could not be read, if any) and its number
of files and folders. "Remove" stops indexing it and drops everything
indexed from it.

- "Add drive…": choose the drive, or any folder on it; the whole drive is
  indexed.
- "Add folder…": choose a folder; it and everything below it are indexed.
  A drive takes the place of the folders on it that are already in the
  list, and a folder that of listed folders inside it. They are searched
  until the new one is read, which its status says; then it replaces them in
  one step.
- "Add network folder…": type the path of a folder on a Windows share
  (`\\server\share\folder`). It is opened first, and added only if that
  works; otherwise the reason is shown.
  - If the share wants a username and password, you are asked for them. On
    Windows the system's own window asks; tick its "Remember" box to stay
    signed in after a restart. On Linux CenterSearch asks and connects the
    folder itself, without administrator rights; with "Remember" the password
    is kept encrypted by your account's key store.
  - "Sign-in needed" in the status means the password is missing or was
    changed: click "Sign in…". What is indexed stays.
  - On Linux the path of a folder on a network drive that is already mounted
    works too. Network folders are scanned again on a schedule there, every
    15 minutes unless set otherwise in the row.

"Storage" shows what is kept on disk:

- "Index": the names, sizes, dates and attributes of your files, in one
  file, with the number of files and folders in it.
- "Text indexed by plugins": what plugins read from your files, such as OCR
  text, encrypted in a file of its own. All plugins that read files share
  it. After its text is deleted the file keeps its size for new text.
- "Total": both together.

"Automatic":

- "Index all hard drives and SSDs": index every fixed drive connected now.
  Turning it off removes the drives it added.
- "Also index hard drives and SSDs I connect later".

"Default ignore list": every drive that is indexed as a whole has its own, with a tick
below the drive, on by default. It leaves out temporary files, caches and the
system's own files. Untick it to index them too: that drive is read again, and
what was indexed is searched meanwhile. On Linux a drive that has none of the
listed folders shows no tick.

"Excluded folders" and "Exclude from plugins" stand at every location. An
excluded folder is not indexed, with everything in it. A plugin excluded from a
location does not read its files.

Folders you add, also network folders, have no default ignore list: everything in them
is indexed, except their excluded folders. To index only one of the listed folders, add it with "Add folder…";
it stays a location of its own beside its drive. When you add a drive that holds
other folders you added before, it takes their place, and its list holds in them
too.

The list for Windows, each folder with everything in it. `C:` stands for the
drive Windows is on, `<account>` for every account's folder, `<profile>` for
every profile, and `*` for any ending of a name.

At the top of every drive:

- `$Recycle.Bin`
- `System Volume Information`
- `pagefile.sys`
- `hiberfil.sys`
- `swapfile.sys`

In any folder of every drive:

- `node_modules` and `__pycache__`, files that programming tools make again by
  themselves
- what is inside `.git`; the folder itself is listed

Temporary files:

- `C:\Windows\Temp`
- `C:\Users\<account>\AppData\Local\Temp`

Windows' own files:

- `C:\Windows\WinSxS`
- `C:\Windows\SoftwareDistribution`
- `C:\Windows\Installer`
- `C:\Windows\Prefetch`
- `C:\Program Files\WindowsApps`
- `C:\ProgramData\Package Cache`
- `C:\$WinREAgent`
- `C:\Recovery`
- `C:\Windows.old`

Crash reports:

- `C:\Windows\Minidump`
- `C:\Windows\LiveKernelReports`
- `C:\Windows\MEMORY.DMP`
- `C:\ProgramData\Microsoft\Windows\WER`
- `C:\Users\<account>\AppData\Local\Microsoft\Windows\WER`
- `C:\Users\<account>\AppData\Local\CrashDumps`

Thumbnails:

- `C:\Users\<account>\AppData\Local\Microsoft\Windows\Explorer\thumbcache_*`
- `C:\Users\<account>\AppData\Local\Microsoft\Windows\Explorer\iconcache_*`

Caches of graphics drivers:

- `C:\Users\<account>\AppData\Local\D3DSCache`
- `C:\ProgramData\NVIDIA Corporation\NV_Cache`
- `C:\Users\<account>\AppData\Local\NVIDIA\DXCache`
- `C:\Users\<account>\AppData\Local\NVIDIA\GLCache`
- `C:\Users\<account>\AppData\LocalLow\NVIDIA\PerDriverVersion\DXCache`
- `C:\Users\<account>\AppData\LocalLow\NVIDIA\PerDriverVersion\GLCache`
- `C:\Users\<account>\AppData\Local\AMD\DxCache`
- `C:\Users\<account>\AppData\Local\AMD\DxcCache`
- `C:\Users\<account>\AppData\Local\AMD\Dx9Cache`
- `C:\Users\<account>\AppData\Local\AMD\GLCache`
- `C:\Users\<account>\AppData\Local\AMD\OglCache`
- `C:\Users\<account>\AppData\Local\AMD\VkCache`
- `C:\Users\<account>\AppData\LocalLow\AMD\DxCache`
- `C:\Users\<account>\AppData\LocalLow\AMD\DxcCache`
- `C:\Users\<account>\AppData\Local\Intel\ShaderCache`
- `C:\Users\<account>\AppData\LocalLow\Intel\ShaderCache`

Caches of Windows' internet functions and of Firefox:

- `C:\Users\<account>\AppData\Local\Microsoft\Windows\INetCache`
- `C:\Users\<account>\AppData\Local\Mozilla\Firefox\Profiles\<profile>\cache2`
- `C:\Users\<account>\AppData\Local\Mozilla\Firefox\Profiles\<profile>\startupCache`

Caches of Chrome, Edge, Brave, Vivaldi, Chromium and Opera, which keep their
files in these folders:

- `C:\Users\<account>\AppData\Local\Google\Chrome\User Data`
- `C:\Users\<account>\AppData\Local\Microsoft\Edge\User Data`
- `C:\Users\<account>\AppData\Local\BraveSoftware\Brave-Browser\User Data`
- `C:\Users\<account>\AppData\Local\Vivaldi\User Data`
- `C:\Users\<account>\AppData\Local\Chromium\User Data`
- `C:\Users\<account>\AppData\Local\Opera Software`

Left out in each of them are `ShaderCache`, `GrShaderCache` and
`GraphiteDawnCache`, and in every profile `Cache`, `Code Cache`, `GPUCache`,
`DawnCache`, `DawnGraphiteCache`, `DawnWebGPUCache`,
`Service Worker\CacheStorage` and `Service Worker\ScriptCache`.

The list for Linux:

- Temporary files: `/tmp`, `/var/tmp`
- Caches: `/var/cache`, `/home/<account>/.cache`, `/root/.cache`
- The bin: `/home/<account>/.local/share/Trash`, `/root/.local/share/Trash`

Drives are known by serial number and size, not by drive letter, so a
drive that comes back under another letter is still the same location.

### Search

- "Show files on disconnected drives": off by default. A drive that is
  unplugged, or a network folder that cannot be reached, keeps its entries
  in the index, but they are left out of search results unless this is on.
  Changing it runs the search again.
- "Search history": [history.md](history.md).
- "Saved searches": [saved-searches.md](saved-searches.md).

### Plugins

Encryption first, then the installed plugins with their settings, then
the stored text: [plugins.md](plugins.md).

### Network

"Share search with paired computers" is off by default. Turned on, this
computer is announced on the local network, answers the searches of
computers paired with it, and adds their rows to its own results:
[machines.md](machines.md).

### Right-click menu

Your own commands for the right-click menu: [actions.md](actions.md).

### About

The version, updates, which of [the two choices](#the-two-choices) is installed,
the license, links, and where your data is kept.

## Stopping

"Quit" in the tray icon's menu ends the search window. The service keeps
running and keeps the index up to date. Closing the search window only hides
it: the tray icon and the keyboard shortcut show it again.
