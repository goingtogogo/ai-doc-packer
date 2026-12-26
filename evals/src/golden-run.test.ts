// The whole runner with a made-up key, a fake Keychain reader and a fake `docpack`.
import assert from "node:assert/strict";
import { existsSync, readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { test, type TestContext } from "node:test";
import { loadGolden } from "./golden.ts";
import { REPO_ROOT } from "./paths.ts";
import { runChild, tempDir, writeFakeDocpack } from "./test-helpers.ts";

const KEY = "test-key-not-real";

// Only the model's key can exist, so nothing is ever uploaded to Braintrust.
const RUN = `
  import { appendFileSync } from "node:fs";
  import { main } from "./src/golden-run.ts";
  const security = (_command, args) => {
    appendFileSync(process.env.TEST_KEY_READS, args[2] + "\\n");
    if (args[2] === "aidm-braintrust") return { status: Number(process.env.TEST_BRAINTRUST_STATUS), stdout: "" };
    if (args[2] !== "aidm-nebius" || process.env.TEST_NO_KEY) return { status: 44, stdout: "" };
    return { status: 0, stdout: "${KEY}\\n" };
  };
  process.exitCode = await main(["--live", "--k", "1"], security, process.env.TEST_RESULTS);`;

/** Runs the golden set in its own process. `classify` and `answer` are what the fake `docpack`
 * does for `classify`, and for `ask` and `pack`; the key it got is in `stdin`. */
async function goldenRun(t: TestContext, options: { classify?: string; answer?: string; noKey?: boolean; braintrustStatus?: number }) {
  const dir = tempDir(t);
  const log = join(dir, "calls.txt");
  const keyReads = join(dir, "key-reads.txt");
  const resultsDir = join(dir, "results");
  const bin = writeFakeDocpack(t, `
    const fs = require("node:fs");
    const args = process.argv.slice(2);
    fs.appendFileSync(${JSON.stringify(log)}, args[0] + "\\n");
    if (args[0] === "index") {
      const { DatabaseSync } = require("node:sqlite");
      new DatabaseSync(args[args.indexOf("--db") + 1])
        .exec("CREATE TABLE traces (step, status, provider, model, prompt_version, fallback_level, error_kind, latency_ms, cost_usd)");
    } else {
      const stdin = fs.readFileSync(0, "utf8");
      if (args[0] === "classify") { ${options.classify ?? `console.log('{"files": []}');`} }
      else { ${options.answer ?? `process.exitCode = 1;`} }
    }`);
  const { status, printed } = await runChild(RUN, {
    AIDM_BIN: bin,
    // Empty means unset: the default service.
    AIDM_KEYCHAIN_SERVICE: "",
    TEST_RESULTS: resultsDir,
    TEST_KEY_READS: keyReads,
    TEST_NO_KEY: options.noKey ? "1" : "",
    TEST_BRAINTRUST_STATUS: String(options.braintrustStatus ?? 44),
  });
  const lines = (file: string) => (existsSync(file) ? readFileSync(file, "utf8").trim().split("\n") : []);
  const results = existsSync(resultsDir)
    ? readdirSync(resultsDir).map((file) => readFileSync(join(resultsDir, file), "utf8")).join("\n")
    : "";
  return { status, printed, results, calls: lines(log), keyReads: lines(keyReads) };
}

test("one run reads the model's key once, however many cases it has", async (t) => {
  const run = await goldenRun(t, {});
  assert.equal(run.status, 0, run.printed);
  const liveCases = loadGolden().cases.filter((c) => c.kind !== "classify").length;
  assert.ok(liveCases > 1);
  assert.equal(run.calls.filter((call) => call === "ask" || call === "pack").length, liveCases);
  assert.deepEqual(run.keyReads, ["aidm-nebius", "aidm-braintrust"]);
});

test("without the model's key docpack is never called", async (t) => {
  const run = await goldenRun(t, { noKey: true });
  assert.equal(run.status, 1);
  assert.deepEqual(run.calls, []);
  assert.deepEqual(run.keyReads, ["aidm-nebius"]);
  assert.match(run.printed, /Couldn't read the model's API key/);
});

test("clicking Deny for the Braintrust key is said at the end of the run", async (t) => {
  const run = await goldenRun(t, { braintrustStatus: 128 });
  assert.equal(run.status, 0, run.printed);
  assert.match(run.printed, /^not uploaded to Braintrust: .* access to it was denied\./m);
});

test("a key docpack prints back reaches neither the screen nor the results file", async (t) => {
  const quoted = `console.log(JSON.stringify(stdin));`;
  const runs = {
    "a failure": { answer: `console.log(stdin); console.error(stdin); process.exitCode = 1;` },
    "plain text": { answer: `console.log(stdin); console.error(stdin);` },
    "a JSON string": { answer: quoted },
    "inside an object": {
      answer: `console.log(JSON.stringify({ planned_by: stdin, requirements: [], answer: stdin, turns: 1, documents: [] }));`,
    },
    "a JSON string from classify": { classify: quoted },
    "a classified field": {
      // A real case's file, so its wrong type would be quoted in the results.
      classify: `
        const corpus = ${JSON.stringify(join(REPO_ROOT, "fixtures/corpus/v1"))};
        const path = corpus + "/priya/p45-harbour-lights-demo-ltd.pdf";
        console.log(JSON.stringify({ files: [{ path, doc_type: stdin }] }));`,
    },
  };
  // Together, as each one starts many processes.
  await Promise.all(Object.entries(runs).map(async ([name, options]) => {
    const run = await goldenRun(t, options);
    assert.match(run.results, /"kind": "golden"/, name);
    assert.ok(!run.printed.includes(KEY), `${name}: ${run.printed}`);
    assert.ok(!run.results.includes(KEY), name);
  }));
});
