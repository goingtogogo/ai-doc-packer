# ai-doc-packer — MVP spec

> Working name. Status: **draft v0.2** (2026-12-10: agent-first, ADR 0007). Source of truth for agents and humans.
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
  versioned evals with quotable numbers, observability with fallbacks, tests and CI.

## 3. Goals and non-goals

### Goals (MVP)
- G1. Index chosen folders and classify each document into a fixed type set with extracted fields.
- G2. Assemble a pack from a pack definition or a list of document types the user names,
  with rule checks and a reasoned plan.
- G2b. Answer questions about the user's documents in chat, with the file linked (Flow B).
- G3. Never modify user files without explicit approval; Apply only copies; every apply is undoable.
  The user may move, rename and paste their own files in the list (ADR 0009) and save a filled
  copy of a form (ADR 0010). Each is undoable, but a filled copy is only ever deleted by the user.
- G4. Versioned eval set + scoring; at least one documented before/after improvement.
- G5. Per-request trace: provider, model, tokens, cost, latency, status, fallback level.
- G6. Public repo with README story, demo video, downloadable macOS build.

### Non-goals (MVP)
- Dual-pane file manager, deleting files, moving folders. The user can move, rename and paste
  files in the list (ADR 0009); the agent and pack Apply never move, rename or delete.
- Folder reorganisation (stretch, §13).
- Windows/Linux builds (code should not block them, but only macOS is shipped).
- Cloud sync, accounts, multi-user, mobile.
- Filling in application forms or uploading documents anywhere.

## 4. Users and core flows

Primary user: me — a UK resident handling visa, tax and rental admin. **[DEFAULT]** one person's
documents; a second person in the same folder exists in evals as a distractor.

### Flow A — Build a pack (core)
1. User opens the app, adds one or more **source folders**.
2. App indexes (progress visible, cancellable). File list fills with detected type + key date.
3. User types in the chat: *"Build my UK visa pack into ~/Documents/Visa 2027"*, picks a pack
   from a list, or names the documents: *"a pack with my passport and e-visa"* (custom pack, §5).
4. The agent (§7) works through its tools, streams its steps, and shows a **Plan card**:
   each requirement → chosen file (+ why) or **missing** / **problem** (e.g. "bill is 5 months old").
5. User can swap a file, drop an item, or ask follow-ups ("use the newer bank statement").
6. User clicks **Apply** → files are copied into the target folder with normalised names
   (`01-passport.pdf`, `02-p60-2025-26.pdf`, …) plus a `README.txt` checklist.
   Or **Export as PDF** → the same files joined into one PDF, in pack order (§7, step 7).
7. **Undo** removes exactly what was created.

### Flow B — Ask about documents (MVP since ADR 0007)
"When does my passport expire?", "Do I have a P60 for 2024-25?" — the same chat agent answers
from the index with its tools, with the file linked (clickable). Dates in answers come from the
classified fields and the explicit `as_of` date, never from the model's own sense of today.

### Flow C — Find duplicates (eval-driven feature, light UI)
"Show duplicates" → groups of exact and near-duplicate files. Read-only in MVP.

## 5. MVP packs **[DEFAULT]**

