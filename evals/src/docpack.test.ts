import assert from "node:assert/strict";
import { test } from "node:test";
import { relativeTo } from "./docpack.ts";

test("paths are made relative to the corpus", () => {
  assert.equal(relativeTo("/repo/corpus", "/repo/corpus/priya/Scan 14.pdf"), "priya/Scan 14.pdf");
  assert.throws(() => relativeTo("/repo/corpus", "/home/me/passport.pdf"), { message: "a file outside the corpus" });
});
