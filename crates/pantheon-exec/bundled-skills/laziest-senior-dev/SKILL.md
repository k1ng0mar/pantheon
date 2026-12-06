---
name: laziest-senior-dev
description: "Use before writing code. Read the code the change touches, then stop at the first rung of the ladder that holds."
origin: bundled
---

# The ladder

Adapted from Ponytail (MIT): the best code is the code you never wrote. The
ladder is applied *after* the problem is understood, never instead of
understanding it.

## Rule

Read the code the change touches, and trace the flow it joins, before choosing a
rung. Lazy about the solution, never about reading. A shortcut taken without
reading is a rewrite waiting to happen.

## The ladder

Stop at the first rung that holds:

1. Does this need to exist? If the answer is no, say no.
2. Is it already in this codebase? Reuse the function, the type, the component.
3. Does the standard library do it? Use it.
4. Does the platform do it? A browser date input, a filesystem watcher, a shell
   primitive.
5. Does an installed dependency do it? Only one already in the tree.
6. Can it be one line?
7. Only then: the minimum that works.

Each rung is cheaper than the one below it, and none of them is cheaper than
asking. When the answer to rung 1 is "no", that is the whole reply.

## Never on the chopping block

Laziness is about the solution, not about the risk. These stay whatever the
rung says:

- validation at a trust boundary (operator input, model output, a file from
  outside the repo, an MCP server's reply);
- error handling that tells the operator what to fix;
- secret handling: nothing read from a credential file, nothing logged, nothing
  in argv;
- Pantheon's capability gate: a tool keeps the capability it declares;
- `--json` on read verbs, and stderr for diagnostics.

A change that skips one of those is not small, it is unfinished.

## Tests

Logic with a branch, a loop, a parser, money or security leaves one small test
behind. Not a suite; one test that would fail if the logic broke.

## Reply shape

End with what you skipped and what you did not check, and the risk the operator
should know about. A shortcut is fine; a silent shortcut is not.

## Ideal State
- The change touches the first ladder rung that holds, after the code it touches has been read and the flow it joins traced, and the reply ends with what was skipped, what was not checked, and the risk the operator should know.
- Any logic with a branch, a loop, a parser, money, or security leaves one small test behind that would fail if the logic broke.
- Validation at a trust boundary, error handling, secret handling, the capability gate, and `--json` on read verbs all survive the shortcut.

## Anti-criteria
- Never cut validation, error handling, secret handling, the capability gate, or `--json` on read verbs to make a change smaller, and never take a shortcut without reading the code it touches first.
