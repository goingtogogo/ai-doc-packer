# 0004 — Copy, never move; hash-checked undo

Status: **Accepted**; scope narrowed by [0009](0009-user-moves-in-list.md) (the user's own
moves and renames in the file list)

## Context
The app touches personal, sometimes irreplaceable documents. A wrong move or delete is far
worse than a cluttered folder.

## Decision
Applying a pack only **copies** files into the target folder, never overwrites (it adds a
suffix on a clash), and logs every created file with its hash, device and inode in the
operations log, in the same step as the file gets its name. Undo deletes only files that apply
created, and only if the file there is still that file (same device and inode) with the same hash.

Undo also keeps a copy whose source is missing or no longer holds the copied bytes: by then the
copy may be the only one left of that document, and deleting it would lose it. A file undo cannot
delete (for example in a read-only folder) is kept and reported, and undo carries on with the
rest; running undo again retries the kept files.

How a file is written, so that quitting never leaves a cut-off document, and what undo checks
before it deletes, are the same as for copies in the file list: see "copies cut short" in
[0009](0009-user-moves-in-list.md).

## Consequences
- Extra disk use; duplicates across folders are accepted.
- Known race, accepted: undo looks at a file's inode, size and date once more, then deletes it,
  in two steps. An edit that lands in the microseconds between them is lost. Closing the gap needs
  OS file locks, and the file is a copy undo has just confirmed matches its untouched source.
- After an undo that kept the user's edited or orphaned copies, the target folder is not empty.
- Folder reorganisation (moving files) is out of MVP scope and would need its own decision.
