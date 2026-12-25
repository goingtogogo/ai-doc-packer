# Choosing a replacement for MiniMax-M3 (December 2026)

Issue [#122](https://github.com/goingtogogo/ai-doc-packer/issues/122), follow-up to
[#120](https://github.com/goingtogogo/ai-doc-packer/issues/120).
**Status: recommendation. The default model has not changed; the owner decides.**

## Short version

- **Use one model for everything: `deepseek-ai/DeepSeek-V4.1-Flash-1017`,** with "thinking"
  turned off for reading scans and a 60 second limit there instead of 20.
- **Backup: `nvidia/Nemotron-3.5-Super-VL`.** It looks the least likely to go in the next
  removal batch, and it read 11 of 12 images in our run.
- **Not proven yet:** DeepSeek timed out on 7 of 12 images, so its perfect pack score came
  with those files unread. The likely cause is that it "thinks" too long, which we can turn
  off, but we have not tested it reading images that way. The [test plan](#test-plan) should
  cost about $0.30.
- **Main risk:** DeepSeek's model names are short-lived on Nebius. Expect to move to the next
  version within a few months.

## Why we had to choose

Nebius removed our default model, `MiniMaxAI/MiniMax-M3`, on 21 December 2026. It served all
three roles (agent, classify, vision), so live chat stopped working with HTTP 404.

This is a pattern. Nebius published four removal notices in 2026:

| date | what the notice says | effect on us |
|---|---|---|
| [22 June](https://docs.tokenfactory.nebius.com/june-2026-deprecation-notice.md) | 11 models removed | none |
| [31 August](https://docs.tokenfactory.nebius.com/august-2026-deprecation-notice.md) | 10 models removed | names MiniMax-M3 as the replacement for three of them |
| [9 November](https://docs.tokenfactory.nebius.com/november-2026-deprecation-notice.md) | 9 models removed | names DeepSeek-V4.1-Flash-1017 as the replacement for two older DeepSeek Flash models |
| [21 December](https://docs.tokenfactory.nebius.com/model-deprecations-december-2026.md) | 7 models removed | MiniMax-M3 is one; Nemotron-3.5-Super-VL is its named replacement |

Each notice says requests to a removed model are not rerouted: the calls just fail. A model
Nebius recommended in August was gone in December. Our first choice, MiniMax-M3.1-Flash,
had [disappeared by 10 December](spikes/provider.md) and is in none of the four notices.
Any model picked here may need replacing within months.

## Candidates

Both take text and images, support tool calling and structured output, and are pay per token.

| model | $ per 1M tokens in / out | why |
|---|---|---|
| MiniMax-M3 (removed) | 0.30 / 1.20 | the baseline |
| [nvidia/Nemotron-3.5-Super-VL](https://nebius.com/models/nvidia/Nemotron-3.5-Super-VL) | 0.30 / 0.90 | named by Nebius as the replacement |
| [deepseek-ai/DeepSeek-V4.1-Flash-1017](https://nebius.com/models/deepseek-ai/DeepSeek-V4.1-Flash-1017) | 0.30 / 1.20 | same price as MiniMax-M3 |

## Method

- The [golden set](../evals/README.md): 23 cases on synthetic documents, run live through the
  `docpack` command line. Each agent case ran 3 times. Each classify case ran once.
- One run per candidate on 25 December 2026, with the candidate in all three roles. The
  20 second timeout and the 4,000 token limit stayed at their defaults, with no tuning.
- The baseline is the last MiniMax-M3 run, from 13 December. The cases' questions and expected
  answers, the documents and the prompts are the same. The code that reads, classifies and
  picks files was tidied in between, with no change meant to affect results. MiniMax-M3 can't
  be run again to confirm that.
- The results file did not hold latency, so we added it before these runs. MiniMax-M3 has no
  latency numbers.

## Results

Pass rate is the mean over cases, with passed runs / all runs in brackets.

| case type | cases | MiniMax-M3 | Nemotron | DeepSeek |
|---|---|---|---|---|
| classify | 7 | 1.00 (7/7) | 0.86 (6/7) | 0.71 (5/7) |
| ask | 8 | 0.83 (20/24) | 0.75 (18/24) | 1.00 (24/24) |
| refuse | 2 | 1.00 (6/6) | 1.00 (6/6) | 1.00 (6/6) |
| pack | 6 | 0.89 (16/18) | 0.67 (12/18) | 1.00 (18/18) |
| **all** | 23 | **0.91** (49/55) | **0.78** (42/55) | **0.91** (53/55) |

| cost of the whole run | MiniMax-M3 | Nemotron | DeepSeek |
|---|---|---|---|
| ask, refuse and pack cases | $0.164 | $0.294 | $0.172 |
| reading and classifying the files | $0.033 | $0.098 | $0.037 |
| **total** | **$0.197** | **$0.392** | **$0.209** |

Calls that time out return no token count, so DeepSeek's cost leaves out its 7 timeouts.
The 7 unread files were also never classified (48 classify calls against Nemotron's 54), so
DeepSeek did less work for its $0.209.

| latency, median (slowest) | MiniMax-M3 | Nemotron | DeepSeek |
|---|---|---|---|
| one question (ask) | not recorded | 2.5 s (5.9 s) | 4.6 s (8.7 s) |
| one pack | not recorded | 13.1 s (28.6 s) | 19.3 s (51.2 s) |
| classify call | not recorded | 2.9 s (6.6 s) | 3.1 s (10.0 s) |
| agent model call | not recorded | 1.4 s (9.2 s) | 3.0 s (20.2 s) |
| image call that succeeded | not recorded | 5.0 s (5.7 s) | 14.5 s (18.9 s) |
| image calls that failed | not recorded | 1 of 12 (hit the token limit) | 7 of 12 (timed out) |

No call went to the fallback model (Qwen), so no other model's answers are mixed in. The
rules-only picker, which uses no model, made three of Nemotron's packs. Those count as fails.

## What went wrong

**Nemotron**

- It gave the wrong employer for one P60 in all 3 runs.
- Six of its 18 pack runs failed. In three it picked the wrong file: twice a scanned copy of a
  payslip in place of another month's, once a photo in place of the driving licence PDF.
- In the other three the rules-only picker made the pack. Three of its agent calls hit the
  token limit, which is the likely cause. A higher limit might help; we did not test it.

**DeepSeek**

- 7 of 12 image calls passed the 20 second limit. An image call has no retry and no fallback,
  so those files stay unclassified and the agent can't use them. This is why the bank
  statement photo case failed.
- **This may flatter its pack score.** Every wrong file the other two models put in a pack was
  a scan or a photo. If DeepSeek could not read those files, it could not pick them. The
  results file does not say which files timed out, so we can't tell.
- Its slowest agent call took 20.2 s. That is allowed: for the agent, the 20 second limit
  applies to silence in the reply, not to the whole call. For images it covers the whole call.

**Both** missed the end date on the P45, which MiniMax-M3 read correctly.

## How far to trust this

- One run per model and 3 tries per agent case is a small sample. A gap of one or two runs in
  a row of the table can be chance.
- The pack gap (12/18 against 18/18) mixes three things: wrong picks, Nemotron's token limit
  and scans DeepSeek may not have seen. The ask gap (18/24 against 24/24) is better evidence.
- Classify has 7 cases with one try each, so one file moves the score by 0.14.
- The documents are synthetic. Real ones may be harder.

## Can DeepSeek do everything?

Probably yes. It was the best at questions and packs, it accepts images, and published tests
put its document reading close to the other candidates. The timeouts have a likely cause that
we can fix:

| possible cause | finding |
|---|---|
| Image size | **Unlikely.** We send scanned PDF pages at 150 dpi (1240 × 1754 pixels for A4) and image files at full size. DeepSeek shrinks any image to [at most 1,024 tokens](https://huggingface.co/deepseek-ai/DeepSeek-V4.1-Flash-1017/blob/main/config.json), so a bigger image does not mean much more work. |
| Thinking | **Most likely.** The [vLLM guide](https://recipes.vllm.ai/deepseek-ai/DeepSeek-V4.1-Flash) for this model says thinking is on unless you turn it off, and we send no setting. The pages themselves are short: MiniMax-M3 needed only 143 to 494 tokens for each of these 12 images ([recorded replies](../evals/cassettes/v1)). At the measured speed below that is under 4 seconds, so the text alone can't fill 20 seconds. |
| Our timeout | **Part of it.** We allow a reply of 4,000 tokens, thinking included, but only 20 seconds for an image. Artificial Analysis now measures this model on Nebius at [about 130 tokens per second](https://artificialanalysis.ai/models/deepseek-v4-1-flash-1017/providers), so a full reply needs about 31 seconds. |
| Nebius being slow or busy | **Possible.** Nebius advertises [738 tokens per second](https://nebius.com/models/deepseek-ai/DeepSeek-V4.1-Flash-1017). An older Artificial Analysis snapshot showed 437, so speed varies a lot. It also shows 5.1% of calls failing on Nebius, though all 133 agent calls in our run succeeded. |

Our results file does not split thinking from waiting at Nebius, so this is an inference. If
waiting is the cause, turning thinking off will not fix it, and the longer limit has to. Nebius's
[vision page](https://docs.tokenfactory.nebius.com/api-reference/examples/vision-capabilities)
gives no image size or time limits. Its [API description](https://api.tokenfactory.nebius.com/openapi.json)
accepts `reasoning_effort: "none"`, which our `provider.toml` can already send:

```toml
[vision]
model = "deepseek-ai/DeepSeek-V4.1-Flash-1017"
timeout_secs = 60

[vision.extra]
reasoning_effort = "none"
```

One limit to know: an A4 page at 150 dpi is slightly over DeepSeek's image cap, so it is shrunk
by about 9% per side. Large phone photos shrink more. Very small print could suffer.

## Image models on Nebius today

Nebius's [catalogue](https://nebius.com/token-factory/models) lists 17 models on 25 December
2026, and these 10 accept images. All have about 1M tokens of context, tool calling and
structured output. Speed is in tokens per second: Nebius's own figure, then the one measured
by [Artificial Analysis](https://artificialanalysis.ai/providers/nebius) on Nebius.

| model | $ per 1M in / out | speed: Nebius / measured |
|---|---|---|
| zai-org/GLM-5.3-Flash | 0.15 / 0.50 | 349 / 122 |
| nvidia/Nemotron-3.5-Super-VL | 0.30 / 0.90 | 282 / 352 |
| thinkingmachines/Inkling-2-Small | 0.30 / 1.00 | 130 / 119 |
| deepseek-ai/DeepSeek-V4.1-Flash-1017 | 0.30 / 1.20 | 738 / 130 |
| Qwen/Qwen3.8-27B | 0.45 / 3.00 | 218 / 404 |
| deepseek-ai/DeepSeek-V4.1-Flash-1017-fast | 0.60 / 2.40 | 827 / 358 |
| meta-models/muse-spark-open | 1.25 / 4.25 | 143 / 168 |
| zai-org/GLM-5.4 | 1.40 / 4.40 | 25 / 186 |
| moonshotai/Kimi-K3.1-Pro | 2.00 / 10.00 | 195 / 193 |
| moonshotai/Kimi-K3 | 3.00 / 15.00 | 265 / 164 |

### How well do they read documents?

Public scores come from the model makers, usually with thinking at maximum. Compare numbers
within a column only; each column is a different test.

| model | [OmniDocBench 1.6](https://huggingface.co/thinkingmachines/Inkling-2-Small) (page to text) | [OCRBench v2, English](https://huggingface.co/nvidia/NVIDIA-Nemotron-3.5-Super-VL-120B-A12B-BF16) |
|---|---|---|
| Kimi-K3 | 95.2 | |
| Inkling-2-Small | 94.6 | |
| Muse Spark Open | 93.8 | |
| GLM-5.3-Flash | 92.3 | 61.8 |
| DeepSeek-V4.1-Flash-1017 | 91.9 | |
| Nemotron-3.5-Super-VL | | 68.1 |

- The first column was published by the maker of Inkling, the second by NVIDIA. Each has a
  reason to pick tests that suit its own model.
- MiniMax-M3.1-Flash, our first choice, scored 92.0 in the first test, level with DeepSeek.
- [Qwen3.8-27B](https://huggingface.co/Qwen/Qwen3.8-27B) reports 91.1 on the older
  OmniDocBench 1.5, which can't be compared with 1.6.
- The [base version of DeepSeek-V4.1-Flash](https://huggingface.co/deepseek-ai/DeepSeek-V4.1-Flash)
  scored 95.6 on DocVQA (questions about a document).
- We found no document score for GLM-5.4 or Kimi-K3.1-Pro, and no score for any of these
  models with thinking off.

The scores are close enough that speed, price and our own tests should decide.

## Which models might Nebius remove next?

None of the 17 current models is marked as deprecated in the data behind Nebius's pages.
"Listed since" is the creation date in that data, which may differ slightly from the day a
model went live.

**Being named as a replacement protects very little.** The August notice named five
replacements. Four of them, MiniMax-M3 included, were gone by 21 December. So the ranking
below looks mostly at how long earlier versions lasted and whether a newer one already exists.
"Removed" counts the maker's models in the four 2026 notices.

| risk | model | listed since | removed | why |
|---|---|---|---|---|
| **low, for the next batch only** | Nemotron-3.5-Super-VL | 12 Oct | 6 | Newest of its line, and the December notice has just moved users of three models onto it. Its predecessor, Nemotron-3-Super, was named in August and removed in December. |
| medium | GLM-5.3-Flash | 16 Sep | 3 | Named in December, but GLM-5.4 has just arrived. |
| medium | Qwen3.8-27B | 3 Sep | 8 | Named in November. No newer Qwen is listed, but this maker has lost the most models. |
| medium | Kimi-K3 | 27 Jul | 4 | Named in November, but Kimi-K3.1-Pro now sits beside it. |
| medium | Kimi-K3.1-Pro, GLM-5.4 | 4 Nov, 15 Dec | 4, 3 | Newest of their lines, but both lines are replaced often. |
| medium | Inkling-2-Small, Muse Spark Open | 5 Nov, 9 Oct | 0 | No history on Nebius to judge by, and never named in a notice. |
| **high** | DeepSeek-V4.1-Flash-1017 and its `-fast` version | 22 Oct, 21 Nov | 6 | A dated snapshot. The two Flash versions before it lasted 60 and 101 days at most. |

DeepSeek's Flash models on Nebius:

| model | what happened |
|---|---|
| V4-Flash | removed 31 August, replaced by V4-Flash-0731 |
| V4-Flash-0731 | removed 9 November, so it lasted 101 days at most |
| V4.1-Flash | [published 10 September](https://huggingface.co/deepseek-ai/DeepSeek-V4.1-Flash), removed 9 November: 60 days at most |
| V4.1-Flash-1017 | the named replacement for both. Listed for 64 days so far |

No model here is safe for a year. The gaps between batches were 70, 70 and 42 days, so the next
one could come in February or March 2027.

DeepSeek's high risk is acceptable because Nebius has named a newer DeepSeek Flash each time.
Moving means a new default name, a price entry, probably new recorded replies for the tests, a
golden run ($0.21 last time) and a new build. Until that is done chat stops working, because
only classify has an automatic fallback. That is why the monthly check matters.

## Recommendation

1. **Main model for all three roles:** DeepSeek-V4.1-Flash-1017, with the vision settings above.
2. **Backup:** Nemotron-3.5-Super-VL. Use it as the automatic fallback for classify in place of
   Qwen3.8-27B, and switch to it by hand if DeepSeek is removed. It also costs less than Qwen.
   Its pack results were weaker, so it is a stopgap.
3. **If DeepSeek fails the image test:** keep it for agent and classify, and use Nemotron for vision.
4. **Check Nebius's notices monthly.** They are linked in the table above.

We did not choose Nemotron alone, even though it is safer from removal, because it passed 42 of
55 runs against DeepSeek's 53. GLM-5.3-Flash is half the price and worth testing next time, but
nothing yet shows it is better for us.

## Test plan

Not started: each step needs the owner's approval. Image cases alone are not enough, because
DeepSeek's 18/18 on packs came while some scans were missing.

| step | what | passes if | expected cost |
|---|---|---|---|
| 1. Images only | The 12 scans and photos in the test documents, read and classified 3 times with thinking off and a 60 s limit | at least 35 of 36 image calls finish, and in each pass at least 11 of 12 files get the right document type and dates, checked against `evals/datasets/v1/documents.json` | about $0.05 |
| 2. Full golden set | One run with the winning setup and Nemotron as fallback | overall at least 0.91, packs at least 16/18 | about $0.22 |

- Each pass in step 1 starts with an empty database and cache, so no reply is reused.
- Step 1 runs outside the golden runner, which has the spend cap. We check the spend after
  each pass and stop once it reaches $0.15. One pass can't cost more than about $0.24.
- Step 2 runs with a $0.35 cap.
- If step 1 fails, step 2 runs with Nemotron for vision.

**Expected total: about $0.30. Please approve up to $0.80.** The estimates use the DeepSeek
run: $0.037 for the 53 reading and classifying calls that finished, $0.209 for the whole run.

## Sources

Our own eval numbers come from the files below. Everything else is linked where it is used:
Nebius's pages, the model cards and Artificial Analysis, all read on 25 December 2026.

- MiniMax-M3: [2026-12-13T19-52-51Z.json](../evals/results/golden/2026-12-13T19-52-51Z.json)
- Nemotron: [2026-12-25T14-48-04Z.json](../evals/results/golden/2026-12-25T14-48-04Z.json)
- DeepSeek: [2026-12-25T14-57-49Z.json](../evals/results/golden/2026-12-25T14-57-49Z.json)
