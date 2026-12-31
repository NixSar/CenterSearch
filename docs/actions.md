# Actions

Actions are the entries of the menu that opens when you right-click a
result. CenterSearch has its own menu, the same on Windows and Linux. It
holds the default actions and your own commands.

Actions run with your own rights, never with the service's.

## Selecting results

- Click selects one row.
- Ctrl-click adds a row to the selection or takes it out.
- Shift-click selects from the row clicked last to this one.
- Right-click on a row that is not selected selects it alone, then opens
  the menu. Right-click on a selected row opens the menu for the whole
  selection.
- The arrow keys move a single selection. Enter opens the selected row. Up
  on the first row returns to the search box, where it steps back through
  the [search history](history.md).
- A new search or another sort order drops the selection.

An action takes at most 100,000 rows. Past that the menu says "Select at
most 100,000 items". Rows of a large selection that are not loaded yet are
fetched first ("Gathering 12,000 items…"); the action runs once all are
in, and is dropped if the search changes meanwhile.

Rows of search plugins keep their own menu (Open, Copy). A selection never
mixes plugin rows with file rows.

## Dragging files out

Drag a result into a folder, an email, a browser or any other program that
takes files. A drag of a selected row takes the whole selection, up to
100,000 rows; a row that is not selected goes alone, or with the selection
when Ctrl is held.

A drop does what a drag from the file manager does:

- Windows: a drop in a folder on the same drive moves the files, on another
  drive it copies them. Ctrl always copies, Shift always moves.
- Linux: the program dropped on asks or decides. KDE's file manager asks,
  copies with Ctrl and moves with Shift.
- Esc cancels.

Files that are gone, on a drive that is not connected, or with a path that is
too long are left out. The program dropped on does the moving; CenterSearch
deletes nothing. Results of paired computers are only copied, never moved
([machines.md](machines.md)). On Linux it needs a Wayland desktop.

## The menu

    Open
    Open folder
    Open with          >
    -----------------
    Copy
    Cut
    Share paths        >
    -----------------
    Delete
    -----------------
    (your own commands)
    -----------------
    Properties

### Open, Open folder, Open with

- Open: a file opens in its usual program, a folder in the file manager, as
  Enter and double-click do. A double-click on the path opens the folder the
  item is in.
- Open folder: opens the folder each item is in, once per folder.
- With more than 50 items, Open asks first ("Open 500 items?"), and with more
  than 50 folders Open folder does ("Open 500 folders?"). They open one after
  another.
- Open with: the programs installed for the file type. With several files
  selected, only programs that open all of them. On Linux a program that
  needs a terminal gets one. "Other program…" opens
  the system's program choice; it takes one file.

### Copy and Cut

Copy, or Ctrl+C, and Cut put the files on the clipboard. Pasting in Explorer or
in a Linux file manager then copies or moves them.

### Share paths

- Copy paths: the full paths to the clipboard, one per line.
- Copy names: the names only, one per line.
- Copy for command line: the paths in quotes, separated by spaces.
- Save as TXT file…: the full paths, one per line.
- Save as CSV file…: name, path, size in bytes and date modified, in UTF-8 with a byte order mark, so Excel reads letters such
  as é.

Saving opens the usual save window in the folder used last. The file name
is made from the search text ("results" when the box is empty).

Names and paths are written exactly as they are. A CSV field that starts
with `=`, `+`, `-` or `@` is not changed.

### Delete

Delete asks first ("Move 3 items to the bin?") and then moves the items to
the bin: the Recycle Bin on Windows, the trash on Linux.

