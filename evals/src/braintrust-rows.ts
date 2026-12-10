// Turns a results file into Braintrust experiment rows. Kept apart from upload.ts so it
// is tested without importing the Braintrust SDK or touching the network.
import type { Answer, CaseRow, EvalResult } from "./results.ts";
import { sameText } from "./metrics.ts";

export type RunName = "model" | "heuristic";

export interface ExperimentRow {
  input: { file: string };
  output: Answer | null;
  expected: Answer;
  /** 0 or 1 per scored field; a field the truth lacks is left out, as in the suites. */
  scores: Record<string, number>;
  metadata: { owner: string; as_of: string; dataset_version: string; distractor: string | null };
}

const EXACT_FIELDS = ["issue_date", "expiry_date", "period_start", "period_end", "tax_year"] as const;

export function experimentRows(result: EvalResult, run: RunName): ExperimentRow[] {
  return result.cases.map((row: CaseRow) => {
    const output = row[run];
    const scores: Record<string, number> = {
      doc_type: output?.doc_type === row.expected.doc_type ? 1 : 0,
    };
    for (const field of EXACT_FIELDS) {
      if (row.expected[field] === null) continue;
      scores[field] = output !== null && output[field] === row.expected[field] ? 1 : 0;
    }
    if (row.expected.issuer !== null) {
      scores.issuer = output !== null && sameText(output.issuer, row.expected.issuer) ? 1 : 0;
    }
    return {
      input: { file: row.file },
      output,
      expected: row.expected,
      scores,
      metadata: {
        owner: row.owner,
        as_of: row.as_of,
        dataset_version: row.dataset_version,
        distractor: row.distractor,
      },
    };
  });
}

/** What the experiment records about the run: dataset, prompts, platform and the suite metrics. */
export function experimentMetadata(result: EvalResult, run: RunName): Record<string, unknown> {
  return {
    run,
    created_at: result.created_at,
    dataset_version: result.dataset.version,
    as_of: result.dataset.as_of,
    platform: result.platform,
    aidm_version: result.aidm_version,
    cassettes: result.cassettes,
    prompt_versions: result.prompt_versions,
    models: result.runs[run].models,
    classify: result.runs[run].classify,
    extract: result.runs[run].extract,
  };
}
