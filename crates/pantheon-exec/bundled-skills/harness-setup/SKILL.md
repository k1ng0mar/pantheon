---
name: harness-setup
description: "Use when asked what automations this repository should have. Reads the repo and recommends at most a couple per category."
origin: bundled
---

# Recommend the automations this repo is missing

Adapted from Anthropic's `claude-code-setup` plugin (Apache-2.0): a read-only pass over a
repository that proposes a short, tailored list instead of everything that exists.
The difference here is that every recommendation names a Pantheon verb, and the
categories are the parts Pantheon actually ships.

## The rule

Read-only. Scan, propose, stop. Do not install, enable, approve or write config
in this pass; the operator runs the command or approves the plugin, and nothing
runs on their behalf because a recommendation said so.

## What to read

Cheap and enough: the manifest files (`Cargo.toml`, `package.json`,
`pyproject.toml`), the top of the README, the test and lint setup (a `Makefile`,
`.github/workflows/`), and whether `config.toml` already declares MCP servers or
`[plugins.<name>]` entries. Do not read the whole tree; the point is a
recommendation, not a survey.

## What to recommend

At most one or two per category, each with the reason from what you read and the
command that does it:

- **MCP servers** - docs or database integrations the repo already depends on:
  `pantheon mcp add <name> --command …` or `--url …`, then `pantheon mcp test
  <name>`, then `pantheon mcp approve <name>`.
- **Skills** - the bundled ones this repo would use, imported into the data dir
  with `pantheon skills import <name>`. Name the skill and the first task it
  would take.
- **Hooks** - what runs on every turn anyway: `hookify` for the rules this repo
  would block, `security-guidance` for the patterns its dependencies are known
  for, `noisegate` when the transcripts are already full of build output.
- **Scheduled jobs** - recurring work this repo does by hand: `pantheon schedule
  "<task>" --cron "…"`, with the delivery target.
- **Approvals** - anything that runs code from outside the repo is a separate
  step, named as one: `pantheon plugins approve <name>`, `pantheon mcp approve
  <name>`.

## What not to do

- Do not recommend a category the repo does not support. A repository with no
  build step gets no build hook.
- Do not recommend ten things. Two per category is the ceiling, and one is a fine
  answer.
- Do not claim an automation is running. Nothing you recommend has run yet.

End with the one recommendation worth doing first, and why that one.

## Ideal State
- The recommendations name at most two items per category, each grounded in a manifest, README, workflow, or config that was actually read, with the Pantheon verb and command that does it.
- The reply ends with the single recommendation worth doing first and why.
- Nothing is installed, enabled, approved, or written during the pass; the repo is unchanged afterwards.

## Anti-criteria
- Never install, enable, approve, or write config on the strength of a recommendation
- Never claim an automation is running when it has only been proposed.
