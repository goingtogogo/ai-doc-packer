# `docpack` command-line contract

The eval harness (ADR 0002) runs `docpack ... --json` and parses stdout. **The `--json`
output is an API:** fields may be added, but renaming or removing a field, or changing
its type or unit, breaks evals. Change this file, the CLI and its tests
(`crates/cli/tests/`) in the same PR.

General rules for every subcommand:

- With `--json`, stdout holds exactly one JSON document and nothing else. Warnings and
  errors go to stderr.
- Exit codes: `0` success (including partial success, see each command), `1` the command
  failed, `2` bad usage (unknown subcommand, missing argument, unknown flag).
- `docpack --version` prints `docpack <version>`.

## `docpack index <dir>... [--db <path>] [--json]`

Walks the given folders, hashes every supported document (pdf, png, jpg, jpeg, heic) that
is new or changed since the last run, and updates the index database.

| Argument | Meaning |
|---|---|
| `<dir>...` | One or more folders. Required. A path to a single supported file is also accepted and indexes just that file. |
| `--db <path>` | Index database file. Created if missing. |
| `--json` | Print the result as JSON (shape below) instead of a summary line. |

**Default database:** `index.sqlite` in the platform data folder, created if needed:

- macOS: `~/Library/Application Support/ai-doc-packer/index.sqlite`
- Linux: `$XDG_DATA_HOME/ai-doc-packer/index.sqlite`
  (default `~/.local/share/ai-doc-packer/index.sqlite`)

**The index mirrors exactly the folders of the last run.** Running `docpack index A` and then
`docpack index B` on the same database removes A's files from it. Pass every folder each time.
A file that could not be read keeps its row (it is counted in `errors`, not `removed`).

**Folders:** each folder is resolved to its absolute, canonical path (symlinks in the
folder argument resolved) before indexing, so stored paths do not depend on the working
folder. If a folder cannot be resolved (missing, no permission), the command fails with
exit `1`, names the folder on stderr and does not touch the database. Overlapping folders
(e.g. `~/Docs` and `~/Docs/Visa`) are allowed; each file is indexed once.

**Partial success:** a file or subfolder that cannot be read does not stop the run. It is
reported on stderr as `warning: ...`, counted in `stats.errors`, and the exit code is `0`.

### JSON output

```json
{
  "files": [
    {
      "path": "/Users/me/Docs/passport.pdf",
      "size": 18,
      "mtime": 1765280000,
      "hash": "1f0e...64 hex chars"
    }
  ],
  "stats": {
    "scanned": 1,
    "new": 1,
    "changed": 0,
    "unchanged": 0,
    "removed": 0,
    "errors": 0
  }
}
```

`files`: every file in the index after the run, sorted by `path`. A path that failed this
run (counted in `stats.errors`) keeps its row with its **previous** `size`, `mtime` and
`hash`, so an entry in `files` is not proof the file was read this run.

| Field | Type | Meaning |
|---|---|---|
| `path` | string | Absolute path. |
| `size` | integer | Size in bytes. |
| `mtime` | integer | Last modified, whole **seconds** since the Unix epoch (negative before 1970, truncated toward zero). Seconds, not nanoseconds, so the value fits a JavaScript number exactly. |
| `hash` | string | BLAKE3 of the content, 64 lower-case hex characters. |

`stats`: what this run did. All are non-negative integers.

| Field | Meaning |
|---|---|
| `scanned` | Supported files found this run and not in `errors`: `new + changed + unchanged`. |
| `new` | Files not in the index before; hashed and added. |
| `changed` | Files whose size or mtime changed; hashed again. |
| `unchanged` | Files whose size and mtime match the index; not read again. |
| `removed` | Index rows dropped because the file is no longer under the given folders. |
| `errors` | Paths that could not be read (details on stderr). |

## `docpack classify --provider mock|live | --replay <dir> [options] [--json]`

Extracts the text of every file the latest `docpack index` run found (stale rows are left
out; images and scanned PDF pages are sent to the vision model), then classifies each
into a document type with the §7.3 fields, using the fallback chain (spec §7).
Extractions are cached by hash; every file is classified again on each run, so a new
prompt or model always takes effect.

