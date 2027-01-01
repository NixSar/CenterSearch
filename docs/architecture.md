# How CenterSearch is put together

CenterSearch is several programs, not one. Every user of a computer has their
own, with an index and settings of their own. Beside those below there is
`centersearch-preview`, which reads a file to show it; see "Previews".

    [ Tray app ]    runs as you: tray icon, hotkey, search window, settings
         |
         |  local channel, inside this computer only
         |
    [ Service ]     runs as you in the background: holds the index, follows
         |    |     file changes, answers searches
         |    |
         |    |  local channel, only when installed with administrator rights
         |    |
         |  [ Access service ]   one for the computer, with the right to list
         |                       every folder: gives names and changes, never
         |                       what is in a file
         |
         |  private channel per worker
         |
    [ Workers ]     separate programs that read files: documents, and
                    images by OCR on the GPU or CPU

Why the split:

- Listing every file of a drive, and reading the NTFS file table directly, which
  is what makes indexing fast, needs administrator rights. Only the access
  service holds them, and only when the user chose administrator rights. The
  service, the window you type into and the plugins never do.
- The service runs without a window. With administrator rights it runs also when
  nobody is signed in, so other CenterSearch machines you paired can still
  search it.
- AI models and GPU drivers can crash. A crash stays inside its worker; the
  service restarts it and search keeps working.

## Modules, plugins and actions

- A module is part of CenterSearch itself, for example the NTFS indexer or
  network share support.
- A plugin is a separate program the service starts: a worker that reads
  files, or an extra search source. Each plugin states whether it uses the local network, the
  internet, or neither, and CenterSearch shows you this.
- An action is an entry of a result's right-click menu: a default action
  such as Open or Delete, or a command of your own, a shell command
  that gets the selected paths. Actions run with your normal rights.

## The message layer

All parts talk in messages defined in `crates/core-protocol`, the preview
program in those of `crates/preview`.

- Channels: Windows named pipes and Linux Unix sockets for the tray app; a
  private pipe for each worker, created by the service when it starts the
  worker. No network port is opened for any of it. The only network ports are
  those of paired machines, described below, and only when turned on.
- Format: each message is a 4-byte length followed by the message, packed
  with postcard. Each kind of message has its own size cap, set near its
  largest real size: 64 KB for a search, 12 MB for the text of one file,
  never more than 16 MB. A larger message is refused before it is read, and
  the connection closed.
- Every message is checked on arrival: lengths, counts, ranges, numbers.
- Every connection opens with a handshake. A tray app from a different release
  of CenterSearch is refused and tells you to reinstall; a plugin is refused
  when its plugin protocol version differs.
- The service answers its own account only. It also checks that it is the tray
  app, but that check is not a barrier: other programs of the same account can
  pass it. The account is the boundary.
- Workers get each file already open, never its path, and only the rows
  visible in the search window are sent.

## The file name index

The service keeps every file and folder name in memory, in
`crates/index-store`. Each drive or share is its own section, so one can be
dropped or rebuilt without touching the others.

- Search: each keystroke scans every name, split across all processor cores.
  Upper and lower case match each other, letter by letter, using Unicode
  lower-case letters; `case:` turns that off. A few special cases do not
  match, for example German sharp s against "ss", and Greek final sigma
  against the other sigma. A letter and its accent count as one character
  however the name stores them (Unicode NFC, `fold.rs`); names are shown as
  they are on the disk. Names in plain English letters are lower-cased while
  searching; a lower-case copy is stored only for names with other letters,
  as those take longer to convert.
- Sorting: four lists are kept sorted at all times, by name, path, size and
  date modified, so the first screen of results comes straight off a list.
  Date created, extension and attributes have no list of their own. Files
  that tie in these columns are ordered by name. For the first screen the
  matches are compared directly. For rows further down, each match gets two
  numbers: its date, extension or attributes as a number, then its place in
  the name list. Sorting numbers is fast, as no names are compared.
- Lookup by key: the indexers name each entry by a number (on NTFS, its file
  record number). These numbers are kept in one sorted list; numbers that
  arrive out of order wait in a small table and are merged in batches.
- Changes: the indexers send changes in batches. Each batch is written to
  the entries first, which holds searches for that moment; very large
  batches can pause searches briefly. New entries are then placed into the
  sorted lists while searches go on, and switched in at once. When a
  folder is renamed or moved, only it and what is inside it are placed again
  in the path order; everything else keeps its place. While a batch is being
  placed, changed entries can show in their old places; search results say
  so, and the service searches again until the order is settled, for at most
  5 seconds.
- Ending a search: while one runs, the service goes on reading the window's
  requests. A newer search, a cancel or a closed window ends it, and so do
  30 seconds, with an error.
- Several drives: each keeps its own sorted lists. For a search over
  several, each drive hands over its matches in order, up to the last row
  asked for; rows far down the combined list are then skipped in large
  steps.
- A file with two names (a hard link) is listed once per name.
- A file reported before its folder is shown under the drive's top until the
  folder arrives. The same happens to what is left inside a removed folder,
  until a folder with the same key comes back.
- A folder reported inside itself is shown at the drive's top instead.
  Whenever folders move, entries waiting for a folder that exists are tried
  again, so it returns to its place once that is possible.
- Saving: the index is written to a temporary file, flushed to disk, then
  renamed over the old one. The contents are compressed with LZ4, which
  makes the file smaller. The file carries a format number, a checksum and
  its own length; a file that fails any of them is refused. The index also
  offers a check, meant to run right after loading while searches already
  work, that compares every stored order again and sorts again any list
  found out of order.
- What is left out (`ignore.rs`): the list of temporary files, caches and the
  system's own files, as places from the top of a drive, with `*` for any
  folder. Every drive reader asks it on the way down, for each folder that
  leads on into a listed place, and again for each change; a folder that
  changes its place on the list is read again with all it holds.
