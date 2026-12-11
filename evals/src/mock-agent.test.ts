import assert from "node:assert/strict";
import { test } from "node:test";
import type { ClassifiedFile } from "./aidm.ts";
import type { PackCase } from "./datasets.ts";
import { docIds, mockAskScript, mockPackScript, PACK_MISTAKES } from "./mock-agent.ts";

function file(path: string, hash: string): ClassifiedFile {
  return {
    path,
    hash,
    doc_type: "other",
    confidence: 0.9,
    person_name: null,
    issue_date: null,
    expiry_date: null,
    period_start: null,
    period_end: null,
    issuer: null,
    evidence: null,
    fallback_level: 0,
    model: "m",
    prompt_version: null,
  };
}

test("ids count files in path order, one per content, as the agent numbers them", () => {
  const ids = docIds([file("b.pdf", "h2"), file("a (1).pdf", "h1"), file("a.pdf", "h1"), file("C.pdf", "h3")]);
  assert.deepEqual(Object.fromEntries(ids), { "C.pdf": "d1", "a (1).pdf": "d2", "a.pdf": "d2", "b.pdf": "d3" });
});

test("a mock pack proposes the golden files, except in the planted run", () => {
  const ids = docIds([file("priya/passport-old.jpg", "h1"), file("priya/passport.pdf", "h2")]);
  const c: PackCase = {
    id: "uk-visa-priya",
    pack: "uk-visa",
    owner: "Priya Sampleton",
    as_of: "2026-12-10",
    requirements: { passport: { status: "ok", chosen: ["priya/passport.pdf"] } },
    violations: [],
  };
  const proposed = (run: number) => {
    const [turn] = mockPackScript(c, ids, run) as Array<{ tool_calls: Array<{ arguments: string }> }>;
    return JSON.parse(turn.tool_calls[0].arguments);
  };
  assert.deepEqual(proposed(1), {
    pack_id: "uk-visa",
    items: [{ requirement_id: "passport", doc_ids: ["d2"], rationale: "Mock choice." }],
  });
  assert.deepEqual(proposed(PACK_MISTAKES["uk-visa-priya"].run).items[0].doc_ids, ["d1"]);

  const custom = { ...c, pack: undefined, types: ["passport"] };
  const [turn] = mockPackScript(custom, ids, 1) as Array<{ tool_calls: Array<{ arguments: string }> }>;
  assert.deepEqual(JSON.parse(turn.tool_calls[0].arguments).doc_types, ["passport"]);
});

test("a mock answer states the value and cites the document", () => {
  const ids = docIds([file("priya/passport.pdf", "h1")]);
  const script = mockAskScript(
    {
      id: "q",
      owner: "Priya Sampleton",
      as_of: "2026-12-10",
      question: "When?",
      expected: { kind: "date", value: "2032-05-31", documents: ["priya/passport.pdf"] },
    },
    ids,
    1,
  ) as Array<{ content: string }>;
  assert.equal(script[0].content, "2032-05-31 [d1]");
  assert.throws(() => mockAskScript({ id: "q", owner: "", as_of: "", question: "", expected: { kind: "text", value: "x", documents: ["nope.pdf"] } }, ids, 1), /no classification/);
});
