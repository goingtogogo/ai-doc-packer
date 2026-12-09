# ai-doc-manager — MVP spec

> Working name. Status: **draft v0.1** (2026-12-09). Source of truth for agents and humans.
> Anything marked **[DEFAULT]** was decided without explicit input and can be changed; see §15.

## 1. One-liner

A fast native desktop agent that finds, checks and assembles personal admin document packs.
You say *"build my UK visa pack"*; it scans the folders you choose, works out what each file is,
checks the rules ("proof of address dated within 3 months", "passport not expired"), proposes
a pack folder, and copies the files after you approve — with undo.

## 2. Why

- **Problem:** life admin (visas, renting, mortgages, tax) means repeatedly hunting the same
  documents across Downloads, iCloud and random folders, then checking dates by hand. Mistakes
  (expired passport, 4-month-old bill, P45 instead of P60) cause rejections and delays.
- **Why an agent:** the hard part is judgement over messy files (scans, odd filenames, near
  duplicates) plus rules. That is classification + extraction + rule checking — measurable.
- **Portfolio goal:** prove Rust, a multi-step AI pipeline with structured output and tool use,
  versioned evals with quotable numbers, observability with fallbacks, PostgreSQL, tests and CI.

## 3. Goals and non-goals

### Goals (MVP)
- G1. Index chosen folders and classify each document into a fixed type set with extracted fields.
- G2. Assemble a pack from a pack definition, with rule checks and a reasoned plan.
- G3. Never modify user files without explicit approval; copy by default; every apply is undoable.
- G4. Versioned eval set + scoring; at least one documented before/after improvement.
- G5. Per-request trace: provider, model, tokens, cost, latency, status, fallback level.
- G6. Public repo with README story, demo video, downloadable macOS build, live dashboard link.

### Non-goals (MVP)
- Dual-pane file manager, general file operations (rename/delete/move outside a pack apply).
- Folder reorganisation (stretch, §13).
- Windows/Linux builds (code should not block them, but only macOS is shipped).
- Cloud sync, accounts, multi-user, mobile.
- Local model inference (provider trait allows it later).
- Filling in application forms or uploading documents anywhere.

## 4. Users and core flows

Primary user: me — a UK resident handling visa, tax and rental admin. **[DEFAULT]** one person's
documents; a second person in the same folder exists in evals as a distractor.

### Flow A — Build a pack (core)
1. User opens the app, adds one or more **source folders**.
2. App indexes (progress visible, cancellable). File list fills with detected type + key date.
3. User types in the agent panel: *"Build my UK visa pack into ~/Documents/Visa 2027"* or picks
   a pack from a list.
4. Agent runs the pipeline (§7), streams its steps, and shows a **Plan card**:
   each requirement → chosen file (+ why) or **missing** / **problem** (e.g. "bill is 5 months old").
5. User can swap a file, drop an item, or ask follow-ups ("use the newer bank statement").
6. User clicks **Apply** → files are copied into the target folder with normalised names
   (`01-passport.pdf`, `02-p60-2025-26.pdf`, …) plus a `README.txt` checklist.
7. **Undo** removes exactly what was created.

### Flow B — Ask about documents (stretch, §13)
"When does my passport expire?", "Do I have a P60 for 2024-25?" — answered from the index with
the file referenced (clickable). Not in MVP; the index and tools from Flow A make it cheap later.

### Flow C — Find duplicates (eval-driven feature, light UI)
"Show duplicates" → groups of exact and near-duplicate files. Read-only in MVP.

## 5. MVP packs **[DEFAULT]**