- Folders nested deeper than 16,384 levels: the index follows chains that
  deep at most, deeper than any path Windows programs can open (at most
  32,767 characters, at least two per level; Microsoft Learn, "Maximum Path
  Length Limitation", and Raymond Chen, The Old New Thing, 2025-06-11). A deeper chain may still come about by moving one
  deep folder under another, since a move checks only the path given, not
  what lies below it. It is shown cut short. When the index
  is next loaded, its deepest entries move to the drive's top, and return to
  their folder once a move above them makes room.

## The service

`centersearch-service` (`crates/service`) holds the index and answers the
tray app.

- Folders, readable by the account and administrators only: on Windows
  `CenterSearch` in the account's `AppData\Local`, with the logs in `logs`
  there; on Linux `~/.local/share/centersearch`, the settings in
  `~/.config/centersearch` and the logs in `~/.local/state/centersearch`.
  Settings are in `service.toml`, the index in `index.csx`; there are 5 log
  files of 1 MB.
- Sources: nothing is indexed until chosen. A source is a whole drive or
  one folder and everything below it, chosen in Settings > Indexing ("Add
  drive…", "Add folder…"), or a fixed drive added by the switches "Index
  all hard drives and SSDs" and "Also index hard drives and SSDs I connect
  later". Each source is
  its own section of the index, with one drive reader while its drive is
  present. Drives are known by serial number and size, not by drive
  letter, so a drive that comes back under another letter is still the
  same source. At start, sections of a saved index that belong to no
  source are dropped.
- A drive takes the place of the folder sources on it, and a folder (a
  network folder too, of the same user) that of the ones inside it. The new
  source is read into a hidden section of the index, which searches, counts
  and the saved file leave out; `settings` lists in `replaces` what it is to
  replace. Once it is ready, settings and index switch to it in one step. A
  folder its reader does not go into (behind a link, or where another drive
  is mounted) stays a source beside it. A
  drive added by a switch keeps the replaced folders in `restore` and they
  become sources again when the switch is turned off.
- Temporary and system files are left out of a whole drive while its ignore
  list is on; `index_all` at the source turns it off, and a change reads that
  drive again. Folders and network folders have no ignore list. A folder on
  the list that the user adds is a source of its own beside its drive,
  whichever was added first, and the drive leaves out the sources inside it,
  so no file is there twice.
- Excluded folders are kept at each source as paths below its top folder
  (`excluded`). Setting them drops their entries and stored text at once, also
  while the drive is away, and reads that source again. A source inside one is
  removed; a source that replaces others takes over theirs.
- Drive readers: a whole NTFS drive is read from its file table
  (`crates/fs-ntfs`), which lists 1,000,000 files in about 4.5 seconds.
  On Windows its changes then come from the drive's change journal, and
  after a restart the journal is read on from the saved place, so the index
  is up to date at once; a drive without a journal gets one. The drive is
  then read once in full in the background, after each start and each
  connecting, as Linux changes a drive without writing its journal. On
  Linux the file table gives the first read and the reader for any file
  system follows the changes. On Windows a folder on an NTFS drive is
  scanned first. All indexed folders on that drive are judged together: with
  10,000 entries or more in total, and at least one in twenty of the drive's
  file records, each is read from the file table into a hidden section,
  which takes over in one step, and followed through the journal, where
  changes elsewhere on the drive are passed over. Folders of a drive that
  start at about the same time share one read of the file table. The total
  is looked at after every start and full scan and when a folder comes or
  goes; the folders go back at half of either limit. Folders reached through
  a link are not counted and stay with the scan. A bad spot in the file table is passed over. Other folders, other
  file systems, and an NTFS drive whose file table cannot be read get the
  reader for any file system (`crates/fs-generic`), which opens every
  folder; the log says why for the last.
- Drives on Linux are known by their file system's identifier and size; of
  btrfs, each subvolume mounted on its own is a drive. A folder reached
  through a second mount of a drive is indexed where it was chosen.
- A source's scan and change watching never follow links or junctions, so
  another drive mounted in a folder on Windows is left out. On Linux they
  go into no folder where something is mounted (from
  `/proc/self/mountinfo`, read at each full scan and when watching
  starts): other drives, bind mounts, `/proc` and `/sys` are left out,
  while a btrfs subvolume that is not mounted separately is indexed. The
  folder something is mounted on is listed without being looked at, so a
  server that is gone holds nothing up. A
  mount made below a source later is noticed at the next full scan. If the
  list cannot be read, they stay on the source's own file system instead.
  Folders that cannot be read, those more than 512 folders deep, and new
  ones the change watching cannot read are counted and shown with the
  source in Settings.
- Network folders (`crates/fs-network`), added in Settings > Indexing with
  "Add network folder" by their path: a share path
  (`\\server\share\folder`; on Windows a mapped drive's folder is turned into
  its share's path), on Linux also a folder on a network drive the system
  mounted (CIFS, SMB or NFS). The service opens the folder first, on a
  thread of its own for at most 15 seconds, and adds it only if that worked
  (`fs-network/src/open.rs`, `service/src/network.rs`). Two network folders
  may not lie inside each other.
  - Sign-in on Windows: the window opens the system's own dialog
    (`share_sign_in.rs`); Windows keeps the password and CenterSearch never
    sees it.
  - Sign-in on Linux: the window asks, and the service connects to the share
    itself, without root (`fs-network/src/smb`): SMB 3.0 to 3.1.1, signed or
    encrypted. All connected shares are shown to the programs of the account,
    and to no other account, as folders below
    `/run/user/<number>/centersearch/net` through FUSE, mounted with the
    system's `fusermount3`. A server that does not answer holds up only its own
    share. Remembered, the password is sealed like the key of the stored text;
    without a key store it is held in memory only. The connections end when
    their source is removed and when the service stops.
  - A refused sign-in is not tried again by the Linux service itself, as
    accounts lock after several wrong ones; the source waits for "Sign in…".
  - Windows: the service reads a network folder as its account. One started with
    the computer has no sign-in of Windows of its own; the search window lends
    it that of its account when it connects. Changes come from the share's
    change reports.
  - Linux: Linux reports no changes made by other computers on network
    mounts, so a network folder is scanned again on a schedule, every 15
    minutes unless set otherwise (5 minutes to 24 hours) in Settings >
    Indexing. Each scan replaces the list at once when done; the old list
    stays searchable meanwhile.
  - A network folder that cannot be reached (network gone, server off, mount
    gone), or does not answer twice in a row, stays in the index, marked
    offline, and is tried again every minute; once reached it is scanned again.
    A check without an answer counts as not reached, and its indexer starts on
    a thread of its own. A scan during which the connection is lost, or of a
    mount point whose network drive is gone, does not replace the list.
- A drive that leaves stays in the index, marked offline, and is forgotten
  after 90 days unless set otherwise per drive; connected tray apps get a
  notice in the last week. Search results leave out every offline drive
  and network folder unless the search says to show them, which the tray app does when Settings > Search > "Show
  files on disconnected drives" is on; the service leaves them out
  before sorting and counting. "Remove" drops a source and everything indexed
  from it at once.
- One service runs at a time: it takes the channel's name before it changes
  anything (Windows: a lock on `service.pipe`; Linux: a lock on
  `tray.sock.lock`), and a second one ends with the reason.
- Installing: `centersearch-service install --administrator-rights` or
  `--user-rights`, run by the account itself, sets the starting up. On Windows
  the tray app starts at sign-in and starts the service when it does not run; on
  Linux the service is a systemd service of the account. With administrator
  rights the access service starts it with the computer (Linux: "linger" of the
  account). On Linux every program refuses to run as root. `--delete-index` also
  deletes index, stored text and settings; `choice` says which of the two is
  installed.
- Removing: the installers ask whether to delete what CenterSearch keeps, with
  the sizes from `centersearch-service kept`. `uninstall` stops the service and
  takes it out of the starting up, `uninstall --all` also deletes the account's
  data. In the settings folder only CenterSearch's own files are deleted, by
  name.
- Stopping: the installed service stops with the sign-out or the system. A service started
  by hand (`centersearch-service run`) also stops when the search window asks
  it to, which it does on "Quit". Given `--window <process number>`, it also
  stops when that process ends, whether or not the window ever connected. From
  its start on it holds the process through a handle (Linux: `pidfd_open`, 5.3
  and later; older systems look every half second by number), so the number
  cannot pass to another process while it waits. Between the window opening and
  the service starting, nothing holds it. If the process has already ended, the
  service does not start and ends with exit code 2, after printing the reason.
  A window opened next to a service already running (`--leave-service-running`)
  does not ask it to stop.
- `centersearch-service check` tells whether this account's service is running,
  by connecting the way the search window does and closing without a word. It
  does not say hello, so it does not see a service from another version. The
  service may log the check's connection as refused when the check has closed
  before the service looked at who connected.
- Channel (`crates/channel`): a Windows named pipe with a new random name at each
  start, kept in `service.pipe` in the account's own folder, open to that account and refusing other machines, or a Linux
  Unix socket in `/run/user/<number>`. Each side checks who the other is. The
  service's writes give up after 30 seconds without progress, or at once when
  the service stops.
- The index is saved every 10 minutes when it changed, on stop, and when one
  source takes the place of others.
- Logs name drives and folders by their path, and by their full path the files
  a plugin could not read, crashed on or stood still on, with the reason.
  They never hold text read from files, search words or passwords. Line breaks
  in a name are written as codes, so an entry stays one line.

## The access service

`centersearch-access` (`crates/access`) is there when at least one user installed
CenterSearch with administrator rights, once for the computer, and goes with the
last of them.

- Rights: on Windows a system service; on Linux an account of its own,
  `centersearch-access`, with the capabilities `CAP_DAC_READ_SEARCH` (list every
  folder) and `CAP_SYS_ADMIN` (follow the changes of a whole drive).
- Places: the program in `C:\Program Files\CenterSearch Access` or
  `/opt/centersearch-access`, its list and key in
  `C:\ProgramData\CenterSearch Access` or `/var/lib/centersearch-access`, which
  only administrators or root change.
- It answers the accounts on its list. `install <user>` and `remove <user>`, run
  by an administrator, change the list. Several programs are answered at once.
- It gives names, sizes, times, attributes and changes (`proto.rs`). What is in a
  file, raw file records and open files never leave it. It keeps no index.
- It asks no server and follows no link: only full paths on this computer's own
  drives are answered for.
- It starts the service of each listed user with the computer, under the user's
  account and with ordinary rights.
- It seals the key of each user's stored text and opens it for that user only.


## The search window

`centersearch-tray` (`crates/ui-tray`) is the window you search in. It runs as
you and has no rights of its own over the index. On Linux the tray icon and the
window are two processes of it: `--window` starts the window, and hiding it
ends that process.

- It opens at once and never waits for the service: the connection runs
  on its own thread, and tries again every half second while the service
  is not there. The line under the search box says why nothing can be
  searched yet, or, while a scan runs, what is being indexed and how many
  entries it has found so far.
- Each keystroke sends a new search and cancels the one before. Only the rows
  on screen are asked for, 200 at a time. Results show Name, Path, Size and
  Date modified; each date in the local time that applied on that date, by the
  system's time zone rules (the window runs on the same computer as the
  service). The rules are read once per frame for all rows shown. Dates in
  search terms use the same rules, so a date the list shows is found by
  searching that date. Both use `crates/localtime`. On Linux each program takes
  the zone from its own `TZ` setting, or `/etc/localtime` without one; if your
  `TZ` differs from the service's, the list and date searches can disagree.
  Double-clicking a row opens it with the program the system has for it, on its
  path the folder it is in, on a thread of its own, so the window keeps
  drawing.
- A name over 1 KB or a folder over 32 KB, more than the message layer carries,
  is cut and the row marked; the window shows "..." where it was cut and does
  not open it. No row is left out, so every row keeps its place.
- The preview pane (`preview_pane.rs` decides, `preview_view.rs` draws)
  shows the file in focus; see "Previews".
- The search box (`search_box.rs`) gets Up, Down, Enter and Escape before
  the results do: it steps through the history, picks from the list under
  the empty box, or passes the key on. That list opens at a click in the box
  and closes at one outside, not with the cursor. The icons (`icons.rs`) are drawn in
  code in the theme's colors.
- The search history (`history.rs`) is the tray app's own: at most 1,000
  texts with their times, kept per user in `history.toml` in the user
  settings folder, plain text, never logged and never sent. `Watch` decides
  which searches are kept: one whose results were used, or one unchanged
  for 3 seconds, without half-typed words. `history_view.rs` draws the list
  and the pane, `history_pane.rs` acts on what is chosen in them.
- Help: its text is compiled in from `ui-tray/help/help.md` and `quick.md`,
  in a small line format told in `help.rs`, which reads it and finds words
  in it. `help_view.rs` draws the examples and the quick reference,
  `help_page.rs` the page, with the preview pane's text drawing. The tests
  read every example with the real parser and fail when a filter or a page
  of Settings is missing from it.
- `history.toml` and `searches.toml` are read and written by `user_file.rs`:
  written whole and then put in place, a damaged file set aside as
  `….toml.bad`, one that cannot be opened never written over.
- Settings replaces the search box and the results; "Back to search"
  brings both back as they were, without searching again.
- Settings has a list of pages on the left and draws the open one beside
  it. Every option gives its label to the finder (`settings_find.rs`)
  while it is drawn; while "Find a setting" holds a text, the other pages
  are drawn unseen as well, so their options are found, and the page of
  the current match opens. A match gets a frame in the selection color.
- What a page says is an explanation (in brackets, dimmed), a warning or
  an error (`say.rs`), directly under its setting. Their colors come from
  the theme (`appearance.rs`), shifted until they have a contrast of 4.5
  on its background. A refusal by the service shows under the setting that
  was changed.
- "Start CenterSearch with the system" (`window.toml`, on by default, per
  account): the sign-in entry of the system starts the window program with
  `--at-sign-in`, and that ends at once when the account turned it off. The
  service always starts with the system. With "Start in the tray"
  (`start_in_tray`, off by default) that start leaves the window hidden,
  unless the tray icon cannot be made. On Windows the window is cloaked until
  it has drawn its first frame, then hidden; on Linux the tray process starts
  no window process.
- General: theme, accent color, window size and position, and the shortcut
  that shows or hides the window from any program (`shortcut.rs`), kept in
  `window.toml`. On Windows the window registers it, and "Change…"
  registers the next key pressed with Ctrl or Alt before letting the old
  one go, so a refused one changes nothing. On Linux the desktop holds it
  and the row has no buttons.
- Indexing: the list of locations with "Remove", "Add drive…", "Add
  folder…", "Add network folder…" and the two switches for fixed drives.
  "Add drive…" takes any folder on the drive and adds the whole drive.
  "Storage" shows the sizes on disk of `index.csx` (`Status.index_bytes`)
  and `media.redb` (`ImagesStatus.stored_bytes`); the store tells whether
  it holds any record (`stored_any`) while it is locked too. The status
  also has the free space of the index's drive and what the next save and
  the text of the waiting files need (`space.rs`); below that, or below
  1 GB, a warning shows here and above the results.
- About: the version, updates, the licence, links, where the data is kept,
  and the projects CenterSearch is built with. The window checks for a newer
  version (`updates.rs`) on "Check now" and, if turned on, at its start: the
  system's `curl` asks GitHub where the address of the latest release leads,
  and the version is read from that address. Nothing else is asked or sent.
  This is the only time a program of CenterSearch goes online by itself.
  "Download and open installer" (`update_download.rs`) gets the release's
  `SHA256SUMS.txt` and the installer for this system with the same `curl`, over
  HTTPS only, into the account's temp folder (Linux: `~/.cache/centersearch`).
  A file whose checksum is not the one in the list is deleted. The installer
  is opened without options, so the user decides in it; on Linux the package is
  unpacked and `centersearch-setup --window` runs in a scope of its own, as it
  closes CenterSearch. The next start deletes what was installed.
- Search: files on disconnected drives (`window.toml`), the search history
  and the saved searches.
- Plugins: the encryption of the stored text; every plugin found in the plugins
  folder with its tick, a status that says what it is doing or why it is
  disabled, and its settings; and the stored text. Without encryption,
  turning on a plugin that works on files asks for the encryption first.
- Network: sharing on and off, the limits of paired computers and of their
  rows, this computer's name and pairing code, the paired computers and the
  others on the network; see "Paired machines".
- Right-click menu: the user's own commands (`settings_page/commands.rs`).
- A password box (`secret_text.rs`) gives egui dots only, so its undo
  history and the clipboard never hold the password. Passwords, key file
  hashes and the buffers of the messages that carry them are overwritten
  with zeros once used.
- Search plugins' rows show below the name results, each plugin's under
  its name. Double-clicking one first shows its file or link and opens it
  only on "Open": a file with the program the system has for it, a link
  in the default browser.
- Saved searches (`saved.rs`) are the tray app's own: kept per user in
  `searches.toml` in the user settings folder, never in the service. A search
  sends, with its text, the saved text of every shortcut it uses and of those
  they use (at most 64 and 16 KB); the service passes them to the search term
  reader (`crates/query-engine`), which reads each one as a search of its own
  and tests it as one unit where its shortcut stands, refusing loops, more than
  16 levels and more than 16 KB of saved text read. Search plugins get the text
  as typed. The tray app keeps the sort and column widths last used with a
  saved search when it is ticked to; see `docs/saved-searches.md`.
- Actions are the tray app's own and run with the user's rights, never in
  the service; see `docs/actions.md`. The result list keeps the selection
  as ranges of places in the list (`selection.rs`): click, Ctrl-click,
  Shift-click, right-click. A menu entry takes the selected rows from the
  window's model, which asks the service for those not loaded yet; the
  entry runs once all are in and is dropped when the search changes. A
  selection of several rows is dropped when the list changes. At most
  100,000 rows per action.
- Rows are dragged out by `drag_out/`: `mod.rs` tells a pull from a click,
  gathers the rows and has their files looked up on a thread while the
  button is held; the list is not refreshed meanwhile, and when an answer
  was on its way the pressed file is looked for in the new list. Then the system's own
  drag takes over: `windows.rs` calls the shell's (the window waits until it
  ends), `linux.rs` starts Wayland's from a thread that listens on the
  window's connection for the number of the button press.
- The actions live in `actions/`: `mod.rs` holds one set of functions for
  both systems, `windows.rs` and `linux.rs` the system calls, `openwith.rs`
  the reading of freedesktop program files, `share.rs` Share paths,
  `custom.rs` your own commands, `program.rs` finding their programs and
  running scripts, and `store.rs` their file `actions.toml` in
  the user settings folder. Everything that can wait on the system runs on
  a thread of its own, so the window never waits on an action.
- Windows: Copy and Cut put the file list on the clipboard, Delete moves
  to the Recycle Bin through the shell, Open with reads the file type's
  registered programs, and "Other program…" and Properties open Windows'
  own windows. Linux: Copy and Cut start the tray app's own program as
  `centersearch-tray clipboard copy|cut`, which holds the Wayland
  clipboard until another program takes it; Delete uses the freedesktop
  trash; Open with reads the `.desktop` files and `mimeapps.list`; "Other
  program…" and Properties ask the desktop over D-Bus.
- A command of your own runs through the system shell. On Linux the
  paths reach `sh` only as positional parameters, never as text of the
  command line. On Windows `cmd` runs with `/v:off /s /c`, a path holding
  `%` is refused, and a line longer than 8,191 characters is refused.
- A result row says whether its drive is offline, so the menu can leave such rows out of every action but Share
  paths.
- On first start it asks "Index all hard drives and SSDs now?".

## Plugins

A plugin is one file, `<name>.csplugin`: a zip archive with its program, its
libraries, its models and, at the top, the manifest `plugin.toml`, which names
it, its version, its kind (search source or worker), its program, the plugin
protocol version it is made for, the network access it declares (none, local
network, internet), a description, the settings it offers and, for a worker,
its tasks, the endings of the files it reads and the model files it brings.
`crates/plugin-file` reads, unpacks and packs plugin files (`plugin-pack`).
Plugins are written in Rust on `crates/plugin-sdk`, which does the handshake,
checks every message, answers pings and sends the rows.

- The plugins folder is `plugins` beside the service's program. The
  service looks at it at its start and every two seconds. A plugin is
  known by its file's name without the ending, in small letters (at most
  44 letters, digits, `-`, `_` and `.`). A new or changed file (by size
  and time) is unpacked into `plugins\<name>` in the service's data
  folder; unpacking
  refuses links, names that climb out, more than 10,000 files, 32 levels
  or 1 GB. When the old copy is still in use or the folder cannot be
  written, it is unpacked again after 5 seconds, then after waits that
  double up to 5 minutes; the plugin stays enabled meanwhile. A file that
  is gone stops its plugin and removes its copy, its settings and its
  AppContainer profile.
