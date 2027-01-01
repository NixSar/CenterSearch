# Paired computers

CenterSearch can search the file names of other computers on the same local
network that also run CenterSearch, and answer their searches. It is off
until you turn it on, on each computer.

## Turning it on

Settings > Network > "Share search with paired computers".

While it is off, CenterSearch listens on no network port, does not announce
itself and asks no one. Turned on, the service:

- announces this computer on the local network under its host name with your
  account's name, and lists the other computers that announce themselves. It
  also asks the whole network for them, about once a minute;
- listens on a TCP port: the first free one from 47470 on, since every user of a
  computer has a CenterSearch of their own (`peer_port` in `service.toml` keeps
  it, and can set another; when it is taken at the start, the first free one
  takes its place). When it cannot start, the reason is shown and it is tried
  again every 30 seconds;
- answers only computers that are paired with this one, and only from
  addresses on the local network. Anything else gets no answer.

Windows' firewall keeps other computers out until an administrator allows it
once. Installed with administrator rights, that is done with the installation;
with user rights, Settings > Network has the button "Allow in Windows
Firewall", which an administrator must confirm. Two rules are added, for your
own CenterSearch only, and are removed with it. They replace any other rule for
incoming connections to it, such as those with which Windows blocks it by itself.
They work whether Windows calls
your network public or private, and let in only computers on the networks this
computer is itself connected to. On Linux, if a firewall is in use, allow for
the local network in it the TCP port above, the UDP port with the same number and
UDP port 5353.

Installed with administrator rights, CenterSearch starts with the computer and
answers paired computers also when nobody is signed in. Installed with user
rights, it answers while you are signed in.

## The list

Settings > Network shows "This computer" with its name, "Paired computers",
and "Other computers on your network", which are not asked and get no
answer. A paired computer has its state:

- "Connected": it was reached and has this computer paired. It is asked on every
  search while "Include in search" is on.
- "Offline": it is off, not on this network, or not sharing.
- "Unpaired": it removed this pairing. Unpair it here, then pair again.
- "Not answering": it is on, but cannot be reached. Its firewall may be blocking
  CenterSearch.
- "Pair again": CenterSearch was reinstalled there and has a new key. Unpair it
  here, then pair again.
- "Different version": install the same CenterSearch version on both computers.
  Other computers on your network can show this too, in place of "Pair…".
- "File names only" or "File names and text": what a search finds there.

The state is checked when a computer appears, when it does not answer, and once a
minute. A computer that gets another name stays paired, and is listed here under
the name it had.

Two numbers above the list: "Maximum paired computers" (10, from 1 to 32) and
"Maximum results per computer" (50, from 10 to 1,000). When the most are paired,
no code is shown and a further pairing is refused on both computers. Computers
already paired stay when the number is lowered.

"Unpair" forgets a computer's key: it is no longer asked and no longer
answered. Paired computers are kept in `peers.toml` in the service's data
folder, this computer's key in `peer.key` beside it. Only your account and
administrators can read that folder.

## Pairing

Two computers are paired once, with a code, from Settings > Network on
both. Both need "Share search with paired computers" turned on.

1. On the first computer choose "Show pairing code". It shows 8 digits
   (`1234-5678`) for two minutes.
2. On the second computer choose "Pair…" next to the first computer's name,
   type the code and choose "Pair".
3. Both now list the other under "Paired computers". From then on each asks the other
   on every search and answers it.

A code takes three attempts. After a wrong code both computers say that
it did not match, and the code stays; type it again. The third wrong
attempt ends the code, as does a pairing that works: choose "Show pairing
code" again for a new one. A code that has ended, or whose two minutes
are over, is refused the same way. The computer that shows no code answers
no pairing at all. Any computer on the network can use up a code's
attempts, so a code that "did not match" without your typing one is a
sign of that.

A computer is not paired under a name that another paired computer holds:
the computer that holds the name says "A computer named … is already
paired. Unpair it, then pair again." Where the code was typed it says "The other
computer still has this one paired. Unpair it there, then pair again."

The code never crosses the network. Both computers work out a key from it
(CPace on ristretto255 with SHA-512) and then prove that key to each other
(Noise XXpsk3), which is also where each learns the other's own key. A
computer that only listens, or that takes one side's place without the
code, learns nothing it could try codes against later: each guess needs a
connection of its own, and each code takes three. The part of the service
that pairs wipes its copy of the code, its random numbers and the key
made from them from memory after use. The code as Settings shows it and
as you type it is not wiped.

## Results

