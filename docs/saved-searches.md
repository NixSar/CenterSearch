# Saved searches

A saved search is a search term you keep, with a keyword if you
like. With a keyword, `name:` in the search box stands for the whole
saved search.

## Saving

- Type a search, then click the star beside the search box. Give it a
  keyword, or leave the keyword empty, and click Save. A filled star means
  the search is saved; a click then opens it for editing.
- A search from the [history](history.md) is saved by a right-click on it.
- A keyword is 1 to 32 characters in any alphabet, such as `reçus` or
  `письма`. It can't contain a space, `:`, `|`, `"` or invisible
  characters, or start with `!`. Upper and lower case are the same:
  `Music:` and `music:` are one keyword. Accents count: `reçus:` and
  `recus:` are two. The names of the
  filters (`audio`, `size`, `in` and the others in
  [Searching](search.md)) cannot be keywords, and two saved searches
  cannot share one.
- A saved search is 1 to 4,096 characters and at most 4 KB (letters such
  as `é` take more than one byte). You can keep up to 500.
- The bookmark beside the search box lists them. Choosing one puts its keyword in the search box,
  or its whole text when it has no keyword, with the cursor at the end so
  you can type more.

## Using a keyword

Say `music` is saved as `audio:|video: in:"D:\Music"`.

| You type | It finds |
|---|---|
| `music:` | what the saved search finds |
| `!music:` | everything the saved search does not find |
| `music:\|video:` | what the saved search finds, or video files |
| `music: enya` | what the saved search finds that also has `enya` in the name |
| `music:enya` | the same as `music: enya` |
| `!music:enya` | what the saved search does not find, with `enya` in the name |
| `"music:"` | names holding the text `music:` (quotes make it plain text) |
| `mu"sic:"` | the same: a quote before the colon makes it plain text |

A keyword always counts as one unit: what it finds as a whole is joined with
the rest of the search, never its words one by one. When the saved search holds
`content:`, `doctext:` or `ocrtext:`, the words beside its keyword are looked
for in the text only too. It works where a word or a `|` alternative starts,
after an optional `!`. A `name:` that is no saved search's keyword is searched
as plain text.

While the search box holds a keyword, the line under it shows what each
keyword stands for.

## Saved searches inside saved searches

A saved search can use other keywords: `musicvideo` saved as
`music: video2:` finds what both find.

- It keeps the keywords, not what they stood for, so a change to
  `music` changes what `musicvideo` finds.
- A saved search that leads back to itself, directly or through others,
  is refused when saving, with the chain shown: `music: > a: > music:`.
- At most 16 saved searches inside one another, 64 in one search, and 16 KB of
  saved text in one search, counting a saved search each time it is used. Past
  that the search is not run, and a message in place of the results says why.

## Settings > Search > Saved searches

A list of every saved search with its keyword and its text. "Edit…" opens
one: its keyword, its text and what it remembers; "Save" keeps the change.
"Remove" takes it out. Each one shows the keywords it uses.

- Renaming a keyword renames it in every saved search that uses it.
- Removing a saved search that others use asks first, naming them
  ("music: is used by musicvideo. Remove it anyway?"). Those that used
  it stay, with a warning: the removed `music:` is then searched as plain
  text. Saving a search with that keyword again, or taking the keyword out
  of their text, mends them.
- Emptying the keyword of a saved search that others use asks first in
  the same way.

## Sort and columns

A saved search can keep the sort and the column widths last used with it:
"Remember" with "Columns" and "Sorting" when you edit it.

- "New saved searches remember columns and sorting" is what a
  newly saved search starts with.
- Whatever you set while a saved search's keyword is in the box, with
  more typed after it or not, is kept for it and shown the next time you
  use it.
- When a search holds several keywords, the first one in the box gives
  the sort and columns, and only its values are kept. A saved
  search made of others has values of its own.
- When the keyword leaves the box, the sort and columns stay as they are.

## Where they are kept

In `searches.toml` in your settings folder: `%APPDATA%\CenterSearch` on
Windows, `~/.config/centersearch` on Linux, next to `window.toml`. The file
is written whole and then put in place, so a crash never leaves half a
file. A file that cannot be read is kept as `searches.toml.bad`, the list
starts empty, and Settings > Search says so. A file that is there
but cannot be opened is left as it is and not written until CenterSearch
starts again.
