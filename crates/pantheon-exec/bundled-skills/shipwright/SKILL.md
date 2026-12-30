---
name: shipwright
description: "Use when an existing application needs to become a verified release candidate: finish unfinished features, audit engineering, design and copy, fix in bounded waves, and get a release verdict computed from evidence. Use for production readiness, ship readiness, pre-launch hardening, or taking a repo from works-on-my-machine to ready to deploy. Deployment itself stays a separate approval."
origin: bundled
dependencies: [code-reviewer, verification-before-completion, test-driven-development, finishing-a-development-branch, product-manager, copywriter]
exec:
  - name: shipwright
    description: "Run state and verdict tool: init a run, validate its registers, compute the GO / NO-GO / BLOCKED verdict from recorded evidence, or run the selftest"
    command: scripts/shipwright.py
    args: "init <run-dir> --brief <file> | validate <run-dir> | verdict <run-dir> [--head <sha>] | selftest"
    runtime: python3
    side_effects: write
    timeout_secs: 120
---

# Shipwright

Shipwright takes an existing application to a verified release
candidate. It audits, fixes, re-checks, and only then says whether
the thing can ship. The verdict comes from recorded evidence through
the bundled script. The model never declares readiness in prose.

Adapted from open production-readiness, design, and marketing
skill collections: ultra0xcom, Meghshyams, Shawnchee, P1tak4s,
alphasafal, and emilkowalski (MIT, credited in `../NOTICE.md`).
The words here are Pantheon's own.

## When to use

- An app exists and needs finishing: stubbed features, broken flows,
  placeholder data, copy nobody proofread.
- A launch or release is coming and someone asks whether it is ready.
- A repo needs hardening across code, interface, and words before
  real users touch it.

## When not to use

- One known bug with a known cause. Fix it directly.
- A greenfield build with no code yet. Use product-manager and
  spec-draft first, then come back when there is something to judge.
- A diff review. code-reviewer owns that.
- Deploying. Shipwright ends at a release candidate with a deployment
  plan. Running the deployment needs its own explicit approval.

## The shape of a run

One run, one state directory, three disciplines: engineering,
design QA, and copy. Copy is its own discipline with its own skill
(copywriter). It never hides inside frontend work.

Run state lives outside the project tree, in Pantheon's own store or
a directory the user names. Registers grow as work happens. Writing
them from memory at the end is fabrication with extra steps.

```text
<run-dir>/
  state.json            run, criteria, disciplines, checks, evidence
  findings.json         every admitted finding, with state
  claims-register.json  every factual claim in shipped copy
  positioning.md        copy discipline artifact (see copy-stage.md)
  release-report.md     written at the end, from the registers
  evidence/             logs, screenshots, traces the registers cite
```

Start a run with the exec tool:

```text
shipwright init <run-dir> --brief <brief-file>
```

The brief names the product, the audience, and what done means.
Checklist lines in the brief become acceptance criteria. Criteria
the brief cannot settle get asked once, early, and recorded.

## Lifecycle

### 1. Intake

Read the brief and the repo's own docs. Write acceptance criteria
that can fail: each one names an observable outcome and the check
that would prove it. Mark the criteria that block release as
critical. Confirm the criteria with the user before auditing
against them. Auditing against invented intent produces invented
findings.

### 2. Discover

Map the codebase without changing it: stack from manifests and
lockfiles, entry points, data flow, persistence, integrations,
routes and screens, copy surfaces. Record a detection summary.
Every later child agent gets this summary, so nobody re-detects.
Note which gated packs apply: payments, mobile store, AI/LLM,
public marketing pages. A pack that does not apply is recorded as
not applicable with a reason. Silence reads as skipped later.

### 3. Register the check program

Before investigating, write down the checks that will decide
readiness, each one `not_run`. This list is the denominator. It
makes silent scope shrinkage visible: a check leaves the program
only with a recorded reason, and a mandatory check left unresolved
blocks the verdict. Every critical journey gets its own end-to-end
check. A shared suite passing somewhere nearby proves nothing
about that journey.

Check purposes matter. Only acceptance and regression evidence
supports a readiness claim. A reproducer going green proves a
defect exists. It says nothing about a fix. See
`references/evidence-and-verdict.md`.

### 4. Audit waves

Audit by discipline, in parallel where the work is independent.
Engineering pillars, design QA, and copy each produce findings in
the shared schema. Security runs early in this stage, with a fresh
context and the auditor's verdict withheld from the reviewer. Auth
being broken is something to learn before fix waves start, after
them is too late.

Audit children never modify the product. Their brief carries four
things: the detection summary, the reference file for their pillar,
the exact JSON return shape, and the no-modify rule. The conductor
merges structured findings only. Prose summaries from children are
leads until they land in the register with evidence.

A checklist hit is a lead. A finding needs sourced evidence: a
reproduction, a trace from input to sink, a screenshot, a failing
check. Findings that cannot meet the admission bar stay leads and
never block release on their own.

### 5. Plan repair packages

Group admitted findings into repair packages. Each package is
self-contained: objective, finding ids, files in scope, files out
of scope, invariants to keep, acceptance criteria, the checks that
prove it, and its fix tier. Package kinds: IMPLEMENT, INVESTIGATE,
VERIFY, HUMAN. HUMAN is only for genuine external prerequisites,
like a store account or a certificate only the owner can obtain.

