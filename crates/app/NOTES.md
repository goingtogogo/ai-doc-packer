# aidm-app (GPUI spike)

The spike's findings are in [`docs/spikes/gpui.md`](../../docs/spikes/gpui.md): start-up
numbers (warm and near-cold), risks, the go/no-go proposal, and the owner's manual check,
including the cold launch and the refresh-rate note.

Build once, then launch the binary directly so `cargo` adds no time:
`cargo build -p aidm-app --release && ./target/release/aidm-app`

- `src/main.rs`: the window, the 10k-row virtualised list, and the ⌘K binding.
- `src/agent_panel.rs`: streaming markdown panel and input box. `AIDM_STREAM_REPEAT=N` plays
  each fake reply N times (for the manual check).
- `src/rows.rs`, `src/stream.rs`: plain logic with unit tests (fake rows, list selection,
  fake token stream). They hold no GPUI types, so they test without a window.
