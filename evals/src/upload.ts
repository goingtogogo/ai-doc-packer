// `npm run eval:upload [-- --file <results.json>]`: the owner's manual upload of one
// results file (default: the newest in evals/results/) to Braintrust, as two experiments,
// the model run and the heuristic baseline. Tests and CI never run this file.
import { readdirSync, readFileSync } from "node:fs";
import { basename, join, resolve } from "node:path";
import { parseArgs } from "node:util";
import { init } from "braintrust";
import { experimentMetadata, experimentRows, type RunName } from "./braintrust-rows.ts";
import { readBraintrustKey } from "./keychain.ts";
import { RESULTS_DIR } from "./paths.ts";
import type { EvalResult } from "./results.ts";

const PROJECT = "ai-doc-manager";

async function main(): Promise<void> {
  const { values } = parseArgs({ options: { file: { type: "string" } } });
  const path = values.file === undefined ? newestResult() : resolve(values.file);
  const result = JSON.parse(readFileSync(path, "utf8")) as EvalResult;
  // Passed explicitly, so the SDK never looks for a key in env vars or `.env.braintrust`.
  const apiKey = readBraintrustKey();
  const stamp = basename(path, ".json");

  for (const run of ["model", "heuristic"] as RunName[]) {
    const experiment = init({
      project: PROJECT,
      experiment: `${stamp} ${run}`,
      apiKey,
      metadata: experimentMetadata(result, run),
      // Only the commit and branch: by default the SDK also sends the author and the diff.
      gitMetadataSettings: { collect: "some", fields: ["commit", "branch"] },
    });
    for (const row of experimentRows(result, run)) experiment.log(row);
    const summary = await experiment.summarize();
    console.log(`${run}: ${summary.experimentUrl ?? summary.experimentName}`);
  }
}

function newestResult(): string {
  // Names are UTC timestamps, so the last in sort order is the newest.
  const files = readdirSync(RESULTS_DIR).filter((name) => name.endsWith(".json")).sort();
  const newest = files.at(-1);
  if (newest === undefined) throw new Error(`no results in ${RESULTS_DIR}; run \`npm run eval\` first`);
  return join(RESULTS_DIR, newest);
}

main().catch((error: unknown) => {
  console.error(error instanceof Error ? error.message : error);
  process.exitCode = 1;
});
