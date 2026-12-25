// The whole runner with a made-up key, a fake Keychain reader and a fake `docpack`.
import assert from "node:assert/strict";
import { existsSync, mkdtempSync, readdirSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test, type TestContext } from "node:test";
import { loadGolden } from "./golden.ts";
import { main } from "./golden-run.ts";
import type { Runner } from "./keychain.ts";
import { consoleText, fakeDocpack } from "./test-helpers.ts";

const KEY = "test-key-not-real";

/** Runs `main` once per case; `answer` is what the fake `docpack` does for `ask` and `pack`. */
async function goldenRun(t: TestContext, nebiusKey: string | null, answer: string) {
  const dir = mkdtempSync(join(tmpdir(), "golden-run-"));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const log = join(dir, "calls.txt");
  const resultsDir = join(dir, "results");
  fakeDocpack(t, `
    const fs = require("node:fs");
    const args = process.argv.slice(2);
    fs.appendFileSync(${JSON.stringify(log)}, args[0] + "\\n");
    if (args[0] === "index") {
      const { DatabaseSync } = require("node:sqlite");
      new DatabaseSync(args[args.indexOf("--db") + 1])
        .exec("CREATE TABLE traces (step, status, provider, model, prompt_version, fallback_level, error_kind, latency_ms, cost_usd)");
    } else {
      const stdin = fs.readFileSync(0, "utf8");
      if (args[0] === "classify") console.log(JSON.stringify({ files: [] }));
      else { ${answer} }
    }`);

  const keyReads: string[] = [];
  // Only the model's key exists, so nothing is ever uploaded to Braintrust.
  const security: Runner = (_command, args) => {
    const service = args[2];
    keyReads.push(service);
    if (service === "aidm-braintrust" || nebiusKey === null) return { status: 44, stdout: "" };
    return { status: 0, stdout: `${nebiusKey}\n` };
  };
  const serviceBefore = process.env.AIDM_KEYCHAIN_SERVICE;
  delete process.env.AIDM_KEYCHAIN_SERVICE;
  t.after(() => {
    if (serviceBefore !== undefined) process.env.AIDM_KEYCHAIN_SERVICE = serviceBefore;
  });

  const printed = consoleText(t);
  const exitCode = await main(["--live", "--k", "1"], security, resultsDir);
  const calls = existsSync(log) ? readFileSync(log, "utf8").trim().split("\n") : [];
  const results = existsSync(resultsDir)
    ? readdirSync(resultsDir).map((file) => readFileSync(join(resultsDir, file), "utf8")).join("\n")
    : "";
  return { exitCode, keyReads, calls, results, printed: printed() };
}

test("one run reads the model's key once, however many cases it has", async (t) => {
  const run = await goldenRun(t, KEY, `process.exitCode = 1;`);
  assert.equal(run.exitCode, 0);
  const liveCases = loadGolden().cases.filter((c) => c.kind !== "classify").length;
  assert.ok(liveCases > 1);
  assert.equal(run.calls.filter((call) => call === "ask" || call === "pack").length, liveCases);
  assert.deepEqual(run.keyReads, ["aidm-nebius", "aidm-braintrust"]);
});

test("without the model's key docpack is never called", async (t) => {
  const run = await goldenRun(t, null, "");
  assert.equal(run.exitCode, 1);
  assert.deepEqual(run.calls, []);
  assert.deepEqual(run.keyReads, ["aidm-nebius"]);
  assert.match(run.printed, /Couldn't read the model's API key/);
});

test("a key docpack prints back reaches neither the console nor the results file", async (t) => {
  const answers = {
    "and fails": `console.log(stdin); console.error(stdin); process.exitCode = 1;`,
    "and succeeds": `console.log(stdin); console.error(stdin);`,
  };
  for (const [name, answer] of Object.entries(answers)) {
    await t.test(name, async (t) => {
      const run = await goldenRun(t, KEY, answer);
      assert.equal(run.exitCode, 0);
      assert.match(run.printed, /overall pass rate/);
      assert.ok(!run.printed.includes(KEY), run.printed);
      assert.match(run.results, /"kind": "golden"/);
      assert.ok(!run.results.includes(KEY));
    });
  }
});
