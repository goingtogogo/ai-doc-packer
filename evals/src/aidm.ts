// Runs the product through its CLI contract (docs/cli.md, ADR 0002): `aidm index`, then
// `aidm classify --json`. Never with `--provider live`: evals in tests and CI are free.
import { spawnSync } from "node:child_process";
import { cpSync, mkdirSync, mkdtempSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, relative, sep } from "node:path";
import { DatabaseSync } from "node:sqlite";
import type { Fields } from "./dataset.ts";
import { aidmBinary } from "./paths.ts";

/** One file of `aidm classify --json`, with `path` made relative to the corpus. */
export interface ClassifiedFile extends Fields {
  path: string;
  hash: string;
  confidence: number;
  evidence: string | null;
  fallback_level: number;
  model: string;
  prompt_version: string | null;
}

export interface ClassifyError {
  path: string;
  reason: string;
}

export interface ClassifyOutput {
  files: ClassifiedFile[];
  errors: ClassifyError[];
}

/**
 * Who answers the model calls.
 * - `replay`: the recorded replies in `cassettes`; a request with no cassette is a miss.
 * - `heuristic`: the no-LLM baseline. There is no flag for it, so this gives the mock
 *   provider an empty script: every model call fails, and the fallback chain ends at the
 *   heuristic classifier (`fallback_level` 3). Images and scanned pages need the vision
 *   model, so they fail to extract and count as errors, as they would with no model.
 */
export type Mode = { kind: "replay"; cassettes: string } | { kind: "heuristic" };

export interface ClassifyRun {
  output: ClassifyOutput;
  exitCode: number;
  stderr: string;
  /** Prompt versions of the model calls that got an answer in this run, sorted. */
  promptVersions: string[];
}

/** A fresh temp folder with its own index and HOME, so no run reuses another's extraction
 * cache (spec §7.2): the heuristic baseline must never get the model's transcriptions. */
export interface Workspace {
  dir: string;
  db: string;
  /** The corpus as indexed: canonical, so it matches the absolute paths the index stores. */
  corpusDir: string;
  env: NodeJS.ProcessEnv;
}

/** Opens a workspace on `corpus`, or on a copy without `exclude` (corpus-relative paths). */
export function openWorkspace(corpus: string, exclude: readonly string[] = []): Workspace {
  const dir = realpathSync(mkdtempSync(join(tmpdir(), "aidm-evals-")));
  const home = join(dir, "home");
  mkdirSync(home);
  let corpusDir = realpathSync(corpus);
  if (exclude.length > 0) {
    const copy = join(dir, "corpus");
    const skip = new Set(exclude.map((file) => join(corpusDir, file)));
    cpSync(corpusDir, copy, { recursive: true, filter: (source) => !skip.has(source) });
    corpusDir = copy;
  }
  const env = {
    ...process.env,
    HOME: home,
    // On Linux the cache and data folders follow these when they are set.
    XDG_CACHE_HOME: join(home, ".cache"),
    XDG_DATA_HOME: join(home, ".local", "share"),
    // A Keychain service that holds no key, so no run can ever read the real one.
    AIDM_KEYCHAIN_SERVICE: "aidm-evals-no-key",
  };
  return { dir, db: join(dir, "index.sqlite"), corpusDir, env };
}

export function closeWorkspace(ws: Workspace): void {
  rmSync(ws.dir, { recursive: true, force: true });
}

/** `aidm index` on the workspace's corpus. */
export function indexCorpus(ws: Workspace): void {
  const index = spawnSync(aidmBinary(), ["index", ws.corpusDir, "--db", ws.db, "--json"], {
    env: ws.env,
    encoding: "utf8",
  });
  if (index.error) {
    throw new Error(`cannot run ${aidmBinary()} (build it with \`cargo build -p aidm-cli\`, or set AIDM_BIN): ${index.error.message}`);
  }
  if (index.status !== 0) {
    throw new Error(`aidm index failed (exit ${index.status}): ${index.stderr}`);
  }
}

/** Indexes `corpus` and classifies it in a workspace of its own. */
export function runClassify(corpus: string, mode: Mode): ClassifyRun {
  const ws = openWorkspace(corpus);
  try {
    indexCorpus(ws);
    return classifyIndexed(ws, mode);
  } finally {
    closeWorkspace(ws);
  }
}

/** `aidm classify --json` on an indexed workspace. */
export function classifyIndexed(ws: Workspace, mode: Mode): ClassifyRun {
  // A config file that does not exist means the built-in defaults, which name the model
  // the cassettes were recorded with. A real provider.toml could name another model.
  const args = ["classify", "--db", ws.db, "--config", join(ws.dir, "provider.toml"), "--json"];
  if (mode.kind === "replay") {
    args.push("--replay", mode.cassettes);
  } else {
    const script = join(ws.dir, "empty-script.json");
    writeFileSync(script, "[]\n");
    args.push("--provider", "mock", "--mock-script", script);
  }
  const classify = spawnSync(aidmBinary(), args, {
    env: ws.env,
    encoding: "utf8",
    maxBuffer: 64 * 1024 * 1024,
  });
  // With exit 1 from a replay miss, stdout still holds the partial result; with any
  // other failure it is empty (docs/cli.md).
  if (classify.stdout.trim() === "") {
    throw new Error(`aidm classify printed nothing (exit ${classify.status}): ${classify.stderr}`);
  }
  const raw = JSON.parse(classify.stdout) as ClassifyOutput;
  return {
    output: {
      files: raw.files.map((file) => ({ ...file, path: relativeTo(ws.corpusDir, file.path) })),
      errors: raw.errors.map((error) => ({ ...error, path: relativeTo(ws.corpusDir, error.path) })),
    },
    exitCode: classify.status ?? 1,
    stderr: classify.stderr,
    promptVersions: answeredPromptVersions(ws.db),
  };
}