| Argument | Meaning |
|---|---|
| `--db <path>` | Index database file, as for `docpack index`. It must exist: run `docpack index` first, or the command fails with exit `1`. |
| `--config <path>` | Provider config (`provider.toml`). Default: `provider.toml` in the app data folder. A missing file means the built-in defaults. |
| `--provider mock\|live` | Who answers the model calls. Required unless `--replay` is given; there is no default, so a forgotten flag never starts paid calls. `live` sends the documents to the provider without asking first, reads the API key from Keychain and **costs money**: tests and CI never use it. |
| `--mock-script <path>` | With `--provider mock` (required there): scripted replies as JSON (format: `MockProvider::from_json`): either one array used by every model call in order, or an object with one array per role, `{"classify": [...], "agent": [...]}`, so classify calls never use up the agent's replies. |
| `--key-from-stdin` | With `--provider live`: read the API key from standard input instead of Keychain. Cannot be combined with `--replay` or `--mock-script` (exit `2`). |
| `--record <dir>` | Save every model reply as a cassette in `<dir>`. An existing cassette is never overwritten. |
| `--replay <dir>` | Serve replies from the cassettes in `<dir>`, with no network. Cannot be combined with `--record`, `--provider` or `--mock-script` (exit `2`). |
| `--json` | Print the result as JSON (shape below) instead of one line per file. |

**API key:** `live` reads the key from the Keychain item with service `aidm-nebius`. The
environment variable `AIDM_KEYCHAIN_SERVICE` names another service instead; tests set it
to a service that holds no key, so a test can never read the real key.
With `--key-from-stdin` Keychain is not read at all: the key is everything on standard
input, without surrounding whitespace. No usable key there is exit `1`. The eval runner
uses this, so a run of many `docpack` calls shows one macOS prompt.

**Start line:** when the run starts, stderr gets one line such as
`classify: 52 files, provider live, this may take a few minutes` (provider is `mock`,
`live` or `replay`), so a long live run does not look hung. It holds counts only, never a
file name, path or document text; stdout still holds only the result.

**Partial success:** a file that cannot be extracted (unreadable, locked PDF, changed
since indexing, a scanned page that cannot be rendered or transcribed) or has no text at
all is reported on
stderr as `warning: ...`, listed in `errors`, and the run goes on with exit `0`.

**Record and replay:** the result is printed first, then the cassettes are checked.

- `--record`: stderr says how many replies already had a cassette and were not saved
  again (`record: N replies already had a cassette ...`). If any cassette could not be
  written, the command exits `1` and stderr names the count.
- `--replay`: a call with no cassette is listed in `errors` for its file; at the end the
  command exits `1` and stderr names the count of missed calls.

So with exit `1` from a cassette check, stdout still holds the one JSON document of the
partial result. With any other exit `1`, stdout is empty.

### JSON output

```json
{
  "files": [
    {
      "path": "/Users/me/Docs/p60-2025-26.pdf",
      "hash": "1f0e...64 hex chars",
      "doc_type": "p60",
      "confidence": 0.93,
      "person_name": "Alex Example",
      "issue_date": "2026-05-20",
      "expiry_date": null,
      "period_start": "2025-04-06",
      "period_end": "2026-04-05",
      "issuer": "Example Ltd",
      "evidence": "Title 'P60 End of Year Certificate'",
      "source": "model",
      "fallback_level": 0,
      "model": "deepseek-ai/DeepSeek-V4.1-Flash-1017",
      "prompt_version": "classify-v1"
    }
  ],
  "errors": [
    { "path": "/Users/me/Docs/blank.pdf", "reason": "no text to classify" }
  ],
  "stats": {
    "classified": 1,
    "errors": 1,
    "fallback_levels": [1, 0, 0, 0]
  }
}
```

`files`: every classified file, sorted by `path`.

