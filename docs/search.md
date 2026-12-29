# Searching

What you type in the search box is the search term. An entry is one file
or one folder; its name is its own name; its parent path is the path of
the folder that holds it; its full path is the parent path plus the name.

## Words and operators

- Words separated by spaces must all match, in any order, anywhere in the
  name. Upper and lower case match each other. Accents count: `reçu` does
  not find "Recu".
- Names and words can be in any alphabet. A letter and its accent are the
  same whether a name holds them as one character or as two, as names made
  on a Mac do.
- `jpg|png`: either word. `|` binds tighter than a space, so
  `photo jpg|png` means photo, and jpg or png.
- `!draft`: entries without that word.
- `*` and `?` are wildcards. A word with a wildcard must match the whole
  name, or the whole full path when it holds `\` or `/`: `*.pdf`,
  `notes_????.txt`, `*\docs\*.pdf`.
- A word holding `\` or `/` is matched against the full path instead of
  the name: `tax\2026`. On Windows `/` means `\`.
- Quotes keep spaces in a word: `"annual report"`. A word with any part
  in quotes has no wildcards: `"a*b"` and `path:"C:\My Files\"*.pdf`
  search for a `*` as typed.
- A word that starts with a quote is plain text, never a filter:
  `"!important"` and `"in:box"` search for exactly that text, and
  `!"in:box"` for names without it. Quotes later in a word, as in
  `in:"C:\My Files"`, keep the filter.
- A quote left open runs to the end of the search term. Empty quotes,
  `""`, add nothing.
- A word with a colon that is not a filter, such as `12:30`, is searched
  as plain text, unless it is the keyword of a saved search: see
  [Saved searches](saved-searches.md).

A search that takes longer than 30 seconds is stopped, and the window says
so.

Searches made before are listed and completed as you type:
[Search history](history.md).

## Text in files

A file is found by its name or by the text a plugin read from it, such as
the Documents plugin and the OCR plugin ([Plugins](plugins.md)). Both are in
the one result list: files found by name first, then files found only by
their text. Those show the matching line under their name, with the matched
words in bold.

- Plain words are looked for separately, anywhere in the text. Upper and
  lower case match each other and accents are ignored: `recu` finds
  "Reçu". Spaces, `|` and `!` mean the same as for names:
  `invoice 2048` finds text with both words, `invoice|bill` with either,
  `invoice !draft` with invoice and without draft.
- Quotes find an exact phrase, with accents as typed:
  `"invoice number 2048"`. A line break or several spaces between its
  words still count as the space.
- `case:` makes upper and lower case count: `case:"reçu"` finds only
  "reçu", not "Reçu" or "recu".
- Filters limit files found by their text as they limit files found by
  name: `invoice ext:pdf`.
- Words with wildcards, path words and `regex:` are asked of the name only. So
  is a word joined to one of these or to a filter by `|`: `invoice|ext:pdf`
  finds "invoice" in names only.

The name is asked the whole search term, and the text the same; a file is
found when either says yes. Files found by name show at once; files
found by their text follow as soon as the text was searched.
A letter stored as two characters, the letter and its accent, counts as
the one letter it shows. While the stored text is locked, files are found
by name only, and the window says so under the search box and asks for the
password.

`content:` looks in the text only, not in names:

- `content:invoice` finds files with "invoice" in their text.
- With `content:` in a search, all its plain words, quoted text and `case:`
  words are looked for in the text only: `content:invoice 2048` finds text
  with both, `content:invoice|bill` text with either.
- `content:"invoice 2048"` finds the exact phrase with accents as typed;
  `content: case:"Reçu"` also counts upper and lower case.
- `invoice !content:draft` leaves out files with "draft" in their text.
- `content:` alone lists every file that text was read from.
- Other filters limit it as usual: `content:invoice ext:pdf`. Text after
  `file:` is still looked for in the name: `file:report content:invoice`.
- It takes no wildcards.

Two filters work the same, but their word is looked for in a part of the text
only:

- `doctext:` in the text of documents: PDF, Office, OpenDocument, RTF, EPUB,
  web and text files, never images.
- `ocrtext:` in text read by OCR: photos, scans, and PDFs while the OCR
  plugin is on. Such a PDF is found by both.

`doc:` is another filter: it asks for the kind of file and looks at names.
`doc:invoice` finds documents with "invoice" in the name.

The results of a search with one of these three filters appear once the text was
searched. While the stored text is locked, such a search finds nothing.

## Filters

A filter is a filter keyword, a colon and a value. Filter keywords can be
typed in any case. `!` before a filter excludes what it matches.

