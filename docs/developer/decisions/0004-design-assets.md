# 0004 — Design assets: four states, and what each one claims

Status: accepted. Extends [0003](0003-design-studio.md), which left photo and
asset sourcing open.

## Context

A design needs pictures, and they come from somewhere else. The tempting
shortcut is to treat "found an image" and "may use this image" as one fact:
search returns a URL, the studio inlines it, and everyone assumes the
question of licensing resolved itself along the way. It did not. Pantheon has
no way to verify a licence, and an agent that says "licensed" after reading a
search result is guessing about the operator's legal position.

The rendered half of the gate already executes a document the model wrote
under a strict policy. Inlining an asset must not widen that policy, or the
first picture in a design would be the thing that reopens scripts and remote
loads.

## Decision

Sourcing is a fourth host seam, beside `Renderer` and `Critic`, and it has
four states that are four different claims:

- **discoverable.** A search returned it. A candidate, not a choice:
  nothing is recorded and no licence was read. The search returns pages, not
  pictures, and never guesses an image out of a page.
- **licensed.** The operator recorded what the *source states* about the
  licence and who it credits. Stated, never verified: the record keeps the
  claim and never upgrades it.
- **downloaded.** The bytes are in `.pantheon/design/assets/` with their size
  and digest. A copy is not permission: downloading changes nothing about
  the licence.
- **embedded.** An artboard references the copy as a `data:` URI. `STAGE_CSP`
  already allows `data:` images, so inlining adds no policy and no
  capability; an SVG fetched from a source is refused because it is a
  document, not a picture. A placeholder is the one generated SVG - the
  crate's own frame and caption, inlined, with no script and no import - so
  a design can ship before it has a photograph.

Recording an asset requires a licence, and embedding requires a recorded
one. An asset nobody licensed can be listed and downloaded, never placed in
a page handed to a client.

The search and the download reuse what already exists: the `[websearch]`
provider and key `web_search` resolves, so the studio and the agent search
one index, and a provider switch moves both. A host with none reports
`DESIGN_NO_SOURCING` — a named gap, not an empty result list.

## Consequences

- `design_asset` is one tool with one capability (`FilesystemWrite`), and
  the network is a host grant like the browser: the design group does not
  imply it, and a studio without it still lists, records, embeds and
  exports.
- Copies live with the artboards, under `.pantheon/design/assets/`, so turn
  changes, diffs and worktree merges cover them like any other file.
- The record in `design.db` keeps the address, credit and stated licence
  next to the state, so an export can attribute the picture without the
  copy.
- Both hosts resolve the same grant through
  `pantheon_web::assets::sourcing`: the desktop from `[websearch]` and the
  WebSearch group, a run's session from the resolved config, so the reason a
  studio gives for having no source is the same sentence in both.

Not in this record: generating images, cropping or editing them, and any
licence verification. The last one is not deferred — it is not something
this project can honestly do.