| Field | Type | Meaning |
|---|---|---|
| `path` | string | Absolute path, as in the index. |
| `hash` | string | BLAKE3 of the content, 64 lower-case hex characters. |
| `doc_type` | string | One of the §7.3 types: `passport, driving_licence, evisa, brp, right_to_rent, p60, p45, payslip, bank_statement, utility_bill, council_tax_bill, tenancy_agreement, employment_letter, receipt, other`. |
| `confidence` | number | 0 to 1. At `fallback_level` 3, the heuristic's own scale (at most 0.9). |
| `person_name`, `issuer`, `evidence` | string or null | `null` when not found. |
| `issue_date`, `expiry_date`, `period_start`, `period_end` | string or null | `YYYY-MM-DD`, or `null`. |
| `source` | string | `model`, or `user` when the user set `doc_type` by hand in the app. Then `doc_type` is the user's and `confidence` is 1; `fallback_level`, `model`, `prompt_version` and the other fields describe the model's answer, not the type. |
| `fallback_level` | integer | 0 primary model, 1 retry, 2 secondary model, 3 heuristic. |
| `model` | string | The model that answered, or `heuristic`. |
| `prompt_version` | string or null | `classify-v1` for a model answer; `null` at level 3. |

`errors`: files with no classification, sorted by `path`. `reason` is a fixed message
that never holds document text.

`stats`: `classified` and `errors` count the two lists; `fallback_levels` has four
counts, files answered at level 0, 1, 2 and 3.

## `docpack pack <id> | --types <a,b> --owner <name> --provider mock|live | --replay <dir> | --no-planner [options] [--json]`

Chooses files for each requirement of a pack from the classifications stored by the last
`docpack classify` run, checks them with the deterministic rules (spec §5, §7.5), and saves
the result as a plan for `docpack apply`.

By default the **chat agent** chooses (spec §7.4): a model picks documents through its
tools (`search_documents`, `read_document`, `classify_document`, `check_pack`,
`propose_pack`, `change_pack`, `undo_last_apply`; none sees a path or copies a file) in at most 10 turns,
and gives one reason per requirement (`rationale`). The agent never undoes an apply: if
it proposes one, stderr says which `docpack undo` command would do it. The verify step then re-runs every rule
on its choice: the status of each requirement comes from the rules alone, never from the
model. With `--no-planner` the **rules-only picker** below chooses, and no model is
called.

| Argument | Meaning |
|---|---|
| `<id>` | The pack to build, read from `<packs-dir>/<id>.yaml` on every run, so an edited or new pack needs no rebuild (spec §5). Only `a-z`, `0-9` and `-` are accepted. The file's `id:` must equal `<id>`. An unknown id fails with exit `1` and lists the packs in the folder. |
| `--types <a,b>` | Instead of `<id>`: a **custom pack** with one slot per document type (comma-separated, e.g. `passport,evisa`), each checked with that type's default rules from `<packs-dir>/types/doc-types.yaml`. Its `pack.id` is `custom`. An unknown type is exit `2`; a type with nothing to check (`receipt`, `other`: any such file would fit, so ask in the chat for the exact file), a repeat, or both `<id>` and `--types` is refused. |
| `--as-of <date>` | `YYYY-MM-DD`. Default: today (local date), or with `--replay` the `as_of` in the cassette folder's `defaults.toml` when it has one. Every rule is checked against this date; the CLI reads the clock once, only to fill the default, and the JSON echoes the date used. Eval cases always pass it. A bad date is exit `2`. |
| `--packs-dir <dir>` | Folder of pack YAML files. Default: `packs`, relative to the working folder (the repo root). The eval harness passes it. Named packs also get the default rules of `types/doc-types.yaml` for their types, after their own (a rule the pack already names is not added twice). |
| `--owner <name>` | The owner's name, for `name_matches_owner`. Required, unless `--replay` is given and the cassette folder's `defaults.toml` has an `[owner]` (then its `name` and `aliases` are used; `--owner-alias` applies only with `--owner`). Never sent to the model. |
| `--owner-alias <name>` | Another spelling of the owner's name (maiden name, short first name). Repeat for more. |
| `--db <path>` | Index database file, as for `docpack index`. It must exist, or the command fails with exit `1`. |
| `--no-planner` | Rules only; call no model. Cannot be combined with the six provider flags below (exit `2`). |
| `--provider mock\|live`, `--mock-script <path>`, `--key-from-stdin`, `--record <dir>`, `--replay <dir>`, `--config <path>` | Who answers the agent's model calls, exactly as for `docpack classify` (same rules, same API key, same exit `2` combinations). One of `--provider`, `--replay` or `--no-planner` is required, so a forgotten flag never starts paid calls. A `--mock-script` holds the agent's turns only: `docpack pack` classifies nothing. |
| `--json` | Print the result as JSON (shape below) instead of a short report. |

