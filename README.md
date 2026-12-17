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
one AI agent on [rig](https://github.com/0xPlaygrounds/rig) working through six
[tools](crates/core/src/agent/tools.rs). Labels come back as structured output checked against
a [schema, with fallbacks](crates/core/src/classify/chain.rs), and the checks are plain
[rules](crates/core/src/rules.rs) the model can't overrule. Tests never call a live model: they
use a mock and [recorded replies](crates/core/src/provider/cassette.rs). A
[golden set](evals/golden/cases.json) of 23 hand-checked cases runs live through the `aidm`
command line, and each run is saved and sent to Braintrust: average pass rate 0.83 on
[11 Dec](evals/results/golden/2026-12-11T16-56-21Z.json) and 0.91 on
[13 Dec](evals/results/golden/2026-12-13T19-52-51Z.json), with newer prompts, 3 runs per case.
Every model call is [traced](crates/core/src/telemetry.rs) with tokens, latency and cost. More:
[how it works](docs/how-it-works.md), [spec](docs/spec.md), [decisions](docs/decisions).

## Your files and privacy

- The app reads only the folders you add.
- The AI can search and suggest, but only you change files. Apply copies a pack into a new
  folder and Undo takes those copies back. Moving or renaming in the app's file list is
  always your own action.
- Document text and pictures go to the AI provider ([Nebius](https://nebius.com) only for now) only after
  you agree. The model sees short ids, not file names or paths.
- Your index, your name and the API key (in macOS Keychain) stay on your Mac. Traces hold no
  document text, names or paths.

## Build and run

```sh
git clone https://github.com/goingtogogo/ai-doc-packer.git
cd ai-doc-packer
cargo run -p aidm-app --release
```

Paste an API key in Settings (⌘,).

## Please note

- **Not legal or immigration advice.** doc packer helps you find and gather documents, and
  it can be wrong. Always check the official requirements for your application.
- **Your documents and the AI provider.** When you agree, the text and images of your
  documents are sent to the AI provider to be read, and the provider's terms and privacy
  policy apply. Only send documents you have the right to share.
- **Test data is fake.** Every document in [`fixtures/`](fixtures) is fictional and marked
  SYNTHETIC. Names of organisations (such as HMRC or the Home Office) appear only to make
  the examples realistic.

## Licence and credits

MIT, see [LICENSE](LICENSE). Built with [GPUI](https://github.com/zed-industries/zed/tree/main/crates/gpui),
[gpui-component](https://github.com/longbridge/gpui-component),
[gpui-kit](https://github.com/longbridge/gpui-kit) and [rig](https://github.com/0xPlaygrounds/rig).
