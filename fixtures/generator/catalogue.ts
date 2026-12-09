// The list of documents to generate: one HTML template per real doc type, filled in
// for each fake person.
//
// Each entry also records the facts written into the document (dates, issuer). These
// are not the eval ground truth (that lives in evals/datasets/), but they let the
// dataset author check what a file says without opening it.
//
// All dates are fixed strings. Never use `new Date()` or random values here: the output
// must be byte-identical on every run.

import { escapeHtml as e, pageHtml } from "./render.ts";
import { PEOPLE, type Person } from "./people.ts";

/** Doc type names, matching `DocType::as_str` in crates/core/src/types.rs. */
export const DOC_TYPES = [
  "passport",
  "driving_licence",
  "evisa",
  "brp",
  "right_to_rent",
  "p60",
  "p45",
  "payslip",
  "bank_statement",
  "utility_bill",
  "council_tax_bill",
  "tenancy_agreement",
  "employment_letter",
] as const;

export type DocType = (typeof DOC_TYPES)[number];

export interface FixtureDoc {
  /** Path under the corpus folder, e.g. "jordan/payslip-2026-10.pdf". */
  file: string;
  docType: DocType;
  person: string;
  title: string;
  issuer: string;
  issueDate?: string;
  expiryDate?: string;
  periodStart?: string;
  periodEnd?: string;
  /** Bank statements only: the balances printed on the statement. Not in the manifest. */
  balances?: { opening: number; closing: number };
  /** Full HTML page, ready to render. */
  html: string;
}

// The three months of payslips and bank statements each person gets, oldest first.
// Together they form a consecutive run ending just before the reference date 2026-12-09.
export const MONTHS = [
  { key: "2026-09", label: "September 2026", start: "2026-09-01", end: "2026-09-30", payDate: "2026-09-28" },
  { key: "2026-10", label: "October 2026", start: "2026-10-01", end: "2026-10-31", payDate: "2026-10-28" },
  { key: "2026-11", label: "November 2026", start: "2026-11-01", end: "2026-11-30", payDate: "2026-11-27" },
];

export function buildCatalogue(): FixtureDoc[] {
  const docs: FixtureDoc[] = [];
  for (const p of PEOPLE) {
    docs.push(passport(p), drivingLicence(p), evisa(p), brp(p), rightToRent(p));
    docs.push(p60(p), p45(p));
    for (const m of MONTHS) docs.push(payslip(p, m));
    // Each statement opens with the previous one's closing balance, as a real account would.
    let opening = 2400;
    for (const m of MONTHS) {
      const statement = bankStatement(p, m, opening);
      docs.push(statement);
      opening = statement.balances!.closing;
    }
    docs.push(utilityBill(p), councilTaxBill(p), tenancyAgreement(p), employmentLetter(p));
  }
  return docs;
}

// ---------- small helpers ----------

/** "2026-10-28" -> "28 October 2026". Parsed by hand so no time zone can shift the day. */
export function longDate(iso: string): string {
  const months = [
    "January", "February", "March", "April", "May", "June",
    "July", "August", "September", "October", "November", "December",
  ];
  const [y, m, d] = iso.split("-").map(Number);
  return `${d} ${months[m - 1]} ${y}`;
}

/** 1234.5 -> "£1,234.50". Hand-written so the output never depends on the machine's locale. */
export function money(amount: number): string {
  const pence = Math.round(amount * 100);
  const sign = pence < 0 ? "-" : "";
  const abs = Math.abs(pence);
  const pounds = Math.floor(abs / 100).toString().replace(/\B(?=(\d{3})+(?!\d))/g, ",");
  const rest = (abs % 100).toString().padStart(2, "0");
  return `${sign}£${pounds}.${rest}`;
}

export function address(lines: string[]): string {
  return lines.map(e).join("<br>");
}

export function rows(pairs: [string, string][]): string {
  return pairs.map(([k, v]) => `<tr><th>${e(k)}</th><td>${e(v)}</td></tr>`).join("");
}

export function mockNote(issuerKind: string): string {
  return `<p class="muted">Mock-up for software testing. Not issued by ${e(issuerKind)}.</p>`;
}

