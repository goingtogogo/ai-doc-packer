# Spike: Nebius provider capabilities (go/no-go)

Issue #2 · ADR [0003](../decisions/0003-hosted-models.md) · spec §7, §9, §15 Q9

**Status: done. Verdict: GO with one model, `MiniMaxAI/MiniMax-M3.1-Flash`, for
`classify`, `plan` and `vision`** (section 4). **Superseded:** Nebius removed
that model, and then its replacement `MiniMaxAI/MiniMax-M3` on 2026-12-21. For the models
in use now, see [the model choice](../model-choice-2026-12.md).

The docs findings were read on 2026-12-09. The live results come from the owner's two runs
of `spikes/provider/probe.sh` that day: 26 calls, about $0.02 in total. The agent made no
live calls and never held the key.

Each run is one sample per check on one synthetic P60. It shows what each model **can** do,
not how accurately it does it. Accuracy comes from the eval suites (§10), not from this
spike.

## Summary

| question | answer | source |
|---|---|---|
| OpenAI-compatible API? | Yes. Base URL `https://api.tokenfactory.nebius.com/v1/` | docs |
| Tool calling | Works on both models tested, including a multi-turn round trip. MiniMax makes several tool calls at once. | live, runs 1–2 |
| JSON-schema output | Works on both models with the wrapped `{name, schema, strict}` shape. Thinking models need a large enough `max_tokens`, or thinking turned off. | live, runs 1–2 |
| Image input | A base64 `data:` URI works on both models. ~240–320 prompt tokens per 642×378 image. | live, runs 1–2 |
| Streaming usage | `usage` arrives in the last chunk; time to first byte ~0.45 s | live, run 1 |
| Thinking off | `chat_template_kwargs: {enable_thinking: false}` works on Qwen and is accepted without error by MiniMax | live, run 2 |
| One model for all three roles? | **Yes**: `MiniMaxAI/MiniMax-M3.1-Flash` | live, runs 1–2 |
| Pricing | MiniMax $0.15 / $0.60, Qwen $0.45 / $3.00 per 1M tokens in / out. `pricing.image` is 0 on every image model, so images are billed as prompt tokens. | catalogue |
| Retention | **Kept by default** (for speculative decoding, stored in Finland). Zero retention is opt-in. | legal guide |
| EU region | Public endpoints are "Global" and not pinned to a region. A fixed EU region needs a dedicated endpoint. | legal guide |
| **Go / no-go** | **GO, one model: MiniMax-M3.1-Flash.** The fallback chain's secondary is `Qwen/Qwen3.8-27B` with thinking off. | runs 1–2 |

## 1. Privacy finding (read this first)

Nebius's [legal quick guide](https://docs.tokenfactory.nebius.com/legal/legal-quick-guide)
says:

- **Zero data retention (ZDR) is opt-in, not the default.** Without it, Nebius keeps "your
  inputs and outputs to speed up inference using the Speculative Decoding technique". The
  retained data is stored in Finland (EU). ZDR is an organization-wide setting on the
  account profile page, and turning it on also turns off speculative decoding.
- Nebius states it does not use customer content to train or improve models.
- **Public (pay-per-token) endpoints have Region "Global".** Nebius says the processing
  location "can change at any time without prior notice". Only **dedicated endpoints**
  have a fixed region, committed in the DPA. Dedicated endpoints bill for reserved
  capacity, which is very unlikely to fit the ≤ £20/month budget (§15 Q6). Not priced in
  this spike.

What this means for us: our documents are passports, P60s and bank statements. Spec §7.2
already tells the user that document content goes to the provider, but it does not say
the provider may keep it.

**Proposals:**

1. The owner enables ZDR on the Nebius account **before** any real document is sent, and
   before the live probe if possible (the probe sends only the synthetic P60).
2. Update the first-run notice and the status bar text (ADR 0003, Consequences) to say:
   "Sent to Nebius (processing location may vary; not retained when zero data retention is
   on)". Also add a Settings note that ZDR must be on for the user's own key.
3. Record "no EU pinning on public endpoints" in ADR 0003 as an accepted risk, or revisit
   it if EU-only processing becomes a requirement.

