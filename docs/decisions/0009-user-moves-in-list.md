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
folder. They are copied, never moved, by the same rules, and ⌘Z removes the copy. This is the
one case where a source may be outside the added folders: the user picked it by hand. The
target must still be inside one. The copy is then found and labelled like any new file.

## Later: copies cut short (#146)
A copy is written under a hidden name (`.doc-packer-….part`) that the index skips, then gets
its real name with the rename that never replaces a file. That hidden path is logged before
the file exists. At the next start the app removes a leftover only if its path is in that log,
it is inside an added folder and no running app is still writing it. The inode is not
compared: exFAT and FAT disks change it after the first write. Those disks also lack the safe
rename, so there the finished copy is copied once more to its real name. That takes as long
again and briefly needs room for both, and a quit during it can still leave a cut-off file.
