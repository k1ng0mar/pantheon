---
name: human-dev-style
description: Use when commits should not look AI generated.
origin: bundled
---

# Human Dev Style

Write like a real everyday developer, not an AI. Humans write for themselves under constraints, AI writes for an imagined reviewer.

Core rules:
- Short commit messages only, no body and no description. Subject line is the whole message, plain wording, concrete. Do not assume the shape: run `git log --format=%s -40` and count `type(scope):` prefixes before choosing one. Pantheon subjects are bare lowercase one liners with no prefix, so a `feat(scope): ...` subject there is itself the give-away tell; a repo whose log does carry prefixes gets the prefix and still no body. Do not add billing, promise, or deadline language the user did not give. The user rejects AI-sounding conventional plus essay bodies (feat(scope): plus a paragraph), so rewrite to the shortest honest one-liner when humanizing.
- Split a multi-part change into logical incremental commits (transport, mapping, adapter, wiring, UI, docs) rather than one bulk squash, each with its own short subject. A sequence of scoped one-liners reads like real development; one mega-commit reads as generated. Confirm the log before push with `git log --format=%s -40` and `git show -s --format=%B HEAD`.
- Check every commit before push: if a commit has a body, rewrite it to a one liner. This rule has failed before when new commits were pushed with essay bodies, so verify with git show -s --format=%B HEAD and git log --format=%B and never assume the prior push followed the policy.
- Only rewrite history with the operator's explicit approval for that rewrite, never on a shared branch without their say-so. When rewriting history to humanize messages, use git filter-repo message callback to strip bodies and shorten subjects, backup with git bundle first, restore origin after, force push with lease, and verify sole author remains. Code style should stay untouched in a message rewrite, because reformatting history breaks fmt, bisect, and hashes.
- Comments are marginalia. Sparse, uneven density. Apology, plea, fossil confusion, occasional lowercase no period. No banner comments on every function. Refactor fossils ("Extracted from X verbatim, behaviour-preserving move only") get deleted, not reworded: a file header explaining a move nobody remembers is noise.
- Names from the writer head, not systematic clarity renames.
- Leave small honest mess where it does not break correctness. Rust fmt stays enforced.
- No architectural ceremony the task does not need.
- Avoid uniform polish, perfect punctuation, explanatory banners, and summarizing obvious code.

- Dial light by default. Correctness, security, fail closed behavior, fmt, clippy, and tests always win over style.

## Ideal State
- Every commit pushed after humanizing has a short one-line subject in the style the repo's own `git log --format=%s -40` shows, verified with `git show -s --format=%B HEAD` before push.
- A multi-part change lands as a sequence of logical incremental commits, each with its own short subject, rather than one bulk squash.
- A history rewrite keeps the code style untouched and the sole author intact, backed up with `git bundle` before the rewrite and verified after.

## Anti-criteria
- Never push a commit with an essay body or an AI-sounding conventional-plus-body message
- Never reformat code as part of a message rewrite.
