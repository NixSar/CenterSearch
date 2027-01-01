# Changelog

## 1.1.3

- Paired computers find each other more reliably.
- Settings > Network shows what is wrong with a paired computer and what to do
  about it.
- A paired computer that gets another name stays paired.
- Sharing that could not be started is tried again every 30 seconds.
- Linux: if a firewall is in use, also allow the UDP port with the same number as
  the TCP port for sharing.
- Install this version on every paired computer.

## 1.1.2

- The Up key stops at the first result. It no longer goes on into the search box
  and the search history.
- Windows: paired computers also see each other on networks that Windows calls
  public. If Settings > Network shows "Allow in Windows Firewall", click it once,
  even if you did before. An installation with administrator rights does it by
  itself. Only computers on the networks this one is connected to are let in.
- A plugin that sends something other than what it was asked for is started
  again.
- A plugin that reports progress without end no longer keeps its file forever:
  it is started again.

## 1.1.1

- Settings > About downloads the installer of a new version, checks it and
  opens it. Nothing is installed until you start it in the installer.
- A plugin that stands still while it loads its AI model is started again after
  5 minutes instead of 10.
- Searching by text, previews and Settings no longer wait while the files are
  compared with the stored text.
- A file no longer counts as failed once when its plugin is started again at
  that moment.
- Windows: a file no longer stays open in a plugin that did not get its task.

## 1.1.0

- Deleted text and an earlier password or key file no longer stay in the file
  of the stored text: it is cleaned up at once after a new password or after
  deleting everything, and within a week after files are deleted.
- Results: the columns Type and Date created, and Ctrl+C to copy the selected
  files and folders.
- Paired computers: their results are in one table, sorted and resized like the
  local one. A computer that finds nothing is not shown.
- Paired computers: files and folders can be copied with Ctrl+C and Ctrl+V, by
  dragging, or with "Copy to folder…", and files opened, from computers that
  allow it with "Allow opening and copying files" in Settings > Network.
- Paired computers: how many can be paired and how many results each sends are
  set in Settings > Network.
- Paired computers need this version on both sides.

## 1.0.0

The first release.

- Search: finds files and folders by name as you type, on Windows and Linux,
  with exact phrases, "or", "not", wildcards, regular expressions, and
  filters for file types, sizes, dates, attributes and folders.
- Locations: whole drives, single folders and network folders, chosen in
  Settings. NTFS drives are read from their file table and followed through
  their change journal on Windows. The index follows changes by itself.
- Default ignore list: on drives that are indexed as a whole, temporary files,
  caches and the system's own files are left out. Each drive has a tick under
  Settings > Indexing to turn its list off.
- Excluded folders: each location has its own list of folders that are not
  indexed, and can be excluded from plugins.
- Text in files: the Documents plugin reads PDF, Word, Excel, PowerPoint,
  OpenDocument, RTF, EPUB, HTML, Markdown, CSV and plain text files. The search
  box finds files by that text through an index of its words, and `doctext:`
  looks in it alone.
- Text in images: the OCR plugin reads images, camera RAW files and PDF
  documents on the GPU, or on the CPU, in Latin, Cyrillic,
  Greek, Chinese, Japanese and Korean script. It is found the same
  way, and `ocrtext:` looks in it alone. `content:` looks in both.
- Text in images on the NPU: on computers with a Snapdragon X or X2, the
  installer offers an OCR plugin that reads on the NPU and keeps the GPU
  free. It is downloaded when its box is ticked.
- Encryption: the text read from files is stored encrypted, under a
  password, a key file or both, together with the computer's key store.
- Preview: images, PDFs, Photoshop files, videos and music, which can be
  played, text files, Markdown and the text of documents, beside the results.
  It opens at the first match.
- Saved searches with keywords, and a search history. The last searches are
  listed under the search box when you click in it.
- Actions: open, copy, cut, share paths, delete, properties and your own
  commands in the right-click menu. Results can be dragged into folders and
  other programs.
- Paired computers: searches your other computers on the local network over
  an encrypted connection, paired by a code.
- Plugins: single files that run with few rights, each with a tick. A plugin's
  row tells files that could not be read from files without access and files
  that are only online, such as those of OneDrive. The latter are never
  downloaded.
- Every user of a computer has a CenterSearch of their own: program, index,
  stored text, settings, log and paired computers.
- The installer offers two choices. With administrator rights CenterSearch finds
  all files on all drives by name and starts with the computer. With user rights
  it finds the files your account can open, and no administrator is needed. With
  both it runs with the rights of your account.
- Linux: one package for all systems, with an installer that opens with a double
  click.
- The log names drives, folders and the files a plugin could not read by their
  full path, with the reason. It is in the folder of your account.
- Settings > About shows whether there is a newer version, when asked or, if
  turned on, at each start.
- Removing CenterSearch can delete the index, the stored text and all
  settings too.
- Help in the window, a tray icon, and a keyboard shortcut that opens
  CenterSearch from any program.
