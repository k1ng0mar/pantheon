# Engineering discipline

Pillars, dispatch, and the packs that only apply to some products.
Detection decides which packs load. A pack that does not apply is
recorded as not applicable with a reason, so the report can tell
"examined and fine" apart from "never looked".

## Dispatch groups

After discovery, audit children run in parallel groups. Executing
pillars (tests, build) get isolated worktrees so ports, artifacts,
and databases cannot collide. Reading pillars can share a checkout.

- Group A: security, code quality, error handling and observability.
- Group B: testing. Executes suites, wants its own worktree.
- Group C: configuration and build. Executes the build, own worktree.
- Group D: performance, accessibility inputs for design QA, AI/LLM
  pack when gated on.
- Group E: the sham sweep and journey checks, once the app runs.

Every child brief carries the detection summary, this file or the
relevant section of it, the findings JSON shape from
`evidence-and-verdict.md`, and the no-modify rule. Children return
structured findings. The conductor admits or demotes each one
against the admission bar.

## Security wave

Security runs early, before fix waves, in a fresh context. The
reviewer does not see the first auditor's verdict and is asked to
disprove the serious findings. What gets checked:

- Neutral inventory first: entry points, identity model, roles,
  tenancy, external inputs, secrets sources, trust boundaries.
  Inventory records what exists. Judgement comes after.
- Source-to-sink traces for every lead: where untrusted input
  enters, where it lands, which guards sit between. A lead with a
  neutralizing guard gets ruled out with the reason kept. Ruled-out
  leads are evidence the area was examined.
- Authorization per object: every route taking an id gets checked
  against ownership and tenant boundaries. Compare sibling handlers;
  the one missing the check its siblings have is the finding.
  Default-deny beats default-allow with exceptions.
- Authentication: password hashing, session and token lifetimes,
  refresh rotation and revocation, cookie flags, login rate
  limits, lockout, accessible authentication that allows paste.
- Secrets: tracked env files, hardcoded values, client-side keys,
  and git history. History scanning states plainly whether it ran.
  "Not scanned" is a recorded gap. A secret found in history is a
  rotation finding, and the value never enters the register.
- Dependencies: the ecosystem's own audit tool, run for real, plus
  lockfile integrity and frozen-lockfile installs in CI. Advisories
  become findings only with the affected version present and the
  code reachable.
- Webhooks: signature verification with constant-time comparison
  over the raw body, replay handling, idempotent processing.
- Input classes: injection (SQL, NoSQL operators, shell, template),
  SSRF, XXE, mass assignment, path traversal, ReDoS, upload
  handling, deserialization of untrusted data.
- Headers and transport where the product controls them: CSP,
  frame protection, HSTS, CORS with credentials, TLS floor.
  Presence of a string in config is a lead. The header on a real
  response is evidence.

## Testing pillar

Run the suites. Record pass, fail, and skip counts from the runner,
with the command and exit code as evidence. Then judge the tests
themselves:

- Critical paths covered: auth, payments, mutations, the critical
  journeys from intake. Each critical journey needs its own
  end-to-end check in the program.
- Test health: committed `.only`, skipped tests with no reason,
  retries masking flakes, order dependence, tests that assert the
  mock instead of the product.
- Test value: carrying, weak, misleading, redundant, orphaned,
  disabled or flaky. State the denominator assessed. A misleading
  test is a finding; it manufactures confidence.
- Coverage numbers inform. A universal percentage threshold does
  not. Uncovered critical paths matter more than a global figure.

## Build and configuration pillar

- The build runs clean from a fresh checkout with the documented
  commands. Runtime versions agree across version files, CI, and
  container definitions.
- Environment documented: every required variable named in an
  example file with values stripped, secrets sourced from the
  platform, nothing sensitive baked into client bundles or source
  maps shipped to users.
- Migrations reviewed for destructive operations, drift, and
  expand/contract shape (see `release.md`).
- CI hygiene: frozen installs, least-privilege tokens, no secrets
  reachable from untrusted code. Pipeline detail lives in
  `release.md`.

## Errors and observability pillar

- Error boundaries at the edges, health endpoints that check real
  dependencies, structured logs with correlation ids, sensitive
  data kept out of logs, graceful shutdown, error tracking wired
  and receiving. A tracking SDK installed with no DSN configured
  is a lead that usually confirms.
