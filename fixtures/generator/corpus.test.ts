// Checks on the image variants and distractors (issue #31). No browser: they read the
// corpus list and the committed files.

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";
import { buildCorpus, type CorpusFile } from "./corpus.ts";
import { CORPUS_DIR, readManifest } from "./manifest.ts";
import { lookParams, seedFor, seededRandom } from "./raster.ts";
import { sha256 } from "./render.ts";

// The reference date the catalogue is built around (see MONTHS in catalogue.ts).
const AS_OF = "2026-12-09";
const corpus = buildCorpus();
const committed = (file: string) => readFileSync(join(CORPUS_DIR, file));
const folder = (file: string) => file.split("/")[0];

function distractors(kind: CorpusFile["distractor"]): CorpusFile[] {
  return corpus.filter((d) => d.distractor === kind);
}

test("file names in the corpus are unique", () => {
  const files = corpus.map((d) => d.file);
  assert.equal(new Set(files).size, files.length);
});

test("the corpus has PNG, JPG and HEIC files, each with the right magic bytes", () => {
  const byExt = (ext: string) => corpus.filter((d) => d.file.toLowerCase().endsWith(ext));
  for (const d of byExt(".png")) assert.equal(committed(d.file).subarray(1, 4).toString("latin1"), "PNG", d.file);
  for (const d of byExt(".jpg")) assert.deepEqual([...committed(d.file).subarray(0, 2)], [0xff, 0xd8], d.file);
  // HEIC is an ISO media file: "ftyp" at byte 4, then a HEIC brand.
  for (const d of byExt(".heic")) assert.equal(committed(d.file).subarray(4, 12).toString("latin1"), "ftypheic", d.file);
  assert.ok(byExt(".png").length >= 1 && byExt(".jpg").length >= 1 && byExt(".heic").length >= 1);
});

test("every image look is seeded from its file name", () => {
  for (const d of corpus) {
    const out = d.output;
    if ((out.kind === "image" && out.look !== "plain") || out.kind === "scanned-pdf" || out.kind === "heic") {
      assert.equal(out.seed, seedFor(d.file), d.file);
    }
  }
});

test("the same seed gives the same look, and different seeds differ", () => {
  const a = seededRandom(42);
  const b = seededRandom(42);
  for (let i = 0; i < 5; i++) assert.equal(a(), b());
  assert.deepEqual(lookParams("photo", 7), lookParams("photo", 7));
  assert.notDeepEqual(lookParams("photo", 7), lookParams("photo", 8));
  for (const name of corpus.map((d) => d.file)) {
    const scan = lookParams("scan", seedFor(name));
    assert.ok(Math.abs(scan.tiltDeg) <= 1.5, name);
    const photo = lookParams("photo", seedFor(name));
    assert.ok(Math.abs(photo.tiltDeg) <= 6 && photo.leanDeg >= 6 && photo.leanDeg <= 14, name);
  }
});

test("variants and duplicates point at a clean PDF that comes earlier in the corpus", () => {
  const seen = new Set<string>();
  for (const d of corpus) {
    if (d.variantOf) {
      assert.ok(seen.has(d.variantOf), `${d.file} -> ${d.variantOf}`);
      assert.ok(d.variantOf.endsWith(".pdf"), d.file);
    }
    if (d.output.kind === "copy") assert.equal(d.output.from, d.variantOf, d.file);
    seen.add(d.file);
  }
});

test("distractor: an expired passport", () => {
  const expired = distractors("expired");
  assert.ok(expired.length >= 1);
  for (const d of expired) {
    assert.equal(d.docType, "passport");
    assert.ok(d.expiryDate! < AS_OF, d.file);
  }
});

test("distractor: a P45 sits next to each P60", () => {
  for (const p45 of distractors("p45_not_p60")) {
    assert.equal(p45.docType, "p45");
    assert.ok(corpus.some((d) => d.docType === "p60" && folder(d.file) === folder(p45.file)), p45.file);
  }
  assert.ok(distractors("p45_not_p60").length >= 1);
});

test("distractor: a bill about 5 months old", () => {
  const old = distractors("too_old");
  assert.ok(old.length >= 1);
  for (const d of old) {
    assert.equal(d.docType, "utility_bill");
    assert.equal(d.issueDate, "2026-07-09", "exactly 5 months before the reference date");
  }
});

test("distractor: a statement for another person in the owner's folder", () => {
  const other = distractors("other_person");
  assert.ok(other.length >= 1);
  for (const d of other) {
    assert.equal(d.docType, "bank_statement");
    assert.notEqual(d.person, folder(d.file), d.file);
  }
});

test("distractor: a re-download is byte-identical, a scan of a PDF is not", () => {
  const dupes = distractors("duplicate");
  const copies = dupes.filter((d) => d.output.kind === "copy");
  const scans = dupes.filter((d) => d.output.kind === "scanned-pdf");
  assert.ok(copies.length >= 1 && scans.length >= 1);
  for (const d of copies) assert.equal(sha256(committed(d.file)), sha256(committed(d.variantOf!)), d.file);
  for (const d of scans) assert.notEqual(sha256(committed(d.file)), sha256(committed(d.variantOf!)), d.file);
});

test("distractor: unrelated receipts and memes", () => {
  const unrelated = distractors("unrelated");
  assert.ok(unrelated.some((d) => d.title === "Shop receipt"));
  assert.ok(unrelated.some((d) => d.title === "Meme"));
  for (const d of unrelated) assert.equal(d.docType, d.title === "Shop receipt" ? "receipt" : "other", d.file);
});

test("the manifest records each file's distractor reason and source", () => {
  const entries = new Map(readManifest(CORPUS_DIR).files.map((f) => [f.file, f]));
  for (const d of corpus) {
    const entry = entries.get(d.file)!;
    assert.equal(entry.distractor, d.distractor, d.file);
    assert.equal(entry.variantOf, d.variantOf, d.file);
  }
});
