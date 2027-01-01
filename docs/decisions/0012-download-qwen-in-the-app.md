# 0012 — The app downloads Qwen itself

Status: **Accepted** (owner, 2027-01-01, #185). Adds to [0011](0011-model-on-this-mac.md), where the
user installs everything by hand.

## Context
Someone who picks "On this Mac" should not need Terminal. Qwen needs three things: two model files
(3.4 GB) and the program that runs them, llama.cpp's `llama-server`.

## Decision

### 1. Where the model files come from
- **The same two files the app was tested with**, from
  [lmstudio-community/Qwen3.5-4B-GGUF](https://huggingface.co/lmstudio-community/Qwen3.5-4B-GGUF/tree/f9f88ac3e234be915e23811a6d28ea287bdb927e)
  on Hugging Face, always at commit `f9f88ac`. No account is needed. The licence is
  [Apache 2.0](https://huggingface.co/Qwen/Qwen3.5-4B/blob/main/LICENSE).

  | File | Bytes | SHA-256 |
  |---|---|---|
  | `Qwen3.5-4B-Q4_K_M.gguf` | 2,707,513,696 | `25082a7dd3776cc3c741c6347d3bd04523f05796607b3fbc32fa3a25dfa1418c` |
  | `mmproj-Qwen3.5-4B-BF16.gguf` | 675,568,768 | `ae08d9d7eceb8f2d0672d61b5e6aa78b611f2942b55ed71d21414980cc454b91` |

- **The checksums are written in the app's code.** This is a community copy, not Qwen's own page, so
  we trust the checksum and not the site. Names are not enough: another copy on Hugging Face uses
  the same name for a different file.
- **A file is used only after its checksum matches.** A wrong download is deleted and the user is told.
- **Only the download goes online, and only once the user has clicked Download.** Hugging Face and GitHub see the Mac's
  internet address, as with any download. Nothing about the user or their documents is sent.

### 2. How the app gets `llama-server`
| | For | Against |
|---|---|---|
| **Download it (recommended)** | No Terminal, 11 MB, works now | macOS must accept it, see below |
| Build it into the app | Nothing extra to fetch, signed with the app | There is no packaged app to put it in until #195 |
| Keep Homebrew | No work | Needs Terminal |

- **Download llama.cpp's own Mac build, [b10964](https://github.com/ggml-org/llama.cpp/releases/tag/b10964)**
  (11,149,739 bytes, SHA-256 `033c845c1df9bf945ff37bb193238b40910b2244be3e1e637b2ceb5878f1a6f5`).
  It has the same source as the Homebrew version the app was tested with. The checksum is checked
  before unpacking, and the unpacked folder stays whole, as the program needs the files next to it.
  A newer build comes only with an app update, after we test it.
- **The checksum covers the archive, not the unpacked program afterwards.** A program running as the
  same user could change it, as it could change Homebrew's copy or the app itself.
- **Homebrew's `llama-server` is used if it is there,** as today, so nothing is downloaded twice. The
  app can't check it against our checksum, and it can be newer than the version we tested.
- **Licence:** [MIT](https://github.com/ggml-org/llama.cpp/blob/b10964/LICENSE). We may ship or download
  it. The licence text comes with the program and stays next to it.
- **Apple silicon only, with macOS 13.3 or later,** as that is what this build is made for.
- **When #195 makes a signed app,** look at building it in again.

**What macOS says about an unsigned program**
- Known: Apple silicon runs a program only if it has a signature, but one
  [without a name behind it](https://support.apple.com/guide/security/secebb113be1/web) ("ad hoc") is enough.
  For downloaded software, macOS by default also wants
  [a registered developer and Apple's check](https://support.apple.com/guide/security/sec5599b66df/web).
- Seen on the owner's Mac: Homebrew's `llama-server` is ad hoc signed and fails Apple's check
  (`spctl`), but it runs. It does not carry the "downloaded from the internet" mark that browsers add.
- **Not proven:** that a program our app downloads runs without a warning too. Our app would not add
  that mark, but Apple says macOS also keeps track of files written by downloaded software. So it may
  matter how the app itself got onto the Mac. This is the first thing to test. If macOS blocks it,
  this part is decided again. The app never removes the mark or asks the user to turn off a macOS protection.
- **Tested since, go (owner, 2027-01-01):** it runs when the app was built on the same Mac ([finding](../spikes/downloaded-llama-server.md)). An app that came through a browser is checked in #195, before anyone gets a signed download. If macOS blocks it there, this part is decided again.

### 3. Where the files live
- **Files in `~/models/Qwen3.5-4B-GGUF` are used where they are:** never downloaded again, moved,
  changed or deleted. The owner's two files match the checksums above.
- **They are checked once,** the first time the app uses them (about 11 seconds on the owner's Mac), and
  again only if their size or date changes. If one is not the tested file, the app leaves it alone and
  offers its own download.
- **Downloads go to the app's own data folder,** in `~/Library/Application Support/ai-doc-packer`.
- **Only what is missing is downloaded,** and the button shows that size.

### 4. Pause, quit and lost connection
- **The download continues where it stopped.** A half file has the ending `.part` and gets its real
  name after the checksum. Hugging Face and GitHub both allow this (checked). If a server sends the
  whole file again, that file starts from zero.
- **Pause** stays paused, also after a restart, until the user clicks Continue.
- **Quit:** the download continues by itself when the app opens again.
- **Lost connection:** the app says so and tries again by itself.
- **Choosing DeepSeek** stops the download. The half file stays, for later.

### 5. Disk space, and removing Qwen
- **Before it starts,** the app checks for room for what is left to download plus 1 GB, with
  [the number Apple advises for this](https://developer.apple.com/documentation/foundation/checking-volume-storage-capacity).
  If there is too little, it says how much is needed and how much is free.
- **If the disk fills up later,** the download pauses with the same message.
- **Settings gets a Remove button.** It stops Qwen and deletes only what the app downloaded, half files
  too. Files in `~/models` and Homebrew's program stay. Afterwards no AI is chosen. The app never
  switches to Cloud by itself.

### 6. What goes where
- **`core`:** the list of files with sizes and checksums, finding what is there, downloading, checking,
  disk space, unpacking and removing. Tests use a small local server, never the real download.
- **`app`:** starting and stopping Qwen (as today), the buttons, the loader and the messages.

## Consequences
- "On this Mac" works without Terminal, and without the internet once the download is done.
- If Hugging Face or GitHub takes a file away, new users can't download it until an app update.
- Not in this decision: a stronger model, or one the user chooses.