**When the agent fails** (the model call fails, its reply is cut off at `max_tokens`,
it stops without a plan from `propose_pack`, or it uses up its 10 turns), the files are
picked by the rules-only picker instead, `planned_by` is `rules`, and `warnings` holds a
`planner_failed` entry (also printed on stderr). The exit code stays `0`. The warning
holds the agent's own fixed message, never the provider's text.
**A replay miss** (no cassette for an agent call) is not a failure to fall back from: the
command exits `1` with an empty stdout, so stale cassettes fail CI. If no file has a
classification, the model is not called: `planner_skipped` is warned instead.

**Record and replay** work as for `docpack classify`: the result is printed first, then a
cassette that could not be written fails the command with exit `1`. A cassette folder may
hold a `defaults.toml` for replays that leave out `--as-of` or `--owner`; a given flag
always wins:

```toml
as_of = "2026-12-10"   # a quoted string
[owner]
name = "Priya Sampleton"
aliases = []
```

**The plan is saved** in the index database on every run, whichever picker chose, and
`plan_id` names it. Each run saves a new plan.

**How the rules-only picker picks files**, per requirement, in pack order:

1. Every current file (stale rows left out) with a stored classification of an accepted
   type is offered. Files are taken in path order. Copies with the same content (same
   hash) are one document: the first path without a trailing ` (n)` (the suffix a
   browser adds to a re-download, e.g. `name (1).pdf`) is kept, or the first path if
   every copy has one; the others are rejected as `duplicate`, so no file is picked twice.
   A **near duplicate** is rejected as `duplicate` too: the same document in other bytes,
   such as a scan or phone photo of a PDF (same type, person and key date, and almost
   the same words; spec Flow C). Of the two, the file read from a text layer is kept
   over one read by the vision model, then a name without ` (n)`, then the first path.
2. A file that **fails** one of its own checks is rejected: `other_person` when
   `name_matches_owner` fails (whatever else fails too), else `failed_check` (e.g. an
   expired passport). An `unknown` check (the data was not found) does not reject the
   file.
3. The rest is narrowed to the files the pack's set rules ask for, in the order the pack
   lists the rules:
   - `latest_tax_year`: if any file is for the latest complete tax year, only those are
     kept. If none is, all are kept and the rule reports the failure.
   - `covers_last_months(N)`: a file whose period ends after `as_of` is left out; then
     every file whose period ends before the N-month window back from the newest period
     end (the window the rule checks). A file without a full period is kept.
   - `most_recent`: only the newest by issue date is kept (of equal dates, the first
     path). If any has no issue date, all are kept and the rule reports `unknown`.
4. The rules run again on the kept files. Those are the results reported.

**Exit code:** `0` whatever the rule outcomes are: an incomplete pack is an answer, not an
error. If no file has a classification, stderr says ``warning: no classified files; run
`docpack classify` first`` and every required slot is `missing`.

### JSON output