- Enabled or disabled: a plugin runs only while it is enabled. One that
  cannot run (no manifest, a program or model missing from the file,
  another protocol version, a worker that asks for network access, three
  crashes within 10 minutes with no file read in between, settings or a
  model the plugin refuses) is disabled by the
  service and that is saved with the reason, which the status carries.
- A plugin has no place to keep anything. It starts in
  `plugin-data\<name>`, which is made empty at each start and which it
  may only read. On Windows its AppContainer profile, whose folder and
  registry part it may write, is removed and made anew at each start, except when a running plugin moves
  to the GPU or NPU after the sign-in.
  The plugins folder is read only when it could be listed whole; a
  scope takes only folders inside an index root.
- Channel: the plugin's standard input and output, two pipes the service
  makes when it starts the program and gives to it alone. Its error output
  goes to the service log, at most 64 KB a minute. Plugins have a protocol
  version of their own (`PLUGIN_PROTOCOL_VERSION`), so a plugin keeps
  working with later releases until that number changes.
- Rights, Windows: each plugin runs in an AppContainer of its own
  (`CenterSearch.Plugin.<name>`), which may read its own two folders
  and reach the network only as declared: none, the
  local network (`privateNetworkClientServer`) or the internet
  (`internetClient`). Where no AppContainer can be made, it runs with a
  restricted token (every group deny-only, no privileges, low integrity),
  and Settings > Plugins says that it can reach any network. Each
  plugin runs in a job, so every process it starts ends with it. The job
  holds it to half of the computer's memory, or 2 GB if that is more.
