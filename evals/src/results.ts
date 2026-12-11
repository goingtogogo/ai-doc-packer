// The results file: evals/results/<timestamp>.json (spec §10). It is committed, so it
// holds paths relative to the corpus only, and no document text (no `evidence`).
import type { ClassifiedFile, ClassifyRun } from "./aidm.ts";
import type { PackMetrics, QaMetrics } from "./agent-suites.ts";
import type { DupesMetrics } from "./dupes-suite.ts";
import type { Case, ClassifyMetrics, ExtractMetrics } from "./suites.ts";
import { classifySuite, extractSuite } from "./suites.ts";
import { taxYear } from "./metrics.ts";
import type { Dataset, TruthDocument } from "./dataset.ts";

/** The fields a case shows, for the truth and for each run. */
export interface Answer {
  doc_type: string;
  issue_date: string | null;
  expiry_date: string | null;
  period_start: string | null;
  period_end: string | null;
  tax_year: string | null;
  issuer: string | null;
}

export interface RunSummary {
  models: string[];
  /** Prompt versions of the model calls that got an answer (none for the heuristic). */
  prompt_versions: string[];
  /** Files answered at fallback level 0, 1, 2 and 3. */
  fallback_levels: [number, number, number, number];
  errors: number;
  classify: ClassifyMetrics;
  extract: ExtractMetrics;
}

export interface CaseRow {
  file: string;
  /** Whose document it is (the dataset's `owner`). With `as_of` and the dataset version, as spec §10 asks of each case. */
  owner: string;
  as_of: string;
  dataset_version: string;
  distractor: string | null;
  expected: Answer;
  /** `null`: the run gave no answer for this file. */
  model: Answer | null;
  heuristic: Answer | null;
}

export interface EvalResult {
  created_at: string;
  dataset: { version: string; as_of: string; corpus: string; documents: number };
  /** `process.platform`. Off macOS, HEIC and scanned PDFs cannot be read, so fewer are answered. */
  platform: string;
  aidm_version: string;
  /** The cassette folder the model run replayed, relative to the repo root. */
  cassettes: string;
  /** The prompt versions the model run replayed (from its trace rows, not the cassette folder). */
  prompt_versions: string[];
  runs: { model: RunSummary; heuristic: RunSummary };
  cases: CaseRow[];
  /** `aidm dupes` on the model run's index, with hashing alone as the baseline. */
  dupes: DupesMetrics;
  agent: AgentResult;
}

/** The pack and Q&A suites: each case run `k` times from its own cassette folder. */
export interface AgentResult {
  /** The cassette set replayed, relative to the repo root. */
  cassettes: string;
  /** The models and prompt versions that answered, from the trace rows. */
  models: string[];
  prompt_versions: string[];
  k: number;
  /** Left out of the corpus for these suites, on every platform (see `openAgentWorkspace`). */
  corpus_excludes: string[];
  pack: PackMetrics;
  qa: QaMetrics;
}

export function summarize(run: ClassifyRun, cases: Case[]): RunSummary {
  const output = run.output;
  const levels: [number, number, number, number] = [0, 0, 0, 0];
  for (const file of output.files) levels[file.fallback_level] += 1;
  return {
    models: distinct(output.files.map((file) => file.model)),
    prompt_versions: run.promptVersions,
    fallback_levels: levels,
    errors: output.errors.length,
    classify: classifySuite(cases),
    extract: extractSuite(cases),
  };
}

export function answerOf(doc: TruthDocument | ClassifiedFile | null): Answer | null {
  if (doc === null) return null;
  return {
    doc_type: doc.doc_type,
    issue_date: doc.issue_date,
    expiry_date: doc.expiry_date,
    period_start: doc.period_start,
    period_end: doc.period_end,
    tax_year: ["p60", "p45"].includes(doc.doc_type) ? taxYear(doc.period_end) : null,
    issuer: doc.issuer,
  };
}

/** One row per document, the two runs side by side. Both case lists follow the dataset order. */
export function caseRows(dataset: Dataset, modelCases: Case[], heuristicCases: Case[]): CaseRow[] {
  return modelCases.map((c, i) => ({
    file: c.truth.file,
    owner: c.truth.owner,
    as_of: dataset.as_of,
    dataset_version: dataset.version,
    distractor: c.truth.distractor,
    expected: answerOf(c.truth) as Answer,
    model: answerOf(c.predicted),
    heuristic: answerOf(heuristicCases[i].predicted),
  }));
}

/** `2026-12-10T09:30:00.123Z` → `2026-12-10T09-30-00Z.json`: no colons, which some file systems refuse. */
export function resultFileName(createdAt: string): string {
  return `${createdAt.slice(0, 19).replaceAll(":", "-")}Z.json`;
}

function distinct(values: Array<string | null>): string[] {
  return [...new Set(values.filter((v): v is string => v !== null))].sort();
}
