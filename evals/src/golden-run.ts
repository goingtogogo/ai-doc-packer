// Runs the golden set live against the configured model, then sends it to Braintrust.
// Costs money: the owner runs it.
import { mkdirSync, writeFileSync } from "node:fs";
import { basename, join, relative, resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { parseArgs } from "node:util";
import type { Workspace } from "./docpack.ts";
import { closeWorkspace, indexCorpus, openWorkspace, relativeTo, runDocpack } from "./docpack.ts";
import type { GoldenRun } from "./braintrust.ts";
import { goldenEval, uploadGolden } from "./braintrust.ts";
import { loadDataset } from "./dataset.ts";
import type { AskRun, GoldenCase, PackRun, RunOutput } from "./golden.ts";
import { goldenProblems, loadGolden, scoreRun, thrownVerdict } from "./golden.ts";
import type { CallRow, CaseResult, GoldenResult } from "./golden-results.ts";
import { formatTable, summarizeCalls, underCap } from "./golden-results.ts";
import type { Runner } from "./keychain.ts";
import { nebiusService, readBraintrustKey, readNebiusKey } from "./keychain.ts";
import { REPO_ROOT } from "./paths.ts";

const DEFAULT_K = 3;
const DEFAULT_MAX_USD = 2;

/** One indexed and live-classified corpus: all of it, or the files one pack case names. */
interface Corpus {
  ws: Workspace;
  classified: Map<string, Record<string, unknown>>;
}

/** One run's output for the scorer (null when docpack gave none) and its verdict. */
type Outcome = Pick<GoldenRun, "output" | "verdict">;

/** `security` reads both keys and `resultsDir` gets the results file. Neither has a default,
 * so a test cannot reach the real Keychain or `evals/results/` by leaving one out. */
export async function main(args: string[], security: Runner, resultsDir: string): Promise<number> {
  const { values } = parseArgs({
    args,
    options: {
      live: { type: "boolean" },
      k: { type: "string" },
      "max-usd": { type: "string" },
      config: { type: "string" },
    },
  });
  if (!values.live) {
    console.error("usage: npm run eval:golden -- --live [--k 3] [--max-usd 2] [--config <provider.toml>]");
    console.error("This calls the live model and costs money: only the owner runs it.");
    return 2;
  }
  const k = values.k === undefined ? DEFAULT_K : Number(values.k);
  const maxUsd = values["max-usd"] === undefined ? DEFAULT_MAX_USD : Number(values["max-usd"]);
  if (!Number.isInteger(k) || k < 1 || !(maxUsd > 0)) {
    console.error("--k must be a whole number of at least 1 and --max-usd a positive number");
    return 2;
  }

  const golden = loadGolden();
  const dataset = loadDataset("v1");
  const problems = goldenProblems(golden, dataset.documents);
  if (problems.length > 0) {
    console.error(`golden/cases.json:\n  ${problems.join("\n  ")}`);
    return 1;
  }
  const allFiles = dataset.documents.map((doc) => doc.file);
  const corpusRoot = join(REPO_ROOT, golden.corpus);
  const providerFlags = ["--provider", "live", ...(values.config === undefined ? [] : ["--config", resolve(values.config)])];

  // Read once: each read may show a macOS prompt.
  const apiKey = readNebiusKey(security);
  if (apiKey === null) {
    console.error(`Couldn't read the model's API key from Keychain (${nebiusService()}). Check it is there, run this again, and click Allow (not Always Allow) when macOS asks.`);
    return 1;
  }

  const corpora = new Map<string, Corpus>();
  const result: GoldenResult = {
    kind: "golden",
    created_at: new Date().toISOString(),
    k,
    max_usd: maxUsd,
    spent_usd: 0,
    stopped: null,
    models: [],
    prompt_versions: [],
    cases: [],
  };
  const finished: GoldenRun[] = [];
  const spent = () => [...corpora.values()].reduce((sum, corpus) => sum + cost(corpus.ws.db), 0);

  // A live call's cost comes from crates/core/pricing.toml; without it the cap cannot be kept.
  const mayRun = (): boolean => {
    if (result.stopped !== null) return false;
    const unpriced = [...corpora.values()].some((corpus) => unpricedCalls(corpus.ws.db) > 0);
    if (unpriced) result.stopped = "a model call has no price in pricing.toml, so the cap cannot be kept";
    else if (!underCap(spent(), maxUsd)) result.stopped = `spend cap of $${maxUsd} reached`;
    return result.stopped === null;
  };

  const corpusFor = (files: string[] | undefined): Corpus | null => {
    const key = files === undefined ? "*" : [...files].sort().join("\n");
    const known = corpora.get(key);
    if (known !== undefined) return known;
    if (!mayRun()) return null;
    const exclude = files === undefined ? [] : allFiles.filter((file) => !files.includes(file));
    const ws = openWorkspace(corpusRoot, exclude);
    const corpus: Corpus = { ws, classified: new Map() };
    corpora.set(key, corpus);
    indexCorpus(ws);
    console.error(`classifying ${files === undefined ? "the corpus" : `${files.length} files`} live...`);
    corpus.classified = classifyLive(ws, providerFlags, apiKey);
    return corpus;
  };

  let file = "";
  try {
    for (const c of golden.cases) {
      const row: CaseResult = { id: c.id, kind: c.kind, runs: 0, passed: 0, not_run: 0, cost_usd: 0, failures: [] };
      result.cases.push(row);
      const corpus = corpusFor(c.kind === "pack" ? c.files : undefined);
      const before = spent();
      // Classification happens once per corpus, so a classify case is one run.
      const runs = c.kind === "classify" ? 1 : k;
      for (let run = 1; run <= runs; run += 1) {
        if (corpus === null || (c.kind !== "classify" && !mayRun())) {
          row.not_run += 1;
          continue;
        }
        const started = performance.now();
        const { output, verdict } = safely(() => runCase(c, corpus, providerFlags, apiKey));
        if (c.kind !== "classify") (row.run_ms ??= []).push(Math.round(performance.now() - started));
        finished.push({ case: c, run, output, verdict });
        row.runs += 1;
        if (verdict.pass) row.passed += 1;
        else if (!row.failures.includes(verdict.reason)) row.failures.push(verdict.reason);
      }
      row.cost_usd = round6(spent() - before);
      console.error(`${c.id}: ${row.passed}/${row.runs}`);
    }
  } finally {
    result.spent_usd = round6(spent());
    const calls = [...corpora.values()].map((corpus) => answeredCalls(corpus.ws.db));
    result.models = distinct(calls.flatMap((call) => call.models));
    result.prompt_versions = distinct(calls.flatMap((call) => call.prompt_versions));
    result.calls = summarizeCalls([...corpora.values()].flatMap((corpus) => callRows(corpus.ws.db)));
    for (const corpus of corpora.values()) closeWorkspace(corpus.ws);
    mkdirSync(resultsDir, { recursive: true });
    file = join(resultsDir, `${result.created_at.slice(0, 19).replaceAll(":", "-")}Z.json`);
    writeFileSync(file, `${JSON.stringify(result, null, 2)}\n`);
    console.log(formatTable(result));
    console.log(`\nwrote ${relative(REPO_ROOT, file)}`);
  }
  // After the local file is written, so a failed upload loses nothing.
  console.log(await uploadGolden(goldenEval(result, finished, basename(file)), () => readBraintrustKey(security)));
  return 0;
}

function runCase(c: GoldenCase, corpus: Corpus, providerFlags: string[], apiKey: string): Outcome {
  if (c.kind === "classify") return scored(c, corpus.classified.get(c.file));
  const common = ["--owner", c.owner, "--as-of", c.as_of, "--packs-dir", join(REPO_ROOT, "packs"), "--db", corpus.ws.db, "--json", ...providerFlags];
  if (c.kind === "pack") {
    const target = c.types === undefined ? [c.pack ?? ""] : ["--types", c.types.join(",")];
    const out = runDocpack(["pack", ...target, ...common], apiKey);
    return typeof out === "string" ? failed(out) : scored(c, packRun(corpus.ws, out));
  }
  const out = runDocpack(["ask", c.question, ...common], apiKey);
  return typeof out === "string" ? failed(out) : scored(c, askRun(corpus.ws, out));
}

function scored(c: GoldenCase, output: RunOutput | undefined): Outcome {
  return { output: output ?? null, verdict: scoreRun(c, output) };
}

function failed(reason: string): Outcome {
  return { output: null, verdict: { pass: false, reason } };
}

/** A run that throws (unexpected output) is one failed run, not the end of a paid session. */
function safely(score: () => Outcome): Outcome {
  try {
    return score();
  } catch (error) {
    // The full message stays on this screen only.
    console.error(error instanceof Error ? error.message.split("\n")[0] : error);
    return { output: null, verdict: thrownVerdict(error) };
  }
}

function classifyLive(ws: Workspace, providerFlags: string[], apiKey: string): Map<string, Record<string, unknown>> {
  const out = runDocpack(["classify", "--db", ws.db, "--json", ...providerFlags], apiKey);
  if (typeof out === "string") throw new Error(out);
  const files = (out as { files: Array<Record<string, unknown> & { path: string }> }).files;
  // Relative paths only: the absolute temp path holds the user's name, and runs go to Braintrust.
  return new Map(files.map((file) => {
    const path = relativeTo(ws.corpusDir, file.path);
    return [path, { ...file, path }];
  }));
}

function packRun(ws: Workspace, raw: unknown): PackRun {
  const out = raw as { planned_by: string; requirements: Array<{ id: string; chosen: Array<{ path: string }> }> };
  const slots: Record<string, string[]> = {};
  for (const req of out.requirements) slots[req.id] = req.chosen.map((file) => relativeTo(ws.corpusDir, file.path));
  return { planned_by: out.planned_by, slots };
}

function askRun(ws: Workspace, raw: unknown): AskRun {
  const out = raw as { answer: string; turns: number; documents: Array<{ path: string }> };
  return { answer: out.answer, turns: out.turns, cited: out.documents.map((doc) => relativeTo(ws.corpusDir, doc.path)) };
}

/** Each `docpack` run stores one trace row per model call, with its cost (spec §9). */
function query<T>(db: string, sql: string): T[] {
  const database = new DatabaseSync(db, { readOnly: true });
  try {
    return database.prepare(sql).all() as T[];
  } finally {
    database.close();
  }
}

function cost(db: string): number {
  return query<{ usd: number | null }>(db, "SELECT SUM(cost_usd) AS usd FROM traces")[0]?.usd ?? 0;
}

function unpricedCalls(db: string): number {
  return query<{ n: number }>(db, "SELECT COUNT(*) AS n FROM traces WHERE status = 'ok' AND cost_usd IS NULL AND provider != 'heuristic'")[0].n;
}

function answeredCalls(db: string): { models: string[]; prompt_versions: string[] } {
  const rows = query<{ model: string; prompt_version: string | null }>(
    db,
    "SELECT DISTINCT model, prompt_version FROM traces WHERE status = 'ok'",
  );
  return {
    models: rows.map((row) => row.model),
    prompt_versions: rows.flatMap((row) => (row.prompt_version === null ? [] : [row.prompt_version])),
  };
}

/** Every traced call, failed ones too. */
function callRows(db: string): CallRow[] {
  return query<CallRow>(db, "SELECT step, model, fallback_level, error_kind, latency_ms FROM traces");
}

function distinct(values: string[]): string[] {
  return [...new Set(values)].sort();
}

function round6(value: number): number {
  return Math.round(value * 1e6) / 1e6;
}
