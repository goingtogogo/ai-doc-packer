# Choosing a replacement for MiniMax-M3 (December 2026)

Issue [#122](https://github.com/goingtogogo/ai-doc-packer/issues/122), follow-up to
[#120](https://github.com/goingtogogo/ai-doc-packer/issues/120).
**Status: recommendation. The default model has not changed; the owner decides.**

## Short version

- **Use one model for everything: `deepseek-ai/DeepSeek-V4.1-Flash-1017`,** with "thinking"
  turned off for reading scans and a 60 second limit there instead of 20.
- **It passed the full test:** 54 of 55 runs, against 49 for MiniMax-M3, at nearly the same cost
  ($0.209 against $0.197 for the whole run). No case scored lower than with MiniMax-M3.
- **It reads scans now.** All 48 image calls finished, 36 in a separate image test and 12 in the
  full run. With the default settings, 7 of 12 had timed out.
- **Backup: `nvidia/Nemotron-3.5-Super-VL`.** It looks the least likely to go in the next
  removal batch.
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
- Three runs on 25 December 2026, each with one model in all three roles:
  - **Nemotron** and **DeepSeek, default settings**: 20 second timeout, no tuning.
  - **DeepSeek, tuned**: thinking off and a 60 second limit, for reading images only. Agent and
    classify kept the default settings. Nemotron was the classify fallback, but was never needed.
- An **image test** before the tuned run: the 12 scans and photos, read and classified 3 times,
  each time from an empty index. The type and four dates were checked against
  `evals/datasets/v1/documents.json`. A one-off script ran it; the script is not in the repo.
- The baseline is the last MiniMax-M3 run, from 13 December. The cases' questions and expected
  answers, the documents and the prompts are the same. The code that reads, classifies and
  picks files was tidied in between, with no change meant to affect results. MiniMax-M3 can't
  be run again to confirm that.
- The image test and the tuned run used a newer build. The prompts are the same. The API key is
  now passed to `docpack` instead of being read by each call.
- The golden results files don't record the timeout or thinking settings. The tuned setup is
  written out [below](#can-deepseek-do-everything), and the image test file holds a copy.
- The results file did not hold latency, so we added it before these runs. MiniMax-M3 has no
  latency numbers.

## Results

### Pass rate

The mean over cases, with passed runs / all runs in brackets.

| case type | cases | MiniMax-M3 | Nemotron | DeepSeek, default | **DeepSeek, tuned** |
|---|---|---|---|---|---|
| classify | 7 | 1.00 (7/7) | 0.86 (6/7) | 0.71 (5/7) | **1.00** (7/7) |
| ask | 8 | 0.83 (20/24) | 0.75 (18/24) | 1.00 (24/24) | **0.96** (23/24) |
| refuse | 2 | 1.00 (6/6) | 1.00 (6/6) | 1.00 (6/6) | **1.00** (6/6) |
| pack | 6 | 0.89 (16/18) | 0.67 (12/18) | 1.00 (18/18) | **1.00** (18/18) |
| **all** | 23 | **0.91** (49/55) | **0.78** (42/55) | **0.91** (53/55) | **0.99** (54/55) |

### Cases where the models differ

The other 13 cases passed every run with every model.

| case | MiniMax-M3 | Nemotron | DeepSeek, default | DeepSeek, tuned |
|---|---|---|---|---|
| classify-p45-not-p60 | 1/1 | 0/1 | 0/1 | 1/1 |
| classify-bank-statement-photo | 1/1 | 1/1 | 0/1 | 1/1 |
| passport-expiry-priya | 1/3 | 2/3 | 3/3 | 2/3 |
| latest-payslip-date-priya | 2/3 | 2/3 | 3/3 | 3/3 |
| p60-employer-priya | 2/3 | 3/3 | 3/3 | 3/3 |
| passport-expiry-by-name-priya | 3/3 | 2/3 | 3/3 | 3/3 |
| p60-employer-jordan | 3/3 | 0/3 | 3/3 | 3/3 |
| pack-uk-visa-priya | 3/3 | 2/3 | 3/3 | 3/3 |
| pack-uk-visa-jordan | 3/3 | 1/3 | 3/3 | 3/3 |
| pack-rental-jordan | 1/3 | 0/3 | 3/3 | 3/3 |

`npm run eval:compare` gives this for the tuned DeepSeek run:

| compared with | better | worse | same | overall |
|---|---|---|---|---|
| MiniMax-M3 | 4 | 0 | 19 | 0.91 → 0.99 |
| Nemotron | 7 | 0 | 16 | 0.78 → 0.99 |
| DeepSeek, default | 2 | 1 | 20 | 0.91 → 0.99 |

### Cost of a whole run

| | MiniMax-M3 | Nemotron | DeepSeek, default | DeepSeek, tuned |
|---|---|---|---|---|
| ask, refuse and pack cases | $0.164 | $0.294 | $0.172 | $0.167 |
| reading and classifying the files | $0.033 | $0.098 | $0.037 | $0.041 |
| **total** | **$0.197** | **$0.392** | **$0.209** | **$0.209** |

Calls that time out return no token count, so the default DeepSeek run leaves out its 7
timeouts. The tuned run read and classified every file for the same total. All costs are estimates
at list price: any discount for cached input is not counted.

### Speed

Median, with the slowest in brackets. MiniMax-M3 has no recorded times.

| | Nemotron | DeepSeek, default | DeepSeek, tuned |
|---|---|---|---|
| one question (ask) | 2.5 s (5.9 s) | 4.6 s (8.7 s) | 2.9 s (5.4 s) |
| one pack | 13.1 s (28.6 s) | 19.3 s (51.2 s) | 9.6 s (15.2 s) |
| agent model call that succeeded | 1.4 s (9.2 s) | 3.0 s (20.2 s) | 1.6 s (9.7 s) |
| classify call | 2.9 s (6.6 s) | 3.1 s (10.0 s) | 2.2 s (12.3 s) |
| image call that succeeded | 5.0 s (5.7 s) | 14.5 s (18.9 s) | 2.5 s (3.7 s) |
| image calls that failed | 1 of 12 (token limit) | 7 of 12 (timed out) | 0 of 12 |

The agent calls got faster too, although their settings did not change. So Nebius was probably
quicker during the tuned run, and part of every gain in the last column may come from that. The
newer build may also save a little time per question and pack.

### Image test

| pass | image calls finished | files with the right type and dates | cost |
|---|---|---|---|
| 1 | 12 of 12 | 11 of 12 | $0.013 |
| 2 | 12 of 12 | 11 of 12 | $0.013 |
| 3 | 12 of 12 | 11 of 12 | $0.013 |

- The median image call took 2.3 s and the slowest 6.3 s. Each reply was 42 to 337 tokens.
- The same file missed in every pass: the bank statement photo has no issue date in the result,
  and the dataset expects the last day of the statement period. The photo shows the period but
  no issue date, so an empty field is a fair answer. Its type and period were right.

No call in any run went to a fallback model, so no other model's answers are mixed in. The
rules-only picker, which uses no model, made three of Nemotron's packs. Those count as fails.

## What went wrong

**DeepSeek, tuned:** one failed run out of 55. Asked when a passport expires, it did not cite
the current passport file as its source. The date was right. The other two tries passed.

**DeepSeek, default settings**

- 7 of 12 image calls passed the 20 second limit. An image call has no retry and no fallback,
  so those files stayed unclassified and the bank statement photo case failed.
- It missed the end date on the P45. The tuned run got it right with the same classify
  settings, so that case can go either way.
- We worried that its perfect pack score came from not seeing the scans, since every wrong file
  recorded for the other two models was a scan or a photo (the results file keeps only the first
  wrong slot of a run). The tuned run suggests not: it read all 12 and still scored 18/18.

**Nemotron**

- It did not name the right employer for one P60 in any of its 3 runs, and missed the end date on the P45.
- Six of its 18 pack runs failed. In three a wrong file is recorded: twice a scanned copy of a
  payslip in place of another month's, once a photo in place of the driving licence PDF.
- In the other three the rules-only picker made the pack. Three of its agent calls hit the
  token limit, which is the likely cause. A higher limit might help; we did not test it.

## How far to trust this

- One run per setup and 3 tries per agent case is a small sample. A gap of one or two runs in
  a row of the table can be chance. That covers DeepSeek's 24/24 against 23/24 on questions,
  and its 18/18 against MiniMax-M3's 16/18 on packs.
- The strongest results are the image calls (48 of 48) and packs, where DeepSeek passed 36 of
  36 runs over its two full runs. In the first of those, 7 images were never read.
- Classify has 7 cases with one try each, so one file moves the score by 0.14.
- The Nemotron fallback has never been used in a run, so it is untested in that job.
- The documents are synthetic. Real ones may be harder.

## Can DeepSeek do everything?

**Yes, with the image settings below.** It had the highest scores on questions and packs in these runs, and it now reads
every scan in our test set. These are the likely reasons it timed out before:

| possible cause | finding |
|---|---|
| Image size | **Unlikely.** We send scanned PDF pages at 150 dpi (1240 × 1754 pixels for A4) and image files at full size. DeepSeek shrinks any image to [at most 1,024 tokens](https://huggingface.co/deepseek-ai/DeepSeek-V4.1-Flash-1017/blob/main/config.json), so a bigger image does not mean much more work. |
| Thinking | **Most likely.** The [vLLM guide](https://recipes.vllm.ai/deepseek-ai/DeepSeek-V4.1-Flash) for this model says thinking is on unless you turn it off, and we send no setting. The pages themselves are short: MiniMax-M3 needed only 143 to 494 tokens for each of these 12 images ([recorded replies](../evals/cassettes/v1)). At the measured speed below that is under 4 seconds, so the text alone can't fill 20 seconds. |
| Our timeout | **Part of it.** We allow a reply of 4,000 tokens, thinking included, but only 20 seconds for an image. Artificial Analysis now measures this model on Nebius at [about 130 tokens per second](https://artificialanalysis.ai/models/deepseek-v4-1-flash-1017/providers), so a full reply needs about 31 seconds. |
| Nebius being slow or busy | **Possible.** Nebius advertises [738 tokens per second](https://nebius.com/models/deepseek-ai/DeepSeek-V4.1-Flash-1017). An older Artificial Analysis snapshot showed 437, so speed varies a lot. It also shows 5.1% of calls failing on Nebius, though all 133 agent calls in our run succeeded. |

With thinking off, the slowest of the 48 image calls took 6.3 s, well inside even the old 20
second limit. That supports thinking as the main cause, but Nebius also seemed faster in the
later run, so we can't say how much each one did. The 60 second limit stays as a margin. Nebius's
[vision page](https://docs.tokenfactory.nebius.com/api-reference/examples/vision-capabilities)
gives no image size or time limits. Its [API description](https://api.tokenfactory.nebius.com/openapi.json)
accepts `reasoning_effort: "none"`, which our `provider.toml` can already send. This is the
setup we ran:

```toml
[plan]
model = "deepseek-ai/DeepSeek-V4.1-Flash-1017"

[classify]
model = "deepseek-ai/DeepSeek-V4.1-Flash-1017"

[vision]
model = "deepseek-ai/DeepSeek-V4.1-Flash-1017"
timeout_secs = 60

[vision.extra]
reasoning_effort = "none"

[secondary]
model = "nvidia/Nemotron-3.5-Super-VL"
```

The `[secondary]` fallback was never called. As written, it also keeps the setting made for Qwen
that turns thinking off, which our Nemotron run did not use. So Nemotron's scores above don't
describe it in this role, and the change that makes this the default should set it on purpose.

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

1. **Main model for all three roles:** DeepSeek-V4.1-Flash-1017, with the setup above.
2. **Backup:** Nemotron-3.5-Super-VL. Use it as the automatic fallback for classify in place of
   Qwen3.8-27B, and switch to it by hand if DeepSeek is removed. Its price per token is
   lower than Qwen's; we did not compare the cost per file.
   Its pack results were weaker, so it is a stopgap.
3. **Check Nebius's notices monthly.** They are linked in the table above.

We did not choose Nemotron alone, even though it is safer from removal, because it passed 42 of
55 runs against DeepSeek's 54. GLM-5.3-Flash is half the price and worth testing next time, but
nothing yet shows it is better for us.

**Next, if the owner agrees:** a separate change makes this setup the app's default. Until then
the app still asks for MiniMax-M3, which no longer exists.

## Test plan and outcome

The owner approved both steps, up to $0.80.

| step | passes if | outcome | cost |
|---|---|---|---|
| 1. Images only: 12 files, 3 passes | at least 35 of 36 image calls finish, and at least 11 of 12 files are right in each pass | **passed:** 36 of 36, and 11 of 12 each time | $0.039 |
| 2. Full golden set, tuned DeepSeek with Nemotron as fallback | overall at least 0.91, packs at least 16/18 | **passed:** 0.99 and 18/18 | $0.209 |

**Total: $0.248.**

## Sources

Our own eval numbers come from the files below. Everything else is linked where it is used:
Nebius's pages, the model cards and Artificial Analysis, all read on 25 December 2026.

- MiniMax-M3: [2026-12-13T19-52-51Z.json](../evals/results/golden/2026-12-13T19-52-51Z.json)
- Nemotron: [2026-12-25T14-48-04Z.json](../evals/results/golden/2026-12-25T14-48-04Z.json)
- DeepSeek, default: [2026-12-25T14-57-49Z.json](../evals/results/golden/2026-12-25T14-57-49Z.json)
- DeepSeek, tuned: [2026-12-25T16-58-08Z.json](../evals/results/golden/2026-12-25T16-58-08Z.json)
- Image test: [2026-12-25T16-54-24Z.json](../evals/results/images/2026-12-25T16-54-24Z.json)
