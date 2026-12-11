# 0005 — SQLite in the app, PostgreSQL only on the server

Status: **Superseded by [0008](0008-golden-set-no-server.md)** (no server: SQLite only)

## Context
The app must work offline for one person. The live dashboard needs a shared store for
traces and eval summaries, and the project should show PostgreSQL skills.

## Decision
The desktop app uses **SQLite only** (index, extraction cache, plans, operations log, traces).
PostgreSQL exists only in the hosted `server` crate: trace metadata and eval-run summaries.

## Consequences
- The app never depends on the server; trace upload is opt-in and batched.
- Server rows hold metadata only, never document text, names or paths.
- Two database dialects; keep each layer's queries in its own crate.
