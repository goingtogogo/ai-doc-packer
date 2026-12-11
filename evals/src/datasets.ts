// The golden sets of the agent suites: evals/datasets/<version>/packs.json, questions.json
// and duplicates.json (spec §10). Each file explains its own fields in its `note`.
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { REPO_ROOT } from "./paths.ts";

export interface ExpectedRequirement {
  status: "ok" | "problem" | "missing";
  /** Files relative to the corpus. */
  chosen: string[];
}

/** A file that breaks a rule of a requirement it could fill. */
export interface Violation {
  requirement: string;
  file: string;
  rule: string;
}

/** A pack case names a pack (`pack`) or a custom one (`types`), never both. */
export interface PackCase {
  id: string;
  pack?: string;
  types?: string[];
  owner: string;
  as_of: string;
  requirements: Record<string, ExpectedRequirement>;
  violations: Violation[];
}

export interface QaCase {
  id: string;
  owner: string;
  as_of: string;
  question: string;
  expected: {
    /** `date`: `value` is `YYYY-MM-DD`. `text`: the answer must contain `value`. */
    kind: "date" | "text";
    value: string;
    /** The answer must cite at least one of these. */
    documents: string[];
  };
}

export interface DuplicateGroup {
  original: string;
  copies: Array<{ file: string; kind: "exact" | "near" }>;
}

function read<T>(version: string, name: string): T {
  return JSON.parse(readFileSync(join(REPO_ROOT, "evals", "datasets", version, name), "utf8")) as T;
}

export function loadPackCases(version: string): PackCase[] {
  return read<{ cases: PackCase[] }>(version, "packs.json").cases;
}

export function loadQaCases(version: string): QaCase[] {
  return read<{ cases: QaCase[] }>(version, "questions.json").cases;
}

export function loadDuplicateGroups(version: string): DuplicateGroup[] {
  return read<{ groups: DuplicateGroup[] }>(version, "duplicates.json").groups;
}
