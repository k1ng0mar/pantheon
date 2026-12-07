# Example skill

A complete minimal skill a reader can copy. Copy the fenced block
below into the new skill folder as `SKILL.md`, and copy
`scripts/example-check.sh` from this skill into the new folder under
`scripts/` with the same name. The `exec:` entry points at that
script, so the copy works as-is once both files are in place.

```markdown
---
name: example-skill
description: "Use when you need a minimal working skill to copy: one read script, intent anatomy, nothing else."
origin: bundled
exec:
  - name: example-check
    description: "Print the args it was given and exit 0"
    command: scripts/example-check.sh
    args: "[words...]"
    runtime: shell
    side_effects: read
    timeout_secs: 60
---

# Example skill

The smallest skill that still follows the rules. It does one thing:
run a tiny script that prints its arguments.

## When to Use

- When you need a starting point for a new skill and want a working
  shape to edit instead of a blank file.

## How to use it

1. Run `example-check` through the `skill_exec` tool with a few words
   as args.
2. Read back what it printed. It echoes the args and exits 0.
3. Replace the script and the steps above with the real job, and keep
   the shape: frontmatter, When to Use, working steps, Ideal State,
   Anti-criteria.

## Ideal State

- The skill parses, seeds, and shows up in discovery with its name
  matching its folder.
- Running `example-check` through `skill_exec` prints the args given
  and exits 0.

## Anti-criteria

- Never ship this example unchanged as a real skill. It proves the
  shape; the job it does is only an echo.
```
