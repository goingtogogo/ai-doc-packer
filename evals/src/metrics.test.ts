import assert from "node:assert/strict";
import { test } from "node:test";
import { accuracy, macroF1, sameText, taxYear } from "./metrics.ts";

test("accuracy counts a missing answer as wrong", () => {
  const pairs = [
    { expected: "p60", predicted: "p60" },
    { expected: "p45", predicted: "p60" },
    { expected: "passport", predicted: null },
    { expected: "passport", predicted: "passport" },
  ];
  assert.equal(accuracy(pairs), 0.5);
  assert.equal(accuracy([]), 0);
});

test("macro-F1 weighs every label equally", () => {
  // p60: P=1/2, R=1, F1=2/3. p45: no prediction, F1=0. other: P=R=1, F1=1.
  const pairs = [
    { expected: "p60", predicted: "p60" },
    { expected: "p45", predicted: "p60" },
    { expected: "other", predicted: "other" },
  ];
  assert.ok(Math.abs(macroF1(pairs) - (2 / 3 + 0 + 1) / 3) < 1e-12);
});

test("macro-F1 counts a missing answer as a false negative only", () => {
  // p60: R=1/2, P=1, F1=2/3. No other label gets a false positive.
  const pairs = [
    { expected: "p60", predicted: "p60" },
    { expected: "p60", predicted: null },
  ];
  assert.ok(Math.abs(macroF1(pairs) - 2 / 3) < 1e-12);
});

test("macro-F1 is 1 when every answer is right", () => {
  assert.equal(macroF1([{ expected: "a", predicted: "a" }, { expected: "b", predicted: "b" }]), 1);
});

test("tax year turns on 6 April", () => {
  assert.equal(taxYear("2026-04-05"), "2025-26");
  assert.equal(taxYear("2026-04-06"), "2026-27");
  assert.equal(taxYear("2024-12-31"), "2024-25");
  assert.equal(taxYear("2026-01-10"), "2025-26");
  assert.equal(taxYear("1999-05-01"), "1999-00");
  assert.equal(taxYear(null), null);
  assert.equal(taxYear("5 April 2026"), null);
});

test("issuer match ignores only spacing and case", () => {
  assert.ok(sameText(" Sample  Grocers (fictional)", "SAMPLE GROCERS (FICTIONAL)"));
  assert.ok(!sameText("Sample Grocers", "Sample Grocers (fictional)"));
  assert.ok(!sameText(null, "Sample Grocers"));
  assert.ok(sameText(null, null));
});
