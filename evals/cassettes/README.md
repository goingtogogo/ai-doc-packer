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
Agent cassettes have not been recorded yet: replaying a pack or a question misses.

Recording never replaces an existing cassette: it skips it and counts it. To record a key
again, delete its file first.

The two `mock-model` files are examples recorded from the mock provider. To rewrite them,
delete them, then run `cargo test -p doc-packer-core write_example_cassettes -- --ignored`.
Real recordings are run by the owner only.

## v1

`v1/` is the first real recording: 62 cassettes (50 `classify-v2`, 12 `transcribe-v1`) from
one model, `MiniMaxAI/MiniMax-M3`, recorded with `docpack classify --provider live --record` over `fixtures/corpus/v1`.
The old planner's `plan-v1` cassettes were removed when the chat agent replaced it (#115).
`crates/cli/tests/replay_v1.rs` replays the classify cassettes over that corpus. The test fails on any miss,
and on any doc type that differs from `evals/datasets/v1/documents.json`.

Replay does not give back the live run's output word for word. There are two reasons:

- **Two recording runs went into one folder at the same time.** Where both runs sent the
  same request, the reply written first was kept and the other was skipped. The output that
  was saved comes from whichever run finished last, so for some files it holds the reply
  that was skipped. Every cassette is still a real reply. Where the two replies differ, it is
  in confidence, issuer or evidence, not in doc type.
- **Exact duplicates share one cassette.** Files with the same bytes send the same request,
  so the first copy's reply is saved and the second copy gets it on replay.

Scanned PDF pages (rendered by CoreGraphics) and HEIC files (converted by `sips`) are keyed by
the converted image bytes. A different macOS version may give different bytes and so miss
on replay. Off macOS, those files fail before any model call: the test allows for that.

### Re-record (owner only, live)

The default model changed (#120), so the app's demo mode and a plain `--replay` miss these
cassettes until this is run. The replay tests still pass: they read `v1/provider.toml`, the
settings of the old recording. Deleting that file puts the tests back on the defaults. From
the repo root, in one fresh run so the transcribe and classify cassettes match:

```sh
cargo build -p doc-packer-cli
rm -f /tmp/r.sqlite
find evals/cassettes/v1 -name '*.json' -delete
rm evals/cassettes/v1/provider.toml
target/debug/docpack index fixtures/corpus/v1 --db /tmp/r.sqlite
# The config file does not exist on purpose, so your own provider.toml is not used.
target/debug/docpack classify --db /tmp/r.sqlite --config /tmp/no-such-provider.toml --provider live --record evals/cassettes/v1
cargo test && cargo test -p doc-packer
```

Then update the model and the cassette counts in the first paragraph under `## v1`.
