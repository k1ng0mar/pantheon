# Release engineering

The last discipline stage before the verdict. It answers one
question: can this candidate be deployed, observed, and rolled
back without heroics? Deployment itself stays outside the run.

## Pipeline review

Inventory every production-reachable workflow and everything it
executes. A workflow calling a deploy script is unreviewed until
the script is read. Repository settings that live outside the repo
(branch protection, environment reviewers) get stated as
assumptions in the report, never assumed safe.

Trace job by job:

- Trigger: who can cause this run, and can a fork reach it?
- Checkout: which ref lands on the runner, and is it attacker
  controlled? Untrusted code plus secrets or a write token in the
  same job is the classic P0. `pull_request_target` with a head
  checkout is its most common costume.
- Permissions: token scopes per job, write-all anywhere, OIDC
  preferred over long-lived cloud keys.
- Secrets: visible to which jobs, echoed anywhere, `set -x` near
  them, uploaded in artifacts, printed in failure paths.
- Supply chain: actions pinned by SHA, base images pinned by
  digest, no `curl | bash` from the network, cache keys that a
  fork could poison.
- Gating: tests actually required before deploy, `continue-on-error`
  and `|| true` audited, path filters that skip checks on the
  changes that matter, branch restrictions on deploy jobs.
- Deploy safety: environment approval where the platform supports
  it, health gate after rollout, progressive rollout where the
  platform allows, `set -euo pipefail` in shell steps, concurrency
  guards so two deploys cannot interleave.

Verify a suspicious configuration is actually exploitable before
flagging it. A scary-looking trigger with no secrets and a
read-only token is a P3 note. The same trigger holding production
credentials is a P0 and a rotation call.

## Migrations

- Expand and contract: additive changes first, code that tolerates
  both shapes, destructive cleanup in a later release. Old code
  against the new schema and new code against the old schema both
  get thought through, because rollback runs one of those pairs.
- Destructive operations named explicitly: dropped columns, type
  narrowing, backfills over live data. Each carries a recovery
  path or a waiver.
- Migration ordering against deploys, locks on large tables,
  transactional safety where the database supports it, snapshot or
  backup taken before the risky step.
- Rollback for a migration states what data survives. "Revert the
  commit" is a rollback plan only when no persisted state changed,
  and the plan says so in those words.

## Environment and configuration

- Every required variable documented, example file current, secrets
  in the platform store, configuration differences between staging
  and production listed rather than discovered.
- Feature flags inventoried: owner, default, removal date. A flag
  nobody owns is a finding.
- Third-party dependencies of the launch named: domains, TLS
  renewal, email sending reputation, store review timelines,
  payment account verification. HUMAN packages cover these.

## Release candidate artifacts

The run produces, under the run directory:

- `release-report.md` from the template in assets: verdict line,
  scope examined and not examined, what is good, findings by
  severity with ids, waivers with approvers, outstanding risks,
  deployment plan, rollback procedure, required-before-deploy list
  in order.
- The registers themselves, validated, as the evidence appendix.
- Before and after captures for design findings that closed.

"What's good" is mandatory. A report that only lists defects
teaches the owner to distrust it, and hides the parts of the
product that already meet the bar.

## Deployment boundary

Shipwright ends with a candidate and a plan. Deploying, submitting
to a store, flipping production flags, and running production
migrations each need their own explicit authorization from the
owner, given after seeing the verdict. A GO verdict is evidence
for that decision. It is never the decision itself.
