---
name: finishing-a-development-branch
description: "Use when implementation is complete and all tests pass, to decide how the work gets integrated."
origin: bundled
---

# Finishing a Development Branch

Adapted from obra/superpowers (MIT),
`skills/finishing-a-development-branch/SKILL.md`; the text here is Pantheon's
own.

Verify tests → check the environment → present options → execute the choice →
clean up. The integration decision is the operator's, never yours.

## 1. Verify tests

Run the project's full suite on the tree you're about to integrate, not a run
from earlier in the session. If it fails, name the failures and stop: the
menu comes after a green suite.

## 2. Environment

Normal repo: the standard three options. A named-branch worktree: same three.
Detached HEAD in an externally managed workspace: the reduced two, no merge.

## 3. Base branch

Whatever this forked from. If it's not already known, say your best guess and
ask. Merging into the wrong base is expensive to undo.

## 4. Present the options

Normal repo or named-branch worktree, exactly these:

```
Implementation complete. What would you like to do?

1. Merge back to <base-branch> locally
2. Push and create a Pull Request
3. Keep the branch as-is (I'll handle it later)

Which option?
```

Detached HEAD: option 1 (push as a new branch and open a PR) or option 2
(keep as-is).

Present as written and wait. Discarding happens only when the operator asks
for it in so many words.

## 5. Execute the choice

**Merge locally:** merge first, then re-run the suite on the merged result.
A failure on the merged tree stops everything; nothing was pushed, so branch
and worktree stay in place while you investigate. Green first, then clean
up the worktree and delete the branch.

**Push and open a PR:** the branch stays and so does the worktree — feedback
gets fixed there. Hand the operator the URL.

**Keep as-is:** report the branch name and that the worktree is preserved.

**If the operator asks to discard the work:** confirm with the exact typed
word `discard`, listing what will be deleted — the branch, its commits, and
the worktree path. Then clean up and force-delete the branch.

## 6. Clean up

Only for option 1 and confirmed discards. Worktrees you created under
`.worktrees/` or `worktrees/` get removed and pruned. Any other workspace
belongs to the host environment: leave it in place.

If removal is refused because of modified or untracked files, show the
operator the list and ask: commit them, move them to the main repo, or delete
them. Never `--force` on your own initiative.

## Rationalizations

| Excuse | Reality |
|--------|---------|
| "Tests passed earlier this session" | Run the suite on the tree you're integrating. |
| "They obviously want it merged" | Integration is the operator's decision. Present the menu and wait. |
| "They seem done — I'll offer to discard" | Discard only when they ask for it, and only the typed word confirms it. |
| "The PR is up, the worktree is clutter" | PR feedback gets fixed there. It stays until the work lands. |
| "This other worktree looks stale — I'll clean it too" | Only worktrees under `.worktrees/` or `worktrees/`. The rest belongs to the host. |
| "Removal refused — `--force` finishes the cleanup" | Those files exist nowhere else. Show the operator and ask. |
| "The merged-result failure is probably flaky" | A failing merged result stops everything. |
| "The base branch is obviously main" | Confirm the fork point or ask. |
| "The push was rejected — force-push will fix it" | The remote moved. Investigate; force-push only on explicit request. |

## Ideal State
- The full test suite is run on the tree being integrated and is green before the integration menu is presented, and re-run green on the merged result after a local merge.
- The operator picks one of the presented options and the choice is executed exactly as chosen, with the branch and worktree kept for a PR and cleaned up only for a local merge or a confirmed discard.
- A discarded branch is deleted only after the operator typed the exact word `discard` against a list of what will be removed.

## Anti-criteria
- Never merge, push, open a PR, force-push, or discard work on the operator's behalf without their explicit choice, and never `--force` a cleanup on your own initiative.
