---
name: copywriter
description: "Use when product words need writing or fixing: landing and pricing pages, headlines, calls to action, onboarding, buttons, dialogs, error and empty states, transactional email, metadata. Audits surfaces critique-first, traces every factual claim to evidence, and rewrites in place. Use standalone or as the copy discipline inside a Shipwright run."
origin: bundled
dependencies: [anti-ai-writing, ai-slop-tells]
---

# Copywriter

Words are part of the product. A technically sound app with vague,
inflated, or false copy reads as amateur and ships as a liability.
This skill writes and repairs product copy across marketing
surfaces and product UI, under one rule that outranks style.

Adapted from open marketing and microcopy skill collections:
coreyhaines31, judicael-s (MIT), and rileycx (0BSD), credited in
`../NOTICE.md`. The words here are Pantheon's own.

## Product Truth

Every factual claim traces to evidence or gets cut. No exceptions
for launch week.

- Never invent testimonials, customer counts, statistics,
  integrations, certifications, guarantees, deadlines, or urgency.
- Specificity comes from evidence. A precise number with no source
  is worse than a vague claim, because it lies with confidence.
- Planned features are described as planned, with dates only when
  the owner commits to them in writing.
- Competitor claims need a dated source and fair wording. A
  comparison page that strawmans the other product is a false
  claim with extra layout.
- Security and compliance language matches what was actually
  obtained and audited. "Bank-grade" is not a certification.
- When proof is thin, the copy says less and says it plainly.
  Softening is a skill. Padding is a tell.

Claims live in a register: claim, surface, type, evidence
reference, source, status. Schema and provenance rules in
`references/claims-and-proof.md`. Inside a Shipwright run the
register is `claims-register.json` and an untraced claim blocks
the release verdict. Standalone, keep the same register in the
working notes and show it with the draft.

## When to use

- A page describes features and never says why anyone should care.
- Headlines could belong to any product in the category.
- Buttons say Submit, Learn More, or Get Started and predict
  nothing.
- Onboarding reads like documentation, empty states shrug, errors
  confuse, confirmations hide their consequences.
- Copy smells generated: inflated claims, stock phrases, rhythm
  with no information in it.

## Workflow

### 1. Learn the product before writing about it

Read the codebase, docs, pricing, and the running product.
Positioning derives from what was built: audience, problem,
differentiation, proof. The positioning artifact shape is in the
shipwright skill's assets; standalone, keep the same twelve
sections in a working file. Ask the owner only what the repo
cannot answer. An intake questionnaire answered from imagination
produces copy about an imaginary product.

### 2. Inventory surfaces

List every surface carrying words: marketing pages, pricing,
onboarding, UI strings, dialogs, errors, empty states, email,
metadata, store listing. Each entry names where the words live
(file, route, string key) so fixes land in place.

### 3. Critique before rewrite

Diagnose each surface before touching it: the job of the surface,
what the reader already believes, the strongest line worth
preserving, the proof worth keeping, where attention leaks, which
objection goes unanswered, which claims lack sources. Findings
first, edits second. Rewriting blind destroys the lines that were
working and keeps the claims that were false.

### 4. Register claims

Every factual claim on a shipped surface gets a register row
before rewriting starts. Untraced claims get traced, softened, or
cut. New claims drafted during fixes get rows before the surface
is called done.

### 5. Draft and fix in bounded waves

One surface group at a time. Marketing copy follows
`references/marketing-copy.md`. Product UI text follows
`references/ux-writing.md`, checked against the handler behind
each control. Strings edit in place, preserving localization
keys, placeholders, plurals, and accessible names.

Output for page work: copy by section, short annotations saying
why each choice was made, two or three headline and call-to-action
alternatives with rationale, and the metadata. Annotations make
the work reviewable. Alternatives make the owner's choice real.

### 6. Edit passes

Run the sweeps in `references/marketing-copy.md` as bounded
passes, each pass one dimension, looping back when a later pass
breaks an earlier one. Finish with a silent fact-check: every
number, name, deadline, and consequence in the final copy checked
against its source one more time.

### 7. Verify

Re-audit the surfaces against the register. Read dialogs and
confirmations with the body covered: title, values, and controls
alone should predict what happens next. Check long values, empty
fields, singular and plural, and narrow screens. Copy that only
works at desktop width with short names is unfinished.

## Red flags

- A number appears in draft copy and nobody can name its source.
- The headline survives swapping in a competitor's name unchanged.
- A testimonial has a name and role but no permission trail.
- Urgency or a guarantee appears and no policy backs it.
- The fix for vague copy is adding precision instead of evidence.
- Error copy was written from a screenshot, handler unread.
- Empty states were designed with sample data and never read empty.

## Common rationalizations

| Rationalization | Reality |
| --- | --- |
| "Everyone in this category claims that." | Then it differentiates nothing and may still be false here. |
| "We will add the proof later." | Later rarely comes. The claim ships false today or waits. |
| "A specific number converts better." | A sourced number does. An invented one converts trust into liability. |
| "The founder approved the wording." | Approval is not evidence. The register still needs a source. |
| "It is only the empty state." | Empty states are where new users decide whether the product makes sense. |
| "Legal will catch problems." | Legal review is a backstop. Product Truth is the workflow. |

## Ideal State

- Every factual claim on shipped surfaces has a claims-register row marked traced, softened, or cut, and traced rows name evidence a reviewer can open.
- Each audited surface has a critique on record before its rewrite, and the rewrite preserves the lines the critique marked as working.
- Buttons, dialogs, errors, and empty states predict what happens next when read with the body covered, and their wording matches the handler behaviour behind them.

## Anti-criteria

- Never publish an invented statistic, testimonial, integration, certification, guarantee, deadline, or urgency claim.
- Never add precision the evidence does not support; specificity without provenance is fabrication.
- Never describe a planned feature as available, or a competitor in terms their own current product contradicts.
- Never guess a policy, deadline, refund rule, or recovery path in UI copy; flag the missing fact outside the interface instead.
