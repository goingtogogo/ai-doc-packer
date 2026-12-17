# doc packer

doc packer is a Mac app that helps you gather your personal papers for an application.
Add the folders where you keep your documents, then ask in the chat: *"build my UK visa
pack"*. It finds the right files, checks them (is the passport still valid? is the bill
from the last 3 months?) and copies them into a new folder when you say yes.

![The app: a file tree with each document's type, and the chat on the right](docs/images/app.jpg)

![Asking for photo ID and proof of address: the chat checks the files and proposes a pack to copy](docs/images/bank-account.gif)

**Status:** early and unfinished. Things will change.

## Who it is for

People who keep passports, payslips, bank statements and bills in folders on their Mac,
and need a set of them for a UK visa or a flat rental. Today there are two packs, UK visa
and rental, and you can ask for a custom one ("a pack with my passport and eVisa").

## What it does with your files

- It **copies**. It never moves, renames or deletes your files on its own, and never
  overwrites one: a name that is taken gets a suffix.
- Nothing is copied until you press **Apply**. The chat can only suggest a plan.
- **Undo** removes only the copies it made, and only if they are unchanged.
- You can move and rename your own files in the app's file list, inside the folders you
  added. ⌘Z undoes that too.
- It reads only the folders you added.

## Privacy

- To read and label your documents, the app sends their text and pictures to the AI
  provider ([Nebius](https://nebius.com)). It asks you first and sends nothing until you agree.
- Nebius does not keep that data only if zero data retention is turned on for your
  Nebius account.
- Your name from Settings stays on your Mac. The model sees short ids, not file names
  or paths.
- The file list, labels, plans and the copy log stay in a local database on your Mac.
- Your API key is stored in macOS Keychain only.
- Logs and timings never hold document text, names or file paths.

More detail: [How the app works](docs/how-it-works.md#where-your-data-goes).

## What you need

- A Mac. It has been built and run on Apple silicon only so far.
- [Rust](https://rustup.rs) (the repo picks the version for you).
- For real use, a [Nebius](https://nebius.com) API key. Without one, you can still try the
  app and the command line on fake documents (see below).

## Build and run

```sh
git clone https://github.com/goingtogogo/ai-doc-packer.git
cd ai-doc-packer
cargo run -p aidm-app --release
```

Paste your Nebius key in Settings (⌘,) → API key and press Save; it goes to macOS Keychain.
Or, from a terminal, copy the key, then run:

```sh
security add-generic-password -U -s aidm-nebius -a "$USER" -w "$(pbpaste)"
pbcopy < /dev/null    # clear the clipboard
```

**Try it with no key.** [crates/app/demo](crates/app/demo/README.md) runs the app on a
scripted fake model and three fake documents: no key, no network, no cost.

### The `aidm` command line

The same features also run from the terminal. This example uses the fake documents in
`fixtures/` and recorded model replies, so it needs no key:

```sh
cargo build -p aidm-cli
export PATH="$PWD/target/debug:$PATH"

aidm index fixtures/corpus/v1/priya --db demo.sqlite          # find the files
aidm classify --replay evals/cassettes/v1 --db demo.sqlite    # label each one
aidm pack uk-visa --no-planner --owner "Priya Sampleton" \
  --as-of 2026-12-10 --db demo.sqlite                         # pick and check
aidm apply 1 --to my-visa-pack --db demo.sqlite               # copy into a folder
aidm undo 1 --db demo.sqlite                                  # remove the copies
```

With your key stored, `aidm ask "When does my passport expire?" --owner "Your Name"
--provider live --db demo.sqlite` asks the chat a question. This one calls the real model
and costs a little money. Every command takes `--json`. See
[docs/cli.md](docs/cli.md).

## How it is tested

Tests never call a paid model. They use:

- **a mock**: a fake model with scripted replies;
- **recordings**: real model replies saved once and replayed for free;
- **a golden set**: hand-checked cases on fake documents, run against the live model by
  the maintainer only ([evals/README.md](evals/README.md)).

All test documents are fake, made by the generator in [fixtures/](fixtures/README.md).

```sh
cargo test                          # core and the command line
cargo test -p aidm-app              # the app
```

The TypeScript parts need Node 22 or newer:

```sh
(cd fixtures && npm ci && npm test)   # the fake-document generator
(cd evals && npm ci && npm test)      # the golden-set runner
```

How it all fits together: [docs/how-it-works.md](docs/how-it-works.md). The full design:
[docs/spec.md](docs/spec.md).

## Licence

MIT, see [LICENSE](LICENSE). Some bundled parts have their own licence (below).

## Credits

- [GPUI](https://github.com/zed-industries/zed/tree/main/crates/gpui), the UI framework from Zed.
- [gpui-component](https://github.com/longbridge/gpui-component) and
  [gpui-kit](https://github.com/longbridge/gpui-kit) by Longbridge, and their themes (Apache 2.0, [details](crates/app/themes/README.md)).
- [Lucide](https://lucide.dev) icons (ISC, [details](crates/app/assets/README.md)).
- [Inter](https://github.com/rsms/inter) font (SIL OFL 1.1, [details](crates/app/fonts/README.md)).
- [rig](https://github.com/0xPlaygrounds/rig), which runs the chat agent's loop.
