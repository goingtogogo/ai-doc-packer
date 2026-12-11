// The full corpus: the clean PDFs from the catalogue, plus the messy files real folders
// have: image versions of documents (scans, phone photos, HEIC) and distractors that a
// good agent must notice and leave out of a pack.
//
// Like the catalogue, everything here is fixed. Image looks come from a seed derived from
// the file name (`seedFor`), so the same list always renders the same bytes.

import {
  MONTHS,
  bankStatement,
  buildCatalogue,
  passport,
  utilityBill,
  type DocType,
  type FixtureDoc,
} from "./catalogue.ts";
import { HOUSEMATE, PEOPLE } from "./people.ts";
import { escapeHtml as e, pageHtml } from "./render.ts";
import { seedFor, type Look, type PageSize } from "./raster.ts";

/** How a file is made. */
export type Output =
  | { kind: "pdf" } // HTML rendered to PDF by render.ts
  | { kind: "image"; format: "png" | "jpg"; look: Look; seed: number; size?: PageSize }
  | { kind: "scanned-pdf"; seed: number } // a scan saved as a PDF (an image inside a PDF)
  | { kind: "heic"; seed: number } // a phone photo saved as HEIC, made with macOS sips
  | { kind: "copy"; from: string }; // a byte-identical copy of an earlier file

/**
 * Why a file should be left out of a pack. Recorded in the manifest so the eval dataset
 * author can see it; the ground truth itself lives in evals/datasets/.
 */
export type Distractor =
  | "expired" // an identity document past its expiry date
  | "p45_not_p60" // a P45 next to the P60 that a pack actually wants
  | "too_old" // a bill older than proof-of-address rules allow
  | "other_person" // someone else's document in the owner's folder
  | "duplicate" // the same document again (re-download or scan of a PDF)
  | "unrelated"; // not an admin document at all

export interface CorpusFile extends Omit<FixtureDoc, "docType"> {
  /** `receipt` or `other` for unrelated files: types with no template and no rules. */
  docType: DocType | "receipt" | "other";
  output: Output;
  /** For image versions and duplicates: the clean PDF this file shows. */
  variantOf?: string;
  distractor?: Distractor;
}

export function buildCorpus(): CorpusFile[] {
  const base = buildCatalogue().map((doc): CorpusFile => {
    const file: CorpusFile = { ...doc, output: { kind: "pdf" } };
    if (doc.docType === "p45") file.distractor = "p45_not_p60";
    return file;
  });
  const byFile = new Map(base.map((d) => [d.file, d]));
  const source = (file: string): CorpusFile => {
    const doc = byFile.get(file);
    if (!doc) throw new Error(`corpus: no catalogue file ${file}`);
    return doc;
  };
  const [jordan, priya] = PEOPLE;

  // An image (or HEIC) version of a catalogue PDF: same facts, new file.
  const variant = (from: string, file: string, output: Output, distractor?: Distractor): CorpusFile => {
    const doc = source(from);
    return { ...doc, file, output, variantOf: doc.file, distractor };
  };
  const image = (format: "png" | "jpg", look: Look, file: string, size?: PageSize): Output => ({
    kind: "image", format, look, seed: seedFor(file), size,
  });

  const variants: CorpusFile[] = [
    // Image versions of valid documents. Each sits next to its PDF, so with `variantOf` it is
    // also a near-duplicate pair for the dupes suite; only re-downloads and scan-PDFs below
    // are tagged `duplicate`.
    variant("jordan/passport.pdf", "jordan/passport-photo.jpg", image("jpg", "photo", "jordan/passport-photo.jpg")),
    variant("jordan/payslip-2026-10.pdf", "jordan/payslip-2026-10-scan.png", image("png", "scan", "jordan/payslip-2026-10-scan.png")),
    variant("jordan/driving-licence.pdf", "jordan/IMG_0412.HEIC", { kind: "heic", seed: seedFor("jordan/IMG_0412.HEIC") }),
    variant("priya/brp.pdf", "priya/brp-scan.png", image("png", "scan", "priya/brp-scan.png")),
    variant("priya/utility-bill-2026-11.pdf", "priya/utility-bill-photo.jpg", image("jpg", "photo", "priya/utility-bill-photo.jpg")),
    variant("priya/bank-statement-2026-11.pdf", "priya/WhatsApp Image 2026-12-01.jpg", image("jpg", "photo", "priya/WhatsApp Image 2026-12-01.jpg")),
  ];

  const distractors: CorpusFile[] = [
    { ...passport(jordan, true), output: { kind: "pdf" }, distractor: "expired" },
    { ...passport(priya, true), output: image("jpg", "photo", "priya/passport-old.jpg"), file: "priya/passport-old.jpg", distractor: "expired" },
    { ...utilityBill(jordan, true), output: { kind: "pdf" }, distractor: "too_old" },
    {
      ...bankStatement(HOUSEMATE, MONTHS[2], 1875.4),
      // In Jordan's folder, but the statement is in the housemate's name.
      file: "jordan/statement-2026-11.pdf",
      output: { kind: "pdf" },
      distractor: "other_person",
    },
    // A re-download: the browser saved the same file again with " (1)" added.
    variant("jordan/bank-statement-2026-10.pdf", "jordan/bank-statement-2026-10 (1).pdf", { kind: "copy", from: "jordan/bank-statement-2026-10.pdf" }, "duplicate"),
    variant("priya/p60-2025-26.pdf", "priya/p60-2025-26 (1).pdf", { kind: "copy", from: "priya/p60-2025-26.pdf" }, "duplicate"),
    // A printout scanned back in: same content as the PDF, different bytes and no text layer.
    variant("jordan/payslip-2026-11.pdf", "jordan/scan-2026-12-02.pdf", { kind: "scanned-pdf", seed: seedFor("jordan/scan-2026-12-02.pdf") }, "duplicate"),
    variant("priya/payslip-2026-09.pdf", "priya/Scan 14.pdf", { kind: "scanned-pdf", seed: seedFor("priya/Scan 14.pdf") }, "duplicate"),
    // Not admin documents at all.
    receipt("jordan/receipt-sample-grocers.pdf", { kind: "pdf" }),
    receipt("priya/receipt-photo.jpg", image("jpg", "photo", "priya/receipt-photo.jpg", RECEIPT_SIZE)),
    meme("jordan/meme-tests-green.png", "WHEN THE TEST SUITE", "IS FINALLY GREEN", "#2f7d4f", "#9be3b4"),
    meme("priya/meme-monday.jpg", "ME OPENING MY INBOX", "ON A MONDAY", "#3b3f8f", "#f2b8d8"),
  ];

  return [...base, ...variants, ...distractors];
}

