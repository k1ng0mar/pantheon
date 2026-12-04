# The dashboard shows the design history and never writes it

## Context

Design Studio had three surfaces: the agent's `design_*` tools, the terminal's
`/design`, and the desktop studio. All three go through
`pantheon_design::tools_group::dispatch`, which is what keeps them from
disagreeing about what an artboard, a version or a verdict is. What was
missing was the view from outside a single project: which studios exist on this
machine, which artboards each holds, what the gate last said, and what still
needs a run.

The dashboard is the natural place for that view. It already has the token, the
Host/Origin guard and the `dashboard.db`-style data dir, so a new surface here
adds no permission and no listener.

## Decision

Two GET routes, one store, no writes.

| route | answers |
| --- | --- |
| `GET /api/design` | every studio, its artboards, the newest version behind each, the last gate run, and the outstanding count |
| `GET /api/design/studios/:id` | one studio with the versions behind each artboard |

- **The store is the design crate's.** `crates/pantheon-dashboard/src/design_group.rs`
  opens `pantheon_design::DesignStore` on `<data_dir>/design.db` — the same file
  the tools write — and reads it. The dashboard owns no design table, no copy,
  and no cache: a second store would be a second truth.
- **No route writes.** Studio changes go through the dispatcher, which is where
  the version ladder, the gate record and the capability check live. A POST to
  `/api/design` falls through to the existing 404, so there is no way to change
  a studio without a version and a verdict.
- **The store is not created by looking.** A data dir that never ran a design
  tool has no `design.db`. The overview answers an empty history rather than
  opening the store, because `DesignStore::open` creates the schema.
- **What is reported is what was recorded.** The overview says what the store
  holds: artboards exist once something was written through the subsystem, and
  a version count is the versions still kept, not the versions ever written.

## How an artboard's state is read

The state is mechanical, and only about the gate:

| state | meaning |
| --- | --- |
| `pass` | the last gate run covers the newest version and its verdict is not `fail` |
| `failing` | the last gate run covers the newest version and it failed |
| `stale` | the last gate run was against an older version, so the document there now was never gated |
| `ungated` | no gate run was ever recorded for this artboard |

`stale` is checked before `failing`: a failing verdict on a document that has
since changed says nothing about the document that is there now. This needed
one field on `GateRecord` — the version the run recorded — which the
`gate_runs` table already had.

## What the dashboard cannot say

A studio is keyed by a digest of its checkout (`root_id`), and a digest does
not run backwards. The overview therefore reports the key and does not name the
project: the dashboard's own "projects" are run labels from the ledger, not
folder paths, and matching the two would be a guess. The surface that knows the
checkout (the desktop studio, the terminal) names it.

## Consequences

- One page shows the machine's design work: studios, artboards, versions, last
  verdicts and the count of artboards that need a run.
- The dashboard links to the studio page but never becomes a second way to edit
  one; the agent tool, the terminal and the desktop remain the only writers.
- `pantheon-dashboard` gains a dependency on `pantheon-design`. The design crate
  depends on `pantheon-api` only, so the edge is cycle-free, and the release
  build gains nothing it did not already link through `pantheon-runtime`.
- Two read methods were added to the store (`all_studios`, `artboards`) because
  the overview spans checkouts and needs one row per artboard. Neither writes.
