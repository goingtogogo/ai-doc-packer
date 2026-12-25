import assert from "node:assert/strict";
import { test } from "node:test";
import { relativeTo, runDocpack } from "./docpack.ts";
import { consoleText, fakeDocpack } from "./test-helpers.ts";

test("paths are made relative to the corpus", () => {
  assert.equal(relativeTo("/repo/corpus", "/repo/corpus/priya/Scan 14.pdf"), "priya/Scan 14.pdf");
  assert.throws(() => relativeTo("/repo/corpus", "/home/me/passport.pdf"), { message: "a file outside the corpus" });
});

const READ_STDIN = `const stdin = require("node:fs").readFileSync(0, "utf8");`;

test("the key reaches docpack through standard input only", (t) => {
  fakeDocpack(t, `${READ_STDIN} console.log(JSON.stringify({ stdin, args: process.argv.slice(2), env: process.env }));`);
  const got = runDocpack(["ask", "--json"], "test-key-not-real") as { stdin: string; args: string[]; env: object };
  assert.equal(got.stdin, "test-key-not-real");
  assert.deepEqual(got.args, ["ask", "--json", "--key-from-stdin"]);
  assert.ok(!JSON.stringify(got.env).includes("test-key-not-real"));
});

test("a failed docpack gives a fixed reason, never what it printed", (t) => {
  fakeDocpack(t, `${READ_STDIN} console.log(stdin); console.error(stdin); process.exitCode = 1;`);
  const printed = consoleText(t);
  assert.equal(runDocpack(["ask", "--json"], "test-key-not-real"), "docpack ask exited 1");
  fakeDocpack(t, `${READ_STDIN} console.log(stdin);`);
  assert.equal(runDocpack(["ask", "--json"], "test-key-not-real"), "docpack ask did not print JSON");
  assert.equal(printed(), "");
});
