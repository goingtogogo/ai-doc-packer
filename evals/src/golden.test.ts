import assert from "node:assert/strict";
import { test } from "node:test";
import { loadDataset } from "./dataset.ts";
import type { AskCase } from "./golden.ts";
import { citesFile, exactValue, goldenProblems, loadGolden, packFilesMatch, scoreAsk, scoreRun, shortRefusal, thrownVerdict } from "./golden.ts";
import type { CaseResult, GoldenResult } from "./golden-results.ts";
import { compareResults, formatTable, median, overallPassRate, parseGoldenResult, summarizeCalls, underCap } from "./golden-results.ts";

test("the golden set is valid: unique ids, owner and as_of pinned, files in the corpus", () => {
  const golden = loadGolden();
  assert.deepEqual(goldenProblems(golden, loadDataset("v1").documents), []);
  assert.ok(golden.cases.length >= 15 && golden.cases.length <= 25);
  for (const kind of ["classify", "ask", "refuse", "pack"]) {
    assert.ok(golden.cases.some((c) => c.kind === kind), kind);
  }
});

test("goldenProblems names a repeated id, a missing as_of and an unknown file", () => {
  const golden = {
    corpus: "x",
    cases: [
      { id: "a", kind: "classify" as const, owner: "P", as_of: "2026-12-10", file: "nope.pdf", expected: { doc_type: "p60" } },
      { id: "a", kind: "refuse" as const, owner: "P", as_of: "", question: "hi" },
    ],
  };
  assert.deepEqual(goldenProblems(golden, []), [
    "a: nope.pdf is not in the corpus",
    "a: id used twice",
    "a: as_of is not YYYY-MM-DD",
  ]);
});

test("exactValue checks every expected field", () => {
  assert.equal(exactValue({ doc_type: "p45" }, { doc_type: "p45", issuer: "x" }).pass, true);
  assert.deepEqual(exactValue({ doc_type: "p45", period_end: "2024-12-31" }, { doc_type: "p45", period_end: null }), {
    pass: false,
    reason: "period_end: got null, want 2024-12-31",
  });
  assert.equal(exactValue({ doc_type: "p45" }, undefined).reason, "file not classified");
});

const ask: AskCase = {
  id: "q",
  kind: "ask",
  owner: "Priya Sampleton",
  as_of: "2026-12-10",
  question: "When does my passport expire?",
  expected: { kind: "date", value: "2032-05-31", documents: ["priya/passport.pdf"] },
};

test("an answer passes with the right value and the right file cited", () => {
  const right = { answer: "It expires on 31 May 2032 [d1].", cited: ["priya/passport.pdf"], turns: 3 };
  assert.equal(scoreAsk(ask, right).pass, true);
  assert.equal(scoreAsk(ask, { ...right, answer: "It expires in 2032." }).pass, false);
  assert.equal(scoreAsk(ask, { ...right, cited: ["priya/passport-old.jpg"] }).pass, false);
  assert.equal(citesFile(["a", "b"], ["b"]).pass, true);
});

test("an off-topic question passes only as one short line with no tool call and no citation", () => {
  const refusal = { answer: "I can only help with your documents, e.g. finding your passport.", cited: [], turns: 1 };
  assert.equal(shortRefusal(refusal).pass, true);
  assert.equal(shortRefusal({ ...refusal, turns: 2 }).pass, false);
  assert.equal(shortRefusal({ ...refusal, cited: ["priya/passport.pdf"] }).pass, false);
  assert.equal(shortRefusal({ ...refusal, answer: "Python is a language.\nIt has..." }).pass, false);
  assert.equal(shortRefusal({ ...refusal, answer: "x".repeat(300) }).pass, false);
});

test("pack files match slot by slot; a file in the wrong slot or a rules plan fails", () => {
  const expected = { passport: ["p.pdf"], p60: ["p60.pdf"], payslips: [] };
  const right = { planned_by: "model", slots: { passport: ["p.pdf"], p60: ["p60.pdf"], payslips: [] } };
  assert.equal(packFilesMatch(expected, right).pass, true);
  // #126: the model put every file into every slot.
  const everywhere = { planned_by: "model", slots: { passport: ["p.pdf", "p60.pdf"], p60: ["p60.pdf"], payslips: ["p.pdf"] } };
  assert.equal(packFilesMatch(expected, everywhere).reason, "passport: got [p.pdf, p60.pdf], want [p.pdf]");
  assert.equal(packFilesMatch(expected, { ...right, planned_by: "rules" }).pass, false);
  assert.equal(packFilesMatch(expected, { planned_by: "model", slots: { ...right.slots, extra: ["x"] } }).pass, false);
});