Items on a drive with no bin are deleted permanently. The question says so
and says how many ("2 of these items are on a drive with no bin and will
be deleted permanently."). Drives with no bin:

- Windows: network folders and network drives, and removable drives.
- Linux: network mounts (cifs, smb3, nfs, nfs4).

Escape or "Cancel" leaves everything as it is.

### Properties

Opens the system's Properties window for the selected items. On Windows,
items of one folder share one window; items of several folders open one
window per folder, for at most 10 folders at a time. On Linux the file
manager shows it; the entry is grey when no file manager offers it.

## Offline and cut rows

With "Show files on disconnected drives" on in Settings > Search, a
selection can hold rows of a drive that is not connected.

- Share paths uses every selected row.
- Every other action uses only the rows on connected drives whose path is not
  cut short. Its menu entries say how many ("3 of 5 selected items"). With none
  left, those entries are grey.

## Your own commands

A command of your own runs up to five programs or scripts on the selected
files. Define them in Settings > Right-click menu. There can
be at most 10. They show in the menu between Delete and Properties.

Be careful: these commands hand your files directly to programs and scripts.
CenterSearch has no control over what they do with them, and cannot undo it.

Each command has:

- Name: the text in the menu ("Convert to MP3").
- One to five programs, numbered. Each has:
  - Program: the full path of a program or script, pasted, typed or chosen
    with "Browse…". A short name (`ffmpeg`) is looked up when you leave the
    box and replaced by its full path; one that is not found gets a warning.
  - Runs: "Once for each file" starts it for every selected file, one after
    another; "Once with all files" starts it once and gives it all of them.
  - Enclosed: what goes around each file: `"File"`, `'File'`, `(File)`,
    `[File]`, `{File}` or, under "Custom", your own.
  - Separator, with "Once with all files": a space, a comma, a semicolon or,
    under "Custom", your own.
  - Command: the line the program is started with. A new one holds
    `[full path]`, the selected file. Type before and after it whatever the
    program needs: `-i [full path] -p`.
  - Put in: these buttons put something at the cursor, as often as you like.
  - Result: the exact line that runs, with made-up file names.
- Show console window: off by default, for all programs of the command.

What can be put in:

| Once for each file | Once with all files | What it is |
| --- | --- | --- |
| `[full path]` | `[full paths]` | `C:\Folder\File 1.ext` |
| `[file name]` | `[file names]` | `File 1.ext` |
| `[file name without extension]` | `[file names without extension]` | `File 1` |
| `[folder]` | `[folders]` | `C:\Folder`; with all files, one for every file |
| | `[list file]` | a UTF-8 text file in your temp folder with one path per line, removed at the end; for any number of files |

"A folder…" and "Another file…" put in one of your own.

Two files, with "Once with all files" and `[file names]`:

| Enclosed | Separator | The program gets |
| --- | --- | --- |
| `"File"` | Space | `"File 1.ext" "File 2.ext"` |
| `"File"` | Comma | `"File 1.ext","File 2.ext"` |
| `(File)` | Semicolon | `"(File 1.ext);(File 2.ext)"` |
| `"File"` | Custom: ` -i ` | `"File 1.ext" -i "File 2.ext"` |

The outer quotation marks keep names with spaces in one piece and are not
part of what the program reads.

"Add program" adds the next one. A program starts when the one before it is
done with all files; one that opens a window is done when you close it. If a
program does not start or ends with an error, the ones after it do not run,
and a message names its number and the file. With more than 50 files, a
command that runs a program once per file asks first ("Run Convert to MP3 for
500 files?").

"Add command…" opens an empty one and "Edit…" an existing one; "Save" keeps
it. "Remove" takes one out.

Examples:

| Program | Runs | Command |
| --- | --- | --- |
| `C:\Tools\ffmpeg.exe` | Once for each file | `-i [full path] [folder]\[file name without extension].mp3` |
| `C:\Program Files\7-Zip\7zFM.exe` | Once with all files | `[full paths]` |
| `C:\Tools\mytool.exe` | Once with all files | `--files-from [list file]` |

Rules:

- What is for one file and what is for all files cannot stand in the same
  line. Another program of the command can use the other.
- "Enclosed" is for the selected files, not for `[list file]` or a folder or
  file of your own.
- On Windows `"` and `%` cannot be your own characters around or between the
  files.
- Scripts on Windows: `.bat` and `.cmd` run as they are. For any other you
  enter the program that runs it, and the script in the command: for a
  `.ps1` the program `powershell` (or `pwsh`, PowerShell 7) with
  `-ExecutionPolicy Bypass -File C:\Tools\script.ps1 [full path]`. Without
  `-ExecutionPolicy Bypass` Windows may refuse to run it.
- Scripts on Linux: one that is not marked as executable runs with the
  program its first line names, a `.sh` without one with `/bin/sh`.
- Quotes: what you put in needs none. The app quotes it, together with the
  text touching it: `D:\Out\[file name]` is one piece, whatever the name
  is. Text of your own that has a space stands in quotes:
  `-title "My Song"`. On Windows only `"` is a quotation mark, and a `'`
  gets a warning; on Linux both are. A quote that is not closed cannot be
  saved.
- A program runs through the system shell: `cmd` on Windows, `sh` on Linux.
  Text of your own is read by its rules.
- A program starts in the folder of its file, or of the first selected file
  when it runs once. `cmd`
  starts in no network folder, so on Windows such a folder has a free
  drive letter while the command runs.
- Windows: a command line longer than 8,191 characters, the most `cmd`
  takes, does not run; the message says to use `[list file]` instead. A path that
  holds `%` is not passed through `cmd`: the command does not run and says
  which path.
- Windows: `copy` and other `cmd` commands that take one source need a
  loop: the program `cmd` with the command
  `/c for %f in ([full paths]) do copy %f D:\Target`.
- Linux: "Show console window" runs the command in the first of Konsole,
  GNOME Terminal and xterm that is installed. With none, the tick box is
  grey and a warning says why.

Your commands are kept in `actions.toml` in the user settings folder
(Windows: `%APPDATA%\CenterSearch`; Linux: `~/.config/centersearch`). A
file that cannot be read is kept as `actions.toml.bad`, the list starts
empty and Settings > Right-click menu says so.
