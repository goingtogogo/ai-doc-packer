// Sends a finished golden run to Braintrust as one experiment, so runs can be compared in
// its dashboard. The runs already happened: Eval() replays their outputs, never calls docpack.
import type { GoldenCase, RunOutput, Verdict } from "./golden.ts";
import { SCORER, scoreRun } from "./golden.ts";
import type { GoldenResult } from "./golden-results.ts";
import type { KeyProblem, KeyRead } from "./keychain.ts";
import { BRAINTRUST_SERVICE } from "./keychain.ts";

export const PROJECT = "ai-doc-manager";

/** One finished run of a case. `output` is null when docpack gave nothing to score. */
export interface GoldenRun {
  case: GoldenCase;
  run: number;
  output: RunOutput | null;
  verdict: Verdict;
}

export interface RowInput {
  case: string;
  kind: GoldenCase["kind"];
  run: number;
  file?: string;
  question?: string;
  pack?: string;
  types?: string[];
}

export interface Row {
  input: RowInput;
  expected: unknown;
  metadata: { owner: string; as_of: string };
}

export interface Score {
  name: string;
  score: number;
  metadata: { reason: string };
}

/** The parts of a Braintrust `Eval()` that come from the run. */
export interface GoldenEval {
  experimentName: string;
  metadata: Record<string, unknown>;
  data: Row[];
  task: (input: RowInput) => RunOutput | null;
  scores: Array<(args: { input: RowInput; output: RunOutput | null }) => Score>;
}

export function goldenEval(result: GoldenResult, runs: GoldenRun[], resultFile: string): GoldenEval {
  const key = (input: RowInput) => `${input.case}#${input.run}`;
  const byKey = new Map(runs.map((run) => [key(rowInput(run)), run]));

  // Named after the golden.ts function that scored the row, so each shows as its own column.
  const score = ({ input, output }: { input: RowInput; output: RunOutput | null }): Score => {
    const run = byKey.get(key(input));
    if (run === undefined) return { name: SCORER[input.kind], score: 0, metadata: { reason: "unknown run" } };
    // With no output, only the run knows why (e.g. docpack exited 1).
    const verdict = output === null ? run.verdict : scoreRun(run.case, output);
    return { name: SCORER[input.kind], score: verdict.pass ? 1 : 0, metadata: { reason: verdict.reason } };
  };

  return {
    experimentName: `golden ${resultFile.replace(/\.json$/, "")}`,
    metadata: {
      results_file: resultFile,
      k: result.k,
      max_usd: result.max_usd,
      spent_usd: result.spent_usd,
      stopped: result.stopped,
      models: result.models,
      prompt_versions: result.prompt_versions,
    },
    data: runs.map((run) => ({
      input: rowInput(run),
      expected: run.case.kind === "refuse" ? null : run.case.expected,
      metadata: { owner: run.case.owner, as_of: run.case.as_of },
    })),
    task: (input) => byKey.get(key(input))?.output ?? null,
    scores: [score],
  };
}

/** The case's id, kind and run number, plus what it asked; the same across runs, so
 * Braintrust can match rows between experiments. */
function rowInput(run: GoldenRun): RowInput {
  const c = run.case;
  const input: RowInput = { case: c.id, kind: c.kind, run: run.run };
  if (c.kind === "classify") input.file = c.file;
  if (c.kind === "ask" || c.kind === "refuse") input.question = c.question;
  if (c.kind === "pack" && c.pack !== undefined) input.pack = c.pack;
  if (c.kind === "pack" && c.types !== undefined) input.types = c.types;
  return input;
}

/** Sends the experiment and returns where to see it. Swapped out in tests. */
export type Uploader = (apiKey: string, golden: GoldenEval) => Promise<string>;

const KEY_PROBLEMS: Record<KeyProblem, string> = {
  missing: `no key in Keychain (service ${BRAINTRUST_SERVICE})`,
  denied: "the key could not be read, because access to it was denied. The results file is saved. Next time, click Allow (not Always Allow) when macOS asks.",
  unreadable: "the key could not be read from Keychain",
};

/** The experiment was made, but some or all of its rows did not arrive. */
class RowsRefused extends Error {}

/** Uploads the run, or says in one line why it was not uploaded. Never throws. */
export async function uploadGolden(
  golden: GoldenEval,
  readKey: () => KeyRead,
  upload: Uploader = uploadWithSdk,
): Promise<string> {
  const read = readKey();
  if (read.key === null) return `not uploaded to Braintrust: ${KEY_PROBLEMS[read.problem]}`;
  const apiKey = read.key;
  try {
    return `uploaded to Braintrust: ${(await upload(apiKey, golden)).replaceAll(apiKey, "<key hidden>")}`;
  } catch (error) {
    if (error instanceof RowsRefused) {
      return "not uploaded to Braintrust: the upload failed. The experiment linked above may be empty or incomplete. The results file is saved.";
    }
    // Never the error's message: it holds the server's whole reply, which may quote the key.
    const status = (error as { status?: unknown } | null)?.status;
    const why = typeof status === "number" ? `its server answered with status ${status}` : "the upload failed";
    return `not uploaded to Braintrust: ${why}. The results file is saved.`;
  }
}

const uploadWithSdk: Uploader = async (apiKey, golden) => {
  // The SDK prints server replies, which may quote the key, if this is set. `debugLogLevel`
  // below does not cover the part that sends the rows.
  delete process.env.BRAINTRUST_DEBUG_LOG_LEVEL;
  // Loaded here, so only a real upload pays for it.
  const { Eval, loginToState } = await import("braintrust");
  // Eval() does not fail when the server refuses the rows: only this callback is told. Its
  // error is not kept, as it holds the server's reply.
  let rowsRefused = false;

  // The key is passed in, so the SDK never looks for one in env vars or `.env.braintrust`.
  const state = await loginToState({ apiKey, debugLogLevel: false, onFlushError: () => { rowsRefused = true; } });
  const { summary } = await Eval(PROJECT, {
    ...golden,
    state,
    // Only the commit and branch: by default the SDK may also send the author and the diff.
    gitMetadataSettings: { collect: "some", fields: ["commit", "branch"] },
  });
  if (rowsRefused) throw new RowsRefused();
  return summary.experimentUrl ?? summary.experimentName;
};
