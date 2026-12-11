// Checks that run in CI with no browser: the catalogue's shape, the helpers, and the
// committed corpus against its manifest.

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";
import { PDFDocument } from "pdf-lib";
import { DOC_TYPES, buildCatalogue, longDate, money, netPay } from "./catalogue.ts";
import { buildCorpus } from "./corpus.ts";
import { CORPUS_DIR, checkCorpus, readManifest } from "./manifest.ts";
import { HOUSEMATE, PEOPLE } from "./people.ts";
import { normalisePdf } from "./render.ts";

test("doc types match the Rust DocType enum, minus `receipt` and `other`", () => {
  // If core gains or renames a type, this fails so the generator gets a template for it.
  const rust = readFileSync(new URL("../../crates/core/src/types.rs", import.meta.url), "utf8");
  const names = [...rust.matchAll(/DocType::\w+ => "(\w+)"/g)].map((m) => m[1]);
  assert.deepEqual(
    names.filter((n) => n !== "receipt" && n !== "other"),
    [...DOC_TYPES],
  );
});

test("every person has every doc type", () => {
  const docs = buildCatalogue();
  for (const person of PEOPLE) {
    const types = new Set(docs.filter((d) => d.person === person.id).map((d) => d.docType));
    assert.deepEqual([...types].sort(), [...DOC_TYPES].sort(), person.id);
  }
});

test("file names are unique", () => {
  const files = buildCatalogue().map((d) => d.file);
  assert.equal(new Set(files).size, files.length);
});

test("every document and image carries the SYNTHETIC stamp and banner", () => {
  for (const doc of buildCorpus()) {
    assert.match(doc.html, /<div class="synthetic-stamp">SYNTHETIC<\/div>/, doc.file);
    assert.match(doc.html, /<div class="synthetic-banner">SYNTHETIC TEST DOCUMENT/, doc.file);
  }
});

test("every identifier is a reserved or obviously fake value", () => {
  const fakeOrg = /fictional|Test|Sample|Example/;
  // The housemate is in the corpus too (a distractor), so the same rules apply.
  for (const p of [...PEOPLE, HOUSEMATE]) {
    assert.match(p.niNumber, /^QQ /, p.id);
    assert.match(p.phone, /^07700 900\d{3}$/, p.id);
    assert.match(p.passportNumber, /^99000/, p.id);
    assert.match(p.oldPassportNumber, /^99000/, p.id);
    assert.match(p.brpNumber, /^ZX9/, p.id);
    assert.match(p.bank.sortCode, /^99-00-/, p.id);
    for (const lines of [p.addressLines, p.employer.addressLines, p.previousEmployer.addressLines]) {
      assert.match(lines[lines.length - 1], /^ZZ99 /, p.id);
    }
    for (const org of [p.employer.name, p.previousEmployer.name, p.bank.name, p.utility, p.council, p.landlord]) {
      assert.match(org, fakeOrg, org);
    }
  }
});

test("bank statements chain: each closing balance is the next opening", () => {
  for (const person of PEOPLE) {
    const statements = buildCatalogue().filter((d) => d.person === person.id && d.docType === "bank_statement");
    assert.equal(statements.length, 3, person.id);
    for (let i = 1; i < statements.length; i++) {
      assert.equal(statements[i].balances!.opening, statements[i - 1].balances!.closing, statements[i].file);
    }
    for (const s of statements) {
      assert.match(s.html, new RegExp(`Opening balance</th><td>${escapeRe(money(s.balances!.opening))}<`), s.file);
      assert.match(s.html, new RegExp(`Closing balance</th><td>${escapeRe(money(s.balances!.closing))}<`), s.file);
    }
  }
});

test("payslip net pay equals the salary credit on the bank statements", () => {
  for (const person of PEOPLE) {
    const net = money(netPay(person));
    const docs = buildCatalogue().filter((d) => d.person === person.id);
    for (const slip of docs.filter((d) => d.docType === "payslip")) {
      assert.ok(slip.html.includes(`<th>Net pay</th><th class="num">${net}</th>`), slip.file);
    }
    for (const statement of docs.filter((d) => d.docType === "bank_statement")) {
      const salaryRow = new RegExp(`Salary [^<]*</td><td class="num"></td><td class="num">${escapeRe(net)}</td>`);
      assert.match(statement.html, salaryRow, statement.file);
    }
  }
});

test("each person's tenancy is current on 2026-12-09", () => {
  for (const doc of buildCatalogue().filter((d) => d.docType === "tenancy_agreement")) {
    // ISO dates compare correctly as strings.
    assert.ok(doc.periodStart! <= "2026-12-09" && doc.periodEnd! >= "2026-12-09", doc.file);
  }
});

function escapeRe(text: string): string {
  return text.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

test("longDate and money format without locale or time zone", () => {
  assert.equal(longDate("2026-01-05"), "5 January 2026");
  assert.equal(longDate("2025-12-31"), "31 December 2025");
  assert.equal(money(1234.5), "£1,234.50");
  assert.equal(money(-0.07), "-£0.07");
  assert.equal(money(1000000), "£1,000,000.00");
});

test("committed corpus matches its manifest", () => {
  assert.deepEqual(checkCorpus(CORPUS_DIR), [], "run `npm run generate` in fixtures/ and commit the result");
});

test("manifest lists the whole corpus in order", () => {
  const manifest = readManifest(CORPUS_DIR);
  assert.deepEqual(
    manifest.files.map((f) => f.file),
    buildCorpus().map((d) => d.file),
  );
});

test("every committed PDF is one page, so the stamp is on every page", async () => {
  for (const entry of readManifest(CORPUS_DIR).files.filter((f) => f.file.endsWith(".pdf"))) {
    const doc = await PDFDocument.load(readFileSync(join(CORPUS_DIR, entry.file)), { updateMetadata: false });
    assert.equal(doc.getPageCount(), 1, entry.file);
  }
});

test("normalising a committed PDF again gives the same bytes", async () => {
  // The metadata step is the part that removes clock values; it must be stable on its own.
  const entry = readManifest(CORPUS_DIR).files[0];
  const bytes = readFileSync(join(CORPUS_DIR, entry.file));
  const again = await normalisePdf(bytes, entry.title);
  assert.deepEqual(Buffer.from(again), bytes);
});