- Rights, Linux: plugins run under the account of the service with no way to
  gain rights. `crates/fence` shuts each in: Landlock (Linux 5.13 and later)
  leaves it only the system's libraries, the GPU, some facts about the
  system and its own two folders to open, and a filter on system calls (seccomp)
  lets it make no socket, so it reaches none of the system's services, and
  change nothing about files it did not open to write. One that declares a
  network may make internet sockets and read the files for looking up names and
  checking certificates; local and internet are not told apart, and Settings >
  Plugins says so. Without Landlock no plugin is started. A file comes to it
  already open. Each of its processes is held to half of the computer's memory,
  or 2 GB if that is more, and leaves no crash dump.
- Searches: every search is sent to each search plugin that runs, next to
  the name search. The name rows come first; each plugin's rows (at most
  100) follow under its name, then the search ends once all plugins are in
  or out of time. A newer keystroke cancels it. A search of the text the
  plugins were last asked for (a refresh, another order) does not ask
  them again; the window keeps their rows.
- A plugin row opens a link (http or https) or a file by its full path on
  a local drive (Windows: a drive letter; Linux: from `/`), never one in
  the plugins' own folders. Both are shown to the user first.
- Health: a plugin is judged by its steps: its start, settings taken, a model
  loaded, a file or a search finished, and what it reports itself within a long
  file (`WorkerToService::Progress`, in the SDK `Work::step()`). One with work
  and no step for 10 minutes, or for the `hung_after_minutes` of its manifest, is
  ended and started again; it is never disabled for that. While it loads its
  model it is 5 minutes, or less if the manifest says so. An answer to something
  it was not asked, or has answered already, is dropped and is no step. Steps
  within one request count up to 100,000 (`MAX_STEPS`); after that only an
  answer does. The time is added up
  from one look of the service to the next, a few seconds at most each, so the
  computer's sleep does not count. A search shows first rows that come within 2
  seconds and all within 10, else it goes on without the plugin, which is told
  that the search is over and runs on. A plugin that ends by itself or sends a
  message that fails the checks, or an answer of another kind than the request
  takes (`Running::takes`), is started again after 5 seconds, the wait
  doubling up to 5 minutes; so is one that could not be launched. Three
  crashes within 10 minutes turn it off, with the reason in Settings > Plugins
  and a notice in the window. Turning it on again starts it afresh.

