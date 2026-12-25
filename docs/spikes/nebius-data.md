# What Nebius does with what we send

Issue #4. All pages read on **2026-12-22**. "Unknown" means I did not find it in Nebius's
own pages listed at the end. We use public (pay per token) endpoints on Nebius Token Factory.

## Before real documents are sent

1. **Check that zero data retention (ZDR) is on.** The default is changing this month and
   Nebius's pages disagree (question 1).
2. **Ask Nebius whether passports are allowed.** The main agreement bars "Sensitive Personal
   Data", including government-issued identifiers, unless conditions are met (question 9).

## Answers

### 1. Are prompts and outputs stored? For how long?

**With ZDR on: no.** "your inputs (prompts) and outputs (responses) are not stored on our
systems after each request is processed" ([guide 4.1][guide]). The limits:

- ZDR covers "supported chat-completion request and response content"; "request metadata and
  observability data are retained and are not covered" ([DPA, Annex 3][dpa]).
- Deleting data does "not individually purge existing backup copies" ([DPA, Annex 3][dpa]).
- Whether pictures inside a chat request count as "supported" content: **unknown**.

**With ZDR off: yes.** Inputs and outputs are kept for speculative decoding, a way to answer
faster using a small helper model ([guide 3.3 and 4.2][guide]). Data Lab, a Nebius page for
looking through past requests, also shows them ([Data Lab][datalab]).

- How long: **no fixed period found**. The DPA says "only for as long as necessary"
  ([Annex 3][dpa]). After the agreement ends, uploaded data is deleted within 72 hours
  ([agreement 16.11][agreement]).

**Which is the default? The pages disagree:**

| Page | Says | Dates on the page |
|---|---|---|
| [New terms, 6.4][terms] | "By default, Nebius does not store Customer's Inputs and Outputs" | published Dec 17, effective Dec 27, 2026 |
| [Old terms, 6.4][terms-old] | The customer "may opt out" of storage | effective Nov 30; the banner says it "expired on December 17, 2026" |
| [Guide, 4.2][guide] | "Unless you enable Zero Data Retention, we keep your inputs and outputs" | none |

Until Dec 27, assume storage is on. Whether the new default also changes accounts that already
exist: **unknown**.

**Is it on for our account? Unknown from here; the owner must check.**

- Look for the switch in the organization settings ([terms 6.4][terms]) or on the account
  profile page ([guide 4.1][guide]). The two pages name different places.
- Second check: Data Lab. Chat logs are "not stored" while ZDR is on ([chat logs][datalab-chat]),
  so recent app requests showing up there means it was off.
- Support can confirm ZDR in writing ([guide 4.1][guide]).

### 2. Are they used to train models?

**Nebius says no, but one clause allows a narrow use.**

- No: Token Factory "does not use Customer Content to train, fine-tune or improve models for
  Nebius or any third party", unless the customer asks for it ([DPA, Annex 3][dpa]).
- But: Nebius may use input and output to "train smaller Models used for Speculative Decoding"
  ([terms 6.1(b)][terms]). The new terms keep this clause.
- That clause is "subject to the terms of the DPA", and the DPA wins on personal data
  ([DPA 9.4][dpa]).
- With ZDR on, data is not used for speculative decoding at all ([guide 4.1][guide]).

### 3. Who at Nebius can see them?

**Partly answered.** Which staff can open a prompt, and how often they do: **unknown**.

- Access is "need-to-know", approved and logged ([DPA, Annex 3][dpa]).
- Nebius group companies in the US, Israel, Serbia, the UK and several EU countries do
  operations and support. Sentry, Jira, Slack, HubSpot and Microsoft Sentinel are used in the
  cases the list describes ([sub-processors][subs]).
- Nebius "is not obliged to monitor" content, but will examine it after a notice of illegal
  content or an order from a court or other authority ([use policy 1.2][aup]).
- Routine abuse review of prompts: **unknown**.

### 4. Where are they processed? Can we choose?

**Not on public endpoints.** The place "can change at any time without prior notice"
([guide 5.1][guide]).

- Listed places: US, France, Iceland, Finland, UK, Israel, Canada. Some of the machines belong to
  other companies: RunPod, BoostRun, Shadeform, Axe Compute ([sub-processors][subs]).
- A regional web address does not fix the region ([public endpoints][public]).
- Data kept while ZDR is off is stored in Finland ([guide 5.1][guide]).
- Only a dedicated endpoint fixes the region ([guide 5.2][guide]).

