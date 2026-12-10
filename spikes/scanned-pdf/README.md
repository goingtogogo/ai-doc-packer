# Scanned-PDF rendering spike (issue #39)

Can we turn a scanned PDF page into a PNG for the vision model on macOS, without pdfium?
Findings are in [`docs/spikes/scanned-pdf.md`](../../docs/spikes/scanned-pdf.md).

Everything here runs offline. No provider calls, no keys, synthetic input only.
Needs macOS with the Xcode command line tools (`swift`), plus Rust for `rust-render/`.

## Files

| file | what |
|---|---|
| `sample-scanned.pdf` | 2-page synthetic "scan", image only (no text layer), stamped SYNTHETIC |
| `make_scanned_pdf.swift` | rebuilds `sample-scanned.pdf` |
| `make_variants.swift` | writes edge cases (rotated, password-locked, mixed text + scan) into a folder |
| `render.swift` | renders every page to PNG with PDFKit + CoreGraphics; prints size, rotation, text-layer chars, time |
| `ocr_check.swift` | on-device OCR (Apple Vision) of a PNG, as a local "is it readable?" check |
| `rust-render/` | the same renderer in Rust via `objc2-core-graphics` + `objc2-image-io` (its own Cargo workspace, not built by the repo root) |

## Reproduce

```sh
cd spikes/scanned-pdf
OUT=$(mktemp -d)
swift make_scanned_pdf.swift                       # rewrites sample-scanned.pdf
swift make_variants.swift sample-scanned.pdf "$OUT/var"

# PDFKit / CoreGraphics (Swift)
swift render.swift sample-scanned.pdf "$OUT/pk150" 150
swift render.swift "$OUT/var/rotated.pdf" "$OUT/rotated" 150
swift render.swift "$OUT/var/locked.pdf" "$OUT/locked" 150   # prints ERROR locked

# Rust, same engine
(cd rust-render && cargo run --release -- ../sample-scanned.pdf "$OUT/rs" 150)

# sips (page 1 only, 72 dpi unless -Z)
sips -s format png sample-scanned.pdf --out "$OUT/sips.png"

# Readability check
swift ocr_check.swift "$OUT/pk150/page-001.png" SYNTHETIC "Alex Example" 123/XA45678
```

The PDF bytes change on every rebuild (Quartz stamps a creation date); the page images do not.
