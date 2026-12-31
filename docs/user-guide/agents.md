# Agents

An agent is a named assistant with its own personality, memory, skills, and settings, all living in one shared Pantheon. Change the model or the machine, and the agent is still itself.

## Create one

```toml
[agents.atlas]
display_name = "Atlas"
agents_file  = "agents/atlas/AGENTS.md"
soul_file    = "agents/atlas/SOUL.md"

[agents.zeus]
inherits     = "atlas"
display_name = "Zeus"
soul_file    = "agents/zeus/SOUL.md"
```

There is no default agent: `pantheon setup` creates none, and a run with no profile attached is anonymous. Add agents for specialists: a researcher, a coder, a planner. Each one inherits the shared defaults but keeps its own name and memory. Pick the active one with `agent = "zeus"`. What an agent may do is not per-agent: every agent runs under the `[tools]` selection, so an agent profile can never widen it. If you define no agents at all, Pantheon just runs anonymously, like before.

To open the terminal as a different agent for one session without changing the config:

```sh
pantheon --profile zeus   # -p zeus and --agent zeus work too
```

An unknown name fails before the terminal opens, with the fix spelled out - it never silently falls back to another agent.

All the fields are explained in [Configuration](../reference/configuration.md#agents).

## Each agent's own folder

The default profile is the Pantheon data dir itself (`~/.pantheon`). Every named profile gets a full home beside it, at `<data_dir>/profiles/<name>/`, so one agent's work never bleeds into another's:

```text
~/.pantheon/                     default profile (the data dir itself)
  config.toml  SOUL.md  MEMORY.md  .env
  skills/  plugins/  extensions/  platforms/  sessions/  workspace/  cron/  logs/
  ledger.db                      sessions database
  profiles/
    medusa/
      profile.toml               identity: display name, model, provider, ...
      config.toml                this profile's config (wins over the shared one)
      SOUL.md  AGENTS.md  USER.md  MEMORY.md  .env
      skills/  plugins/  extensions/  platforms/  sessions/  workspace/  cron/  logs/
      ledger.db                  its own sessions database
```

What is per profile:

| Area | Where it lives |
| --- | --- |
| Identity | `profile.toml` beside the persona files |
| Config | `config.toml`, layered over the shared one key by key |
| Credentials | `.env` |
| Skills | `skills/` |
| Plugins | `plugins/` and `extensions/` |
| Channels | the profile's own `[gateway.channels.<name>]` in its `config.toml`, with pairing state under `platforms/` |
| Sessions | its own `ledger.db` and `sessions/` |
| Memory | `MEMORY.md` |
| Workspace, cron, logs | `workspace/`, `cron/`, `logs/` |

Bundled skills and bundled plugins are compiled into the binary and seeded into whichever home is active, so every profile has them without sharing mutable files. Anything you install yourself, plus credentials and history, belongs to that profile alone.

The home is created as soon as the profile is declared in the config (the dashboard's config editor does this on save). To run a process inside a profile's home - its own config, `.env`, skills, plugins, platform state and sessions database:

```sh
PANTHEON_PROFILE=medusa pantheon      # this process runs in the medusa home
```

A `--profile` flag on a session picks who the session speaks *as*; `PANTHEON_PROFILE` picks which home the process runs *in* (and so which config, credentials, skills, plugins and sessions database it sees). With the variable unset (or `default`), resolution stays where it always was: the data dir itself, so existing installs are unchanged.

## Working together

One agent can hand a subtask to another in the middle of a conversation, just by naming it in plain language:

> "Ask Zeus to research the error handling, then combine it with what you found."

The child runs as that agent, with its own personality and memory, and hands back what it found. It never makes up a result: if it gets stuck waiting for permission or runs out of budget, it reports a clear error instead of going quiet.

There are safety rails: delegation can only nest so deep (configurable, default 2), and too much at once is refused rather than allowed to spiral.

Every spawned child gets a self-contained briefing: its own identity, its persona and instruction files inlined verbatim (nothing arrives as a bare path it may or may not read), your active `/goal`, and a fixed result contract. The child reports back in a machine-parseable envelope - `status` (`completed`, `partial`, `failed`, or `unknown`), files changed, a summary of what it actually did, its decisions, open questions, and follow-ups. Free-text replies that skip the envelope degrade to `unknown` and are never treated as done.

Optionally, add a `[verify]` section to your config and each child's claimed result is checked by a separate adversarial model before you see it: the verifier assumes the goal was *not* achieved and must be convinced otherwise. A falsified claim fails the delegation outright; an inconclusive one is marked unverified, never accepted as complete. Verification is opt-in - without `[verify]` there is no verifier and results arrive with no verification mark. See [Configuration](../reference/configuration.md) for the section shape.

```sh
pantheon swarm status [<id>] | list   # see past collaborations (read-only)
pantheon swarm <N> "<task>"            # spawn N anonymous subagents for a task
pantheon swarm <N> "<task>" --roles nyx,zeus  # or run as named agent profiles
```

In the TUI the same choice is `--profiles`, task first:

```
/swarm search for bugs --profiles nyx,zeus,athena
/swarm search for bugs --profile nyx --profile zeus --profile athena
/swarm search for bugs   # no profiles: anonymous subagents
```

Profile names are values, never flag names: `--nyx zeus athena` is not
a flag and is refused with a pointer at `--profiles`. A named profile
that was never declared is refused too - subagents are what you get
when no profiles are given, not a fallback for a misspelled name.

## See also

- [Memory](memory.md): what each agent remembers, and how it learns
- [Runs](runs.md): how agent work runs and recovers
- [Configuration](../reference/configuration.md): every agent setting
