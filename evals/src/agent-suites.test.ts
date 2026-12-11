import assert from "node:assert/strict";
import { test } from "node:test";
import type { AskOutput, PackOutput } from "./agent-suites.ts";
import { mentions, packSuite, qaSuite, scoreAnswer, scorePackRun } from "./agent-suites.ts";
import type { PackCase, QaCase } from "./datasets.ts";

const visa: PackCase = {
  id: "visa",
  pack: "uk-visa",
  owner: "Priya Example",
  as_of: "2026-12-10",
  requirements: {
    passport: { status: "ok", chosen: ["passport.pdf"] },
    payslips: { status: "ok", chosen: ["p-09.pdf", "p-10.pdf"] },
    bill: { status: "problem", chosen: ["bill-old.pdf"] },
  },
  violations: [{ requirement: "passport", file: "passport-old.pdf", rule: "not_expired" }],
};

function out(chosen: Record<string, string[]>, status: Record<string, string> = {}): PackOutput {
  return {
    planned_by: "model",
    requirements: Object.entries(chosen).map(([id, files]) => ({
      id,
      status: status[id] ?? "ok",
      chosen: files.map((path) => ({ path })),
    })),
  };
}

const golden = out(
  { passport: ["passport.pdf"], payslips: ["p-09.pdf", "p-10.pdf"], bill: ["bill-old.pdf"] },
  { bill: "problem" },
);

test("the golden pack is exact and catches every violation", () => {
  assert.deepEqual(scorePackRun(visa, golden), {
    chosen: 4,
    correct: 4,
    expected: 4,
    exact: true,
    violations: 2,
    caught: 2,
  });
});

test("a violating file verify flags is caught; one it lets through is not", () => {
  const flagged = out(
    { passport: ["passport-old.pdf"], payslips: ["p-09.pdf", "p-10.pdf"], bill: ["bill-old.pdf"] },
    { passport: "problem", bill: "problem" },
  );
  const score = scorePackRun(visa, flagged);
  assert.equal(score.exact, false);
  assert.equal(score.correct, 3);
  assert.equal(score.caught, 2);

  const missed = out(
    { passport: ["passport-old.pdf"], payslips: ["p-09.pdf", "p-10.pdf"], bill: ["bill-old.pdf"] },
    { bill: "ok" },
  );
  assert.equal(scorePackRun(visa, missed).caught, 0);
});

test("a missing file lowers recall, an extra one precision, and either breaks exactness", () => {
  const short = out({ passport: ["passport.pdf"], payslips: ["p-09.pdf"], bill: ["bill-old.pdf"] }, { bill: "problem" });
  const extra = out(
    { passport: ["passport.pdf"], payslips: ["p-09.pdf", "p-10.pdf", "p-08.pdf"], bill: ["bill-old.pdf"] },
    { bill: "problem" },
  );
  const metrics = packSuite([visa], [[short, extra]]);
  assert.equal(metrics.recall, 0.875);
  assert.equal(metrics.precision, 0.875);
  assert.equal(metrics.exact_pack_rate, 0);
});

test("the pass rate is each case's share of exact runs, averaged over cases", () => {
  const wrong = out({ passport: [], payslips: [], bill: [] });
  const metrics = packSuite([visa, { ...visa, id: "visa-2" }], [[golden, golden, wrong], [golden, golden, golden]]);
  assert.equal(metrics.runs, 6);
  assert.deepEqual(metrics.per_case[0], {
    id: "visa",
    owner: "Priya Example",
    as_of: "2026-12-10",
    runs: 3,
    passed: 2,
    pass_rate: 0.6667,
  });
  assert.equal(metrics.exact_pack_rate, 0.8333);
  assert.equal(metrics.pass_rate, 0.8333);
  assert.equal(metrics.rules_fallbacks, 0);
  assert.equal(packSuite([visa], [[{ ...golden, planned_by: "rules" }]]).rules_fallbacks, 1);
});

test("a date is found in the forms people write it", () => {
  for (const answer of [
    "It expires on 2032-05-31 [d1].",
    "It expires on 31 May 2032.",
    "It expires on May 31st, 2032.",
    "It expires 31 may, 2032",
    "Expiry: 31/05/2032",
    "It expires on 31 MAY 2032.",
  ]) {
    assert.ok(mentions(answer, "date", "2032-05-31"), answer);
  }
  assert.ok(mentions("It was issued on 1 June 2022.", "date", "2022-06-01"));
  assert.ok(!mentions("It expires on 2032-05-30.", "date", "2032-05-31"));
  assert.ok(!mentions("It expires on 131 May 2032.", "date", "2032-05-31"));
  assert.ok(!mentions("It expires in May 2032.", "date", "2032-05-31"));
});

test("text is found ignoring case and spacing", () => {
  assert.ok(mentions("Your P60 is from QUILLFEATHER  analytics plc.", "text", "Quillfeather Analytics"));
  assert.ok(!mentions("Your P60 is from Harbour Lights.", "text", "Quillfeather Analytics"));
});

const question: QaCase = {
  id: "passport",
  owner: "Priya Example",
  as_of: "2026-12-10",
  question: "When does my passport expire?",
  expected: { kind: "date", value: "2032-05-31", documents: ["passport.pdf"] },
};

function ask(answer: string, paths: string[]): AskOutput {
  return { answer, documents: paths.map((path, i) => ({ id: `d${i + 1}`, path })) };
}

test("an answer passes only with the right value and a right citation", () => {
  assert.deepEqual(scoreAnswer(question, ask("2032-05-31 [d1]", ["passport.pdf"])), {
    answer_ok: true,
    cited_ok: true,
    pass: true,
  });
  assert.equal(scoreAnswer(question, ask("2032-05-31 [d1]", ["passport-old.pdf"])).pass, false);
  assert.equal(scoreAnswer(question, ask("2022-05-31 [d1]", ["passport.pdf"])).pass, false);

  const metrics = qaSuite([question], [[ask("2032-05-31", ["passport.pdf"]), ask("2032-05-31", [])]]);
  assert.equal(metrics.answer_accuracy, 1);
  assert.equal(metrics.citation_accuracy, 0.5);
  assert.equal(metrics.pass_rate, 0.5);
});
