# Provider spike (issue #2)

A manual probe of the Nebius Token Factory API. Findings are in
[`docs/spikes/provider.md`](../../docs/spikes/provider.md).

**This is not a test.** It calls a paid API with the owner's key. It must never run in CI
or from `cargo test`, and agents never run it live.

## Files

| file | what |
|---|---|
| `probe.sh` | the probe (bash + curl + jq) |
| `classification.schema.json` | the spec §7.3 classification schema, in the `response_format.json_schema` shape |
| `sample-p60.png` | a synthetic P60 stamped "SYNTHETIC - NOT A REAL DOCUMENT" |
| `make_png.py` | rebuilds `sample-p60.png` (Python standard library only) |
| `test_url_guard.sh` | offline check of the base-URL guard (uses `--dry-run` only; no key, no network) |

## One-time setup (owner)

Store the key in macOS Keychain from the clipboard. **Don't use the interactive `-w`
prompt.** It silently cuts input at about 128 characters, Nebius keys are longer, and the
truncated key fails with HTTP 401 (this happened in run 1).

```sh
# 1. Copy the key from the Nebius console, then:
security add-generic-password -U -s aidm-nebius -a "$USER" -w "$(pbpaste)"
# 2. Check the stored length matches the key you copied (prints a number, not the key):
security find-generic-password -s aidm-nebius -w | tr -d '\n' | wc -c
# 3. Clear the clipboard:
pbcopy < /dev/null
```

`-U` updates the item if it already exists. The shell history records only the literal
`$(pbpaste)`, never the key. The key is on `security`'s command line for the moment that
command runs, which is an accepted trade-off on a single-user Mac. The probe also warns
when the stored key is 128 characters or shorter.

To use a different Keychain item name, set `AIDM_KEYCHAIN_SERVICE`.

## Run

```sh
spikes/provider/probe.sh --dry-run   # free: prints every request body, no Keychain, no network
spikes/provider/probe.sh             # live: about 13 calls, a few cents
spikes/provider/probe.sh MODEL_A MODEL_B   # live, on the models you name
spikes/provider/probe.sh --only json_schema,image MODEL   # live, only these checks
spikes/provider/probe.sh --no-think MODEL  # ask for thinking off (Qwen-style switch)
```

`--only` takes a comma-separated list of checks: `tools`, `roundtrip`, `json_schema`,
`image`, `image+schema` and `stream`. `roundtrip` also runs `tools`, which it depends on.
The free catalogue call always runs.

`--no-think` adds `chat_template_kwargs: {"enable_thinking": false}` to the `json_schema`,
`image` and `image+schema` calls. Nebius does not document this switch; the run shows
whether it is honoured. If a model is still thinking, its lines show `reasoning=yes`.

With no model arguments, the live run tests these:

1. `Qwen/Qwen3.8-27B`, the candidate from a third-party catalogue snapshot (not verified).
2. The cheapest other model in the live catalogue that takes images, outputs text and has
   a non-zero price. Unpriced and non-chat models are skipped.

Any model missing from the catalogue is skipped, so no calls are spent on it.

To test against another OpenAI-compatible endpoint, set `AIDM_PROBE_BASE_URL`. The default
is `https://api.tokenfactory.nebius.com/v1`. The probe accepts only `https://` URLs, except
plain `http://` to `127.0.0.1` or `localhost` for a local mock server. A URL containing
`@` is always refused, because `http://localhost:80@evil.example/` really points at
`evil.example`. It deliberately
ignores a generic `BASE_URL`, so a value exported by another project never receives the key.

## What it checks

Step 0 is `GET /models?verbose=true`, which is free. It lists the models that take images and output text,
with their prices per 1M tokens.

Then it runs these checks for each model:

| check | passes when |
|---|---|
| tools | the reply has a `tool_calls` entry whose `arguments` parse as a JSON object (spec §7.4's four tools) |
| tool-roundtrip | a `role: tool` answer for **every** tool call is accepted and the model carries on |
| json_schema | the content parses and matches §7.3: every key present, no extra keys, `doc_type` from the enum, `confidence` in 0..1 |
| image | given a base64 `data:` URI of `sample-p60.png`, the model's description mentions "P60" |
| image+json_schema | the image is classified straight into the §7.3 schema (what the vision role really does) |
| stream | with `stream_options.include_usage`, the last chunk carries `usage`; also prints time to first byte |

Every check also prints `usage`, `finish_reason`, and `reasoning=yes` when the model
returned hidden reasoning. An `INFO image-tokens` line estimates the prompt tokens one
image costs. An `INFO run-cost` line totals the run, including the catalogue's
per-image price when it is non-zero.

A failed call prints only its HTTP status and a short error message, cut to 120
characters, with anything that looks like a key redacted. On 401 or 403 the probe prints
`auth failed (check the Keychain item)` instead of the server's message.

The output contains no key and no personal data. Paste the whole run into the PR or into
`docs/spikes/provider.md`.

## Key safety

- The key is read with `security find-generic-password -w` into a shell variable that is not exported.
- curl gets the key through `--config <(printf ...)`. `printf` is a shell builtin, so the key never appears in `ps` output.
- curl is started with `-q` as its first argument, so `~/.curlrc` is never read (a `.curlrc` could turn on tracing or a proxy).
- The probe refuses to run under `bash -x` or `set -x` (xtrace would print the key). It never uses `curl -v` and never writes the key to disk.
