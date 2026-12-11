// Runs the chat agent through the CLI (docs/cli.md): `aidm pack` and `aidm ask --json`.
// Each case and run has its own cassette folder, so k recorded runs can differ (ADR 0007).
import { spawnSync } from "node:child_process";
import { join } from "node:path";
import type { AskOutput, PackOutput } from "./agent-suites.ts";
import type { ClassifyRun, Workspace } from "./aidm.ts";
import {
  classifyIndexed,
  closeWorkspace,
  indexCorpus,
  MACOS_ONLY,
  openWorkspace,
  relativeTo,
  replayProblems,
} from "./aidm.ts";
import type { PackCase, QaCase } from "./datasets.ts";
import { aidmBinary, REPO_ROOT } from "./paths.ts";

/** Who answers the agent: `replay` the set, or record into it from `mock` (free) or `live`
 * (costs money, owner only). The set's `provider.toml` names the model, else the default. */
export type AgentMode =
  | { kind: "replay"; set: string }
  | { kind: "mock"; set: string; script: string }
  | { kind: "live"; set: string };

export type Suite = "pack" | "qa";

export const MOCK_SET = "evals/cassettes/agent-mock";
export const LIVE_SET = "evals/cassettes/agent-v1";

/**
 * Where `eval:record` writes, relative to the repo root, or why it refuses. Mock runs only
 * ever go to the mock set: in any other they would sit under a real model's keys.
 */
export function recordSet(options: { mock?: boolean; live?: boolean; set?: string }): { set: string } | { error: string } {
  if (options.mock === options.live) return { error: "usage: npm run eval:record -- --mock | --live [--set <dir>]" };
  if (options.mock && options.set !== undefined) return { error: `--mock always records into ${MOCK_SET}` };
  return { set: options.mock ? MOCK_SET : (options.set ?? LIVE_SET) };
}

/** The cassette folder of one run (`run` counts from 1). */
export function runDir(set: string, suite: Suite, caseId: string, run: number): string {
  return join(set, suite, caseId, `run-${run}`);
}

function providerArgs(mode: AgentMode, dir: string): string[] {
  const config = ["--config", join(mode.set, "provider.toml")];
  if (mode.kind === "replay") return [...config, "--replay", dir];
  if (mode.kind === "mock") return [...config, "--provider", "mock", "--mock-script", mode.script, "--record", dir];
  return [...config, "--provider", "live", "--record", dir];
}

export function packArgs(c: PackCase, db: string, mode: AgentMode, run: number): string[] {
  const pack = c.types === undefined ? [c.pack ?? ""] : ["--types", c.types.join(",")];
  return [
    "pack",
    ...pack,
    "--owner", c.owner,
    "--as-of", c.as_of,
    "--packs-dir", join(REPO_ROOT, "packs"),
    "--db", db,
    "--json",
    ...providerArgs(mode, runDir(mode.set, "pack", c.id, run)),
  ];
}

export function askArgs(c: QaCase, db: string, mode: AgentMode, run: number): string[] {
  return [
    "ask", c.question,
    "--owner", c.owner,
    "--as-of", c.as_of,
    "--packs-dir", join(REPO_ROOT, "packs"),
    "--db", db,
    "--json",
    ...providerArgs(mode, runDir(mode.set, "qa", c.id, run)),
  ];
}

/** A live run reads the real Keychain key, so it gets the real environment. */
function envFor(ws: Workspace, mode: AgentMode): NodeJS.ProcessEnv {
  return mode.kind === "live" ? process.env : ws.env;
}

function runJson(ws: Workspace, mode: AgentMode, args: string[], what: string): unknown {
  const run = spawnSync(aidmBinary(), args, { env: envFor(ws, mode), encoding: "utf8", maxBuffer: 16 * 1024 * 1024 });
  if (run.status !== 0 || run.stdout.trim() === "") {
    throw new Error(`${what} failed (exit ${run.status}): ${run.stderr.trim()}`);
  }
  return JSON.parse(run.stdout);
}

export function runPack(ws: Workspace, c: PackCase, mode: AgentMode, run: number): PackOutput {
  const out = runJson(ws, mode, packArgs(c, ws.db, mode, run), `pack ${c.id} run ${run}`) as PackOutput;
  return {
    planned_by: out.planned_by,
    requirements: out.requirements.map((req) => ({
      id: req.id,
      status: req.status,
      chosen: req.chosen.map((file) => ({ path: relativeTo(ws.corpusDir, file.path) })),
    })),
  };
}

export function runAsk(ws: Workspace, c: QaCase, mode: AgentMode, run: number): AskOutput {
  const out = runJson(ws, mode, askArgs(c, ws.db, mode, run), `ask ${c.id} run ${run}`) as AskOutput;
  return {
    answer: out.answer,
    documents: out.documents.map((doc) => ({ id: doc.id, path: relativeTo(ws.corpusDir, doc.path) })),
  };
}

/** The corpus without the macOS-only files, classified from `cassettes`: doc ids count
 * classified files, so cassette keys stay the same on macOS and in Ubuntu CI. */
export function openAgentWorkspace(corpus: string, cassettes: string): { ws: Workspace; classified: ClassifyRun } {
  const ws = openWorkspace(corpus, MACOS_ONLY.map(([file]) => file));
  try {
    indexCorpus(ws);
    const classified = classifyIndexed(ws, { kind: "replay", cassettes });
    const problems = replayProblems(classified, "darwin");
    if (problems.length > 0) throw new Error(`classify for the agent suites: ${problems.join("; ")}`);
    return { ws, classified };
  } catch (error) {
    closeWorkspace(ws);
    throw error;
  }
}
