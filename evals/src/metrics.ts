// Small, named scoring functions. No I/O here, so every one has a unit test.

/** An expected label and the predicted one; `null` when the file got no answer. */
export interface LabelPair {
  expected: string;
  predicted: string | null;
}

/** Share of pairs where the prediction equals the label. A missing answer is wrong. */
export function accuracy(pairs: LabelPair[]): number {
  if (pairs.length === 0) return 0;
  const right = pairs.filter((pair) => pair.predicted === pair.expected).length;
  return right / pairs.length;
}

/**
 * Macro-F1: the F1 of each label, averaged with equal weight, so a rare type counts as
 * much as a common one. Labels are every expected or predicted label. A missing answer
 * is a false negative for its true label and a false positive for none. A label with no
 * predictions (or no examples) has precision (or recall) 0, not undefined.
 */
export function macroF1(pairs: LabelPair[]): number {
  const labels = new Set<string>();
  for (const pair of pairs) {
    labels.add(pair.expected);
    if (pair.predicted !== null) labels.add(pair.predicted);
  }
  if (labels.size === 0) return 0;

  let total = 0;
  for (const label of labels) {
    let truePos = 0;
    let falsePos = 0;
    let falseNeg = 0;
    for (const pair of pairs) {
      if (pair.predicted === label && pair.expected === label) truePos += 1;
      else if (pair.predicted === label) falsePos += 1;
      else if (pair.expected === label) falseNeg += 1;
    }
    const precision = truePos + falsePos === 0 ? 0 : truePos / (truePos + falsePos);
    const recall = truePos + falseNeg === 0 ? 0 : truePos / (truePos + falseNeg);
    total += precision + recall === 0 ? 0 : (2 * precision * recall) / (precision + recall);
  }
  return total / labels.size;
}

/**
 * The UK tax year that contains `date` (`YYYY-MM-DD`), as `2025-26`. A tax year runs
 * 6 April to 5 April, the same boundary the `latest_tax_year` rule uses. Null for a null
 * or malformed date.
 */
export function taxYear(date: string | null): string | null {
  if (date === null) return null;
  const match = /^(\d{4})-(\d{2})-(\d{2})$/.exec(date);
  if (match === null) return null;
  const year = Number(match[1]);
  const month = Number(match[2]);
  const day = Number(match[3]);
  const startsThisYear = month > 4 || (month === 4 && day >= 6);
  const start = startsThisYear ? year : year - 1;
  const end = String((start + 1) % 100).padStart(2, "0");
  return `${start}-${end}`;
}

/**
 * Exact match for free text such as `issuer`: only spacing and letter case are ignored.
 * Nothing else is cleaned up: the synthetic documents print markers like "(fictional)",
 * so a reply that drops one has not copied the issuer exactly.
 */
export function sameText(a: string | null, b: string | null): boolean {
  if (a === null || b === null) return a === b;
  const clean = (text: string) => text.trim().replace(/\s+/g, " ").toLowerCase();
  return clean(a) === clean(b);
}

/** Rounds a rate for the results file, so a diff shows real changes only. */
export function round(value: number): number {
  return Math.round(value * 10000) / 10000;
}
