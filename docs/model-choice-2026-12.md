# Choosing a replacement for MiniMax-M3 (December 2026)

Issue [#122](https://github.com/goingtogogo/ai-doc-packer/issues/122), follow-up to
[#120](https://github.com/goingtogogo/ai-doc-packer/issues/120).
**Status: recommendation. The default model has not changed; the owner decides.**

## Short version

- DeepSeek-V4.1-Flash-1017 matches the old model overall (0.91 against 0.91) at about the
  same cost, and passed every question and every pack.
- **But it read fewer files.** 7 of its 12 image calls passed our 20 second limit, so it never
  saw some scans. That may have made the packs easier.
- Nemotron-3.5-Super-VL, the replacement Nebius names, read images faster but scored lower
  (0.78) and cost about twice as much.
- **Recommendation (provisional):** DeepSeek for the agent and classify roles, Nemotron for vision, after
  one more golden run of that exact mix. The mix itself has not been tested.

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
- Its slowest agent call took 20.2 s, right at the limit. An agent call that times out ends the
  run with no retry, so this could show up as failed chats.

**Both** missed the end date on the P45, which MiniMax-M3 read correctly.

## How far to trust this

- One run per model and 3 tries per agent case is a small sample. A gap of one or two runs in
  a row of the table can be chance.
- The pack gap (12/18 against 18/18) mixes three things: wrong picks, Nemotron's token limit
  and scans DeepSeek may not have seen. The ask gap (18/24 against 24/24) is better evidence.
- Classify has 7 cases with one try each, so one file moves the score by 0.14.
- The documents are synthetic. Real ones may be harder.

## Recommendation

Provisional, until step 3 is done.

1. **Agent and classify: DeepSeek-V4.1-Flash-1017.** It has the best question and pack results
   at about the old cost. It is slower than Nemotron, and may need a longer timeout.
2. **Vision: Nemotron-3.5-Super-VL.** It finished 11 of 12 image calls, all under 6 seconds.
   Keeping DeepSeek for vision would need a longer timeout, and so a longer wait per scan.
3. **Before changing the default, run the golden set once on this mix.** With the scans
   readable, DeepSeek will face the files it may have missed here.
4. **Expect to do this again.** Check Nebius's notices monthly and keep the golden set ready.
   DeepSeek Flash models were removed in both the August and November batches.

## Sources

Every eval number comes from these files. Prices and notices were read on 25 December 2026.

- MiniMax-M3: [2026-12-13T19-52-51Z.json](../evals/results/golden/2026-12-13T19-52-51Z.json)
- Nemotron: [2026-12-25T14-48-04Z.json](../evals/results/golden/2026-12-25T14-48-04Z.json)
- DeepSeek: [2026-12-25T14-57-49Z.json](../evals/results/golden/2026-12-25T14-57-49Z.json)
