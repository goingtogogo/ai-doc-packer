# Spike: scanned-PDF rendering on macOS (go/no-go)

Issue #39 · spec §7.2, §15 Q12

**Status: done. Verdict: GO with Apple's CoreGraphics PDF engine (the engine behind
PDFKit and Preview). `sips` is not good enough, and pdfium is not needed.** A ~150-line Rust
prototype renders pages that are pixel-identical to the Swift reference (section 4).

All runs were on 2026-12-09/10, on macOS 26.5.1 (Apple silicon), with the synthetic input in
`spikes/scanned-pdf/`. No provider calls, no keys, no real documents. Readability was checked
with macOS's on-device OCR (Vision) as a local stand-in for the vision model. **These OCR
results are a sanity check, not an accuracy figure.** The evals (§10) measure accuracy.

## Summary

| question | answer |
|---|---|
| Can `sips` render a scanned PDF? | Page 1 only. 72 dpi unless `-Z` is given. It garbles pages with `/Rotate`, and it writes a blank page with exit code 0 for a password-locked PDF. **Not usable as the main path.** |
| Can CoreGraphics / PDFKit? | **Yes.** Every page, any dpi, `/Rotate` honoured, locked files detected. ~110–150 ms per A4 page at 150 dpi. |
| From Rust, without pdfium? | **Yes.** `objc2-core-graphics` + `objc2-image-io`; the output matches the Swift renderer pixel for pixel. Only system frameworks, nothing to bundle. |
| What resolution? | **150 dpi.** 7 pt small print is unreadable at 72 dpi and readable at 150. Higher dpi adds pixels (and prompt tokens) but no readability here. |
| pdfium? | Not needed. |
| **Go / no-go** | **GO.** The vision path for scanned PDFs stays in the MVP. The cut order's "text PDFs only" step is not triggered. |

## 1. Input

`sample-scanned.pdf` is built by `make_scanned_pdf.swift`. Each page is drawn as text into a
greyscale bitmap at 200 dpi (a typical home-scanner setting) and only that bitmap goes into
the PDF, so there are no text objects or fonts in the file: PDFKit finds 0 characters of text.
To look like a scan, the bitmap is rotated ~1°, grey rather than white, and speckled.

- Page 1: A4 portrait, a synthetic P60 stamped "SYNTHETIC - NOT A REAL DOCUMENT", ending in
  one line of 7 pt small print with a reference number (`123/XA45678`).
- Page 2: A4 **landscape**, to check each page keeps its own size.

`make_variants.swift` builds three edge cases from it (in a temp folder, not committed):
`rotated.pdf` (page 1 has `/Rotate 90`), `locked.pdf` (user password), and `mixed.pdf`
(page 1 typed text with a real text layer, page 2 the scan).

## 2. sips

`sips -s format png in.pdf --out out.png` was tried with every option that could matter.

| check | result |
|---|---|
| pages | **page 1 only.** There is no page option. Page 2 cannot be reached. |
| resolution | 72 dpi (595×842 for A4). `-s dpiWidth 150` is ignored. `-Z 1568` **does** re-render at the larger size (pixel diff against CoreGraphics at the same size: 0.00), so resolution can be forced, but only by pixel size, not dpi. |
| `/Rotate 90` | **wrong.** Output is 595×842 (should be 842×595), with the page shifted and upside down, half of it cut off. |
| password-locked | **blank 612×792 white page, exit code 0.** A silent failure: we would send an empty image to the model and pay for it. |
| speed | ~0.1 s per call (one process per file) |

`sips` stays right for HEIC → JPEG (§7.2). For PDFs it would need a separate lock check, a
rotation fix and a page splitter. That is more work than calling CoreGraphics directly.

## 3. CoreGraphics / PDFKit

`render.swift` opens the file with PDFKit (for the lock and text-layer checks) and draws each
page with CoreGraphics: crop box, `/Rotate` via the page's drawing transform, white
background, then PNG via ImageIO.

| check | result |
|---|---|
| pages | all pages, each at its own size (page 2 came out 1754×1240 at 150 dpi) |
| `/Rotate 90` | honoured: 1754×1240, the same as Preview shows |
| password-locked | `isLocked` is true → reported, nothing rendered |
| mixed text + scan | page 1: 71 text characters; page 2: 0. The check works per page. |
| text-layer check | 0 characters on every scanned page |
| speed, A4 page | 72 dpi ~35 ms · 150 dpi ~110–150 ms · 200 dpi ~170 ms · 300 dpi ~360 ms |
| PNG size, A4 page | 72 dpi ~260 KB · 150 dpi ~620 KB · 300 dpi ~1.2 MB (the speckle noise compresses badly; clean scans are smaller) |

Times are measured inside the renderer, after the Swift script has compiled.

### Resolution (on-device OCR, page 1)

Checked phrases: `SYNTHETIC`, `P60`, `Alex Example`, `31,250.00`, `3,744.00`, `20 May 2025`
(14–16 pt), and `123/XA45678`, `22 months` (7 pt small print).

| render | size | 14–16 pt text | 7 pt small print |
|---|---|---|---|
| 72 dpi (CoreGraphics or sips) | 595×842 | 6 of 6 | **0 of 2** |
| 150 dpi | 1240×1754 | 6 of 6 | 2 of 2 |
| 200 dpi | 1653×2339 | 4 of 6 (`P60` → `P6O`, `31,250.00` misread) | 2 of 2 |
| 300 dpi | 2479×3508 | 5 of 6 (`31,250.00` misread) | 2 of 2 |
| long side capped at 1568 px (CoreGraphics or `sips -Z`) | 1108×1568 | 4 of 6 (`P60`, `3,744.00` → `3,7.44.00`) | 1 of 2 |