// ---------- unrelated files ----------

const RECEIPT_SIZE: PageSize = { width: 380, height: 640 };
const MEME_SIZE: PageSize = { width: 640, height: 640 };

function receipt(file: string, output: Output): CorpusFile {
  const items: [string, string][] = [
    ["Oat milk 1L", "£1.65"],
    ["Bananas (6)", "£0.95"],
    ["Sourdough loaf", "£2.80"],
    ["Washing-up liquid", "£1.20"],
  ];
  const body = `
<div style="max-width: 320px; font-family: monospace; font-size: 11pt">
<h1 style="text-align:center">SAMPLE GROCERS</h1>
<p style="text-align:center">Fictional shop, 5 Market Lane, Exampleford ZZ99 9JJ</p>
<table>${items.map(([k, v]) => `<tr><td>${e(k)}</td><td class="num">${v}</td></tr>`).join("")}
<tr><th>TOTAL</th><th class="num">£6.60</th></tr></table>
<p>CARD ************0000<br>14/11/2026 18:42<br>Thank you for shopping!</p>
</div>`;
  return {
    file, docType: "receipt", person: file.split("/")[0], title: "Shop receipt", issuer: "Sample Grocers (fictional)",
    issueDate: "2026-11-14", html: pageHtml("Shop receipt", body), output, distractor: "unrelated",
  };
}

/** An original drawing in CSS: no real meme template or picture is used. */
function meme(file: string, top: string, bottom: string, dark: string, light: string): CorpusFile {
  const text = (t: string, where: string) =>
    `<div style="position:absolute;${where}:24px;left:0;right:0;text-align:center;font:bold 40px Impact, 'Arial Black', sans-serif;color:#fff;-webkit-text-stroke:2px #000">${e(t)}</div>`;
  const body = `
<div style="position:fixed;top:0;left:0;right:0;bottom:24px;background:radial-gradient(circle at 50% 55%, ${light} 0%, ${dark} 75%)">
  <div style="position:absolute;left:220px;top:210px;width:200px;height:200px;border-radius:50%;background:#ffd23f;border:6px solid #000"></div>
  <div style="position:absolute;left:268px;top:270px;width:28px;height:28px;border-radius:50%;background:#000"></div>
  <div style="position:absolute;left:344px;top:270px;width:28px;height:28px;border-radius:50%;background:#000"></div>
  <div style="position:absolute;left:265px;top:320px;width:110px;height:50px;border-bottom:8px solid #000;border-radius:0 0 60px 60px"></div>
  ${text(top, "top")}
  ${text(bottom, "bottom")}
</div>`;
  const format = file.endsWith(".png") ? "png" : "jpg";
  return {
    file, docType: "other", person: file.split("/")[0], title: "Meme", issuer: "none",
    html: pageHtml("Meme", body), output: { kind: "image", format, look: "plain", seed: 0, size: MEME_SIZE },
    distractor: "unrelated",
  };
}
