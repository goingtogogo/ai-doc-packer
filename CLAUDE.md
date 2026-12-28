# ai-doc-packer — guide for agents

Native macOS desktop agent that finds, checks and assembles personal admin document packs
(UK visa, rental). **`docs/spec.md` is the source of truth**: read the sections your task
touches before changing anything. Decisions and their reasons live in `docs/decisions/`.

## Layout (target; see spec §8)

```
crates/core    all logic: index, extract, classify, packs, rules, planner, apply/undo,
               telemetry, and the Provider every model call goes through (rig, with
               mock and record/replay below it). No UI deps.
crates/cli     binary `docpack` (index | classify | pack | ask | apply | undo | dupes, all with --json)
crates/app     GPUI + gpui-component desktop app; thin layer over core. macOS only.
evals/         TypeScript golden set (live, owner only); calls `docpack ... --json`, sends runs to Braintrust
fixtures/      synthetic document generator (TS) + generated corpus
packs/         pack definitions (YAML)       prompts/  versioned prompt files
```

## Commands

Rust is pinned to stable by `rust-toolchain.toml`. Root commands build only `core` and
`cli` (`default-members`); the macOS-only `app` crate is `doc-packer` and must be built with `-p doc-packer`.

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test                      # add -p doc-packer-core or -p doc-packer-cli to stay in your area
cargo run -p doc-packer-cli      # runs `docpack` (no args: prints help; see docs/cli.md)
```
CI (`.github/workflows/ci.yml`, ubuntu-latest) runs the same three checks, with
`cargo test --locked`, on every PR and push to `main`. `app.yml` lints, builds and tests the app on macOS only
when app paths change.
`core-macos.yml` lints and tests `core` on macOS only when core, `packs/` or build files change.
Commits use the GitHub noreply address, never a personal one (one run covers every worktree):
`git config user.email "17799611+goingtogogo@users.noreply.github.com"`.
TypeScript: `fixtures/` and `evals/` each have `npm run typecheck` and `npm test` (CI runs
both). `npm run eval:golden -- --live` (evals/README.md) calls the live model: owner only.

## Rules that never bend

- **User files:** the agent, its tools and pack Apply copy only: never move, rename or
  delete. Only the user's own action in the file list may move, rename or paste a file, and
  only inside added folders (ADR 0009). Only the user may save a filled copy of a form, next
  to it (ADR 0010). Never overwrite (add a suffix on a clash). Every
  apply, move, rename and copy is logged; undo acts only on what was done, and only if the
  hash still matches.
- **Privacy:** read only folders the user added, and files the user drags in from Finder.
  Telemetry and traces carry metadata only: never document text, names, paths or filenames.
  API keys live in macOS Keychain, never in files, logs or tests.
  No test may reach the real key: app tests panic if they try, CLI tests use an empty service.
- **Money:** tests and CI never call a live model provider. Use the mock provider or
  `--replay evals/cassettes/`. Live eval runs are started by the owner only.
- **Data:** the repo holds synthetic documents only. Never commit real personal documents.
- **Rules are deterministic:** the model never overrides a rule check. Every rule takes an
  explicit `as_of` date; never read the clock inside rule code.
- **Numbers:** never write an eval number in docs or the README unless it is in `evals/results/`.
- **Clear UX, nothing invented:** build only what the owner asked for, the simplest way
  that works. No extra modes, labels, options or edge-case screens nobody asked for.
  Every message the user sees says in plain words what happened and what to do next;
  never internal terms (cassette, replay, http_4xx).
- **Security is checked end to end:** for any secret, check who can read it where it is
  stored (e.g. the Keychain item's access list), not only what our code does with it, and
  prove it with a real test (another program tries to read it and macOS must ask).

## Code style

- The owner is a Rust beginner–intermediate: prefer plain, readable code. No async in rules,
  no clever generics or macros where a function will do.
- Comments: at most 2 lines, and only to say why. Self-explanatory code gets no comment;
  if a short comment can't explain the code, rewrite the code.
- Use a well-known crate before writing your own helper (temp files, sizes, dates, text
  similarity, migrations, snapshots). Readability beats invention.
- Errors: `thiserror` in `core`, `anyhow` at binary edges. No `unwrap()` outside tests.
- Every new behaviour gets a test: unit tests in `core`, CLI integration tests on fixtures.
- Packs are data (YAML), not code. Prompts are files with a version id.

## How work flows (the "factory")

- Board: GitHub Issues on `goingtogogo/ai-doc-packer`.
  Labels `status:ready | in-progress | review | blocked`, `area:<crate>`, `type:spike`;
  milestones `Week 1`–`Week 5`.
- `goingtogogo/ai-doc-packer-dev` is the old, frozen archive. Never push, open PRs or file issues there.
- One issue = one branch `issue-<N>-<slug>` = one git worktree under
  `~/.herdr/worktrees/ai-doc-packer/`. Stay inside your issue's scope; if the work needs
  more, stop and report instead of widening it.
- PR bodies follow the `pr-description` skill (`.claude/skills/pr-description/SKILL.md`).
- Agents never merge, approve, force-push or push to `main`. The owner merges.
- Agent roles are herdr templates (`hc templates`): `lead`, `implementer`, `reviewer`.