## Paired machines

`crates/net-peer` lets the service search other CenterSearch machines on
the local network and answer them. It is off until turned on in Settings >
Network; turned off, no port is open and nothing is announced.

- Each machine has a key pair, made on first use and kept in `peer.key` in
  the service's folder. The paired machines' names and public keys are in
  `peers.toml` beside it.
- Pairing (`pairing.rs`): one machine shows a code of 8 digits for two
  minutes, the other types it. The typing side connects with a connection
  of its own kind and sends a 16-byte nonce and a point; the showing side
  answers with its point. Both get a key from the code by CPace on
  ristretto255 with SHA-512 (`curve25519-dalek`), which is the pre-shared
  key of a Noise handshake (`Noise_XXpsk3_25519_ChaChaPoly_BLAKE2s`) in
  which each learns the other's public key and the showing side the
  other's name. The showing side stores the other, says so in one
  encrypted message, and the typing side stores it on reading that. A
  code takes three attempts and ends with the first pairing that works;
  without a code showing a pairing connection gets no answer. That last
  message has 5 seconds of its own on both sides. net-peer wipes its copy
  of the code, its random numbers and the keys made from them from memory
  after use (`zeroize`); the code in `Status` and in the tray is not
  wiped. Random numbers come from `snow`'s key pair maker. The
  status carries the code with its time left and how the last pairing ended.
- Finding: mDNS on the local network (`_centersearch._tcp`), with the
  machine's name, the protocol version and a short form of its public key.
  The same question also goes to the broadcast address of every local
  network the machine is in, three times at the start and then once a
  minute, as some networks do not carry mDNS from the cable to Wi-Fi. The
  answers come to the UDP port with the number of the TCP port, or to any free
  one when that is taken. A machine found only by its answer is kept for 3
  minutes after the last one.
  When the system refuses to sign a network card up for mDNS, which Windows
  does after the card lost its address, the mDNS part is started anew.
  What is announced or answered is not trusted: an address outside the local
  network and a name that cannot be shown are dropped. Machines are kept by the
  short form of their key (`seen.rs`), at most 256, each with the addresses mDNS
  gave and those it answered from, 16 of each, so a false announcement takes no
  real address away. A paired
  machine is known by its key and keeps the name it was paired with.
- State (`check.rs`, `MachineState`): a paired machine seen on the network is
  checked when it appears, when it did not answer a request, and once a minute.
  A check connects and ends after the handshake, in which the other side proves
  its key and says whether it holds this machine paired: nobody else can say
  that it does not. Checks that run end at once when the node stops. A machine of a paired one's name with another key is shown as to be
  paired again while the real one is not seen; one with another version of the
  peer protocol is neither asked nor paired.
- Connections: a TCP port, the first free one of the 100 from 47470 on, kept in
  the settings until it is taken at a start; connections are taken only from local network addresses, at
  most 64 at a time and at most 4 from one address that have not yet proven
  a paired key, which the first request that can be decrypted does. Those not
  proven have places of their own. A paired
  machine may use every free one but one kept for each other paired machine. Each
  opens with a Noise IK handshake
  (`Noise_IK_25519_ChaChaPoly_BLAKE2s`) that must finish within 5 seconds;
  a key that is not paired is told so, encrypted, and nothing else. Everything after it is
  encrypted. A connection silent for 60 seconds is closed.
- A search goes to every paired, ticked machine that is online, with its
  filters but the one by source, the saved searches it uses and its order. The
  window asks for it apart from the local search (`TrayRequest::AskPeers`),
  with an order of its own. A machine answers from its index with the rows
  asked for (`peer_rows`, 50, at most 1,000) and the full count,
  within 3 seconds, or it is left out of that search. The rows of all machines
  are one table below the local results (`peer_table.rs`, `peer_view.rs`).
- Pairing stops at `peers_max` machines (10, at most 32): the machine that is
  full says so to the other, after the code was right. So does one that holds
  another key under the other's name.
- Starting that fails, as when the port is taken, is tried again every 30
  seconds while sharing is on.
- Files: `PeerRequest::File` opens a file, asks for its pieces and closes it, or
  lists a folder, up to 1,000 names at a time. `files` in `peers.toml` says
  whether a machine may; it is off when missing and is read for every request.
  Given is a file of the index, and everything in a folder of the index. The
  machine that has the file opens it as for a preview, keeps up to 4 open for
  each machine and lets further ones wait, checks size and date for every piece
  and closes a file after 60 seconds of silence
  (`crates/service/src/copies.rs`, `crates/net-peer/src/sending.rs`,
  `listing.rs`). Pieces are at most 1 MB, the last one with the SHA-256 of the
  file. A refusal is a code; the window has the text.
- "Copy to folder…" and "Open": the window writes the copy
  (`crates/ui-tray/src/copying.rs`), with the user's own rights: a temporary
  file, on the list `copies.toml` before it is made, which gets its name after
  size and checksum were right and never replaces another. What the list still
  holds is deleted when a window starts. Opened files are copied into `opened`
  in the index folder, which the service empties at its start.
- Paste and drop (`crates/ui-tray/src/peer_files`): the file manager writes the
  copy. On Windows it reads each file from the window as a stream. On Linux it
  copies from a read-only FUSE folder of the window's program
  (`crates/fs-network/src/shown.rs`), taken away when that program ends. A file
  is asked for when it is read, not before.
- Messages have their own size caps: 64 KB for a request, 8 MB for an
  answer.
- Windows: the access program adds two firewall rules for the user's service
  (TCP and mDNS), on public and private networks, for computers of the local
  subnet only, in place of every other incoming rule for that program, such as
  the blocking ones Windows makes by itself. It is run by an administrator once: with
  the installation with administrator rights, else from Settings > Network.

