# aidm-app

The GPUI spike's findings are in [`docs/spikes/gpui.md`](../../docs/spikes/gpui.md).

Build once, then launch the binary directly so `cargo` adds no time:
`cargo build -p aidm-app --release && ./target/release/aidm-app`

The app shares the CLI's data folder (`~/Library/Application Support/ai-doc-manager`):
`index.sqlite` is the same index `aidm index` writes, and `app.toml` holds the app's
folder list and owner profile. Indexing passes every added folder to core, so files the
CLI indexed from other folders are dropped on the app's next run.

- `src/main.rs`: the window, the file list (⌘O add folder, `/` filter, ↑/↓), the
  progress line with Cancel, the settings pane (⌘,) and the ⌘K binding.
- `src/indexer.rs`: runs core's re-index on a background thread with progress and stop.
- `src/rows.rs`: what each row shows (type, key date, confidence dot, folder), filtering
  and selection.
- `src/settings.rs`: `app.toml` (folders, owner name and aliases).
- `src/agent_panel.rs`, `src/stream.rs`: the spike's streaming markdown panel.
  `AIDM_STREAM_REPEAT=N` plays each fake reply N times.

Every module but `main.rs` and `agent_panel.rs` holds no GPUI types, so it tests without
a window.
