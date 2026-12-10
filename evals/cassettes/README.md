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
The first real recording (`aidm ... --record`) is run by the owner.
