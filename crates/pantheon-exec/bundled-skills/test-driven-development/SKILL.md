---
name: test-driven-development
description: "Use when implementing any feature or bugfix, before writing implementation code. Write the failing test, watch it fail, then the minimal code."
origin: bundled
---

# Test-Driven Development

Adapted from obra/superpowers (MIT), `skills/test-driven-development/SKILL.md`;
the text here is Pantheon's own.

Write the test first. Watch it fail. Write minimal code to pass.

**Core principle:** if you didn't watch it fail, you don't know it tests the
right thing.

Applies to new features, bug fixes, refactors and behavior changes. Exceptions
(throwaway prototypes, generated code, config) are the operator's call, not
yours.

## The iron law

NO PRODUCTION CODE WITHOUT A FAILING TEST FIRST.

Wrote code before the test? Delete it — not as "reference", not to adapt.
Delete means delete, then implement from the tests.

## Red — a failing test

One behavior, a clear name, real code (no mocks unless unavoidable).

Verify RED, mandatory: run it. It must fail, not error, and it must fail
because the feature is missing, not because of a typo. A test that passes is
testing existing behavior: fix the test.

## Green — minimal code

Simplest code that passes the test. No extra features, no refactors of other
code, nothing the test didn't ask for.

Verify GREEN, mandatory: the new test passes, and **the project's whole
suite** passes, not just the file you touched. Any failure is named in your
report, including one you didn't cause. Output pristine.

## Refactor — after green only

Remove duplication, improve names. Tests stay green; no new behavior.

Then the next failing test.

## Good tests

Minimal: one thing. If the name has "and" in it, split. Clear: the name says
what should happen. Intent: demonstrates the wished-for API.

Before writing a test, name the production change that would make it fail.
Assert on real behavior, never on mock behavior. Understand a dependency's
side effects before mocking it.

## Rationalizations — delete and start over

- "Too simple to test" — simple code breaks too.
- "I'll test after" — tests-after pass immediately, which proves nothing
  about whether they'd catch the bug; they're written from the code, so they
  bias toward the cases you remembered.
- "Spirit not ritual" — tests-after answer "what does this do"; tests-first
  answer "what should this do".
- "Already manually tested" — ad-hoc, unrepeatable, easy to forget cases.
- "Deleting is wasteful" — sunk cost. Keeping untrusted code is the waste.
- "Keep as reference" — you'll adapt it; that's testing after.
- "Existing code has no tests" — you're improving it; add tests for the code
  you touch.
- "TDD will slow me down" — debugging in production is slower.

## Bug fixes

Write the failing test that reproduces the bug, then follow the cycle. Never
fix a bug without one.

## Before calling it done

- every new function has a test
- you watched each fail first, for the expected reason
- each passed with minimal code
- the whole suite is green, output pristine
- real code, mocks only where unavoidable
- edge cases and errors covered

Can't check all of them? You skipped TDD. Start over.
