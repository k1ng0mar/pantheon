# Design Studio (desktop)

A full-width workspace for a project's design artboards, alongside Conversation,
Board and GitHub. It is a view of the Rust design subsystem, not a second
editor: every command is one call into `pantheon_design::tools_group::dispatch`,
the same dispatcher a run's `design_*` tools and the terminal's `/design` go
through.

## What the window does

- **Studios and artboards** in the left column: a studio is a folder under
  `.pantheon/design/`, and the default studio is the folder itself. The type
  picker writes the studio's artifact type, which decides the gate profile.
- **Canvas**: the artboard in a sandboxed iframe (`allow-same-origin`, no
  scripts), at its declared width (`<meta name="artboard-width">`), with zoom and
  pan. Clicking an element selects it and shows its CSS path, tag, text and box.
- **Knobs**: the sliders the document declares (`dh-knobs`, else derived from
  `:root`). Moving one previews the value in the frame and saves it per artboard
  through `design_knobs`; the document is not touched, and the values are baked
  into every export.
- **Gate**: the mechanical findings with their severities, the waived rules, and
  the repairs the gate can make without a model. A finding whose message names
  an element offers **Show**, which selects that element.
- **Critique**: the `[verify]` auxiliary model's review. The call carries the
  brief, the gate's findings and the document's HTML to that provider - the
  one thing the studio sends off the machine - and no screenshot is attached.
  With no critic configured the panel shows the reason, never a pass.
- **Comments**: the reader's comments on named elements, resolvable here; new
  ones attach to the selected element.
- **Assets**: the studio's images, one state at a time - discoverable (a
  search hit), licensed (what the source states about the licence and who it
  credits, recorded as stated and never verified), downloaded (a copy under
  `.pantheon/design/assets/`), embedded (the artboard references the copy
  as a `data:` URI, so the render policy is unchanged). The panel lists the
  recorded assets with a preview, their source and their stated licence,
  fetches a licensed one, and embeds a downloaded one into the selected
  artboard. Search and fetch use the `[websearch]` provider the agent's
  `web_search` uses; without one the panel names the gap, never an empty
  result.
- **Placeholders**: an image the design does not have yet is an `<img>` the
  agent places with `design_asset` action `placeholder` - a slot named by
  `data-asset`, whose source is a generated SVG that draws its frame and
  caption - so it renders in the canvas, the gate's screenshot and every
  export with no picture, no network and no change to the policy. `embed`
  with a `slot` fills that slot and keeps it, so a second picture replaces
  the same place.
- **Versions**: every save is a version; **Restore** brings one back as a new
  version, so nothing is rewritten in place.
- **HTML**: the document as it is on disk, editable and saved through
  `design_write` (one version per save).
- **Export**: html, zip, handoff, DESIGN.md, and — with the browser grant — PDF
  and PPTX, one rendered page per screen. Without that grant those two refuse
  with the reason instead of writing a file that only looks like the design.

## Persistence

Nothing is stored in the window. Artboards are HTML files in the checkout, so
turn changes, diffs and worktree merges cover them; versions, gate runs and
slider values live in `<data dir>/design.db`. The window re-reads the artboard
(and its versions) after every write, restore and knob save, so what is on screen
is what the subsystem holds.

## Selections and findings

A selection is a CSS path from `body` (`#id` when unique, else `:nth-of-type`),
the same rule the design canvas uses. Findings are the gate's own sentences; a
finding that leads with a selector is clickable, and the rest are text. That is
deliberate: a made-up mapping from a sentence to an element would point at the
wrong box.

## Native side

`src-tauri/src/design_studio.rs`: `design_studio_overview`, `_artboard`,
`_write`, `_knobs`, `_gate`, `_critique`, `_restore`, `_type`, `_system`,
`_export`, `_comments`, `_resolve`. Each takes `projectId`/`sessionId` and runs
through `Store::workspace_root`, so a remote mirror is refused.

`DesignOptions` comes from `src-tauri/src/design_host.rs`, which wires the
subsystem's two seams from the same `config.toml` the agent reads:

- the renderer is `pantheon_web::render::ChromeRenderer` — one headless Chrome
  for the life of the process, closed when the app quits — and only when
  `[tools] browser` allows it. With it the gate measures the page and PDF/PPTX
  capture one picture per artboard. Without it the gate reports
  `render-unverified` and those formats refuse by name.
- the critic is the `[verify]` auxiliary model, resolved against `[model]`
  through `pantheon_providers::catalog::resolve_aux_target` and keyed through
  the secrets broker, the same resolution a run uses. Without it a critique
  reports `DESIGN_NO_CRITIC`.

Neither is implied by opening the studio, and a studio with neither still
lists, writes, gates what it can read, restores and exports html and zip.

The source is the third grant, and the desktop resolves it from the same
`config.toml` and the same secrets broker: the `[websearch]` provider, its
key and its per-provider endpoint, with the WebSearch group as the group
that grants the network. `[tools] design` never implies it, so opening the
studio reaches no network; a studio with no source still lists, records,
embeds and exports while `design_asset search` and `fetch` report
`DESIGN_NO_SOURCING` with the missing piece named (the switched-off group,
the switched-off section, or the key variable).

## What stays local, and what leaves

The document opens no request: the staged copy the browser is given declares a
policy that denies every load it initiates, so an artboard cannot fetch a URL,
pull a remote image or run a script. Chrome itself has the account's network
access, and a Chrome exploit would be that account;
`docs/developer/design-renderer-security.md` states what that boundary does and
does not hold, and why the remaining risk is accepted.

A critique is the only operation that sends the design anywhere: the document's
HTML, the brief and the gate's findings go to the `[verify]` provider. To keep
the document local, review it with the gate alone.

An asset search sends the query, and a fetch reads the one file the operator
picked. Neither records a hit: a candidate is discoverable, and a licence or
credit is only ever what the source stated.

No key enters the document, the staged copy or Chrome's arguments. The critic's
key is resolved in the app process, from the OS keychain first and the
environment last, so a key kept in the keychain is not in the environment for
Chrome to inherit.

## Tests

`cargo test --lib design_studio::` covers the dispatch path (a write is a
version, a gate run names its gap, an unknown type is refused) without a window.
The browser preview mocks these commands in `src/preview-design.ts`
(`createPreviewStudio`); the view itself is `src/design-studio.ts` with
`design-studio.css`.


## Design systems

The System tab shows the system the project is building inside, binds a
built-in or library one, and imports one by pasting a stylesheet. An import is
read for hex custom properties only: the answer says how many tokens were kept
and how many declarations were not colours, so nothing is dropped in silence.

The same `design_system import` action also takes a `.css` file inside the
project (`file`, kind `repo`) or a stylesheet's address (`url`, kind `site`);
the address goes through the host's own fetch and needs `[tools] web_search`
and `[websearch]`, so opening Design Studio never reaches the network by
itself. Pasted CSS needs neither.
