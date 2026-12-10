// The ground truth: evals/datasets/<version>/documents.json (spec §10).
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { REPO_ROOT } from "./paths.ts";

/** The fields the classify output and the dataset share (spec §7.3). */
export interface Fields {
  doc_type: string;
  person_name: string | null;
  issue_date: string | null;
  expiry_date: string | null;
  period_start: string | null;
  period_end: string | null;
  issuer: string | null;
}

/** One document of the dataset. `file` is relative to the corpus folder. */
export interface TruthDocument extends Fields {
  file: string;
  owner: string;
  distractor: string | null;
}

export interface Dataset {
  version: string;
  /** Corpus folder, relative to the repo root. */
  corpus: string;
  /** The date the dataset's dates are judged against. */
  as_of: string;
  documents: TruthDocument[];
}

export function loadDataset(version: string): Dataset {
  const path = join(REPO_ROOT, "evals", "datasets", version, "documents.json");
  return JSON.parse(readFileSync(path, "utf8")) as Dataset;
}
