// The golden set (evals/golden/cases.json) and its scorers: one plain function per check.
// No I/O except loading the file, so every scorer has a unit test.
import { readFileSync } from "node:fs";
import { join } from "node:path";
import type { Fields, TruthDocument } from "./dataset.ts";
import { EVALS_DIR } from "./paths.ts";

interface Base {
  id: string;
  owner: string;
  as_of: string;
}

export interface ClassifyCase extends Base {
  kind: "classify";
  file: string;
  expected: Partial<Fields> & { doc_type: string };
}

export interface AskCase extends Base {
  kind: "ask";
  question: string;
  expected: { kind: "date" | "text"; value: string; documents: string[] };
}

export interface RefuseCase extends Base {
  kind: "refuse";
  question: string;
}

export interface PackCase extends Base {
  kind: "pack";
  pack?: string;
  types?: string[];
  /** Only these corpus files are indexed for this case; all of them when left out. */
  files?: string[];
  /** Every slot of the pack, with exactly the files it should get. */
  expected: Record<string, string[]>;
}

export type GoldenCase = ClassifyCase | AskCase | RefuseCase | PackCase;

export interface GoldenSet {
  corpus: string;
  cases: GoldenCase[];
}

export function loadGolden(): GoldenSet {
  return JSON.parse(readFileSync(join(EVALS_DIR, "golden", "cases.json"), "utf8")) as GoldenSet;
}

/** What is wrong with the golden set itself, or an empty list. */
export function goldenProblems(set: GoldenSet, documents: TruthDocument[]): string[] {
  const known = new Set(documents.map((doc) => doc.file));
  const problems: string[] = [];
  const seen = new Set<string>();
  for (const c of set.cases) {
    if (seen.has(c.id)) problems.push(`${c.id}: id used twice`);
    seen.add(c.id);
    if (!c.owner) problems.push(`${c.id}: no owner`);
    if (!/^\d{4}-\d{2}-\d{2}$/.test(c.as_of ?? "")) problems.push(`${c.id}: as_of is not YYYY-MM-DD`);
    for (const file of filesOf(c)) {
      if (!known.has(file)) problems.push(`${c.id}: ${file} is not in the corpus`);
    }
    if (c.kind === "pack" && (c.pack === undefined) === (c.types === undefined)) {
      problems.push(`${c.id}: give pack or types, not both`);
    }
  }
  return problems;
}

function filesOf(c: GoldenCase): string[] {
  if (c.kind === "classify") return [c.file];
  if (c.kind === "ask") return c.expected.documents;
  if (c.kind === "pack") return [...(c.files ?? []), ...Object.values(c.expected).flat()];
  return [];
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

/** One run's verdict: `reason` says what failed, and is empty on a pass. */
export interface Verdict {
  pass: boolean;
  reason: string;
}

/** A run that threw. Verdicts are saved in results and sent to Braintrust, and the message
 * may quote a path or docpack's output, so only the error's kind is kept. */
export function thrownVerdict(error: unknown): Verdict {
  const kind = error instanceof Error ? error.name : "error";
  return { pass: false, reason: `run failed: ${kind}` };
}

const PASS: Verdict = { pass: true, reason: "" };
const fail = (reason: string): Verdict => ({ pass: false, reason });

/** Each expected field equals the classified one exactly. */
export function exactValue(expected: Record<string, string | null>, got: Record<string, unknown> | undefined): Verdict {
  if (got === undefined) return fail("file not classified");
  for (const [field, want] of Object.entries(expected)) {
    if (got[field] !== want) return fail(`${field}: got ${String(got[field])}, want ${want}`);
  }
  return PASS;
}

/** The answer states the expected value (a date in any usual form, or text). */
export function statesValue(c: AskCase, answer: string): Verdict {
  return mentions(answer, c.expected.kind, c.expected.value) ? PASS : fail(`answer does not state ${c.expected.value}`);
}

/** The answer cites at least one of the expected files. */
export function citesFile(expected: string[], cited: string[]): Verdict {
  return cited.some((file) => expected.includes(file)) ? PASS : fail(`cites none of ${expected.join(", ")}`);
}

/** The parts of `docpack ask --json` the scorers read, paths relative to the corpus. */
export interface AskRun {
  answer: string;
  cited: string[];
  turns: number;
}

export function scoreAsk(c: AskCase, run: AskRun): Verdict {
  const value = statesValue(c, run.answer);
  return value.pass ? citesFile(c.expected.documents, run.cited) : value;
}

/** An off-topic question gets one short line, with no tool call (one turn) and no citation. */
export function shortRefusal(run: AskRun): Verdict {
  if (run.turns !== 1) return fail(`took ${run.turns} turns (a tool was called)`);
  if (run.cited.length > 0) return fail("cited documents");
  if (run.answer.trim().includes("\n")) return fail("more than one line");
  if (run.answer.length > 240) return fail(`answer is ${run.answer.length} characters long`);
  return PASS;
}

/** The parts of `docpack pack --json` the scorer reads: files per slot, relative to the corpus. */
export interface PackRun {
  planned_by: string;
  slots: Record<string, string[]>;
}

/** The agent planned it, and every slot holds exactly the expected files (no slot extra). */
export function packFilesMatch(expected: Record<string, string[]>, run: PackRun): Verdict {
  if (run.planned_by !== "model") return fail(`planned by ${run.planned_by}, not the model`);
  const slots = new Set([...Object.keys(expected), ...Object.keys(run.slots)]);
  for (const slot of slots) {
    const want = [...(expected[slot] ?? [])].sort();
    const got = [...(run.slots[slot] ?? [])].sort();
    if (want.join("\n") !== got.join("\n")) {
      return fail(`${slot}: got [${got.join(", ")}], want [${want.join(", ")}]`);
    }
  }
  return PASS;
}

/** What one run of a case gave the scorer: the classified file, the answer or the pack. */
export type RunOutput = Record<string, unknown> | AskRun | PackRun;

/** The golden.ts function that scores each kind of case; Braintrust shows scores by it. */
export const SCORER: Record<GoldenCase["kind"], string> = {
  classify: "exactValue",
  ask: "scoreAsk",
  refuse: "shortRefusal",
  pack: "packFilesMatch",
};

/** Scores one run with its kind's scorer. */
export function scoreRun(c: GoldenCase, output: RunOutput | undefined): Verdict {
  if (c.kind === "classify") return exactValue(c.expected, output as Record<string, unknown> | undefined);
  if (output === undefined) return fail("no output");
  if (c.kind === "pack") return packFilesMatch(c.expected, output as PackRun);
  return c.kind === "ask" ? scoreAsk(c, output as AskRun) : shortRefusal(output as AskRun);
}