- Config that lives in a platform UI gets asked about and recorded
  as unverified until someone shows it. Unverified is a state, not
  a failure to decide.

## Performance pillar

Static pass first: bundle weight from build output, image handling,
cache headers, unpaginated list endpoints, N+1 query shapes,
connection pool sizing, render-blocking assets, sync third-party
scripts. Then measure what the stack allows: bundle size against a
budget the project sets, Lighthouse or equivalent on the running
app, p95 from a smoke load. Numbers without measurement are leads.
Managed platforms that compress or cache by default get noted,
and the check records the platform behaviour as evidence.

## AI/LLM pack

Loads when detection finds an AI SDK or model calls in code.

- Prompt injection surfaces: untrusted input merged into system
  prompts, severity rising sharply when output drives privileged
  actions.
- Keys and data: provider keys client-side, public-prefixed env
  vars carrying secrets, PII flowing into prompts and logs.
- Output handling: model output sanitized before HTML, validated
  before SQL, shell, file, or HTTP sinks, structured output
  schema-checked, tool calls allow-listed with confirmation for
  destructive ones.
- Cost and abuse: token caps, input truncation, per-user rate
  limits, timeouts, bounded retries on provider errors, streaming
  failures surfaced to the user.
- Pinning and fallback: model and SDK versions pinned, a fallback
  path when the provider is down, behaviour recorded when the
  model changes under the product.

## Payment pack

Loads when detection finds payment processing. Card rails and
mobile-money or bank-transfer rails both count; check the rails
the product actually uses.

- Idempotency on charge and webhook paths, integer minor units for
  money, append-only ledger where balances matter, a transaction
  state machine with partial-failure compensation.
- Webhook verification as in the security wave, plus reconciliation
  against the provider as an independent record.
- Refunds, disputes, and subscription dunning paths exercised, not
  just the happy charge.
- Card data scope kept with the processor. Scripts on payment
  pages inventoried. Tax and currency exponents handled per rail.
- Payment configuration changes are Tier 3. Shipwright audits and
  plans them. Applying them needs separate authorization.

## Mobile pack

Loads when detection finds a mobile app.

- Store requirements current: target SDK, bundle format, permission
  justification strings, reviewer demo account, account deletion
  path, privacy labels matching actual data collection.
- Signing: release key backed up outside one laptop, version codes
  incrementing, symbol and mapping files uploaded for crash reports,
  CI-signed builds.
- On-device secrets in keychain or keystore, deep links validated,
  WebView surfaces sandboxed, strings extracted from the binary
  checked for embedded keys.
- Lifecycle: background and foreground, offline, network
  transitions, force-kill recovery, storage-full behaviour.

## Sham sweep

Unfinished apps lie in specific ways. Sweep every critical journey
for:

- Stubs and placeholder returns wearing finished UI.
- Success shown before storage confirms, or with storage skipped.
- Buttons and forms with no backend effect.
- Hardcoded results, seed data presented as live data, invented
  API responses.
- Configuration read in code and set nowhere.
- Two parallel implementations where one is dead and the other is
  half-wired.
- Tests that pass against mocks of the thing they claim to test.
- Documentation claims the product does not meet. Each doc claim
  gets a truth value: true, false, outdated, unverifiable. False
  claims on user-facing surfaces become copy findings too.

Journey case classes, per critical journey: happy path with
postconditions checked after reload or restart, error and limit
cases, interruption mid-flow, repetition and concurrency, access
rules for each role, full lifecycle from creation to deletion.

## Repair packages

One package per coherent fix. The package states: objective,
finding ids, baseline commit, files and symbols in scope, scope
that is forbidden, invariants to preserve, steps, checks with
purposes, acceptance criteria, dependencies, wave, migration and
recovery notes, and the evidence completion will produce. A package
handed to a fresh agent alone should be enough to execute.

Kinds: IMPLEMENT changes code, INVESTIGATE answers a question the
audit could not, VERIFY proves a claim about the current state,
HUMAN waits on a person or an external system. Waves group
packages with no shared files, contracts, or data. Security
packages run in their own wave with independent review.

Execution rules: confirm the defect in the worktree before editing,
regression check red on the old state, smallest change that closes
the finding, conductor reruns the checks itself, status
`candidate_complete` until independent recheck promotes the finding
to verified. No package pushes or deploys.
