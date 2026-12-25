import assert from "node:assert/strict";
import { chmodSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test, type TestContext } from "node:test";
import { relativeTo, runDocpack } from "./docpack.ts";

test("paths are made relative to the corpus", () => {
  assert.equal(relativeTo("/repo/corpus", "/repo/corpus/priya/Scan 14.pdf"), "priya/Scan 14.pdf");
  assert.throws(() => relativeTo("/repo/corpus", "/home/me/passport.pdf"), { message: "a file outside the corpus" });
});

/** Points AIDM_BIN at a small Node script standing in for `docpack`. */
function fakeDocpack(t: TestContext, script: string): void {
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

const READ_STDIN = `const stdin = require("node:fs").readFileSync(0, "utf8");`;

test("the key reaches docpack through standard input only", (t) => {
  fakeDocpack(t, `${READ_STDIN} console.log(JSON.stringify({ stdin, args: process.argv.slice(2), env: process.env }));`);
  const got = runDocpack(["ask", "--json"], "test-key-not-real") as { stdin: string; args: string[]; env: object };
  assert.equal(got.stdin, "test-key-not-real");
  assert.deepEqual(got.args, ["ask", "--json", "--key-from-stdin"]);
  assert.ok(!JSON.stringify(got.env).includes("test-key-not-real"));
});

test("a failed docpack gives its exit code only, never what it printed", (t) => {
  fakeDocpack(t, `${READ_STDIN} console.error(stdin); process.exitCode = 1;`);
  assert.equal(runDocpack(["ask", "--json"], "test-key-not-real"), "docpack ask exited 1");
});
