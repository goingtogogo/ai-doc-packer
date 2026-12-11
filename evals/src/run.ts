// `npm run eval [-- --out <dir>]`: runs the classify, extract and dupes suites on replay,
// with the heuristic baseline alongside, then the pack and Q&A suites k times from the
// agent cassette set (eval.config.json), and writes evals/results/<timestamp>.json.
// It never calls a live provider or Braintrust: replay and the mock provider only.
import { spawnSync } from "node:child_process";
import { mkdirSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { parseArgs } from "node:util";
import { openAgentWorkspace, runAsk, runPack } from "./agent.ts";
import type { AskOutput, PackOutput } from "./agent-suites.ts";
import { packSuite, qaSuite } from "./agent-suites.ts";
import type { ClassifyRun } from "./aidm.ts";
import {
  agentCalls,
  classifyIndexed,
  closeWorkspace,
  heuristicProblems,
  indexCorpus,
  MACOS_ONLY,
  openWorkspace,
  replayProblems,
  runClassify,
  runDupes,
} from "./aidm.ts";
import { loadConfig } from "./config.ts";
import { loadDataset } from "./dataset.ts";
import { loadDuplicateGroups, loadPackCases, loadQaCases } from "./datasets.ts";
import { dupesSuite } from "./dupes-suite.ts";
import { aidmBinary, REPO_ROOT, RESULTS_DIR } from "./paths.ts";
import type { AgentResult, EvalResult, RunSummary } from "./results.ts";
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

  // The model run keeps its workspace open: the dupes suite reads its index.
  const modelWs = openWorkspace(corpus);
  let modelRun: ClassifyRun;
  let dupesFound;
  try {
    indexCorpus(modelWs);
    modelRun = classifyIndexed(modelWs, { kind: "replay", cassettes: join(REPO_ROOT, CASSETTES) });
    dupesFound = runDupes(modelWs);
  } finally {
    closeWorkspace(modelWs);
  }
  const heuristicRun = runClassify(corpus, { kind: "heuristic" });

  const problems = [...replayProblems(modelRun, process.platform), ...heuristicProblems(heuristicRun)];
  if (problems.length > 0) {
    console.error("eval failed; no result written:");
    for (const problem of problems) console.error(`  ${problem}`);
    return 1;
  }

  let agent: AgentResult;
  try {
    agent = runAgentSuites(corpus);
  } catch (error) {
    console.error(`eval failed; no result written:\n  ${(error as Error).message}`);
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
    dupes: dupesSuite(loadDuplicateGroups(DATASET_VERSION), dupesFound),
    agent,
  };

  mkdirSync(outDir, { recursive: true });
  const path = join(outDir, resultFileName(createdAt));
  writeFileSync(path, `${JSON.stringify(result, null, 2)}\n`);

  printSummary(result);
  console.log(`\nwrote ${path}`);
  return 0;
}

/** Every pack and Q&A case, k times, each run from its own cassette folder. */
function runAgentSuites(corpus: string): AgentResult {
  const config = loadConfig();
  const set = { kind: "replay" as const, set: join(REPO_ROOT, config.agent_cassettes) };
  const packCases = loadPackCases(DATASET_VERSION);
  const qaCases = loadQaCases(DATASET_VERSION);
  const runs = Array.from({ length: config.k }, (_, i) => i + 1);

  const { ws } = openAgentWorkspace(corpus, join(REPO_ROOT, CASSETTES));
  try {
    const packRuns: PackOutput[][] = packCases.map((c) => runs.map((run) => runPack(ws, c, set, run)));
    const qaRuns: AskOutput[][] = qaCases.map((c) => runs.map((run) => runAsk(ws, c, set, run)));
    return {
      cassettes: config.agent_cassettes,
      ...agentCalls(ws.db),
      k: config.k,
      corpus_excludes: MACOS_ONLY.map(([file]) => file),
      pack: packSuite(packCases, packRuns),
      qa: qaSuite(qaCases, qaRuns),
    };
  } finally {
    closeWorkspace(ws);
  }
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

  const { dupes, agent } = result;
  console.log(`\ndupes (${dupes.pairs} pairs, ${dupes.near_pairs} near)`);
  console.log(`  all pairs  precision ${dupes.all.precision.toFixed(3)}  recall ${dupes.all.recall.toFixed(3)}`);
  console.log(`  near pairs precision ${dupes.near.precision.toFixed(3)}  recall ${dupes.near.recall.toFixed(3)}`);
  console.log(`  hash only  precision ${dupes.hash_only.precision.toFixed(3)}  recall ${dupes.hash_only.recall.toFixed(3)}`);
  for (const pair of dupes.missed) console.log(`  missed: ${pair}`);

  const { pack, qa } = agent;
  console.log(`\nagent: ${agent.cassettes} (${agent.models.join(", ")}), k = ${agent.k}`);
  console.log(`  pack: ${pack.cases} cases, precision ${pack.precision.toFixed(3)}, recall ${pack.recall.toFixed(3)}, exact ${pack.exact_pack_rate.toFixed(3)}, violations caught ${pack.violation_catch_rate.toFixed(3)}, pass rate ${pack.pass_rate.toFixed(3)}`);
  console.log(`  qa:   ${qa.cases} cases, answer ${qa.answer_accuracy.toFixed(3)}, citation ${qa.citation_accuracy.toFixed(3)}, pass rate ${qa.pass_rate.toFixed(3)}`);
}

process.exitCode = main();