```json
{
  "pack": { "id": "uk-visa", "name": "UK visa application" },
  "as_of": "2026-12-10",
  "complete": false,
  "requirements": [
    {
      "id": "passport",
      "label": "Passport",
      "optional": false,
      "status": "ok",
      "checks": [
        { "check": "count", "value": 1, "outcome": "pass", "reason": "1 usable file(s), needs at least 1" },
        { "check": "no_duplicate_files", "value": null, "outcome": "pass", "reason": "no file offered twice" },
        { "check": "most_recent", "value": null, "outcome": "pass", "reason": "candidate 1 is the only one" }
      ],
      "chosen": [
        {
          "path": "/Users/me/Docs/passport.pdf",
          "hash": "1f0e...64 hex chars",
          "doc_type": "passport",
          "checks": [
            { "check": "doc_type", "value": null, "outcome": "pass", "reason": "passport is an accepted type" },
            { "check": "not_expired", "value": null, "outcome": "pass", "reason": "expires 2032-05-31, after the as-of date 2026-12-10" }
          ],
          "rejected_because": null,
          "rejected_message": null,
          "rationale": null
        }
      ],
      "rejected": [],
      "rationale": null
    }
  ],
  "stats": { "ok": 3, "problem": 1, "missing": 2, "unclassified_files": 0 },
  "plan_id": 4,
  "planned_by": "model",
  "warnings": []
}
```

| Field | Type | Meaning |
|---|---|---|
| `pack` | object | The pack's `id` and `name`. |
| `as_of` | string | The `--as-of` date, `YYYY-MM-DD`. |
| `complete` | boolean | `true` when every requirement is `ok`. |
| `requirements` | array | One entry per requirement, in pack order (below). |
| `stats` | object | `ok`, `problem`, `missing`: how many requirements have each status. `unclassified_files`: distinct files (by hash) in the latest index run with no stored classification. |
| `plan_id` | integer | The saved plan, for `docpack apply <plan-id>`. |
| `planned_by` | string | `model`: the planner chose and verify checked. `rules`: the rules-only picker chose (`--no-planner`, or a fallback; see `warnings`). |
| `warnings` | array | `{ "code", "message" }` objects. `code` is `planner_failed` (the planner gave no plan; the rules picked) or `planner_skipped` (nothing classified, so no model call). Match on `code`; the message's wording may change. Empty when there is nothing to say. |

A requirement:

| Field | Type | Meaning |
|---|---|---|
| `id`, `label` | string | As in the pack. |
| `optional` | boolean | As in the pack. |
| `status` | string | `ok`: every check passes, or an optional slot with no chosen file (none found, or all rejected). `problem`: files were found, but a check fails or is `unknown`. `missing`: a required slot with no file of an accepted type, or only files rejected as `other_person` (the owner has none). |
| `checks` | array | Checks on the chosen files as a set: `count`, `no_duplicate_files`, then the pack's multi-document rules in pack order. An empty optional slot has only the first two. |
| `chosen` | array | The picked files, in path order. |
| `rejected` | array | Files of an accepted type that were left out, in path order. With the agent, also any file the model chose that verify leaves out. |
| `rationale` | string or null | The agent's one-sentence reason for its choice. `null` from the rules-only picker. |

With the agent, `chosen` lists the files of the model's choice that Apply copies (in its
order), `status` comes from verify, and `checks` lists every check on them. A file the
model chose that verify leaves out is in `rejected`: `duplicate` (a scan, photo or
re-saved copy of a chosen file; a scan never wins over its PDF), `other_person`, or
`failed_check` (also a file of a type the slot does not accept). Verify also compares
`most_recent` with the owner's files the model left out; if a newer one was left out, the
`most_recent` check shows that `fail` (or `unknown`). If two files the model chose are the
same document, the `no_duplicate_files` check shows `fail`. `rejected` also lists every
other file of an accepted type, each with the first code that fits: `duplicate` (a copy of a chosen file),
`other_person`, `failed_check`, else `not_chosen`.

A file in `chosen` or `rejected`:

| Field | Type | Meaning |
|---|---|---|
| `path` | string | Absolute path, as in the index. |
| `hash` | string | BLAKE3 of the content, 64 lower-case hex characters. |
| `doc_type` | string | The stored classification's type. |
| `checks` | array | Checks on this file alone: `doc_type`, then the pack's single-document rules. |
| `rejected_because` | string or null | `null` in `chosen`. In `rejected`, a stable code (table below). Match on this. |
| `rejected_message` | string or null | `null` in `chosen`. In `rejected`, the same for a person to read, e.g. `failed: not_expired`. It may hold dates, never a name, and its wording may change. |
| `rationale` | string or null | Always `null`: the agent gives one reason per requirement, not per file. |