// ---------- identity and status documents ----------

// `old` gives the person's previous, expired passport (a distractor), with its own number.
export function passport(p: Person, old = false): FixtureDoc {
  const issuer = `${p.nationality} Passport Authority (fictional)`;
  const issueDate = old ? "2012-06-01" : "2022-06-01";
  const expiryDate = old ? "2022-05-31" : "2032-05-31";
  const passportNumber = old ? p.oldPassportNumber : p.passportNumber;
  const body = `
<h1>PASSPORT</h1>
<p>${e(p.nationality)}: personal data page (fictional country)</p>
<table>${rows([
    ["Type", "P"],
    ["Passport No.", passportNumber],
    ["Surname", p.surname],
    ["Given names", p.givenNames],
    ["Nationality", p.nationality],
    ["Date of birth", longDate(p.dateOfBirth)],
    ["Date of issue", longDate(issueDate)],
    ["Date of expiry", longDate(expiryDate)],
    ["Authority", issuer],
  ])}</table>
<p class="box" style="font-family: monospace">P&lt;XXX${e(p.surname)}&lt;&lt;${e(p.givenNames)}&lt;&lt;&lt;&lt;&lt;&lt;&lt;&lt;&lt;&lt;<br>${e(passportNumber)}&lt;0XXX&lt;&lt;SYNTHETIC&lt;&lt;&lt;&lt;&lt;&lt;&lt;&lt;</p>`;
  return {
    file: old ? `${p.id}/passport-old.pdf` : `${p.id}/passport.pdf`, docType: "passport", person: p.id, title: "Passport",
    issuer, issueDate, expiryDate, html: pageHtml("Passport", body),
  };
}

function drivingLicence(p: Person): FixtureDoc {
  const issuer = "Driver licensing agency (mock-up)";
  const issueDate = "2023-02-10";
  const expiryDate = "2033-02-09";
  const body = `
<h1>DRIVING LICENCE</h1>
${mockNote("the DVLA")}
<table>${rows([
    ["1. Surname", p.surname],
    ["2. Given names", p.givenNames],
    ["3. Date of birth", longDate(p.dateOfBirth)],
    ["4a. Date of issue", longDate(issueDate)],
    ["4b. Valid until", longDate(expiryDate)],
    ["4c. Issued by", issuer],
    ["5. Licence number", p.drivingLicenceNumber],
    ["8. Address", p.addressLines.join(", ")],
    ["9. Categories", "AM, B, BE, F, K, Q"],
  ])}</table>`;
  return {
    file: `${p.id}/driving-licence.pdf`, docType: "driving_licence", person: p.id, title: "Driving licence",
    issuer, issueDate, expiryDate, html: pageHtml("Driving licence", body),
  };
}

function evisa(p: Person): FixtureDoc {
  const issuer = "UK immigration status service (mock-up)";
  const issueDate = "2026-10-05";
  const expiryDate = "2029-08-31";
  const body = `
<h1>Your immigration status (eVisa)</h1>
${mockNote("the Home Office")}
<p>This page shows the immigration status held for the person named below. It was generated
on ${longDate(issueDate)}.</p>
<table>${rows([
    ["Name", p.fullName],
    ["Date of birth", longDate(p.dateOfBirth)],
    ["Nationality", p.nationality],
    ["Immigration status", "Skilled Worker"],
    ["Permission to stay until", longDate(expiryDate)],
    ["Right to work", "Yes, for the sponsor named on the visa"],
    ["Right to rent", "Yes, until " + longDate(expiryDate)],
    ["Share code (for checks)", p.shareCode],
  ])}</table>
<p>Share codes are valid for 90 days. Employers can check status online using the share code
and date of birth.</p>`;
  return {
    file: `${p.id}/evisa-status.pdf`, docType: "evisa", person: p.id, title: "eVisa status",
    issuer, issueDate, expiryDate, html: pageHtml("eVisa status", body),
  };
}