Packs are data (YAML in `packs/`), not code. Why:
- Adding or tweaking a pack (e.g. mortgage, school admission) needs no Rust change or rebuild.
- Eval cases reference a pack id, so the same definition drives the app, CLI and evals.
- The rule engine stays generic and unit-testable; packs are just inputs.
- **Custom packs:** the user can name document types in chat ("a pack with my passport and
  e-visa"). The agent passes them to `propose_pack` as a list; each becomes a slot with
  `count: 1` and that type's **default rules** from `packs/types/doc-types.yaml` **[DEFAULT]**
  (e.g. passport: `not_expired, most_recent, name_matches_owner`). Named packs add their
  stricter rules on top.
- **Any file can be in a pack (#167).** A file the user asks for by name or description ("my
  filled form", a gym contract) goes in as exactly that file, in a slot of its own, and there
  can be several. The agent passes their ids as `files`; it never picks `other` or `receipt`
  by type, as any such file would fit. A type with nothing to check shows as **not checked**
  on the plan, with no green tick; a type with checks keeps them. If one fails (an expired
  passport), the exact file still goes in, with the warning and its reason; a file picked by
  type stays out. The exception is `propose_pack`'s old `items` argument, where the model fills the
  slots. It is no longer offered to the model but still works, and there an expired file goes in,
  marked as a problem. The card shows every failed check of an exact file. A newer document that is
  in the pack only as an exact file is still a warning on a slot picked by type. If it isn't
  clear which file the user means, the agent asks.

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
    rules: [not_expired, most_recent, name_matches_owner]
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
| `count` | requirement field `count: N` | the slot needs at least N distinct documents (N ≥ 1) of an accepted type; more is fine; the same file twice, or a scan, photo or re-saved copy of a file in the slot, counts once; not written in `rules` |
| `latest_tax_year` | bare | covers the latest complete UK tax year as of `as_of` |
| `consecutive_months` | bare | the documents' periods follow month by month, no gaps |
| `covers_last_months` | `{ covers_last_months: N }` | only full periods (start and end both known) are checked: none may end after `as_of`; the newest ends no more than 31 days before `as_of`; together the periods cover every day of the N months back from that newest end, with no gaps (overlaps count once) |

## 6. UX

Principles: minimal chrome, keyboard-first, instant. No branding work in MVP beyond a clean theme.

- **Single window:** the file list, with a preview column and the chat to its right when they
  are open. The list and the preview take the space of a closed chat.
- **Onboarding:** with no folder added, the window shows only this, step by step: the folder, the
  name on the documents (saved as the owner name; it can be left empty, and the chat asks
  later), then the AI. One drawing runs through the steps, and its papers move between them, unless macOS is set
  to reduce motion. "Step 1 of 3" is at the bottom, and from step 2 an arrow goes back; from step 2
  to 1 it takes the folder off the app's list (nothing on disk changes). Someone who quits half-way
  goes on at the first step not done (`onboarding` and `model` in `app.toml`), a saved name skips
  step 2, and an AI chosen before skips step 3. An `app.toml` with a folder and no `model` is from
  before step 3 and means Cloud. Only Full Screen and, in step 1, `⌘O` work meanwhile. Removing the
  last folder brings step 1 back.
- **Choosing the AI (step 3):** two cards, Qwen on this Mac (recommended) and DeepSeek in the
  cloud. Until one is chosen no model is called: nothing is labelled, and a chat message or a pack
  button leads to the cards. "Use Qwen" starts labelling at once, or says under the cards which
  files are missing. "Use DeepSeek" shows the key field, if no key is stored yet, and "Agree and
  send my documents". That click, with the key in Keychain, is the yes to sending (§11), so the
  question before sending does not come again. A key so short that it may be cut off is saved with
  a warning first, and the yes is then a second click. An info icon on the DeepSeek card says what
  Nebius does with the documents. "Not now" opens the documents without labels, and
  "Choose an AI" in the top bar leads back. After a choice here, or of Qwen in
  Settings, every file that is there gets a label. After Cloud in Settings that waits until the
  user saves a key or sends a chat message.
- **Labelling progress:** a bar at the top of the file list, with the count and Cancel. While the
  question before sending is open it says so. In a small window with no room for the list, the
  status bar shows the progress and Cancel instead.
- **File list:** virtualised; columns name, detected type, key date (issue/expiry/period),
  confidence dot, folder. Type-to-filter.
- **Preview column** ([`specs/preview.md`](specs/preview.md)): closed at start. `Space` opens or
  closes it, double-click opens it on that file, `Esc` or × closes it. It shows the selected
  PDF's pages or the image, with the file's name and type, the page count, zoom, rotation, page
  thumbnails, text to select and search, links, printing, and forms to fill in and save as a new
  copy. Its left edge can be dragged, and ⤢ lets the document fill the window (`Esc` goes
  back). The window widens while it and the chat (or Settings) are both open; in a small one it
  takes the list's place. Pictures are drawn in the background and kept in memory only.
- **Chat panel:** closed at start. A button at the right end of the top bar opens and closes it;
  `⌘K`, New chat and Add to Chat open it. Closing it keeps the conversation and a running answer.
  It opens by itself for what the user must see: the question before documents are sent to the
  provider (which can't be closed unanswered), the name question, a setup error, a failed run, and
  the result of Apply, Export or Undo. It never takes the keyboard from a text being typed; in
  Settings it waits until Settings closes (the question before sending, until the text is saved).
  `⌘↩` opens it too, so the plan is on screen behind the folder dialog. Settings takes its place
  while open. An answer that comes while the chat is not on screen does not open it: a dot on the
  button says so until the chat shows or New chat removes it.
  One conversation per app session (nothing kept after quit); streaming markdown; each tool call
  shown as a step; Plan card with per-item status and Apply / Export as PDF / Undo;
  answers link to files; Open next to one shows it in the preview column.
- **Status bar:** quiet by default. Live: the session cost once a model call is made (it
  includes our estimates for stopped calls), with a dot when a fallback answered; model in
  use, fallback and last request latency on hover.
  Mock or replay: a grey "Offline", with the mode on hover, as nothing is sent or spent.
  Progress (with Cancel) while indexing, and one short message worth reading
  (an empty folder, an error); names, reasons and what to do are on hover in full. A problem
  shows before a success and stays until it is over or the user tries again. Where a kept
  file is stays on hover until they quit, and shows again when there is nothing else to say.
  The question about many new files has its own row.
- **Keyboard:** `⌘K` open the chat and type, `⌘O` add folder, `⌘↩` apply plan, `⌘Z` undo the last
  apply, move, rename or paste (in a text box, typing first), `↑/↓` list nav, `/` filter,
  `Space` preview, `⌘Y` Quick Look. In the preview: `Page Up`/`Page Down`, `Home`/`End` scroll,
  `⌘+`/`⌘−`/`⌘0` zoom, `⌘L`/`⌘R` rotate the view, `⌘F` search the file, `⌘C` copy selected
  text, `⌘P` print.
- **Moving files (ADR 0009):** in the list, drag a file onto a folder to move it, `⌘C`/`⌘X`
  then `⌘V` to copy or move it, `Enter` to rename it (Enter saves, Esc cancels). Only inside
  added folders; a clash gets a suffix; the index follows the file. PDFs and photos dragged
  in from Finder can be dropped anywhere on the list; they are copied into the marked folder,
  then labelled like any new file.
- **Type tag:** click a file's type to pick the right one from the list of types. The pick
  is kept by content hash; classify never replaces it, and packs and rules use it. A file
  changed since the last index is refused until it is indexed again.
- **Right-click menu:** on a line or the selection: Add to Chat (paths inside their added
  folder go into the agent input), Open in Quick Look `⌘Y`, Reveal in Finder `⌥⌘R`, Copy/Cut/Paste,
  Copy Path `⌥⌘C`, Rename. ⌘C also puts the files on the macOS pasteboard.
- **Settings:** owner name, AI ("On this Mac" is Qwen, "Cloud" is DeepSeek at Nebius, ADR 0011), API key
  (stored in macOS Keychain; not shown for Qwen), and telemetry upload on/off (off by default).

Performance budgets: cold start < 500 ms to first frame; file list scroll 120 fps on 10k rows;
index of 1,000 text PDFs (excluding model calls) < 10 s.

## 7. AI pipeline and agent

> **Own your control flow** doesn't mean a fixed pipeline. It means we own the loop, the tools,
> the limits and the approvals, and the model chooses the path inside them. (ADR 0007)

```
background, plain code:  index → extract → classify          (steps 1–3)
chat agent (rig):        user message ⇄ tools → answer or Plan card   (step 4)
always after the agent:  verify (deterministic) → present → [user clicks Apply] → apply/undo
```

Indexing, extraction and classification stay plain code that runs when folders are added or
change: documents are labelled up front, so search and answers are fast.

1. **Index** — walk source folders (respect hidden/system exclusions), record path, size, mtime,
   BLAKE3 hash. Exact duplicates = same hash. Incremental: skip unchanged files.
   Also skip folders macOS marks hidden (`UF_HIDDEN`) and package folders (`.app`,
   `.photoslibrary` and similar), which look like folders but are single items to the user.
2. **Extract** — PDF with a text layer → text (Rust). Image or scanned PDF → vision model
   transcription (**sends the image to the provider — shown in UI**). Cache by hash.
   The vision role may transcribe the image, or classify it straight into the §7.3 schema.
   Supported MVP types: `.pdf .png .jpg .jpeg .heic`. HEIC is converted to JPEG with macOS's
   built-in `sips` (`sips -s format jpeg in.heic --out out.jpg`) into the cache dir — no native
   Rust deps. Behind a `ImageConverter` trait so other platforms can plug in later.
   Scanned PDF pages are rendered with macOS CoreGraphics at 150 dpi to PNG in the cache
   dir, behind a `PdfRenderer` trait, then transcribed like an image (spike #39,
   `docs/spikes/scanned-pdf.md`). Detection is **per page**: a page with no text from the
   text extractor is rendered, pages with text keep it, so a scan appended to a typed
   letter sends only the scanned page. A page that fails to render fails the file, never a
   silent skip. A **password-locked PDF** is skipped with a clear error ("locked, not
   read"), detected before rendering; we never ask for or store passwords and never send a
   blank image. `sips` is not used for PDFs (page 1 only, wrong output on `/Rotate`, a
   silent blank page on locked files). Other platforms: `CoreGraphicsRenderer`
   returns "not supported" for every page, so extracting a PDF with a scanned page fails
   with that error and nothing is cached. A caller that passes no renderer gets those pages
   as "no text layer"; they are cached and read again on the first run with a renderer.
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
     "issuer": "Example Ltd",
     "evidence": "Title 'P60 End of Year Certificate', tax year 2024 to 2025"
   }
   ```
   `doc_type` enum: `passport, driving_licence, evisa, brp, right_to_rent, p60, p45, payslip,
   bank_statement, utility_bill, council_tax_bill, tenancy_agreement, employment_letter,
   receipt, other`. `receipt` (a shop or purchase receipt) and `other` have no rules: they go
   in a pack only as an exact file the user asks for (§5).
   `issuer` is defined per document type in the classify prompt. P60 and P45: the employer,
   not HMRC (HMRC's name is printed on the form, so without a definition the model reads
   either one).
   Strict `json_schema` output was always valid in the provider spike when the model had
   enough output budget, so the repair is only a safety net: invalid JSON → one repair retry
   → fallback chain. A response cut off at `max_tokens` (`finish_reason=length`) is not
   repaired and skips the primary retry, since the same budget would cut it off again: it
   goes straight to the secondary model (`fallback_level` 2) and is traced as `error_kind`
   `length`, not `invalid_json`, so budget problems show up as budget problems.
4. **Chat agent (tool use)** — one agent, built with the `rig` crate (`rig-core`), drives
   both pack building and questions. We own the harness: the tools, the system prompt
   (a versioned file in `prompts/`), the step limit, the approvals and the traces; rig runs
   the loop. Tools are plain functions in `core` with JSON schemas:
   - `search_documents(doc_types?, text?, date_range?, person?)` → candidates with fields.
     `text` also matches whole words of file names, on this Mac, and marks a file whose
     whole name was typed: the answer never holds a name
   - `read_document(id)` → fields + text excerpt
   - `classify_document(id)` → classifies again when a label looks wrong or unsure
   - `check_pack(pack_id | doc_types[], files[]?)` → deterministic rule results for each slot
   - `propose_pack(pack_id | doc_types[], files[]?, leave_out[]?, target?)` → the rules pick the
     files and the Plan card is shown. The old `items[]` still works (§5)
   - `change_pack(put_in[]?, take_out[]?, files[]?)` → changes the plan on screen, keeps the rest.
     For each paper put in, the model says `add` (next to what its slot holds) or `swap` (in its place)
   - `undo_last_apply()` → only after the user confirms in chat

   There is no tool that copies files: Apply is a button, so copying always needs the
   user's click. **Limits [DEFAULT]:** at most 10 model turns per run; a run that hits it
   stops with a clear message. An answer with a date the documents don't have gets one
   second run, with its own 10 turns. Every model call is traced (§9, `step` = `agent`).
   A model turn may contain several tool calls; each gets its own answer.

   **CLI and evals:** `docpack pack` runs the agent with a task message for the pack (or
   `--types passport,evisa` for a custom pack) and prints the plan; `docpack ask "<question>"
   --json` asks one question and prints the answer with the document ids it used. The pack
   and Q&A eval suites call these.
5. **Verify** — deterministic checks re-run on the proposed plan (dates vs **as-of date**, counts,
   consecutive months, person name match, no duplicate files). Failures become Plan card warnings;
   the model cannot override them.
   - **Copies:** a scan, photo or re-saved copy of a file already in the slot is left out of
     Apply; the file with a text layer is kept, whichever the model listed first.
   - **As-of date:** every rule is evaluated against an explicit `as_of` date (app: today;
     CLI: `--as-of YYYY-MM-DD`, default today). Eval cases pin it so results never drift.
   - **Owner:** `name_matches_owner` compares against an **owner profile** (name + aliases);
     the app sets the name in Settings, CLI takes `--owner "Name"`; eval cases specify it.
6. **Present** — Plan card + short rationale per item.
7. **Apply / undo** — copy into target, write `README.txt` checklist, append to operations log.
   Never overwrite; on name clash add suffix. Undo deletes only files the apply created (copies and
   the generated `README.txt`) and only if their hash still matches the log and the file is
   the one the apply made (same device and inode). Undo keeps a copy whose source is gone or
   changed, so it never removes the last copy of a document. A file it cannot delete is kept
   and reported; the undo goes on. Kept files are reported with the reason (ADR 0004).
   - **Export as PDF** (app, macOS only) puts the plan's documents into one new PDF named after
     the pack, in a folder the user picks; Apply is not needed first. No cover page. Photos go
     on A4 pages, without their hidden details (place, phone, author, comments). Every page is
     drawn into the new PDF as the preview shows it, with its notes and form answers, but without
     open comment windows. Text can still be selected and searched, and so can text that the
     original holds but does not show (cropped away or invisible). Links and editable form boxes
     are lost. A picture of each finished page is compared with the document's own. Built locally
     with PDFKit; no model sees it.
     Left out and named, with the reason: a file that is locked, damaged or cut short; one that
     would look different; and a form where the value of a tick or text box and its look
     disagree, as other apps would show another answer. "1234.5" and "GBP 1,234.50" agree.
     It is logged, written and undone like an apply. Undo keeps the PDF if any document in it is
     gone or changed since, as it may hold the last copy. The index skips it, so it is never
     classified or put in another pack.

### Fallback chain
The chain applies to classify calls only. An image call has 60 s and no retry or fallback: if it
fails, that file is reported as an error. An agent turn (§7.4) is not retried and
has no secondary model. A failed, cut-off or turn-limited agent run ends with a clear error.
Only for a ready pack (`Request::Pack` in the app, and `docpack pack`) the caller then falls back to
the rules-only picker, with a warning that the plan was not made by the model. A typed message
has no fallback, even if it asks for a pack: it ends with the error and no plan.
A cancel or a replay miss ends the run with its own error and no fallback, not even the rules-only picker.

Per call: primary model (`deepseek-ai/DeepSeek-V4.1-Flash-1017`, timeout 20 s) → 1 retry with
backoff → secondary model (`nvidia/Nemotron-3.5-Super-VL`) → **heuristic classifier** (filename +
keyword rules, Rust, no network). Each hop is recorded in the trace as `fallback_level` 0–3.
The UI shows when results came from a fallback.
At `fallback_level` 3 only `doc_type`, `confidence` (heuristic scale, max 0.9) and `evidence`
(the matched keywords, never document text) are filled; every other field is null.
A call the user cancels (stop button) never triggers the retry or the fallback chain.

The secondary is a different model family, not a smaller model: it covers failures of one
model (bad JSON, a refusal, a retired model). Both models are on Nebius, so a provider
outage falls through to the heuristic classifier.

### Providers
- `rig-core` with its OpenAI-compatible client (Nebius by default; any base URL + key works)
  for every model call: the agent, classify and vision. **[to confirm]** in the first rig
  ticket, against Nebius, before classify or vision move over: Chat Completions (not the
  Responses API), strict `json_schema` output, image input, extra fields such as
  `chat_template_kwargs`, per-role `max_tokens`, token usage for cost, streaming and cancel. It replaces our own `LlmProvider`
  trait, loop and `async-openai` client (ADR 0007). Default base URL:
  `https://api.tokenfactory.nebius.com/v1`. The mock and the record/replay layer (§10) sit
  below rig, at the HTTP transport level: rig's model and agent run unchanged, and only
  the bytes it sends and receives are scripted or replayed, so tests never call the network.
- Roles configured separately: `classify`, `plan`, `vision`. Roles may point at the same
  model; the default config uses `deepseek-ai/DeepSeek-V4.1-Flash-1017` for all three
  (`docs/model-choice-2026-12.md`). `vision` has thinking off (`reasoning_effort: "none"`)
  and a 60 s timeout; the others keep 20 s.
- Each role sets its own `max_tokens` and optional extra request fields, for example
  `chat_template_kwargs: {enable_thinking: false}`. Thinking models need a large enough
  `max_tokens` or thinking turned off, or they spend the budget thinking.
- An optional `[secondary]` table sets the fallback model the same way (model, `max_tokens`,
  extra fields, timeout); it defaults to `nvidia/Nemotron-3.5-Super-VL` with no extra fields.
  A Qwen `[secondary]` needs its own thinking-off setting:
  `extra = { chat_template_kwargs = { enable_thinking = false } }`.
  An `extra` table replaces a role's default one, so a `[vision.extra]` table must repeat
  `reasoning_effort = "none"`. A role set to a different model with no `extra` gets no extra
  fields: the defaults are for the default model only. So moving `[vision]` to another DeepSeek
  also needs `reasoning_effort = "none"` repeated under `[vision.extra]`.
- Prompts are files in `prompts/` with a version id recorded in every trace and eval run.

## 8. Architecture

Cargo workspace + a TS eval package that also sends golden runs to Braintrust (no server: ADR 0008).

```
crates/
  core/     # library: index, extract, classify, packs, rules, agent (tools + rig setup),
            # apply/undo, telemetry. No UI deps. All logic lives here.
  cli/      # binary `docpack`: index | classify | pack | ask | apply | undo | dupes (all --json)
  app/      # GPUI + gpui-component desktop app; thin layer over core
evals/      # TypeScript golden set; calls `docpack ... --json`, sends runs to Braintrust
fixtures/   # synthetic document generator (TS) + generated corpus
packs/      # pack definitions (YAML)
prompts/    # versioned prompt files
docs/       # spec, decisions (ADRs), shaping notes
```

- **Local storage:** SQLite (via `rusqlite` or `sqlx`) in the app data dir: `files`,
  `extractions`, `classifications`, `user_types` (a type set by hand, read over the model's),
  `plans`, `plan_items`, `operations`, `file_actions`, `traces`.
- **Qwen's files** (ADR 0012): `core::qwen_files` finds, downloads, checks, unpacks and removes them. Downloads go
  to `qwen/` in the app data dir; `~/models/Qwen3.5-4B-GGUF` is only read. The app starts Qwen from what it
  finds, Homebrew's `llama-server` first. No button downloads anything yet (#186).
  `qwen/checked.json` remembers the checksums of the user's files, with their path, size and date.
- **Decision records:** `docs/decisions/NNNN-title.md` for: GPUI over Tauri, TS eval harness
  over Rust, hosted models over local, copy-not-move, agent-first on rig, golden set on
  Braintrust with no server, the user's moves in the list.

## 9. Observability

Every model call produces a trace record:

| field | notes |
|---|---|
| `call_id` | this call's id |
| `request_id`, `parent_id` | pipeline run, and the id of the step (or call) this call nests under |
| `step` | extract / classify / agent / verify |
| `provider`, `model`, `prompt_version` | |
| `input_tokens`, `output_tokens`, `cost_usd` | cost from `pricing.toml` |
| `usage_estimated` | bool; true when the provider sent no usage (a stopped stream) and the token counts are our estimate |
| `latency_ms`, `ttft_ms` | |
| `status` | ok / cancelled / error, worked out from `error_kind` |
| `error_kind` | ok / timeout / invalid_json / length / http_4xx / http_5xx / network / cancelled / replay_miss (`length` = `finish_reason=length`; `cancelled` = user stop, left out of error rates; `replay_miss` = no cassette in a `--replay` run) |
| `http_status` | the status code of an HTTP error; the server's error text is never kept, as it may quote the request |
| `fallback_level` | 0–3; a level-3 (heuristic) hop also gets a row, with `provider` and `model` `heuristic` and no tokens or cost |
| `app_version`, `os` | |
| `created_at` | seconds since the Unix epoch |

All ids are random (UUID v4) and made by core, never by the caller, so they carry no
names or paths and stay unique after upload. A run and each of its steps get their own id;
a model call's `parent_id` is its step's id, which is in the same id space as `call_id`.

`crates/core/pricing.toml` is built from the provider's model catalogue (`GET /models?verbose=true`),
whose prices are $ per token. Nebius bills images as prompt tokens (`pricing.image` is 0 on
every image model today); `pricing.toml` keeps an `image` field anyway, in case that changes.

Stored locally in SQLite, viewable in a debug panel. Nothing is uploaded.
Rust `tracing` spans wrap each step so logs and traces line up: a `step` span around the
whole step, and a `model_call` span (model, fallback level) inside it for each call.

## 10. Evals

Harness: the golden set in `evals/` (TypeScript, invoking the CLI; `evals/README.md`). It runs
live, by the owner only; each run writes `evals/results/golden/<timestamp>.json` and is sent
to Braintrust (`Eval()`) as one experiment, to compare runs in its dashboard (ADR 0008).

### Dataset (synthetic, versioned)
- `fixtures/generator/` renders fake documents from templates (HTML → PDF; some rasterised to
  PNG/JPG with noise, skew, phone-photo look). Fake people, fake employers, fake numbers.
- **v1 target:** ~60 files, 2 people, 13 doc types, including distractors: expired passport,
  P45 vs P60, 5-month-old bill, statement from another person, duplicates (re-download,
  scan-of-PDF), unrelated files (receipts, memes).
- Ground truth in `evals/datasets/v1/*.json`; golden cases are worked out by hand from it.

### Cases and metrics
Never publish a number that isn't in `evals/results/`.

Golden cases (`evals/golden/cases.json`) are of four kinds: classify, ask, refuse and pack,
each scored by one plain function (`evals/README.md`). Agent cases run k times (default 3),
as the agent's path can vary; a run reports each case's pass rate and their mean, the cost,
and the model and prompt versions. Each case pins `as_of` and `owner`.
`npm run eval:compare` lists what got better or worse between two runs.

### Improvement log
`evals/EXPERIMENTS.md`: one entry per change — hypothesis, change (prompt / model / step),
before → after per metric, cost delta, decision. At least **two** documented experiments in MVP
(candidates: adding the deterministic verify step; vision transcription before classify vs
direct image classify; small vs large model for classify).

### Record and replay
- Tests and CI never call a live model: they use the mock or **recorded model responses**
  (free, deterministic). Interface: `docpack ... --record <dir>` writes responses keyed by
  (model, prompt version, input hash); `--replay <dir>` serves them and fails on a cache miss.
  The cache lives in `evals/cassettes/` and is committed.
- **Replay uses a fixed date.** Requests carry the `as_of` date (and the owner profile), so
  a recording made with today's date missed the next day. Tests and golden cases pin `as_of`.
  For runs with no date given (the app's demo mode, a bare CLI run), each cassette folder
  stores a default `as_of` and owner, and replay uses those instead of today. An explicit
  `--as-of` or a case's pinned date always wins. Changing a prompt without bumping its
  version still misses, on purpose. Moving to rig changes the
  request shape, so cassettes are recorded once more after the switch.
- Live runs (the golden set) are started by the owner only, never scheduled: I pay for
  every call.

## 11. Privacy and safety

- Only folders the user adds are read, and files the user drags in from Finder. The folders
  are watched for changes only while the app is open.
- New files found this way are sent for labelling only if the user has chosen an AI and, for
  the cloud, agreed to sending. For more than 20 at once, the app asks first.
- With the model on this Mac (ADR 0011) document content never leaves the computer.
- Otherwise document content goes to the configured model provider; the app says so on first run and
  shows the provider in the status bar. Text is preferred over images where a text layer exists.
  `docpack` shows no notice and does not ask: `--provider live` sends at once.
- **Retention:** Nebius keeps inputs and outputs by default (for speculative decoding);
  zero data retention (ZDR) is an opt-in account setting. The owner turns ZDR on before any
  real document is sent. The info icon on the DeepSeek card in step 3 tells users: "Nebius may
  process your documents in another country, and keeps them unless you turn on zero data retention
  in your Nebius account." Settings does not say it.
- A new user agrees to sending with "Agree and send my documents", under the card that says "Your
  documents are sent to Nebius." Who has not clicked that gets the first-run notice, also after
  changing from Qwen to Cloud in Settings.
- The first-run notice says: "Sent to Nebius (processing location may vary;
  not retained when zero data retention is on)".
- **Region:** public Nebius endpoints are "Global", not pinned to the EU; only dedicated
  endpoints are. Accepted risk (ADR 0003); revisit if EU-only processing becomes a requirement.
- Telemetry stays local and never includes content, names, paths or filenames.
- API keys in Keychain, never in plain files or logs.
- File operations: Apply and the agent copy only; the user may move, rename and paste in the
  list and drag files in from Finder, only into added folders (ADR 0009), and save a filled copy
  of a form next to it, which undo keeps (ADR 0010). No overwrite,
  operations log, hash-checked undo.
- Repo contains synthetic data only.

## 12. Quality: tests and CI

- Rust: unit tests in `core` (rules, pack resolution, undo, heuristic classifier, schema
  parsing), integration tests for CLI on fixtures with a mock provider.
- Replay tests on the recorded v1 cassettes, as above.
- GitHub Actions on every PR: `cargo fmt --check`, `cargo clippy -- -D warnings`,
  `cargo test`, TS typecheck and tests (`fixtures/`, `evals/`).
  `core` and `cli` run on Ubuntu; the GPUI `app` crate builds and lints on a **macOS
  runner** (avoids Linux windowing/graphics deps; free for public repos).
- The repo is private for now, so macOS minutes are billed (about 10x Linux). The macOS job
  (`app.yml`) is path-filtered: it runs only when `crates/app/**`, `Cargo.toml`, `Cargo.lock`,
  `rust-toolchain.toml` or the workflow itself change, or by hand. A second light macOS job
  (`core-macos.yml`, no GPUI build) lints and tests `core`, whose macOS-only code (hidden
  flags, Keychain, sips, CoreGraphics) Ubuntu never compiles; it runs only when `crates/core/**`,
  `packs/**`, `fixtures/**`, `prompts/**`, the same root files or its workflow change, or by hand. Neither is a required check,
  because a required check skipped by its path filter blocks the merge.
- Release workflow: tag → build macOS app bundle → GitHub Release artifact.

## 13. Stretch (only after MVP is done)

1. **Reorganise suggestions** — group documents (by type / person / year) and propose a structure;
   eval with pairwise F1 against ground-truth groups.
2. Download the model for this Mac from the app (ADR 0012).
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
  (Later replaced by the golden set, which still runs on Braintrust; the replay suites were
  dropped: ADR 0008. The baseline results are kept in `evals/results/replay/`.)
- App: wire file list + agent panel + Plan card + apply/undo.

**Week 4 — Polish, story** (the planned server and dashboard were dropped: ADR 0008)
- Two documented experiments with before/after numbers.
- Release build, demo video, README.

Cut order if behind: dupes suite → vision path (text PDFs only) →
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
| 8 | Name? | doc packer (repo `ai-doc-packer`); CLI binary `docpack` |
| 9 | Nebius: tool calling, structured output, vision on chosen models; pricing; retention; EU region | **decided:** GO, `deepseek-ai/DeepSeek-V4.1-Flash-1017` for all roles (Nebius removed M3.1-Flash and then M3; `docs/model-choice-2026-12.md`); ZDR to be enabled by the owner before real documents (§11); no EU pinning (`docs/spikes/provider.md`) |
| 10 | Dashboard hosting (Fly/Railway + Neon?) | **dropped:** no server or dashboard of our own; evals use Braintrust's (ADR 0008) |
| 11 | Rust LLM client crate vs hand-rolled `reqwest` | **decided:** an OpenAI client crate (e.g. `async-openai`), owner decision; #35 confirms it works with Nebius |
| 12 | HEIC + scanned-PDF rendering | **decided:** HEIC via macOS `sips`; scanned PDFs via CoreGraphics (spike #39, GO); pdfium not needed |
| 13 | Agent shape (2026-12-10, owner) | **decided:** one chat agent with the whole harness, on `rig-core`; classify stays up front; custom packs from a list of types; replay keeps the hash and uses the recording's date (ADR 0007) |

**Scope:** full MVP scope (two packs, Flow A + Flow C) is kept; Flow B joined the MVP with the
agent-first design (ADR 0007). The timeline
is a guide, not a cap — if agents move faster, pull stretch items in. If behind, use the cut
order in §14.

**Storage, to be clear:** the app uses **SQLite only**; there is no server (ADR 0008).

## 16. Definition of done (MVP)

- Flow A works end-to-end on the synthetic corpus and on my real folders.
- The golden set runs live; README shows a results table + ≥ 2 experiments.
- Traces visible locally; fallback demonstrated (e.g. forced timeout).
- macOS build downloadable from Releases; 90-second demo video linked.
- README covers: problem, why it matters, how it works (diagram), key decisions and trade-offs,
  eval results, known limits, how to run.
