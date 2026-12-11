# Evals

TypeScript harness (ADR 0002) that runs the product through `aidm ... --json` and scores
it against the synthetic dataset (spec §10). It never calls a live model: the model run
replays `evals/cassettes/v1`, the agent suites replay a cassette set (below), and the
heuristic baseline uses the mock provider.

```sh
cargo build -p aidm-cli     # the harness runs target/debug/aidm (or set AIDM_BIN)
cd evals && npm ci
npm run typecheck && npm test
npm run eval                # writes results/<timestamp>.json
npm run eval:record -- --mock   # rewrites the mock agent recordings (free)
npm run eval:record -- --live   # owner only, costs money: records the agent suites
npm run eval:upload         # owner only: uploads the newest result to Braintrust
```

## Suites

Each suite runs twice: the model (replay) and the heuristic classifier (no LLM), so every
number has a floor. Every dataset document is scored; a file with no answer counts as wrong.

- **classify:** doc-type accuracy and macro-F1.
- **extract:** exact match on `issue_date`, `expiry_date`, `period_start`, `period_end`
  (and the four pooled), the tax year (P60 and P45, from `period_end`) and `issuer` (spacing
  and case ignored). Only fields the truth has are scored, so `null = null` earns nothing.

- **dupes:** the pairs `aidm dupes` finds on the model run's index, against
  `datasets/v1/duplicates.json`: precision and recall over all pairs and over near pairs,
  and hashing alone (the exact pairs only) as the baseline. Missed and extra pairs are listed.
- **pack:** `aidm pack` on the golden packs of `datasets/v1/packs.json` (named and custom
  packs, each with an owner and a pinned `as_of`). Precision and recall of the
  (requirement, file) choices; exact-pack rate (every requirement has exactly the golden
  files and status); rule-violation catch rate (a file that breaks a rule is left out, or
  verify flags its requirement; a requirement expected not ok is not called ok).
- **Q&A:** `aidm ask` on the questions of `datasets/v1/questions.json`. An answer passes
  when it states the expected date or text and cites one of the expected documents.

The heuristic baseline has no flag of its own: the harness gives the mock provider an empty
script, every model call fails, and the fallback chain ends at the heuristic. Images and
scanned pages need the vision model, so the heuristic cannot read them.

## Agent suites: k runs and cassette sets

The agent's path can vary between runs (ADR 0007), so each pack and Q&A case runs `k`
times (`eval.config.json`, default 3) and the suites report each case's pass rate (its
share of exact packs or passing answers) and their mean. Each run replays its own folder,
`<set>/<pack|qa>/<case>/run-<i>`, so k recorded runs can differ. A replay miss fails the eval.

`eval.config.json` names the set to replay. A set's `provider.toml` names its model.

- `cassettes/agent-mock`: scripted runs, recorded with `npm run eval:record -- --mock`.
  Its `provider.toml` names the model `mock-model`, so a mock key never matches a real
  model's. They check the harness, not a model: each run gives the golden answer, except a
  few planted mistakes (`src/mock-agent.ts`). `--mock` never records into another set.
- `cassettes/agent-v1`: the owner's recording, made with `npm run eval:record -- --live`.
  It refuses a run folder that already exists. Then set `agent_cassettes` to it.

The agent suites run on the corpus without the three macOS-only files, on every platform.
Doc ids (`d1`, ...) count the classified files, so this keeps every agent request, and so
every cassette key, the same on macOS and in the Ubuntu CI job. Those files are only
copies, so no golden pack or answer needs them. The classify cassettes in
`cassettes/v1` answer the classify step of every set.

## Results

`results/<timestamp>.json` records the dataset version and `as_of`, the prompt versions,
the model, the platform, the metrics of both runs and one row per document. Paths are
relative to the corpus. The committed results come from macOS: off macOS the HEIC file and
the scanned PDFs cannot be read, so CI (Ubuntu) scores fewer documents and writes its
result to a temp folder.

The first MiniMax-M3 run, `results/2026-12-10T20-51-25Z.json`, scored 0.400 on issuer
exact match (20 of 50).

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