| Filter | What it matches | Example |
|---|---|---|
| `audio:` | files with extension mp3, flac, wav, aac, m4a, ogg, opus, wma, aiff, ape, aif, m4b, mka, wv, mid, midi, mp2 | `audio:` |
| `video:` | files with extension mp4, mkv, avi, mov, wmv, webm, m4v, mpg, mpeg, flv, 3gp, ts, mts, m2ts, vob, ogv, 3g2, mpe, qt | `video:` |
| `photo:` | files with extension jpg, jpeg, png, gif, bmp, tif, tiff, webp, heic, heif, dng, cr2, cr3, nef, arw, orf, rw2, avif, raf, pef, srw, jxl, jfif, svg, ico, psd, jpe | `photo:holiday` |
| `doc:` | files with extension pdf, doc, docx, odt, rtf, txt, md, xls, xlsx, ods, ppt, pptx, odp, epub, csv, markdown, docm, xlsm, pptm, dot, pps | `doc:` |
| `zip:` | files with extension zip, 7z, rar, tar, gz, bz2, xz, zst, cab, iso, tgz, tbz2, txz, zipx | `zip:` |
| `exe:` | files with extension exe, msi, bat, cmd, ps1, com, msix, vbs, sh, appimage, run, deb, rpm | `exe:` |
| `ext:` | files with these extensions, `;` between them | `ext:pdf;docx` |
| `size:` | files by size | `size:>10mb` |
| `dm:` | entries by date modified | `dm:7days` |
| `dc:` | entries by date created | `dc:2025` |
| `attrib:` | entries with all of these attributes: `d` folder, `h` hidden, `s` system | `attrib:h` |
| `file:` | files only | `file:report` |
| `folder:` | folders only | `folder:photos` |
| `content:` | files by the text in them, not by name: see [Text in files](#text-in-files) | `content:invoice` |
| `doctext:` | the same, only in the text of documents | `doctext:invoice` |
| `ocrtext:` | the same, only in text read by OCR from images and PDFs | `ocrtext:invoice` |
| `case:` | text matched with upper and lower case as typed | `case:README` |
| `regex:` | the name matched by a regular expression, never the full path | `regex:^tax_\d+\.pdf$` |
| `path:` | text matched against the full path instead of the name | `path:invoices` |
| `parent:` | entries directly in this folder (their parent path is its full path) | `parent:"C:\tax"` |
| `in:` | entries anywhere below this folder | `in:"C:\tax"` |

Text right after the colon of the six extension groups, `file:` or
`folder:` is searched for as well: `photo:holiday` is photos with
"holiday" in the name. `!folder:tax` excludes folders with "tax" in the
name, and keeps everything else.

`video:` includes `ts`, which is also the extension of TypeScript source
files.

An extension is the part of a name after its last dot, so `ext:tar.gz` is
refused; use `ext:gz`. On Windows `ext:` takes no `*` or `?`, as Windows
names cannot hold them.

`regex:` ignores upper and lower case. A space or `|` ends the pattern
unless the pattern is in quotes, and a pattern cannot hold a `"`.

`parent:` and `in:` take a folder's full path, starting with a drive
(`C:`) or a share (`\\server`) on Windows, or with `/` on Linux, in quotes
when it holds spaces. A path not starting that way is refused, and so,
on Windows, is one holding `*` or `?`. Upper and lower case are ignored, a separator at the end
makes no difference, and on Windows `/` means `\`. Neither matches the
folder itself.

`attrib:` takes only `d`, `h` and `s`: the index holds no other
attributes.

### Sizes

`b`, `kb`, `mb`, `gb`, `tb`, or `k`, `m`, `g`, `t`, in steps of 1,024;
no unit means bytes. Numbers may have a decimal point: `size:1.5kb`
alone is 1,536 bytes up to, not including, 2,560.

- `size:5mb` alone: 5 MB up to, not including, 6 MB. `size:500` alone:
  exactly 500 bytes.
- After a sign or in a range, a size is that exact number of bytes:
  `size:>10mb` is more than 10,485,760 bytes, `size:<=1kb` is at most
  1,024 bytes, and `size:1mb..5mb` is from 1,048,576 to 5,242,880 bytes,
  both included. So a file of 5.5 MB matches `size:5mb` and `size:>5mb`,
  and not `size:1mb..5mb`.

Folders have no size and no extension, so `size:`, `ext:` and the
extension groups match files only. With `!` before them they match every
folder too.

### Dates

Dates are local time.

- `today`, `yesterday`.
- `2026`, `2026-11`, `2026-11-05`.
- A month name, `march` or `mar`: the most recent March, this month
  included.
- A weekday name, `monday` or `mon`: the most recent Monday, today
  included.
- An age, `7days`: from 7 days ago on. A file dated in the future matches
  too. Units: years, months, weeks, days, hours, minutes, seconds, with or
  without the s. Months and years go back by the calendar; a day past the
  end of the month lands on its last day.
- Before a day, month or year, `>` means after its end, `<` before its
  start, and `>=` and `<=` include it: `dm:>=2026-06`. Before an age they
  compare with that moment: `dm:<30days` is older than 30 days.
- A range `A..B` of any two of the above, without signs:
  `dm:2026-01..march`, `dm:30days..7days`. The whole of B is included. A
  must start before B ends: `dm:7days..30days` is refused, and so is
  `dm:december..march` in January, because March then means last year's.
- An entry whose date is not known, as some file systems keep none, matches
  no `dm:` or `dc:`, and is listed when `!` is before the filter.

Each day, month and year boundary, and each age in months and years, uses
the local time offset in force at that moment, by the computer's time
zone rules: in winter, `dm:2026-07` starts at 00:00 on 1 July summer
time, the same local time the results list shows. Where the clock is put
forward over midnight, so that midnight never happens, the day starts when
the clock jumps; where it is put back and midnight happens twice, the day
starts at the first. Ages in seconds, minutes, hours, days and weeks are
counted back from now.
