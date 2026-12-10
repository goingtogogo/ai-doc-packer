# Evals

TypeScript harness (ADR 0002) that runs the product through `aidm ... --json` and scores
it against the synthetic dataset (spec §10). It never calls a live model: the model run
replays `evals/cassettes/v1`, and the heuristic baseline uses the mock provider.

```sh
cargo build -p aidm-cli     # the harness runs target/debug/aidm (or set AIDM_BIN)
cd evals && npm ci
npm run typecheck && npm test
npm run eval                # writes results/<timestamp>.json
npm run eval:upload         # owner only: uploads the newest result to Braintrust
```

## Suites

Each suite runs twice: the model (replay) and the heuristic classifier (no LLM), so every
number has a floor. Every dataset document is scored; a file with no answer counts as wrong.

- **classify:** doc-type accuracy and macro-F1.
- **extract:** exact match on `issue_date`, `expiry_date`, `period_start`, `period_end`
  (and the four pooled), the tax year (P60 and P45, from `period_end`) and `issuer` (spacing
  and case ignored). Only fields the truth has are scored, so `null = null` earns nothing.

The heuristic baseline has no flag of its own: the harness gives the mock provider an empty
script, every model call fails, and the fallback chain ends at the heuristic. Images and
scanned pages need the vision model, so the heuristic cannot read them.

## Results

`results/<timestamp>.json` records the dataset version and `as_of`, the prompt versions,
the model, the platform, the metrics of both runs and one row per document. Paths are
relative to the corpus. The committed results come from macOS: off macOS the HEIC file and
the scanned PDFs cannot be read, so CI (Ubuntu) scores fewer documents and writes its
result to a temp folder.

CI fails on a replay miss, on any answer not served from a cassette, and on any error
except those macOS-only files.

## Braintrust

`npm run eval:upload` is run by the owner only. It reads the key from macOS Keychain
(service `aidm-braintrust`), never from a file or env var. Copy the key, then store it from
the clipboard (the interactive `-w` prompt cuts keys at about 128 characters) and check
its length:

```sh
security add-generic-password -U -s aidm-braintrust -a "$USER" -w "$(pbpaste)"
security find-generic-password -s aidm-braintrust -w | tr -d '\n' | wc -c
```