A check:

| Field | Type | Meaning |
|---|---|---|
| `check` | string | A rule name from spec §5 (`not_expired`, `most_recent`, `max_age_days`, `name_matches_owner`, `latest_tax_year`, `consecutive_months`, `covers_last_months`), or `count`, `no_duplicate_files`, `doc_type`. |
| `value` | integer or null | The rule's number for `count`, `max_age_days` and `covers_last_months`; otherwise `null`. |
| `outcome` | string | `pass`, `fail` or `unknown` (the document lacks the data the rule needs). |
| `reason` | string | For a person to read. It may hold document dates and calls files "candidate 1", "candidate 2" (their place in the list it was checked with); it never holds a name. |

The `rejected_because` codes:

| Code | Meaning |
|---|---|
| `duplicate` | Same content (hash) as the copy kept for this slot (step 1); its `checks` are that copy's. Or a near duplicate of a kept file (a scan or photo); its `checks` are its own. |
| `other_person` | `name_matches_owner` fails: the name on it is not the owner's or an alias. Wins over `failed_check`. |
| `failed_check` | One of the file's own checks is `fail` (see its `checks`). |
| `ends_after_as_of` | `covers_last_months`: the file's period ends after `as_of`. |
| `outside_window` | `covers_last_months`: the file's period ends before the N-month window. |
| `not_latest_tax_year` | `latest_tax_year`: another file is for the latest complete tax year. |
| `not_newest` | `most_recent`: another file was issued later. |
| `not_chosen` | Agent only: the model did not choose it, and no rule would leave it out. |

## `docpack ask "<question>" --owner <name> --provider mock|live | --replay <dir> [options] [--json]`

Asks the chat agent one question about the indexed documents, e.g. "When does my
passport expire?". It uses the same tools as `docpack pack` in at most 10 turns (10 more if an
answer with a wrong date is sent back), and changes no files. If the model proposes undoing the
last apply (`undo_last_apply` only proposes),
`undo` names it and nothing is removed: the user runs `docpack undo <operation_id>` to do it. Every flag means what it does for `docpack pack` (`--as-of`, `--owner`,
`--owner-alias`, `--packs-dir`, `--db`, and the provider flags); there is no
`--no-planner`, and no fallback: a failed run exits `1` with its own fixed message,
never the provider's text. `--history <file>` gives the conversation so far, oldest first:
`[{ "user": "…", "assistant": "…" }]`. `--then "<message>"` sends one more message after the
answer, and may be repeated; it can change the plan the answer proposed. The JSON then holds the
last answer, and the ones before it in `earlier`. Without `--json` it prints the answer, then one line
per cited document.

### JSON output

```json
{
  "as_of": "2026-12-10",
  "answer": "Your newer passport [d1] is valid; the older one [d2] has expired.",
  "documents": [
    { "id": "d1", "hash": "…", "path": "/…/a-passport-new.pdf", "doc_type": "passport" }
  ],
  "turns": 2,
  "pack": null,
  "undo": null
}
```

| Field | Type | Meaning |
|---|---|---|
| `as_of` | string | The date the answer was judged against. |
| `answer` | string | The model's answer. It cites documents as `[d1]`; it is not checked by the rules. |
| `documents` | array | The documents the answer cites, once each, in the order it names them. An id that is not a document is left out. `id` is only stable within one run; `path` is the preferred copy, as in `docpack apply`. |
| `turns` | integer | Model turns the answer took: at most 10, or 20 if an answer with a wrong date was sent back. |
| `pack` | object or null | A pack the model proposed: `{ "pack_id", "files" }`, where `files` are paths. Nothing is copied. |
| `undo` | object or null | An undo the model proposed and nobody ran: `{ "operation_id", "files" }`, where `files` counts the apply's copies not yet undone. `null` when none was proposed. |

