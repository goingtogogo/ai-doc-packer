// Runs the product through its CLI contract (docs/cli.md, ADR 0002) in a temp workspace.
import { spawnSync } from "node:child_process";
import { cpSync, mkdirSync, mkdtempSync, realpathSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, relative, sep } from "node:path";
import { docpackBinary } from "./paths.ts";

/** A fresh temp folder with its own index and HOME, so no run reuses another run's index
 * or extraction cache (spec §7.2). */
export interface Workspace {
  dir: string;
  db: string;
  /** The corpus as indexed: canonical, so it matches the absolute paths the index stores. */
  corpusDir: string;
  env: NodeJS.ProcessEnv;
}

/** Opens a workspace on `corpus`, or on a copy without `exclude` (corpus-relative paths). */
export function openWorkspace(corpus: string, exclude: readonly string[] = []): Workspace {
  const dir = realpathSync(mkdtempSync(join(tmpdir(), "doc-packer-evals-")));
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

/** `docpack index` on the workspace's corpus. */
export function indexCorpus(ws: Workspace): void {
  const index = spawnSync(docpackBinary(), ["index", ws.corpusDir, "--db", ws.db, "--json"], {
    env: ws.env,
    encoding: "utf8",
  });
  if (index.error) {
    throw new Error(`cannot run ${docpackBinary()} (build it with \`cargo build -p doc-packer-cli\`, or set AIDM_BIN): ${index.error.message}`);
  }
  if (index.status !== 0) {
    throw new Error(`docpack index failed (exit ${index.status}): ${index.stderr}`);
  }
}

/** The JSON a live `docpack` printed, or why it failed (never what it printed: that may quote
 * the provider). The key goes through stdin: other programs can see arguments and env vars. */
export function runDocpack(args: string[], apiKey: string): unknown {
  const run = spawnSync(docpackBinary(), [...args, "--key-from-stdin"], {
    input: apiKey,
    env: process.env,
    encoding: "utf8",
    maxBuffer: 64 * 1024 * 1024,
  });
  if (run.error) throw new Error(`cannot run ${docpackBinary()}: build it with \`cargo build -p doc-packer-cli\``);
  if (run.status !== 0 || run.stdout.trim() === "") return `docpack ${args[0]} exited ${run.status}`;
  const notJson = `docpack ${args[0]} did not print a JSON object`;
  let out: unknown;
  try {
    out = JSON.parse(run.stdout);
  } catch {
    // The parse error quotes what docpack printed, and its message would reach the console.
    return notJson;
  }
  // A string here would be taken for a failure reason, and saved.
  if (typeof out !== "object" || out === null || Array.isArray(out)) return notJson;
  // Compared as JSON text after parsing, so an escaped key is found too.
  if (JSON.stringify(out).includes(JSON.stringify(apiKey).slice(1, -1))) {
    return `docpack ${args[0]} printed the API key, so its output was dropped`;
  }
  return out;
}

/**
 * The CLI prints absolute paths; the dataset and the results file use paths relative to
 * the corpus. Results are committed, so an absolute path (with the user's home folder)
 * must never reach them.
 */
export function relativeTo(corpusDir: string, path: string): string {
  const rel = relative(corpusDir, path);
  if (rel.startsWith("..") || rel === path) {
    throw new Error("a file outside the corpus");
  }
  return rel.split(sep).join("/");
}
