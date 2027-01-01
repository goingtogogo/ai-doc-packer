# fixtures

Synthetic document generator for evals and CLI tests (spec §10). Every person, employer,
bank and number is invented, and every page is stamped **SYNTHETIC**. Never add real documents.

```sh
npm ci
npm run typecheck
npm test                  # catalogue checks + committed corpus vs manifest (no browser; runs in CI)
npm run generate          # renders corpus/v1/ with Playwright Chromium, rewrites manifest.json
npm run test:determinism  # renders twice, checks hashes match each other and the manifest
```

`generate` and `test:determinism` need a browser: `npx playwright install chromium-headless-shell`,
and macOS, because the HEIC files are made with `sips`. CI never runs either; every file in
`corpus/v1/` is committed.

## Why the output must not change

Eval cassettes are keyed by the input file's hash. The renderer fixes the PDF metadata
(dates, producer) after Chromium writes it, and templates use only fixed dates and values.
Images get their tilt, light and noise from a seed made from the file name, never from
`Math.random` or the clock.
Fonts come from the machine (Helvetica/Arial), so another OS may give different bytes:
after editing a template, regenerate, run `test:determinism`, and commit PDFs and manifest together.

## Layout

- `generator/people.ts`: the two fake people, their organisations, and Jordan's housemate
- `generator/catalogue.ts`: one HTML template per doc type (all 13 real types in core's `DocType`)
- `generator/corpus.ts`: the catalogue plus image versions (scans, phone photos, HEIC) and
  distractors: an expired passport, the P45 next to the P60, a 5-month-old bill, the housemate's
  statement, duplicates (re-downloads, scans of PDFs) and unrelated receipts and memes
- `generator/render.ts`: HTML → PDF, metadata fixed
- `generator/raster.ts`: HTML → PNG/JPG/HEIC with a seeded scan or phone-photo look
- `scanned-pdf/sample-scanned.pdf`: not generated; a copy of spike #39's 2-page synthetic scan
  (`spikes/scanned-pdf/`), read by core's macOS render test
- `protected-pdf/`: not generated; two synthetic 2-page PDFs for the app's print tests.
  `no-printing.pdf` opens but doesn't allow printing; `locked.pdf` needs a password (`user`)
- `any-file/`: not generated; the case of #167, "a pack that includes my filled form and right
  to rent". A form, its filled copy (the same printed text), two more files of type `other`, and
  copies of Jordan's right to rent and expired passport. `classify-mock.json` labels them, in path order
- `two-bills/`: not generated; the case of #180, "add my council tax bill too". A council tax bill
  and an electricity bill, both recent on 2026-12-10, labelled by `classify-mock.json` in path order
- `corpus/v1/`: generated files and `manifest.json` (sha256, doc type, dates written in each
  file, plus `variantOf`, `distractor`, `look` and `seed` where they apply)
