import assert from "node:assert/strict";
import { test } from "node:test";
import type { DupePair } from "./aidm.ts";
import type { DuplicateGroup } from "./datasets.ts";
import { dupesSuite } from "./dupes-suite.ts";

const groups: DuplicateGroup[] = [
  { original: "a.pdf", copies: [{ file: "a (1).pdf", kind: "exact" }] },
  { original: "b.pdf", copies: [{ file: "b-scan.png", kind: "near" }] },
  { original: "c.pdf", copies: [{ file: "c-photo.jpg", kind: "near" }] },
];

function pair(first: string, second: string, kind: "exact" | "near"): DupePair {
  return { first, second, kind, overlap: kind === "near" ? 0.95 : null };
}

test("pairs are scored in either order, against the dataset and against hashing alone", () => {
  const found = [
    pair("a (1).pdf", "a.pdf", "exact"),
    pair("b-scan.png", "b.pdf", "near"),
    pair("d.pdf", "e.pdf", "near"),
  ];
  const metrics = dupesSuite(groups, found);
  assert.equal(metrics.pairs, 3);
  assert.equal(metrics.near_pairs, 2);
  assert.deepEqual(metrics.all, { found: 3, correct: 2, precision: 0.6667, recall: 0.6667 });
  assert.deepEqual(metrics.near, { found: 2, correct: 1, precision: 0.5, recall: 0.5 });
  assert.deepEqual(metrics.hash_only, { found: 1, correct: 1, precision: 1, recall: 0.3333 });
  assert.deepEqual(metrics.missed, ["c-photo.jpg ~ c.pdf"]);
  assert.deepEqual(metrics.extra, ["d.pdf ~ e.pdf"]);
});

test("finding nothing scores zero, not NaN", () => {
  const metrics = dupesSuite(groups, []);
  assert.deepEqual(metrics.all, { found: 0, correct: 0, precision: 0, recall: 0 });
});
