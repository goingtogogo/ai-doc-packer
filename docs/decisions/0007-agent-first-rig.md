# 0007 — Agent-first: one chat agent on rig, with a harness we own

Status: **Proposed** (agreed in chat with the owner 2026-12-10; Accepted when the PR is OK'd)

> **Own your control flow** doesn't mean a fixed pipeline. It means we own the loop, the
> tools, the limits and the approvals, and the model chooses the path inside them.

## Context
Until Week 3 the app was a fixed pipeline (index → extract → classify → plan → verify), with
a model loop only inside the plan step. We wrote that loop, its retries and the provider
client ourselves. Questions about documents (Flow B) needed a second design, and the code
reinvented parts a library already gives. The owner's AI engineering course describes an
agent as model plus harness: the loop, tools, context, approvals and evals.

## Decision
- **One chat agent** handles both pack building and free questions. Its tools are plain
  functions in `core`: `search_documents`, `read_document`, `classify_document`,
  `check_pack`, `propose_pack` and `undo_last_apply` (spec §7.4). No sub-agents.
- **rig (`rig-core`)** runs the loop and the model calls. We keep owning the tools, the
  prompts, the step limit, the approvals and the traces.
- **Classification stays up front**, as plain code at index time, so search is fast. The
  agent can classify one file again when a label looks wrong.
- **Rules stay deterministic** and the model can't override them; `check_pack` and verify
  run them with an explicit `as_of`.
- **Copying needs a click:** there is no copy tool, only the Apply button on the Plan card.
- **Custom packs:** the agent may pass a list of document types; each type has default rules
  in YAML (spec §5).
- **Recording stays, simpler to keep working:** cassettes keep their hash key; a run with no
  date given replays with the cassette folder's stored `as_of` instead of today (spec §10).
- **rig's support for what Nebius needs** (strict JSON schema, images, extra fields, usage,
  cancel) is confirmed in the first rig ticket, before classify and vision move over.

## Consequences
- Flow B joins the MVP; the chat replaces the fixed plan step in the app and CLI.
- Amends ADR 0003: the hosted models stay, but our `LlmProvider` trait, hand-written loop and `async-openai` client are replaced by rig;
  the mock and record/replay wrap rig's model. Cassettes are recorded once more after the
  switch.
- rig is before 1.0, so upgrades may break its API. We pin the version and upgrade on purpose.
- The agent's path can vary between runs. Evals measure that (pass rate over a few runs on
  the golden set) instead of tests expecting one exact path.
