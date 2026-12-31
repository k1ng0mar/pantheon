# Claims and proof

The register is where Product Truth becomes checkable. Every
factual claim on a shipped surface gets a row. The row either
points at evidence a reviewer can open, or the claim changes.

## Schema

| Field | Meaning |
| --- | --- |
| `id` | `CLM-` plus a number, stable across the run |
| `claim` | the words as shipped, quoted |
| `surface` | where a reader meets it: page, screen, email, listing |
| `type` | `feature`, `integration`, `statistic`, `testimonial`, `certification`, `pricing`, `guarantee`, `other` |
| `status` | `traced`, `softened`, `cut`, `untraced` |
| `evidence_ref` | file, check id, dataset, or document proving it |
| `source` | where the evidence came from, named plainly |
| `window` | the period a statistic covers, when it has one |
| `attribution_confidence` | `high`, `medium`, `low` |
| `causal` | `causal`, `contributed`, `correlated`, `n/a` |

Traced rows require an evidence reference and a source; the
Shipwright validator rejects traced rows missing either. Untraced
rows block a Shipwright verdict. Softened and cut rows stay in
the register as the record of what changed and why.

## What counts as evidence, by type

- Feature: the capability exercised in the built product, ideally
  a check id from the run. A roadmap item is evidence of a plan,
  and the copy says planned.
- Integration: the integration working, or a signed agreement plus
  a date. A logo wall implies working integrations; every logo is
  a claim.
- Statistic: dataset, window, raw before and after values, the
  calculated change, and who measured it. A percentage without a
  denominator and a window is decoration.
- Testimonial: the person's words, their permission, their role
  as it was when they said it. Edited quotes keep the meaning the
  speaker approved.
- Certification: the certificate, its scope, and its expiry.
  "Compliant" and "certified" are different claims. Audited once
  is different from audited annually.
- Pricing: the live price configuration and the policy documents
  for trials, refunds, and cancellation.
- Guarantee: the written policy a customer can invoke, with its
  conditions. Marketing confidence is not a guarantee.

## Attribution and verbs

Confidence decides the verb. The register records both so a later
editor cannot upgrade the language without upgrading the evidence.

| Confidence | Honest verbs |
| --- | --- |
| high, causal design | caused, produced, cut, raised |
| medium, contributed | helped, contributed to, was part of |
| low, correlated | coincided with, customers reported, in one cohort |
| unknown | no verb saves it; soften or cut |

Correlation dressed as causation is the most common false claim in
marketing copy. Before-and-after numbers from a period when five
other things changed belong in the contributed row at best.

## Never list

- Invent names, percentages, customer counts, or review scores.
- Fake precision: a number more exact than its source.
- Strip caveats that change the meaning when quoting results.
- Say proven, guaranteed, or certified without the artifact.
- Present sample data, mock dashboards, or stock photography as
  real customers or real results.
- Borrow a competitor's weakness from an outdated page.
- Anonymize a real result into a stronger one. Private data can
  be described in ranges the owner approves; the range still needs
  the data behind it.

## Keeping the register alive

Claims rot. Prices change, integrations break, certifications
expire, statistics age out of their windows, competitors ship the
feature the comparison page mocks. The register gets reviewed at
every release, and rows carry windows so staleness is visible.
Inside Shipwright, the claims register is a verdict input.
Standalone, it ships with the draft so the owner sees exactly
which sentences carry evidence and which carry hope.
