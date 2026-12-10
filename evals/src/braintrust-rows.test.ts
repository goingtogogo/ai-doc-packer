import assert from "node:assert/strict";
import { test } from "node:test";
import { experimentMetadata, experimentRows } from "./braintrust-rows.ts";
import type { Answer, EvalResult } from "./results.ts";

const expected: Answer = {
  doc_type: "p60",
  issue_date: "2026-05-20",
  expiry_date: null,
  period_start: "2025-04-06",
  period_end: "2026-04-05",
  tax_year: "2025-26",
  issuer: "Example Ltd (fictional)",
};

// Only the fields experimentRows and experimentMetadata read.
const result = {
  created_at: "2026-12-10T09:30:05.123Z",
  dataset: { version: "v1", as_of: "2026-12-09", corpus: "fixtures/corpus/v1", documents: 1 },
  platform: "darwin",
  aidm_version: "aidm 0.1.0",
  cassettes: "evals/cassettes/v1",
  prompt_versions: ["classify-v1"],
  runs: {
    model: { models: ["m"], classify: {}, extract: {} },
    heuristic: { models: ["heuristic"], classify: {}, extract: {} },
  },
  cases: [
    {
      file: "jordan/p60.pdf",
      owner: "jordan",
      as_of: "2026-12-09",
      dataset_version: "v1",
      distractor: null,
      expected,
      model: { ...expected, issue_date: "2026-05-21", issuer: "example ltd (FICTIONAL)" },
      heuristic: null,
    },
  ],
} as unknown as EvalResult;

test("rows score each field the truth has", () => {
  const [row] = experimentRows(result, "model");
  assert.deepEqual(row.input, { file: "jordan/p60.pdf" });
  assert.deepEqual(row.scores, {
    doc_type: 1,
    issue_date: 0,
    period_start: 1,
    period_end: 1,
    tax_year: 1,
    issuer: 1,
  });
});

test("a missing answer scores 0 everywhere", () => {
  const [row] = experimentRows(result, "heuristic");
  assert.equal(row.output, null);
  assert.ok(Object.values(row.scores).every((score) => score === 0));
});

test("each row records its owner, as_of and dataset version", () => {
  const [row] = experimentRows(result, "model");
  assert.deepEqual(row.metadata, { owner: "jordan", as_of: "2026-12-09", dataset_version: "v1", distractor: null });
});

test("metadata records the dataset and prompt versions", () => {
  const metadata = experimentMetadata(result, "model");
  assert.equal(metadata.dataset_version, "v1");
  assert.deepEqual(metadata.prompt_versions, ["classify-v1"]);
  assert.deepEqual(metadata.models, ["m"]);
});