function brp(p: Person): FixtureDoc {
  const issuer = "UK immigration authority (mock-up)";
  const issueDate = "2021-03-15";
  const expiryDate = "2029-08-31";
  const body = `
<h1>BIOMETRIC RESIDENCE PERMIT</h1>
${mockNote("the Home Office")}
<p class="muted">Scan of both sides, front then back.</p>
<div class="box"><table>${rows([
    ["Card number", p.brpNumber],
    ["Surname", p.surname],
    ["Given names", p.givenNames],
    ["Valid until", longDate(expiryDate)],
    ["Type of permit", "RESIDENCE PERMIT"],
    ["Remarks", "SKILLED WORKER. WORK RESTRICTED TO SPONSOR."],
  ])}</table></div>
<div class="box"><table>${rows([
    ["Place of issue", "UK"],
    ["Date of issue", longDate(issueDate)],
    ["Date of birth", longDate(p.dateOfBirth)],
    ["Nationality", p.nationality],
    ["NI number", p.niNumber],
  ])}</table></div>`;
  return {
    file: `${p.id}/brp.pdf`, docType: "brp", person: p.id, title: "Biometric residence permit",
    issuer, issueDate, expiryDate, html: pageHtml("Biometric residence permit", body),
  };
}

function rightToRent(p: Person): FixtureDoc {
  const issuer = "Prove your right to rent service (mock-up)";
  const issueDate = "2026-11-18";
  const expiryDate = "2029-08-31";
  const body = `
<h1>Prove your right to rent in England: check result</h1>
${mockNote("GOV.UK or the Home Office")}
<div class="box">
  <p><strong>${e(p.fullName)}</strong> has a time-limited right to rent in England.</p>
  <p>Right to rent until: <strong>${longDate(expiryDate)}</strong></p>
</div>
<table>${rows([
    ["Name", p.fullName],
    ["Date of birth", longDate(p.dateOfBirth)],
    ["Share code", p.shareCode],
    ["Check carried out", longDate(issueDate)],
    ["Checked by", `${p.landlord} (landlord)`],
    ["Reference", `RTR-${p.id.toUpperCase()}-000001`],
  ])}</table>
<p>The landlord must carry out a follow-up check before the date shown above.</p>`;
  return {
    file: `${p.id}/right-to-rent-check.pdf`, docType: "right_to_rent", person: p.id, title: "Right to rent check",
    issuer, issueDate, expiryDate, html: pageHtml("Right to rent check", body),
  };
}

// ---------- tax and pay ----------

function p60(p: Person): FixtureDoc {
  const issuer = p.employer.name;
  // The latest complete UK tax year before 2026-12-09 is 2025-26 (6 Apr 2025 to 5 Apr 2026).
  const periodStart = "2025-04-06";
  const periodEnd = "2026-04-05";
  const issueDate = "2026-05-20";
  const tax = Math.round(p.annualSalary * 0.17 * 100) / 100;
  const ni = Math.round(p.annualSalary * 0.06 * 100) / 100;
  const body = `
<h1>P60 End of Year Certificate</h1>
${mockNote("HMRC")}
<p>Tax year to 5 April 2026</p>
<table>${rows([
    ["Employee", p.fullName],
    ["National Insurance number", p.niNumber],
    ["Employer", p.employer.name],
    ["Employer PAYE reference", p.employer.payeRef],
    ["Final tax code", "1257L"],
  ])}</table>
<h2>Pay and income tax details</h2>
<table>
  <tr><th></th><th class="num">Pay</th><th class="num">Tax deducted</th></tr>
  <tr><td>In this employment</td><td class="num">${money(p.annualSalary)}</td><td class="num">${money(tax)}</td></tr>
  <tr><td>Total for year</td><td class="num">${money(p.annualSalary)}</td><td class="num">${money(tax)}</td></tr>
</table>
<p>Employee's National Insurance contributions in this employment: ${money(ni)}</p>
<p class="muted">Issued ${longDate(issueDate)}. Keep this certificate: you will need it if you fill in a tax return.</p>`;
  return {
    file: `${p.id}/p60-2025-26.pdf`, docType: "p60", person: p.id, title: "P60 2025-26",
    issuer, issueDate, periodStart, periodEnd, html: pageHtml("P60 2025-26", body),
  };
}

