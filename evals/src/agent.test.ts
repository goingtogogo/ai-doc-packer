import assert from "node:assert/strict";
import { test } from "node:test";
import { askArgs, LIVE_SET, MOCK_SET, packArgs, recordSet, runDir } from "./agent.ts";
import type { PackCase, QaCase } from "./datasets.ts";

const named: PackCase = {
  id: "uk-visa-priya",
  pack: "uk-visa",
  owner: "Priya Sampleton",
  as_of: "2026-12-10",
  requirements: {},
  violations: [],
};

function after(args: string[], flag: string): string | undefined {
  const i = args.indexOf(flag);
  return i === -1 ? undefined : args[i + 1];
}

test("each case and run replays its own cassette folder with the set's config", () => {
  const args = packArgs(named, "/w/index.sqlite", { kind: "replay", set: "/s" }, 2);
  assert.equal(args[0], "pack");
  assert.equal(args[1], "uk-visa");
  assert.equal(after(args, "--replay"), runDir("/s", "pack", "uk-visa-priya", 2));
  assert.equal(after(args, "--replay"), "/s/pack/uk-visa-priya/run-2");
  assert.equal(after(args, "--config"), "/s/provider.toml");
  assert.equal(after(args, "--as-of"), "2026-12-10");
  assert.equal(after(args, "--owner"), "Priya Sampleton");
  assert.ok(!args.includes("--provider"));
});

test("a custom case passes its types; mock and live record, and only live is live", () => {
  const custom = { ...named, pack: undefined, types: ["passport", "utility_bill"] };
  const mock = packArgs(custom, "/db", { kind: "mock", set: "/s", script: "/x.json" }, 1);
  assert.equal(after(mock, "--types"), "passport,utility_bill");
  assert.equal(after(mock, "--provider"), "mock");
  assert.equal(after(mock, "--mock-script"), "/x.json");
  assert.equal(after(mock, "--record"), "/s/pack/uk-visa-priya/run-1");

  const question: QaCase = {
    id: "q",
    owner: "Priya Sampleton",
    as_of: "2026-12-10",
    question: "When does my passport expire?",
    expected: { kind: "date", value: "2032-05-31", documents: [] },
  };
  const live = askArgs(question, "/db", { kind: "live", set: "/s" }, 3);
  assert.deepEqual(live.slice(0, 2), ["ask", "When does my passport expire?"]);
  assert.equal(after(live, "--provider"), "live");
  assert.equal(after(live, "--record"), "/s/qa/q/run-3");
});

test("mock runs only ever record into the mock set", () => {
  assert.deepEqual(recordSet({ mock: true }), { set: MOCK_SET });
  assert.deepEqual(recordSet({ live: true }), { set: LIVE_SET });
  assert.deepEqual(recordSet({ live: true, set: "evals/cassettes/agent-v2" }), { set: "evals/cassettes/agent-v2" });
  assert.ok("error" in recordSet({ mock: true, set: LIVE_SET }));
  assert.ok("error" in recordSet({ mock: true, live: true }));
  assert.ok("error" in recordSet({}));
});
