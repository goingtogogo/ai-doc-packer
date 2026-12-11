// `npm run eval:record -- --mock | --live [--set <dir>]`: records k runs of each agent case.
// --mock rewrites the mock set for free; --live costs money (owner only) and never mixes runs.
import { existsSync, mkdirSync, rmSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { parseArgs } from "node:util";
import type { AgentMode } from "./agent.ts";
import { openAgentWorkspace, recordSet, runAsk, runDir, runPack } from "./agent.ts";
import { closeWorkspace } from "./aidm.ts";
import { loadConfig } from "./config.ts";
import { loadDataset } from "./dataset.ts";
import { loadPackCases, loadQaCases } from "./datasets.ts";
import { docIds, mockAskScript, mockPackScript } from "./mock-agent.ts";
import { REPO_ROOT } from "./paths.ts";

const DATASET_VERSION = "v1";
const CLASSIFY_CASSETTES = "evals/cassettes/v1";

function main(): number {
  const { values } = parseArgs({
    options: { mock: { type: "boolean" }, live: { type: "boolean" }, set: { type: "string" } },
  });
  const target = recordSet(values);
  if ("error" in target) {
    console.error(target.error);
    return 2;
  }
  const set = resolve(REPO_ROOT, target.set);
  const { k } = loadConfig();
  const packCases = loadPackCases(DATASET_VERSION);
  const qaCases = loadQaCases(DATASET_VERSION);

  if (values.mock) {
    rmSync(join(set, "pack"), { recursive: true, force: true });
    rmSync(join(set, "qa"), { recursive: true, force: true });
  } else {
    for (const run of runNumbers(k)) {
      const dirs = [
        ...packCases.map((c) => runDir(set, "pack", c.id, run)),
        ...qaCases.map((c) => runDir(set, "qa", c.id, run)),
      ];
      const taken = dirs.find((dir) => existsSync(dir));
      if (taken !== undefined) {
        console.error(`${taken} already exists: delete it, or record into another --set`);
        return 1;
      }
    }
  }

  const dataset = loadDataset(DATASET_VERSION);
  const { ws, classified } = openAgentWorkspace(join(REPO_ROOT, dataset.corpus), join(REPO_ROOT, CLASSIFY_CASSETTES));
  try {
    const ids = docIds(classified.output.files);
    const scripts = join(ws.dir, "scripts");
    mkdirSync(scripts);
    const modeFor = (name: string, script: unknown[]): AgentMode => {
      if (values.live) return { kind: "live", set };
      const path = join(scripts, `${name}.json`);
      writeFileSync(path, JSON.stringify(script));
      return { kind: "mock", set, script: path };
    };
    for (const run of runNumbers(k)) {
      for (const c of packCases) {
        runPack(ws, c, modeFor(`pack-${c.id}-${run}`, mockPackScript(c, ids, run)), run);
        console.log(`recorded pack ${c.id} run ${run}`);
      }
      for (const c of qaCases) {
        runAsk(ws, c, modeFor(`qa-${c.id}-${run}`, mockAskScript(c, ids, run)), run);
        console.log(`recorded qa ${c.id} run ${run}`);
      }
    }
  } finally {
    closeWorkspace(ws);
  }
  console.log(`\nrecorded into ${set}`);
  return 0;
}

function runNumbers(k: number): number[] {
  return Array.from({ length: k }, (_, i) => i + 1);
}

process.exitCode = main();
