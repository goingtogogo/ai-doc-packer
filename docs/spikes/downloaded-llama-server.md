# Spike: does macOS run a `llama-server` the app downloaded? (go/no-go)

Issue #197 · [ADR 0012](../decisions/0012-download-qwen-in-the-app.md), part 2

**Status: open. Test A passed, test B is waiting for the owner. No go or no-go yet.**

| Test | The app came from | Did the downloaded `llama-server` run? |
|---|---|---|
| A | built on this Mac | **Yes**, both times, exit code 0. macOS's check said "not allowed", but did not stop it. |
| B | downloaded with a browser | not done yet |

Mac: Apple silicon, macOS 27.3.1, Gatekeeper and System Integrity Protection on. No setting was
changed, no mark removed, no `sudo`, no model loaded.

## What was built
A throwaway Swift app, kept outside the repo in `~/code/doc-packer-spike-197`. It is signed ad hoc
(no developer name). When opened it:
1. downloads the b10964 build from the address in the ADR and checks its size and SHA-256
2. unpacks it whole with macOS's `tar` into `~/Library/Application Support/doc-packer-spike-197`
3. starts that `llama-server --version` by its full path and writes a log
4. only then runs `codesign` and `spctl`, so they can't affect the start

## Test A: app built on this Mac

Opened with `open`, which uses the same macOS launch service as Finder. Its parent was process 1
(`launchd`), not the shell.

### Seen
| | First start | Second start |
|---|---|---|
| Files | downloaded, size and SHA-256 match the ADR | already there |
| `llama-server --version` | exit code 0 | exit code 0 |
| Time for that start | **20.4 s** | 0.05 s |

- **It was not Homebrew's.** Homebrew's is also build 10964, so the version alone proves nothing. But:
  - the path that ran was `~/Library/Application Support/doc-packer-spike-197/unpacked/llama-b10964/llama-server`
  - its SHA-256 starts with `4216ddf7`, Homebrew's with `6cf53f61`
  - it says `0.4.1-dev`, Homebrew's says `0.4.1`
  - all 10 llama.cpp libraries it loaded came from the unpacked folder, none from Homebrew
- **Marks:** neither the app nor any downloaded file had the browser mark (`com.apple.quarantine`).
  All had `com.apple.provenance`.
- **Signature:** `llama-server` is ad hoc signed, with no developer. `spctl` says `rejected` for it and
  for the app. Both ran anyway.
- **macOS's check said no, and macOS ran it anyway.** On the first start its log has
  `GK eval - was allowed: 0, show prompt: 1` for the app and for all 10 libraries ("GK" is Gatekeeper). For
  `llama-server` it logged a violation as "tracking". Then the kernel logged `allowed` for all 12.
- **No sign of a warning.** The macOS process that shows these warnings logged nothing about one in either start.
  Nobody watched the screen.
- **The second start has no new check in the log,** so macOS seems to reuse the first result.
- **The 20 seconds came after the first check.** macOS had allowed everything within 0.6 s. For the rest,
  `llama-server` was connected to macOS's graphics compiler, until it exited.

### What Apple documents
- Gatekeeper checks for a known developer and Apple's approval when a user
  [downloads and opens](https://support.apple.com/guide/security/sec5599b66df/web) an app. The same page
  says it "also tracks the provenance of files written by downloaded software", but not what follows from that.
- On Apple silicon, [an ad hoc signature is enough](https://support.apple.com/guide/security/secebb113be1/web)
  for the processor to run a program.
- macOS scans for known malware [at first launch and after a change](https://support.apple.com/guide/security/sec469d47bd8/web).

### Only assumed
- `com.apple.provenance` is the tracking Apple means. Apple's pages don't name it.
- The 20 seconds is a one-time preparation of graphics code, which macOS then keeps. If so, the real
  app must not treat a slow first start as a failure.
- We don't know why macOS did not enforce its "not allowed". The missing browser mark is a likely
  reason, but this test does not prove it.

### Why test A is not enough
macOS's log names the terminal app this was built from as the origin of both the app and the
downloaded files. An app that came through a browser has another origin and carries the browser mark,
so macOS may enforce the "not allowed" that it only logged here.

## Test B: a copy a browser downloaded (owner)

Test A's files were moved away, so this copy downloads its own.

1. In Terminal, run this and leave it open:
   `python3 -m http.server 8197 --bind 127.0.0.1 --directory ~/code/doc-packer-spike-197/serve`
2. In your browser, open `http://127.0.0.1:8197/Spike197.zip`. In Downloads, double-click the zip if it
   is not unpacked yet, then double-click **Spike197**.
3. If macOS shows a warning, take a screenshot or write down its exact words. Close it with Done or
   Cancel, not Move to Bin.
4. If the app did not open, you choose. Stop here, which is a result too. Or open System Settings >
   Privacy & Security, scroll down, and click **Open Anyway** next to Spike197. That allows only this app.
5. When the Spike197 window opens, wait for "Finished" or "Stopped" (up to 2 minutes) and note the
   text. If more warnings appear, take a screenshot of each, close it with Done or Cancel, and don't allow
   any. Then tell us straight away, as macOS may not keep its log for long.

The implementer then checks two things, and the result counts only if both are true:
- the app's log shows the browser mark on the app
- macOS's log shows a new check of `llama-server`, not a reused result from test A

There are two separate questions: does macOS stop **the app**, and if the owner allows the app, does
macOS stop **`llama-server`**? The first belongs to #195 (signed download). Only the second decides
part 2 of the ADR.

## Go or no-go
**Open until test B is done.**

## Limits
- One Mac and one macOS version. In test B this Mac has already run the same app and the same
  `llama-server`, from the same folder.
- The test app is Swift and unpacks with `tar`. The real app is Rust and may unpack differently.
- Only `--version` was run. Loading a model was not tested.
