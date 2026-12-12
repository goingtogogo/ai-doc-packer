// The Braintrust API key lives in macOS Keychain only (CLAUDE.md "Privacy"), never in a
// file or an environment variable. Only a live golden run reads it.
import { spawnSync } from "node:child_process";

export const BRAINTRUST_SERVICE = "aidm-braintrust";

/** Runs a command and returns its exit code and stdout. Swapped out in tests. */
export type Runner = (command: string, args: string[]) => { status: number | null; stdout: string };

const runSecurity: Runner = (command, args) => {
  const run = spawnSync(command, args, { encoding: "utf8" });
  return { status: run.status, stdout: run.stdout ?? "" };
};

/** The key in the Keychain item with service `aidm-braintrust`, or null if there is none. */
export function readBraintrustKey(run: Runner = runSecurity): string | null {
  const result = run("security", ["find-generic-password", "-s", BRAINTRUST_SERVICE, "-w"]);
  const key = result.stdout.trim();
  return result.status === 0 && key !== "" ? key : null;
}
