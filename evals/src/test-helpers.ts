// Shared by the tests: a stand-in for `docpack`, and a child process whose whole output is read.
import { execFile } from "node:child_process";
import { chmodSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import type { TestContext } from "node:test";
import { EVALS_DIR } from "./paths.ts";

/** A temp folder, removed after the test. */
export function tempDir(t: TestContext): string {
  const dir = mkdtempSync(join(tmpdir(), "evals-test-"));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  return dir;
}

/** Writes a small Node script standing in for `docpack` and returns its path. */
export function writeFakeDocpack(t: TestContext, script: string): string {
  const bin = join(tempDir(t), "docpack");
  writeFileSync(bin, `#!${process.execPath}\n${script}`);
  chmodSync(bin, 0o755);
  return bin;
}

/** Points AIDM_BIN at a small Node script standing in for `docpack`. */
export function fakeDocpack(t: TestContext, script: string): void {
  const before = process.env.AIDM_BIN;
  process.env.AIDM_BIN = writeFakeDocpack(t, script);
  t.after(() => {
    if (before === undefined) delete process.env.AIDM_BIN;
    else process.env.AIDM_BIN = before;
  });
}

/** Runs TypeScript `code` (imports start at `./src/`) in its own process. Returns all it
 * printed, also what bypasses `console`: a mocked console would miss that. */
export function runChild(code: string, env: NodeJS.ProcessEnv): Promise<{ status: number; printed: string }> {
  const args = ["--import", "tsx", "--input-type=module", "-e", code];
  return new Promise((done) => {
    execFile(process.execPath, args, { cwd: EVALS_DIR, env: { ...process.env, ...env } }, (error, stdout, stderr) => {
      done({ status: error === null ? 0 : Number(error.code), printed: stdout + stderr });
    });
  });
}
