import assert from "node:assert/strict";
import { createServer } from "node:http";
import type { AddressInfo } from "node:net";
import { test, type TestContext } from "node:test";
import type { GoldenEval, GoldenRun } from "./braintrust.ts";
import { goldenEval, uploadGolden } from "./braintrust.ts";
import type { AskCase, ClassifyCase, RefuseCase } from "./golden.ts";
import type { GoldenResult } from "./golden-results.ts";
import { runChild } from "./test-helpers.ts";

const KEY = "test-key-not-real";

const classify: ClassifyCase = { id: "c1", kind: "classify", owner: "Priya", as_of: "2026-12-10", file: "priya/p60.pdf", expected: { doc_type: "p60" } };
const ask: AskCase = {
  id: "a1",
  kind: "ask",
  owner: "Priya",
  as_of: "2026-12-10",
  question: "When does my passport expire?",
  expected: { kind: "date", value: "2032-05-31", documents: ["priya/passport.pdf"] },
};
const refuse: RefuseCase = { id: "r1", kind: "refuse", owner: "Priya", as_of: "2026-12-10", question: "Tell me a joke" };

const runs: GoldenRun[] = [
  { case: classify, run: 1, output: { path: "priya/p60.pdf", doc_type: "p45" }, verdict: { pass: false, reason: "doc_type: got p45, want p60" } },
  { case: ask, run: 1, output: { answer: "It expires on 31 May 2032.", cited: ["priya/passport.pdf"], turns: 2 }, verdict: { pass: true, reason: "" } },
  { case: ask, run: 2, output: null, verdict: { pass: false, reason: "docpack ask exited 1" } },
  { case: refuse, run: 1, output: { answer: "I only help with your documents.", cited: [], turns: 1 }, verdict: { pass: true, reason: "" } },
];

const result: GoldenResult = {
  kind: "golden",
  created_at: "2026-12-12T10:00:00.000Z",
  k: 3,
  max_usd: 2,
  spent_usd: 0.12,
  stopped: null,
  models: ["m"],
  prompt_versions: ["agent-v2"],
  cases: [],
};

const golden = goldenEval(result, runs, "2026-12-12T10-00-00Z.json");

/** Every score the experiment would record, as Eval() would compute it. */
function scoresOf(evaluation: GoldenEval) {
  return evaluation.data.map((row) => {
    const output = evaluation.task(row.input);
    return evaluation.scores.map((score) => score({ input: row.input, output }));
  });
}

test("one row per finished run, matched across experiments by case and run", () => {
  assert.deepEqual(
    golden.data.map((row) => row.input),
    [
      { case: "c1", kind: "classify", run: 1, file: "priya/p60.pdf" },
      { case: "a1", kind: "ask", run: 1, question: "When does my passport expire?" },
      { case: "a1", kind: "ask", run: 2, question: "When does my passport expire?" },
      { case: "r1", kind: "refuse", run: 1, question: "Tell me a joke" },
    ],
  );
  assert.deepEqual(golden.data[0].expected, { doc_type: "p60" });
  assert.equal(golden.data[3].expected, null);
  assert.deepEqual(golden.data[1].metadata, { owner: "Priya", as_of: "2026-12-10" });
});

test("the task returns the recorded output and never runs docpack", () => {
  assert.deepEqual(golden.task(golden.data[1].input), runs[1].output);
  assert.equal(golden.task(golden.data[2].input), null);
  const unknown = { case: "x", kind: "refuse" as const, run: 9 };
  assert.deepEqual(golden.scores[0]({ input: unknown, output: null }), { name: "shortRefusal", score: 0, metadata: { reason: "unknown run" } });
});

test("each row is scored by its kind's golden.ts scorer, with the run's verdict", () => {
  assert.deepEqual(scoresOf(golden), [
    [{ name: "exactValue", score: 0, metadata: { reason: "doc_type: got p45, want p60" } }],
    [{ name: "scoreAsk", score: 1, metadata: { reason: "" } }],
    [{ name: "scoreAsk", score: 0, metadata: { reason: "docpack ask exited 1" } }],
    [{ name: "shortRefusal", score: 1, metadata: { reason: "" } }],
  ]);
});

test("the experiment is named after the results file and records the run, not paths", () => {
  assert.equal(golden.experimentName, "golden 2026-12-12T10-00-00Z");
  assert.deepEqual(golden.metadata, {
    results_file: "2026-12-12T10-00-00Z.json",
    k: 3,
    max_usd: 2,
    spent_usd: 0.12,
    stopped: null,
    models: ["m"],
    prompt_versions: ["agent-v2"],
  });
});

test("with no key, nothing is uploaded and one line says so", async () => {
  let uploads = 0;
  const line = await uploadGolden(golden, () => ({ key: null, problem: "missing" }), async () => {
    uploads += 1;
    return "url";
  });
  assert.equal(uploads, 0);
  assert.equal(line, "not uploaded to Braintrust: no key in Keychain (service aidm-braintrust)");
});

