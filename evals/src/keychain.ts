// The API keys live in macOS Keychain only (CLAUDE.md "Privacy"), never in a file or an
// environment variable. Only a live golden run reads them.
import { spawnSync } from "node:child_process";

export const BRAINTRUST_SERVICE = "aidm-braintrust";
export const NEBIUS_SERVICE = "aidm-nebius";

/** Apple's tool by its full path: `npm run` puts node_modules/.bin first on PATH, so a
 * dependency's program named `security` would run instead. */
const SECURITY = "/usr/bin/security";

/** Runs a command and returns its exit code and stdout. Swapped out in tests. */
export type Runner = (command: string, args: string[]) => { status: number | null; stdout: string };

export const runSecurity: Runner = (command, args) => {
  const run = spawnSync(command, args, { encoding: "utf8" });
  return { status: run.status, stdout: run.stdout ?? "" };
};

/** The key in the Keychain item with service `aidm-braintrust`, or null if there is none. */
export function readBraintrustKey(run: Runner = runSecurity): string | null {
  return readKey(BRAINTRUST_SERVICE, run);
}

/** The Keychain service of the model's key: `AIDM_KEYCHAIN_SERVICE` if set, as in `docpack`. */
export function nebiusService(): string {
  return process.env.AIDM_KEYCHAIN_SERVICE || NEBIUS_SERVICE;
}

/** The model's key, or null if there is none or macOS was not allowed to give it. */
export function readNebiusKey(run: Runner = runSecurity): string | null {
  return readKey(nebiusService(), run);
}

function readKey(service: string, run: Runner): string | null {
  const result = run(SECURITY, ["find-generic-password", "-s", service, "-w"]);
  const key = result.stdout.trim();
  return result.status === 0 && key !== "" ? key : null;
}
