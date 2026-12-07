---
name: skill-creator
description: "Use when asked to create, fix, or review a Pantheon skill: file layout, frontmatter, body rules, and executable scripts."
origin: bundled
exec:
  - name: example-check
    description: "Run the bundled example script to prove the exec pattern works"
    command: scripts/example-check.sh
    args: "[words...]"
    runtime: shell
    side_effects: read
    timeout_secs: 60
---

# Skill creator

A Pantheon skill is a folder of markdown and scripts that teaches the
agent how to do one job well. This skill tells you how to build one.
Read it before you write or change any skill, and check the new skill
against the testing section at the end.

## When to Use

- The user asks for a new skill, or asks to fix, extend, or review an
  existing one.
- A repeated job needs written-down steps the agent can load on demand
  instead of re-deriving them each time.
- A skill fails to parse, fails to show up in discovery, or shows a
  lint warning in `/skills lint`.

## Where a skill lives

A bundled skill lives in one folder:

```text
crates/pantheon-exec/bundled-skills/<kebab-case-name>/
  SKILL.md
  references/   # optional, extra markdown the agent reads on demand
  scripts/      # optional, helper scripts declared in frontmatter
  assets/       # optional, data files the skill needs
```

The folder name and the frontmatter `name` must match, in kebab-case,
and the name must be unique across every discovery root. A skill is
added by adding its folder. The registry is generated from these
folders at build time, so no code change is needed. Seeding copies the
whole tree into `<data_dir>/skills/<name>/` on first use, refreshes
untouched copies when the build changes, and never overwrites a copy
the user edited.

## Frontmatter

`SKILL.md` starts with a `---` fenced YAML block. The parser reads
these keys:

| Field | Required | What it means |
| --- | --- | --- |
| `name` | yes | Kebab-case, matches the folder name, unique across all roots. |
| `description` | yes | One line, when to use the skill. Shown in the skills panel. |
| `origin` | yes for bundled skills | Set to `bundled`. An empty origin defaults to `user`. |
| `dependencies` | no | Names of other skills this one builds on. Empty means none. |
| `exec` | no | Executable scripts the skill declares. See below. |

Extra keys are tolerated but ignored. A key like `license:` stays in
the file and is never read by the parser. The parsed metadata keeps
only name, description, origin, exec, and dependencies, so do not
hide anything the agent needs in an extra key.

## Body

The body is plain markdown, loaded when the agent invokes the skill.
Write it for the agent, not for a reader browsing docs. Short
sentences, concrete steps, and real commands beat long explanations.

Start with a `## When to Use` section, as most bundled skills do.
Then put the working instructions: how to do the job, what good
output looks like, and the rules that keep it correct. Keep the body
lean. Detail that is only needed sometimes belongs in a file under
`references/`, with the body pointing at it.

## Intent anatomy

Every bundled skill needs two sections, checked by `check_anatomy`
in `crates/pantheon-exec/src/skills_group.rs`:

- `## Ideal State` with at least two bullets. Each bullet is one
  testable outcome: something a reader can check when the skill has
  been used, such as a file that exists, a command that passes, or a
  fact the answer must contain.
- `## Anti-criteria` with at least one bullet. Each bullet names
  something that must never happen when the skill is used.

Missing anatomy never stops a skill from running. It is a marker, not
a refusal. `/skills lint` lists bundled skills that miss it, and the
checker only applies to skills with `origin: bundled`. Skills found
in other harnesses' folders are exempt and are never flagged.

Put both sections at the end of the body, after the working
instructions, so the checker counts the right bullets.

## Executable scripts

A skill that needs to run code declares it in frontmatter `exec:`,
one entry per executable:

| Field | Required | Default | What it means |
| --- | --- | --- | --- |
| `name` | yes | | Slug, `[a-z0-9-]{1,64}`. This is what the agent calls. |
| `description` | no | | What it does, shown to the agent. |
| `command` | yes | | Relative path to the script, such as `scripts/foo.sh`. For `npx`, a package spec instead. |
| `args` | no | | Usage hint, such as `search "<query>" [max_results]`. |
| `runtime` | no | `shell` | One of `shell`, `python3`, `node`, `npx`. |
| `side_effects` | no | `write` | `read` or `write`. Defaults to `write`, so the safe side wins when the field is missing. `npx` is always `write`. |
| `timeout_secs` | no | `60` | Wall clock budget, 1 to 600 seconds. |

