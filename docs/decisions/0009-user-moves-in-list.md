# 0009 — The user may move, rename and paste files in the list; the agent never does

Status: **Accepted** (owner, 2026-12-13, #161). Supersedes the "copy, never move" scope of
0004 for the user's own actions in the file list; 0004 still holds for pack Apply and undo.

## Context
ADR 0004 kept every file operation to copies, and said moving files "would need its own
decision". To be a useful document manager, the file list should work like a code editor's
file tree (Zed's project panel): drag a file to a folder, copy or cut and paste it, rename it.

## Decision
- **The user, in the list:** drag to another folder moves the file; ⌘C then ⌘V copies it;
  ⌘X then ⌘V moves it; Enter renames it in place. Files only, no folders, for now.
- **The agent, its tools and pack Apply never move, rename or delete.** No tool does it,
  and Apply still only copies (0004).
- **Same safety rules as Apply:**
  - Only inside folders the user added; a file or target outside them is refused.
  - Never overwrite: a name clash gets a suffix (`passport-2.pdf`).
  - A move is one atomic rename that refuses to replace a file (macOS `renamex_np` with
    `RENAME_EXCL`), so the file keeps its inode and the bytes are never copied. A move to
    another disk, or on a disk without that rename (some exFAT or network disks), is
    refused with a plain message; copy it instead.
  - Every move, rename and copy is written to the operations log, with its hash, device
    and inode.
  - ⌘Z undoes the newest action, Apply or list. Undo puts a moved file back, or removes a
    copy, only if it is still the same file with the same hash and still inside an added
    folder. Otherwise it keeps the file and says why. Removing a folder drops the ⌘Z steps
    that touch it.
- **The index follows the file; a moved Apply copy is the user's.** After a move or rename
  the index row takes the new path, so its type and dates stay. A copy Apply made that the
  user then moves or renames is marked as theirs, and undoing that Apply keeps it and says
  so. Undoing the user's move gives it back to the Apply. A moved source keeps being
  followed, so the Apply's undo still sees it and does not keep its copies as orphans.
- No file names or paths go to telemetry.

## Consequences
- The user's folders can now change through the app, but only on the user's own action,
  and each change can be undone.
- Undo of an Apply leaves a copy the user has since moved or renamed.
- If the app stops between the rename and the log write, the file sits at its new name
  while the log names the old one; undo then reports it gone and keeps it.
- Moves across disks and folder moves are not covered yet. The right-click menu (#159)
  runs the same actions. ⌘C also puts the files on the macOS pasteboard for Finder and
  Mail, but ⌘V in the list pastes only what was picked in the list, not files from Finder.

## Later: files dropped from Finder (#136)
PDFs and photos can be dragged from Finder onto a folder in the list, or onto a file for its
folder. Anywhere else on the list they go into the selected line's folder, or the first one
(#166). They are copied, never moved, by the same rules, and ⌘Z removes the copy. This is the
one case where a source may be outside the added folders: the user picked it by hand. The
target must still be inside one. The copy is then found and labelled like any new file.

## Later: copies cut short, and what is never deleted (#146, #153)
This holds for copies in the list, and for pack Apply and its undo, which run the same code.

The rule for every step below: when it is not certain that a file is ours, it stays, and the
user is told.

- **Hidden first.** A copy is written under a hidden name (`.doc-packer-….part`) that the
  index skips. Once all its bytes are on the disk it gets its real name, with the rename that
  never replaces a file. The hidden path is logged before the file exists.
- **Log, then name.** The log row is written before the rename and saved after it, so a wait
  for another app's re-index happens while the copy is still hidden. If saving fails, the
  rename is taken back only if the file has the same inode, size and date.
- **exFAT and FAT** have no such rename, so the finished copy is copied once more to its real
  name. That takes as long again and needs room for both. Until it is done the name is marked
  half-written in the log and the index skips it. These disks give a new file the inode of a
  deleted one, so a half-written file is removed only if every byte in it is also at the
  start of the hidden copy.
- **At the next start** the app removes what a quit left, if its path is in the log, it is
  inside an added folder and no running app is still writing it. Pack Apply may copy into any
  folder the user picks, so its own leftover is also removed outside the added folders, but
  only directly in the exact folder that Apply was told to copy into. Nothing else there is
  opened or listed, and a folder since swapped for a link is not ours (#153).
- **Never the last copy.** That clean-up removes a file only while the original still holds the
  same bytes. If the original is gone, changed or can't be read, everything stays, and each
  start says so in the footer; its hover text says where the hidden file is and how to keep it.
- **Undo of a copy** reads the original first and the copy last. Right before it deletes, both
  must still have the inode, size and date they had when they were checked. If the original's
  path now leads to the copy itself, the copy is kept.
- **An original or a copy that can't be read right now** (its drive is ejected, or no
  permission) keeps its ⌘Z step. Older steps wait for it until the user moves the copy to the
  Trash or restarts the app.
- **A disk with another number.** macOS can give a disk a new device number when it is
  reconnected, and maybe after a restart. If only that differs, the file may still be another one, so undo never deletes
  or moves it, says so, and keeps the step.

Known limits:
- A hidden leftover stays for good if its folder was moved or renamed during the copy, if the
  folder does not allow deleting, or if its disk has no file locks. It is never listed.
- If the app stops between the rename and saving the log, the complete copy is there but not
  logged, so ⌘Z can't remove it.
- On exFAT and FAT, a quit in the moment between making the file and marking it half-written
  leaves a file of at most one byte. A quit after the second write but before the log is saved
  leaves a whole copy that undo doesn't know. A cut-off file whose folder was then renamed is listed.
- Only the app cleans up, not `docpack`. What a stopped `docpack apply` left goes at the app's
  next start, if both use the same database (they do by default).

## Later: a pack exported as one PDF (#113)
The export writes and removes its PDF with the same code. Six things differ:

- **Many originals.** The log holds the path and hash of every document in the PDF. Undo and the
  clean-up at start remove the PDF only while all of them still hold the same bytes.
- **Never in the index.** The PDF's hash is logged before the file exists. So even a whole PDF
  that a quit left unlogged is not listed, labelled or sent to the model. An index run that finds
  the PDF changed, such as signed, remembers its new hash too. One that finds it gone stops
  leaving out that path, so the user can save a document of their own there.
  Known limit: what happens between two index runs is not seen. A PDF signed and renamed in that
  time is indexed, and a document saved over the PDF in that time is taken for the PDF.
- **Pages are drawn, not joined.** Joining PDFs mixed up the ticks of forms with the same field
  names, and a damaged note could close the app. A drawn page has no fields, notes or links left.
  A page that would look different leaves its whole document out, and it is named.
- **Unclear answers are left out.** A form box has a value and a look. PDFKit draws the value and
  other apps show the look, so a form where a tick or a text disagrees is left out and named.
  Texts are compared as a person would, so formatted amounts and dates agree.
- **Only the picture of a photo.** macOS copies a JPEG into the PDF with the place, the phone, the
  author and comments. These are removed from the finished PDF; the picture itself is not changed.
- **No comment windows.** They may be private, and printing leaves them out too.