## 2. API shapes (from the docs)

All of these are under `https://api.tokenfactory.nebius.com/v1/` with
`Authorization: Bearer <key>`. The docs do not mention `api.studio.nebius.com` (the old
AI Studio name), so we should not rely on it.

- **Model catalogue:** `GET /models?verbose=true` returns, per model, `context_length`,
  `architecture.modality` (for example `text->text`), `quantization`,
  `per_request_limits`, and `pricing` as **$ per token strings** (`prompt`,
  `completion`, `image`, `price_per_video_second`). The call is free. This is the
  machine-readable source for `pricing.toml` (§9).
  [docs](https://docs.tokenfactory.nebius.com/api-reference/examples/list-of-models)
- **Structured output:** `response_format: {"type": "json_schema", "json_schema": {"name",
  "schema", "strict": true}}`. `{"type": "json_object"}` also exists. The page's Python
  example passes the schema without the `name`/`schema` wrapper, so the docs are
  inconsistent. The probe uses the wrapped (OpenAI) shape. Model support is shown by a
  "JSON mode" tag on model cards; there is no list.
  [docs](https://docs.tokenfactory.nebius.com/ai-models-inference/json)
- **Tool calling:** this is the OpenAI shape. `tools: [{type: "function", function: {name,
  description, parameters}}]`, and results go back as `{role: "tool", tool_call_id, name,
  content}`. The page documents `tool_choice` `"auto"` and a named function. The OpenAPI
  spec also lists `"none"` and `"required"`. Parallel tool calls are not documented for
  chat completions. There is no model list.
  [docs](https://docs.tokenfactory.nebius.com/ai-models-inference/function-calling)
- **Vision:** `{"type": "image_url", "image_url": {"url": ...}}`, where the URL is an image
  URL or base64. A `data:image/png;base64,...` URI is not shown explicitly; the probe tests
  it. The docs give no per-image size limit and no image pricing rule. The only stated
  limit is a 128 MiB request body (HTTP 413).
  [docs](https://docs.tokenfactory.nebius.com/api-reference/examples/vision-capabilities)
- **Streaming usage:** the OpenAPI spec describes `stream_options: {"include_usage": true}`
  as sending usage "with the last chunk".
  [openapi.json](https://api.tokenfactory.nebius.com/openapi.json)

The docs do **not** say which models support each feature. That is why the probe tests it
live.

## 3. Candidate models

Model availability changes fast; the Agno docs show a Qwen3 model retired in November 2025.
So the probe reads the live catalogue rather than trusting a list.

The first candidate, `Qwen/Qwen3.8-27B`, came from third-party listings. Run 1 confirmed it
is in the live catalogue at $0.45 / $3.00 per 1M tokens. The probe's auto-pick added
`MiniMaxAI/MiniMax-M3.1-Flash`, the cheapest priced image-in, text-out model in the
catalogue at the time.

The live catalogue on 2026-12-09 had 25 models. These 11 take images and output text
($ per 1M tokens in / out; `pricing.image` = 0 for all; context 1,048,576 unless noted):

| model | in | out |
|---|---|---|
| `MiniMaxAI/MiniMax-M3.1-Flash` (tested) | 0.15 | 0.60 |
| `zai-org/GLM-5.3-Flash` | 0.15 | 0.50 |
| `deepseek-ai/DeepSeek-V4.1-Flash-1017` | 0.30 | 1.20 |
| `nvidia/Nemotron-3.5-Super-VL` | 0.30 | 0.90 |
| `thinkingmachines/Inkling-2-Small` | 0.30 | 1.00 |
| `Qwen/Qwen3.8-27B` (tested; context 1,000,000) | 0.45 | 3.00 |
| `deepseek-ai/DeepSeek-V4.1-Flash-1017-fast` | 0.60 | 2.40 |
| `meta-models/muse-spark-open` | 1.25 | 4.25 |
| `zai-org/GLM-5.4` | 1.40 | 4.40 |
| `moonshotai/Kimi-K3.1-Pro` | 2.00 | 10.00 |
| `moonshotai/Kimi-K3` | 3.00 | 15.00 |

Both tested models are served `fp4`-quantised. `zai-org/GLM-5.3-Flash` costs about the same
as MiniMax and is untested. It is the next candidate if MiniMax regresses or is retired.

## 4. Go/no-go criteria

The aim is as few models as possible (issue #2). Roles `classify`, `plan` and `vision` stay
separate config keys, even when they point to the same model.

| outcome | condition (from the probe summary line) |
|---|---|
| **GO, one model** | One model passes `tools`, `roundtrip`, `json_schema`, `image` **and** `image+schema`. Point all three roles at it. |
| **GO, two models** | No model passes everything, but a text model passes `tools`, `roundtrip` and `json_schema` (→ `classify`, `plan`), and a vision model passes `image` and `image+schema` (→ `vision`). If the vision model only passes `image`, it transcribes and the text model classifies the transcript (one extra call per scanned document). |
| **NO-GO** | No model passes `json_schema` or `tools` reliably, or no model reads the image. Then we revisit ADR 0003 (another OpenAI-compatible host behind the same trait). |

Failing `stream` alone is **not** a blocker. We can measure latency without streaming.
TTFT (§9) would then be recorded as null, and `usage` must still appear on non-streamed
responses.

A `json_schema` FAIL that shows `finish=length` with `reasoning=yes` is not a real failure:
the model spent its tokens thinking. Before ruling that model out, rerun the check with
thinking turned off or with a larger `max_tokens`.

### Final verdict: GO, one model

**`MiniMaxAI/MiniMax-M3.1-Flash` for `classify`, `plan` and `vision`.** The three roles
stay separate config keys that all point at this model.

- It passed every check across the two runs: tools, the round trip with 2 parallel tool
  calls answered, `json_schema`, image, `image+schema` and streaming usage.
- It is the cheapest model we tested: ~$0.0001–0.0002 per `image+schema` call (run 1:
  546 tokens in / 67 out; run 2: 533 / 149).
- Run 1's `roundtrip` FAIL was a probe bug, fixed before run 2. The probe answered only
  the first of MiniMax's parallel tool calls.

**Secondary for the fallback chain: `Qwen/Qwen3.8-27B` with thinking off.** The data
supports it:

- With `--no-think` it passed `json_schema`, image and `image+schema`. In run 1 it
  already passed tools and the round trip.
- Turning thinking off cut Qwen's output tokens about 13× on `json_schema`
  (2842 → 223), about 6× on image (474 → 79), and about 3× on `image+schema`
  (493 in run 1 → 154). With thinking on, a single text `json_schema` call cost ~$0.0086.
  With thinking off, an `image+schema` call costs ~$0.0006, about 3–5× MiniMax. That is
  fine for a step that runs only when the primary fails.
- It is a different model family from MiniMax, so it covers model-specific failures
  (bad JSON, a refusal, a retired model). It does **not** cover a Nebius outage, because
  both models are on the same provider. The heuristic classifier (level 3) still covers
  that.

Run 1's two Qwen FAILs (`json_schema` and image, `finish=length` with `reasoning=yes`) were
budget problems, not missing capabilities. Run 2 passed both checks with a larger
`max_tokens`, and again with thinking off.

## 5. Live results

### Run 1: 2026-12-09, 13 calls, ~$0.007 in total

Condensed by the owner. It contains no key and no personal data.

```
== Nebius probe  base=https://api.tokenfactory.nebius.com/v1  2026-12-09T19:25Z
Catalogue (image-in, text-out; $ per 1M in/out; image=0 for all): deepseek-ai/DeepSeek-V4.1-Flash-1017 0.3/1.2; deepseek-ai/DeepSeek-V4.1-Flash-1017-fast 0.6/2.4; meta-models/muse-spark-open 1.25/4.25; MiniMaxAI/MiniMax-M3.1-Flash 0.15/0.6; moonshotai/Kimi-K3 3/15; moonshotai/Kimi-K3.1-Pro 2/10; nvidia/Nemotron-3.5-Super-VL 0.3/0.9; Qwen/Qwen3.8-27B 0.45/3 (ctx 1000000); thinkingmachines/Inkling-2-Small 0.3/1; zai-org/GLM-5.3-Flash 0.15/0.5; zai-org/GLM-5.4 1.4/4.4. Contexts 1048576 unless noted. 25 models in total.

== Qwen/Qwen3.8-27B  quant=fp4
  PASS  tools              search_index({"person": "Alex Example", "doc_types": ["P60"]})  in=919 out=44 finish=tool_calls
  PASS  tool-roundtrip     next call: get_document  in=1017 out=28
  FAIL  json_schema        not JSON:   in=189 out=800 finish=length reasoning=yes
  FAIL  image              " "  in=301 out=200 finish=length reasoning=yes
  PASS  image+json_schema  doc_type=p60 conf=0.98 issuer=HMRC period_end=2025-04-05  in=331 out=493 finish=stop reasoning=yes
  PASS  stream             chunks=18 ttfb=0.445s usage in=59 out=60
  INFO  image-tokens ~242 for sample-p60.png (642x378); run-cost in=2816 out=1625 images=2 ~$0.0061

== MiniMaxAI/MiniMax-M3.1-Flash  quant=fp4
  PASS  tools              search_index({"text": "P60"})  in=738 out=62
  FAIL  tool-roundtrip     http=400 Tool calls ['call_e30c685f6c1b4683a0cbbc52'] have no tool message answering them.
  PASS  json_schema        doc_type=p60 conf=0.95 issuer=Example Ltd period_end=2025-04-05  in=301 out=158 finish=stop
  PASS  image              "This is a synthetic (not real) HMRC P60 End of Year Certificate for the 2024–2025 tax year..."  in=522 out=143 reasoning=yes
  PASS  image+json_schema  doc_type=p60 conf=0.95 issuer=HMRC period_end=2025-04-05  in=546 out=67
  PASS  stream             chunks=23 ttfb=0.461s usage in=198 out=60
  INFO  image-tokens ~324; run-cost in=2305 out=490 images=2 ~$0.0006

Summary (13 live calls): Qwen tools=PASS roundtrip=PASS json_schema=FAIL image=FAIL image+schema=PASS stream_usage=PASS
MiniMax tools=PASS roundtrip=FAIL json_schema=PASS image=PASS image+schema=PASS stream_usage=PASS
```

Before this run, two 401s came from a key truncated by the interactive `security -w`
prompt. The README now stores the key from the clipboard with a length check, and the
probe warns about short keys.

### Run 2: 2026-12-09, 13 calls, ~$0.013 in total

These are the three commands from the run-1 follow-up, all with `--only`. Condensed by the
owner. It contains no key and no personal data. The catalogue was unchanged from run 1.

```
Run 2, 2026-12-09T19:30Z, base https://api.tokenfactory.nebius.com/v1 (catalogue unchanged from run 1)

A) --only roundtrip MiniMaxAI/MiniMax-M3.1-Flash
  PASS tools          search_index({"text": "P60"})  in=738 out=61 finish=tool_calls
  PASS tool-roundtrip answered 2 call(s); next call: get_document  in=884 out=145 finish=tool_calls reasoning=yes
  run-cost in=1622 out=206 ~$0.0004   (3 live calls)

B) --only json_schema,image Qwen/Qwen3.8-27B   (thinking on, larger max_tokens)
  PASS json_schema doc_type=p60 conf=0.98 issuer=Example Ltd period_end=2025-04-05  in=189 out=2842 finish=stop reasoning=yes
  PASS image       "This is a synthetic (explicitly marked "not a real document") HMRC P60 ..."  in=301 out=474 finish=stop reasoning=yes
  run-cost in=490 out=3316 images=1 ~$0.0102   (3 live calls)

C) --no-think --only json_schema,image,image+schema Qwen/Qwen3.8-27B MiniMaxAI/MiniMax-M3.1-Flash
  Qwen:    PASS json_schema (p60 0.98 HMRC 2025-04-05) in=153 out=223 | PASS image in=261 out=79 | PASS image+json_schema (p60 0.95 HMRC) in=295 out=154 | ~$0.0017
  MiniMax: PASS json_schema (p60 0.95 Example Ltd 2025-04-05) in=288 out=158 | PASS image in=509 out=68 | PASS image+json_schema (p60 0.95 HMRC) in=533 out=149 | ~$0.0004
  (7 live calls)
Total run 2: 13 live calls, about $0.013.
```

### Capability matrix (final)

This shows the best result across both runs. Run 1's FAILs were probe problems, so the
cell names the run that tested each check properly.

| model | tools | roundtrip | json_schema | image | image+schema | stream usage | thinking off | $/1M in | $/1M out | ~tokens per image |
|---|---|---|---|---|---|---|---|---|---|---|
| `MiniMaxAI/MiniMax-M3.1-Flash` | PASS (1, 2) | PASS (2; 2 parallel calls) | PASS (1, 2) | PASS (1, 2) | PASS (1, 2) | PASS (1) | accepted (2) | 0.15 | 0.60 | ~324 |
| `Qwen/Qwen3.8-27B` | PASS (1) | PASS (1) | PASS (2; needs thinking off or `max_tokens` ≥ ~3000) | PASS (2) | PASS (1, 2) | PASS (1) | works (2) | 0.45 | 3.00 | ~242 |

MiniMax accepted `enable_thinking: false` without an error. With one sample its effect is
unclear: output tokens fell on image (143 → 68) but rose on `image+schema` (67 → 149).
MiniMax did not need the switch to pass, so this does not affect the verdict.

### Cost

Cost of one `image+schema` classify call, from the probe's token counts (one sample, a small
image, a short prompt). Real documents with the real prompt will cost more, and §10's evals
will measure it:

| model | tokens in / out | cost per document | per 1,000 documents |
|---|---|---|---|
| MiniMax (run 1) | 546 / 67 | ~$0.00012 | ~$0.12 |
| MiniMax (run 2, `--no-think`) | 533 / 149 | ~$0.00017 | ~$0.17 |
| Qwen, thinking off (run 2) | 295 / 154 | ~$0.0006 | ~$0.60 |
| Qwen, thinking on (run 1) | 331 / 493 | ~$0.0016 | ~$1.60 |

All are far below the ≤ £20/month budget (§15 Q6) at the scale of personal admin.

**Cost of the spike:** run 1 ~$0.0067 (13 calls) + run 2 ~$0.013 (13 calls) = **about
$0.02** for 26 calls. 4 of the 26 were free catalogue calls.

Before run 1, two 401s came from a key truncated by the interactive `security -w`
prompt. The README now stores the key from the clipboard with a length check, and the
probe warns about short keys.

### Observations for week 2

None of these is a capability gap; they are design inputs.

- **Parallel tool calls.** MiniMax answers with several tool calls in one turn. The §7.4
  planner loop must send one `role: tool` message for every `tool_call_id`, or the API
  returns 400. It should also count its 8-step limit per model turn.
- **Tool arguments are loose.** Qwen sent `doc_types: ["P60"]` (upper case). The
  `search_index` tool definition should carry the §7.3 `doc_type` enum, and the Rust side
  should normalise case.
- **"Issuer" is an extraction ambiguity for the classify prompt.** For the same synthetic P60:
  - Text-only calls named the **employer** (`Example Ltd`) in 3 of 4 cases: MiniMax in
    runs 1 and 2, and Qwen with thinking on. Qwen with thinking off said `HMRC`.
  - All 4 `image+schema` calls said **`HMRC`**, which is printed at the top of the image.

  P60s are issued by the employer on an HMRC form, so both readings are defensible. The
  classify prompt must define `issuer` per document type, and the evals should check it.
- **Thinking costs tokens.** With thinking on, Qwen's text `json_schema` call used 2842
  output tokens. Provider config needs per-role extra request fields (here
  `chat_template_kwargs`) and a per-role `max_tokens`.

## 6. Proposed spec §7 changes

These are proposals for the owner. This PR does not edit `spec.md`.

1. **Providers (§7):** add "roles may point at the same model; the default config uses one
   model for all three roles, `MiniMaxAI/MiniMax-M3.1-Flash`". Base URL default:
   `https://api.tokenfactory.nebius.com/v1`. Per-role config gets `max_tokens` and optional
   extra request fields (for example `chat_template_kwargs: {enable_thinking: false}`).
   The planner loop answers every tool call in a turn (parallel tool calls).
2. **Fallback chain (§7):** keep the four levels and `fallback_level` 0–3. Name the
   secondary model:

   > primary (`MiniMax-M3.1-Flash`, timeout 20 s) → 1 retry with backoff → **secondary
   > model (`Qwen/Qwen3.8-27B`, thinking off)** → heuristic classifier.

   "Smaller" becomes "different": Qwen is not smaller, but it is a different model family,
   so it covers failures specific to one model. Both are on Nebius, so a provider outage
   falls through to the heuristic classifier. The relaxed retry (`json_object` plus serde)
   is kept as an idea only. Strict json_schema never produced invalid JSON in these runs
   when the model had enough budget.
3. **Privacy (§11, ADR 0003):** add the ZDR proposals from section 1.
4. **Pricing (§9):** build `pricing.toml` from `GET /models?verbose=true`; the prices there
   are $ per token. The runs confirmed `pricing.image` = 0 for every image model, so images
   are billed as prompt tokens (~240–320 for a 642×378 image). Keep an `image` field in
   `pricing.toml` anyway, in case that changes.
5. **Classify (§7.3):** strict json_schema worked whenever the model had enough output
   budget, so keep "invalid JSON → one repair retry" only as a safety net. Treat
   `finish_reason=length` as its own `error_kind` in the trace (§9), not as
   `invalid_json`, so budget problems show up as budget problems.
6. **Classify prompt (§7.3, week 2):** define `issuer` per document type (for a P60: the
   employer), and add an eval case for it (see section 5).
7. **ADR 0003:** change its status to "Accepted, capabilities confirmed by spike #2" and
   link this doc.

## Sources

Read 2026-12-09:

- Nebius Token Factory docs: [structured output](https://docs.tokenfactory.nebius.com/ai-models-inference/json),
  [function calling](https://docs.tokenfactory.nebius.com/ai-models-inference/function-calling),
  [vision](https://docs.tokenfactory.nebius.com/api-reference/examples/vision-capabilities),
  [list of models](https://docs.tokenfactory.nebius.com/api-reference/examples/list-of-models),
  [legal quick guide](https://docs.tokenfactory.nebius.com/legal/legal-quick-guide),
  [OpenAPI spec](https://api.tokenfactory.nebius.com/openapi.json).
- Third-party sources, unverified: [OpenRouter Nebius provider page](https://openrouter.ai/provider/nebius),
  [Agno Nebius example](https://docs.agno.com/examples/models/nebius/structured-output).

## Addendum, 2026-12-10: MiniMax-M3.1-Flash removed, MiniMax-M3 chosen

The live go/no-go for #113 failed. With `AIDM_SHOW_PROVIDER_ERRORS=1`, Nebius answered
404 "The model MiniMaxAI/MiniMax-M3.1-Flash does not exist": the model had been removed.

The owner probed `MiniMaxAI/MiniMax-M3` with `spikes/provider/probe.sh` the same day:

| Check | Result |
|---|---|
| tools, roundtrip, json_schema, image, image+schema, stream | PASS |
| Price, $ per 1M tokens in / out | 0.30 / 1.20; `image` = 0 |

The catalogue lists M3's modality as text→text, yet the image calls pass. If image input
stops working, check the catalogue first.

Owner decision: `classify`, `plan` and `vision` all use `MiniMaxAI/MiniMax-M3`. The
secondary stays `Qwen/Qwen3.8-27B` with thinking off. `pricing.toml` holds the new price.

## Addendum, 2026-12-25: MiniMax-M3 removed too

Nebius removed `MiniMaxAI/MiniMax-M3` on 21 December. The defaults are now
`deepseek-ai/DeepSeek-V4.1-Flash-1017`, with `nvidia/Nemotron-3.5-Super-VL` as the secondary:
see [the model choice](../model-choice-2026-12.md).
