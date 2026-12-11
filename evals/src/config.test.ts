import assert from "node:assert/strict";
import { test } from "node:test";
import { loadConfig, parseConfig } from "./config.ts";

test("k defaults to 3 and must be a whole number of at least 1", () => {
  assert.deepEqual(parseConfig('{"agent_cassettes": "s"}'), { k: 3, agent_cassettes: "s" });
  assert.equal(parseConfig('{"k": 5, "agent_cassettes": "s"}').k, 5);
  assert.throws(() => parseConfig('{"k": 0, "agent_cassettes": "s"}'), /at least 1/);
  assert.throws(() => parseConfig('{"k": 1.5, "agent_cassettes": "s"}'), /whole number/);
  assert.throws(() => parseConfig('{"k": 3}'), /agent_cassettes/);
});

test("the committed config loads", () => {
  assert.ok(loadConfig().k >= 1);
});