Packs are data (YAML in `packs/`), not code. Why:
- Adding or tweaking a pack (e.g. mortgage, school admission) needs no Rust change or rebuild.
- Eval cases reference a pack id, so the same definition drives the app, CLI and evals.
- The rule engine stays generic and unit-testable; packs are just inputs.
- Opens a cheap stretch: the agent drafts a custom pack from a prompt ("I'm applying for a
  mortgage") as structured output, validated against the same schema.

MVP ships two:

**UK visa / immigration (generic)**
- Passport — valid (not expired), most recent.
- Right-to-live/work evidence — e-visa / share code document or BRP.
- P60 — latest complete tax year.
- Payslips — last 3 months, consecutive.
- Bank statements — last 3 months.
- Proof of address — utility or council tax bill, dated ≤ 3 months, name matches.

**Rental application**
- Photo ID (passport or driving licence, valid).
- Right to rent — the gov.uk "Prove your right to rent" share code / check result
  (`right_to_rent`); a passport or BRP alone does not count.
- Payslips — last 3 months. Employment letter (optional).
- Bank statements — last 3 months.
- Proof of address — ≤ 3 months.

Pack definition shape:

```yaml
id: uk-visa
name: UK visa application
requirements:
  - id: passport
    label: Passport
    doc_types: [passport]
    count: 1
    optional: false  # true = slot may stay empty
    rules: [not_expired, most_recent]
  - id: proof_of_address
    label: Proof of address
    doc_types: [utility_bill, council_tax_bill]
    count: 1
    rules: [{ max_age_days: 90 }, name_matches_owner]
```

Rule vocabulary (owner-approved; every rule is checked against the explicit `as_of` date, §7.5):

| Rule | Form | Meaning |
|---|---|---|
| `not_expired` | bare | expiry date is after `as_of` |
| `most_recent` | bare | of several candidates, take the newest |
| `max_age_days` | `{ max_age_days: N }` | issued at most N days before `as_of` |
| `name_matches_owner` | bare | person name matches the owner profile (name + aliases) |
| `count` | requirement field `count: N` | the slot needs at least N distinct files (N ≥ 1) of an accepted type; more is fine; the same file twice counts once; not written in `rules` |
| `latest_tax_year` | bare | covers the latest complete UK tax year as of `as_of` |
| `consecutive_months` | bare | the documents' periods follow month by month, no gaps |
| `covers_last_months` | `{ covers_last_months: N }` | only full periods (start and end both known) are checked: none may end after `as_of`; the newest ends no more than 31 days before `as_of`; together the periods cover every day of the N months back from that newest end, with no gaps (overlaps count once) |

## 6. UX

Principles: minimal chrome, keyboard-first, instant. No branding work in MVP beyond a clean theme.

- **Single window, two regions:** file list (left, ~60%) + agent panel (right).
- **File list:** virtualised; columns name, detected type, key date (issue/expiry/period),
  confidence dot, folder. Type-to-filter. `Space` = quick preview (first page / text).
- **Agent panel:** streaming markdown; step indicators (indexing → classifying → planning →
  verifying); Plan card with per-item status and Apply / Undo.
- **Status bar:** model in use, fallback indicator, session cost, last request latency.
- **Keyboard:** `⌘K` focus agent input, `⌘O` add folder, `⌘↩` apply plan, `⌘Z` undo last apply,
  `↑/↓` list nav, `/` filter.
- **Settings:** owner profile (name + aliases), provider base URL, API key (stored in macOS
  Keychain), model per role, telemetry upload on/off (off by default).

Performance budgets: cold start < 500 ms to first frame; file list scroll 120 fps on 10k rows;
index of 1,000 text PDFs (excluding model calls) < 10 s.

## 7. AI pipeline

```
index → extract → classify → (plan ⇄ tools) → verify → present → apply/undo
```

1. **Index** — walk source folders (respect hidden/system exclusions), record path, size, mtime,
   BLAKE3 hash. Exact duplicates = same hash. Incremental: skip unchanged files.
2. **Extract** — PDF with a text layer → text (Rust). Image or scanned PDF → vision model
   transcription (**sends the image to the provider — shown in UI**). Cache by hash.
   Supported MVP types: `.pdf .png .jpg .jpeg .heic`. HEIC is converted to JPEG with macOS's
   built-in `sips` (`sips -s format jpeg in.heic --out out.jpg`) into the cache dir — no native
   Rust deps. Behind a `ImageConverter` trait so other platforms can plug in later.
   Scanned PDFs (no text layer) are rendered to images for the vision model; on macOS try
   `sips`/PDFKit-based rendering first, pdfium bindings only if needed.
3. **Classify** — one LLM call per document, **structured output** validated by `serde` +
   JSON schema:
   ```json
   {
     "doc_type": "p60",
     "confidence": 0.93,
     "person_name": "Alex Example",
     "issue_date": "2025-05-20",
     "expiry_date": null,
     "period_start": "2024-04-06",
     "period_end": "2025-04-05",
     "issuer": "HMRC",
     "evidence": "Title 'P60 End of Year Certificate', tax year 2024 to 2025"
   }
   ```
   `doc_type` enum: `passport, driving_licence, evisa, brp, right_to_rent, p60, p45, payslip,
   bank_statement, utility_bill, council_tax_bill, tenancy_agreement, employment_letter, other`.
   Invalid JSON → one repair retry → fallback chain.
4. **Plan (tool use)** — an agent loop (max 8 steps) with tools:
   - `search_index(doc_types?, text?, date_range?, person?)` → candidates
   - `get_document(id)` → fields + text excerpt
   - `check_rules(doc_id, requirement_id)` → deterministic rule results
   - `propose_plan(items[])` → ends the loop
5. **Verify** — deterministic checks re-run on the proposed plan (dates vs **as-of date**, counts,
   consecutive months, person name match, no duplicate files). Failures become Plan card warnings;
   the model cannot override them.
   - **As-of date:** every rule is evaluated against an explicit `as_of` date (app: today;
     CLI: `--as-of YYYY-MM-DD`, default today). Eval cases pin it so results never drift.
   - **Owner:** `name_matches_owner` compares against an **owner profile** (name + aliases)
     set in Settings; CLI takes `--owner "Name"`; eval cases specify it.
6. **Present** — Plan card + short rationale per item.
7. **Apply / undo** — copy into target, write `README.txt` checklist, append to operations log.
   Never overwrite; on name clash add suffix. Undo deletes only files the apply created (copies and
   the generated `README.txt`) and only if their hash still matches the log.

### Fallback chain
Per call: primary model (timeout 20 s) → 1 retry with backoff → secondary smaller model →
**heuristic classifier** (filename + keyword rules, Rust, no network). Each hop is recorded
in the trace as `fallback_level` 0–3. The UI shows when results came from a fallback.

### Providers
- `LlmProvider` trait, OpenAI-compatible HTTP implementation (Nebius by default; any base URL +
  key works). Roles configured separately: `classify`, `plan`, `vision`.
- Prompts are files in `prompts/` with a version id recorded in every trace and eval run.

## 8. Architecture

Cargo workspace + a TS eval package + a small server.

```
crates/
  core/     # library: index, extract, classify, packs, rules, planner, apply/undo,
            # providers, telemetry. No UI deps. All logic lives here.
  cli/      # binary `aidm`: index | classify | pack | dupes  (all support --json)
  app/      # GPUI + gpui-component desktop app; thin layer over core
  server/   # Axum + PostgreSQL: trace ingest + dashboard pages
evals/      # TypeScript + Braintrust; calls `aidm ... --json`
fixtures/   # synthetic document generator (TS) + generated corpus
packs/      # pack definitions (YAML)
prompts/    # versioned prompt files
docs/       # spec, decisions (ADRs), shaping notes
```

- **Local storage:** SQLite (via `rusqlite` or `sqlx`) in the app data dir: `files`,
  `extractions`, `classifications`, `plans`, `plan_items`, `operations`, `traces`.
- **Server storage (PostgreSQL):** `traces` (metadata only — never document text, names or
  paths), `eval_runs` (summary rows mirrored from Braintrust results).
- **Dashboard (live link):** Axum server-rendered pages: eval accuracy over time per metric,
  cost/latency percentiles, error and fallback rates. Seeded from eval runs so it has data
  without real users.
- **Decision records:** `docs/decisions/NNNN-title.md` for: GPUI over Tauri, TS eval harness
  over Rust, hosted models over local, copy-not-move, SQLite local + Postgres server.

## 9. Observability

Every model call produces a trace record:

| field | notes |
|---|---|
| `request_id`, `parent_id` | pipeline run and step nesting |
| `step` | extract / classify / plan / verify |
| `provider`, `model`, `prompt_version` | |
| `input_tokens`, `output_tokens`, `cost_usd` | cost from `pricing.toml` |
| `latency_ms`, `ttft_ms` | |
| `status`, `error_kind` | ok / timeout / invalid_json / http_4xx / http_5xx |
| `fallback_level` | 0–3 |
| `app_version`, `os` | |

Local: stored in SQLite, viewable in a debug panel. Upload to server: opt-in, batched.
Rust `tracing` spans wrap each step so logs and traces line up.

## 10. Evals

Harness: TypeScript + Braintrust in `evals/`, invoking the CLI. Results also written to
`evals/results/<timestamp>.json` (committed) and mirrored to Postgres.

### Dataset (synthetic, versioned)
- `fixtures/generator/` renders fake documents from templates (HTML → PDF; some rasterised to
  PNG/JPG with noise, skew, phone-photo look). Fake people, fake employers, fake numbers.
- **v1 target:** ~60 files, 2 people, 12 doc types, including distractors: expired passport,
  P45 vs P60, 5-month-old bill, statement from another person, duplicates (re-download,
  scan-of-PDF), unrelated files (receipts, memes).
- Ground truth in `evals/datasets/v1/*.json`. Dataset version is recorded in every run.

### Suites and metrics
Quotable phrasings below are **templates** — never publish a number that isn't in `evals/results/`.

| suite | metric | quotable as |
|---|---|---|
| classify | doc-type accuracy, macro-F1 | "classification X% → Y% after Z" |
| extract | exact-match on dates / tax year | "date extraction X% → Y%" |
| pack | pack precision / recall / exact-pack rate; rule-violation catch rate | "correct packs X% → Y%" |
| dupes | near-duplicate pair precision / recall vs hash-only baseline | "+N pts recall over hashing" |
| cost | $ per document, $ per pack, p50/p95 latency | "$X per document" |

Each eval case records `as_of`, `owner`, dataset version and prompt versions.

Baselines: heuristic classifier (no LLM) is run every time, so every number has a floor.

### Improvement log
`evals/EXPERIMENTS.md`: one entry per change — hypothesis, change (prompt / model / step),
before → after per metric, cost delta, decision. At least **two** documented experiments in MVP
(candidates: adding the deterministic verify step; vision transcription before classify vs
direct image classify; small vs large model for classify).

### In CI
- PRs: eval suites run against **recorded model responses** → free, deterministic, catches
  pipeline regressions. Interface: `aidm ... --record <dir>` writes responses keyed by
  (model, prompt version, input hash); `--replay <dir>` serves them and fails on a cache miss.
  The cache lives in `evals/cassettes/` and is committed.
- Live run against the real provider: **manual only** (`workflow_dispatch`), never scheduled —
  I pay for every call. Results posted as a job summary.

## 11. Privacy and safety

- Only folders the user adds are read. No background scanning.
- Document content goes to the configured model provider; the app says so on first run and
  shows the provider in the status bar. Text is preferred over images where a text layer exists.
- Telemetry upload is off by default and never includes content, names, paths or filenames.
- API keys in Keychain, never in plain files or logs.
- File operations: copy only, no overwrite, operations log, hash-checked undo.
- Repo contains synthetic data only.

## 12. Quality: tests and CI

- Rust: unit tests in `core` (rules, pack resolution, undo, heuristic classifier, schema
  parsing), integration tests for CLI on fixtures with a mock provider.
- Server: integration tests against Postgres (testcontainers or CI service container).
- Evals: replay mode as above.
- GitHub Actions on every PR: `cargo fmt --check`, `cargo clippy -- -D warnings`,
  `cargo test`, server tests with Postgres service, eval replay, TS typecheck.
  `core`, `cli`, `server` run on Ubuntu; the GPUI `app` crate builds and lints on a **macOS
  runner** (avoids Linux windowing/graphics deps; free for public repos).
- Release workflow: tag → build macOS app bundle → GitHub Release artifact.

## 13. Stretch (only after MVP is done)

0. **Ask about documents** (Flow B).
1. **Reorganise suggestions** — group documents (by type / person / year) and propose a structure;
   eval with pairwise F1 against ground-truth groups.
2. Local provider (Ollama) behind the same trait, with an eval comparison.
3. Embeddings for semantic search / near-duplicate detection.
4. Signed + notarised macOS build.

## 14. Milestones (4 weeks of evenings/weekends)

Issues should be ≤ half a day. Week 1 runs sequentially; parallel agents from week 2.

**Week 1 — Skeleton and spike**
- Repo, workspace, CI (fmt, clippy, test), CLAUDE.md, ADRs.
- **Provider spike (blocking):** confirm the chosen Nebius models support tool calling,
  JSON-schema structured output and image input via the OpenAI-compatible API. If any is
  missing, adjust §7 before week 2.
- GPUI spike: window, virtualised file list, streaming markdown panel (go/no-go on GPUI).
- `core`: index + hash + SQLite; `cli index --json`.
- Pack YAML loader + rule engine with unit tests (no AI yet).

**Week 2 — Pipeline**
- Provider trait + OpenAI-compatible client + config; traces to SQLite.
- PDF text extraction; vision transcription for images.
- Classify with structured output + repair + fallback chain + heuristic classifier.
- `cli classify|pack --json`.
- Synthetic generator v1 + dataset v1.

**Week 3 — Agent, evals, app**
- Planner tool loop + verify step.
- TS/Braintrust harness: classify, extract, pack, dupes suites; replay cache; first baseline run.
- App: wire file list + agent panel + Plan card + apply/undo.

**Week 4 — Server, polish, story**
- Axum + Postgres server: trace ingest, eval_runs, dashboard; deploy.
- Two documented experiments with before/after numbers.
- Release build, demo video, README.

Cut order if behind: dupes suite → server dashboard polish → vision path (text PDFs only) →
second pack.

## 15. Open questions (defaults in use)

| # | question | default |
|---|---|---|
| 1 | Which packs? | UK visa + rental (§5) |
| 2 | One person or household? | One owner; second person only as distractor |
| 3 | File types? | pdf, png, jpg, heic |
| 4 | Where to look? | Only user-added folders |
| 5 | Rust experience level? | Assume beginner–intermediate; keep `core` simple, no async in rules |
| 6 | Monthly budget? | ≤ £20 for API + hosting |
| 7 | Weekly hours? | ~12 h |
| 8 | Name? | ai-doc-manager (working); CLI binary `aidm` |
| 9 | Nebius: tool calling, structured output, vision on chosen models; pricing; retention; EU region | week-1 spike |
| 12 | HEIC + scanned-PDF rendering | **decided:** HEIC via macOS `sips`; scanned PDFs still the riskiest item |

**Scope:** full MVP scope (two packs, Flow A + Flow C) is kept; Flow B is stretch. The timeline
is a guide, not a cap — if agents move faster, pull stretch items in. If behind, use the cut
order in §14.

**Storage, to be clear:** the desktop app uses **SQLite only**. PostgreSQL exists solely in the
hosted `server` (traces + eval-run summaries, powering the live dashboard), to cover the
"PostgreSQL" skill requirement. The app works fully offline from the server.
| 10 | Dashboard hosting (Fly/Railway + Neon?) | decide in week 4 |
| 11 | Rust LLM client crate vs hand-rolled `reqwest` | decide in week 2 spike |

## 16. Definition of done (MVP)

- Flow A works end-to-end on the synthetic corpus and on my real folders.
- Eval suites run in CI (replay) and live; README shows a results table + ≥ 2 experiments.
- Traces visible locally and on the hosted dashboard; fallback demonstrated (e.g. forced timeout).
- macOS build downloadable from Releases; 90-second demo video linked.
- README covers: problem, why it matters, how it works (diagram), key decisions and trade-offs,
  eval results, known limits, how to run.
