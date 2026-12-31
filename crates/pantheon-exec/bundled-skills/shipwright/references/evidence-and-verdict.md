# Evidence and verdict

The registers decide. This file defines what goes in them and how
the verdict script reads them. When prose and registers disagree,
the registers win and the prose gets corrected.

## Audit status and release status are separate

Audit status says how much was examined: complete for the defined
scope, partial, or blocked. Release status says whether the
candidate can ship: GO, NO-GO, or BLOCKED. A thorough audit of a
broken app is complete and NO-GO. A shallow audit of a fine app is
partial and BLOCKED, because nobody actually knows.

## Finding schema

Every finding in `findings.json` carries:

| Field | Values |
| --- | --- |
| `id` | `F-` plus a number, stable for the life of the run |
| `discipline` | `engineering`, `design-qa`, `copy` |
| `severity` | `P0`, `P1`, `P2`, `P3` (one scale for every discipline) |
| `priority` | `now`, `next`, `later` |
| `confidence` | `CONFIRMED`, `LIKELY`, `LEAD` |
| `title` | one line, the defect in plain words |
| `location` | file and line, route, screen, or surface |
| `evidence` | evidence ids from state.json, at least one for CONFIRMED |
| `admission` | `target` (an acceptance criterion id) or `necessity` |
| `state` | `open`, `candidate_fixed`, `verified`, `waived`, `unverified`, `superseded` |
| `waiver` | approver and reason, required when state is `waived` |

Severity, priority, and confidence are three different questions.
Severity asks how bad it is if it bites. Priority asks when it
gets fixed. Confidence asks how sure the evidence is. Collapsing
them into one number hides exactly the cases that matter, like a
P0 nobody has confirmed yet.

Severity guide:

- P0: exploitable by untrusted input, data loss, money moved
  wrongly, a critical journey broken, a false claim on a primary
  surface.
- P1: a real user path fails, authz gaps on authenticated routes,
  no rollback for a destructive migration, error states that strand
  the user.
- P2: bounded harm, workarounds exist, quality defects a user
  notices.
- P3: hygiene and polish.

Design findings follow the same scale with one discipline rule:
taste never blocks. Blocking design defects (reduced-motion
violations, invisible focusable elements, measured jank, layout
shift moving targets, worst-case data hiding actions) carry P0 or
P1 and mandatory checks. Easing, duration, and origin defects are
fix-wave items at P2 or P3. Taste items are feel-checks, reported
with the device or slow-motion check that would settle them, and
their checks are never mandatory. The full split lives in
`design-qa.md`.

## Admission bar

A finding enters the register only with one of these behind it:

- A sourced target: an acceptance criterion, a documented promise,
  or an invariant the product claims to hold, plus evidence the
  product breaks it.
- A necessity record: who reaches it, by what path, and what harm
  follows. All three fields, concrete.

Evidence that qualifies: a reproduction that fails the way the
finding says, a complete trace from input to sink naming the
guards that were checked and found absent, a screenshot or
recording of the broken state, a check result from an executed
command with its exit code.

A scanner hit, a grep match, or a checklist item with no reachable
path is a LEAD. Leads get investigated or dropped with a reason.
A LEAD never carries P0 or P1, and never blocks a verdict. If
investigation confirms it, confidence rises and the evidence lands
in the register. If it cannot be confirmed, it stays a lead and
the report says so.

Advisories follow the same rule. A dependency advisory becomes a
finding when the affected version is present and the vulnerable
code is reachable. Cite the advisory from its primary source.
Never cite a CVE id from memory.

## Check program

Checks live in state.json, registered before investigation:

| Field | Values |
| --- | --- |
| `id` | `CHK-` plus a number |
| `discipline` | `engineering`, `design-qa`, `copy` |
| `title` | what is being proven |
| `purpose` | `acceptance`, `regression`, `reproduction`, `characterization`, `investigation` |
| `mandatory` | true when the verdict depends on it |
| `status` | `not_run`, `pass`, `fail`, `unverified`, `waived` |
| `evidence` | evidence ids backing the status |
| `head` | commit the evidence was recorded against |
| `waiver` | approver and reason, required when status is `waived` |

Purposes:

- `acceptance`: proves a criterion or journey works end to end.
- `regression`: proves a fixed defect stays fixed.
- `reproduction`: proves a defect exists. A green reproducer is
  evidence for a finding. It is never evidence of readiness.
- `characterization`: records current behaviour so change is
  visible. Useful, and silent about whether the behaviour is right.
- `investigation`: explores. Its result informs findings.

Only acceptance and regression checks support readiness. A
mandatory check with any other purpose is a registration error;
the validator rejects it.

A check that cannot be executed gets `unverified` with the reason
in its evidence or title. Unverified is an honest state. It still
blocks the verdict when the check is mandatory. The escape hatch
is a waiver with a named approver, recorded where everyone can
see it.

## Evidence records

Evidence entries in state.json carry an id (`EV-` plus a number),
a kind (`command`, `screenshot`, `trace`, `document`,
`measurement`), a one-line summary, and the commit they were
recorded against. Command evidence records the command and its
exit code. Logs come from executed commands. A hand-written log
is a claim about a run, and claims need evidence too.

Evidence goes stale when HEAD moves. A mandatory check whose
evidence names an older commit blocks the verdict until the check
reruns. This is deliberate friction. Most false GO verdicts are
stale evidence wearing a fresh date.

## Claims register

Copy claims live in `claims-register.json`, schema in the
copywriter skill's `references/claims-and-proof.md`. For the
verdict, one rule matters: a claim with status `untraced` blocks.
Traced, softened, and cut claims pass. The register covers every
factual claim on shipped surfaces, including numbers, testimonials,
integrations, certifications, pricing statements, and guarantees.

## Verdict rules

`shipwright verdict` computes, in this order:

BLOCKED when the verdict cannot be computed honestly:

- Registers fail validation.
- A discipline is pending, active, or skipped without a waiver.
- A mandatory check is `not_run` or `unverified`.
- A mandatory passing check rests on evidence from another commit.
- A critical acceptance criterion is marked met without evidence,
  or its evidence is stale.
- Any claim is `untraced`.

NO-GO when the evidence is current and the product fails it:

- An open or candidate_fixed P0 or P1 finding at CONFIRMED or
  LIKELY confidence.
- A mandatory check with status `fail`.
- A critical acceptance criterion unmet.

GO when none of the above holds: disciplines done or waived,
mandatory checks passing on current acceptance or regression
evidence, critical criteria met with evidence, no open P0 or P1,
claims traced, softened, or cut.

BLOCKED outranks NO-GO. When both apply, the script prints both
lists and returns BLOCKED, because a verdict computed on missing
evidence cannot be trusted in either direction.

Exit codes: GO 0, NO-GO 1, BLOCKED 2. Validation errors inside a
verdict run count as BLOCKED. The `validate` subcommand exits 0
when registers are well-formed and 1 when they are not.

## Waivers

A waiver is a decision, recorded with the approver's name and the
reason. Waived findings, checks, disciplines, and criteria stay
visible in the report. A waiver without an approver fails
validation. The agent running Shipwright never approves its own
waivers.

## Secret redaction

Reports and registers never carry secret values. When a finding
touches a credential, name the kind and location and show at most
the first eight characters. The verdict script masks common token
shapes in anything it prints. Masking is a backstop. The register
should never contain the value in the first place.
