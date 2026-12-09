# 0004 — Copy, never move; hash-checked undo

Status: **Accepted**

## Context
The app touches personal, sometimes irreplaceable documents. A wrong move or delete is far
worse than a cluttered folder.

## Decision
Applying a pack only **copies** files into the target folder, never overwrites (it adds a
suffix on a clash), and appends every created file with its hash to an operations log. Undo
deletes only files that apply created, and only if their hash still matches the log.

## Consequences
- Extra disk use; duplicates across folders are accepted.
- Folder reorganisation (moving files) is out of MVP scope and would need its own decision.
