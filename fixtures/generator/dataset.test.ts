// Checks the eval ground truth in evals/datasets/v1/ against the committed corpus (issue #32).
// It lives here because fixtures/ is the TS package CI already runs; evals/ has no package yet.

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { DOC_TYPES } from "./catalogue.ts";
import { CORPUS_DIR, CORPUS_VERSION, listFiles, readManifest } from "./manifest.ts";
import { HOUSEMATE, PEOPLE } from "./people.ts";

const DATASET_DIR = fileURLToPath(new URL(`../../evals/datasets/${CORPUS_VERSION}/`, import.meta.url));

/** One ground-truth row. Field names match the classify output (spec §7.3). */
interface TruthDoc {
  file: string;
  sha256: string;
  owner: string;
  doc_type: string;
  person_name: string | null;
  issue_date: string | null;
  expiry_date: string | null;
  period_start: string | null;
  period_end: string | null;
  issuer: string | null;
  distractor: string | null;
}

interface DuplicateGroup {
  original: string;
  copies: { file: string; kind: "exact" | "near" }[];
}

function unrelated(docType: string): boolean {
  return docType === "receipt" || docType === "other";
}

function readJson<T>(name: string): T {
  return JSON.parse(readFileSync(DATASET_DIR + name, "utf8")) as T;
}

const truth = readJson<{ version: string; as_of: string; documents: TruthDoc[] }>("documents.json");
const dupes = readJson<{ version: string; as_of: string; groups: DuplicateGroup[] }>("duplicates.json");
const manifest = readManifest(CORPUS_DIR);
const hashOf = new Map(manifest.files.map((f) => [f.file, f.sha256]));

test("both dataset files carry the corpus version and the same as_of date", () => {
  assert.equal(truth.version, CORPUS_VERSION);
  assert.equal(dupes.version, CORPUS_VERSION);
  assert.match(truth.as_of, /^\d{4}-\d{2}-\d{2}$/);
  assert.equal(dupes.as_of, truth.as_of);
});

test("every corpus file has exactly one ground-truth entry, and no entry is extra", () => {
  const counts = new Map<string, number>();
  for (const d of truth.documents) counts.set(d.file, (counts.get(d.file) ?? 0) + 1);
  const onDisk = listFiles(CORPUS_DIR);
  for (const file of onDisk) assert.equal(counts.get(file), 1, `${file}: ${counts.get(file) ?? 0} entries`);
  for (const file of counts.keys()) assert.ok(onDisk.includes(file), `${file}: in the dataset but not in the corpus`);
});

test("every entry pins the exact bytes it describes", () => {
  // Cassettes are keyed by input hash, so a regenerated file must fail here, not drift silently.
  for (const d of truth.documents) assert.equal(d.sha256, hashOf.get(d.file), d.file);
});

test("entries use real doc types, ISO dates and the folder as owner", () => {
  const types: string[] = [...DOC_TYPES, "receipt", "other"];
  const iso = /^\d{4}-\d{2}-\d{2}$/;
  for (const d of truth.documents) {
    assert.ok(types.includes(d.doc_type), `${d.file}: doc_type ${d.doc_type}`);
    assert.equal(d.owner, d.file.split("/")[0], d.file);
    for (const date of [d.issue_date, d.expiry_date, d.period_start, d.period_end]) {
      if (date !== null) assert.match(date, iso, d.file);
    }
    // Admin documents always name a person and an issuer; only receipts and memes may not.
    if (!unrelated(d.doc_type)) assert.ok(d.person_name && d.issuer, `${d.file}: person_name and issuer`);
  }
});

test("each entry matches its manifest row, with nulls only for receipts and memes", () => {
  // The holder's full name, given names first, looked up from the person id in the manifest.
  const fullName = new Map([...PEOPLE, HOUSEMATE].map((p) => [p.id, p.fullName]));
  const byFile = new Map(manifest.files.map((f) => [f.file, f]));
  for (const d of truth.documents) {
    const row = byFile.get(d.file);
    assert.ok(row, d.file);
    assert.equal(d.doc_type, row.docType, d.file);
    assert.equal(d.issue_date, row.issueDate ?? null, d.file);
    assert.equal(d.expiry_date, row.expiryDate ?? null, d.file);
    assert.equal(d.period_start, row.periodStart ?? null, d.file);
    assert.equal(d.period_end, row.periodEnd ?? null, d.file);
    assert.equal(d.distractor, row.distractor ?? null, d.file);
    if (unrelated(d.doc_type)) {
      // The one documented exception: receipts and memes name no one, and the manifest
      // writes "none" as a meme's issuer, which the ground truth stores as null.
      assert.equal(d.person_name, null, d.file);
      assert.equal(d.issuer, row.issuer === "none" ? null : row.issuer, d.file);
    } else {
      assert.equal(d.person_name, fullName.get(row.person), d.file);
      assert.equal(d.issuer, row.issuer, d.file);
    }
  }
});

test("P60 and P45 issuers are the employer, spec §7.3 (per #29)", () => {
  const forms = truth.documents.filter((d) => d.doc_type === "p60" || d.doc_type === "p45");
  assert.ok(forms.length >= 4);
  for (const d of forms) {
    const person = PEOPLE.find((p) => p.id === d.owner);
    assert.ok(person, d.file);
    // A P45 comes from the job the person left, a P60 from the current one.
    const employer = d.doc_type === "p45" ? person.previousEmployer : person.employer;
    assert.equal(d.issuer, employer.name, d.file);
  }
});

test("duplicate groups name corpus files, and exact means same bytes", () => {
  const seen = new Set<string>();
  for (const g of dupes.groups) {
    assert.ok(hashOf.has(g.original), g.original);
    for (const c of g.copies) {
      assert.ok(hashOf.has(c.file), c.file);
      assert.ok(!seen.has(c.file), `${c.file}: in two groups`);
      seen.add(c.file);
      const same = hashOf.get(c.file) === hashOf.get(g.original);
      assert.equal(c.kind, same ? "exact" : "near", c.file);
    }
  }
  // Both kinds must be present, or the dupes suite cannot compare against hash-only matching.
  const kinds = new Set(dupes.groups.flatMap((g) => g.copies.map((c) => c.kind)));
  assert.deepEqual([...kinds].sort(), ["exact", "near"]);
});