A search asks every included paired computer that is online, beside this
computer's own index. The rows of all of them come in one table below the
results, with the columns Name, Type, Path, Size, Date modified, Date created
and Computer. Its order and column widths are its own. A sort by any other
column asks the computers again; one by computer orders the rows that are there.
The line above the table says how many rows are shown of how many were found. A
computer that finds nothing, is off or does not answer within 3 seconds is not
shown.

Right-click a row for "Open", "Copy", "Copy to folder…", "Copy name" and "Copy
full path"; the first three are described under "Opening and copying files".
With the preview pane on, click an image, a
PDF, a video, music, a text file or a document to see it: the other computer
draws the page, or reads the text, and sends it over the encrypted connection.
The text of Office, OpenDocument, RTF and EPUB files is the stored one: it is
sent only after that computer gave this one's password or key file. Of a video
it sends one picture, the length and the size, of music the cover, the length
and what the file says of it; neither can be played from here. A paired
computer can so see what is in the indexed images, PDFs, text files, videos and
music on this one, not only their names. This includes text files that hold
passwords or keys. Only files your account may open are shown.
CenterSearch's own data, settings and logs, the
window's history, saved searches, actions and settings, and the key file are
never sent. What the text matched is marked only after that computer gave this
one's password or key file. Everything between two computers needs the same
version of CenterSearch on both.

What another computer is sent: the search text with its filters, the saved
searches the text uses, and the sort order; for a preview the path of the file,
the page and the search text; for a copy the paths of the files and folders; and for "Unlock text search…" the password, a
hash of the key file, or both. What a search sends back: names, folders, sizes
and dates of the rows found, from sources that are online. Everything travels
encrypted between the two computers' keys (Noise IK, X25519,
ChaCha20-Poly1305). Nothing goes outside the local network.

A paired computer finds files here by their text only after it gave this
computer's password, key file, or both, whichever protects the stored text: on
that computer, Settings > Network > "Unlock text search…" beside this
computer's name. Until then it gets files found by name only, and nothing of
the text: no row, no file name, no line. What it gave is checked here, kept in
memory only, and gone when this service restarts, when the protection changes,
and when the computer is unpaired. It counts for that computer's key, not for
its name. A wrong one is refused and the next try waits a second; each further
wrong one doubles the wait, up to 64 seconds. One is checked at a time for each
computer. The text is searched for at most 2 seconds; a search that takes
longer is answered with files found by name only. A search with `content:`,
`doctext:` or `ocrtext:` finds nothing there in both cases.

Every search asks the computers again, so their rows follow the filters and
the order, and a computer that was unpaired or not included is gone from the
next search.

## Opening and copying files

A paired computer gets files from this one only while "Allow opening and copying
files" is on for it in Settings > Network here. It is off until you turn it on.
It is checked for every piece that is sent, so turning it off, or unpairing,
ends a copy that is running.

- Files in the index are given, and folders in the index with everything in
  them, also what the index leaves out. Only what CenterSearch may open is
  given: nothing reached through a link, nothing on another drive mounted in the
  folder, no file stored only in the cloud, and none of CenterSearch's own files.
- Ctrl+C and Ctrl+V, or dragging, copy files and folders into a folder of your
  file manager, which shows the progress. Nothing is fetched before you paste or
  drop. They are only copied, never moved. On Linux this needs the package
  `fuse3`. What was copied with Ctrl+C can be pasted until you quit
  CenterSearch.
- "Copy to folder…" copies the selected files and folders one after another.
  More can be added while it runs. What fails does not stop the others and is
  listed with the reason. Nothing is replaced: a copy whose name is taken gets a
  number, as in `plan (2).pdf`.
- "Open" and a double-click copy the file into the folder `opened` beside the
  index, read-only, and open it from there. The folder is emptied when the
  service starts. Folders are not opened, and programs and scripts are only
  copied.
- A computer gives up to 4 files at a time to each paired one. Further ones wait
  for their turn.
- A file is sent in pieces of up to 1 MB. "Copy to folder…" and "Open" write it
  under a temporary name, and it gets its own only after its size and SHA-256
  checksum were found right. A file that changes while it is copied is not kept.
- Windows marks copied files as coming from another computer. Files that are
  pasted or dropped there get the time of the copy as their date modified; all
  others keep theirs.
- When the connection drops, the copy waits up to 30 seconds and goes on where it
  was. After Cancel or a failure the unfinished file is deleted.
- The log counts refused copies and gives the reason of the last, without the
  names of files or computers.