## Previews

Files are read by a program of their own, `centersearch-preview`
(`crates/pictures`), in the folder `preview` beside the window's and the
service's, with the PDFium and FFmpeg libraries. `crates/preview` holds its messages,
sent over its standard input and output, starts it, and finds words in a
page's text. One program is started for each file and ended when another
file is in focus, so a file that takes long, or crashes it, holds up
nothing else. The window makes no picture from a file itself.

- On this computer the window starts it, with the rights of the user. It
  opens the file and is shut in before it reads from it (`shut_in.rs`). If
  that fails, the pane says so and the file is not read. Both systems hold
  its memory to half of the computer's, or 2 GB if that is more. On Windows
  it runs at low integrity in a job that starts no other program: it writes
  to none of the user's files; reading files and the network are not shut.
  On Linux it writes no file, opens only the system's libraries and its own
  folder, and makes no socket (`crates/fence`, as for plugins). Images are scaled to the pane, PDF pages
  drawn at its size.
- Where the text is: the window asks the service for a file found by its
  text (`PreviewText`), which answers from the stored text with the
  words, an image's matching lines, and which parts of a PDF's text hold a
  match. The program looks through the pages for the words. Scanned pages
  have no place stored for their lines: the page shown is read again by the
  OCR plugin (`PreviewPage`) and marked; one without a match leads to the
  next.
- A paired computer's file is drawn there by its service
  (`crates/service/src/previews.rs`), which starts the program shut in as a
  plugin and hands it the open file, or none when the network could not be
  shut to it. Only files in the index are opened, as
  the service's account. The
  answer is a JPEG of at most 6 MB, which the asking computer's preview
  program turns into pixels. The pages and marks of a match are sent only
  to a computer that gave the password or key file.
- A file that is no image, PDF, video or music by its name is shown when its
  contents are text (`text_file.rs`). The program tells the encoding (UTF-8,
  UTF-16 with a byte order mark, or an older one by `chardetng`) and reads the
  file in parts of 32 KB, each from the first line end after its place, so none
  needs the ones before. The window asks for the parts in view and beside it
  (`preview_pane.rs`), and keeps its place as a part and a height in it
  (`preview_scroll.rs`), as the height of the rest is not known.
- For a text file found by its text the program tells the first part that
  holds a match (`Find`), looking through 1,024 parts at most. The view opens
  there, and the window marks every match in the parts and blocks it has.
- Office, OpenDocument, RTF and EPUB files (`core_protocol::documents`) are
  shown as their stored text, which the service gives (`ReadText` without a
  machine) to an account that may open the file, whole up to 5 MB or in
  parts, the one with the first match first. Without stored text the file
  itself is opened; while the text is locked the pane says so.
- A video is read with FFmpeg (`ffmpeg.rs`, the only place that calls it),
  loaded from the program's folder after the rights are given up. FFmpeg reads
  through the open file alone: it opens no other file and no address, and only
  the containers listed there. `video.rs` draws the picture from 10% into it,
  and while it is played makes pictures and sound a little ahead, as the window
  asks (`Go`, `More`). `.ts` is a video or text by its contents.
- Music is read the same way: a file without pictures. `music.rs` gives its
  cover, tags and format (`MusicFacts`, texts of at most 300 characters); a
  damaged cover is left out. It is played as a video's sound is, without
  pictures.
- A Photoshop file's finished picture is read by `psd.rs`: the header, the
  resources and that picture, plain or packed, or the small one of a file saved
  without it; the layers are passed over. `psd` is not in `IMAGE_EXTENSIONS`,
  the types whose text is read.
- The window plays the sound (`sound/`: the wave-out functions of Windows,
  PulseAudio's library on Linux) and shows each picture when the sound has
  come to its time (`player.rs`). Without sound the time that passes is the
  clock. Late pictures are left out. A window not drawn for a second shows
  the video paused.
- Of a paired computer's video the picture, length and size are sent
  (`VideoFacts`), as for an image; of music the cover and `MusicFacts`.
- Markdown up to 5 MB becomes a flat list of blocks in the program
  (`markdown.rs`, `pulldown-cmark`), which the window draws
  (`preview_text.rs`). Only web and mail addresses are links; the window
  checks that again.
- A paired computer's text (`ReadText`) comes whole up to 5 MB and goes to
  the asking computer's preview program; larger ones come in parts. Its
  service gives nobody CenterSearch's own files (`own_files.rs`): its
  folders, those of the window and the key file, compared by the path of the
  opened file.
- A paired computer's preview that was lost with the service is asked for
  again once the service sees that computer.
- Each connection and each paired computer has one preview at a time; a new
  one ends the one before. Nothing is written to disk.
- Message layer version 35, machine protocol version 9.

## What is read from files

`crates/media-db` is the store for the text workers read from images and
PDF documents. It is a library for the service; it reads no file and runs
no model. The service's work on images (below) fills it, and the search
looks in it. "Image" here means any file a worker reads.

- One file, `media.redb` (`redb`), in the service's folder. A change is whole
  or not there after a crash. Changes are forced to the disk every five seconds
  or 128 changes, on `flush`, at the end of a pass and with every delete, not
  one by one: what a crash takes is read from the images again.
- A text is kept once (`packed.rs`): its folded copy, which is searched,
  and beside it what makes the text as it was read out of it again: the
  capitals, accents and line breaks. A line's place takes 8 bytes. 64 files
  share a block (`blocks.rs`), compressed with deflate and then encrypted;
  a text over 4 KB has one of its own.
- The file is cleaned up (`MediaDb::tidy`) once everything is read, if it
  has grown by half or a third of the files is gone since the last time:
  the room of replaced records goes back to the drive.
- An image is known by its path, with its size and modified time. Kept
  for it: the text read from it with its text boxes, and whether the work
  on it is waiting, done, failed, skipped, without access or only online, with
  the number of tries. The limits are the message layer's; a record over
  one is refused.
- A pass over the folders worked on (`Pass`) shows every image found. A
  changed image keeps its records and has its work waiting again. An
  image no longer there loses its records. A new path with the file
  name, size and time of one that is gone takes over its records, so a
  moved folder is not read again.
- Encryption (`crypt.rs`): every block is sealed on its own with
  XChaCha20-Poly1305 under one random 256-bit data key, with its table and its
  key bound in, so a record that was changed or copied to another place is
  refused; it is then removed, and the work of its files waits again. Paths are
  looked up by keyed BLAKE2 hashes under a second key made from the data key.
  The file holds no path, text or reason unencrypted; it does hold image
  numbers and how many records there are.
- The data key is stored only wrapped, in the file's head. What wraps it
  is the user's choice of a password (Argon2id, 64 MB, 3 passes, a random
  salt), a key file of 32 bytes to 1 MB (SHA-512), or both, always mixed
  with a key from the computer's key store. The choice changes
  without encrypting the records again. Without the key the store is
  locked: nothing is read, stored or found. Deleting everything works
  while locked. Keys, passwords and key file hashes are wiped from
  memory after use (`zeroize`). The keys of an unlocked store have a page
  of memory of their own, which the service locks in memory and leaves out
  of crash reports; on Linux the installed service makes no crash dump.
