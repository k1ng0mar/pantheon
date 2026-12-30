# Release report: <product> <candidate>

Verdict: <GO, NO-GO, or BLOCKED, copied from the verdict script>
Judged commit: <sha>
Run: <run id>, <dates>

## Scope

Examined: <disciplines, packs, surfaces, journeys>
Not examined: <named skips, with reasons>
Assumptions: <platform settings taken on trust, named one by one>

## What is good

The parts that already meet the bar, with evidence references.
Specific beats generic: name the journey, the check, the result.

## Findings

| Id | Severity | Discipline | Finding | State |
| --- | --- | --- | --- | --- |
| F-1 | P1 | engineering | <title> | verified |

Open P2 and P3 findings listed with their planned fate. Waived
items carry approver and reason inline.

## Claims

Claims register summary: traced, softened, cut counts. Any claim
softened during the run shows its before and after wording.

## Outstanding risks

What could still hurt after a GO: unverified areas, waived
findings, external dependencies, known limits of the evidence.
Each risk names an owner.

## Deployment plan

Ordered steps, who runs each, what gets checked after each step,
where the health gate sits. Deployment starts only on the owner's
separate approval.

## Rollback procedure

How to return to the previous release, what data survives, what
the trigger conditions are, and how long rollback takes. Migration
rollback stated separately from code rollback.

## Required before deploy

The ordered list that must clear first, including secret rotations
and HUMAN packages still open.
