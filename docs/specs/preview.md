# Preview column: images and PDFs inside the app

Issue #111. Status: **built**, tickets 1 to 7 (section 11). The owner's answers are in section 12.
Numbers marked "spike" were measured; budgets are targets.

## 1. What we build

A new column between the file list and the chat. It shows the selected file: an image, or a
PDF you can scroll. Moving with `↑/↓` changes the file. Opening it doesn't open or
close the chat.

```
┌ file list ───────┬ preview ──────────────────┬ chat ──────────┐
│ passport.pdf ◀   │ passport.pdf         ⤢  × │                │
│ payslip-10.pdf   │ Passport                  │                │
│ lease.pdf        │                           │                │
│                  │ ┌───────────────────────┐ │                │
│                  │ │        page 1         │ │                │
│                  │ └───────────────────────┘ │                │
│                  │ 1 / 3           −  100% + │                │
└──────────────────┴───────────────────────────┴────────────────┘
```

The first version also has: select and copy text, search inside a file, printing, links, filling
in forms, rotating, and page thumbnails (section 7).

## 2. How files are drawn

**Choice:** our own code turns each page or photo into a bitmap on a background thread.
GPUI draws that bitmap with `img()` as a ready-made `RenderImage`.

- **PDFs: Apple's PDFKit**, through the `objc2-pdf-kit` crate.
- **JPG, PNG, HEIC: Apple's ImageIO.** It reads all three, turns phone photos the right way
  up, and can decode a photo straight to the size we need. `core` already uses the crate.

### PDF options

| Option | Good | Bad | Verdict |
|---|---|---|---|
| **PDFKit** draws a page to a bitmap | Part of macOS. Draws form fields and notes. Fast. | macOS only. A broken PDF is read inside our process. | **Use** |
| CoreGraphics (`CGPDFDocument`), used today for scans | Already in `core`. Same speed. | **Leaves out form fields and annotations** (spike): a filled-in form can look empty. | No |
| `QLThumbnailGenerator` | Any file type, one call | One picture per file, not every page. The system appears to keep its own copy (spike: 152 ms, then 3 ms). | No |
| pdfium | Same on every OS | A large library to ship, sign and update, for an app that is macOS only | No |
| PDFKit's own `PDFView` over our window | Scroll, zoom, text selection for free | A native view on top of GPUI: our menus and tooltips would sit under it | No. We can select, search and print without it (section 7) |

### Image options

| Option | Verdict |
|---|---|
| **ImageIO to a bitmap of the size needed** | **Use** |
| GPUI's `img(path)` | No. It can't read HEIC, always decodes at full size (a 48 MP photo is about 190 MB in memory), and caches by path, so an edited file could show its old picture. |
| GPUI's `surface()` | No. In our GPUI version it takes video-format frames only. |

### Other files

The index only holds PDF, PNG, JPG, JPEG and HEIC, so other types never reach the list. When
there is nothing to draw, the column shows one of three messages:

| Case | The column shows |
|---|---|
| Nothing or a folder selected | "Select a file to preview it" |
| Locked PDF | "This PDF needs a password" and **Open in Quick Look** |
| Broken, empty, moved, deleted, or not downloaded from iCloud; also in the place of one bad page | "Can't show this file" and **Open in Quick Look** |

We never read an iCloud file that isn't on this Mac, as reading it could start a download. We
check this before opening any file, neighbours too.

## 3. Speed

### Budgets

Time runs from the key press to the picture on screen, 95 of 100 tries, in a release build.

| What | Budget |
|---|---|
| Name and info strip change | next frame |
| File already in the cache | next frame |
| PDF with text, page 1 | 50 ms |
| Scanned PDF, page 1, or a photo up to 3 MP | 100 ms |
| 12 MP phone photo (JPG, HEIC) | 200 ms |
| Work on the main thread for one switch | 4 ms |
| Bitmaps kept in memory, pages on screen included | 128 MB |

No budget for huge PNGs: a 48 MP PNG takes about 420 ms to decode whatever we do.

### What the spike measured

Optimised Swift outside the repo, synthetic files only. Open + draw at 720 px wide
(a 360 px column on a Retina screen); photos at 1000 px on the long side. Files were already in the system's file cache.

