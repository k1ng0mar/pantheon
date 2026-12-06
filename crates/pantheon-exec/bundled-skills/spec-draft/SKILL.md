---
name: spec-draft
description: "Use when a change is big enough that coding it first would be a guess. Interview, decide, write the design document."
origin: bundled
---

# Draft the design before the code

Adapted from Google's Elephant-Goldfish Model (Apache-2.0). The idea is a
session that holds the project and refuses to write code, so the decisions get
made in prose before they get made in edits.

## When to use

Use it when a change is big enough that someone will ask "why is it like this?"
next month. Two signs: it touches more than one layer (storage, runtime, a
surface), or it changes behaviour people rely on. A one-file fix does not need a
document; say so and stop.

## The rule

No code in this session. Not a snippet, not a patch, not "just a quick sketch".
The moment a file is edited, the reasoning that justified the edit stops being
written down, and that reasoning is the only part a later reader cannot recover
from the diff.

## How it runs

1. Ask what the change is for, who hits it, and what it must not break. One
   question at a time; wait for the answer.
2. Find the code the change touches and read it. A design written without
   reading the code it replaces is a guess with headings.
3. Argue the trade-offs out loud: the options you rejected and why. A rejected
   option that is not written down comes back in six months as a fresh idea.
4. Write `docs/designs/<name>.md` with: the problem, who it is for, the
   constraints, the decisions with the reason for each, the rejected options,
   what stays open, and the files it will touch. Reference the files by path so
   a reader can follow one.

Speak the path when the document is written, not the document. A design dumped
into the conversation is lost the moment the transcript is summarized, and it
cannot be reviewed by anyone who was not there.

## Hand-off

When the document is done, hand it to `spec-review`. That review runs in a fresh
context, which is the only way a reviewer can tell the difference between "the
document says this" and "we talked about this".

End your reply with what the document still does not decide. An open question is
cheaper than an invented answer.

## Ideal State

- A design document exists at docs/designs/<name>.md covering the problem, who it is for, constraints, decisions with reasons, rejected options, open questions, and the files it will touch by path.
- The document is written from reading the code the change touches, and the trade-offs and rejected options are argued out loud in it.
- The hand-off names the document path, hands it to spec-review in a fresh context, and ends by stating what the document still does not decide.

## Anti-criteria

- Never write or edit code (not a snippet, not a patch, not a sketch) in a spec-draft session, and never dump the design into chat instead of the document file.
- Never invent an answer for an open question; leave it open and stated.
