# 0003 — Design Studio as a first-party subsystem

Status: accepted. Supersedes nothing; Drafthouse is a functional reference, not a
source of files or code.

## Context

Drafthouse is a Node studio: its own server, its own JSON store, its own harness
adapters (ACP and CLI), its own browser UI, and a model-free quality gate plus a
critic model over a bounded rewrite loop. The three things that make it worth
having are separate capabilities:

1. generation: brief to screens, with directions, design systems and artifact
   types;
2. an interactive workspace: artboards, versions, comments, sliders, props;
3. a QA pipeline: mechanical checks at real widths, repairs that need no model,
   a critic, and a bounded repair loop.

Pantheon already had fragments of both ends: a design canvas storing artboards as
HTML files under `.pantheon/design/`, four `pantheon_design_*` tools, and a
`web-designer` skill whose scripts scan a rendered page. What it had no native
version of was the gate, the versions, the systems, the export or the critic.

## Decision

Rebuild the capabilities in Rust as `pantheon-design`, on Pantheon's own
foundation. It depends on `pantheon-api` and data-format crates only. The
browser and the model are seams the host implements (`Renderer`, `Critic`), which
is what keeps the gate unit-testable and lets the separately built desktop link
the crate.

- **The document is a file.** Artboards stay `HTML` in the checkout under
  `.pantheon/design/`, flat or in a studio folder, so turn changes, diffs,
  review and worktree merges cover them like any other file.
- **The history is a database.** Versions, gate runs, studio records and slider
  values live in `<surface data dir>/design.db`. A document and its history have
  different lifetimes: the file is co-owned with the checkout and the agent's
  own file tools; the history is the surface's.
- **One tool group, no new capabilities.** `[tools] design` gates `design_*`.
  Reading is `FilesystemRead`, writing and export are `FilesystemWrite`, and the
  group grants exactly those two. A rendered gate needs `Browser` and a system
  import from a network source needs `NetworkOutbound`, and neither is granted
  by the group: the tool refuses and says what it needs, which keeps the group
  from quietly widening what a run may do.
- **No gate loop in the engine.** One rewrite, a second only while a Must
  finding stands, and the best version seen is what ships. The loop is a tool
  call sequence under the run's existing token and tool budgets, not a second
  execution engine.
- **The critic is an auxiliary model call.** The crate owns the rubric and the
  answer's shape; the host owns the call. An unreadable answer is no review,
  never a pass.
- **Honest about what was not measured.** No renderer means
  `render-unverified`, a real finding. PDF and PPTX need one rendered page per
  screen and refuse with `DESIGN_EXPORT_UNAVAILABLE` rather than shipping a
  file that looks like the design and is not.

## Consequences

The `/design` command keeps its name and now runs the subsystem: `/design gate`,
`/design critic`, `/design knobs`, `/design versions`, `/design restore`,
`/design system` and `/design export` are one dispatcher away from the agent's
tools, so the terminal and the model cannot disagree about what an artboard or a
verdict is. The old `drafthouse lint` shell-out and the `web-designer` Node
passes are gone from the command: the gate is Rust, the renderer is a browser the
host drives, and nothing is delegated to a script.

Stage two, in this crate and in the host:

- **The renderer is a real browser.** `pantheon-web`'s `ChromeRenderer` drives
  the shared CDP driver through two commands the driver owns: `render` (pin the
  layout viewport, load the document, measure) and `capture` (the whole page as
  one JPEG). It launches its own headless Chrome, so a render never disturbs a
  run's `browser_*` session. The only folder it opens is
  `<temp>/pantheon-design-render`, where the gate's copy and the export's page
  are staged under names of their own; those copies carry a content policy that
  allows inline styles and `data:` images and nothing else. See
  [the security review](../design-renderer-security.md).
- **The rendered pass is a grant.** The runtime wires the renderer only when
  `[tools] browser` is on. `[tools] design` alone still measures nothing, and the
  gate still says `render-unverified`.
- **The critic is the `[verify]` auxiliary.** `OneShotClient` in
  `pantheon-providers` is the transport with no question of its own; the runtime
  sends the crate's rubric through it and parses the reply, and an unreadable
  reply is no review. Unconfigured, the critique reports `DESIGN_NO_CRITIC`.
- **PDF and PPTX exist.** Both are one page or slide per screen, each the
  renderer's JPEG: a PDF with a DCTDecode image per page, a PPTX whose every
  relationship resolves to a part. Without captured pages they still refuse with
  `DESIGN_EXPORT_UNAVAILABLE`.
- **A measurement it could not take is a finding.** `render-unmeasured` names
  text over a photograph with no colour behind it, which the document-level
  renderer cannot sample honestly.

The desktop has a dedicated studio view and its own host for both seams, resolved
from the same `config.toml`: one headless browser for the life of the process
when `[tools] browser` allows it, and the `[verify]` slot as the critic, keyed
through the secrets broker. Its renderer opens only the crate's staging folder,
because the gate and the export each render their own copy there.

## Audit

Checked once the desktop host landed, against the claims this decision rests on:

| Claim | Where it is held | How it was checked |
| --- | --- | --- |
| every document mutation goes through the crate | `document_group` (temp + rename), `store_group` (versions) | no `std::fs::write` to a design file outside `pantheon-design`; the desktop host's four tools are `dispatch` calls |
| the desktop, the terminal and the agent share one dispatcher | `pantheon_design::tools_group::dispatch` | `desktop/src-tauri/src/design.rs`, `design_studio.rs`, `pantheon-tui/src/session.rs` and `pantheon-tools/src/design_tools.rs` all call it, and none keeps a design rule of its own |
| rendering and critique are independent grants | `design_host::options`, in the runtime and in the desktop, each from its own section | `[tools] browser` alone gives a renderer and `[verify]` alone a critic; neither implies the other, and neither is implied by opening the studio |
| versions, restores and exports read the authoritative store | `design_versions`, `design_restore`, `design_export` | each opens `opts.store()`, and a restore writes the old document back through `document_group` as a new version |
| no legacy execution path remains | the workspace | `drafthouse` appears only in this record, as the reference it is; the terminal's old lint shell-out and the `web-designer` passes are gone |

Still open: photo and asset sourcing, design-system imports from a live site or a
repository, and the dashboard's read-only studio page. None of them changes the
boundaries above.
