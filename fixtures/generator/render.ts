// Turns one HTML document into PDF bytes that are the same on every run.
//
// Why so careful: eval cassettes are keyed by the input file's hash (spec §10), so a
// fixture that changes by one byte on regeneration would invalidate every recorded
// model response for it.

import { createHash } from "node:crypto";
import { chromium, type Browser } from "playwright";
import { PDFDocument } from "pdf-lib";

// Fixed metadata written into every PDF. Chromium stamps the current time and its own
// version into these fields, which is the main source of run-to-run differences.
const FIXED_DATE = new Date("2026-01-01T00:00:00Z");
const PRODUCER = "aidm-fixtures";
const CREATOR = "aidm-fixtures generator v1 (SYNTHETIC)";

/** Shared page shell: print CSS plus the SYNTHETIC stamp. */
export function pageHtml(title: string, body: string): string {
  // The stamp uses `position: fixed`, which Chromium repeats on every printed page,
  // so a document that spills onto page 2 is still stamped.
  // Only generic font families and inline CSS: nothing is fetched from the network.
  return `<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<title>${escapeHtml(title)} (SYNTHETIC)</title>
<style>
  @page { size: A4; margin: 18mm 16mm; }
  body { font-family: Helvetica, Arial, sans-serif; font-size: 10.5pt; color: #111; margin: 0; }
  h1 { font-size: 16pt; margin: 0 0 4mm; }
  h2 { font-size: 12pt; margin: 6mm 0 2mm; }
  table { border-collapse: collapse; width: 100%; margin: 2mm 0; }
  th, td { text-align: left; padding: 1.2mm 2mm; border-bottom: 0.3mm solid #bbb; vertical-align: top; }
  th { background: #eee; }
  td.num, th.num { text-align: right; }
  .muted { color: #555; }
  .box { border: 0.4mm solid #333; padding: 3mm 4mm; margin: 3mm 0; }
  .header { display: flex; justify-content: space-between; align-items: flex-start; margin-bottom: 6mm; }
  .synthetic-stamp {
    position: fixed; top: 40%; left: 0; right: 0; text-align: center;
    font-size: 64pt; font-weight: bold; color: rgba(200, 0, 0, 0.18);
    transform: rotate(-30deg); letter-spacing: 4mm; z-index: 10;
  }
  .synthetic-banner {
    position: fixed; bottom: 0; left: 0; right: 0; text-align: center;
    font-size: 8pt; color: #a00; border-top: 0.3mm solid #a00; padding-top: 1mm;
  }
</style>
</head>
<body>
<div class="synthetic-stamp">SYNTHETIC</div>
<div class="synthetic-banner">SYNTHETIC TEST DOCUMENT: fake person, fake organisation, fake numbers. Not a real document.</div>
${body}
</body>
</html>`;
}

export function escapeHtml(text: string): string {
  return text
    .replaceAll("&", "&amp;")
    .replaceAll("<", "&lt;")
    .replaceAll(">", "&gt;")
    .replaceAll('"', "&quot;");
}

export async function launchBrowser(): Promise<Browser> {
  return chromium.launch();
}

/** Renders HTML to PDF with Chromium, then fixes the metadata. */
export async function renderPdf(browser: Browser, html: string, title: string): Promise<Uint8Array> {
  // A fresh context per document so no state (cache, fonts loaded by an earlier page)
  // can leak from one document into the next.
  const context = await browser.newContext({ viewport: { width: 1240, height: 1754 } });
  try {
    const page = await context.newPage();
    await page.setContent(html, { waitUntil: "load" });
    const raw = await page.pdf({
      format: "A4",
      printBackground: true,
      preferCSSPageSize: true,
      tagged: false,
      outline: false,
    });
    return normalisePdf(raw, title);
  } finally {
    await context.close();
  }
}

/**
 * Rewrites the PDF's document info with fixed values and saves it in a stable layout.
 * Running it on its own output gives the same bytes again, which the unit tests check
 * without needing Chromium.
 */
export async function normalisePdf(bytes: Uint8Array, title: string): Promise<Uint8Array> {
  // updateMetadata: false stops pdf-lib from stamping its own Producer and the clock.
  const doc = await PDFDocument.load(bytes, { updateMetadata: false });
  doc.setTitle(`${title} (SYNTHETIC)`);
  doc.setAuthor("aidm-fixtures");
  doc.setSubject("SYNTHETIC test document");
  doc.setKeywords(["SYNTHETIC"]);
  doc.setProducer(PRODUCER);
  doc.setCreator(CREATOR);
  doc.setCreationDate(FIXED_DATE);
  doc.setModificationDate(FIXED_DATE);
  // Object streams off: a plain cross-reference table keeps the file easy to inspect.
  return doc.save({ useObjectStreams: false, updateFieldAppearances: false });
}

export function sha256(bytes: Uint8Array): string {
  return createHash("sha256").update(bytes).digest("hex");
}
