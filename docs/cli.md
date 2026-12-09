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
