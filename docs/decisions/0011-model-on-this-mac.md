# 0011 — The user may choose a model that runs on their Mac

Status: **Accepted** (owner, 2027-01-01; asked for on 2026-12-31, part of #3). Adds a choice to
[0003](0003-hosted-models.md): a new user chooses, with no default
(#184). Who used the app before keeps the hosted model.

## Context
Personal documents are sent to Nebius today. A small model that fits on a laptop can now do the
same jobs, slower. The user should be able to choose privacy over speed.

## Decision
- **One choice in Settings:** "On this Mac" (Qwen3.5-4B) or "Cloud" (DeepSeek at Nebius). It counts for the
  chat, labelling and scans. Prompts, tools and rules are the same for both.
- **The app runs Qwen itself,** with llama.cpp's `llama-server`: started when a run first needs it,
  stopped when the user goes back to Nebius or the app ends, also after a crash.
- **Only the app can reach it:** localhost only, never through a proxy, a free port, and a new
  password for each start. The password goes through a pipe, so other programs can't read it in the
  arguments or the environment. Qwen's output is thrown away, as it could hold document text.
- **Never a silent switch.** If Qwen can't start, the run ends with a message. Nothing goes to
  Nebius instead. If it stops while labelling, the files left get no label, not a guess.
- **Long documents are cut for Qwen** after 20,000 characters, as it can't read more at once.
- **A change starts a new chat,** so what was said to Qwen is never sent to Nebius. Labels stay,
  whichever model made them. No change is possible while the app is busy.
- **No key and no first-run notice for Qwen,** as nothing leaves the Mac. Using it does not count
  as a yes to Nebius.

## Consequences
- The user installs llama.cpp and puts the model's two files (3.4 GB) in
  `~/models/Qwen3.5-4B-GGUF`. Settings says what is missing. The app downloads nothing yet.
- Qwen takes about 4 GB of memory while it runs. The first answer is slow, as it loads and then
  reads the instructions.
- The `docpack` command line still uses `provider.toml` only.
