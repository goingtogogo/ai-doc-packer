// The dupes suite (spec §10): `aidm dupes` against duplicates.json, and against hashing
// alone (exact pairs only), so near duplicates show what they add.
import type { DupePair } from "./aidm.ts";
import type { DuplicateGroup } from "./datasets.ts";
import { round } from "./metrics.ts";

export interface PairScore {
  found: number;
  correct: number;
  precision: number;
  recall: number;
}

export interface DupesMetrics {
  /** Pairs in the dataset, then of the `near` kind. */
  pairs: number;
  near_pairs: number;
  /** Every pair `aidm dupes` reports, exact and near. */
  all: PairScore;
  /** Near pairs only: the dataset's near pairs against the near pairs found. */
  near: PairScore;
  /** Hashing alone: the exact pairs found, scored against every dataset pair. */
  hash_only: PairScore;
  /** Dataset pairs not found, and pairs found that are not in the dataset. */
  missed: string[];
  extra: string[];
}

/** One unordered pair as text, so `first`/`second` order never matters. */
function key(a: string, b: string): string {
  return a < b ? `${a} ~ ${b}` : `${b} ~ ${a}`;
}

function score(found: Set<string>, truth: Set<string>): PairScore {
  const correct = [...found].filter((pair) => truth.has(pair)).length;
  return {
    found: found.size,
    correct,
    precision: found.size === 0 ? 0 : round(correct / found.size),
    recall: truth.size === 0 ? 0 : round(correct / truth.size),
  };
}

export function dupesSuite(groups: DuplicateGroup[], found: DupePair[]): DupesMetrics {
  const truth = new Set<string>();
  const truthNear = new Set<string>();
  for (const group of groups) {
    for (const copy of group.copies) {
      truth.add(key(group.original, copy.file));
      if (copy.kind === "near") truthNear.add(key(group.original, copy.file));
    }
  }
  const all = new Set(found.map((pair) => key(pair.first, pair.second)));
  const near = new Set(found.filter((p) => p.kind === "near").map((p) => key(p.first, p.second)));
  const exact = new Set(found.filter((p) => p.kind === "exact").map((p) => key(p.first, p.second)));
  return {
    pairs: truth.size,
    near_pairs: truthNear.size,
    all: score(all, truth),
    near: score(near, truthNear),
    hash_only: score(exact, truth),
    missed: [...truth].filter((pair) => !all.has(pair)).sort(),
    extra: [...all].filter((pair) => !truth.has(pair)).sort(),
  };
}
