# 0002 — TypeScript + Braintrust eval harness calling the Rust CLI

Status: **Superseded in part by [0008](0008-golden-set-no-server.md)** (no Postgres
mirror, no eval replay in CI; Braintrust stays, for the golden set)

## Context
Evals need datasets, scorers, experiment tracking and dashboards. Writing all of that in
Rust is slow. A TS + Braintrust setup already exists in a previous project (golden datasets,
small named scorers, timestamped results).

## Decision
Evals live in `evals/` (TypeScript + Braintrust) and call the product through
`aidm ... --json`. Rust stays the product; TS is the test rig. Results are also written to
`evals/results/<timestamp>.json` (committed) and mirrored to Postgres.

## Consequences
- The CLI's JSON output is a contract: changing it breaks evals, so treat it like an API.
- Two languages in CI (cargo and npm).
- CI runs evals against recorded responses (`--record` / `--replay`), free and deterministic.
