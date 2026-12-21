# Spike: GPUI for the desktop app — findings and go/no-go

Issues #3 (window + 10k-row list) and #4 (streaming markdown panel + this write-up).
Decision under test: [ADR 0001](../decisions/0001-gpui-over-tauri.md). Budgets: spec §6.

## Decision: GO

**GO. ADR 0001 is Accepted.** The owner checked the app on screen. Everything works:
- the window and the 10k-row list
- streaming markdown
- ⌘K and the input box

They are happy with how it looks; design improvements come later. ADR 0001's own bar is
met: the window, virtualised list and streaming panel all ran within one day (every spike
commit is dated 2026-12-09), inside its ~2 days.

**Deferred to a follow-up, not shown by this spike:**
- **Exact frame rate.** The 120 fps budget was not measured; the owner's check was by eye.
- **Cold start.** Exact numbers against the 500 ms budget have not been taken.

Start-up numbers so far (`first frame` from the app's stderr):

| Launch | Result |
|---|---|
| Warm | 144–195 ms |
| Fresh binary, agent runs | ~1 s, twice |
| Fresh binary, owner's run | 701 ms |

The follow-up should measure frame rate with a frame timer or Instruments, and cold start
after a reboot and from a signed `.app`. Steps 1, 2 and 5 of the manual check below give
the method.

## What was built

`crates/app` (`aidm-app`), default gpui-component styling, no design work:

- One window. The left ~60% is a `uniform_list` (GPUI's virtualised list) of 10,000 synthetic
  rows, with ↑/↓ selection that keeps the selected row in view (#3).
- The right side is the agent panel (#4):
  - A gpui-component `TextView` showing markdown. On launch it streams a fixed synthetic
    reply (heading, bold, list, table, code block), one token every 30 ms. No network and no
    model: it is a fake in-process stream (`src/stream.rs`).
  - Below it, a text input. ⌘K focuses it from anywhere in the window. Enter quotes what you
    typed and streams the same fake reply again.
  - One reply streams for about 2 s. For the manual check, `AIDM_STREAM_REPEAT=5` plays each
    reply 5 times at the same pace, about 11 s, so there is time to act mid-stream. Values
    are capped at 20.
- Rows and replies are made up in code. The app reads no folders and makes no network calls.
- Stack: `gpui-kit` (GPUI + gpui-component) pinned to git rev `cde390f`. GPUI itself is
  `gpui-pre =0.3.16` from crates.io, pinned exactly by gpui-kit.

## Numbers

### Start-up time vs the 500 ms cold-start budget

The app prints `first frame after N ms` to stderr. It measures from the top of `main` to
GPUI's first `on_next_frame` callback. Two limits:
- Time before `main` (process launch, dynamic linking) is not counted.
- `on_next_frame` fires at the start of the frame after the first draw, so the number may
  read about one frame high (~8–16 ms).

Release build, Apple M1, 2026-12-09:

| Build | Launch 1: near-cold (first after the build) | Later launches: warm |
|---|---|---|
| List only (#3), 5 launches | 1036 ms | 144–185 ms |
| List + streaming panel (#4), 6 launches | 1067 ms | 155–195 ms |

- Warm starts are well inside 500 ms, and the agent panel added almost nothing.
- **The 500 ms cold-start budget is not shown yet.** Both near-cold launches took about 1 s,
  over budget. Both were the first run of a newly built binary. The cause wasn't measured.
  A likely cause is macOS's one-time check of a new, unsigned binary, and a reboot doesn't
  repeat that check. So the owner's check covers the two cases separately:
  - **Step 1, after a reboot:** this is what the budget is judged on.
  - **Step 2, first run of a fresh copy:** this tests the per-binary theory.
- The budget is judged on the stderr `first frame` number, because spec §6 says "to first
  frame". A phone stopwatch is off by about 200 ms of reaction time, too coarse against
  500 ms.
- **Follow-up:** re-measure the first launch of a signed, notarised `.app`. A user's first
  launch after install is the "new binary" case.

### 10k-row scroll vs 120 fps

**Not measured, and the owner's check won't measure it either.**
- Agents had no screen access, so no frame rate was recorded.
- The list is virtualised: only the rows on screen are drawn, whatever the row count. That
  is the design, not a measurement.
- Step 5 is an eye check for stutter. It can't show 120 fps. On a 60 Hz display, such as
  the built-in screen of a plain-M1 MacBook, 120 fps can't happen at all.
- So the go bar is "smooth by eye at N Hz". The 120 fps budget stays an open follow-up until
  a real number is taken (a frame timer in the app, or Instruments).

### Other

- Release binary: 27 MB, unsigned and unstripped.
- Builds: about 1–2 min to lint from a warm dependency cache, about 5 min for a release
  build of the app crate. CI caches dependencies (`Swatinem/rust-cache`).
- Panel code: about 130 lines of GPUI code (`agent_panel.rs`). The fake stream is about 120
  lines of plain Rust plus about 105 lines of tests (`stream.rs`).

## What was hard

- **Moving upstream.** During the spike, gpui-component moved to `longbridge/gpui-kit`, and
  GPUI is now a crates.io package (`gpui-pre`) instead of a git dependency. Docs are thin, so
  the gpui-kit source and its examples (`stream-markdown`, `input`) were the real
  documentation.
- **Finding types.** Types are re-exported across several crates (`gpui-base`,
  `gpui-component`, `gpui-kit`). For example, `InputState` lives in `gpui-base` and is
  re-exported by `component::input`. Grepping the checked-out source was quicker than the docs.
- **Testing the UI.** GPUI's `test-support` feature pulls in Linux windowing (wayland/x11)
  crates, so we have no headless UI tests. Logic is kept out of GPUI types
  (`rows.rs`, `stream.rs`) and unit-tested. Key bindings, focus and rendering are checked
  by hand.
- **Task lifetimes.** A GPUI task stops when it is dropped, so the streaming task must live in
  a field. Tokens are queued in the panel, not inside the task. A reply sent mid-stream
  waits its turn instead of cutting into an open code fence or table and breaking the
  markdown that follows.

What was easy: streaming markdown is built in. `TextViewState::push_str` appends text and
sends only the new text to a background parser. An append re-parses the last block
together with the new text. A full re-parse happens on `set_text` replacements, after a
parse error, and for documents with footnotes, not on normal appends. The panel took no custom
rendering code.

## Risks

1. **API churn.** Pre-1.0, with renamed crates and repo moves within weeks. Mitigation: pin
   the rev (done), upgrade on purpose, and keep `crates/app` a thin layer over `core`.
2. **Frame rate unproven.** The owner's eye check shows "smooth at N Hz", not 120 fps. The
   120 fps budget stays open until a real number is measured.
3. **Cold start over budget so far.** First runs of a new binary took ~1 s against a 500 ms
   budget. Until steps 1 and 2 are done, and a signed `.app` is measured, the budget is
   unproven, and a user's first launch may miss it.
4. **No automated UI tests.** Regressions in key bindings, focus and layout show up only by
   hand. Keep logic out of GPUI code so most behaviour stays unit-testable.
5. **Small upstream.** One vendor (Longbridge) maintains gpui-kit, and the GPUI crate
   (`gpui-pre`) is likely a republished snapshot of Zed's. If either stalls, we keep the
   pinned version or fall back to Tauri (ADR 0001's exit).
6. **macOS-only CI job.** It is slower and has a smaller free quota than Linux. Root commands
   skip the app so the core/CLI loop stays fast.

## Manual check for the owner

Agents had no screen access, so none of this was tried on screen. Build first, before any
reboot, from the repo root:

```sh
cargo build -p doc-packer --release
```

All launches below run the binary directly, so `cargo` adds no time.

1. **Cold start (judges the 500 ms budget):** reboot, or run `sudo purge` to drop the file
   cache. Then run `./target/release/doc-packer` once. Record the `first frame after N ms`
   line from the terminal. That number is the one judged against 500 ms. A stopwatch time
   is optional and only rough.
2. **New-binary launch (tests the cause of the ~1 s runs):** close the app, then run
   `cp target/release/doc-packer /tmp/doc-packer-copy && /tmp/doc-packer-copy`. Close it, run
   `/tmp/doc-packer-copy` again, and record both `first frame` numbers. If the first is about
   1 s and the second fast, the slow run is macOS's one-time per-binary work. That leaves
   the signed-`.app` re-measure as a follow-up; it doesn't block go.
3. **Window and streaming:** after a normal launch, the window shows the list on the left
   (~60%) and the agent panel on the right. The panel fills word by word with "Plan: UK visa
   pack" for about 2 s. The heading, bold, numbered list, table and code block format as
   they arrive, and the panel keeps the newest text in view. Look for flicker, jumps or text
   redrawn out of order.
4. **List:** press ↓ without clicking: the first row is highlighted. ↓/↑ move by one, and ↑
   on the first row stays there. Hold ↓ for a few seconds: the list follows without lag or
   blank rows.
5. **Scroll:** close the app and relaunch it in long-stream mode:
   `AIDM_STREAM_REPEAT=5 ./target/release/doc-packer`. The launch reply now streams for about
   11 s at the normal pace. While it streams, flick-scroll the list with the trackpad from top
   to bottom (`document_09999.pdf` is last) and back. Look for stutter, dropped frames or rows
   drawing late.
   - Record the display's refresh rate: 60 or 120 Hz, in System Settings → Displays. If
     there is no refresh-rate menu (e.g. a built-in 60 Hz MacBook screen), it's 60 Hz.
   - This is an eye check: it can show "smooth at N Hz", not 120 fps.
   - Optional: try `MTL_HUD_ENABLED=1 AIDM_STREAM_REPEAT=5 ./target/release/doc-packer`.
     On recent macOS this shows Metal's FPS overlay. It isn't confirmed to work with GPUI.
6. **Streaming under load:** still in long-stream mode, watch the panel while scrolling.
   Formatting stays correct and the newest text stays in view.
7. **⌘K and queued replies:** still in long-stream mode, click a row (or press ↓), then press
   ⌘K: the input box gets focus. Type `a` and press Enter: `a` appears as a quote, then a
   reply streams for about 11 s. Within those 11 s, type `b` and press Enter. The `b` quote
   and its reply appear only after the first reply ends, and formatting stays correct.
   Enter on an empty box does nothing.
8. Close the window: the app quits.

Result (owner, 2026-12-09): everything works and looks fine; exact fps and cold-start
numbers deferred to a follow-up (see Decision).

Write the results on issue #4:
- step 1: the `first frame` number after the reboot
- step 2: both `first frame` numbers for the copied binary
- the refresh rate
- whether scrolling and streaming were smooth or stuttered, and where
- whether ⌘K and the queued reply worked

These checks decided the go (see Decision).
