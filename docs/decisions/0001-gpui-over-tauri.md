# 0001 — GPUI + gpui-component for the desktop app

Status: **Accepted** after the week-1 GPUI spike (issues #3, #4; `docs/spikes/gpui.md`).
Exact 120 fps and cold-start (500 ms) measurements are deferred to a follow-up.

## Context
The app must feel instant: cold start < 500 ms, 120 fps scrolling over 10k rows, streaming
markdown in the agent panel (spec §6). Options: Tauri (web UI over a Rust core) or GPUI
(Zed's native GPU UI) with gpui-component.

## Decision
Use GPUI + gpui-component, with git revisions pinned. The app crate stays a thin layer over
`core`, so the UI can be swapped without touching logic.

## Consequences
- Native speed and an all-Rust codebase, a strong portfolio signal.
- Young, fast-moving API with thin docs: pin revisions, and read examples (gpui-component's
  stream-markdown, table, input).
- Builds only on macOS in CI (macOS runner).
- **Go/no-go:** if the spike can't show a window, a virtualised list and a streaming markdown
  panel in ~2 days, fall back to Tauri and supersede this record.
