---
name: design-taste
description: "Use for company or product websites that should read as professional design rather than a generic landing page. Adapts the taste-skill rules and its real-browser checks to Pantheon's design studio."
origin: bundled
---

# Design Taste

Adapted from Leonxlnx/taste-skill (MIT), `design-taste-frontend`; the text here
is Pantheon's own. Artboards go through `design write` and the studio's own
gate, never through a second HTML pipeline.

## Where it fits

Four design skills can apply to one page. Use one, not all four:

| Skill | Use it for |
|---|---|
| `app-designer` | an iPhone app's screens |
| `web-designer` | building a site in the user's stack, with its motion work and cross-browser matrix |
| `art-director` | a page whose type, grid, colour or one signature motion is the problem |
| this skill | a company or product page judged against taste rules, with the studio gate behind it |

A page built under `web-designer` or `art-director` still goes through
`design write` and the studio's gate: this skill's browser check is an extra
review, not a second gate.

## Classify before building

Name the kind of page: `software`, `gaming`, `tech`, `product`, `service` or
`place`. Then plan one section per screen, in order, with equal left and
right content edges. Every page has a hero entrance and one or two dealt
moments. Use a single design system (one palette, one type pairing, one
spacing vocabulary), not a new set per section.

## What makes it read as professional

- **Plain copy.** A real headline and real supporting text, named product
  or service, no invented street numbers, awards, metrics or testimonials.
- **Real photographs**, credited. Open archives and licensed stand-ins are
  allowed; placeholders and dream-like stock abstractions are not. Never
  pass a stand-in off as the client's own room, staff or product. Credit
  sources in one small line, not a caption per image.
- **One design system, one look.** Refuse the urge to diversify sections.
- **Real product UI and real brand icons** where a product exists. No
  invented dashboard screenshots.
- **Quiet micro-interactions**, one hero entrance, one or two emphasis
  moments per page. Shaders, WebGL and scroll scenes are for `software`,
  `tech` and `gaming` only, within a small performance budget, and always
  with a static fallback for phones and reduced motion. Places, shops,
  cafes, hotels, studios and services stay calm.

## Browser verification

Use Pantheon's render tools if a browser is configured, or run the
external checker if the operator has taste-skill's scripts installed.
Check the built page over HTTP at desktop, tablet and phone widths for
overflow, empty visuals, contrast drops, misaligned columns, placeholder
text and slow-network image gaps. The studio's `design_audit` verdict and
its repairs remain the mechanical gate; taste-skill's finish gate is an
extra review, not a replacement.

Do not call a page finished with a fixable FAIL left: three rounds at most,
then hand over the verdict with the remaining gaps named.

## React or an existing stack

An empty folder can be a static artboard. An existing React, Vue, Svelte,
Astro or Tailwind project keeps its stack. Next.js stays a static export.
The photographs, tokens and checks are a kit to import, not a generator to
adopt as an agent of its own.

## Ideal State

- A finished company or product page is checked over HTTP at desktop, tablet, and phone widths for overflow, empty visuals, contrast drops, misaligned columns, placeholder text, and slow-network image gaps, with no fixable FAIL left after at most three rounds.
- The page uses plain copy with no invented numbers, awards, metrics, or testimonials, real credited photographs, and one design system across all sections.
- The page kind is named before building, with one section per screen, equal left and right content edges, a hero entrance, and one or two dealt moments.

## Anti-criteria

- Never pass a stand-in photograph off as the client's own room, staff, or product, and never invent a dashboard screenshot, street number, award, metric, or testimonial.
- Never run the page through a second HTML pipeline, and never call it finished with a fixable FAIL left.