test("a denied key read says access was denied, not that there is no key", async () => {
  let uploads = 0;
  const line = await uploadGolden(golden, () => ({ key: null, problem: "denied" }), async () => {
    uploads += 1;
    return "url";
  });
  assert.equal(uploads, 0);
  assert.equal(
    line,
    "not uploaded to Braintrust: the key could not be read, because access to it was denied. The results file is saved. Next time, click Allow (not Always Allow) when macOS asks.",
  );
  assert.equal(
    await uploadGolden(golden, () => ({ key: null, problem: "unreadable" })),
    "not uploaded to Braintrust: the key could not be read from Keychain",
  );
});

test("uploadGolden has no default key reader, so a test cannot reach the real Keychain", () => {
  // `length` counts the parameters before the first one with a default.
  assert.equal(uploadGolden.length, 2);
});

test("with a key, the run is uploaded once with that key", async () => {
  const calls: Array<[string, GoldenEval]> = [];
  const line = await uploadGolden(golden, () => ({ key: KEY }), async (apiKey, evaluation) => {
    calls.push([apiKey, evaluation]);
    return "https://braintrust.example/experiment";
  });
  assert.equal(line, "uploaded to Braintrust: https://braintrust.example/experiment");
  assert.equal(calls.length, 1);
  assert.equal(calls[0][0], "test-key-not-real");
  assert.equal(calls[0][1], golden);
});

test("a failed upload is one line with the status and never the server's reply", async () => {
  const failWith = (error: unknown) => uploadGolden(golden, () => ({ key: KEY }), async () => {
    throw error;
  });
  assert.equal(
    await failWith(Object.assign(new Error(`401: Unauthorized (bad key Bearer ${KEY})`), { status: 401 })),
    "not uploaded to Braintrust: its server answered with status 401. The results file is saved.",
  );
  assert.equal(await failWith(new Error(`${KEY} refused`)), "not uploaded to Braintrust: the upload failed. The results file is saved.");
});

test("a key in the experiment's address is hidden", async () => {
  const line = await uploadGolden(golden, () => ({ key: KEY }), async () => `https://braintrust.example/${KEY}/1`);
  assert.equal(line, "uploaded to Braintrust: https://braintrust.example/<key hidden>/1");
});

/** Uploads with the real SDK to a server on this machine, which quotes the key back in every
 * refusal. `refuse` says which paths it refuses. */
async function uploadToEchoingServer(t: TestContext, refuse: (path: string) => boolean) {
  const refused: string[] = [];
  const server = createServer((request, response) => {
    request.resume();
    const url = `http://${request.headers.host}`;
    const path = (request.url ?? "").split("?")[0];
    const replies: Record<string, unknown> = {
      "/api/apikey/login": { org_info: [{ id: "o", name: "org", api_url: url, proxy_url: url }] },
      "/api/experiment/register": { project: { id: "p", name: "p" }, experiment: { id: "e", name: "e" } },
    };
    if (!refuse(path)) {
      response.setHeader("content-type", "application/json");
      response.end(JSON.stringify(replies[path] ?? {}));
      return;
    }
    refused.push(path);
    response.statusCode = 401;
    response.end(`bad key ${request.headers.authorization}`);
  });
  await new Promise<void>((ready) => server.listen(0, "127.0.0.1", ready));
  t.after(() => server.close());
  const { port } = server.address() as AddressInfo;
  const code = `
    import { goldenEval, uploadGolden } from "./src/braintrust.ts";
    const [result, runs] = ${JSON.stringify([result, runs])};
    console.log(await uploadGolden(goldenEval(result, runs, "r.json"), () => ({ key: "${KEY}" })));`;
  const url = `http://127.0.0.1:${port}`;
  const run = await runChild(code, {
    BRAINTRUST_APP_URL: url,
    BRAINTRUST_API_URL: url,
    // The SDK prints a refused request only when it is about to try again.
    BRAINTRUST_NUM_RETRIES: "1",
    // Makes the SDK print all it can.
    BRAINTRUST_DEBUG_LOG_LEVEL: "debug",
  });
  return { ...run, refused };
}

test("a server that quotes the key back at login does not get it printed", async (t) => {
  const run = await uploadToEchoingServer(t, () => true);
  assert.ok(run.refused.includes("/api/apikey/login"), run.printed);
  assert.match(run.printed, /not uploaded to Braintrust: its server answered with status 401/);
  assert.ok(!run.printed.includes(KEY), run.printed);
});

test("the SDK's own debug output about a refused request is not shown", async (t) => {
  const run = await uploadToEchoingServer(t, (path) => path === "/logs3" || path === "/experiment-comparison2");
  assert.deepEqual([...new Set(run.refused)].sort(), ["/experiment-comparison2", "/logs3"], run.printed);
  assert.ok(!run.printed.includes(KEY), run.printed);
});

test("an experiment whose rows are refused is said to be not uploaded", async (t) => {
  const run = await uploadToEchoingServer(t, (path) => path === "/logs3");
  assert.deepEqual([...new Set(run.refused)], ["/logs3"], run.printed);
  assert.ok(!run.printed.includes(KEY), run.printed);
  assert.match(run.printed, /^not uploaded to Braintrust: the upload failed\. The experiment linked above may be empty or incomplete\. The results file is saved\.$/m);
  assert.doesNotMatch(run.printed, /^uploaded to Braintrust/m);
});

test("an experiment whose rows are taken is said to be uploaded", async (t) => {
  const run = await uploadToEchoingServer(t, () => false);
  assert.match(run.printed, /^uploaded to Braintrust: /m);
});
