import assert from "node:assert/strict";
import { test } from "node:test";
import type { ClassifiedFile, ClassifyOutput } from "./aidm.ts";
import type { TruthDocument } from "./dataset.ts";
import { buildCases, classifySuite, extractSuite } from "./suites.ts";

function truth(file: string, fields: Partial<TruthDocument>): TruthDocument {
  return {
    file,
    owner: "jordan",
    distractor: null,
    doc_type: "other",
    person_name: null,
    issue_date: null,
    expiry_date: null,
    period_start: null,
    period_end: null,
    issuer: null,
    ...fields,
  };
}

function answer(doc: TruthDocument, fields: Partial<ClassifiedFile> = {}): ClassifiedFile {
  return {
    path: doc.file,
    hash: "0".repeat(64),
    confidence: 0.9,
    evidence: null,
    fallback_level: 0,
    model: "mock-model",
    prompt_version: "classify-v1",
    doc_type: doc.doc_type,
    person_name: doc.person_name,
    issue_date: doc.issue_date,
    expiry_date: doc.expiry_date,
    period_start: doc.period_start,
    period_end: doc.period_end,
    issuer: doc.issuer,
    ...fields,
  };
}

const p60 = truth("jordan/p60.pdf", {
  doc_type: "p60",
  issue_date: "2026-05-20",
  period_start: "2025-04-06",
  period_end: "2026-04-05",
  issuer: "Brightwater Widgets Ltd (fictional)",
});
const passport = truth("jordan/passport.pdf", {
  doc_type: "passport",
  issue_date: "2022-06-01",
  expiry_date: "2032-05-31",
  issuer: "Passport Authority (fictional)",
});
const meme = truth("jordan/meme.png", { doc_type: "other" });

test("every dataset document is a case, errors included", () => {
  const output: ClassifyOutput = {
    files: [answer(p60)],
    errors: [{ path: meme.file, reason: "transcription failed" }],
  };
  const cases = buildCases([p60, passport, meme], output);
  assert.equal(cases.length, 3);
  assert.equal(cases[1].predicted, null);
  assert.equal(cases[2].predicted, null);

  const metrics = classifySuite(cases);
  assert.equal(metrics.documents, 3);
  assert.equal(metrics.answered, 1);
  assert.equal(metrics.accuracy, 0.3333);
});

test("a file the dataset does not know fails loudly", () => {
  const stray = answer(truth("jordan/new.pdf", {}));
  assert.throws(() => buildCases([p60], { files: [stray], errors: [] }), /not in the dataset/);
});

test("extract scores only fields the truth has", () => {
  // The heuristic fills no field: it must score 0, not get credit for null = null.
  const empty = { issue_date: null, expiry_date: null, period_start: null, period_end: null, issuer: null };
  const cases = buildCases([p60, passport, meme], {
    files: [answer(p60, empty), answer(passport, empty), answer(meme)],
    errors: [],
  });
  const metrics = extractSuite(cases);
  assert.deepEqual(metrics.dates, { scored: 5, matched: 0, exact_match: 0 });
  assert.deepEqual(metrics.expiry_date, { scored: 1, matched: 0, exact_match: 0 });
  assert.deepEqual(metrics.issuer, { scored: 2, matched: 0, exact_match: 0 });
  assert.deepEqual(metrics.tax_year, { scored: 1, matched: 0, exact_match: 0 });
});

test("extract matches dates exactly, tax year by period end", () => {
  const cases = buildCases([p60, passport], {
    files: [
      // Wrong issue date and a dropped "(fictional)"; the period end still gives 2025-26.
      answer(p60, { issue_date: "2026-05-21", period_start: null, issuer: "Brightwater Widgets Ltd" }),
      answer(passport, { issuer: "passport authority (FICTIONAL)" }),
    ],
    errors: [],
  });
  const metrics = extractSuite(cases);
  assert.deepEqual(metrics.issue_date, { scored: 2, matched: 1, exact_match: 0.5 });
  assert.deepEqual(metrics.period_start, { scored: 1, matched: 0, exact_match: 0 });
  assert.deepEqual(metrics.dates, { scored: 5, matched: 3, exact_match: 0.6 });
  assert.deepEqual(metrics.tax_year, { scored: 1, matched: 1, exact_match: 1 });
  assert.deepEqual(metrics.issuer, { scored: 2, matched: 1, exact_match: 0.5 });
});

test("a P45 is scored on its tax year, a payslip is not", () => {
  const p45 = truth("jordan/p45.pdf", { doc_type: "p45", period_end: "2024-12-31" });
  const payslip = truth("jordan/payslip.pdf", { doc_type: "payslip", period_end: "2026-09-30" });
  const cases = buildCases([p45, payslip], {
    files: [answer(p45, { period_end: "2025-04-05" }), answer(payslip)],
    errors: [],
  });
  // 2025-04-05 is still in the 2024-25 tax year.
  assert.deepEqual(extractSuite(cases).tax_year, { scored: 1, matched: 1, exact_match: 1 });
});
