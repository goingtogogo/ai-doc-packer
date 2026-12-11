// Golden results: the file a run writes, its printed table, and the comparison of two
// runs. Pure functions, no I/O.

export interface CaseResult {
  id: string;
  kind: string;
  /** Runs that finished; `not_run` were skipped because the spend cap was reached. */
  runs: number;
  passed: number;
  not_run: number;
  cost_usd: number;
  /** Why each failed run failed, once per distinct reason. */
  failures: string[];
}

export interface GoldenResult {
  kind: "golden";
  created_at: string;
  k: number;
  max_usd: number;
  spent_usd: number;
  /** Why the run stopped before the end, or null. */
  stopped: string | null;
  models: string[];
  prompt_versions: string[];
  cases: CaseResult[];
}

function round(value: number): number {
  return Math.round(value * 10000) / 10000;
}

export function passRate(c: CaseResult): number {
  return c.runs === 0 ? 0 : round(c.passed / c.runs);
}

/** Mean of the pass rates of the cases that ran, so every case weighs the same. */
export function overallPassRate(cases: CaseResult[]): number {
  const ran = cases.filter((c) => c.runs > 0);
  if (ran.length === 0) return 0;
  return round(ran.reduce((sum, c) => sum + c.passed / c.runs, 0) / ran.length);
}

/** Whether another run may start: the spend so far is below the cap. */
export function underCap(spentUsd: number, maxUsd: number): boolean {
  return spentUsd < maxUsd;
}

export function formatTable(result: GoldenResult): string {
  const width = Math.max(4, ...result.cases.map((c) => c.id.length));
  const lines = [`${"case".padEnd(width)}  kind      passed  rate  cost $`];
  for (const c of result.cases) {
    const passed = `${c.passed}/${c.runs}`.padStart(6);
    const rate = c.runs === 0 ? "   - " : passRate(c).toFixed(2).padStart(5);
    const skipped = c.not_run > 0 ? `  (${c.not_run} not run)` : "";
    lines.push(`${c.id.padEnd(width)}  ${c.kind.padEnd(8)}  ${passed}  ${rate}  ${c.cost_usd.toFixed(4)}${skipped}`);
  }
  lines.push("");
  lines.push(`overall pass rate ${overallPassRate(result.cases).toFixed(2)} over ${result.cases.filter((c) => c.runs > 0).length} cases, k=${result.k}`);
  lines.push(`cost $${result.spent_usd.toFixed(4)} (cap $${result.max_usd.toFixed(2)})`);
  lines.push(`models: ${result.models.join(", ") || "none"}`);
  lines.push(`prompts: ${result.prompt_versions.join(", ") || "none"}`);
  if (result.stopped !== null) lines.push(`stopped early: ${result.stopped}`);
  return lines.join("\n");
}

/** Reads a results file and refuses anything that is not a golden run. */
export function parseGoldenResult(text: string, name: string): GoldenResult {
  const raw = JSON.parse(text) as { kind?: string };
  if (raw.kind !== "golden") throw new Error(`${name} is not a golden results file`);
  return raw as GoldenResult;
}

/** What changed from `before` to `after`, one line per case that got better or worse. */
export function compareResults(before: GoldenResult, after: GoldenResult): string {
  const lines: string[] = [];
  if (before.models.join() !== after.models.join()) {
    lines.push(`model: ${before.models.join(", ")} -> ${after.models.join(", ")}`);
  }
  if (before.prompt_versions.join() !== after.prompt_versions.join()) {
    lines.push(`prompts: ${before.prompt_versions.join(", ")} -> ${after.prompt_versions.join(", ")}`);
  }
  const old = new Map(before.cases.map((c) => [c.id, c]));
  const better: string[] = [];
  const worse: string[] = [];
  let same = 0;
  for (const c of after.cases) {
    const was = old.get(c.id);
    if (was === undefined) {
      lines.push(`new case: ${c.id} ${passRate(c).toFixed(2)}`);
      continue;
    }
    old.delete(c.id);
    if (was.runs === 0 || c.runs === 0) continue;
    const change = `${c.id}: ${passRate(was).toFixed(2)} -> ${passRate(c).toFixed(2)}`;
    if (passRate(c) > passRate(was)) better.push(change);
    else if (passRate(c) < passRate(was)) worse.push(change);
    else same += 1;
  }
  for (const id of old.keys()) lines.push(`case gone: ${id}`);
  lines.push(...better.map((line) => `better  ${line}`));
  lines.push(...worse.map((line) => `worse   ${line}`));
  lines.push(`${better.length} better, ${worse.length} worse, ${same} the same`);
  lines.push(
    `overall: ${overallPassRate(before.cases).toFixed(2)} -> ${overallPassRate(after.cases).toFixed(2)}, ` +
      `cost $${before.spent_usd.toFixed(4)} -> $${after.spent_usd.toFixed(4)}`,
  );
  return lines.join("\n");
}
