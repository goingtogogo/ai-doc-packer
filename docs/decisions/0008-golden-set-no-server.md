# 0008 — Golden set on Braintrust; no server

Status: **Accepted** (owner, 2026-12-11, #140; corrected 2026-12-12, #153). Supersedes 0005
and the Postgres and CI-replay parts of 0002.

## Context
The replay eval suites and the planned Axum + PostgreSQL server with its hosted dashboard
were never needed to judge a change: the live golden set (`evals/README.md`) does that,
and the Rust replay tests cover the pipeline for free. Before Week 5 the code must be small
and work end to end.

**Correction (#153):** the first version of this record also dropped Braintrust. The owner
dropped only our own server and dashboard, not Braintrust, and did not approve removing it.
The course repo (ai-engineering-fundamentals) runs its evals on Braintrust, and this repo
follows it.

## Decision
- `evals/` keeps only the golden set (TypeScript, calls `aidm ... --json`, live, owner only).
  Results go to `evals/results/golden/`; the old replay results stay in `evals/results/replay/`.
- Braintrust stays: each live golden run is also sent to it with `Eval()`, so runs and their
  comparisons show in its dashboard. Its key lives in Keychain (`aidm-braintrust`).
- No `server` crate, no PostgreSQL, no hosted dashboard of our own. Traces stay in the
  app's SQLite.
- Recorded replies (`evals/cassettes/v1`) stay, for the Rust tests and the app's demo mode.

## Consequences
- The CLI's JSON output is still a contract: the golden set parses it.
- CI runs no eval and uploads nothing: only cargo checks, and typecheck and tests in
  `evals/` and `fixtures/`.
- Live quality numbers come from golden runs only; the local results file is the record,
  Braintrust is the view.
