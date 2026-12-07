---
name: writing-plans
description: "Use when you have a spec or requirements for a multi-step task, before touching code. Break it into small, independent, verified tasks."
origin: bundled
---

# Writing Plans

Adapted from obra/superpowers (MIT), `skills/writing-plans/SKILL.md`; the
text here is Pantheon's own.

Write the plan for an engineer who has not seen this codebase or this spec.
They write idiomatic code once they know the exact interface and the exact
test; what they cannot know is what you decided: which files, which names and
signatures, which values from the spec, which tests prove each task.

Bite-sized tasks. DRY. YAGNI. TDD. Frequent commits.

Save under `docs/plans/<feature>.md`.

## Scope check

Several independent subsystems means several plans, one each, each producing
working, testable software on its own.

## File structure first

Which files get created or modified, and what each is responsible for. Clear
boundaries, one responsibility each, files that change together living
together. In existing code, follow established patterns.

## Task sizing

A task is the smallest unit with its own test cycle. Setup, config and doc
steps fold into the task that needs them. Each task ends with an
independently testable deliverable.

A step is one action with a checkable result: write the failing test, run it
to see it fail, implement the minimal code, run it to see it pass. Commit
only when the operator says so.

## Header

```markdown
# <Feature> Implementation Plan

**Goal:** one sentence
**Architecture:** two or three sentences
**Tech stack:** key technologies
**Spec:** the design doc this implements

## Global Constraints
```
The spec's project-wide requirements, copied verbatim, one line each.

## Review Focus
```
The five input classes or failure modes the spec implies but no task's tests
exercise, most likely to bite a user first. Each names the input and the
expected behavior, and each gets its test added to the owning task.
```

## Task shape

````markdown
### Task N: <component>

**Files:**
- Create: exact/path/to/file
- Modify: exact/path/to/existing
- Test: tests/exact/path

**Interfaces:**
- Consumes: what earlier tasks provide, exact signatures
- Produces: what later tasks rely on, exact names, parameter and return types

- [ ] Step 1: write the failing test (named, with assertions in code)
- [ ] Step 2: run it; expected failure named
- [ ] Step 3: implement `function(input) -> output` in `exact/path`
- [ ] Step 4: run it to pass
- [ ] Step 5: commit (only when the operator says so)
````

A test step names the test and its assertions, with the spec's exact values.
A code step gives the exact signature and the specific values the spec pins;
a body appears only when signature and tests don't determine it. A
verification step gives the command and the output that means it passed.

## Self-review

1. **Spec coverage:** every requirement has a task. Gaps get added.
2. **Step scan:** each step lets the implementer write exactly one
   reasonable thing. Lines that decide nothing ("handle edge cases",
   "add appropriate validation") are gaps; a body the signature already
   determines is a transcript.
3. **Type consistency:** names and signatures in later tasks match earlier
   ones.
4. **Review Focus:** each line has its test in the owning task.
5. **Proportion:** a plan several times longer than the spec is a
   transcript, not a plan. Replace bodies with signatures and test names.

Fix inline and move on, no re-review.

## Handoff

Link the plan for the operator. If they've already named an execution
method, ask them to confirm the plan; otherwise ask them to review and pick:

- **Subagent-driven:** a fresh subagent per task with a fresh review before
  the next, plus a whole-branch review. Most thorough, most context.
- **Native:** implement every task in this session, then one fresh review
  of the whole branch at the end. Cheapest and fastest.

Recommend one in a sentence, then wait for the answer.

## Ideal State

- The plan is saved under docs/plans/<feature>.md with a header (goal, architecture, tech stack, spec) and global constraints copied verbatim from the spec.
- Every task names exact files to create/modify/test, exact interfaces consumed and produced (names, signatures, types), and steps with the named failing test, expected failure, minimal implementation, passing run, and commit.
- The self-review passes: every spec requirement has a task, every Review Focus line has its test in the owning task, and names/signatures stay consistent across tasks.

## Anti-criteria

- Never write a step that decides nothing ("handle edge cases", "add appropriate validation") or a plan several times longer than the spec that transcribes code bodies the signatures already determine.
- Never hand off without linking the plan and asking the operator to confirm the execution method (subagent-driven or native) before implementing.