Rules for the `command` path: relative only, no `..`, no absolute
path, no backslash, no empty or `.` segments. The script must be
bundled in the skill folder. The bundled validator proves every
non-`npx` command points at a bundled file, so a typo in `command:`
fails the skill before it ever ships.

One bad `exec:` entry fails the whole skill at parse time with
`SKILL_BAD_EXEC`. There is no partial load, so check every entry.

Scripts run through the `skill_exec` tool. Arguments arrive as argv
elements, never shell-interpolated. The run uses the HIGH sandbox
profile, needs the ShellExecute capability, and always counts as
mutating for Plan mode, whatever the declared side effects say. A
`read` declaration does not make a run safe: the script is still
arbitrary code. Network needs the shell network capability, asked for
per call. Output is capped at 256 KiB. The agent sees only name,
description, args, and side effects, never the script path.

Script rules:

- Self-contained. Everything the script needs lives in the skill
  folder or in a tool it checks for.
- Shell scripts start with `set -euo pipefail`.
- Declare required tools up front and fail loudly with a clear
  message when one is missing. Never silently degrade, never guess.
- Take paths from arguments. `${CLAUDE_SKILL_DIR}` and `${SKILL_DIR}`
  in args expand to the skill directory.
- A `read` script must only read. If it writes anything, declare it
  as `write`.

See `crates/pantheon-exec/bundled-skills/arxiv/SKILL.md` and
`scripts/arxiv.sh` for a read script, and
`kanban-handoff/scripts/new-handoff.sh` for a write script. The
example in `references/example-skill.md` is a complete minimal skill
you can copy, and `scripts/example-check.sh` is the tiny script it
declares. This skill declares the same script as `example-check`, so
you can run the pattern live through `skill_exec` before copying it.

## References and assets

- `references/` holds extra markdown the agent reads on demand:
  worked examples, long tables, background the body does not need on
  every run. Keep `SKILL.md` lean and point at these files by path.
- `assets/` holds data files: templates, sample inputs, lookup tables.
  Scripts read them through the skill directory.
- Do not put a second `SKILL.md` in a subfolder. Discovery reads one
  per skill folder.

## Discovery and running

Skills are discovered at session start by `discover_skills_ext`,
which scans 14 roots in order: the two Pantheon roots first, then
the cross-tool roots for other harnesses, plus any extra roots the
user points at. The first skill found under a name wins, so a
Pantheon skill beats a third-party skill with the same name. A
malformed `SKILL.md` is skipped quietly at discovery and reported by
`skills doctor` with the reason.

A skill runs when the agent reads its `SKILL.md` and follows it.
There is no separate registration step beyond the file existing in a
discovered root. In the TUI, `/skills` lists installed skills and
Enter fills `/<name> ` in the composer, which is the same as typing
it. `/skills lint` narrows the list to bundled skills missing intent
anatomy.

## Testing a new skill

1. Run the bundled skills test: `cargo test -p pantheon-eval --test exec_bundled_skills`. It parses every bundled skill, seeds them into a temp data dir, checks discovery, and checks that a second seed is an idempotent refresh. A parse failure or a missing bundled script fails here, before the skill reaches a session.
2. Count the anatomy by hand: `## Ideal State` needs at least two
   bullets, `## Anti-criteria` needs at least one.
3. Start a session and open `/skills lint`. The new skill must not
   appear there.
4. Run each declared executable once through `skill_exec` with real
   arguments, and once with no arguments, and read what comes back.
   A script that only works with one exact input is not done.

## Ideal State

- A new skill built with this guide parses, seeds into a temp data dir, and shows up in discovery with its frontmatter name matching its folder name.
- Its `## Ideal State` has at least two testable outcomes and its `## Anti-criteria` has at least one must-never-happen bullet, so `/skills lint` stays clear.
- Every `exec:` entry it declares points at a bundled script that runs through `skill_exec` with the declared side effects, and fails loudly when a required tool is missing.

## Anti-criteria

- Never ship a skill whose frontmatter name and folder name differ, or whose `exec:` command points at a script that is not bundled in the skill folder.
- Never copy a skill file from another harness or paste its wording into a Pantheon skill. Write Pantheon skills in Pantheon words.
- Never declare a script as `read` when it writes, and never let a script fail silently or degrade without saying so.
- Never present a skill as done before the bundled skills test passes and `/skills lint` is clear.
