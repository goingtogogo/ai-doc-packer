import assert from "node:assert/strict";
import { test } from "node:test";
import { readBraintrustKey } from "./keychain.ts";

test("the key is read from Keychain service aidm-braintrust", () => {
  const calls: Array<[string, string[]]> = [];
  const key = readBraintrustKey((command, args) => {
    calls.push([command, args]);
    return { status: 0, stdout: "test-key-not-real\n" };
  });
  assert.equal(key, "test-key-not-real");
  assert.deepEqual(calls, [["security", ["find-generic-password", "-s", "aidm-braintrust", "-w"]]]);
});

test("no item, or an empty one, means no key", () => {
  assert.equal(readBraintrustKey(() => ({ status: 44, stdout: "" })), null);
  assert.equal(readBraintrustKey(() => ({ status: 0, stdout: "  \n" })), null);
  assert.equal(readBraintrustKey(() => ({ status: null, stdout: "" })), null);
});
