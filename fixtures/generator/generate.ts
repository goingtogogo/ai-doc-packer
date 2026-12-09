// Renders every file in the corpus (clean PDFs, scans, phone photos, HEIC, distractors) and
// writes the manifest.
//
//   npm run generate              writes fixtures/corpus/v1/
//   npm run generate -- <dir>     writes somewhere else (the determinism test uses this)
//
// Needs Chromium (`npx playwright install chromium-headless-shell`), and macOS for the HEIC
// files (`sips`). CI never runs this: the output is committed and CI only checks it against
// the manifest (`npm test`).

import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import type { Browser } from "playwright";
import { buildCorpus, type CorpusFile } from "./corpus.ts";
import { CORPUS_DIR, MANIFEST_NAME, entryFor, manifestJson, type ManifestEntry } from "./manifest.ts";
import { renderHeic, renderImage, renderScannedPdf } from "./raster.ts";
import { launchBrowser, renderPdf } from "./render.ts";

export async function generate(outDir: string): Promise<ManifestEntry[]> {
  const entries: ManifestEntry[] = [];
  const browser = await launchBrowser();
  try {
    // In list order: a copy always comes after the file it copies.
    for (const doc of buildCorpus()) {
      const bytes = await renderFile(browser, doc, outDir);
      const target = join(outDir, doc.file);
      mkdirSync(dirname(target), { recursive: true });
      writeFileSync(target, bytes);
      entries.push(entryFor(doc, bytes));
    }
  } finally {
    await browser.close();
  }
  writeFileSync(join(outDir, MANIFEST_NAME), manifestJson(entries));
  return entries;
}

async function renderFile(browser: Browser, doc: CorpusFile, outDir: string): Promise<Uint8Array> {
  const out = doc.output;
  switch (out.kind) {
    case "pdf":
      return renderPdf(browser, doc.html, doc.title);
    case "image":
      return renderImage(browser, doc.html, out.look, out.seed, out.format, out.size);
    case "scanned-pdf":
      return renderScannedPdf(browser, doc.html, out.seed, doc.title);
    case "heic":
      return renderHeic(browser, doc.html, out.seed);
    case "copy":
      return readFileSync(join(outDir, out.from));
  }
}

// Run only when called as a script, not when imported by the test.
if (import.meta.url === pathToFileURL(process.argv[1]).href) {
  const outDir = process.argv[2] ? resolve(process.argv[2]) : CORPUS_DIR;
  const entries = await generate(outDir);
  console.log(`wrote ${entries.length} files and ${MANIFEST_NAME} to ${outDir}`);
}
