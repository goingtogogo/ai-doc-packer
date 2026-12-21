// Renders the whole corpus twice with Chromium and checks that both runs give the same
// hashes, and that they match the committed manifest.
//
// Needs a browser, so it is not part of `npm test` (CI never runs Chromium). Run it
// locally after changing a template: `npm run test:determinism`.

import assert from "node:assert/strict";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { generate } from "./generate.ts";
import { CORPUS_DIR, readManifest } from "./manifest.ts";

test("two runs give byte-identical files matching the manifest", { timeout: 300_000 }, async () => {
  const base = mkdtempSync(join(tmpdir(), "doc-packer-fixtures-"));
  try {
    const first = await generate(join(base, "a"));
    const second = await generate(join(base, "b"));
    const hashes = (list: { file: string; sha256: string }[]) => list.map((f) => `${f.file} ${f.sha256}`);
    assert.deepEqual(hashes(second), hashes(first), "two runs differ");
    assert.deepEqual(hashes(first), hashes(readManifest(CORPUS_DIR).files), "run differs from the committed manifest");
  } finally {
    // Only the temp folder this test created.
    rmSync(base, { recursive: true, force: true });
  }
});
