# How the app works

This page uses plain words. The full design is in [spec.md](spec.md).

## What it does

You have folders full of personal papers: passports, payslips, bank statements, bills. When
you apply for a UK visa or a flat, you need a set of these papers, the newest ones, all in
your name, and none of them out of date. That set is called a **pack**.

The app finds your papers, works out what each one is, picks the right ones for a pack,
checks them against fixed rules, and copies them into a new folder for you.

## The big picture

```mermaid
flowchart LR
    A[Your folders] --> B[1. Index<br/>find the files]
    B --> C[2. Extract<br/>read the text]
    C --> D[3. Classify<br/>what is each file?]
    D --> E[4. Plan<br/>the model picks files]
    E --> F[5. Verify<br/>fixed rules check the picks]
    F --> G[Plan card<br/>ok / problem / missing]
    G -->|you press Apply| H[6. Copy into<br/>a new folder]
    H -->|you press Undo| I[Remove only<br/>those copies]
```

1. **Index.** The app walks the folders you added, and only those. For each file it saves
   the name, size and a fingerprint (a hash). Two files with the same fingerprint are exact
   copies.
2. **Extract.** It reads the text out of each file. A normal PDF has text inside it. A photo
   or a scanned page does not, so the app sends the picture to the AI model and asks it to
   type out what it sees. On macOS, HEIC photos are converted with the system's own tools.
3. **Classify.** For each file, the model answers a fixed form: what kind of document is
   it (passport, payslip...), whose name is on it, and its dates. The app checks that the
   answer fits the form. If it doesn't, the app asks once more, then tries a second model,
   then falls back to a simple guess based on the file name.
4. **Plan.** The model gets the pack's list of requirements and a few tools: search the
   documents, open one, check one against a rule, and propose a plan. It picks a file for
   each requirement and says why.
5. **Verify.** Fixed rules (plain code, no AI) check the plan again: is it expired, is
   it the newest one, is it in your name, does it cover the last 3 months, is any file
   picked twice. **The model can't overrule these checks.**
6. **Apply and Undo.** Apply copies the chosen files into a new folder, with clear names
   like `01-passport.pdf`, plus a checklist. Undo removes only those copies.

## The planner, step by step

```mermaid
sequenceDiagram
    participant App
    participant Model
    participant Tools as Tools (your index)
    App->>Model: Pack requirements + "pick files"
    loop at most 8 turns
        Model->>Tools: search / open / check a document
        Tools-->>Model: short answers (no full documents)
    end
    Model->>App: propose plan (a file + a reason per requirement)
    App->>App: Verify with the fixed rules
    Note over App: If the model fails, the CLI falls back<br/>to the rules-only picker
```

Every model call goes through [rig](https://github.com/0xPlaygrounds/rig), an open-source
Rust library for talking to AI models. The planner's turn loop is still our own code.

The model never sees the owner name from your settings. It only sees the names printed
on your documents.

## How it keeps your files safe

```mermaid
flowchart TD
    S[Your original file] -->|copy, never move| C[Copy in the pack folder]
    C --> U{Undo}
    U -->|same file, unchanged,<br/>original still there| R[Copy removed]
    U -->|you edited it, replaced it,<br/>or the original is gone| K[Copy kept, with a reason]
```

- The app **copies**. It never moves, renames, deletes or overwrites your files.
- If a name is already taken in the pack folder, the copy gets a suffix.
- Every apply is logged. Undo removes a copy only if it is the exact same file the app
  made. A copy that you changed, or the last copy of a document, is kept.

## Where your data goes

| What | Where it goes |
|---|---|
| File list, fingerprints, results | A local database on your Mac only |
| Document text and pictures | Sent to the AI provider (Nebius) when classifying and planning. Zero data retention is on |
| Your API key | macOS Keychain only |
| Traces (timings, cost, errors) | Local. They never hold document text, names or file paths |

## Testing without paying

Every model reply can be **recorded** once (`--record`) and **replayed** later
(`--replay`) for free. CI and the evals only use replays, so tests never call a paid
model. The recordings are in `evals/cassettes/v1`. They sit below rig, at the HTTP level,
so a replay runs the same code as a live call. A recording folder can hold a
`defaults.toml` with the date and owner it was recorded with; a replay that is given
neither uses those.

## The parts of the code

```mermaid
flowchart LR
    core[crates/core<br/>all the logic] --> cli[crates/cli<br/>the aidm command]
    core --> app[crates/app<br/>the Mac app]
    cli --> evals[evals/<br/>accuracy tests]
    packs[packs/*.yaml<br/>pack rules as data] --> core
    prompts[prompts/<br/>model instructions] --> core
```

- **core** does everything. The CLI and the app are thin layers on top. Model calls go
  through core's `Provider` (live, mock, record or replay), which is built on rig.
- **Packs are data.** A new pack is a new YAML file, with no code change.
- **Prompts are files with a version**, so you can see when a prompt changed.
