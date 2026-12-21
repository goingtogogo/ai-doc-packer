// Paths are resolved from this file, never from the working folder, so the runner
// works from anywhere.
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

export const EVALS_DIR = resolve(dirname(fileURLToPath(import.meta.url)), "..");
export const REPO_ROOT = resolve(EVALS_DIR, "..");
export const RESULTS_DIR = join(EVALS_DIR, "results");

/** The `docpack` binary: `AIDM_BIN`, or the debug build (`cargo build -p doc-packer-cli`). */
export function docpackBinary(): string {
  return process.env.AIDM_BIN ?? join(REPO_ROOT, "target", "debug", "docpack");
}