| File | Median | Slowest of the runs |
|---|---|---|
| Text PDF, page 1 | 3.9 ms | 4.1 ms |
| Scanned PDF, page 1 | 12.8 ms | 13.0 ms |
| 300-page PDF (13 MB), page 1 | 4.8 ms | 5.1 ms |
| 300-page PDF, read every page's size | 7.0 ms | 8.2 ms |
| Select text: first time on a page (4 PDFs, once each) | 2.6 ms | 29.5 ms |
| Select text: each step of a drag | under 0.1 ms | under 0.1 ms |
| Search all of a 300-page PDF, once | 1.0 s | – |
| Page 1 of all 42 corpus PDFs, once each | 3.6 ms | 24.1 ms |
| JPG 2.8 MP / 12 MP / 48 MP | 23 / 20 / 35 ms | 25 / 21 / 36 ms |
| HEIC 2.8 MP / 12 MP / 48 MP | 27 / 69 / 100 ms | 31 / 120 / 120 ms |
| PNG 2 MP / 12 MP / 48 MP | 31 / 125 / 419 ms | 31 / 133 / 470 ms |

- 43 pages drawn on a background thread matched the main thread's pixel for pixel.
- The spike was Swift. Ticket 1 showed that `objc2-pdf-kit` builds and draws from Rust, on a
  background thread too.
- **Not measured:** the first read from disk, and GPUI's upload of the bitmap to the graphics
  card, which happens while GPUI paints.

### How it stays fast

1. **Nothing slow on the main thread.** Opening, reading and drawing happen in the
   background. One thread owns PDFs, because a PDFKit document must not be shared between
   threads. Photos use a second one, so a big photo never holds up a PDF.
2. **Only the newest file counts.** Holding `↓` replaces the waiting request. A page being
   drawn can't be stopped, but its result is dropped if you have moved on.
3. **Never the wrong picture.** The old page goes as soon as the selection moves. An empty
   page shows until the new one is ready; "Loading…" appears after 150 ms.
4. **Neighbours are ready.** Once you rest on a file for 150 ms, the first pages of the next
   and previous files are drawn too, if each is under 20 MB.
5. **Cache in memory only.** The key is path, size, change time, page, pixel width and
   rotation, so an edited file is drawn again. Oldest goes first at 128 MB. A page at 720 px takes about
   3 MB, so about 40 pages fit. GPUI's copy on the graphics card comes on top.

### Long PDFs

- Page sizes are read when the file opens, so the scroll bar and page count are right at once.
- Only pages on screen, plus one above and one below, are drawn (gpui-kit's
  `v_virtual_list`, which allows pages of different heights).
- Above 100% zoom, only visible pages are drawn. With the pages above and below, three A4
  pages at 400% would take 140 MB.
- A bitmap is at most 4096 px on its long side (about 47 MB for A4). GPUI's own limit is
  16384 px, but one such page would take about 760 MB. Past our limit the page gets bigger
  but not sharper.

### How we check it

Speed is measured by hand, outside the code. The app has no timing code for the preview. Tests in
`core` check sizes, rotation, form fields and errors.

## 4. Layout

- **Widths:** preview opens at 360 px and can be dragged, 300 px at least. The list keeps at
  least 240 px. The chat, when open, stays at 350 px; closed, the list and the preview take its
  space. gpui-kit has a resize handle for this.
- **The list gives up columns as it narrows,** so names stay readable: size goes below 588 px,
  date below 484 px, type below 348 px. All columns
  fit in a window from about 985 px wide, or 1335 px with the chat open.
- **The window grows for three columns.** The app starts at 1040 px, enough for the list and the
  preview. When the preview and the chat (or Settings) are both open, a narrower window widens
  to 1340 px, so the list keeps all its columns. With too little room on the right it
  moves left; it never grows past the screen's edge, and doesn't change in full screen (a
  column closed there gives the width back afterwards). Closing either puts the old width
  back, unless the user resized the window in between.
- **Small window:** three columns need 926 px, the list and the preview alone 576 px. Below that, the
  preview takes the list's place, and `Esc` or × brings the list back.
- **Expanded (⤢):** the document fills the window; the list and the chat are both hidden, and so
  are the footer, folder path, search and chat button. The file name, strip, buttons and page
  count stay. Click ⤢ again or press `Esc` to go back.
- `⌘K` and Settings need the chat's place, so they leave expanded mode first. So do `⌘N`, `⌘Z`,
  `⌘↩` and `⌘O`, as their results show in the chat or the footer, and whatever opens the chat by
  itself (spec §6). With the column at its normal size, Settings opens in the chat's place, and
  the preview stays.
- The top bar's left part (folder path and search) spans the list and the preview together, as
  the list alone would be too narrow for it. The footer does the same.
- The column starts closed. Its width, and whether it is open, last until you quit.

## 5. Info strip

The top row has the file name, expand and close. Under it is the **type**, from the
classification or the user's own pick, or "Not classified yet". An unsure type gets the same
"check this" dot as in the list. The list's rows already hold all of this.

## 6. Zoom and scroll

- 100% means the page fits the column's width, up to 900 px when expanded. Range 50% to
  400%, in steps of 25%.
