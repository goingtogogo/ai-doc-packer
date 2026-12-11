// evals/eval.config.json: how many times each agent case runs (`k`, default 3) and which
// cassette set the agent suites replay.
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { EVALS_DIR } from "./paths.ts";

export interface EvalConfig {
  k: number;
  /** The agent cassette set, relative to the repo root. */
  agent_cassettes: string;
}

export function loadConfig(): EvalConfig {
  return parseConfig(readFileSync(join(EVALS_DIR, "eval.config.json"), "utf8"));
}

export function parseConfig(text: string): EvalConfig {
  const raw = JSON.parse(text) as Partial<EvalConfig>;
  const k = raw.k ?? 3;
  if (!Number.isInteger(k) || k < 1) {
    throw new Error(`eval.config.json: k must be a whole number of at least 1, not ${k}`);
  }
  if (raw.agent_cassettes === undefined) throw new Error("eval.config.json: agent_cassettes is missing");
  return { k, agent_cassettes: raw.agent_cassettes };
}
