# 0008 — Golden set only; no Braintrust, no server

Status: **Accepted** (owner, 2026-12-11, #140). Supersedes 0005 and the Braintrust,
Postgres and CI-replay parts of 0002.

## Context
The replay eval suites, the Braintrust upload and the planned Axum + PostgreSQL server
were never needed to judge a change: the live golden set (`evals/README.md`) does that,
and the Rust replay tests cover the pipeline for free. Before Week 5 the code must be small
and work end to end.

## Decision
- `evals/` keeps only the golden set (TypeScript, calls `aidm ... --json`, live, owner only).
  Results go to `evals/results/golden/`; the old replay results stay in `evals/results/replay/`.
- No Braintrust, no `server` crate, no PostgreSQL, no hosted dashboard. Traces stay in the
  app's SQLite.
- Recorded replies (`evals/cassettes/v1`) stay, for the Rust tests and the app's demo mode.

## Consequences
- The CLI's JSON output is still a contract: the golden set parses it.
- CI runs no eval: only cargo checks, and typecheck and tests in `evals/` and `fixtures/`.
- Live quality numbers come from golden runs only.
