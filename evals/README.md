# Evals

An agent is a model plus a harness. To know if a change made it better, we run a small
**golden set** of cases live and count how often each one passes. The model may answer a
little differently each time, so every agent case runs `k` times (default 3) and we look
at the pass rate, not at one run.

## Run it (owner only: live calls cost money)

```sh
cargo build -p doc-packer-cli    # the runner uses target/debug/docpack (or set AIDM_BIN)
cd evals && npm ci
npm run eval:golden -- --live    # options: --k 3  --max-usd 2  --config <provider.toml>
```

It indexes the synthetic corpus in a temp folder, classifies it once with the live model,
then runs every case. It prints one row per case (passed runs, pass rate, cost), the
overall pass rate, the total cost and the model and prompt versions, and writes
`results/golden/<time>.json`. The file also holds the wall time of each run (`run_ms`) and a
count of model calls by step, model, fallback level and outcome (`calls`), so an answer from
the fallback model is not credited to the one under test. It stops starting new runs once the spend reaches
`--max-usd`; the rest show as "not run". `npm test` never calls a model.

Commit the result files you cite: `results/golden/` is tracked, not ignored, because
docs may only quote numbers that are in `evals/results/`.

## Braintrust

After writing the local file, the run is also sent to Braintrust (project `ai-doc-manager`)
with `Eval()`, as one experiment named after the results file, so runs and their
comparisons show in its dashboard. It sends the runs already made: no model call is
repeated. Each finished run is one row, scored by the same function from `src/golden.ts`.

**Keys:** both keys live in macOS Keychain only, never in a file, an env var or a log:
`aidm-nebius` for the model (`docs/cli.md`) and `aidm-braintrust` for the upload. The
runner reads the model key once, at the start: when macOS asks, click **Allow**, never
**Always Allow**: that would let any program read the key without asking. It passes the key
to each `docpack` call through standard input. Add the Braintrust key once, by hand, so macOS
asks before any program reads it:

1. Open **Keychain Access** and select the **login** keychain. Delete any old `aidm-braintrust` item.
2. **File > New Password Item**: name `aidm-braintrust` (the runner looks it up by this name),
   account `aidm`, password: the key. Click **Add**.
3. Double-click the new item and open **Access Control**. Choose **Confirm before allowing
   access**, not "Allow all applications to access this item".
4. Tick **Ask for Keychain password**.
5. Check that the list "Always allow access by these applications" is empty: select anything in
   it and click **-**. Then click **Save Changes**.

When macOS asks during a run, enter your login password and click **Allow**, never **Always Allow**.

With no Braintrust key the run still works and ends with one line: `not uploaded to Braintrust: ...`.
A failed upload prints the same kind of line; the local file is already written.

**What gets sent:** synthetic fixture data only. Per run: the case id, kind, run number,
question or file (relative to the corpus), owner, `as_of`, expected value, what `docpack`
returned (the classified fields, the answer and cited files, or the pack's files per slot)
and the score with its failure reason. Per experiment: `k`, the spend cap and spend, models,
prompt versions and the results file name; from git only the commit and branch. File paths
are relative to the corpus; no key and no real documents are sent. `npm test` never uploads: it sends made-up runs to a fake server on this machine.

## See what got better or worse

```sh
npm run eval:compare -- results/golden/<before>.json results/golden/<after>.json
```

It lists each case whose pass rate went up or down, new and removed cases, and a changed
model or prompt version.

## The cases

`golden/cases.json`. Every case has an `id`, the `owner` and a pinned `as_of`. Expected
values are worked out by hand from `datasets/v1/documents.json`, never copied from `docpack`
output. Four kinds, each scored by one plain function in `src/golden.ts`:

| kind | what passes |
|---|---|
| `classify` | the file's `doc_type`, and any other field listed, match exactly (`exactValue`) |
| `ask` | the answer states `expected.value` and cites one of `expected.documents` (`scoreAsk`) |
| `refuse` | an off-topic question gets one short line, no tool call, nothing cited (`shortRefusal`) |
| `pack` | every slot gets exactly the listed files, and the model made the plan (`packFilesMatch`) |

A `pack` case may list `files`: then only those files of the corpus are indexed for it.

**Add a case:** copy a case of the same kind in `golden/cases.json`, give it a new `id`,
and fill in the expected answer from `datasets/v1/documents.json`. Run `npm test`: it
checks ids are unique, `owner` and `as_of` are set, and every file is in the corpus.

**Try a prompt change:** prompts are built into `docpack`. Add a new version file (e.g.
`prompts/agent/v3.md`), point the prompt and its version id in `crates/core` at it, run
`cargo build -p doc-packer-cli`, run the golden set, and compare with the last result.

**Try a model change:** copy your `provider.toml`, change `model` under `[plan]` (the agent),
`[classify]` or `[vision]`, and run `npm run eval:golden -- --live --config <that file>`.
Moving `[vision]` to another DeepSeek? Repeat `reasoning_effort = "none"` under `[vision.extra]`,
or thinking comes back on. Then compare. A model missing from `crates/core/pricing.toml` stops the run, as its cost is unknown.
