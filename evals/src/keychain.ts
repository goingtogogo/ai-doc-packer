// The Braintrust API key lives in macOS Keychain only (CLAUDE.md "Privacy"), never in a
// file or an environment variable. Only `npm run eval:upload` reads it, run by the owner.
import { spawnSync } from "node:child_process";

export const BRAINTRUST_SERVICE = "aidm-braintrust";

/** Runs a command and returns its exit code and stdout. Swapped out in tests. */
export type Runner = (command: string, args: string[]) => { status: number | null; stdout: string };

const runSecurity: Runner = (command, args) => {
  const run = spawnSync(command, args, { encoding: "utf8" });
  return { status: run.status, stdout: run.stdout ?? "" };
};

/**
 * Reads the key from the Keychain item with service `aidm-braintrust`. The key is
 * returned, never printed or logged; the error never holds it either.
 */
export function readBraintrustKey(run: Runner = runSecurity): string {
  const result = run("security", ["find-generic-password", "-s", BRAINTRUST_SERVICE, "-w"]);
  const key = result.stdout.trim();
  if (result.status !== 0 || key === "") {
    throw new Error(
      `no Braintrust key in Keychain (service ${BRAINTRUST_SERVICE}); see evals/README.md ` +
        `to add it`,
    );
  }
  return key;
}