/**
 * The prompt versions the run really used, read from the `traces` table `aidm classify`
 * writes to its index database (spec §9): one row per model call. Only calls that got an
 * answer count, so a heuristic run, whose calls all fail, used none. The JSON output names
 * only the classify prompt; the transcribe prompt shows up here only.
 */
function answeredPromptVersions(db: string): string[] {
  const database = new DatabaseSync(db, { readOnly: true });
  try {
    const rows = database
      .prepare("SELECT DISTINCT prompt_version FROM traces WHERE status = 'ok' AND prompt_version IS NOT NULL ORDER BY 1")
      .all() as Array<{ prompt_version: string }>;
    return rows.map((row) => row.prompt_version);
  } finally {
    database.close();
  }
}

/**
 * The CLI prints absolute paths; the dataset and the results file use paths relative to
 * the corpus. Results are committed, so an absolute path (with the user's home folder)
 * must never reach them.
 */
export function relativeTo(corpusDir: string, path: string): string {
  const rel = relative(corpusDir, path);
  if (rel.startsWith("..") || rel === path) {
    throw new Error(`a file outside the corpus: ${rel}`);
  }
  return rel.split(sep).join("/");
}

/**
 * Files that only extract on macOS, with the exact error each gives elsewhere: HEIC needs
 * `sips`, and scanned PDF pages need CoreGraphics. The same list as
 * `crates/cli/tests/replay_v1.rs`. Off macOS (the Ubuntu CI job) they fail before any
 * model call, so they are errors, never replay misses.
 */
export const MACOS_ONLY: ReadonlyArray<readonly [string, string]> = [
  ["jordan/IMG_0412.HEIC", "converting images is not supported on this platform"],
  ["jordan/scan-2026-12-02.pdf", "rendering PDFs is not supported on this platform"],
  ["priya/Scan 14.pdf", "rendering PDFs is not supported on this platform"],
];

/**
 * What is wrong with a replay run, or an empty list. A replay must exit 0 (a miss exits
 * 1), answer every file from a cassette (`fallback_level` 0) and have no errors, except
 * the macOS-only files when not on macOS.
 */
export function replayProblems(run: ClassifyRun, platform: string): string[] {
  const problems: string[] = [];
  if (run.exitCode !== 0) {
    problems.push(`aidm classify --replay exited ${run.exitCode}: ${run.stderr.trim()}`);
  }
  for (const file of run.output.files) {
    if (file.fallback_level !== 0) {
      problems.push(`${file.path}: answered at fallback_level ${file.fallback_level}, not from a cassette`);
    }
  }
  for (const error of run.output.errors) {
    const allowed =
      platform !== "darwin" &&
      MACOS_ONLY.some(([file, reason]) => file === error.path && reason === error.reason);
    if (!allowed) {
      problems.push(`${error.path}: ${error.reason}`);
    }
  }
  return problems;
}

/**
 * What is wrong with a heuristic run. Every answer must come from the heuristic: if the
 * mock ever stops failing an empty script, this says so instead of quietly changing the
 * baseline.
 */
export function heuristicProblems(run: ClassifyRun): string[] {
  const problems: string[] = [];
  if (run.exitCode !== 0) {
    problems.push(`aidm classify (heuristic) exited ${run.exitCode}: ${run.stderr.trim()}`);
  }
  for (const file of run.output.files) {
    if (file.fallback_level !== 3) {
      problems.push(`${file.path}: answered at fallback_level ${file.fallback_level}, not by the heuristic`);
    }
  }
  return problems;
}

/** One pair of `aidm dupes --json`, with paths relative to the corpus. */
export interface DupePair {
  first: string;
  second: string;
  kind: "exact" | "near";
  overlap: number | null;
}

/** `aidm dupes --json` on a classified workspace: every pair of every group. */
export function runDupes(ws: Workspace): DupePair[] {
  const dupes = spawnSync(aidmBinary(), ["dupes", "--db", ws.db, "--json"], { env: ws.env, encoding: "utf8" });
  if (dupes.status !== 0) {
    throw new Error(`aidm dupes failed (exit ${dupes.status}): ${dupes.stderr}`);
  }
  const raw = JSON.parse(dupes.stdout) as { groups: Array<{ pairs: DupePair[] }> };
  return raw.groups.flatMap((group) =>
    group.pairs.map((pair) => ({
      ...pair,
      first: relativeTo(ws.corpusDir, pair.first),
      second: relativeTo(ws.corpusDir, pair.second),
    })),
  );
}

/** The models and prompt versions of the agent calls that got an answer, from the traces. */
export function agentCalls(db: string): { models: string[]; prompt_versions: string[] } {
  const database = new DatabaseSync(db, { readOnly: true });
  try {
    const rows = database
      .prepare("SELECT DISTINCT model, prompt_version FROM traces WHERE status = 'ok' AND prompt_version LIKE 'agent-%'")
      .all() as Array<{ model: string; prompt_version: string }>;
    return {
      models: [...new Set(rows.map((row) => row.model))].sort(),
      prompt_versions: [...new Set(rows.map((row) => row.prompt_version))].sort(),
    };
  } finally {
    database.close();
  }
}