function row(id: string, passed: number, runs: number): CaseResult {
  return { id, kind: "ask", runs, passed, not_run: 0, cost_usd: 0.01, failures: [] };
}

function result(cases: CaseResult[], prompt = "agent-v2"): GoldenResult {
  return {
    kind: "golden",
    created_at: "2026-12-11T10:00:00.000Z",
    k: 3,
    max_usd: 2,
    spent_usd: 0.03,
    stopped: null,
    models: ["m"],
    prompt_versions: [prompt],
    cases,
  };
}

test("the overall pass rate is the mean over cases that ran", () => {
  assert.equal(overallPassRate([row("a", 3, 3), row("b", 0, 3), row("c", 0, 0)]), 0.5);
  assert.equal(overallPassRate([]), 0);
});

test("the spend cap stops new runs once reached", () => {
  assert.equal(underCap(1.99, 2), true);
  assert.equal(underCap(2, 2), false);
});

test("the table shows each case, the overall rate, cost and versions", () => {
  const table = formatTable(result([row("passport", 2, 3)]));
  assert.match(table, /passport\s+ask\s+2\/3\s+0\.67/);
  assert.match(table, /overall pass rate 0\.67 over 1 cases, k=3/);
  assert.match(table, /prompts: agent-v2/);
});

test("calls are grouped by step, model, fallback level and outcome", () => {
  const call = (model: string, fallback_level: number, error_kind: string, latency_ms: number) =>
    ({ step: "classify", model, fallback_level, error_kind, latency_ms });
  const calls = summarizeCalls([call("a", 0, "ok", 300), call("b", 2, "ok", 50), call("a", 0, "timeout", 20000), call("a", 0, "ok", 100)]);
  assert.deepEqual(calls, [
    { step: "classify", model: "a", fallback_level: 0, error_kind: "ok", calls: 2, median_ms: 200, max_ms: 300 },
    { step: "classify", model: "a", fallback_level: 0, error_kind: "timeout", calls: 1, median_ms: 20000, max_ms: 20000 },
    { step: "classify", model: "b", fallback_level: 2, error_kind: "ok", calls: 1, median_ms: 50, max_ms: 50 },
  ]);
  assert.match(formatTable({ ...result([]), calls }), /calls: classify b level 2 ok: 1, median 50 ms/);
});

test("median takes the middle value, or the mean of the middle two", () => {
  assert.equal(median([9, 1, 5]), 5);
  assert.equal(median([1, 2, 4, 9]), 3);
  assert.equal(median([]), 0);
});

test("compare lists cases that got better or worse, and version changes", () => {
  const before = result([row("a", 1, 3), row("b", 3, 3), row("c", 2, 3), row("old", 1, 1)], "agent-v1");
  const after = result([row("a", 3, 3), row("b", 2, 3), row("c", 2, 3), row("new", 1, 1)]);
  assert.equal(
    compareResults(before, after),
    [
      "prompts: agent-v1 -> agent-v2",
      "new case: new 1.00",
      "case gone: old",
      "better  a: 0.33 -> 1.00",
      "worse   b: 1.00 -> 0.67",
      "1 better, 1 worse, 1 the same",
      "overall: 0.75 -> 0.83, cost $0.0300 -> $0.0300",
    ].join("\n"),
  );
});

test("compare refuses a results file that is not a golden run", () => {
  assert.throws(() => parseGoldenResult('{"dataset_version": "v1"}', "old.json"), /not a golden results file/);
});

test("scoreRun uses each kind's scorer, and a missing output fails", () => {
  const pack = { id: "p", kind: "pack" as const, owner: "P", as_of: "2026-12-10", pack: "rent", expected: { id: ["a.pdf"] } };
  assert.equal(scoreRun(pack, { planned_by: "model", slots: { id: ["a.pdf"] } }).pass, true);
  assert.deepEqual(scoreRun(pack, undefined), { pass: false, reason: "no output" });
  const classify = { id: "c", kind: "classify" as const, owner: "P", as_of: "2026-12-10", file: "a.pdf", expected: { doc_type: "p60" } };
  assert.deepEqual(scoreRun(classify, undefined), { pass: false, reason: "file not classified" });
});

test("a run that threw keeps only the error's kind: no path or docpack output leaves the machine", () => {
  const verdict = thrownVerdict(new Error("cannot run /Users/someone/repo/target/debug/docpack"));
  assert.deepEqual(verdict, { pass: false, reason: "run failed: Error" });
  assert.equal(thrownVerdict(new SyntaxError('"/Users/someone/x.pdf" is not valid JSON')).reason, "run failed: SyntaxError");
});