Packages in one wave share no files, contracts, or data. Security
packages get their own wave. One package, one worktree.

### 6. Implement in bounded waves

Fix tiers decide how much approval a change needs:

- Tier 0, mechanical: `.gitignore` entries, `.env.example` from key
  names with values stripped, `lang` attributes, decorative `alt`,
  removing `debugger` and committed `.only`, pinning a `:latest`
  tag. List them, apply them, show the diff.
- Tier 1, bounded fixes: one finding, one change, inside the
  package scope, with a regression check that fails on the old
  state and passes on the new. This is the normal wave work.
- Tier 2, judgement calls: auth logic, CSP values, schema changes,
  dependency upgrades, pricing copy, positioning changes. Approval
  gate before the edit.
- Tier 3, external: deploying, production database changes,
  payment configuration, secret rotation, store submission.
  Separate authorization, always. A Shipwright run never includes
  these by default.

Confirm the defect before changing code. A package that finishes
is `candidate_complete`. It becomes verified only after an
independent recheck: fresh context, the original check rerun, the
finding's evidence replaced with current evidence. The agent that
wrote the fix does not grade it.

### 7. Verify

Rerun the check program against the integrated result. Evidence
must be current: recorded against the HEAD being judged. Stale
evidence from an earlier commit blocks the verdict, however green
it was. Update finding states, the claims register, and criterion
status from what the checks actually returned.

### 8. Verdict and release report

```text
shipwright validate <run-dir>
shipwright verdict <run-dir>
```

The script computes GO, NO-GO, or BLOCKED from the registers and
names every blocking item. Report that output as-is. If the
verdict is wrong, the registers are wrong; fix the registers with
real evidence, then rerun. Editing registers to reach GO is the
one unforgivable move in this workflow.

The release report follows `assets/release-report.md`: verdict,
what is good, findings by severity, outstanding risks, deployment
plan, rollback procedure. Deployment waits for its own approval,
with the report as its input.

## Resuming

A run survives interruptions because the registers are the state.
On resume, read state.json, validate it, and continue from the
recorded phase. A run whose registers fail validation stops and
says why. Never repair state by guessing what probably happened.

## References

- `references/evidence-and-verdict.md`: finding schema, admission
  bar, check purposes, verdict rules. Read before registering
  anything.
- `references/engineering.md`: pillars, security wave, gated packs,
  sham sweep, repair packages.
- `references/design-qa.md`: visual QA, states, accessibility
  evidence.
- `references/copy-stage.md`: the copy discipline contract inside a
  run. The discipline itself lives in the copywriter skill.
- `references/release.md`: pipeline review, migrations, rollback,
  release-candidate artifacts.
- `assets/`: templates for positioning, findings, claims, and the
  release report. `assets/eval-scenarios.md` holds pressure
  scenarios for evaluating this skill; they are a seed, not results.

## Red flags

- You are about to write "ready to ship" and no verdict command has
  run against current registers.
- A finding cites a checklist item and no reproduction, trace, or
  artifact.
- Evidence in the register names a commit that is not the HEAD
  under judgement.
- A discipline shows skipped and nobody signed a waiver.
- Fix waves are running and the security wave has not happened yet.
- A child agent returned a prose summary and it went straight into
  the report.
- Copy on a primary surface contains a number, a testimonial, or a
  superlative with no claims-register row behind it.
- The check program shrank since intake and no reason was recorded.

## Common rationalizations

| Rationalization | Reality |
| --- | --- |
| "The tests pass, so it is ready." | Tests passing is one check. Readiness also covers authz, states, copy truth, pipeline, and rollback. |
| "We will fix that after launch." | Then it is an open finding with a named waiver and an approver, recorded before the verdict. |
| "That check is manual, someone will eyeball it." | Unverified mandatory checks block the verdict. Eyeballing that leaves no evidence did not happen. |
| "The screenshot looked fine." | A screenshot without console and network capture, auth state, and viewport named is an anecdote. |
| "Marketing needs a number there." | A number needs a source. Without one, the claim gets softened or cut. |
| "Deploying is part of finishing." | Deployment is a separate authorization. Shipwright hands over a candidate and a plan. |
| "The deadline moved up, skip verification." | Pressure is when verification earns its keep. The verdict script does not care about deadlines. |

## Ideal State

- A run directory exists with state, findings, and claims registers that pass `shipwright validate`, and every register entry traces to evidence recorded against the judged HEAD.
- `shipwright verdict` prints GO only when every discipline is done or waived by a named approver, mandatory checks pass on acceptance or regression evidence, no P0 or P1 finding is open, and every shipped claim is traced, softened, or cut.
- The release report names what is good, what still risks the launch, how deployment proceeds, and how it rolls back, and deployment itself waits for separate approval.

## Anti-criteria

- Never declare an application production-ready in prose; the verdict script computes it from the registers, and its output is reported unchanged.
- Never admit a finding on checklist presence alone, and never let a lead block or pass a release.
- Never edit registers, waive findings, or shrink the check program to reach GO; waivers carry a named approver and a reason.
- Never deploy, touch a production database, change payment configuration, or rotate secrets inside a Shipwright run without separate explicit authorization.
- Never ship copy containing an invented statistic, testimonial, integration, certification, guarantee, or deadline.
