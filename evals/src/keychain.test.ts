import assert from "node:assert/strict";
import { test } from "node:test";
import { readBraintrustKey, readNebiusKey } from "./keychain.ts";

test("the key is read from Keychain service aidm-braintrust", () => {
  const calls: Array<[string, string[]]> = [];
  const key = readBraintrustKey((command, args) => {
    calls.push([command, args]);
    return { status: 0, stdout: "test-key-not-real\n" };
  });
  assert.equal(key, "test-key-not-real");
  assert.deepEqual(calls, [["/usr/bin/security", ["find-generic-password", "-s", "aidm-braintrust", "-w"]]]);
});

test("no item, or an empty one, means no key", () => {
  assert.equal(readBraintrustKey(() => ({ status: 44, stdout: "" })), null);
  assert.equal(readBraintrustKey(() => ({ status: 0, stdout: "  \n" })), null);
  assert.equal(readBraintrustKey(() => ({ status: null, stdout: "" })), null);
});

test("the model's key is read from aidm-nebius, or the service AIDM_KEYCHAIN_SERVICE names", (t) => {
  const before = process.env.AIDM_KEYCHAIN_SERVICE;
  t.after(() => {
    if (before === undefined) delete process.env.AIDM_KEYCHAIN_SERVICE;
    else process.env.AIDM_KEYCHAIN_SERVICE = before;
  });
  const calls: Array<[string, string[]]> = [];
  const read = () => readNebiusKey((command, args) => {
    calls.push([command, args]);
    return { status: 0, stdout: "test-key-not-real\n" };
  });
  delete process.env.AIDM_KEYCHAIN_SERVICE;
  assert.equal(read(), "test-key-not-real");
  process.env.AIDM_KEYCHAIN_SERVICE = "aidm-other";
  read();
  assert.deepEqual(calls, [
    ["/usr/bin/security", ["find-generic-password", "-s", "aidm-nebius", "-w"]],
    ["/usr/bin/security", ["find-generic-password", "-s", "aidm-other", "-w"]],
  ]);
});