- Buttons `−` and `+`, and a click on the percentage resets. Trackpad pinch works too.
- The buttons and keys go to the next step of 25%; a pinch moves freely between them.
- The old bitmap is stretched at once, then swapped for a sharp one when it is ready. During a
  pinch it is only stretched; the sharp one is drawn once the fingers rest.
- The middle of the view stays in place. A page wider than the column scrolls sideways.
- A new file starts at 100% on page 1.
- "3 / 12" is the first page that is at least half in view. If there is none, as when zoomed in,
  it is the page in the middle. At the very bottom it is the last page. Images show no count.
- After the user renames or moves the file in the list, the list and the column stay on it, at the
  same place.

## 7. What you can do with a file

Text, search, links, forms and thumbnails are for PDFs. Printing and rotating also work for images.

- **Select and copy text.** Drag to select, double-click for a word, `⌘C` to copy. PDFKit gives
  the text and where each line sits, and we draw the highlight over our own bitmap. The first
  selection on a page can take 30 ms, so it runs on the PDF thread. One page at a time. Text can
  also be copied from a PDF marked "no copying": it is the user's own document.
- **Search.** `⌘F` opens a search box in the preview: matches are marked, with a count, and
  `Enter` / `⇧Enter` go to the next or previous one. It works page by page in the background,
  and drawing goes first, so a long PDF stays smooth while matches come in. It starts at the first
  page in view. Capital letters don't matter. Another file closes the box. It stops at 5,000 matches,
  and the count then says "of the first 5000 matches".
- **Print.** `⌘P` opens the normal Mac print window for the whole file, with any form values
  typed so far. Pages larger than the printable area are made smaller to fit. Turning the view
  doesn't turn the print. If the PDF doesn't allow printing, a note in it is damaged, or
  the file can't be read, a message says so. When the column shows a message instead of a file,
  `⌘P` does nothing.
  macOS leaves signatures out of some turned, wide or cropped pages, though the column shows
  them. Such a file isn't printed either: a message says to export it as a PDF first, which
  keeps the signature.
- **Links.** The pointer turns into a hand and shows the address. A link inside the PDF jumps to
  its page. A web or email link asks first, with the full address, then opens in the user's
  browser or mail app. Any other kind (a file, an app) does nothing. Neither does an address over
  1,000 characters, as the question would not fit on the screen. A page has at most 300 links.
- **Fill in forms.** Text boxes, tick boxes and choices can be filled in. **The original file
  never changes.** "Save a filled copy" writes `form (filled).pdf` next to it, with a suffix if
  the name is taken. While typing in a box, keys go to the box, not the list. Leaving a file with
  unsaved values asks: save a copy, discard or cancel. So do closing the column or the window,
  quitting (also from the Dock) and logging out.
  - The boxes have a light tint. A click opens a text box; `Enter`, `Esc` or a click elsewhere
    leaves it. It keeps the keyboard when its page is scrolled away, and typing brings it back.
    While the preview has the keyboard and something is not saved, `⌘Z` takes back typing only.
    The save button shows while something is not saved, and the footer says where the copy went.
  - The question never has the keyboard on "Discard", and it opens only after something the user
    did, not when the file changes on disk. Quitting while a copy is being saved waits for it; a
    second `⌘Q` asks whether to quit now.
  - Password, signature and read-only boxes stay as they are. A PDF can't be filled in if it
    forbids that, if it is signed already, or if macOS can't draw one of its notes, as a changed note is drawn later on
    macOS's own thread, where an error would close the app.
  - Every change makes a new PDF in memory from the original's bytes, and reads it back: every
    other box must read as before. A tick or a choice that can't go in goes back; a text stays in
    its box, marked red, and must be changed or cleared before saving. The column and the print
    message say so in the same words; the footer says it shorter, with those words on hover. The
    other values stay. A PDF with changed values that are still "live" is never kept.
  - If another app edits, moves or deletes the file while something is not saved, the column stays
    on the version the user filled in. Pages, text and search then come from its bytes in memory.
  - If the user renames the file in the list, the filled copy gets the new name.
- **Rotate.** `⌘L` and `⌘R` turn all pages a quarter left or right. This changes the view only; it
  isn't saved and resets on the next file.
- **Thumbnails.** A button shows small pages down the left side of the preview; a click jumps to
  the page. They are drawn only when scrolled into view, after the main pages. Off at first.

Scans and photos are pictures with no text in them, so there is nothing to select or search.
Turned pages and form values count as a new version in the cache, so an old picture never shows.

## 8. Keyboard

