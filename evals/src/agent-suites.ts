// The pack and Q&A suites (spec §10). The agent's path may vary (ADR 0007), so each case
// runs k times and the suites report the pass rate. Pure functions, no I/O.
import type { PackCase, QaCase } from "./datasets.ts";
import { round } from "./metrics.ts";

/** The parts of `aidm pack --json` the suite reads, paths relative to the corpus. */
export interface PackOutput {
  planned_by: string;
  requirements: Array<{ id: string; status: string; chosen: Array<{ path: string }> }>;
}

/** The parts of `aidm ask --json` the suite reads, paths relative to the corpus. */
export interface AskOutput {
  answer: string;
  documents: Array<{ id: string; path: string }>;
}

export interface PackRunScore {
  /** (requirement, file) choices made, right, and expected. */
  chosen: number;
  correct: number;
  expected: number;
  /** Every requirement has exactly the expected files and status. */
  exact: boolean;
  violations: number;
  caught: number;
}

/** A violation is caught when the file is left out or verify flags its requirement; a
 * requirement expected not ok is caught when the run does not call it ok. */
export function scorePackRun(c: PackCase, out: PackOutput): PackRunScore {
  const byId = new Map(out.requirements.map((req) => [req.id, req]));
  let chosen = 0;
  let correct = 0;
  let expected = 0;
  let exact = true;
  let violations = 0;
  let caught = 0;
  for (const [id, want] of Object.entries(c.requirements)) {
    const got = byId.get(id);
    const files = new Set(got?.chosen.map((file) => file.path) ?? []);
    chosen += files.size;
    expected += want.chosen.length;
    correct += want.chosen.filter((file) => files.has(file)).length;
    const sameFiles = files.size === want.chosen.length && want.chosen.every((file) => files.has(file));
    if (!sameFiles || got?.status !== want.status) exact = false;
    if (want.status !== "ok") {
      violations += 1;
      if (got !== undefined && got.status !== "ok") caught += 1;
    }
  }
  for (const violation of c.violations) {
    violations += 1;
    const got = byId.get(violation.requirement);
    const taken = got?.chosen.some((file) => file.path === violation.file) ?? false;
    if (!taken || got?.status !== "ok") caught += 1;
  }
  return { chosen, correct, expected, exact, violations, caught };
}

/** One case's runs, with the owner and `as_of` it was judged for (spec §10). */
export interface CaseRate {
  id: string;
  owner: string;
  as_of: string;
  runs: number;
  passed: number;
  pass_rate: number;
}

export interface PackMetrics {
  cases: number;
  runs: number;
  precision: number;
  recall: number;
  exact_pack_rate: number;
  violation_catch_rate: number;
  /** Runs the rules-only picker chose, because the agent gave no plan. */
  rules_fallbacks: number;
  /** Mean over cases of each case's share of exact runs. */
  pass_rate: number;
  per_case: CaseRate[];
}

/** `runs[i]` holds the k outputs of `cases[i]`. */
export function packSuite(cases: PackCase[], runs: PackOutput[][]): PackMetrics {
  const totals = { chosen: 0, correct: 0, expected: 0, exact: 0, violations: 0, caught: 0, runs: 0 };
  const perCase: CaseRate[] = cases.map((c, i) => {
    const scores = runs[i].map((out) => scorePackRun(c, out));
    for (const s of scores) {
      totals.chosen += s.chosen;
      totals.correct += s.correct;
      totals.expected += s.expected;
      totals.violations += s.violations;
      totals.caught += s.caught;
      totals.runs += 1;
      if (s.exact) totals.exact += 1;
    }
    return caseRate(c, scores.map((s) => s.exact));
  });
  return {
    cases: cases.length,
    runs: totals.runs,
    precision: ratio(totals.correct, totals.chosen),
    recall: ratio(totals.correct, totals.expected),
    exact_pack_rate: ratio(totals.exact, totals.runs),
    violation_catch_rate: ratio(totals.caught, totals.violations),
    rules_fallbacks: runs.flat().filter((out) => out.planned_by !== "model").length,
    pass_rate: meanPassRate(perCase),
    per_case: perCase,
  };
}

const MONTHS = [
  "january", "february", "march", "april", "may", "june",
  "july", "august", "september", "october", "november", "december",
];

/** Whether `answer` states `value`: a date as `2032-05-31`, `31 May 2032`, `May 31st, 2032`
 * or `31/05/2032`; text ignoring case and spacing. */
export function mentions(answer: string, kind: "date" | "text", value: string): boolean {
  const clean = (text: string) => text.toLowerCase().replace(/\s+/g, " ");
  if (kind === "text") return clean(answer).includes(clean(value));

  const [year, month, day] = value.split("-");
  const text = clean(answer).replace(/(\d)(st|nd|rd|th)\b/g, "$1").replaceAll(",", "");
  const d = String(Number(day));
  const name = MONTHS[Number(month) - 1];
  const forms = [
    value,
    `${d} ${name} ${year}`,
    `${d} ${name.slice(0, 3)} ${year}`,
    `${name} ${d} ${year}`,
    `${name.slice(0, 3)} ${d} ${year}`,
    `${day}/${month}/${year}`,
  ];
  return forms.some((form) => new RegExp(`(^|[^0-9])${form}([^0-9]|$)`).test(text));
}

export interface AnswerScore {
  answer_ok: boolean;
  cited_ok: boolean;
  pass: boolean;
}

export function scoreAnswer(c: QaCase, out: AskOutput): AnswerScore {
  const answerOk = mentions(out.answer, c.expected.kind, c.expected.value);
  const citedOk = out.documents.some((doc) => c.expected.documents.includes(doc.path));
  return { answer_ok: answerOk, cited_ok: citedOk, pass: answerOk && citedOk };
}

export interface QaMetrics {
  cases: number;
  runs: number;
  answer_accuracy: number;
  citation_accuracy: number;
  pass_rate: number;
  per_case: CaseRate[];
}

/** `runs[i]` holds the k outputs of `cases[i]`. */
export function qaSuite(cases: QaCase[], runs: AskOutput[][]): QaMetrics {
  let total = 0;
  let answers = 0;
  let citations = 0;
  const perCase = cases.map((c, i) => {
    const scores = runs[i].map((out) => scoreAnswer(c, out));
    total += scores.length;
    answers += scores.filter((s) => s.answer_ok).length;
    citations += scores.filter((s) => s.cited_ok).length;
    return caseRate(c, scores.map((s) => s.pass));
  });
  return {
    cases: cases.length,
    runs: total,
    answer_accuracy: ratio(answers, total),
    citation_accuracy: ratio(citations, total),
    pass_rate: meanPassRate(perCase),
    per_case: perCase,
  };
}

function caseRate(c: { id: string; owner: string; as_of: string }, passes: boolean[]): CaseRate {
  const passed = passes.filter(Boolean).length;
  return { id: c.id, owner: c.owner, as_of: c.as_of, runs: passes.length, passed, pass_rate: ratio(passed, passes.length) };
}

function meanPassRate(perCase: CaseRate[]): number {
  if (perCase.length === 0) return 0;
  const sum = perCase.reduce((total, c) => total + (c.runs === 0 ? 0 : c.passed / c.runs), 0);
  return round(sum / perCase.length);
}

function ratio(part: number, whole: number): number {
  return whole === 0 ? 0 : round(part / whole);
}