## `docpack apply <plan-id> --to <dir> [--packs-dir <dir>] [--db <path>] [--json]`

Copies the files of a plan saved by `docpack pack` into `<dir>` (created if missing) and
writes a `README.txt` checklist, then logs every file it created (spec §7.7, ADR 0004).
Calls no model.

- **Copy, never move.** The user's files are only read.
- **Never overwrite.** Copies are named `01-<requirement id>.<ext>` in pack order, with a
  number for each file of a slot that takes several (`03-payslips-1.pdf`). On a clash
  the name gets a suffix (`01-passport-2.pdf`); applying the same plan twice into one
  folder gives two sets.
- A pack made in the app's chat can hold exact files the user asked for. One that nothing
  checked (`not_checked` in the saved plan) keeps its own name, in any alphabet:
  `02-form-filled.pdf`, `03-договор.pdf`. An
  exact file whose check fails is a `problem`, and is copied whatever the check.
- **Only what was checked.** Every file is hashed again before anything is copied. If one
  changed since it was indexed, or is no longer in the index, the command fails with exit
  `1` and copies nothing.
- **Only the owner's documents.** A `missing` requirement copies nothing, even if the
  plan named files for it, and a file of the wrong type or in another person's name is
  never copied.
- A plan with requirements that are not `ok` is still applied; a plan with no files at all
  fails with exit `1`. stderr names those requirements with the reason, and the files that
  nothing checked.
- `README.txt` ticks (`[x]`) only files that passed every check. The others have `[ ]` and
  the reason, or "not checked".

| Argument | Meaning |
|---|---|
| `<plan-id>` | The `plan_id` from `docpack pack`. An unknown id is exit `1`. |
| `--to <dir>` | The folder to copy into. Stored as an absolute path. |
| `--packs-dir <dir>` | Folder of pack YAML files, for the README's title and labels. Default `packs`. |
| `--db <path>` | Index database file, as for `docpack index`. It must exist. |
| `--json` | Print the result as JSON instead of one line per file. |

If copying fails part-way, the command exits `1` and stderr names the operation id: `docpack
undo <id>` removes what was copied.

```json
{
  "plan_id": 4,
  "operation_id": 7,
  "files": [
    { "path": "/Users/me/Visa/01-passport.pdf", "source": "/Users/me/Docs/passport.pdf", "hash": "1f0e...64 hex chars" },
    { "path": "/Users/me/Visa/README.txt", "source": null, "hash": "9a3c...64 hex chars" }
  ]
}
```

| Field | Type | Meaning |
|---|---|---|
| `plan_id` | integer | As given. |
| `operation_id` | integer | Pass it to `docpack undo`. |
| `files` | array | The copies in plan order, then `README.txt`. `path`: the new file, absolute. `source`: the file it was copied from, `null` for `README.txt`. `hash`: BLAKE3 of the bytes written. |

## `docpack undo <operation-id> [--db <path>] [--json]`

Removes the files one `docpack apply` created, but only those still unchanged: same hash,
same file (device and inode), and with their source still in place, so undo never
removes the last copy of a document. Anything else is kept and reported. Folders and the
user's own files are never removed. Safe to run again: removed files are skipped, kept
ones are looked at again. Exit `0` even when files are kept; an unknown id is exit `1`.

```json
{
  "operation_id": 7,
  "removed": ["/Users/me/Visa/01-passport.pdf", "/Users/me/Visa/README.txt"],
  "missing": [],
  "kept": [{ "path": "/Users/me/Visa/03-p60.pdf", "reason": "changed" }],
  "already_undone": 0
}
```

