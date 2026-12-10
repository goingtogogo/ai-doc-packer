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

test("a missing key is an error that holds no key", () => {
  assert.throws(() => readBraintrustKey(() => ({ status: 44, stdout: "" })), /no Braintrust key in Keychain/);
  assert.throws(() => readBraintrustKey(() => ({ status: 0, stdout: "  \n" })), /no Braintrust key/);
});
