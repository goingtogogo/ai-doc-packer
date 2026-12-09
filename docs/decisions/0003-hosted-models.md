# 0003 — Hosted open-weight models behind a provider trait

Status: **Accepted** (provider capabilities to be confirmed in the week-1 spike)

## Context
The laptop can't run models good enough for classification, vision and tool use. The
budget is ≤ £20/month.

## Decision
Use hosted open-weight models through an OpenAI-compatible API (Nebius by default, any base
URL and key works) behind an `LlmProvider` trait, with separate roles: `classify`, `plan`,
`vision`.

## Consequences
- Document content is sent to the provider: the app says so on first run and in the status bar.
- A local provider (Ollama) can plug in later (stretch).
- **Week-1 spike:** confirm tool calling, JSON-schema structured output and image input on
  the chosen models, plus pricing, retention and EU region. If any is missing, adjust spec §7.
