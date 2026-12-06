---
name: pantheon-agent
description: "Use when asked how Pantheon works, whether Pantheon can do something, or how to do something in Pantheon. Teaches the agent how to use Pantheon itself."
origin: bundled
---

# Pantheon agent

Pantheon is a Rust agent runtime. The thesis is runtime authority over
model authority. The core owns the event ledger, durable runs,
approvals, recovery, and memory provenance. One core drives the TUI,
the desktop app, the web dashboard, the gateway, and ACP. The model
writes the words, the runtime decides what runs.

What makes Pantheon different: sessions survive restarts because the
ledger is SQLite, not process memory. Delegation is durable, child
records persist in the ledger and a restarted tree reconciles running
manifests to interrupted. A recovered run parks awaiting input and
needs an explicit resume, it never silently re-runs side-effecting
tools. The static model catalog is fallback only, the live provider
list is authoritative. The sandbox fails closed on Linux, a command
that cannot be sandboxed is refused, not run unsandboxed.

This skill is a hub. The body covers identity, quick start, paths,
spawning, and hard invariants. Everything else lives in reference
files. Load the matching reference before answering, do not answer
detail questions from the body alone.

## Scope and verification

This skill is a concise operating guide, not the complete source of
truth for every Pantheon feature. If a feature, command, or setting
is not mentioned here or in a reference, do not treat that absence as
evidence that it does not exist. Check the live repo and docs before
giving a negative answer.

Good verification targets, cheapest first:

- Pantheon docs in the repo, `docs/`, and the README at the repo root.
- CLI commands: `pantheon --help`, `pantheon <command> --help`.
- Source tree: the repo at `~/workspace/pantheon`, or the checked out
  copy the operator is working in.

Never answer "Pantheon can't do that" from memory. Pantheon ships
far more than this skill body describes, and the index exists so a
negative answer is always checkable.

## Quick start

```bash
pantheon                 # interactive TUI, or setup if unconfigured
pantheon run --say "hi"  # one task, headless, no TUI
pantheon --resume latest # resume the newest session
pantheon --continue      # same, short form -c
pantheon doctor          # preflight check, repair with doctor repair
pantheon model           # pick provider and model, sets the saved default
pantheon config set <key> <value>
pantheon serve           # dashboard plus AG-UI on one listener
pantheon serve acp       # ACP over stdio, for editors
```

There is no single-query chat flag. `pantheon run --say` is the
one-task headless path.

## Key paths

```text
$PANTHEON_DATA_DIR, else ~/.pantheon
<data_dir>/config.toml       settings, never secrets
<data_dir>/.env              provider keys, main key store
<data_dir>/gateway.env       gateway tokens
<data_dir>/logins.env        login passwords
<data_dir>/secrets.json      encrypted broker vault, key in .secrets.key
<data_dir>/ledger.db         sessions, runs, events, the canonical store
<data_dir>/memory.db         SQLite memory, kept when present
<data_dir>/MEMORY.md         Markdown memory, fresh installs
<data_dir>/skills/           user skills, bundled skills materialize here
<data_dir>/plugins/          user plugins, bundled under plugins/bundled/
<data_dir>/logs/             agent.log, errors.log, gateway.log
<data_dir>/checkpoints/      content-addressed shadow checkpoints
```

The data dir is created 0700. There is no `PANTHEON_HOME` override,
the override is `PANTHEON_DATA_DIR`. There is no `secrets.db` file
and no `state.db` file in production, that name is only a legacy
import filename.

## Routing table

| User wants | Load |
|---|---|
| CLI commands, flags, how to run something | references/cli-reference.md |
| Slash commands in a session | references/slash-commands.md |
| Providers, models, catalog, fallback | references/providers-and-models.md |
| Config file, keys, editing it | references/configuration.md |
| Project files, SOUL.md, AGENTS.md, CLAUDE.md | references/project-context-files.md |
| Secrets, approvals, sandbox, permissions | references/security-privacy.md |
| Goal, swarm, delegation, cron, nightly | references/background-systems.md |
| MCP servers | references/native-mcp.md |
| Memory, /remember, /learn | references/memory.md |
| Sessions, resume, recovery, rewind, checkpoints | references/sessions-and-recovery.md |
| Approvals and permission modes | references/approvals.md |
| Gateway, Telegram, Discord, /send | references/channels.md |
| Themes | references/themes.md |
| Something broken or unclear | references/troubleshooting.md |

If the want is not in the table, check the repo and docs first, then
answer. A miss in this table is not proof the feature does not exist.

## Theming

Apply themes yourself with `/theme <name>` in a session, or
`pantheon config set tui.theme <name>`. Names are pantheon, dark,
light, sepia, slate. Pantheon is the default. `NO_COLOR` in the
environment is an override, not a theme name, `/theme no_color`
does not work. Do not fork the default theme to tweak one colour,
edit the active theme instead.

## Spawning additional instances

Use the delegate tool for quick parallel subtasks inside a session,
and swarm for a batch of workers with a manifest. Use a separate
`pantheon` process for long autonomous work, and `pantheon -w` for an
isolated git worktree session. A worktree session is left in place
for review, clean it up with `pantheon worktree remove <name>`.
Sessions are durable in the ledger, so a detached TUI tab does not
kill in-flight work, and a resumed session picks up where it left off.

## Surfaces

The TUI is the default surface, unified composer, provider row
inside, header tab bar, brand purple #7223FF. The desktop app is
Tauri 2. The web dashboard mounts on the gateway, one listener, one
token, dashboard control plane plus AG-UI. The gateway also serves
Telegram and Discord. ACP is served over stdio for editors. Pantheon
consumes OpenAI-compatible provider endpoints, it does not serve an
OpenAI-compatible proxy.

## Hard invariants

- Secrets live in the broker or `.env`, never in `config.toml`.
  That is a rule, not a validation the config loader enforces.
- Never hand-edit `config.toml`. Use `pantheon config set` or
  `pantheon config edit`, which validates and writes atomically.
- A model set in a session with `--model` or `/model` is session
  only. The saved default changes only via `pantheon model`, or
  `pantheon agent model`.
- A goal set with `/goal start` or bare text kicks off a turn at
  once. Bare `/goal` shows status only. Verbs are start, clear,
  pause, stop, cancel, plus the pre-existing iterations and criteria.
  Cancel is the same as clear.
- A recovered run parks awaiting input and needs an explicit resume.
  Never re-run its unfinished tools silently.
- Sandbox failures fail closed on Linux. On macOS and Windows there
  is no equivalent shell isolation, keep approvals on.
- Never claim a command exists that `pantheon --help` does not show.
  Canonical verbs are the public ones, legacy aliases exist but are
  not advertised.

## Ideal State
- A "can Pantheon do X" question is answered by checking the skill, a reference, the CLI help, or the repo, and the answer names the command or path that does it, or says plainly that no such command was found.
- Every command, path, and invariant in the skill matches the repo at the commit it was written against, with no invented command or path.
- The skill loads as a bundled skill, parses, and passes the bundled skills tests.

## Anti-criteria
- Never answer "Pantheon can't do that" from memory, and never invent a command, flag, or path to fill a gap.
- Never copy another harness's skill text, structure, or wording, and never name another harness in this skill.
