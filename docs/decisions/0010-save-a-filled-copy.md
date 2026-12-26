# 0010 — The user may save a filled copy of a form; the original never changes

Status: **Accepted** (owner, 2026-12-25, #111; built in #133). Adds one action to what
[0009](0009-user-moves-in-list.md) lets the user do. 0004 and 0009 still hold.

## Context
The preview column can fill in PDF forms. The filled form has to go somewhere, and until now
the app wrote only copies of files the user already had (0004, 0009). A filled form is a new
document with new bytes, so it needs its own decision.

## Decision
- **The user, in the preview:** "Save a filled copy" writes `form (filled).pdf` next to the
  original. The original is only ever read: it is never opened for writing, renamed or replaced.
- **Only the user.** The agent, its tools and pack Apply never fill in or save a form.
- **Same safety rules as 0009,** and the same code: only inside an added folder, never
  overwrites (a taken name gets a suffix), written under a hidden name first, and logged
  before it gets its real name.
- **What was typed stays in memory** until the user saves. It never goes to the index, the
  chat, logs or telemetry. Leaving a file, closing the window or quitting with unsaved values
  asks first.
- **The copy is checked before it is written.** The app reads the filled PDF back in memory. If
  a value is missing, nothing is written and the user is told.
- **Undo:** ⌘Z removes the filled copy only if it is still the same, unchanged file, inside an
  added folder. The original does not have to be there, as its bytes are different anyway.
- **Clean-up at the next start** never deletes a whole filled copy. The log holds the hash of
  the finished bytes before the file exists. A hidden file with that hash stays, and the footer
  says where it is. Only a cut-off one is removed.

## Consequences
- The app can now make a document that did not exist before, but only when the user asks.
- The copy is an ordinary file in the user's folder: it is found and labelled like any other.
- A PDF's scripts never run and its forms are never submitted, so totals a form would work out
  by itself are not worked out.
- Password boxes, signature boxes and read-only boxes stay as they are.
