import assert from "node:assert/strict";
import { test } from "node:test";
import { readBraintrustKey, readNebiusKey, runSecurity } from "./keychain.ts";

test("the key is read from Keychain service aidm-braintrust", () => {
  const calls: Array<[string, string[]]> = [];
  const key = readBraintrustKey((command, args) => {
    calls.push([command, args]);
    return { status: 0, stdout: "test-key-not-real\n" };
  });
  assert.deepEqual(key, { key: "test-key-not-real" });
  assert.deepEqual(calls, [["/usr/bin/security", ["find-generic-password", "-s", "aidm-braintrust", "-w"]]]);
});

test("no item, or an empty one, means no key", () => {
  for (const result of [{ status: 44, stdout: "" }, { status: 0, stdout: "  \n" }]) {
    assert.deepEqual(readBraintrustKey(() => result), { key: null, problem: "missing" });
  }
});

test("a read macOS refuses is told apart from a missing key", () => {
  // `security` exits with the last byte of the macOS error: 128 is "User canceled the
  // operation" (-128), 51 "The user name or passphrase you entered is not correct" (-25293).
  for (const status of [128, 51]) {
    assert.deepEqual(readBraintrustKey(() => ({ status, stdout: "" })), { key: null, problem: "denied" });
  }
});

test("a read nobody was asked about is neither denied nor missing", () => {
  // The tool did not start, or macOS could not show its prompt.
  for (const status of [null, 36, 29]) {
    assert.deepEqual(readBraintrustKey(() => ({ status, stdout: "" })), { key: null, problem: "unreadable" });
  }
});

test("runSecurity starts the given program and returns its exit code and what it printed", () => {
  const printed = runSecurity(process.execPath, ["-e", "console.log('x')"]);
  assert.deepEqual(printed, { status: 0, stdout: "x\n" });
  assert.equal(runSecurity(process.execPath, ["-e", "process.exit(44)"]).status, 44);
});

test("the key readers have no default, so a test cannot reach the real Keychain", () => {
  // `length` counts the parameters before the first one with a default.
  assert.equal(readBraintrustKey.length, 1);
  assert.equal(readNebiusKey.length, 1);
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
