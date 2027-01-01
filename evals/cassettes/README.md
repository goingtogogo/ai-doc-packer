# Cassettes

Recorded model replies, so tests, CI and the app's demo mode run with no live provider (spec §10).
`RecordingProvider` writes them and `ReplayProvider` serves them (`crates/core/src/provider/cassette.rs`).
On replay, a request with no cassette fails with a `replay_miss` error.

Each file is one reply, named by a hash of its key (model, prompt version, input hash, and
an optional scope). It holds that key and the reply only: never the request, headers or API key.

## Scope (agent cassettes)

Agent (`agent-*`) keys also carry a `scope`: a hash of the owner's name and aliases, the
pack id and the `as_of` date. The scope is never sent to the model. It is needed because the
owner name is never sent either, so two owners of the same pack send the same first agent
request. Without the scope, the second owner's reply would be skipped as "already there",
and on replay they would get the first owner's turn and the run would go off track. The scope
is a hash, so no name ever appears in a cassette file.

Classify and vision keys have no scope. A key with no scope hashes exactly as it did before
scopes existed, so `v1/` keeps its file names and still replays.
The only agent cassettes are in [any-file](#any-file) and [two-bills](#two-bills): replaying any
other pack or question misses.

Recording never replaces an existing cassette: it skips it and counts it. To record a key
again, delete its file first.

The two `mock-model` files are examples recorded from the mock provider. To rewrite them,
delete them, then run `cargo test -p doc-packer-core write_example_cassettes -- --ignored`.
Real recordings are run by the owner only.

## v1

`v1/` is a real recording: 62 cassettes (50 `classify-v3`, 12 `transcribe-v1`) from
`deepseek-ai/DeepSeek-V4.1-Flash-1017`, the default model, recorded on 2026-12-31 with
`docpack classify --provider live --record` over `fixtures/corpus/v1`.
The old planner's `plan-v1` cassettes were removed when the chat agent replaced it (#115).
`crates/cli/tests/replay_v1.rs` replays the classify cassettes over that corpus. The test fails on any miss,
and on any doc type that differs from `evals/datasets/v1/documents.json`.

Replay can differ from the live run's output for one reason:

- **Exact duplicates share one cassette.** Files with the same bytes send the same request,
  so the first copy's reply is saved and the second copy gets it on replay.

Scanned PDF pages (rendered by CoreGraphics) and HEIC files (converted by `sips`) are keyed by
the converted image bytes. A different macOS version may give different bytes and so miss
on replay. Off macOS, those files fail before any model call: the test allows for that.

### Re-record (owner only, live)

A new default model, prompt version or request setting makes these cassettes miss. From the
repo root, in one fresh run so the transcribe and classify cassettes match:

```sh
cargo build -p doc-packer-cli
rm -f /tmp/r.sqlite
find evals/cassettes/v1 -name '*.json' -delete
target/debug/docpack index fixtures/corpus/v1 --db /tmp/r.sqlite
# The config file does not exist on purpose, so your own provider.toml is not used.
target/debug/docpack classify --db /tmp/r.sqlite --config /tmp/no-such-provider.toml --provider live --record evals/cassettes/v1
cargo test && cargo test -p doc-packer
```

Then update the model, the date and the cassette counts in the first paragraph under `## v1`.

## any-file

Three agent runs on `fixtures/any-file` for #167: the owner's request, an expired passport
asked for by name, and a request that fits two files, so the chat must ask. The labels come
from a mock script, so only the agent's turns are live. From the repo root (owner only, live;
each run reads the key from Keychain):

```sh
(
set -e
cargo build -p doc-packer-cli
DOCPACK="${CARGO_TARGET_DIR:-target}/debug/docpack"
rm -f /tmp/any-file.sqlite
"$DOCPACK" index fixtures/any-file --db /tmp/any-file.sqlite
"$DOCPACK" classify --db /tmp/any-file.sqlite --config /tmp/no-such-provider.toml \
  --provider mock --mock-script fixtures/any-file/classify-mock.json
rm -rf evals/cassettes/any-file
for QUESTION in "a pack that includes my filled form and right to rent" \
  "a pack with passport-old.pdf and my right to rent" \
  "a pack with my tenancy application form and right to rent"; do
  "$DOCPACK" ask "$QUESTION" --owner "Jordan Fixture" --as-of 2026-12-10 --packs-dir packs \
    --db /tmp/any-file.sqlite --config /tmp/no-such-provider.toml --json \
    --provider live --record evals/cassettes/any-file
done
cargo test -p doc-packer-cli --test replay_any_file
)
```

The block stops at the first command that fails. The config file does not exist on purpose, so
your own `provider.toml` is not used. Recording never replaces a cassette, so an earlier try is
deleted first. The last command checks the recording with no live call. If it fails, delete
`evals/cassettes/any-file`: those answers are not what we want to keep.

## two-bills

One chat of three messages on `fixtures/two-bills` for #180: a bill added "too" goes next to the
first one. Recorded and checked like `any-file`, with a mock script for the labels (owner only, live):

```sh
(
set -e
cargo build -p doc-packer-cli
DOCPACK="${CARGO_TARGET_DIR:-target}/debug/docpack"
rm -f /tmp/two-bills.sqlite
"$DOCPACK" index fixtures/two-bills --db /tmp/two-bills.sqlite
"$DOCPACK" classify --db /tmp/two-bills.sqlite --config /tmp/no-such-provider.toml \
  --provider mock --mock-script fixtures/two-bills/classify-mock.json
rm -rf evals/cassettes/two-bills
"$DOCPACK" ask "make my rental pack" --then "leave out the council tax bill" \
  --then "add my council tax bill too" --owner "Jordan Fixture" --as-of 2026-12-10 \
  --packs-dir packs --db /tmp/two-bills.sqlite --config /tmp/no-such-provider.toml --json \
  --provider live --record evals/cassettes/two-bills
cargo test -p doc-packer-cli --test replay_any_file
)
```
