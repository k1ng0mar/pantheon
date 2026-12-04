# Design-system imports are untrusted text, read for colours

## Context

A design system could be built in, or pasted as CSS, and the library could hold
systems a project picked from. Two gaps followed from that:

- pasted CSS was read with no limits and no account of what it contained, so a
  whole stylesheet from a site went in and the reader could not tell which
  declarations had become tokens;
- `SystemKind` already had `site` and `repo`, but nothing produced them. A
  system could not actually be imported from a website or a repository, which
  are the two places a brand's real tokens live.

## Decision

One importer, `DesignSystem::import`, and one tool action,
`design_system import`, with three sources:

| source | how it is read | kind recorded |
| --- | --- | --- |
| `css` | the text the caller passed | `css` |
| `file` | a `.css`/`.txt` inside the checkout, canonicalised and refused if it resolves outside | `repo` |
| `url` | `Sourcing::fetch` — the host's own HTTP, behind the WebSearch group | `site` |

The rules the import enforces:

- **Only a colour is taken.** Every `--name: value` declaration is read, and a
  value that does not parse as a hex colour is counted and named in the
  report. Selectors, at-rules, `url()`, `expression()`, `@import` and script
  are never copied anywhere: they cannot be, because the only thing lifted out
  of a declaration is a hex value. An imported system therefore cannot widen
  the render policy — the tokens it writes are colours, which is what the
  policy already allows.
- **The first declaration of a token wins.** A token redefined in a media
  query or a theme block must not move the ground the reader bound.
- **Bounded.** 512 KiB of text, 64 characters of name, 40 of token name and of
  the example in the report. Over the cap is `DESIGN_IMPORT_TOO_LARGE`, not a
  truncated import.
- **Nothing is dropped silently.** The answer carries `report.tokens` and
  `report.ignored` with up to five `--name: value` examples, and the system
  carries its `source`.
- **A file comes from the project.** It is canonicalised and must resolve
  inside the checkout, so a link that points elsewhere is refused
  (`DESIGN_IMPORT_FILE`) rather than read.
- **The network is a grant.** `url` goes through `DesignOptions::sourcing`,
  which the runtime and the desktop wire only when `[tools] web_search` is on
  and `[websearch]` names a provider. With neither, the import reports
  `DESIGN_NO_SOURCING` and the host's own sentence about what is missing.
  `[tools] design` alone never reaches the network.

An import is saved to the library (`<data_dir>/design-systems/<name>/`) and
bound to the studio unless `bind: false`. Binding is the existing one: the
checkout gets `.pantheon/design/system/DESIGN.md` and `tokens.css`, and the
studio's row records the name.

## What is not imported

A design system here is colours with roles plus rules. An import maps colours;
it does not take type scales, spacing, radii, shadows or fonts, because the
gate has no vocabulary for them and inventing one would make the system a
second stylesheet. Rules arrive when a repository's own `DESIGN.md` is bound,
which is the format this crate already reads (`DesignSystem::from_design_md`).

## Consequences

- A site's stylesheet gives a usable system in one call, with an honest count
  of what it did not use.
- A repository's tokens file gives the same, once the file is in the checkout
  or its address is fetched.
- Every import is traceable: the system records where it came from, and the
  library is one folder per name.
- No new permission, no new store: the same `[tools]` groups, the same
  `design.db`, the same `Sourcing` seam the asset search already uses.
- `design_system` keeps its `FilesystemWrite` capability. The file it reads
  must resolve inside the checkout, which is the scope that grant already
  covers, and the network byte it may fetch is granted by the host wiring a
  `Sourcing`, never by the tool.