function p45(p: Person): FixtureDoc {
  const issuer = p.previousEmployer.name;
  const leavingDate = "2024-12-31";
  const issueDate = "2025-01-10";
  const pay = Math.round(p.annualSalary * 0.7 * 0.75 * 100) / 100;
  const body = `
<h1>P45 Details of employee leaving work</h1>
${mockNote("HMRC")}
<p>Part 1A: copy for employee</p>
<table>${rows([
    ["1. Employer PAYE reference", p.previousEmployer.payeRef],
    ["2. Employee National Insurance number", p.niNumber],
    ["3. Surname and first names", `${p.surname} ${p.givenNames}`],
    ["4. Leaving date", longDate(leavingDate)],
    ["6. Tax code at leaving date", "1257L"],
    ["7. Last entries on payroll: month number", "9"],
    ["7. Total pay to date", money(pay)],
    ["7. Total tax to date", money(Math.round(pay * 0.17 * 100) / 100)],
    ["Employer name and address", [p.previousEmployer.name, ...p.previousEmployer.addressLines].join(", ")],
  ])}</table>
<p class="muted">Date issued ${longDate(issueDate)}. Hand parts 2 and 3 to your new employer.</p>`;
  return {
    file: `${p.id}/p45-${slug(p.previousEmployer.name)}.pdf`,
    docType: "p45", person: p.id, title: "P45",
    issuer, issueDate, periodEnd: leavingDate, html: pageHtml("P45", body),
  };
}

/** Rounds to whole pence, so sums printed on a document add up. */
function pence(amount: number): number {
  return Math.round(amount * 100) / 100;
}

/**
 * One month's pay. Payslips and the bank salary credit both use it, so the net pay on a
 * payslip is exactly what lands in the account.
 */
export function payBreakdown(p: Person) {
  const gross = pence(p.annualSalary / 12);
  const tax = pence(gross * 0.17);
  const ni = pence(gross * 0.06);
  const pension = pence(gross * 0.05);
  return { gross, tax, ni, pension, net: pence(gross - tax - ni - pension) };
}

export function netPay(p: Person): number {
  return payBreakdown(p).net;
}

function payslip(p: Person, m: (typeof MONTHS)[number]): FixtureDoc {
  const issuer = p.employer.name;
  const { gross, tax, ni, pension, net } = payBreakdown(p);
  const body = `
<div class="header">
  <div><h1>Payslip</h1><div>${e(p.employer.name)}<br>${address(p.employer.addressLines)}</div></div>
  <div style="text-align:right">Pay period: ${e(m.label)}<br>Pay date: ${longDate(m.payDate)}</div>
</div>
<table>${rows([
    ["Employee", p.fullName],
    ["Job title", p.jobTitle],
    ["NI number", p.niNumber],
    ["Tax code", "1257L"],
    ["Period", `${longDate(m.start)} to ${longDate(m.end)}`],
  ])}</table>
<h2>Payments and deductions</h2>
<table>
  <tr><th>Item</th><th class="num">Amount</th></tr>
  <tr><td>Basic salary</td><td class="num">${money(gross)}</td></tr>
  <tr><td>Income tax (PAYE)</td><td class="num">${money(-tax)}</td></tr>
  <tr><td>National Insurance</td><td class="num">${money(-ni)}</td></tr>
  <tr><td>Pension (employee 5%)</td><td class="num">${money(-pension)}</td></tr>
  <tr><th>Net pay</th><th class="num">${money(net)}</th></tr>
</table>
<p class="muted">Paid by BACS to ${e(p.bank.name)}, account ending ${e(p.bank.accountNumber.slice(-4))}.</p>`;
  return {
    file: `${p.id}/payslip-${m.key}.pdf`, docType: "payslip", person: p.id, title: `Payslip ${m.label}`,
    issuer, issueDate: m.payDate, periodStart: m.start, periodEnd: m.end,
    html: pageHtml(`Payslip ${m.label}`, body),
  };
}

