# Search
## Words
Type words from the name of a file or folder. The order does not matter, and part of a word is enough.
> report :: names holding "report", also "reports" and "myreport"
> annual report :: names with both words, in any order
> jpg|png :: either word
> photo jpg|png :: "photo", and "jpg" or "png"
> report !draft :: "report" without "draft"
- A space means **and**, `|` means **or**, `!` means **not**.
- Capitals do not matter: `report` finds "Report".
- The common mistake: a space after `!`. Write `!draft`, not `! draft`.

## Exact phrases
Put quotes around words that must stand together, exactly as typed.
> "annual report" :: "annual report", not "report annual"
> !"old copy" :: everything without this phrase
> "in:box" :: the text "in:box", not a filter
- In quotes `*` and `?` are ordinary characters, and a word such as `in:` is not a filter.
- Quotes do not make capitals count. For that see **Capitals and accents**.

## Wildcards
`*` stands for any characters, also none. `?` stands for exactly one.
> *.pdf :: names ending in ".pdf"
> invoice* :: names starting with "invoice"
> notes_????.txt :: "notes_2026.txt", not "notes_26.txt"
- A word with a wildcard must match the **whole** name. `report*` finds only names that start with "report"; `*report*` finds it anywhere, as `report` alone does.
- With `\` or `/` in it, the word must match the whole path.
- Wildcards do not work inside quotes.

## File types
Choose a kind of file, or name the endings yourself.
> photo:  video:  audio: :: photos, videos, music and other sound
> doc:  zip:  exe: :: documents, archives, programs
> ext:pdf :: PDF files
> ext:jpg;png :: JPG and PNG files
> photo:holiday :: photos with "holiday" in their name
> !exe: :: everything except programs
- `photo:` is jpg, jpeg, png, gif, bmp, tif, tiff, webp, heic, heif, dng, cr2, cr3, nef, arw, orf, rw2, avif, raf, pef, srw, jxl, jfif, svg, ico, psd, jpe.
- `video:` is mp4, mkv, avi, mov, wmv, webm, m4v, mpg, mpeg, flv, 3gp, ts, mts, m2ts, vob, ogv, 3g2, mpe, qt.
- `audio:` is mp3, flac, wav, aac, m4a, ogg, opus, wma, aiff, ape, aif, m4b, mka, wv, mid, midi, mp2.
- `doc:` is pdf, doc, docx, odt, rtf, txt, md, xls, xlsx, ods, ppt, pptx, odp, epub, csv, markdown, docm, xlsm, pptm, dot, pps.
- `zip:` is zip, 7z, rar, tar, gz, bz2, xz, zst, cab, iso, tgz, tbz2, txz, zipx.
- `exe:` is exe, msi, bat, cmd, ps1, com, msix, vbs, sh, appimage, run, deb, rpm.
- The common mistake: separating endings with a comma or a space. Use `;` as in `ext:jpg;png`.

## Folders
### When you know the folder
[windows] > in:"C:\Photos" :: everything below this folder, however deep
[windows] > in:"C:\Photos" ext:jpg :: only the JPGs below it
[windows] > parent:"C:\Photos" :: only what is directly in this folder
[linux] > in:"/home/anna/Photos" :: everything below this folder, however deep
[linux] > in:"/home/anna/Photos" ext:jpg :: only the JPGs below it
[linux] > parent:"/home/anna/Photos" :: only what is directly in this folder
[windows] - `in:` and `parent:` need the full path, starting with a drive or `\\server`.
[linux] - `in:` and `parent:` need the full path, starting with `/`.
[windows] - The common mistake: a path with spaces without quotes. Write `in:"C:\My Files"`.
[linux] - The common mistake: a path with spaces without quotes. Write `in:"/home/anna/My Files"`.
### When you know part of the folder's name
> photo: path:holi :: photos in any folder with "holi" in its name, and photos with "holi" in their own name
[windows] > photo: *holi*\* :: the same, but only the folder's name counts
[linux] > photo: *holi*/* :: the same, but only the folder's name counts
- Photos in subfolders of such a folder are found too.
### When you know several words of the path
Say the folder is "Summer Holiday 2025" and you remember only parts of it.
> photo: path:summer path:holi :: both parts anywhere in the path, in any order, also in two different folders
> photo: path:"summer hol" :: the parts stand together, exactly as typed
[windows] > photo: *summer*holi*\* :: both parts in this order, and only folder names count
[linux] > photo: *summer*holi*/* :: both parts in this order, and only folder names count
- Write `path:` before every word. In `path:summer holi` only "summer" is looked for in the path, and "holi" in the name of the file.
- `path:` looks at the whole path: the drive, every folder and the name.
### Only files or only folders
> folder:photos :: folders with "photos" in their name
> file:photos :: files with "photos" in their name
> attrib:h :: hidden files and folders
- `attrib:` takes `d` for folders, `h` for hidden and `s` for system, also together: `attrib:hs`.

## Sizes
> size:>10mb :: larger than 10 MB
> size:<100kb :: smaller than 100 KB
> size:1mb..5mb :: from 1 MB to 5 MB
> size:5mb :: 5 MB and a bit, up to 6 MB
> video: size:>=1gb :: videos of 1 GB or more
- Units are `b`, `kb`, `mb`, `gb` and `tb`. A number without a unit is in bytes.
- Folders have no size, so `size:` finds only files.
- The common mistake: a space after the colon or the sign. Write `size:>10mb`.

## Dates
`dm:` is the date modified, `dc:` the date created. Both take the same dates.
> dm:today  dm:yesterday :: changed today, or yesterday
> dm:7days :: changed in the last 7 days
> dm:<30days :: not changed in the last 30 days
> dm:monday :: changed on the last Monday
> dm:march :: changed in the last March
> dm:2025  dm:2025-11  dm:2025-11-05 :: in that year, month or day
> dm:>=2025-06 :: since the start of June 2025
> dm:2025-01..2025-03 :: from January to March 2025
> dc:2weeks :: created in the last 2 weeks
- Ages can be in `seconds`, `minutes`, `hours`, `days`, `weeks`, `months` and `years`.
- Dates are year-month-day: `2025-11-05` is 5 November.
- The common mistake: `dm:>30days` for old files. An age compares with that moment, so older than 30 days is `dm:<30days`.

## Text in files
CenterSearch also finds files by the text in them. The **Documents** plugin reads documents, the **OCR** plugin photos, scans and PDFs; turn them on under Settings > Plugins. Type words as usual: files found by name come first, then files with the words inside, with the matching line under their name.
> invoice 2048 :: both words, in the name or in the text
> content:invoice :: only inside files, not in names
> content:"invoice 2048" :: this exact phrase inside files
> invoice !content:draft :: without files that have "draft" inside
> content:invoice ext:pdf :: only PDFs
> file:report content:invoice :: "report" in the name, "invoice" inside
> content: :: every file that text was read from
> doctext:invoice :: only in the text of documents, not of images
> ocrtext:invoice :: only in text read by OCR
- Accents do not matter in text: `recu` finds "Reçu". In quotes they do.
- `doc:` looks at names: `doc:invoice` finds documents named "invoice".
- Every PDF is a document. One read by OCR is found by both `doctext:` and `ocrtext:`.
- Wildcards do not work with `content:`, `doctext:` and `ocrtext:`.
- Nothing found? See **Solving problems**.

## Capitals and accents
> case:README :: "README", not "readme"
> case:"Annual Report" :: this phrase with these capitals
- Without `case:` capitals never matter.
- **In names** accents always count: `reçu` finds "Reçu", and `recu` does not. To find both, type `reçu|recu`.
- **In the text of files** accents do not matter, unless the word is in quotes. `case:"reçu"` finds only "reçu".

## Regular expressions
For patterns that wildcards cannot describe. `regex:` looks at the name only.
> regex:^img_\d+ :: names starting with "img_" and a number
> regex:"\.(jpg|png)$" :: names ending in .jpg or .png
> regex:"^tax (2024|2025)" :: in quotes when it holds a space or `|`
- Capitals do not matter.
- The common mistake: leaving out the quotes. Outside quotes a space or a `|` ends the pattern.

## Combining
Filters and words can be put together in any order. Every part must match.
> doc: budget dm:2025 :: documents named "budget", changed in 2025
> video: size:>1gb dm:<1year :: large videos not changed for a year
[windows] > in:"D:\Work" ext:xlsx !old :: spreadsheets in that folder without "old"
[linux] > in:"/home/anna/Work" ext:xlsx !old :: spreadsheets in that folder without "old"
> photo:|video: dm:7days :: photos and videos of the last 7 days
> size:0 :: empty files
- `!` works before every filter and leaves out what it finds.
- `|` joins only the two parts beside it. In `photo:|video: beach`, "beach" must be in both.
- A search you use often can be saved under a keyword: see **Saved searches**.

# Using CenterSearch
## Results
- Double-click a result, or press Enter, to open it. Double-click its path to open its folder.
- Click a column title to sort by it; click again to turn the order round.
- Ctrl-click and Shift-click select several results.
- Drag results into a folder, an email or another program, as from your file manager. Esc cancels.
[windows] - Dropped in a folder on the same drive they are moved, on another drive copied. Ctrl always copies, Shift always moves.
[linux] - The program you drop them on asks or decides whether they are copied or moved.
- Files on this computer come first. Those of paired computers are in a table of their own below, with its own order and column widths.
### Right-click menu
- **Open**, **Open folder** and **Open with** open the file, its folder, or the file in a program you choose.
- **Copy** and **Cut** put the files on the clipboard, to paste in your file manager.
- **Share paths** copies paths or names, or saves the list as a TXT or CSV file.
- **Delete** asks first, then moves the files to the bin. It says so when a drive has no bin and the files would be gone for good.
- **Properties** opens the system's window about the file.
- Your own commands can be added: see **Right-click menu** under Settings.

## Preview
The Preview icon beside the search box ({preview}) shows the selected file beside the results.
- Images, camera RAW files, Photoshop files and PDFs are shown as they are.
- Text files, code and logs are shown as text you can select and copy. Markdown is shown formatted; **Source** shows the plain text.
- Word, Excel, PowerPoint, OpenDocument, RTF and EPUB files are shown as the text the **Documents** plugin read from them.
- Videos show a picture from 10% into them, their length and their size. Click the picture to play it with sound, and click again to pause. Below it you can go to any place and set the volume.
- Music shows its cover, title, artist, album, year, length and format. Click the cover, or the note in its place, to play it.
- Selecting another file or hiding the window stops the video or the music.
- Videos and music are read with the FFmpeg libraries, used under the GNU Lesser General Public License (LGPL), version 2.1 or later.
- Of other files you see the name, size, dates and folder.
- When a file was found by its text, the preview opens at the first match, and every match is marked. **Previous match** and **Next match** go through a PDF.
- Drag the edge of the preview to make it wider.

## Search history
CenterSearch keeps your last 1,000 searches.
- Click in the empty search box to list the last 10 below it. A click outside closes the list.
- While you type, the newest search that starts the same way appears in grey. Tab or the right arrow key takes it.
- The Up key steps back through older searches while no result is selected.
- The clock beside the search box ({history}) lists all of them by day. Click one to run it again.
- Right-click a search to save it. **Clear history** removes all of them.

## Saved searches
Save a search you use often and run it by a keyword.
- Type the search, click the star beside the search box, and give it a keyword such as `music`.
- From then on `music:` stands for the whole search. `music: enya` searches inside it, `!music:` finds everything else.
- The keyword is optional. The bookmark beside the search box lists all saved searches.
- A keyword has 1 to 32 characters of any alphabet, without spaces. Names of filters such as `photo` cannot be keywords.
- A saved search can use the keywords of others.
- Change or remove them under Settings > Search. A filled star means the search in the box is saved.

## Keyboard shortcuts
- {shortcut}: show or hide CenterSearch from any program
- F1: open or close this help
- {preview}: preview on or off
- {history}: search history on or off
- Up, Down, Page Up, Page Down: move through the results
- Enter: open the selected result
- Tab or right arrow: take the search offered in grey
- Esc: close what is open; in the search box, hide CenterSearch
The shortcuts for the window, the preview and the history can be changed under Settings > General.

# Settings
## General
- **Theme** and **Accent color**: how the window looks. "System" follows your computer.
- **Start CenterSearch with the system**: opens the window and the tray icon when you sign in. The index is kept up to date in the background with or without it.
- **Start in the tray**: at sign-in only the tray icon appears. Click it to open the window.
- **Remember window size and position**: the window opens where you left it. Off, it opens in the middle.
- **Keyboard shortcut**: shows or hides CenterSearch from any program. On Linux you set it in your desktop's keyboard settings.
- **Preview shortcut** and **History shortcut**: work inside CenterSearch.
- To change one, click **Change…** and press the new keys, together with Ctrl or Alt. **Clear** leaves none.

## Indexing
Only what is listed here can be found.
- **Indexed locations**: the drives and folders that are searched, each with its status and its number of files and folders. **Remove** stops searching one; your files stay as they are.
- **Default ignore list**: every whole drive has its own. Ticked, temporary files, caches and the system's own files on that drive are left out. Untick it to index them too; the drive is then read again. See **Default ignore list**.
- **Add drive…**: a whole drive. It takes the place of the folders on it that are already in the list; they stay searchable until the drive is read.
- **Add folder…**: one folder with everything below it, without a default ignore list. It takes the place of listed folders inside it in the same way.
- **Add network folder…**: a folder on another computer or server. See **Network folders**.
- **Storage**: how much disk space the index and the text read by plugins take. A warning appears here and above the results when the drive is almost full.
- **Index all hard drives and SSDs**: adds every built-in drive, in the place of listed folders on it. Turning it off removes the drives it added and brings those folders back.
- **Also index hard drives and SSDs I connect later**: new drives are added by themselves.

## Search
- **Show files on disconnected drives**: files on an unplugged drive or a network folder that cannot be reached stay in the index. Turn this on to see them in results.
- **Keep search history**: turning it off deletes the history, after a question. **Clear history** empties it and goes on keeping new searches.
- **Saved searches**: **Edit…** changes the search, its keyword and what it remembers; **Remove** deletes it.
- **New saved searches remember columns and sorting**: what a new saved search starts with.

## Plugins
- **Encryption**: has to be set up before a plugin may read your files. See **Password and encryption**.
- **Installed plugins**: tick a plugin to enable it. Its status is green while it works, orange while it waits or needs something from you, and red with the reason when it cannot run.
- A plugin reads the files of all indexed locations, except those with a tick at it in **Exclude from plugins** under Settings > Indexing.
- **Also read text files ending in** (Documents): more kinds of text files, such as `log, ini, xml`.
- **Prefer GPU** (OCR): OCR runs on the GPU. If the GPU cannot be used, it runs on the CPU, which is much slower. Off, it always runs on the CPU.
- **Detect alphabets automatically**: tries the alphabets on each line of text. Setting one you never need to **Never use** makes reading faster.
- The row of a plugin counts what it did not read. **Failed**: it could not read the file. **No access**: the system does not let CenterSearch open it. **Online only**: the file is in OneDrive, Proton Drive or the like and not on this computer. It is never downloaded, and is read once it is here.
- **Retry failed files**: reads the files again that could not be read.
- **Delete stored text…**: deletes all text read from your files. The files themselves are not changed.

## Network
- **Share search with paired computers**: finds files on your other computers on the same local network, and lets them find yours. Off unless you turn it on.
- **Paired computers, at most**: from 1 to 32. Computers already paired stay when you lower it.
- **Results from each computer**: how many rows each paired computer sends for a search, from 10 to 1,000.
- **Show pairing code** and **Pair…**: connect two computers. See **Paired computers**.
[windows] - **Allow in Windows Firewall**: shown when Windows Firewall blocks paired computers.
- **Include in search**: turn it off to leave one computer out for a while.
- **Allow copying files**: lets that computer open and copy the files indexed on this one. Off unless you turn it on.
- **Unlock text search…**: enter the other computer's password, key file, or both, to search the text in its files too.
- **Unpair**: ends the connection.

## Right-click menu
Add your own commands to the menu of the results, up to 10.
- WARNING! These commands run other programs on your files. CenterSearch cannot undo what they do.
- **Name**: what the menu shows.
- **Program**: the program or script to run. Paste its full path or choose it with **Browse…**. A short name, such as `ffmpeg`, is looked up and replaced by its full path.
- **Runs**: **Once for each file** starts the program for every selected file, one after another. **Once with all files** starts it once and gives it all of them.
- **Command**: the line the program is started with. `[full path]` in it stands for the selected file. Type before and after it whatever the program needs, such as `-i [full path] -p`.
- **Put in**: click where you want it in the line, then click what goes there: the full path, the file name, the name without extension or the folder. Each can be used as often as you like. **A folder…** and **Another file…** put in one of your own, such as the folder for the results.
- `[list file]`, with **Once with all files**, is a text file with the paths of all selected files, one per line.
- **Enclosed**: what goes around each file: `"File"`, `'File'`, `(File)`, `[File]`, `{File}` or your own.
- **Separator**, with **Once with all files**: what goes between the files: a space, a comma, a semicolon or your own.
- **Result**: the exact line that runs, with made-up file names.
- Names with spaces need no quotes from you. Only text you type yourself does, when it has a space: `-title "My Song"`.
- **Add program**: up to five programs run one after another. Each starts when the one before it is done with all files. If one fails, the rest do not run and you see which one it was.
- **Show console window**: shows the output of the programs.
[windows] - A script other than `.bat` or `.cmd` needs the program that runs it. For `.ps1`: choose `powershell` as the program, with the command `-ExecutionPolicy Bypass -File C:\Tools\script.ps1 [full path]`. Without `-ExecutionPolicy Bypass` Windows may refuse to run it.
- An example that turns a video into an MP3: choose `ffmpeg` as the program, with the command `-i [full path] [full path].mp3`.

## About
- **Check now**: asks GitHub for the number of the latest version. Nothing about you or your files is sent.
- **Check for updates when CenterSearch starts**: does the same by itself and tells you above the results when there is a newer version. Off unless you turn it on.
- **Installation**: whether CenterSearch is installed with administrator rights or with user rights. To change it, run the installer again. See **Installation**.
- **Your data**: where the index, the stored text, the log and your settings are kept.
- **Built with**: the projects CenterSearch is made of.

# More
## Installation
CenterSearch is installed for your account only. Every user of this computer can install their own, with an index, settings and paired computers of their own.
- **With administrator rights**: finds all files on all drives by name, including other users' files. Starts with the computer, so paired computers can search it even when nobody is signed in.
- **With user rights**: finds only the files your account can open. Runs only while you are signed in, so paired computers can search it only then.
- With both, what is in a file is read only when your account may open it.
- To change the choice, run the installer again. That deletes the index and its settings, and everything is indexed again. Saved searches, history and commands stay.

## Default ignore list
On a drive that is indexed as a whole, these are left out, with everything in them. `<account>` is every account's folder, `*` any ending of a name.
[windows] - At the top of every drive: `$Recycle.Bin`, `System Volume Information`, `pagefile.sys`, `hiberfil.sys`, `swapfile.sys`
[windows] - In any folder of every drive: `node_modules` and `__pycache__` (files that programming tools make again by themselves), and what is inside `.git`
[windows] - Temporary files: `C:\Windows\Temp`, `C:\Users\<account>\AppData\Local\Temp`
[windows] - Windows' own files: `C:\Windows\WinSxS`, `C:\Windows\SoftwareDistribution`, `C:\Windows\Installer`, `C:\Windows\Prefetch`, `C:\Program Files\WindowsApps`, `C:\ProgramData\Package Cache`, `C:\$WinREAgent`, `C:\Recovery`, `C:\Windows.old`
[windows] - Crash reports: `C:\Windows\Minidump`, `C:\Windows\LiveKernelReports`, `C:\Windows\MEMORY.DMP`, `C:\ProgramData\Microsoft\Windows\WER`, `C:\Users\<account>\AppData\Local\Microsoft\Windows\WER`, `C:\Users\<account>\AppData\Local\CrashDumps`
[windows] - Thumbnails: `C:\Users\<account>\AppData\Local\Microsoft\Windows\Explorer\thumbcache_*`, `C:\Users\<account>\AppData\Local\Microsoft\Windows\Explorer\iconcache_*`
[windows] - Graphics drivers: `C:\Users\<account>\AppData\Local\D3DSCache`, `C:\ProgramData\NVIDIA Corporation\NV_Cache`, `C:\Users\<account>\AppData\Local\NVIDIA\DXCache`, `C:\Users\<account>\AppData\Local\NVIDIA\GLCache`, `C:\Users\<account>\AppData\LocalLow\NVIDIA\PerDriverVersion\DXCache`, `C:\Users\<account>\AppData\LocalLow\NVIDIA\PerDriverVersion\GLCache`, `C:\Users\<account>\AppData\Local\AMD\DxCache`, `C:\Users\<account>\AppData\Local\AMD\DxcCache`, `C:\Users\<account>\AppData\Local\AMD\Dx9Cache`, `C:\Users\<account>\AppData\Local\AMD\GLCache`, `C:\Users\<account>\AppData\Local\AMD\OglCache`, `C:\Users\<account>\AppData\Local\AMD\VkCache`, `C:\Users\<account>\AppData\LocalLow\AMD\DxCache`, `C:\Users\<account>\AppData\LocalLow\AMD\DxcCache`, `C:\Users\<account>\AppData\Local\Intel\ShaderCache`, `C:\Users\<account>\AppData\LocalLow\Intel\ShaderCache`
[windows] - Windows' internet cache and Firefox: `C:\Users\<account>\AppData\Local\Microsoft\Windows\INetCache`, `C:\Users\<account>\AppData\Local\Mozilla\Firefox\Profiles\<profile>\cache2`, `C:\Users\<account>\AppData\Local\Mozilla\Firefox\Profiles\<profile>\startupCache`
[windows] - Other browsers, in `C:\Users\<account>\AppData\Local\Google\Chrome\User Data`, `C:\Users\<account>\AppData\Local\Microsoft\Edge\User Data`, `C:\Users\<account>\AppData\Local\BraveSoftware\Brave-Browser\User Data`, `C:\Users\<account>\AppData\Local\Vivaldi\User Data`, `C:\Users\<account>\AppData\Local\Chromium\User Data` and `C:\Users\<account>\AppData\Local\Opera Software`: the folders `ShaderCache`, `GrShaderCache` and `GraphiteDawnCache`, and in every profile `Cache`, `Code Cache`, `GPUCache`, `DawnCache`, `DawnGraphiteCache`, `DawnWebGPUCache`, `Service Worker\CacheStorage` and `Service Worker\ScriptCache`
[windows] - `C:` stands for the drive Windows is on.
[linux] - Temporary files: `/tmp`, `/var/tmp`
[linux] - Caches: `/var/cache`, `/home/<account>/.cache`, `/root/.cache`
[linux] - The bin: `/home/<account>/.local/share/Trash`, `/root/.local/share/Trash`
[linux] - A drive that has none of these folders shows no tick.
- To index them on one drive, untick **Default ignore list** below it under Settings > Indexing. The drive is then read again.
- To index only one of these folders, add it with **Add folder…**. Folders you add, also network folders, have no default ignore list: everything in them is indexed.

## Network folders
Add one under Settings > Indexing > **Add network folder…** by its path, such as `\\server\share\folder`.
- It is opened first, and added only if that works. Otherwise you see why.
[windows] - If it needs a username and password, Windows asks for them. Tick its box to stay signed in after a restart.
[linux] - If it needs a username and password, you are asked for them. With **Remember** the password is kept, encrypted.
[linux] - A network drive that is already mounted can be added by its path, such as `/mnt/share`.
[linux] - Changes made by others are noticed at the next scan, every 15 minutes unless you set another time.
- **Sign-in needed** means the password is missing or was changed. Click **Sign in…**.
- **Not reachable** means the server or the network is off. The folder is tried again by itself.

## Text in documents
The Documents plugin reads the text in your documents, so you can search for it.
- Open Settings > Plugins, set up **Encryption**, then turn on **Documents**.
- It reads PDF, Word, Excel, PowerPoint, OpenDocument, RTF, EPUB, HTML, TXT, Markdown and CSV files. Other text files, such as logs, are read once you add their endings in its settings.
- Of a PDF it reads the text, not scanned pages. With **OCR** on, OCR reads your PDFs, scanned pages included.
- Files up to 256 MB are read, and from each up to 10 MB of text, of a PDF up to 2,000 pages. The plugin's row says how many files have more.
- A changed file is read again once it stays unchanged for a minute.
- To search only in the text of documents, use `doctext:`. See **Text in files**.

## Text recognition (OCR)
The OCR plugin reads the text in photos, scans and PDFs, so you can search for it.
- Open Settings > Plugins, set up **Encryption**, then turn on **OCR**.
- Its row shows how many files are done and how long the rest takes. Files already read can be found at once.
- It reads Latin letters (English and most European languages), Cyrillic, Greek, Chinese, Japanese and Korean.
- It reads JPEG, PNG, WebP, BMP, GIF, TIFF, AVIF, HEIC, camera RAW and PDF files, but no PDF that needs a password.
- Everything happens on this computer. Nothing is sent anywhere.
- To search only in this text, use `ocrtext:`. See **Text in files**.

## Password and encryption
The text read from your files is stored encrypted on this computer. File names in the index are not.
- You protect it with a password, a key file, or both. A password has at least 8 characters.
- With a password it unlocks by itself when CenterSearch starts.
- **Ask for the password every time the service starts**: the password is not saved. Text search stays locked until you enter it every time.
- While it is locked, files are found by name only, and a message under the search box asks for the password.
- **Lock now** locks it at once.
- Without the password or key file the stored text cannot be opened. Keep a copy of the key file. If either is lost, delete the stored text and set up encryption again; your files are then read again.

## Paired computers
Search the files of your other computers on the same local network.
- On both computers turn on **Share search with paired computers** under Settings > Network.
- On the first, click **Show pairing code**. It is valid for two minutes.
- On the second, click **Pair…** beside the first one's name and type the code.
- The results of all paired computers appear in one table below your own, with the computer in the last column. A computer that is off or finds nothing is not shown.
- To open or copy their files, turn on **Allow copying files** for this computer in Settings > Network on the computer that has the files.
- **Copy to folder…** in the right-click menu copies the selected files. A file with the same name is never replaced: the copy gets a number.
- **Open** and a double-click open a read-only copy. It is deleted when the CenterSearch service starts again, so use **Copy to folder…** for a file you want to keep or change. Programs and scripts can only be copied.
- A paired computer can preview every image, PDF, video, music and text file indexed on this one. Of a video it gets one picture, of music the cover and the tags, not the file itself. Pair only computers you trust.
- The text read by plugins is searched there only after you enter that computer's password, key file, or both, under **Unlock text search…**.

## Solving problems
### A file is not found
- Check under Settings > Indexing that its drive or folder is listed and its status has no error.
- It may be a temporary or system file: see **Default ignore list**.
- Try fewer words, without filters.
- The drive may be disconnected: turn on **Show files on disconnected drives** under Settings > Search.
- In names accents count: `recu` does not find "Reçu".
### Text in a file is not found
- Check under Settings > Plugins that **Documents** or **OCR** is on and has finished reading.
- When the search window says that text is locked, type the password there.
- The file may be left out by **Excluded folders** or **Exclude from plugins** under Settings > Indexing.
### A video or music is not played
- The preview says whether the file is damaged or in a format that is not supported.
- Videos and music of a paired computer are not played.
- MIDI files hold notes and no sound, and are not played.
- When there is no sound, check the volume below the picture and the sound device your system uses.
### A filter does nothing or shows an error
- Write no space after the colon: `size:>10mb`.
- Put paths with spaces in quotes.
- The message in place of the results names the word that could not be read, and why.
### Which files could a plugin not read
- The log names each file with its full path and the reason. It also holds what happened to your drives and folders, but no text from files and no searches.
[windows] - It is `C:\Users\<account>\AppData\Local\CenterSearch\logs\service.log`.
[linux] - It is `~/.local/state/centersearch/service.log`.
- Only your account and administrators can read it.
### The window says that the CenterSearch service is not running
- The CenterSearch service is not running or was not updated together with the window. Restart the computer; if that does not help, install CenterSearch again.