### 5. How are customers kept apart? Is data encrypted?

- **Shared.** "Public endpoints use shared multi-tenant capacity." Dedicated endpoints reserve
  capacity for one customer ([DPA, Annex 3][dpa]).
- **The prompt cache is shared by all customers of a model**, even with ZDR on. It holds no
  readable text, and only an identical beginning of a prompt matches. Nebius says: "Don't rely on
  caching as an access control or isolation boundary" ([cached tokens][cache]).
- GPU, virtual machine or container separation on Token Factory: **unknown**. The pages that
  describe it are about a different product, Nebius AI Cloud.
- **In transit:** TLS between us and Nebius, and between its services over external networks
  ([DPA, Annex 3][dpa]).
- **At rest:** encrypted "in supported Nebius-managed storage services and configurations", with
  Nebius's own keys ([DPA, Annex 3][dpa]). Which ones: **unknown**.

### 6. Do logs keep content?

- **ZDR off: yes.** Chat logs hold input messages, outputs and metadata ([chat logs][datalab-chat]).
- **ZDR on:** chat logs are not stored. Metadata still is ([DPA, Annex 3][dpa]). It may include
  log data and IP addresses ([terms 6.2][terms]).
- How long metadata is kept: **unknown**.

### 7. What does the model maker (MiniMax) get?

**Unknown.** No page I read says. MiniMax is not on the [sub-processor list][subs], which names
the companies that process customer personal data for Nebius.

### 8. Certifications and GDPR

- ISO 27001, ISO 27701 and SOC 2 Type II ([guide 8.3][guide]). Reports are in the
  [Trust Center][trust], some only under a confidentiality agreement.
- The DPA (the GDPR contract) is part of the terms, with nothing extra to sign ([guide 8.2][guide]).
- For content we send, Nebius is the processor and the customer is the controller
  ([guide 3.2][guide]).
- The contract is with Nebius B.V., Nebius Inc. or Nebius Israel, depending on country and
  sign-up date ([agreement 17][agreement]). Which one is ours: **owner to check**. The quotes from
  Annex 3 on ZDR, training and sharing are the same in the [B.V.][dpa-bv] and [Inc.][dpa] versions.

### 9. Not in the issue, but it matters: are passports allowed?

**Unclear. Ask Nebius.**

- The customer "shall not include Sensitive Personal Data" unless the service "expressly supports"
  it **and** any extra terms Nebius or the law requires are in place ([agreement 4.1.6][agreement]).
- That term covers "Social Security Numbers or equivalent government-issued identifiers",
  biometric data and personal data of minors ([agreement, definitions][agreement]).
- The [guide, section 10][guide] and [DPA, Annex 1B][dpa] do expect sensitive content. For it, the
  guide recommends ZDR **and** a dedicated endpoint, and says public endpoints "should not be
  relied on".

## Our text that needs an update (follow-ups, not changed here)

`docs/spec.md` §11, ADR 0003 and `docs/spikes/provider.md` say ZDR is off by default. That is out of
date from Dec 27. The app's "not retained when zero data retention is on" leaves out the metadata.

## Pages read

[Terms][terms] · [old terms][terms-old] · [guide][guide] · [DPA, Inc.][dpa] · [DPA, B.V.][dpa-bv] ·
[agreement][agreement] · [use policy][aup] · [sub-processors][subs] · [Data Lab][datalab] ·
[chat logs][datalab-chat] · [public endpoints][public] · [cached tokens][cache] ·
[Trust Center][trust] · [privacy policy][privacy]

[terms]: https://docs.nebius.com/legal/token-factory
[terms-old]: https://docs.nebius.com/legal/archive/token-factory-20261130
[guide]: https://docs.tokenfactory.nebius.com/legal/legal-quick-guide
[dpa]: https://docs.nebius.com/legal/dpa-inc
[dpa-bv]: https://docs.nebius.com/legal/dpa
[agreement]: https://docs.nebius.com/legal/agreement
[aup]: https://docs.nebius.com/legal/aup
[subs]: https://docs.nebius.com/legal/sub-processors_tofa
[datalab]: https://docs.tokenfactory.nebius.com/data-lab/overview
[datalab-chat]: https://docs.tokenfactory.nebius.com/data-lab/chat-completions
[public]: https://docs.tokenfactory.nebius.com/public-serverless
[cache]: https://docs.tokenfactory.nebius.com/cached-tokens
[trust]: https://nebius.com/trust-center
[privacy]: https://docs.nebius.com/legal/privacy
