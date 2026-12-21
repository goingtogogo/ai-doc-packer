import assert from "node:assert/strict";
import { test } from "node:test";
import type { GoldenEval, GoldenRun } from "./braintrust.ts";
import { goldenEval, uploadGolden } from "./braintrust.ts";
import type { AskCase, ClassifyCase, RefuseCase } from "./golden.ts";
import type { GoldenResult } from "./golden-results.ts";

const classify: ClassifyCase = { id: "c1", kind: "classify", owner: "Priya", as_of: "2026-12-10", file: "priya/p60.pdf", expected: { doc_type: "p60" } };
const ask: AskCase = {
  id: "a1",
  kind: "ask",
  owner: "Priya",
  as_of: "2026-12-10",
  question: "When does my passport expire?",
  expected: { kind: "date", value: "2032-05-31", documents: ["priya/passport.pdf"] },
};
const refuse: RefuseCase = { id: "r1", kind: "refuse", owner: "Priya", as_of: "2026-12-10", question: "Tell me a joke" };

const runs: GoldenRun[] = [
  { case: classify, run: 1, output: { path: "priya/p60.pdf", doc_type: "p45" }, verdict: { pass: false, reason: "doc_type: got p45, want p60" } },
  { case: ask, run: 1, output: { answer: "It expires on 31 May 2032.", cited: ["priya/passport.pdf"], turns: 2 }, verdict: { pass: true, reason: "" } },
  { case: ask, run: 2, output: null, verdict: { pass: false, reason: "docpack ask exited 1" } },
  { case: refuse, run: 1, output: { answer: "I only help with your documents.", cited: [], turns: 1 }, verdict: { pass: true, reason: "" } },
];

const result: GoldenResult = {
  kind: "golden",
  created_at: "2026-12-12T10:00:00.000Z",
  k: 3,
  max_usd: 2,
  spent_usd: 0.12,
  stopped: null,
  models: ["m"],
  prompt_versions: ["agent-v2"],
  cases: [],
};

const golden = goldenEval(result, runs, "2026-12-12T10-00-00Z.json");

/** Every score the experiment would record, as Eval() would compute it. */
function scoresOf(evaluation: GoldenEval) {
  return evaluation.data.map((row) => {
    const output = evaluation.task(row.input);
    return evaluation.scores.map((score) => score({ input: row.input, output }));
  });
}

test("one row per finished run, matched across experiments by case and run", () => {
  assert.deepEqual(
    golden.data.map((row) => row.input),
    [
      { case: "c1", kind: "classify", run: 1, file: "priya/p60.pdf" },
      { case: "a1", kind: "ask", run: 1, question: "When does my passport expire?" },
      { case: "a1", kind: "ask", run: 2, question: "When does my passport expire?" },
      { case: "r1", kind: "refuse", run: 1, question: "Tell me a joke" },
    ],
  );
  assert.deepEqual(golden.data[0].expected, { doc_type: "p60" });
  assert.equal(golden.data[3].expected, null);
  assert.deepEqual(golden.data[1].metadata, { owner: "Priya", as_of: "2026-12-10" });
});

test("the task returns the recorded output and never runs docpack", () => {
  assert.deepEqual(golden.task(golden.data[1].input), runs[1].output);
  assert.equal(golden.task(golden.data[2].input), null);
  const unknown = { case: "x", kind: "refuse" as const, run: 9 };
  assert.deepEqual(golden.scores[0]({ input: unknown, output: null }), { name: "shortRefusal", score: 0, metadata: { reason: "unknown run" } });
});

test("each row is scored by its kind's golden.ts scorer, with the run's verdict", () => {
  assert.deepEqual(scoresOf(golden), [
    [{ name: "exactValue", score: 0, metadata: { reason: "doc_type: got p45, want p60" } }],
    [{ name: "scoreAsk", score: 1, metadata: { reason: "" } }],
    [{ name: "scoreAsk", score: 0, metadata: { reason: "docpack ask exited 1" } }],
    [{ name: "shortRefusal", score: 1, metadata: { reason: "" } }],
  ]);
});

test("the experiment is named after the results file and records the run, not paths", () => {
  assert.equal(golden.experimentName, "golden 2026-12-12T10-00-00Z");
  assert.deepEqual(golden.metadata, {
    results_file: "2026-12-12T10-00-00Z.json",
    k: 3,
    max_usd: 2,
    spent_usd: 0.12,
    stopped: null,
    models: ["m"],
    prompt_versions: ["agent-v2"],
  });
});

test("with no key, nothing is uploaded and one line says so", async () => {
  let uploads = 0;
  const line = await uploadGolden(golden, () => null, async () => {
    uploads += 1;
    return "url";
  });
  assert.equal(uploads, 0);
  assert.equal(line, "not uploaded to Braintrust: no key in Keychain (service aidm-braintrust)");
});

test("with a key, the run is uploaded once with that key", async () => {
  const calls: Array<[string, GoldenEval]> = [];
  const line = await uploadGolden(golden, () => "test-key-not-real", async (apiKey, evaluation) => {
    calls.push([apiKey, evaluation]);
    return "https://braintrust.example/experiment";
  });
  assert.equal(line, "uploaded to Braintrust: https://braintrust.example/experiment");
  assert.equal(calls.length, 1);
  assert.equal(calls[0][0], "test-key-not-real");
  assert.equal(calls[0][1], golden);
});

test("a failed upload is one line without the key, and does not throw", async () => {
  const line = await uploadGolden(golden, () => "test-key-not-real", async () => {
    throw new Error("network down\nstack...");
  });
  assert.equal(line, "not uploaded to Braintrust: network down");
  assert.ok(!line.includes("test-key-not-real"));
});