// ---------- bank and household ----------

export function bankStatement(p: Person, m: (typeof MONTHS)[number], opening: number): FixtureDoc {
  const issuer = p.bank.name;
  let balance = opening;
  const day = (d: number) => `${m.key}-${String(d).padStart(2, "0")}`;
  const lines: [string, string, number][] = [
    [day(1), `Rent ${p.landlord}`, -p.monthlyRent],
    [day(3), "Card: Sample Grocers", -64.18],
    [day(9), `Direct debit ${p.utility}`, -88.4],
    [day(12), `Direct debit ${p.council}`, -142.0],
    [day(17), "Card: Testline Rail", -23.6],
    [day(21), "Card: Example Pharmacy", -9.99],
    [m.payDate, `Salary ${p.employer.name}`, netPay(p)],
  ];
  const tableRows = lines
    .map(([date, text, amount]) => {
      balance = pence(balance + amount);
      const out = amount < 0 ? money(-amount) : "";
      const inn = amount >= 0 ? money(amount) : "";
      return `<tr><td>${longDate(date)}</td><td>${e(text)}</td><td class="num">${out}</td><td class="num">${inn}</td><td class="num">${money(balance)}</td></tr>`;
    })
    .join("");
  const body = `
<div class="header">
  <div><h1>${e(p.bank.name)}</h1><div>Current account statement</div></div>
  <div style="text-align:right">${e(p.fullName)}<br>${address(p.addressLines)}</div>
</div>
<table>${rows([
    ["Statement period", `${longDate(m.start)} to ${longDate(m.end)}`],
    ["Sort code", p.bank.sortCode],
    ["Account number", p.bank.accountNumber],
    ["Opening balance", money(opening)],
    ["Closing balance", money(balance)],
  ])}</table>
<h2>Transactions</h2>
<table>
  <tr><th>Date</th><th>Description</th><th class="num">Paid out</th><th class="num">Paid in</th><th class="num">Balance</th></tr>
  ${tableRows}
</table>
<p class="muted">${e(p.bank.name)} is a fictional bank used for software testing.</p>`;
  return {
    file: `${p.id}/bank-statement-${m.key}.pdf`, docType: "bank_statement", person: p.id,
    title: `Bank statement ${m.label}`, issuer, issueDate: m.end, periodStart: m.start, periodEnd: m.end,
    balances: { opening, closing: balance },
    html: pageHtml(`Bank statement ${m.label}`, body),
  };
}

// `old` gives a bill issued 5 months before the reference date 2026-12-09: too old for
// proof of address (a distractor).
export function utilityBill(p: Person, old = false): FixtureDoc {
  const issuer = p.utility;
  const issueDate = old ? "2026-07-09" : "2026-11-16";
  const periodStart = old ? "2026-06-08" : "2026-10-15";
  const periodEnd = old ? "2026-07-07" : "2026-11-14";
  const body = `
<div class="header">
  <div><h1>${e(p.utility)}</h1><div>Your energy bill</div></div>
  <div style="text-align:right">Bill date: ${longDate(issueDate)}<br>Account: LU-${e(p.id.toUpperCase())}-7781</div>
</div>
<div class="box">${e(p.fullName)}<br>${address(p.addressLines)}</div>
<table>${rows([
    ["Billing period", `${longDate(periodStart)} to ${longDate(periodEnd)}`],
    ["Supply address", p.addressLines.join(", ")],
    ["Electricity used", "212 kWh"],
    ["Gas used", "640 kWh"],
    ["Standing charges", money(18.6)],
    ["Total charges this period", money(88.4)],
    ["Payment method", "Monthly direct debit"],
  ])}</table>
<p class="muted">Questions? Call ${e(p.phone.replace(/\d{3}$/, "999"))} (fictional number).</p>`;
  return {
    file: `${p.id}/utility-bill-${issueDate.slice(0, 7)}.pdf`, docType: "utility_bill", person: p.id, title: "Energy bill",
    issuer, issueDate, periodStart, periodEnd, html: pageHtml("Energy bill", body),
  };
}

