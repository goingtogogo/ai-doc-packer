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
  a value is missing, or any other box reads differently than before, nothing is written and the
  user is told.
- **A form that already holds a signature can't be filled in,** as a change would break the
  signature. An empty signature box is fine.
- **Undo never removes a filled copy.** It is the only place that holds what the user typed, also
  when the file is unchanged. When ⌘Z reaches it, nothing is deleted and that step is used up. The
  footer says that the copy was kept and can be deleted in Finder, and names it on hover. The next
  ⌘Z goes on to the step before it.
- **Clean-up at the next start** never deletes a filled copy that may be whole. The log holds the
  hash and size of the finished bytes before the file exists. A hidden file is removed only if it
  is shorter than that and has no end of a PDF (`%%EOF`), or if the same copy is there under its
  real name. Any other one stays, also if the user edited it, and the footer says so, with
  its place on hover.

## Consequences
- The app can now make a document that did not exist before, but only when the user asks.
- The copy is an ordinary file in the user's folder: it is listed and labelled like any other.
  Labelling and the chat read a PDF's printed text, and **typed values are not part of it**, so
  they don't know what was filled in.
- **Text longer than its box** is all in the file, but only the part that fits is seen and printed.
- **Letters outside the form's own font,** such as Chinese ones, are saved, but the copy holds no
  font for them. Another computer may not show them.
- A PDF's scripts never run and its forms are never submitted, so totals a form would work out
  by itself are not worked out.
- Password boxes, signature boxes and read-only boxes stay as they are.
