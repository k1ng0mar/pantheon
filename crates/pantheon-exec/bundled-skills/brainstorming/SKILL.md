---
name: brainstorming
description: "Use before creative work: new features, components, added functionality, changed behavior, or a plan for anything new."
origin: bundled
---

# Brainstorming

Adapted from obra/superpowers (MIT), `skills/brainstorming/SKILL.md`; the
text here is Pantheon's own.

Building usually starts from a belief about what the operator wants. That
belief is thinner than it feels. Find out what they actually want, and why,
before anything gets built.

## When to skip

"Make the icon cornflower blue" is a complete request. Do it, say what you
did. This skill is for when something non-trivial is missing.

## Look before you ask

In an existing project, read what they referred to and the code it connects
to. Never ask what the project or their message already answers, and never
reopen something they already decided.

## The first message

Move the work forward:

- **They already said what they want:** echo it back in your own words —
  what, who for, why — plus what you found that bears on it (a conflict, a
  constraint, a cheaper path). If the why is missing, ask one open question
  in their terms. If one choice would change the build, ask that, with the
  trade-offs and which you'd pick. If nothing is open, present the short
  design and ask them to approve it.
- **They haven't:** one open question about the biggest thing unsettled,
  with why the answer changes what you build.

End with a light offer to just dive in instead. If they take it, this skill
is done: name any significant how-it-gets-made choice in one line and do the
work.

## The conversation

Ask only what would change what gets built. One question at a time, plain
language, no process jargon. Get them describing before offering options —
options steer. When choices can be named, sketch each with what it trades
off and which you'd pick.

Lay out approaches in a message of their own: two or three real options,
concrete, with trade-offs, and a recommendation. When there's genuinely one
way, say why the others don't fit.

Recon when looking deeper would help: into the codebase, their files, or the
web. Say what you looked for and found.

Play back one part at a time (~200 words), then return to questions. Only
what they said goes in as theirs; your fill-ins are your proposal, marked.

Offer a spike when seeing is cheaper than reading; spikes are throwaway and
skip tests and plan, and keeping one is a new request through the gate below.

## Size the work

A small change gets a short doc: what you covered together, including the
Approaches section and which was picked and why. A project gets the full
written design: intent and why, goals / non-goals / anti-goals, constraints,
approaches, the parts of the how they decided, what's left to the builder.

Save under `docs/plans/<topic>-design.md`. Commit only when the operator says so; never push. If it grows mid-task,
stop, say so, and step up a size. Several independent projects get one
design each, in an agreed order.

## Gate

Nothing gets built until the operator approves the design doc: the short one
for a small change, the full one for a project. Building includes writing
product code, scaffolding, installing dependencies and creating projects.
Reading and exploring are fine. Opt-outs and approved spikes are the only
exceptions.

After approval, the next step is `writing-plans`, no other skill.

## Red flags

| Thought | Reality |
|---------|---------|
| "I'll offer a menu of what they might want" | Options steer. Ask them to describe it first. |
| "I'll fill in sensible defaults" | Say them out loud. A default they never heard is one they couldn't reject. |
| "I've answered their questions, so I'll write the doc" | Approaches first, in a message of their own. |
| "I should explain the process first" | Ask the question. The process shows itself. |
| "They said 'sounds good'" | Approval covers what you showed them. An unwritten doc isn't approved. |
| "The spike works, I'll keep building on it" | Keeping it is a new request, back through the gate. |

## Ideal State

- A non-trivial request ends with a written design doc saved under docs/plans/<topic>-design.md, naming the approaches considered, the one picked, and why, before any product code is written.
- The operator approves that design doc before building starts, and only what was shown is treated as approved.
- Questions asked are only the ones that would change what gets built, asked one at a time, with the operator describing first before options are offered.

## Anti-criteria

- Never build product code, scaffold, install dependencies, or create a project before the design doc is approved, and never keep a throwaway spike as the build without a new request through the gate.
- Never fill in a default the operator never heard, and never treat "sounds good" as approval for a doc that was never written.