The misreads on the large text come from the synthetic speckles landing next to glyphs.
At 72 dpi they blur away, which is why 72 dpi looks clean on the large text. That does not
mean 72 dpi is enough: the small print is lost.

**Recommendation: render at 150 dpi.** This sample was scanned at 200 dpi, so nothing above
that adds detail to it. Real scans can be 300 dpi or more. The provider spike found no per-image size limit (only the 128 MiB request cap), so a
long-side cap is a **cost knob**: a bigger image costs more prompt tokens. The evals should
tune it, starting at 150 dpi with no cap.

## 4. From Rust

`spikes/scanned-pdf/rust-render/` is the same renderer in Rust, using `objc2-core-graphics`
and `objc2-image-io` (0.3, the objc2 project's generated bindings). It is its own Cargo
workspace, so the repo root never builds it.

- **Output is pixel-identical** to `render.swift` (mean pixel difference 0.00) on both
  sample pages, the rotated page and the mixed file's text page.
- The lock check works (`CGPDFDocument::is_unlocked`), and a non-PDF file returns an error
  instead of crashing.
- Speed is the same as Swift (~110–150 ms per page at 150 dpi).
- It needs **three small `unsafe` blocks**: reading the sRGB colour-space constant, creating
  the bitmap context (a raw pointer, null so CoreGraphics owns the buffer), and the ImageIO
  calls. Everything else is safe Rust.
- It compiled on the first try with one dead-code warning, since fixed. It now passes
  `cargo clippy --all-targets -- -D warnings`.

The text-layer check in the prototype was left to PDFKit (Swift only). In `core` the
"no text layer" signal comes from the Rust text extractor (week 2), so the renderer only
needs CoreGraphics and ImageIO.

## 5. Go / no-go

| outcome | condition | result |
|---|---|---|
| **GO** | a system-framework renderer draws every page, honours `/Rotate`, detects locked files, and its 150 dpi output keeps small print readable; callable from Rust | **met** |
| GO with pdfium | the above fails, pdfium passes | not needed |
| NO-GO | nothing works without heavy work → cut order: text PDFs and images only | not triggered |

## 6. Decision for the owner: how `core` calls the renderer

1. **(Recommended) objc2 bindings in `core`**, behind a `PdfRenderer` trait like
   `ImageConverter`. The macOS implementation is the prototype's ~100 lines.
   - The objc2 crates build only on macOS, and the main CI job runs `core` on Ubuntu. So they
     go under `[target.'cfg(target_os = "macos")'.dependencies]`, and other platforms get a
     renderer that returns "not supported" (the file is then skipped, as with any
     unsupported type).
   - The macOS code is covered by the existing `core-macos.yml` job, which lints and tests
     `core` on macOS whenever `crates/core/**` changes. It needs a render test that uses a
     copy of `sample-scanned.pdf` in `fixtures/`.
   - Within the macOS renderer, a page that fails to load is an error, never skipped. Only
     whole files of an unsupported type (or locked files, section 7) are skipped.
   - Cost: three small `unsafe` blocks. Dependencies: 3 direct crates (`objc2-core-foundation`,
     `objc2-core-graphics`, `objc2-image-io`) plus about 9 transitive ones. Only
     `objc2-image-io` is new to the repo; the rest already come in through GPUI.
2. **A small Swift helper binary** (`render.swift`, compiled), called with `Command` like
   `sips`. No `unsafe` in Rust, but it adds a Swift build step to packaging, and the CLI
   needs the helper next to it.
3. **`sips`, page 1 only.** Not recommended: rotated pages come out wrong and locked files
   become blank images with no error (section 2).

## 7. Proposed spec changes

These are proposals; this PR does not edit `spec.md`.

1. **§7.2 Extract:** replace "try `sips`/PDFKit-based rendering first, pdfium bindings only if
   needed" with: "Scanned pages are rendered with macOS CoreGraphics at 150 dpi to PNG in the
   cache dir, behind a `PdfRenderer` trait. `sips` is not used for PDFs (page 1 only, no
   rotation, silent blank output on locked files)." Follow-up: the lead's new `PdfRenderer`
   issue (core: CoreGraphics renderer behind a `PdfRenderer` trait).
2. **§7.2, scanned detection is per page.** A PDF can mix typed pages and scanned pages
   (a scan appended to a letter). A page with no text from the text extractor is rendered;
   pages with text use the text. A whole-document threshold would miss the mixed case.
   This needs the week-2 text extractor to return text per page, not one string per file
   (follow-up: #40 "core: extraction (PDF text, images and HEIC)", amended for per-page text).
3. **§7.2, page cap.** Each rendered page is one image sent to the provider, so cost grows
   with page count. Proposal: render at most the first 3 pages for `classify` (enough for
   every MVP document type), configurable. The evals check this is enough.
4. **§7.2, locked PDFs.** A password-protected PDF is skipped with a clear status
   ("locked, not read"). We never ask for or store passwords. Detect it before rendering;
   never send a blank image.
5. **§15 Q12:** "decided: scanned PDFs via CoreGraphics (spike #39, GO); pdfium not needed."

## Not tested

- Real scanner output (JPEG/JBIG2/CCITT-compressed images, colour scans). CoreGraphics is
  expected to decode all of these, as Preview does, but that was not tested here. This sample
  uses Flate-compressed greyscale only.
- Very large or damaged PDFs, and PDFs with several images per page.
- What the vision model itself reads at each dpi (evals, §10). Also token cost per page
  at 150 dpi: the provider spike measured only one small image.
