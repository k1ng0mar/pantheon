---
name: investigate-first
description: Diagnose ambiguous failures before editing. Use for unknown causes, intermittent behavior, performance regressions, or investigations needing evidence-ranked hypotheses.
origin: bundled
---

# Investigate first

Gather evidence before changing product code.

- Separate observed symptom from inferred cause.
- Trace inputs, state transitions, ownership boundaries, and failure output.
- Rank hypotheses by evidence and cheap falsification value.
- Do not edit until one credible mechanism explains evidence.
- Stop exploration when evidence is sufficient to name cause or exact blocker.

Report cause and proof. Make no fix unless task authorizes implementation.

## Ideal State
- The report names the cause with the evidence that supports it, hypotheses ranked by evidence and cheap falsification value, and the exact blocker if the cause could not be named.
- No product code is edited until one credible mechanism explains the observed evidence, and the report separates observed symptom from inferred cause.

## Anti-criteria
- Never edit product code before the evidence names a cause, and never present an inferred cause as an observed fact.
