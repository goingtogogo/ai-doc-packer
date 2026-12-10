// The classify and extract suites (spec §10): turn one `aidm classify` output and the
// dataset into metrics. Pure functions, so they are tested without running the CLI.
import type { ClassifiedFile, ClassifyOutput } from "./aidm.ts";
import type { TruthDocument } from "./dataset.ts";
import { accuracy, macroF1, round, sameText, taxYear } from "./metrics.ts";

/** One dataset document and what the run answered for it (`null`: no answer). */
export interface Case {
  truth: TruthDocument;
  predicted: ClassifiedFile | null;
}

/**
 * One case per dataset document, joined on the path relative to the corpus (the
 * dataset's `sha256` is not the CLI's BLAKE3 `hash`). Every document is scored, so a file
 * with an error counts as wrong rather than dropping out of the denominator.
 */
export function buildCases(documents: TruthDocument[], output: ClassifyOutput): Case[] {
  const byPath = new Map(output.files.map((file) => [file.path, file]));
  const known = new Set(documents.map((doc) => doc.file));
  for (const path of [...byPath.keys(), ...output.errors.map((error) => error.path)]) {
    if (!known.has(path)) {
      throw new Error(`${path} is in the output but not in the dataset`);
    }
  }
  return documents.map((truth) => ({ truth, predicted: byPath.get(truth.file) ?? null }));
}

export interface ClassifyMetrics {
  documents: number;
  answered: number;
  accuracy: number;
  macro_f1: number;
}

export function classifySuite(cases: Case[]): ClassifyMetrics {
  const pairs = cases.map((c) => ({
    expected: c.truth.doc_type,
    predicted: c.predicted?.doc_type ?? null,
  }));
  return {
    documents: cases.length,
    answered: cases.filter((c) => c.predicted !== null).length,
    accuracy: round(accuracy(pairs)),
    macro_f1: round(macroF1(pairs)),
  };
}

/** Exact matches of one field over the documents whose truth has a value for it. */
export interface FieldScore {
  scored: number;
  matched: number;
  exact_match: number;
}

export interface ExtractMetrics {
  /** The four date fields pooled together. */
  dates: FieldScore;
  issue_date: FieldScore;
  expiry_date: FieldScore;
  period_start: FieldScore;
  period_end: FieldScore;
  /** P60 and P45 only: the tax year that holds `period_end`. */
  tax_year: FieldScore;
  /** Spacing and case ignored, nothing else (see `sameText`). */
  issuer: FieldScore;
}

const DATE_FIELDS = ["issue_date", "expiry_date", "period_start", "period_end"] as const;

/** The document types that carry a tax year. */
const TAX_YEAR_TYPES = new Set(["p60", "p45"]);

/**
 * Only fields whose truth is not null are scored. Counting null = null as a match would
 * give the heuristic (which fills no field) a high score on fields most documents lack,
 * and the baseline would mean nothing.
 */
export function extractSuite(cases: Case[]): ExtractMetrics {
  const dates = { scored: 0, matched: 0 };
  const perDate = Object.fromEntries(DATE_FIELDS.map((f) => [f, { scored: 0, matched: 0 }]));
  const taxYears = { scored: 0, matched: 0 };
  const issuers = { scored: 0, matched: 0 };

  for (const { truth, predicted } of cases) {
    for (const field of DATE_FIELDS) {
      const want = truth[field];
      if (want === null) continue;
      const hit = predicted !== null && predicted[field] === want;
      perDate[field].scored += 1;
      dates.scored += 1;
      if (hit) {
        perDate[field].matched += 1;
        dates.matched += 1;
      }
    }

    const wantYear = taxYear(truth.period_end);
    if (TAX_YEAR_TYPES.has(truth.doc_type) && wantYear !== null) {
      taxYears.scored += 1;
      if (predicted !== null && taxYear(predicted.period_end) === wantYear) taxYears.matched += 1;
    }

    if (truth.issuer !== null) {
      issuers.scored += 1;
      if (predicted !== null && sameText(predicted.issuer, truth.issuer)) issuers.matched += 1;
    }
  }

  return {
    dates: score(dates),
    issue_date: score(perDate.issue_date),
    expiry_date: score(perDate.expiry_date),
    period_start: score(perDate.period_start),
    period_end: score(perDate.period_end),
    tax_year: score(taxYears),
    issuer: score(issuers),
  };
}

function score(count: { scored: number; matched: number }): FieldScore {
  return {
    scored: count.scored,
    matched: count.matched,
    exact_match: count.scored === 0 ? 0 : round(count.matched / count.scored),
  };
}
