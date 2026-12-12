# 0006 — GitHub Issues + herdr agents as the delivery process

Status: **Accepted** (2026-12-09). Replaces the earlier Linear plan (pre-spec notes, kept outside the repo).

## Context
Work is done by Claude Code agents running in herdr-app, coordinated by a lead agent, with
the owner reviewing and merging. A board is needed that agents can read and update.

## Decision
- Board: GitHub Issues + labels + milestones, driven with `gh`. `Fixes #N` closes issues on merge.
- Agents: herdr templates `lead`, `implementer`, `reviewer`; one git worktree per issue.
- Implementers run on the laptop for now: a 2 vCPU / 4 GB VPS was judged too small for
  parallel Rust builds.
- The owner merges every PR; agents never merge or approve.

## Consequences
- No extra service or account; works with the tools already installed.
- No Linear-style board UI yet: a herdr board mod listing issues may follow.
- Parallel worktrees each have their own `target/`: watch disk use.
