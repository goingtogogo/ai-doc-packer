# `aidm` command-line contract

The eval harness (ADR 0002) runs `aidm ... --json` and parses stdout. **The `--json`
output is an API:** fields may be added, but renaming or removing a field, or changing
its type or unit, breaks evals. Change this file, the CLI and its tests
(`crates/cli/tests/`) in the same PR.

General rules for every subcommand:

- With `--json`, stdout holds exactly one JSON document and nothing else. Warnings and
  errors go to stderr.
- Exit codes: `0` success (including partial success, see each command), `1` the command
  failed, `2` bad usage (unknown subcommand, missing argument, unknown flag).
- `aidm --version` prints `aidm <version>`.

## `aidm index <dir>... [--db <path>] [--json]`

Walks the given folders, hashes every supported document (pdf, png, jpg, jpeg, heic) that
is new or changed since the last run, and updates the index database.

| Argument | Meaning |
|---|---|
| `<dir>...` | One or more folders. Required. A path to a single supported file is also accepted and indexes just that file. |
| `--db <path>` | Index database file. Created if missing. |
| `--json` | Print the result as JSON (shape below) instead of a summary line. |

**Default database:** `index.sqlite` in the platform data folder, created if needed:

- macOS: `~/Library/Application Support/ai-doc-manager/index.sqlite`
- Linux: `$XDG_DATA_HOME/ai-doc-manager/index.sqlite`
  (default `~/.local/share/ai-doc-manager/index.sqlite`)

**The index mirrors exactly the folders of the last run.** Running `aidm index A` and then
`aidm index B` on the same database removes A's files from it. Pass every folder each time.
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

## `aidm classify --provider mock|live | --replay <dir> [options] [--json]`

Extracts the text of every file the latest `aidm index` run found (stale rows are left
out; images and scanned PDF pages are sent to the vision model), then classifies each
into a document type with the §7.3 fields, using the fallback chain (spec §7).
Extractions are cached by hash; every file is classified again on each run, so a new
prompt or model always takes effect.

| Argument | Meaning |
|---|---|
| `--db <path>` | Index database file, as for `aidm index`. It must exist: run `aidm index` first, or the command fails with exit `1`. |
| `--config <path>` | Provider config (`provider.toml`). Default: `provider.toml` in the app data folder. A missing file means the built-in defaults. |
| `--provider mock\|live` | Who answers the model calls. Required unless `--replay` is given; there is no default, so a forgotten flag never starts paid calls. `live` reads the API key from Keychain and **costs money**: tests and CI never use it. |
| `--mock-script <path>` | With `--provider mock` (required there): a JSON array of scripted replies, one per model call, in order (format: `MockProvider::from_json`). |
| `--record <dir>` | Save every model reply as a cassette in `<dir>`. An existing cassette is never overwritten. |
| `--replay <dir>` | Serve replies from the cassettes in `<dir>`, with no network. Cannot be combined with `--record`, `--provider` or `--mock-script` (exit `2`). |
| `--json` | Print the result as JSON (shape below) instead of one line per file. |

**API key:** `live` reads the key from the Keychain item with service `aidm-nebius`. The
environment variable `AIDM_KEYCHAIN_SERVICE` names another service instead; tests set it
to a service that holds no key, so a test can never read the real key.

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
      "fallback_level": 0,
      "model": "MiniMaxAI/MiniMax-M3.1-Flash",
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
| `doc_type` | string | One of the §7.3 types: `passport, driving_licence, evisa, brp, right_to_rent, p60, p45, payslip, bank_statement, utility_bill, council_tax_bill, tenancy_agreement, employment_letter, other`. |
| `confidence` | number | 0 to 1. At `fallback_level` 3, the heuristic's own scale (at most 0.9). |
| `person_name`, `issuer`, `evidence` | string or null | `null` when not found. |
| `issue_date`, `expiry_date`, `period_start`, `period_end` | string or null | `YYYY-MM-DD`, or `null`. |
| `fallback_level` | integer | 0 primary model, 1 retry, 2 secondary model, 3 heuristic. |
| `model` | string | The model that answered, or `heuristic`. |
| `prompt_version` | string or null | `classify-v1` for a model answer; `null` at level 3. |

`errors`: files with no classification, sorted by `path`. `reason` is a fixed message
that never holds document text.

`stats`: `classified` and `errors` count the two lists; `fallback_levels` has four
counts, files answered at level 0, 1, 2 and 3.

