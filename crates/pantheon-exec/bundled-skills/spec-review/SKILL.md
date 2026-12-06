---
name: spec-review
description: "Use to review a design document in a context that never saw the conversation that wrote it."
origin: bundled
dependencies: [spec-draft]
---

# Review a spec the reviewer has never seen

Adapted from Google's Elephant-Goldfish Model (Apache-2.0). The measured reason
for the split (arXiv:2611.32668): a reviewer holding the drafting conversation
catches 94.8% of the decisions the document omits, and the same model given only
the document catches 62.4%. Most of that gap is not skill, it is memory. So a
review that remembers is not the review this method is for, and a document that
needs its conversation to be understood needs work.

## The rule

This review runs through `delegate`, in a child that gets the document and the
files it references - never this conversation.

`delegate` spawns a separate session with its own context and needs the
`AgentSpawn` capability. If it is unavailable (the agent preset has no delegation
group, or the capability is denied), stop and say that a review in the same
context is not a review. Do not fall back to reading the document yourself: your
comments would be about what you meant, not about what the document says.

## What to hand the child

Only two things: the path of the document, and the list of files it references,
resolved to real paths. A URL the child cannot open is not a reference; save it
to a file first or drop it.

## The three stages

Run them in order, each writing its own report file rather than replying in chat.

1. **Comprehension.** The document alone, no file list. Ask the child to say what
   the system does, in its own words, and to list what it cannot tell from the
   document. Anything it cannot tell is an omission in the document, not a
   question for you.
2. **Hostile critic.** The document plus its files. Ask for the cases that break
   it: what happens when the write fails, when two runs race, when the input is
   empty, when the operator is offline, when the model returns nothing. Each one
   either the document answers or the document is missing it.
3. **Implementation readiness.** Could someone who is not you build this, make the
   decisions it leaves implicit, and know when to stop? Answer no unless the
   document names the decisions that govern the implementation, not just the ones
   that make it readable.

Write `zoom_out_report.md`, `critic_report.md` and `readiness_report.md` beside
the document. Report the paths, and at most three findings in the reply.

## What this review cannot check

The measured limit, stated plainly: a fresh reviewer can test whether a new reader
can reconstruct the design. It cannot test whether the design preserves the
decisions that govern implementation - those have to be in the document, not in
anyone's memory. A design can be easy to understand and still specify the wrong
system.

## Ideal State

- The review runs in a fresh child context via delegate, given only the document path and the files it references, never the drafting conversation.
- Three report files are written beside the document: zoom_out_report.md (comprehension), critic_report.md (hostile critic), and readiness_report.md (implementation readiness), and the reply reports their paths plus at most three findings.
- Each stage tests what the document alone says: what a new reader cannot tell from it is recorded as an omission in the document.

## Anti-criteria

- Never review the document in the same context that drafted it, and never fall back to self-review if delegate is unavailable; stop and say a same-context review is not a review.
- Never hand the child the drafting conversation, an unopenable URL, or anything beyond the document and its referenced files.
