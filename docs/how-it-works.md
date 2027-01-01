# How the app works

This page says what the app does, step by step. For who may do what, with links to the code that
proves it, read [architecture.md](architecture.md).

This page uses plain words. The full design is in [spec.md](spec.md). Why the app is built
around one chat agent is in [ADR 0007](decisions/0007-agent-first-rig.md).

## What it does

You have folders full of personal papers: passports, payslips, bank statements, bills. When
you apply for a UK visa or a flat, you need a set of these papers, the newest ones, all in
your name, and none of them out of date. That set is called a **pack**.

The app reads your papers and works out what each one is. Then you talk to it in a chat.
You can ask a question ("When does my passport expire?") or ask for a pack ("Build my UK
visa pack"). For a pack, it picks the right papers, checks them against fixed rules, and
shows you a plan. Nothing is copied until you press **Apply**.

## The big picture

```mermaid
flowchart LR
    A[Your folders] --> B[1. Index<br/>find the files]
    B --> C[2. Extract<br/>read the text]
    C --> D[3. Classify<br/>what is each file?]
    D --> DB[(Local index)]
    U[You type in the chat] --> AG[4. Chat agent<br/>model + tools]
    DB <--> AG
    AG -->|a question| ANS[Answer<br/>with links to files]
    AG -->|a pack| V[5. Verify<br/>fixed rules]
    V --> P[Plan card<br/>ok / problem / missing / not checked]
    P -->|you press Apply| CP[6. Copy into<br/>a new folder]
    CP -->|you press Undo| UN[Remove only<br/>those copies]
```

There are two halves:

- **Steps 1 to 3 are plain code.** They run in the background as soon as you add a
  folder. The line under the file list shows how far they are, with a Cancel button.
  The first time, the chat panel asks before any document is sent to the model.
  Labels are stored, so a message never waits for files you added before. If you send a
  message while files are still being labelled, the app asks you to wait. A message only
  labels files that are new since then: changed on disk, or left over after a Cancel.
  While the app is open it also watches those folders, so the list follows what you do in
  Finder. If you agreed to sending before, new files are labelled once the folders have been
  quiet for 2 seconds. With more than 20 new files, the line under the list asks first,
  and a message does not send those files until you say yes. That holds after a restart too:
  unlabelled files left from before are counted again.
- **Step 4 is the chat agent.** It is an AI model with a few tools. It chooses which tools
  to use and in what order. We decide which tools exist and how far it can go.

1. **Index.** The app walks the folders you added, and only those. For each file it saves
   the name, size and a fingerprint (a hash). Two files with the same fingerprint are exact
   copies. Files that did not change are skipped next time.
2. **Extract.** It reads the text out of each file. A normal PDF has text inside it. A photo
   or a scanned page does not, so the app sends the picture to the AI model and asks it to
   type out what it sees. On macOS, HEIC photos and scanned pages are turned into pictures
   with the system's own tools. A PDF with a password is skipped, never sent.
3. **Classify.** For each file, the model fills in a fixed form: what kind of document it
   is (passport, payslip, receipt...), whose name is on it, and its dates. The app checks
   that the answer fits the form. If it doesn't, the app asks once more, then tries a
   second model, then falls back to a simple guess from the file name and keywords.
4. **Chat agent.** See the next section.
5. **Verify.** Fixed rules (plain code, no AI) check the plan: is it expired, is it the
   newest one, is it in your name, does it cover the last 3 months, is any file picked
   twice. **The model can't overrule these checks.**
6. **Apply and Undo.** Apply copies the chosen files into a new folder, with clear names
   like `01-passport.pdf`, plus a `README.txt` checklist. Undo removes only what Apply made.

## The chat agent

There is **one** agent. It answers questions and builds packs. It runs on
[rig](https://github.com/0xPlaygrounds/rig), an open-source Rust library that runs the
loop of "ask the model, run the tools it asked for, ask again". We own everything around
that loop: the tools, the instructions (a prompt file with a version), the limits and the
approvals.

Its tools are plain functions in `core`:

| Tool | What it does |
|---|---|
| `search_documents` | Find documents by type, text, file name, date or person. Answers with ids and labels, never document text or file names |
| `read_document` | Show one document's labels and a short piece of its text |
| `classify_document` | Label one document again, when its label looks wrong |
| `check_pack` | Run the fixed rules for a pack and say what fits each slot |
| `propose_pack` | Put a plan on the screen as a Plan card |
| `change_pack` | Change the plan on the screen and keep the rest |
| `undo_last_apply` | Offer to undo the last Apply or Export. It only asks; you confirm |

There is **no tool that copies files**. Copying always needs your click on Apply.

Limits, so one message can't run away:

- At most 10 model turns per run. Then a typed message stops with a clear message, and a ready
  pack falls back to the rules (see below). If an answer has a date the documents don't have,
  the app asks once more: a second run, with 10 turns of its own.
- At most 20 documents read per message, and only a short piece of each.
- A search lists at most 50 documents.

## One chat message, step by step

```mermaid
sequenceDiagram
    participant You
    participant App
    participant Model
    participant Tools as Tools (your index)
    You->>App: "Build my UK visa pack"
    App->>App: Index, and classify only files new since the folder was added
    App->>Model: Your message + the list of tools
    loop at most 10 turns per run
        Model->>App: ask for tools: search / read / check
        App->>Tools: run each call
        Tools-->>App: short answers (ids, labels, a bit of text)
        App-->>Model: the answers
    end
    Model->>App: propose_pack (the pack, and any exact file you asked for)
    App->>App: The rules pick the other files
    App->>App: Verify with the fixed rules
    App->>You: Plan card, and the model's own words
    You->>App: press Apply (or ask for a change)
```

The app shows each tool call as a step in the chat while it works. You can stop it at any
time with the stop button.

The model sees short ids like `d3`, never file names or paths, unless you type a name yourself.
When it searches for words, the app looks for them in your file names too, and tells it only
which of its own words matched and whether they are a file's whole name. It is told your name
from your settings, so it knows whose documents "my" means. The rules compare the names on
your documents with your settings, in plain code.

**When the agent fails** (an error, or it runs out of turns), a message you typed ends with an
error and no plan, even if it asked for a pack. A ready pack (started with its button, or with
`docpack pack`) falls back to a **rules-only picker**: plain code that picks files with the same
rules. The Plan card then says the plan was not made by the model. If you pressed stop, or a test
recording was missing, the run just ends with its own message, with no fallback.

## How it keeps your files safe

```mermaid
flowchart TD
    S[Your original file] -->|copy, never move| C[Copy in the pack folder]
    C --> U{Undo}
    U -->|same file, unchanged,<br/>original still there| R[Copy removed]
    U -->|you edited it, replaced it,<br/>or the original is gone| K[Copy kept, with a reason]
```

- Apply and the agent only **copy**. They never move, rename, delete or overwrite your files.
- You can move, rename and paste your own files in the list (drag onto a folder, ⌘X then ⌘V,
  Enter to rename), only inside folders you added. Nothing is overwritten, and ⌘Z undoes it.
- You can drag PDFs and photos from Finder onto a folder in the list. They are copied there and
  labelled like any new file; the originals stay where they are.
- If a name is already taken in the pack folder, the copy gets a suffix.
- Copying only happens when **you** press Apply. The agent can only propose.
- Every apply is logged. Undo removes a copy only if it is the exact same file the app
  made (same fingerprint, same file on disk). Otherwise the copy is kept, and the app tells
  you why: you changed, replaced, moved or renamed it; its original is gone or changed, so
  it may be the last copy; a later Apply wrote to the same name; or it can't be read or
  removed.
- The agent can offer an undo, but nothing is removed until you press the confirm button.

## In the app

- Adding a folder starts indexing and labelling in the background (see above). For your first
  folder, labelling starts once you have been asked for your name.
- Click a file's type tag to pick another type. Labelling never replaces a type you picked.
- Space or a double-click shows the selected file (all pages of a PDF, or an image) in a column
  next to the list. `↑/↓` moves to the next file, ⤢ makes it fill the window. You can select and
  copy text, search (⌘F), turn the pages, print (⌘P) and fill in forms. The file itself never
  changes: "Save a filled copy" puts a new PDF next to it. Pages are drawn on your Mac, kept in
  memory and never sent. ⌘Y opens the file in macOS Quick Look instead.
- Right-click a file for: Add to Chat, Open in Quick Look, Reveal in Finder, Copy, Cut, Paste, Copy
  Path and Rename.
- Sizes, colours and fonts come from `crates/app/design-tokens.json`. The app ships with the
  Inter font.
- The app keeps its own data in `~/Library/Application Support/ai-doc-packer`, never in your
  folders.

## Where your data goes

| What | Where it goes |
|---|---|
| File list, fingerprints, labels, plans, the apply log | A local database on your Mac only, in the data folder above |
| Document text and pictures | With "On this Mac" chosen: nowhere, they stay on your Mac. With "Cloud": sent to the AI provider (Nebius) when extracting, classifying and chatting. The app sends nothing until you choose an AI, and nothing to the cloud until you agree to it; the `docpack` command does not ask. Not kept by Nebius only if zero data retention is turned on for your account. The info icon next to "Your documents are sent to Nebius." says this when you choose the AI, and so does the question before sending, if you chose "Cloud" in Settings |
| Your name from Settings | Used by the rules on your Mac, and told to the chat model so it knows whose documents "my" means |
| Your API key | macOS Keychain only, set when you choose DeepSeek or in Settings → API key. Never in a file, a log or an environment variable |
| Traces (timings, cost, errors) | Local. They never hold document text, names or file paths |
| The chat | Kept only while the app is open |

## How we test

```mermaid
flowchart LR
    T[cargo test] --> M[Mock model<br/>scripted replies]
    T --> R[Replay<br/>recorded replies]
    O[Owner, by hand] --> G[Golden set<br/>live model]
    G --> RES[evals/results/golden]
    G --> BT[Braintrust<br/>experiment]
```

Tests never call a paid model. The GitHub workflows are set up, but CI is off for now, so
the same checks (`cargo fmt`, `clippy`, `test`, and `npm` checks in `fixtures/` and
`evals/`) are run locally. There are three ways to test:

- **Mock.** A fake model that gives scripted replies. Unit tests in `core` and the CLI
  tests use it.
- **Recordings.** A real model reply can be **recorded** once (`--record`) and
  **replayed** later (`--replay`) for free. Recordings sit below rig, at the HTTP level,
  so a replay runs the same code as a live call. They live in `evals/cassettes/`. A
  missing recording is an error, never a silent live call. A recording folder can hold
  the date and owner it was recorded with, so a replay that is given neither uses those.
  Today `v1/` holds classify and picture recordings, and `crates/cli/tests/replay_v1.rs`
  replays them over the fake corpus. Of the agent's chats, three are recorded.
- **Golden set.** A small set of hand-checked cases in `evals/golden/cases.json`, on fake
  documents only. Four kinds: classify a file, answer a question, refuse an off-topic
  question, build a pack. The agent may take a different path each time, so each case
  runs a few times and we look at how often it passes. Only the owner runs it, because it
  calls the live model and costs money. Each run is saved in `evals/results/golden/` and sent to Braintrust as an experiment when a Braintrust key is in
  Keychain. `npm run eval:compare` shows what got better or worse between two runs. See
  [evals/README.md](../evals/README.md).

All test documents are fake, made by the generator in `fixtures/`.

## The parts of the code

```mermaid
flowchart LR
    core[crates/core<br/>all the logic] --> cli[crates/cli<br/>the docpack command]
    core --> app[crates/app<br/>the Mac app]
    cli --> evals[evals/<br/>golden set]
    packs[packs/*.yaml<br/>pack rules as data] --> core
    prompts[prompts/<br/>model instructions] --> core
```

- **core** does everything: index, extract, classify, the agent and its tools, the rules,
  verify, apply and undo. The CLI and the app are thin layers on top. Every model call
  goes through core's `Provider`, which is built on rig and can be live, mock, record or
  replay.
- **cli** is the `docpack` command. `docpack pack` and `docpack ask` run the same agent as the app
  ([cli.md](cli.md)).
- **Packs are data.** A pack is a YAML file. Each document type has default rules in
  `packs/types/doc-types.yaml`, so you can also ask for a custom pack ("a pack with my
  passport and e-visa") with no code change. Any other file you ask for ("my filled form")
  goes in as exactly that file, and the Plan card says it was not checked.
- **Prompts are files with a version**, so you can see when a prompt changed.
