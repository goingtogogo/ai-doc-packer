import assert from "node:assert/strict";
import { test } from "node:test";
import type { ClassifiedFile, ClassifyRun } from "./aidm.ts";
import { heuristicProblems, relativeTo, replayProblems } from "./aidm.ts";

function file(path: string, fallback_level: number): ClassifiedFile {
  return {
    path,
    hash: "0".repeat(64),
    doc_type: "other",
    confidence: 0.5,
    person_name: null,
    issue_date: null,
    expiry_date: null,
    period_start: null,
    period_end: null,
    issuer: null,
    evidence: null,
    fallback_level,
    model: "m",
    prompt_version: null,
  };
}

function run(fields: Partial<ClassifyRun>): ClassifyRun {
  return { output: { files: [], errors: [] }, exitCode: 0, stderr: "", promptVersions: [], ...fields };
}

test("a clean replay has no problems", () => {
  assert.deepEqual(replayProblems(run({ output: { files: [file("a.pdf", 0)], errors: [] } }), "darwin"), []);
});

test("a replay miss fails the run", () => {
  const miss = run({
    exitCode: 1,
    stderr: "error: 1 model call(s) had no cassette",
    output: { files: [], errors: [{ path: "a.pdf", reason: "no cassette for this request" }] },
  });
  const problems = replayProblems(miss, "linux");
  assert.equal(problems.length, 2);
  assert.match(problems[0], /exited 1/);
});

test("an answer from the fallback chain fails a replay", () => {
  const problems = replayProblems(run({ output: { files: [file("a.pdf", 3)], errors: [] } }), "darwin");
  assert.match(problems[0], /fallback_level 3/);
});

test("macOS-only files may fail off macOS, with their exact reason only", () => {
  const heic = { path: "jordan/IMG_0412.HEIC", reason: "converting images is not supported on this platform" };
  const scan = { path: "priya/Scan 14.pdf", reason: "transcription failed" };
  assert.deepEqual(replayProblems(run({ output: { files: [], errors: [heic] } }), "linux"), []);
  assert.equal(replayProblems(run({ output: { files: [], errors: [heic] } }), "darwin").length, 1);
  assert.equal(replayProblems(run({ output: { files: [], errors: [scan] } }), "linux").length, 1);
});

test("the heuristic baseline must come from the heuristic", () => {
  assert.deepEqual(heuristicProblems(run({ output: { files: [file("a.pdf", 3)], errors: [] } })), []);
  assert.equal(heuristicProblems(run({ output: { files: [file("a.pdf", 0)], errors: [] } })).length, 1);
});

test("paths are made relative to the corpus", () => {
  assert.equal(relativeTo("/repo/corpus", "/repo/corpus/priya/Scan 14.pdf"), "priya/Scan 14.pdf");
  assert.throws(() => relativeTo("/repo/corpus", "/home/me/passport.pdf"), /outside the corpus/);
});
