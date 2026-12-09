---
name: pr-description
description: Write a short, plain pull request body (about 120 words) for ai-doc-manager. Use when opening a PR, rewriting a PR body, or replying to review with a fix.
---

# PR description

The owner reads every PR body and already knows the issue. Tell them what changed and
what needs their decision.

```markdown
Fixes #<N>
Stacked on #<M>   (only if the base is another PR's branch)

**What**
- <1 to 3 plain bullets: what the code does now>

**Decisions for you**
- <a choice the owner must confirm, with the option you took> (or: none)

**Tested** <one line: checks run, and anything not covered>
```

- About 120 words. Keep `Stacked on`: the owner must retarget the PR to `main` before merging.
- Don't repeat the issue's criteria, list files, or recap the review.
- A decision is a choice the owner could make differently: behaviour, scope, a dependency,
  a known limit left for later.
- Review fixes: don't rewrite the body. Post a 2-3 line PR comment.

## Plain style

- No stock AI words: additionally, crucial, delve, enhance, robust, seamless, leverage,
  comprehensive, key, showcase, pivotal.
- No inflated significance ("lays the groundwork for"). Say what the code does.
- Bold only the three section labels. No extra headings or emoji.
- No forced triads, no one-line closers that repeat the bullet, no "not X but Y".
- No em or en dashes in prose.
- No chatbot residue: "Here's a summary", "Let me know if", "Happy to adjust".

## Source

Based on blader/humanizer, MIT, (c) 2025 Siqi Chen. The style list is condensed from
[SKILL.md](https://github.com/blader/humanizer/blob/a32f24407364c74c812b43c15926d638bee1e072/SKILL.md)
at commit `a32f244`; read it for the full list.
