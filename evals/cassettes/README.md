# Cassettes

Recorded model replies, so evals and CI run with no live provider (spec §10).
`RecordingProvider` writes them and `ReplayProvider` serves them (`crates/core/src/provider/cassette.rs`).
On replay, a request with no cassette fails with a `replay_miss` error.

Each file is one reply, named by a hash of its key (model, prompt version, input hash).
It holds that key and the reply only: never the request, headers or API key.

Recording never replaces an existing cassette: it skips it and counts it. To record a key
again, delete its file first.

The two `mock-model` files are examples recorded from the mock provider. To rewrite them,
delete them, then run `cargo test -p aidm-core write_example_cassettes -- --ignored`.
Real recordings are run by the owner only.

## v1

`v1/` is the first real recording: 62 cassettes (50 `classify-v1`, 12 `transcribe-v1`) from
one model, recorded with `aidm classify --provider live --record` over `fixtures/corpus/v1`.
`crates/cli/tests/replay_v1.rs` replays it over that corpus. The test fails on any miss,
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