- Search (`words.rs`): an index of words says which files a text search has to
  look at. It has parts, each a sorted list of words in blocks and, for each
  word, the set of files that hold it. A piece of text is looked for inside the
  words of every part, so `voice` finds "invoice"; a word is at most 64
  characters, longer ones are kept in overlapping pieces, and Chinese, Japanese
  and Thai are kept as pairs of characters. Texts that wait to be indexed are
  looked at themselves, on up to eight processor cores, so a search always
  finds all there is. Quoted and `case:` text is then checked on the text of
  the files the index gives. A search can be cancelled.
- `index_words` puts waiting texts into a new part of up to 16 MB of text and
  merges parts of about one size once there are four. The service calls it on a
  thread of the lowest priority, 20 seconds after a text was stored or once
  2,000 wait. A file whose text changes or goes is taken off its part's list; a
  part that has lost half of its files is written anew. The blocks are
  compressed and encrypted like all others.
- The waiting list and the counts are kept in memory, made from the files'
  records at every unlock.
- The file has a format number. A file with a higher number is refused. A file
  that cannot be read is renamed `media.redb.bad` and a new one started. A file
  of format 2 is converted once it is unlocked (`convert.rs`, `old.rs`): it is
  copied into `media.redb.new` with the same wrapped key, every text is
  compared, and the new file takes its place in one step. A file of format 3 or
  4 gets its word index in place, and nothing is copied. In one of format 3 to 5
  the files that could not be opened, and PDFs read in part, wait again
  (`sort_anew`); their text stays until a new one replaces it. Cut short, it begins
  again from the old file. The service does it on its images thread; meanwhile
  files are found by name, and the plugin's row shows how far it is. With too
  little space the old file stays, Settings says so, and it is tried again
  every 10 minutes.

## Work on files

The service reads names, sizes, dates and attributes only, never file contents.
Files are read by worker plugins, and only while one is enabled.
`crates/ai-runtime` holds the parts that need no `unsafe` code: which files
count (`folders.rs`), opening one safely (`hand.rs`) and the queue
(`queue.rs`). The service's `images.rs` runs them on a thread of its own;
`images_requests.rs` answers the page.

- A worker is a plugin of kind `worker` whose `plugin.toml` lists its
  `tasks`: `ocr` with the `models` it brings, or `text` with the `endings`
  of the documents it reads, to which its setting `endings` adds the user's.
  A kind of work is done by the enabled worker that lists it. OCR works with
  the first model of its manifest, loaded from the worker's own unpacked files. The plugin protocol
  carries the work: `LoadModel`, the tasks, their answers, and
  the `Hardware` line the worker reports once it took its settings. A
  worker that can go no further itself gives the image back
  (`GivenBack`): the image waits for the next pass, a second time counts
  as a try, and the worker is started again. A worker for which
  the network could not be shut is disabled. What a worker prints as
  error output is counted in the log, not written to it.
- Scope: a worker reads the files of every source but those whose
  `without_plugins` names it; of two sources, one inside the other, the inner
  one decides. A file is handed over only if it lies in the scope and in no
  excluded folder.
- A file is read by one worker: by OCR when it has one of the image endings
  or `pdf` and lies in the scope of an enabled OCR worker, else as a
  document. A PDF read as a document is read again by OCR once that is
  enabled; without OCR what it read stays until the file changes.
  Work whose worker is off is left as it is.
- A file modified within the last minute is left for a later pass, which
  comes after a minute and then after twice as long each time; until then
  what is known of it stays.
- Files come from the file name index: entries in the scope with one of
  the endings, taken when a worker is enabled, after each change of a
  scope, when a scan of a drive or folder in the scope ends, and every 10
  minutes, and shown to media-db as one pass. A file the index knows that
  is outside the scope loses what was read from it. A folder whose drive
  is not in the index, is being scanned or has no entries yet is left out of the pass, so nothing read from it is
  taken as gone; the pass is then made again after 30 seconds. While the files
  are taken from the index and compared with media-db, searches, previews and
  Settings go on; they wait while the result is stored. A pass during which
  the store is locked, closed or emptied is dropped and made again.
- Handing an image over: the service checks the path is inside an added
  folder, walks every part below that folder and refuses links (Windows:
  reparse points), opens the file read-only without following a link,
  checks it is a plain file of at most 256 MB, and walks the parts again.
  A folder swapped for a link in between gets nothing handed over: on
  Windows the scope's folder and every folder on the way are held open
  meanwhile, so none can be moved or replaced; on Linux the opened
  file's real place is compared with its path. It opens the file as the
  service's own account. The open file
  goes to the worker: on Windows its handle is copied into the worker's
  process; on Linux it is sent over a socket pair made when the worker
  starts (`--files-socket=N`). The task carries the file's number and its
  extension, never a path. A file or a model goes only to the run of the worker
  it is meant for. When the task cannot be sent, the service closes the
  file in the worker on Windows; on Linux the worker drops it.
- A file that cannot be opened (`Refused` in `hand.rs`): one the system refuses
  is counted as without access; one that is gone is counted nowhere; one in use
  by another program waits for the next pass; any other failed. A file that is
  only online (Windows: the attributes `RECALL_ON_DATA_ACCESS`,
  `RECALL_ON_OPEN` and `OFFLINE`, read before it is opened) is never opened, so
  never downloaded; every pass looks at its attributes again, and it waits once
  it is on the disk.
- The queue hands out one file at a time for each kind of work, and one to a
  worker. The model is loaded into the worker first, and again after the worker
  restarts. An answer is stored only when it is for the image that is out and
  comes from the worker that has it. Work that fails, or whose worker crashes,
  is tried once more and then stays failed. A file on which a worker stood still
  goes behind the others; the third time it stays failed. A changed pick has every
  image wait again for the new model. Workers run at below-normal priority.
