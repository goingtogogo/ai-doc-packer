# doc-packer

The GPUI spike's findings are in [`docs/spikes/gpui.md`](../../docs/spikes/gpui.md).

Build once, then launch the binary directly so `cargo` adds no time:
`cargo build -p doc-packer --release && ./target/release/doc-packer`

The app shares the CLI's data folder (`~/Library/Application Support/ai-doc-packer`; an older
`ai-doc-manager` folder is renamed to it once):
`index.sqlite` is the same index `docpack index` writes, and `app.toml` holds the app's
folder list and owner profile. Indexing passes every added folder to core, so files the
CLI indexed from other folders are dropped on the app's next run.

- `src/main.rs`: the window, the file list (⌘O add folder, `/` filter, ↑/↓), the
  progress line with Cancel, the settings pane (⌘,) and the ⌘K binding.
- `src/workspace/view.rs`: the top bar (breadcrumbs, search, pack buttons, New chat),
  lined up with the list and chat columns, and the footer (progress, messages, cost).
- `src/workspace/columns.rs`: how wide the list, the preview and the chat are.
  `src/workspace/window_size.rs`: the window widening for the preview and going back.
- `src/theme.rs` and `themes/`: the look. Two gpui-kit themes (Apache-2.0, credited in
  [`themes/README.md`](themes/README.md)), a 13 px base text size and a few colour overrides.
- `src/indexer.rs`: runs core's re-index on a background thread with progress and stop.
- `src/rows.rs`: what each row shows (type, date, size, and a dot for a low-confidence
  type), filtering and selection.
- `src/preview.rs` and `src/preview/`: the preview column, its drawing threads and the cache of
  drawn pages. Core's `preview` module does the drawing.
- `src/workspace/onboarding.rs`: the steps before the documents (folder, name, AI), and the
  labelling that waits for them. `onboarding/view.rs` draws a step, `onboarding/ai_step.rs` the two
  AI cards, `onboarding/drawing.rs` the folder and its moving papers.
- `src/workspace/labelling_bar.rs`: the labelling progress over the file list.
- `src/key_field.rs`: the API key's text box and its Keychain calls, for Settings and the AI step.
  Tests get a Keychain in memory.
- `src/workspace/unsaved_form.rs`: saving a filled form, and the question before leaving one.
  `src/quit_event.rs`: Quit from the Dock and logging out ask too.
- `src/settings.rs`: `app.toml` (folders, owner name and aliases, the AI), and which onboarding
  step is next. No AI chosen is a state of its own (`ModelSetting`): then no model is called.
- `src/agent_panel.rs`: step indicators, streamed text, the image notice and the Plan
  card. Its pack buttons are drawn in the top bar.
- `src/pipeline.rs`: index → classify → plan → verify on a background thread, using
  core directly. Only unclassified files are sent to the model. In live mode, the first
  model call waits for the first-run notice (`notice_gate`, a `Provider::with_before_send`
  hook); accepting it is stored in
  `app.toml` (`provider_notice_acknowledged`), so it shows once. "Agree and send my documents" in
  the AI step stores the same.
  A model on this Mac gets no notice and no key: nothing is sent out. `local_model.rs` starts
  Qwen when a run needs it and stops it with the app (ADR 0011).
  The last plan shown goes with the next message, so the user can change it by chat.

Environment variables:

- `AIDM_REPLAY_DIR=<dir>`: replay recorded replies (e.g. `evals/cassettes/v1`) instead of
  the live provider. No key, no network, no cost. A request with no recording fails.
- `AIDM_AS_OF=YYYY-MM-DD`: replay mode only, the date the rules judge against (a recorded
  plan reply matches only the date it was recorded on). Unset, the date in the cassette
  folder's `defaults.toml` is used, else today. Live runs always use today.
- `AIDM_PACKS_DIR=<dir>`: where pack YAML files are read; default the repo's `packs/`.
- `AIDM_KEYCHAIN_SERVICE=<name>`: the Keychain item the live key is read from.
- `AIDM_LOCAL_MODEL_DIR=<dir>`: the folder with Qwen's two files; default `~/models/Qwen3.5-4B-GGUF`. Only the tested files are used.
- `AIDM_THEME=<name>`: a built-in theme to use instead of `macOS Classic Light`, e.g.
  `Hybrid Light`.

Every module but `main.rs` and `agent_panel.rs` holds no GPUI types, so it tests without
a window.
