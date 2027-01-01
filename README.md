# 📑☁ doc packer ai agent

Fast macos app in Rust (GPUI) that gathers the documents you ask for into one pack. For when the visa form wants six documents and you know they're somewhere on your Mac.

![Asking for photo ID and proof of address: the chat checks the files and proposes a pack to copy](docs/images/bank-account.gif)

**Status:** early and unfinished. Things will change.

## Description

Add the folders where you keep your documents. The app reads each file and labels it:
passport, payslip, bank statement, bill. Then ask in the chat for what you need, for example
"photo ID and proof of address for a bank account". It finds the files, checks them (still
valid? recent enough? in your name?) and shows a plan you can change before anything is copied.

Under the hood: all logic is in a Rust [`core`](crates/core/src), and the app is a thin
[GPUI](https://github.com/zed-industries/zed/tree/main/crates/gpui) layer on top. The chat is
one AI agent on [rig](https://github.com/0xPlaygrounds/rig) working through seven
[tools](crates/core/src/agent/tools.rs). Labels come back as structured output checked against
a [schema, with fallbacks](crates/core/src/classify/chain.rs), and the checks are plain
[rules](crates/core/src/rules.rs) the model can't overrule. Tests never call a live model: they
use a mock and [recorded replies](crates/core/src/provider/cassette.rs). A
[golden set](evals/golden/cases.json) of 23 hand-checked cases runs live through the `docpack`
command line, and each run is saved and sent to Braintrust: average pass rate 0.83 on
[11 Dec](evals/results/golden/2026-12-11T16-56-21Z.json) and 0.91 on
[13 Dec](evals/results/golden/2026-12-13T19-52-51Z.json), with newer prompts, 3 runs per case.
Every model call is [traced](crates/core/src/telemetry.rs) with tokens, latency and cost. More:
[how it works](docs/how-it-works.md), [architecture](docs/architecture.md), [spec](docs/spec.md).

**Tests:** `cargo test` runs over 800 Rust tests (core, CLI and app) against a mock model and
recorded replies, so they never spend money. The eval code has its own tests (`npm test` in `evals/`).

## Features

- **Reads your folders, labels each file:** passport, payslip, bank statement, bill and more,
  with the name and dates on it. Scans and photos are read too (HEIC included).
- **Follows your folders:** while the app is open, a file added, changed or deleted in Finder
  shows in the list. Up to 20 new files are labelled on their own; for more, the app asks.
  Drag a file from Finder onto a folder in the list to copy it in.
- **Chat to find documents** (⌘K): ask a question ("When does my passport expire?") or ask
  for a set ("photo ID and proof of address for a bank account").
- **Ready packs:** UK visa and rental application, defined in YAML in [`packs/`](packs). You
  can also name your own set in the chat.
- **Fixed checks:** still valid, newest, in your name, recent enough, the last 3 months
  covered. The model can't overrule them.
- **A plan before anything happens:** each slot is shown as ok, problem or missing. Apply
  (⌘↩) copies the files into a new folder with a checklist. Undo (⌘Z) removes only those copies.
- **A file list like Finder's:** filter, Quick Look (⌘Y), Reveal in Finder, rename, cut,
  copy and paste, drag to move. You can fix a wrong label with one click.
- **A preview next to the list** (Space): read a PDF or a photo, search it (⌘F), print it (⌘P),
  and fill in a form and save a copy. The original never changes.
- **Clear on cost:** the footer shows what the session has spent and the model in use.

## Your files and privacy

- The app reads only the folders you add and the files you drag in.
- The AI can search and suggest, but only you change files. Apply copies a pack into a new
  folder and Undo takes those copies back. Moving or renaming in the app's file list is
  always your own action.
- You choose the AI in Settings. **On this Mac** (Qwen) is private: your documents never leave it.
  **Cloud** (DeepSeek) is faster: document text and pictures go to [Nebius](https://nebius.com), only
  after you agree.
- The model sees short ids, not file names or paths. The chat is told your name, to know which
  documents are yours.
- Your index and the API key (in macOS Keychain) stay on your Mac. Traces hold no
  document text, names or paths.

## Build and run

```sh
git clone https://github.com/goingtogogo/ai-doc-packer.git
cd ai-doc-packer
cargo run -p doc-packer --release
```

Then choose the AI in Settings (⌘,):

- **Cloud** (DeepSeek at Nebius): paste an API key.
- **On this Mac** (Qwen): run `brew install llama.cpp`, and put `Qwen3.5-4B-Q4_K_M.gguf` and
  `mmproj-Qwen3.5-4B-BF16.gguf` (3.4 GB together) in `~/models/Qwen3.5-4B-GGUF`. Take them from
  [this page](https://huggingface.co/lmstudio-community/Qwen3.5-4B-GGUF/tree/f9f88ac3e234be915e23811a6d28ea287bdb927e):
  the app uses no other version.

## Please note

- **Not legal or immigration advice.** doc packer helps you find and gather documents, and
  it can be wrong. Always check the official requirements for your application.
- **Your documents and the AI provider.** With Cloud, when you agree, the text and images of your
  documents are sent to the AI provider to be read, and the provider's terms and privacy
  policy apply. Only send documents you have the right to share.
- **Test data is fake.** Every document in [`fixtures/`](fixtures) is fictional and marked
  SYNTHETIC. Names of organisations appear only to make the examples realistic.

## Key decisions

- [GPUI over Tauri](docs/decisions/0001-gpui-over-tauri.md), for a fast native app.
- [One chat agent on rig](docs/decisions/0007-agent-first-rig.md), with tools and limits we own.
- [Hosted open-weight models behind a provider trait](docs/decisions/0003-hosted-models.md).
- [Evals in TypeScript and Braintrust, calling the Rust CLI](docs/decisions/0002-ts-eval-harness.md).

All records: [docs/decisions](docs/decisions).

## Licence and credits

MIT, see [LICENSE](LICENSE). Built with [GPUI](https://github.com/zed-industries/zed/tree/main/crates/gpui),
[gpui-component](https://github.com/longbridge/gpui-component),
[gpui-kit](https://github.com/longbridge/gpui-kit) and [rig](https://github.com/0xPlaygrounds/rig).
