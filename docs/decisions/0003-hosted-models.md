# 0003 — Hosted open-weight models behind a provider trait

Status: **Accepted**, capabilities confirmed by spike #2 ([provider.md](../spikes/provider.md))

## Context
The laptop can't run models good enough for classification, vision and tool use. The
budget is ≤ £20/month.

## Decision
Use hosted open-weight models through an OpenAI-compatible API (Nebius by default, any base
URL and key works) behind an `LlmProvider` trait, with separate roles: `classify`, `plan`,
`vision`.

## Consequences
- Document content is sent to the provider: the app says so on first run and in the status
  bar, as "Sent to Nebius (processing location may vary; not retained when zero data
  retention is on)". Settings tells users with their own key to turn on ZDR.
- Nebius keeps inputs and outputs by default; zero data retention (ZDR) is opt-in per
  account. The owner turns it on before any real document is sent.
- Public Nebius endpoints are not pinned to the EU (Region "Global"); only dedicated
  endpoints are, and they don't fit the budget. Accepted risk; revisit if EU-only processing
  becomes a requirement.
- A local model can be chosen in Settings since [0011](0011-model-on-this-mac.md).
- **Week-1 spike (done, #2):** GO with one model, `MiniMaxAI/MiniMax-M3.1-Flash`, for all
  three roles; `Qwen/Qwen3.8-27B` (thinking off) is the fallback secondary. Spec §7, §9 and
  §11 carry the results.
- **Default since December 2026 (#120):** Nebius removed the MiniMax models, so all three
  roles use `deepseek-ai/DeepSeek-V4.1-Flash-1017`, with `nvidia/Nemotron-3.5-Super-VL` as the
  fallback secondary ([model choice](../model-choice-2026-12.md)).
