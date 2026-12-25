import assert from "node:assert/strict";
import { test } from "node:test";
import { relativeTo, runDocpack } from "./docpack.ts";
import { fakeDocpack, runChild, writeFakeDocpack } from "./test-helpers.ts";

test("paths are made relative to the corpus", () => {
  assert.equal(relativeTo("/repo/corpus", "/repo/corpus/priya/Scan 14.pdf"), "priya/Scan 14.pdf");
  assert.throws(() => relativeTo("/repo/corpus", "/home/me/passport.pdf"), { message: "a file outside the corpus" });
});

const READ_STDIN = `const stdin = require("node:fs").readFileSync(0, "utf8");`;

const KEY = "test-key-not-real";

test("the key reaches docpack through standard input only", (t) => {
  // Printed backwards: output that holds the key is dropped.
  fakeDocpack(t, `${READ_STDIN}
    const backwards = [...stdin].reverse().join("");
    console.log(JSON.stringify({ backwards, args: process.argv.slice(2), env: process.env }));`);
  const got = runDocpack(["ask", "--json"], KEY) as { backwards: string; args: string[] };
  assert.equal(got.backwards, [...KEY].reverse().join(""));
  assert.deepEqual(got.args, ["ask", "--json", "--key-from-stdin"]);
  assert.ok(!JSON.stringify(got).includes(KEY));
});

test("a failed docpack gives its exit code only", (t) => {
  fakeDocpack(t, `${READ_STDIN} console.log(stdin); process.exitCode = 1;`);
  assert.equal(runDocpack(["ask", "--json"], KEY), "docpack ask exited 1");
});

test("output that is not a JSON object gives a fixed reason, never the output", (t) => {
  for (const output of [`stdin`, `JSON.stringify(stdin)`, `JSON.stringify([stdin])`, `"null"`]) {
    fakeDocpack(t, `${READ_STDIN} console.log(${output});`);
    assert.equal(runDocpack(["ask", "--json"], KEY), "docpack ask did not print a JSON object", output);
  }
});

test("a JSON object that holds the key anywhere is dropped", (t) => {
  const outputs = [
    `JSON.stringify({ answer: "Bearer " + stdin })`,
    `JSON.stringify({ documents: [{ [stdin]: 1 }] })`,
    // The first letter written as an escape.
    `'{"answer": "\\\\u0074' + stdin.slice(1) + '"}'`,
  ];
  for (const output of outputs) {
    fakeDocpack(t, `${READ_STDIN} console.log(${output});`);
    assert.equal(runDocpack(["ask", "--json"], KEY), "docpack ask printed the API key, so its output was dropped", output);
  }
});

test("nothing docpack prints on stderr is shown", async (t) => {
  const bin = writeFakeDocpack(t, `${READ_STDIN} console.error(stdin); process.exitCode = 1;`);
  const code = `import { runDocpack } from "./src/docpack.ts"; runDocpack(["ask"], "${KEY}");`;
  assert.deepEqual(await runChild(code, { AIDM_BIN: bin }), { status: 0, printed: "" });
});
