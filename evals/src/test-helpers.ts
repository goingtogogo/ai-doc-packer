// Shared by the tests: a stand-in for `docpack`, and what was printed to the console.
import { chmodSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import type { TestContext } from "node:test";

/** Points AIDM_BIN at a small Node script standing in for `docpack`. */
export function fakeDocpack(t: TestContext, script: string): void {
  const dir = mkdtempSync(join(tmpdir(), "fake-docpack-"));
  const bin = join(dir, "docpack");
  writeFileSync(bin, `#!${process.execPath}\n${script}`);
  chmodSync(bin, 0o755);
  const before = process.env.AIDM_BIN;
  process.env.AIDM_BIN = bin;
  t.after(() => {
    if (before === undefined) delete process.env.AIDM_BIN;
    else process.env.AIDM_BIN = before;
    rmSync(dir, { recursive: true, force: true });
  });
}

/** Catches what the code under test prints to the console, and returns it as one text. */
export function consoleText(t: TestContext): () => string {
  const lines: string[] = [];
  for (const method of ["log", "info", "warn", "error"] as const) {
    t.mock.method(console, method, (...args: unknown[]) => lines.push(args.map(String).join(" ")));
  }
  return () => lines.join("\n");
}
