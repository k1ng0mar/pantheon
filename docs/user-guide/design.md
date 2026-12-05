# Design

Design Studio is where the agent builds a design (a page, a deck, a dashboard)
and checks it before you look at it. Four surfaces share one dispatcher: the
agent's `design_*` tools, the terminal's `/design`, the desktop studio and the
dashboard's overview. None of them keeps a design rule of its own, so they cannot
disagree about what an artboard, a version or a verdict is.

## Where a design lives

- **The document is a file.** Artboards are HTML in the checkout under
  `.pantheon/design/`, flat or in a studio folder; a studio is a folder, and
  flat artboards are the default studio. Turn changes, diffs and worktree merges
  cover them like any other file.
- **The history is a database.** Versions, gate runs and slider values live in
  `<data dir>/design.db`. The file belongs to the checkout; the history belongs
  to the surface, and survives a restart.
- **One write, one version.** `design_write` saves a complete document: inline
  `<style>`, no scripts, no remote assets, up to 128 KiB. `design_restore`
  brings an old version back as a new one, so nothing is rewritten in place.
- `<meta name="artboard-width" content="390">` sets the canvas width; the
  default is 1280.

## In the terminal

| Command | What it does |
|---|---|
| `/design` | the artboards of this project |
| `/design types` | the artifact types and the build contract each carries |
| `/design read <artboard>` | the document as it is on disk |
| `/design write <artboard> <file.html>` | save a document you already have |
| `/design gate <artboard>` | the mechanical checks and the repairs |
| `/design critic <artboard>` | the design director's review |
| `/design knobs <artboard> [var=value ...]` | the sliders and their values |
| `/design versions <artboard>` | the version history |
| `/design restore <artboard> <v>` | bring one version back |
| `/design system [list, show or bind] [name]` | the design system |
| `/design export <format> [artboard]` | html, zip, handoff, pdf, pptx |

The terminal resolves neither a browser nor an auxiliary model of its own, so
`/design gate` there reports `render-unverified` and `/design critic` says why no
review ran. Neither is a pass.

## The gate

Two halves. The static half reads HTML and CSS and needs nothing else: contrast,
placeholder copy, generated-design tells, structure, props and slider binding.
The rendered half reads what a browser measured at real widths. A finding comes
with a severity:

| Severity | Meaning |
|---|---|
| `Must` | a client would notice; it blocks the ship |
| `Should` | worth fixing, and does not block on its own |
| `Note` | a habit, a measurement, or an honest gap |

The gate also repairs three defects without a model: a colour a hair off its
token, a text colour that fails contrast, and an unclosed `<style>`. A repair is
reported like a finding, because a design that changed has to say how.

Without the browser grant the gate reports `render-unverified` as a finding. An
unmeasured page and a clean page never look the same.

The critic is the `[verify]` auxiliary model: taste and fit rather than
mechanics, a ship/fix verdict and at most five issues. With none configured the
review reports `DESIGN_NO_CRITIC`, and an unreadable answer is no review.

## Sliders and comments

`design_knobs` reads the sliders a document declares (`<script id="dh-knobs">`,
else derived from `:root`). Setting a value changes no document: it is saved per
artboard and baked into every export.

`design_comments` reads your comments on named elements (the CSS path, the tag,
the text and the box). `design_resolve` marks one resolved once the agent has
addressed it, with an optional note for you.

## Design systems

A design system here is colours with roles, plus the rules a repository's own
`DESIGN.md` carries. `design_system` lists the built-in and library systems,
binds one, shows the bound one, and imports one from CSS:

| Source | How it is read |
|---|---|
| `css` | text you paste |
| `file` | a `.css` or `.txt` file inside the checkout, refused if it resolves outside |
| `url` | a stylesheet's http(s) address, which needs `[tools] web_search` and `[websearch]` |

An import takes `--name: #hex` declarations only. Selectors, at-rules, `url()`,
`@import` and script cannot enter, because the only thing lifted out of a
declaration is a colour; an imported system therefore cannot widen what the
canvas may load. Values that are not colours are counted and named, never
dropped in silence, and the first declaration of a token wins. An import is
capped at 512 KiB: over the cap it is refused (`DESIGN_IMPORT_TOO_LARGE`),
never truncated.

The system is saved to `<data dir>/design-systems/<name>/` and bound to the
studio unless `bind` is false. Binding writes `.pantheon/design/system/DESIGN.md`
and `tokens.css`. Type scales, spacing, radii, shadows and fonts are not
imported: the gate has no vocabulary for them.

## Pictures

An image is in one of four states, and each one is a different claim:

| State | What it claims |
|---|---|
| discoverable | a search returned it: a candidate, nothing recorded, no licence read |
| licensed | what the source states about the licence and who it credits, recorded as stated |
| downloaded | the bytes are in `.pantheon/design/assets/`; a copy is not permission |
| embedded | the artboard references the copy as a `data:` URI, which the canvas policy already allows |

Recording an asset requires a licence, and embedding requires a recorded one.
Pantheon cannot verify a licence and never says it did.

`design_asset placeholder` covers a design that has no photograph yet: an image
in a `data-asset` slot that draws its own frame and caption from a generated
SVG, so it renders with no picture and no network.

Searching and fetching need the WebSearch group. Without it they report
`DESIGN_NO_SOURCING` and name the missing piece.

## Exporting

| Format | What you get |
|---|---|
| `html` | one file per screen |
| `zip` | every screen plus an index, `HANDOFF.md` and `DESIGN.md` |
| `design.md` | the tokens |
| `handoff` | the screen map and the measured contrast |
| `pdf`, `pptx` | one rendered page or slide per screen |

PDF and PPTX need one rendered page per screen and refuse with
`DESIGN_EXPORT_UNAVAILABLE` rather than writing a file that only looks like the
design.

## The overview

The dashboard has a Design page, read-only: `GET /api/design` lists every studio
on this machine with its artboards, the newest version behind each, the last gate
verdict and how many artboards still need a run, and `GET /api/design/studios/:id`
adds the versions behind each artboard. A POST to either falls through to the
existing 404, so a studio cannot be changed from the dashboard. The page's own
JavaScript has no browser test in this repository; the routes under it do.

An artboard's state is mechanical, and only about the gate:

| State | Meaning |
|---|---|
| `pass` | the last run covers the newest version and did not fail |
| `failing` | the last run covers the newest version and failed |
| `stale` | the last run was against an older version, so what is there now was never gated |
| `ungated` | no run was ever recorded for this artboard |

A studio is keyed by a digest of its checkout, so the overview reports that key
and does not name the project; the desktop studio and the terminal name it.

## What it needs

`[tools] design` registers the `design_*` tools and grants the two filesystem
capabilities, nothing else:

```toml
[tools]
design = true
```

Everything around it is a separate grant: `[tools] browser` for the rendered
gate and for PDF and PPTX, `[tools] web_search` plus `[websearch]` for a system
import from an address, for asset search and for a fetch, and `[verify]` for the
critic. Opening the studio implies none of them.

## See also

- [Sessions](sessions.md): the terminal these commands run in
- [Configuration](../reference/configuration.md): `[tools]`, `[verify]`, `[websearch]`
- [Architecture](../developer/architecture.md): the crate and its two seams