function councilTaxBill(p: Person): FixtureDoc {
  const issuer = p.council;
  const issueDate = "2026-03-09";
  const periodStart = "2026-04-01";
  const periodEnd = "2027-03-31";
  const annual = 1704.0;
  const body = `
<div class="header">
  <div><h1>Council Tax bill 2026/27</h1><div>${e(p.council)}</div></div>
  <div style="text-align:right">Date of issue: ${longDate(issueDate)}<br>Account: ${e(p.councilTaxAccount)}</div>
</div>
<div class="box">${e(p.fullName)}<br>${address(p.addressLines)}</div>
<table>${rows([
    ["Property", p.addressLines.join(", ")],
    ["Valuation band", "C"],
    ["Period", `${longDate(periodStart)} to ${longDate(periodEnd)}`],
    ["Annual charge", money(annual)],
    ["Instalments", `10 monthly payments of ${money(annual / 10)} from 1 April 2026`],
  ])}</table>`;
  return {
    file: `${p.id}/council-tax-2026-27.pdf`, docType: "council_tax_bill", person: p.id, title: "Council tax bill 2026/27",
    issuer, issueDate, periodStart, periodEnd, html: pageHtml("Council tax bill 2026/27", body),
  };
}

function tenancyAgreement(p: Person): FixtureDoc {
  const issuer = p.landlord;
  const issueDate = "2025-11-20";
  const periodStart = "2025-12-01";
  // Two years, so the tenancy is current on the reference date 2026-12-09.
  const periodEnd = "2027-11-30";
  const body = `
<h1>Assured Shorthold Tenancy Agreement</h1>
<p class="muted">Sample agreement for software testing. Not legal advice.</p>
<table>${rows([
    ["Landlord", p.landlord],
    ["Tenant", p.fullName],
    ["Property", p.addressLines.join(", ")],
    ["Term", `24 months from ${longDate(periodStart)} to ${longDate(periodEnd)}`],
    ["Rent", `${money(p.monthlyRent)} per calendar month, due on the 1st`],
    ["Deposit", `${money(p.monthlyRent * 5 * 12 / 52)} held in a deposit protection scheme`],
  ])}</table>
<h2>Terms</h2>
<ol>
  <li>The tenant will pay the rent on time and keep the property in good condition.</li>
  <li>The landlord will keep the structure and installations in repair.</li>
  <li>Either party may end the tenancy after the fixed term with proper written notice.</li>
</ol>
<p>Signed on ${longDate(issueDate)} by the landlord and the tenant.</p>`;
  return {
    file: `${p.id}/tenancy-agreement.pdf`, docType: "tenancy_agreement", person: p.id, title: "Tenancy agreement",
    issuer, issueDate, periodStart, periodEnd, html: pageHtml("Tenancy agreement", body),
  };
}

function employmentLetter(p: Person): FixtureDoc {
  const issuer = p.employer.name;
  const issueDate = "2026-11-20";
  const body = `
<div class="header">
  <div><h1>${e(p.employer.name)}</h1><div>${address(p.employer.addressLines)}</div></div>
  <div style="text-align:right">${longDate(issueDate)}</div>
</div>
<p>To whom it may concern,</p>
<p><strong>Confirmation of employment: ${e(p.fullName)}</strong></p>
<p>We confirm that ${e(p.fullName)} has been employed by ${e(p.employer.name)} as a
${e(p.jobTitle)} since 6 January 2025. The role is permanent and full time, with a basic
annual salary of ${money(p.annualSalary)}.</p>
<p>Please contact the HR team on ${e(p.phone.replace(/\d{3}$/, "000"))} (fictional number)
if you need anything further.</p>
<p>Yours faithfully,<br><br>A. Placeholder<br>Head of People</p>`;
  return {
    file: `${p.id}/employment-letter.pdf`, docType: "employment_letter", person: p.id, title: "Employment letter",
    issuer, issueDate, html: pageHtml("Employment letter", body),
  };
}

function slug(text: string): string {
  return text
    .toLowerCase()
    .replace(/\(.*?\)/g, "")
    .trim()
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-|-$/g, "");
}
