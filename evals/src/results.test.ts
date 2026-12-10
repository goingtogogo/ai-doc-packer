import assert from "node:assert/strict";
import { test } from "node:test";
import type { ClassifiedFile, ClassifyRun } from "./aidm.ts";
import type { Dataset, TruthDocument } from "./dataset.ts";
import { answerOf, caseRows, resultFileName, summarize } from "./results.ts";
import { buildCases } from "./suites.ts";

test("the result file name has no colons", () => {
  assert.equal(resultFileName("2026-12-10T09:30:05.123Z"), "2026-12-10T09-30-05Z.json");
});

test("an answer shows a tax year for P60 and P45 only", () => {
  const doc: TruthDocument = {
    file: "a.pdf",
    owner: "jordan",
    distractor: null,
    doc_type: "p60",
    person_name: "Jordan Fixture",
    issue_date: "2026-05-20",
    expiry_date: null,
    period_start: "2025-04-06",
    period_end: "2026-04-05",
    issuer: "Example Ltd",
  };
  const answer = answerOf(doc);
  assert.equal(answer?.tax_year, "2025-26");
  // Names are left out of the results file.
  assert.ok(answer !== null && !("person_name" in answer));
  assert.equal(answerOf({ ...doc, doc_type: "payslip" })?.tax_year, null);
  assert.equal(answerOf(null), null);
});

function truthDoc(file: string, owner: string): TruthDocument {
  return {
    file, owner, distractor: null, doc_type: "other", person_name: null, issue_date: null,
    expiry_date: null, period_start: null, period_end: null, issuer: null,
  };
}

test("each case records its owner, as_of and dataset version", () => {
  const dataset: Dataset = {
    version: "v1",
    corpus: "fixtures/corpus/v1",
    as_of: "2026-12-09",
    documents: [truthDoc("jordan/a.pdf", "jordan"), truthDoc("priya/b.pdf", "priya")],
  };
  const cases = buildCases(dataset.documents, { files: [], errors: [] });
  const rows = caseRows(dataset, cases, cases);
  assert.deepEqual(
    rows.map((row) => [row.file, row.owner, row.as_of, row.dataset_version]),
    [
      ["jordan/a.pdf", "jordan", "2026-12-09", "v1"],
      ["priya/b.pdf", "priya", "2026-12-09", "v1"],
    ],
  );
});

test("a run lists the prompt versions it traced, not those in its output", () => {
  const answered: ClassifiedFile = {
    ...truthDoc("jordan/a.pdf", "jordan"), path: "jordan/a.pdf", hash: "0".repeat(64), confidence: 1,
    evidence: null, fallback_level: 0, model: "m", prompt_version: "classify-v1",
  };
  const run: ClassifyRun = {
    output: { files: [answered], errors: [] },
    exitCode: 0,
    stderr: "",
    promptVersions: ["classify-v1", "transcribe-v1"],
  };
  const cases = buildCases([truthDoc("jordan/a.pdf", "jordan")], run.output);
  assert.deepEqual(summarize(run, cases).prompt_versions, ["classify-v1", "transcribe-v1"]);
});
