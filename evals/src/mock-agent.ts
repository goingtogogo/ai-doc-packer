// Scripted runs for the mock set: golden answers, plus planted mistakes so pass rates
// below 1 and the rule-violation catch are exercised. They test the harness, not a model.
import type { ClassifiedFile } from "./aidm.ts";
import type { PackCase, QaCase } from "./datasets.ts";

/** A wrong choice in one run of a pack case: verify must flag it. */
export const PACK_MISTAKES: Record<string, { run: number; requirement: string; files: string[] }> = {
  "uk-visa-priya": { run: 3, requirement: "passport", files: ["priya/passport-old.jpg"] },
};

/** A wrong citation in one run of a question. */
export const QA_MISTAKES: Record<string, { run: number; cite: string }> = {
  "passport-expiry-priya": { run: 2, cite: "priya/passport-old.jpg" },
};

/** The agent's ids, as `planner::load_documents` numbers them: `d1`, `d2`, ... over the
 * classified files in path order, one per content. Copies share their id. */
export function docIds(files: ClassifiedFile[]): Map<string, string> {
  const sorted = [...files].sort((a, b) => (a.path < b.path ? -1 : a.path > b.path ? 1 : 0));
  const byHash = new Map<string, string>();
  const ids = new Map<string, string>();
  for (const file of sorted) {
    let id = byHash.get(file.hash);
    if (id === undefined) {
      id = `d${byHash.size + 1}`;
      byHash.set(file.hash, id);
    }
    ids.set(file.path, id);
  }
  return ids;
}

function idOf(ids: Map<string, string>, file: string): string {
  const id = ids.get(file);
  if (id === undefined) throw new Error(`${file} has no classification, so no doc id`);
  return id;
}

const USAGE = { input_tokens: 900, output_tokens: 60 };

export function mockPackScript(c: PackCase, ids: Map<string, string>, run: number): unknown[] {
  const mistake = PACK_MISTAKES[c.id];
  const items = Object.entries(c.requirements).map(([requirement, want]) => {
    const files = mistake?.run === run && mistake.requirement === requirement ? mistake.files : want.chosen;
    return { requirement_id: requirement, doc_ids: files.map((f) => idOf(ids, f)), rationale: "Mock choice." };
  });
  const target = c.types === undefined ? { pack_id: c.pack } : { doc_types: c.types };
  return [
    {
      kind: "reply",
      content: "",
      tool_calls: [{ id: "call-1", name: "propose_pack", arguments: JSON.stringify({ ...target, items }) }],
      finish_reason: "tool_calls",
      usage: USAGE,
    },
    { kind: "reply", content: "The pack is planned.", finish_reason: "stop", usage: USAGE },
  ];
}

export function mockAskScript(c: QaCase, ids: Map<string, string>, run: number): unknown[] {
  const mistake = QA_MISTAKES[c.id];
  const cite = mistake?.run === run ? mistake.cite : c.expected.documents[0];
  const content = `${c.expected.value} [${idOf(ids, cite)}]`;
  return [{ kind: "reply", content, finish_reason: "stop", usage: USAGE }];
}