| Field | Type | Meaning |
|---|---|---|
| `removed` | array of strings | Deleted this run. |
| `missing` | array of strings | Already gone when undo looked. |
| `kept` | array | Left in place: `path` and a `reason` code: `changed` (edited since), `replaced` (another file now at the path), `used_by_later_apply`, `unreadable`, `source_gone` (the original is gone or changed, so this may be the last copy), `source_unreadable` (the original can't be read right now, e.g. its disk is not connected; a later undo tries again), `drive_missing` (the copy's own disk is not connected; a later undo tries again), `disk_changed` (its disk has another device number since, e.g. after it was reconnected, so it may not be the same file; never deleted), `index_busy` (another app was writing the index; a later undo tries again), `moved_by_you` (moved or renamed in the app's list), `could_not_remove` (the delete failed; a later undo tries again). |
| `already_undone` | integer | Files an earlier undo already removed or found missing. |

## `docpack dupes [--db <path>] [--json]`

Lists groups of files that hold the same document (spec §4 Flow C). **Read-only:** it
changes no user file, calls no model and stores no new rows (opening the database may
still bring its schema up to date, as every command does).

- **Exact** duplicates have the same content hash. They need only `docpack index`.
- **Near** duplicates are the same document with different bytes (a scan, a photo, a
  re-saved download). They need the classifications and extracted text stored by
  `docpack classify`: two files are near duplicates when they agree on the doc type, the
  person and the type's key date, and their texts share almost all their words (the rules
  are in `crates/core/src/dupes.rs`).

Only the files the latest `docpack index` run found are compared; empty files are left out
(they all share one hash but are not copies of a document).

| Argument | Meaning |
|---|---|
| `--db <path>` | Index database file, as for `docpack index`. It must exist, or the command fails with exit `1` (and no database is created). |
| `--json` | Print the result as JSON (shape below) instead of a short report. |

**Exit code:** `0` whether or not duplicates are found. If the index has files but none has a
classification, stderr says ``warning: no classified files, so only exact duplicates can be found; run
`docpack classify` first``.

### JSON output

```json
{
  "groups": [
    {
      "files": [
        "/Users/me/Docs/bank-statement-2026-10 (1).pdf",
        "/Users/me/Docs/bank-statement-2026-10.pdf",
        "/Users/me/Docs/statement-photo.jpg"
      ],
      "pairs": [
        {
          "first": "/Users/me/Docs/bank-statement-2026-10 (1).pdf",
          "second": "/Users/me/Docs/bank-statement-2026-10.pdf",
          "kind": "exact",
          "overlap": null
        },
        {
          "first": "/Users/me/Docs/bank-statement-2026-10 (1).pdf",
          "second": "/Users/me/Docs/statement-photo.jpg",
          "kind": "near",
          "overlap": 0.953
        },
        {
          "first": "/Users/me/Docs/bank-statement-2026-10.pdf",
          "second": "/Users/me/Docs/statement-photo.jpg",
          "kind": "near",
          "overlap": 0.953
        }
      ]
    }
  ],
  "stats": { "files": 52, "groups": 1, "exact_pairs": 1, "near_pairs": 2, "unclassified_files": 0 }
}
```

`groups`: files joined by duplicate pairs. Pairs that share a file are one group, so a
photo that matches both copies of a re-downloaded PDF gives one group of three. Groups are
sorted by their first file.

| Field | Type | Meaning |
|---|---|---|
| `files` | array of string | Every file in the group, absolute paths as in the index, sorted by path. At least two. |
| `pairs` | array | Every duplicate pair inside the group, sorted by `first`, then `second`. |

A pair:

| Field | Type | Meaning |
|---|---|---|
| `first`, `second` | string | The two files; `first` sorts before `second` by path. Neither is marked as the original: for a near pair, the name alone cannot tell which one the user made first. |
| `kind` | string | `exact` (same hash) or `near` (same document, different bytes). |
| `overlap` | number or null | For a `near` pair, the share of the shorter text's words that the other text also has, 0 to 1 (a near pair is at least 0.92). `null` for an `exact` pair. |

`stats`: all are non-negative integers.

| Field | Meaning |
|---|---|
| `files` | Files compared: current (found by the latest index run) and not empty. |
| `groups` | Length of `groups`. |
| `exact_pairs`, `near_pairs` | How many pairs of each kind, over all groups. |
| `unclassified_files` | Distinct files (by hash) among `files` with no stored classification: they can only be found as exact duplicates. |