| Key | Does |
|---|---|
| `Space` | Opens or closes the column |
| Double-click a file | Opens the column on that file |
| Open next to a file in the chat | The same, and the list selects the file |
| `↑` / `↓` | Previous or next file, also when the preview has focus or is expanded |
| `Page Up` / `Page Down`, `Home` / `End` | Scroll the preview |
| `⌘+` (also `⌘=`), `⌘−`, `⌘0` | Zoom in, out, reset |
| `⌘C` | Copies the selected text when the preview has focus; in the list it still copies files |
| `⌘F`, `⌘P` | Search in the file, print |
| `Tab` / `⇧Tab` in a form's text box | The next or previous text box |
| `⌘L`, `⌘R` | Rotate left, right |
| `⌘Y` | Open in Quick Look (Finder's key) |

- **`Esc`** does the first that applies: cancel a rename, close the search box, leave
  expanded, close the column, close Settings.
- The zoom, search, print and rotate keys work anywhere in the window while the column is
  open. The scroll keys work from the list or the preview; a click on the preview gives it focus.
- Opening the column leaves focus in the list. `Esc` in the chat or the list's search box
  doesn't close it.
- With several files selected, the preview shows the last one clicked.
- Typing in the list's search box clears the list's selection today. The preview keeps showing the
  last file until you pick another one.
- When the list isn't drawn (expanded, or a small window), its keys stop working. The preview
  takes focus and passes `↑/↓` and `Space` on; `↑/↓` then skip folders. Copying or renaming
  files waits until you go back.

## 9. Quick Look

Keep it as **Open in Quick Look**, in the right-click menu and on `⌘Y`, for full screen and
for files we can't show. It is the real macOS panel, through GPUI's `window.preview_file`.
Still to check on screen: a locked PDF, and whether its Markup or Rotate would save into the
original file.

## 10. Privacy and safety

- **The original is never changed.** The only file the preview can write is a filled form copy, and
  only when the user asks. It follows ADR 0009: inside an added folder, never overwrites, logged.
  `⌘Z` never removes it, as what was typed is only there (ADR 0010).
- **The filled copy is a file like any other:** it is listed and labelled. Labelling and the chat
  read a PDF's printed text, not what was typed into its boxes.
- Only files in the index, so only inside folders the user added.
- **Nothing is sent to the model.** The preview code has no link to the provider. The only ways
  out are the user's own: a web or email link they confirm, printing, and `⌘C`.
- Pictures live in memory only: no temp files, no cache on disk. Closing the column or removing
  a folder clears them. Quick Look is Apple's and may keep its own cache, as it can today.
- Copied text goes only to the Mac's clipboard, and only when the user presses `⌘C`.
- Logs, errors and telemetry never hold names, paths or text.
- We never run a PDF's scripts or submit its forms.
- Form values stay in memory until a copy is saved.
- **Known risk:** a harmful or broken PDF is read inside our app, so a bug in PDFKit could
  crash it. With `qlmanage` that happened in another process. We accept this for the speed.
- **Known risk:** some damaged files don't look damaged. A PNG or JPG that was cut short draws
  partly, and a PDF whose page contents can't be read draws white. macOS reports no error for them.

## 11. Where the code goes, and tickets

`core` gets a `preview` module: open a file, give page sizes, draw one page to plain pixels, give
the text between two points. It has no GPUI types, so it is tested without a window. The scan code
in `extract/render.rs` stays separate: it always draws at 150 dpi and goes through temp files.
The app holds the threads, the cache and the column.

1. **core:** try PDFKit from Rust, then draw PDFs and images to pixels, with tests.
2. **app:** the column, background drawing, cache, neighbours, messages, file name and type.
3. **app:** scrolling pages, page count, zoom, rotate, thumbnails.
4. **app:** expand, resize, growing window, small window, list columns, and Quick Look through
   GPUI.
5. **core + app:** select, copy and search text, links.
6. **app:** printing.
7. **core + app:** fill in forms and save a copy (ADR 0010 adds this to what the user may do).

`docs/spec.md` §6 changed with ticket 2: the window's columns, what `Space` does and the
keyboard list.

## 12. The owner's answers

1. **Space and double-click** open this column. Quick Look moves to `⌘Y` and the menu.
2. **Window:** starts at 1040 px and grows to 1340 px when the preview opens (since #182, only
   while the chat or Settings is open too).
3. **Expanded:** the document fills the window and hides the list and the chat.
4. **Start:** the column is closed when the app starts.
5. **Strip:** file name and type only. No dates, no "Valid / Expired" badge.
6. **Locked PDFs:** a message for now, no password box.
7. **In the first version:** select and copy text, search, print, links, forms, rotate, thumbnails.

Our own choices, easy to change: closing the preview puts the old window width back, a selection
stays within one page, web links ask before opening, and a filled form is saved as a copy.
