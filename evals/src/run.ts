// `npm run eval [-- --out <dir>]`: runs the classify and extract suites on replay, with
// the heuristic baseline alongside, and writes evals/results/<timestamp>.json.
// It never calls a live provider or Braintrust: replay and the mock provider only.
import { spawnSync } from "node:child_process";
import { mkdirSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { parseArgs } from "node:util";
import { heuristicProblems, replayProblems, runClassify } from "./aidm.ts";
import { loadDataset } from "./dataset.ts";
import { aidmBinary, REPO_ROOT, RESULTS_DIR } from "./paths.ts";
import type { EvalResult, RunSummary } from "./results.ts";
import { caseRows, resultFileName, summarize } from "./results.ts";
import { buildCases } from "./suites.ts";

const DATASET_VERSION = "v1";
const CASSETTES = "evals/cassettes/v1";

function main(): number {
  const { values } = parseArgs({ options: { out: { type: "string" } } });
  // CI passes a temp folder: only the owner's runs land in evals/results/.
  const outDir = values.out === undefined ? RESULTS_DIR : resolve(values.out);

  const dataset = loadDataset(DATASET_VERSION);
  const corpus = join(REPO_ROOT, dataset.corpus);

  const modelRun = runClassify(corpus, { kind: "replay", cassettes: join(REPO_ROOT, CASSETTES) });
  const heuristicRun = runClassify(corpus, { kind: "heuristic" });

  const problems = [...replayProblems(modelRun, process.platform), ...heuristicProblems(heuristicRun)];
  if (problems.length > 0) {
    console.error("eval failed; no result written:");
    for (const problem of problems) console.error(`  ${problem}`);
    return 1;
  }

  const modelCases = buildCases(dataset.documents, modelRun.output);
  const heuristicCases = buildCases(dataset.documents, heuristicRun.output);
  const model = summarize(modelRun, modelCases);
  const heuristic = summarize(heuristicRun, heuristicCases);

  const createdAt = new Date().toISOString();
  const result: EvalResult = {
    created_at: createdAt,
    dataset: {
      version: dataset.version,
      as_of: dataset.as_of,
      corpus: dataset.corpus,
      documents: dataset.documents.length,
    },
    platform: process.platform,
    aidm_version: aidmVersion(),
    cassettes: CASSETTES,
    prompt_versions: model.prompt_versions,
    runs: { model, heuristic },
    cases: caseRows(dataset, modelCases, heuristicCases),
  };

  mkdirSync(outDir, { recursive: true });
  const path = join(outDir, resultFileName(createdAt));
  writeFileSync(path, `${JSON.stringify(result, null, 2)}\n`);

  printSummary(result);
  console.log(`\nwrote ${path}`);
  return 0;
}

function aidmVersion(): string {
  const run = spawnSync(aidmBinary(), ["--version"], { encoding: "utf8" });
  return run.stdout.trim();
}

function printSummary(result: EvalResult): void {
  const { model, heuristic } = result.runs;
  console.log(`dataset ${result.dataset.version}, ${result.dataset.documents} documents, ${result.platform}`);
  const rows: Array<[string, (run: RunSummary) => number]> = [
    ["classify accuracy", (r) => r.classify.accuracy],
    ["classify macro-F1", (r) => r.classify.macro_f1],
    ["extract dates", (r) => r.extract.dates.exact_match],
    ["extract tax year", (r) => r.extract.tax_year.exact_match],
    ["extract issuer", (r) => r.extract.issuer.exact_match],
  ];
  console.log(`${"metric".padEnd(20)}${"model".padStart(8)}${"heuristic".padStart(11)}`);
  for (const [name, pick] of rows) {
    console.log(`${name.padEnd(20)}${pick(model).toFixed(3).padStart(8)}${pick(heuristic).toFixed(3).padStart(11)}`);
  }
}

process.exitCode = main();
