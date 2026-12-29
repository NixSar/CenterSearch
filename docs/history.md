# Search history

CenterSearch keeps your last 1,000 searches, so you can find and run one
again.

## What is kept

- A search is kept when you use one of its results, or when it stays
  unchanged in the search box for 3 seconds. Half-typed words are not kept.
- A repeated search moves to the top.

## In the search box

- Click in the empty box: the last 10 searches are listed below it. Choose one
  with the mouse, or with the arrow keys and Enter. A click outside, Esc or
  typing closes the list, × removes a search, and "Show all history" opens
  the history pane.
- While you type, the newest search that starts the same way is completed
  in grey. Tab, or → at the end of the text, takes it.
- With no result selected, Up steps back through older searches and Down
  returns to what you had typed. After Enter or any typing, Down goes to
  the results. Up on the first result returns to the search box.

## The history pane

The clock beside the search box, or Ctrl+H, opens and closes it at the left
of the results. Its right edge can be dragged. In a window too small for
both, it takes the place of the preview.

- It lists every kept search by day, the newest first, with its time. "Find
  a search" narrows the list to searches holding what you type.
- A click puts a search in the search box and runs it; the pane stays open.
  The arrow keys and Enter do the same. Esc returns to the search box.
- The star saves a search, × removes it, and "Clear history" removes all,
  after a question.

## Saving a search from the history

Right-click a search, in the pane or under the search box, and choose "Save
search…". For one that is saved already the menu has "Edit saved search…".
See [Saved searches](saved-searches.md).

## Settings

- Settings > Search > Search history: "Keep search history", on in a new
  installation. Turning it off deletes the history, after a question.
  "Clear history" deletes it and goes on keeping new searches.
- Settings > General: "History shortcut", Ctrl+H unless changed.

## Where it is kept

In `history.toml` in your settings folder: `%APPDATA%\CenterSearch` on
Windows, `~/.config/centersearch` on Linux. It is plain text, not encrypted;
each user account has its own. It is not written to the logs and not sent to
paired computers. A file that cannot be read is kept as `history.toml.bad`
until the history is cleared, and Settings > Search says so.
