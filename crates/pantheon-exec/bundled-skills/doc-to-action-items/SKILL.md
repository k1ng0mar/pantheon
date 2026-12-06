---
name: doc-to-action-items
description: "Read a document (contract, brief, email thread, spec) and extract obligations, deadlines, and tasks. Trigger when the user shares a document and asks what they need to do or what's due."
origin: bundled
---

# Document to action items

Contracts, briefs, and long email threads all hide the same three things:
what has to be done, by when, and by whom. Read the document with the
file tools and pull those out. The reading is real; the judgment is yours.

## How to use it

1. Read the whole document. Do not work from someone else's summary. If
   a format cannot be read with the tools you have, say so and stop
   instead of guessing at its contents.
2. Pull out, in order of how binding they are:
  - **Obligations**: things the document says must happen ("shall",
    "must", "agrees to"). Quote the clause.
  - **Deadlines**: every date, what it attaches to, and whether it is a
    hard date or a target.
  - **Tasks for the user**: obligations where the user, or their side,
    is the actor.
3. Every item cites the section or page it came from. An action item
   without a source line is a guess.

## What comes back

1. Obligations: obligation, who, source (section or page), binding
   language quoted.
2. Deadlines in chronological order: date, what, hard or target.
3. The user's tasks: what, by when, and what blocks it.
4. What the document does NOT say: the gaps the user should confirm,
   missing dates, unnamed owners, undefined terms.

## Rules

- This is not legal advice. Say that when the document is a contract
  and the stakes are real.
- Never soften binding language. "Shall deliver by Friday" is not
  "aims to deliver".
- If the document contradicts itself, quote both passages and flag the
  conflict. Do not resolve it silently.
- Dates need the year. "March 15" in a 2024 contract is not March 15,
  2026.

## Ideal State
- Every obligation, deadline, and user task in the output carries a section or page citation pointing back into the document that was actually read.
- Deadlines are listed in chronological order, each marked hard or target, with the year resolved, and anything the document does not say is listed as a gap rather than filled in.
- A second reader with the same document can check each extracted item against its cited source line and find it there.

## Anti-criteria
- Never invent an obligation, deadline, or owner the document does not state, and never soften binding language ("shall", "must") into a target or aim.
