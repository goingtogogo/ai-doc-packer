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

export type KeyProblem = "missing" | "denied" | "unreadable";

/** A key, or why there is none. */
export type KeyRead = { key: string } | { key: null; problem: KeyProblem };

/** What `security` exits with when there is no such item. */
const NOT_FOUND = 44;
/** ... and when macOS could not show its prompt, for example over SSH (-25308 and -25315). */
const NO_PROMPT = [36, 29];

// The readers have no default for `run`, so a test cannot reach the real Keychain by accident.

/** The key in the Keychain item with service `aidm-braintrust`. */
export function readBraintrustKey(run: Runner): KeyRead {
  return readKey(BRAINTRUST_SERVICE, run);
}

/** The Keychain service of the model's key: `AIDM_KEYCHAIN_SERVICE` if set, as in `docpack`. */
export function nebiusService(): string {
  return process.env.AIDM_KEYCHAIN_SERVICE || NEBIUS_SERVICE;
}

/** The model's key, or null if there is none or macOS was not allowed to give it. */
export function readNebiusKey(run: Runner): string | null {
  return readKey(nebiusService(), run).key;
}

function readKey(service: string, run: Runner): KeyRead {
  const { status, stdout } = run(SECURITY, ["find-generic-password", "-s", service, "-w"]);
  const key = stdout.trim();
  if (status === NOT_FOUND || (status === 0 && key === "")) return { key: null, problem: "missing" };
  // A null status means the tool did not start.
  if (status === null || NO_PROMPT.includes(status)) return { key: null, problem: "unreadable" };
  if (status !== 0) return { key: null, problem: "denied" };
  return { key };
}