## `aidm pack <id> --owner <name> [--as-of <date>] [options] [--json]`

Picks files for each requirement of a pack from the classifications stored by the last
`aidm classify` run, and checks them with the deterministic rules (spec §5, §7.5). It
calls no model and reads no document. This picker is rules only; the Week 3 planner will
choose files with a model and fill the `rationale` fields, which are always `null` now.

| Argument | Meaning |
|---|---|
| `<id>` | The pack to build, read from `<packs-dir>/<id>.yaml` on every run, so an edited or new pack needs no rebuild (spec §5). Only `a-z`, `0-9` and `-` are accepted. The file's `id:` must equal `<id>`. An unknown id fails with exit `1` and lists the packs in the folder. |
| `--as-of <date>` | `YYYY-MM-DD`. Default: today (local date). Every rule is checked against this date; the CLI reads the clock once, only to fill the default, and the JSON echoes the date used. Eval cases always pass it. A bad date is exit `2`. |
| `--packs-dir <dir>` | Folder of pack YAML files. Default: `packs`, relative to the working folder (the repo root). The eval harness passes it. |
| `--owner <name>` | The owner's name, for `name_matches_owner`. Required. |
| `--owner-alias <name>` | Another spelling of the owner's name (maiden name, short first name). Repeat for more. |
| `--db <path>` | Index database file, as for `aidm index`. It must exist, or the command fails with exit `1`. |
| `--json` | Print the result as JSON (shape below) instead of a short report. |

**How files are picked**, per requirement, in pack order:

1. Every current file (stale rows left out) with a stored classification of an accepted
   type is offered. Files are taken in path order; a second copy of the same content
   (same hash) is the same document and is not offered again.
2. A file that **fails** one of its own checks (e.g. an expired passport, another
   person's name) is rejected. An `unknown` check (the data was not found) does not
   reject the file.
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
`aidm classify` first`` and every required slot is `missing`.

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
  "stats": { "ok": 3, "problem": 1, "missing": 2, "unclassified_files": 0 }
}
```

| Field | Type | Meaning |
|---|---|---|
| `pack` | object | The pack's `id` and `name`. |
| `as_of` | string | The `--as-of` date, `YYYY-MM-DD`. |
| `complete` | boolean | `true` when every requirement is `ok`. |
| `requirements` | array | One entry per requirement, in pack order (below). |
| `stats` | object | `ok`, `problem`, `missing`: how many requirements have each status. `unclassified_files`: distinct files (by hash) in the latest index run with no stored classification. |

A requirement:

| Field | Type | Meaning |
|---|---|---|
| `id`, `label` | string | As in the pack. |
| `optional` | boolean | As in the pack. |
| `status` | string | `ok`: every check passes, or an optional slot with no chosen file (none found, or all rejected). `problem`: files were found, but a check fails or is `unknown`. `missing`: no file of an accepted type, in a required slot. |
| `checks` | array | Checks on the chosen files as a set: `count`, `no_duplicate_files`, then the pack's multi-document rules in pack order. An empty optional slot has only the first two. |
| `chosen` | array | The picked files, in path order. |
| `rejected` | array | Files of an accepted type that were left out, in path order. |
| `rationale` | string or null | Always `null` until the planner. |

A file in `chosen` or `rejected`:

| Field | Type | Meaning |
|---|---|---|
| `path` | string | Absolute path, as in the index. |
| `hash` | string | BLAKE3 of the content, 64 lower-case hex characters. |
| `doc_type` | string | The stored classification's type. |
| `checks` | array | Checks on this file alone: `doc_type`, then the pack's single-document rules. |
| `rejected_because` | string or null | `null` in `chosen`. In `rejected`, a stable code (table below). Match on this. |
| `rejected_message` | string or null | `null` in `chosen`. In `rejected`, the same for a person to read, e.g. `failed: not_expired`. It may hold dates, never a name, and its wording may change. |
| `rationale` | string or null | Always `null` until the planner. |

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
| `failed_check` | One of the file's own checks is `fail` (see its `checks`). |
| `ends_after_as_of` | `covers_last_months`: the file's period ends after `as_of`. |
| `outside_window` | `covers_last_months`: the file's period ends before the N-month window. |
| `not_latest_tax_year` | `latest_tax_year`: another file is for the latest complete tax year. |
| `not_newest` | `most_recent`: another file was issued later. |