- The key: everything plugins keep is in media-db, encrypted. With the first
  choice of a password or key file a random key is sealed into `images.key` in
  the data folder: by the access service with administrator rights, else by the
  account's own key store (Windows: its data protection; Linux: `systemd-creds
  --user`, systemd 256 and later, else the key itself in a file for the account
  only, with a line on the page). It is one half
  of what opens the store; the password, the key file or both are the other. A
  worker is not enabled while there is no choice. At start the store is
  unlocked with what is there, whether or not a plugin is enabled. What
  Argon2id makes of the password for the wrapped key (`PasswordKey`) is kept in
  `images.pass`, sealed the same way, unless the settings say to ask for the
  password; where nothing can seal it, it is not
  kept. A file that holds the password itself is replaced at the first
  unlocking. The access service seals with the security chip where there is one,
  as `systemd-creds` does. "Lock now", a password that is not
  kept and one that does not open the store wait for "Unlock…" or the alert in
  the search window. The first choice saves the key, then the settings, then
  the store; a step that fails takes back those before it, and a store found
  without a key clears what the settings and the key file still say of one. The
  key of a store that was unreadable or missing is kept as `images.key.bad`.
  Every later change makes a new key: it is saved as `images.key.next`, the
  store is wrapped with it, and it takes the place of the old one. Both are
  tried until one opens the store, so a stop in between locks nobody out. A
  change needs what is in use now. Wrong passwords wait as those of paired
  machines do. A store of format 1 is replaced and cleared the same way, and
  its plugin is disabled with the reason. While the store is locked no image is
  handed out. A key file is read without
  following a link, and on Windows not from a network path (`\\server`).
- Search by text (`crates/service/src/text_search.rs`): the plain words, `|`
  and `!` of a search term are asked of the stored texts as they are of names.
  Text is composed (NFC) before it is stored, and what is typed before it is
  compared. media-db indexes the words of a folded copy of each text (small
  letters, most accents removed, one space between words; the rest are left out
  when it is indexed or compared); plain words are decided on it, quoted and
  `case:` words on the full text. Files found by name are answered at once
  (`Results.text_comes`); the texts are searched on a thread of their own,
  which ends as soon as the search is replaced, and a second answer has the
  files of both. They join in the index search (`SearchRequest.also`): files
  found by name come first, then the others, each in the sort order, and
  filters and row numbers hold for both. A row found by its text carries its
  matching line with the matched parts (`ResultRow.line`). A paired machine is
  answered with text only after its `PeerRequest::TextKey` opened the store's
  key here, which is kept in memory per machine's key until it is unpaired, the
  protection changes or the stored text is deleted, and only when the texts are
  searched within 2 seconds.
- Settings are in the service's settings file: under `[images]` the kind
  of protection and the key file's path; under
  `[plugins.<name>]` the switch, the reason the service disabled it, the
  values of its settings and its scope. Each plugin's status
  carries its file, the reason, what it is doing and its scope.

## Slow workers

A file has no time limit; only a worker that stands still is ended (see
"Plugins"). A worker's normal time for a file is measured, and measured anew
after a change of its settings.

A worker is flagged as slow when more than 1 in 5 of its last 50 files took over
5 times its normal time, or when its average time doubles against that time.
The service then tells the tray app its speed now and normally. The worker keeps running,
and the flag clears when its speed recovers.

## The Documents plugin

`crates/documents` is a worker plugin for `text`. What a file is, its contents
tell, not its ending; only web pages are told from text files by it.

- Office files old and new, OpenDocument, RTF and EPUB are read by the
  `anydoc` library into a model of the document (`model.rs` makes text of it:
  a line for each paragraph and table row, tabs between cells, notes at the
  end). A fault of the library on a damaged file ends the work on that file
  only.
- `pdf.rs` takes the text of each page through PDFium, of at most 2,000 pages.
  Each page is a step. Scanned pages have no text.
- `html.rs` gives what a browser shows of a web page, in the encoding the page
  names.
- Everything else is text: its encoding is told by its contents
  (`crates/pictures`, `encoding.rs`), and contents that are no text are an
  error.
- A file has at most 256 MB. Of its text the first 10 MB are kept, and the
  file is marked as cut, which the plugin's row counts.

## The OCR plugin

`crates/ai-ocr` is a worker plugin for `ocr`: the text in an image, by
PP-OCRv5 models run by ncnn, on the GPU through Vulkan or on
the CPU. ncnn is linked statically from `third_party/ncnn` (not in
git); `sys/ncnn.rs` holds every call into it.

- `place.rs` chooses what the models run on: the NPU, the GPU or the CPU, in
  this order, of those that are preferred in the settings and can be used. The CPU
  is always there. When one fails, the next takes over. The preferred one is
  looked for again every 5 minutes; the service starts the plugin anew when the
  user signs in.
- The model pack (`pack.rs`) is one `.csocr` file: the model that finds
  text lines (`det.param`, `det.bin`) and per script a reading model with
  its character list (`<script>.param`, `.bin`, `.dict`). `ocr-pack` makes
  it from the converted models; the character lists come from each
  model's `inference.yml` (`list.rs`).
- `decode.rs` (`crates/pictures`, as `heic.rs` and `raw.rs`) turns the
  file into pixels, upright (no side over 20 000
  pixels). The kind is told by the first bytes. JPEG, PNG, WebP, BMP, GIF
  and TIFF go through the `image` crate, and the turn the file records is
  applied. AVIF and HEIC go through `heifer` (`heic.rs`). A file with a
  RAW ending goes to `raw.rs`, which takes the largest JPEG inside the
  file that decodes and the turn the file records.
- `pdf.rs` reads a PDF with PDFium (`pdfium.dll` or `libpdfium.so` beside the program,
  loaded once, through `pdfium-render`): a page with 16 or more
  characters of its own gives them; any other page is drawn at 200 dots
  per inch, 10 000 pixels a side at most, and read like a picture. At most
  2,000 pages are read, and each is a step. The time of a `.pdf` is left out of
  the worker's usual speed. A page that cannot be read is passed over.
- `lines.rs` finds the lines: the picture goes to the model at no more
  than 960 pixels a side, the model's map of text is cut into connected
  areas, each gets the smallest rectangle around it at any angle, widened,
  and the line is cut out along its own direction, 48 pixels high. An
  area runs up or down when it is 1.5 times as tall as wide. A picture
  over three times as tall as wide is looked at in parts that overlap by
  a quarter.
- A model that fails is loaded again and the file read once more; when
  that fails too, the file is given back.
- `read.rs` reads lines. A run of a reading model costs about the same
  for one line as for many, so lines are joined side by side into strips;
  the model's answer is split back by where each line lies.
- `script.rs` and `engine.rs` choose the script. No model tells a line's
  script. The small models (Latin, Cyrillic, Greek) each read all lines joined.
  A model's joined readings count only if it is sure of the lines on average
  and has read each one, because lines in a script a model does not know spoil
  its reading of the lines beside them. If no small model knows the picture,
  the large ones (Chinese, Korean) try the same; a large model on "Always use"
  reads joined from the start. A line with a sure reading in a script of its
  own, or with the Latin model's reading among those kept, is done. A sure line
  without that is read alone by the Latin model, and every other line by the
  models that have no kept reading of it. Of a line's readings the one that
  counts most wins: how sure the model is, times the share of the longest
  reading's characters it has; of readings that count alike, the script on
  "Always use", then Latin, comes first.
- The lines are ordered into rows top to bottom and left to right; the
  answer is the text, one row per row of lines, and a box per line.

For Windows on ARM there is a second build of the plugin file, which can read
on the NPU of the Snapdragon X and X2:

- It has the description `plugin-npu.toml`, with the setting "Prefer NPU", ONNX
  Runtime with its QNN part and Qualcomm's libraries, and a second model pack,
  `pp-ocrv5-mobile-npu.csocr` (`det.onnx`, `<script>.onnx`, `<script>.dict`).
  With the setting off it reads as the usual plugin does.
- `sys/onnx.rs` holds every call into ONNX Runtime, whose `onnxruntime.dll` it
  loads from the plugin's own folder. A model that cannot run on the NPU is
  refused, and `place.rs` goes on with the GPU or the CPU.
- `fixed.rs`: on the NPU each model has one input size, 960 x 960 for finding
  lines and 1536 x 48 for reading them. An input is filled up to it, and what
  the model says of the filling is cut off. Strips of lines are at most 1536
  wide.
- The model that finds lines is loaded with the settings, which shows whether
  the NPU takes models at all; the reading models with the first pictures, since
  loading all takes up to half a minute. When one could not be loaded, all are
  loaded once more; if that fails too, the file is given back and the service
  starts the plugin again.
- The installer for Windows on ARM (`packaging/windows/npu.iss`) offers this
  file when the name of the NPU's driver says X1 or X2, downloads it from the same
  release on GitHub, checks its SHA-256 and installs it as `ocr.csplugin`.
  CenterSearch itself downloads nothing.
