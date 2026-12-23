# Terminal reference

Every `pantheon` command, its flags, and its exit codes. The public
surface is organised into the namespaces below; every historic top-level
spelling (`runs`, `send`, `audit`, `mcp`, `worktree`, ...) still dispatches
as an alias. A typo exits with code 2 and a suggestion.

> This page covers the verbs most scripts use. `pantheon --help` lists the
> full namespace set (`run`, `session`, `memory`, `agent`, `tools`,
> `workspace`, `tasks`, `desktop`, `serve`, `config`, `setup`, `doctor`,
> `maintenance`, `auth`, `image`, `exec`, `token`, `link`, `open`), and
> `pantheon <namespace> --help` lists that namespace's subcommands.

## Conventions

- Exit 0 means it worked. Exit 1 means something failed (the message names an error code like `SAFE_STALE`). Exit 2 means you used it wrong.
- Flags are `--flag value` or `--flag=value`. Boolean flags (`--yes`) take no value.
- `PANTHEON_DATA_DIR` changes the data folder (default `~/.pantheon`) for every command.
- Commands that print JSON are for scripts: `doctor`, `audit`, `mcp list --json`, `repair --json`. Everything else prints for humans.

## Start

```sh
pantheon                      # open the app (needs a real terminal)
pantheon --resume [id]        # open the app on a past conversation
pantheon --temporary [prompt] # in-memory chat; nothing is written to disk
pantheon --help | --version
```

## Talk to it

```sh
pantheon run --say "text" [--taskID <id>] [--agent PROFILE] [--mode plan|build]
pantheon run --say "fix the test" --output-format text|json|plain
pantheon run --say - < prompt.txt --output-format json      # stdin, never argv
pantheon run --say "add a test" --print > notes.md          # answer only
pantheon run --taskID <id> --resume                         # continue a run
pantheon run --taskID <id> --grant <scope> [--grant-choice once|always] [--no-resume]
pantheon run --taskID <id> --deny  <scope> [--no-resume]
pantheon run --taskID <id> --say "text" [--synthetic|--tool NAME|--fail CODE]
pantheon exec "text" [--json|--plain|--text] [--agent PROFILE] [--model P/M]
pantheon exec - < prompt.txt        # one headless prompt, JSON out by default
pantheon link <session-id>          # print pantheon://session/<id>
pantheon open pantheon://session/<id> [message]
pantheon token create [name] | list | revoke <id|name>
```

`--grant-choice` says how far an out-of-band grant reaches. `once` (the
default) pins it to that one call. `always` also remembers the tool and its exact
arguments, so the same call stops asking in later sessions. `session` is the
app's: it needs a live session to belong to, so the flag refuses it.

`--say` runs a real model turn and prints the answer. `session` is the default
delivery target; `--deliver telegram|discord` sends it to the gateway outbox
instead. Output shapes: `text` (answer then run id, default), `plain` (answer
only, for pipes), `json` (`run_id`, `status`, `answer`). Errors go to stderr in
every shape; in `json` they are a structured object with the status `failed`.

`exec` is the one-prompt spelling of `run --say`: JSON
(`run_id`, `status`, `answer`) on stdout by default, exit 0 when the turn
completed, 1 when it failed, 2 on bad usage. `token create` mints a named
access token for a phone or another client; only its hash is stored, the
token prints once, and `token revoke` takes effect without restarting
`serve`.

`--synthetic` writes ledger events without calling a model. It is the
deterministic path the eval harness and recovery tests use, not a way to get
an answer. `--tool` and `--fail` select it too, since neither has meaning
without a model turn.

## Look at past work

```sh
pantheon runs                     # every conversation, status and title
pantheon runs [--json]            # the same list as JSON on stdout
pantheon runs <run_id> [--metrics]     # the full record, or a line of counts
pantheon audit <run_id> [OUT.jsonl]    # machine-readable record for scripts
pantheon logs [agent|errors|gateway] [-n N] [-f] [--level LVL] [--since DUR] [--grep RE]
```

## Set up

```sh
pantheon setup [--provider P] [--model M] [--api-key-env ENV] [--key SECRET]
               [--memory BACKEND]
               [--fallback-provider P] [--fallback-model M]
pantheon update [--check] [--version TAG] [--repo OWNER/REPO]
pantheon model [--auxiliary KIND]     # pick a provider, keys go to .env
pantheon provider <add|list|remove>            # your custom AI endpoints
pantheon provider models <name>                # fetch that endpoint's model list
pantheon providers                             # everything in the catalog
pantheon fallback <add|list|remove>            # backup models, in order
pantheon doctor [<plugin_dir>] [--workspace <dir>] [--ping|--verbose|--json]
pantheon repair [--dry-run] [--json]           # fix what can be fixed safely
pantheon reset [--config|--state|--everything] [--yes]  # typed confirmation unless --yes
```

`doctor` only diagnoses. `repair` actually fixes things. `reset --state` refuses while a run is in progress.

`pantheon setup` is safe to run again: on a configured install it opens on the current settings, offers keep-everything / change-the-model / reconfigure-everything, starts each screen on the answer that is already set, and shows what it is about to change before it writes. A section is only written when its screen ran, so `[mcp]`, `[tools]` and anything you added by hand stay as they are. It never touches conversations, memory or agent profiles. The live model list is fetched on a screen of its own, and Esc there uses the curated catalog instead. When it finishes, Enter opens the session and Esc returns to the shell; with `--provider`/`--model` (or no terminal) it prints the result and exits.

## Memory

```sh
pantheon memory import [FILE] | export [FILE] | sync [FILE]   # default MEMORY.md
pantheon memory list | recall QUERY | put KEY VALUE | confirm KEY
pantheon memory backend list | select NAME [k=v ...] | scaffold NAME [http|stdio]
pantheon memory vault search QUERY | read PATH | list [CATEGORY]
```

`recall --ns NAME` (or `--ns '*'`) reads another agent's memories. `sync` refuses if there is a conflict.

## Extend

```sh
pantheon skills list [<term>...]|info <name>|doctor
pantheon skills import <name>          # from this machine, a URL, a repo, clawhub, hermes
pantheon skills update [<name>]        # bundled copies to this build; local edits kept
pantheon skills uninstall <name>       # only a skill this install imported
pantheon plugins list [<term>...]|info <name>
pantheon plugins install <name> [--approve|--disabled]  # clone pinned, approval card, then approve+enable, keep disabled, or cancel
pantheon plugins update <name>|--all   # re-install at the sha the catalog pins today
pantheon plugins uninstall <name>      # directory + [plugins.<name>] entry
pantheon plugins approve <name>|revoke <name>|enable|disable <name>
pantheon extensions                       # what actually loaded
pantheon hook <name> [--session S] [--platform P]
pantheon mcp list [--json]                 # declared MCP servers
pantheon mcp add <name> (--command CMD [--arg A]... | --url URL) [--env K=V]...
                       [--header NAME=VALUE] [--transport stdio|sse|http]
                       [--timeout SECS] [--auth oauth]
pantheon mcp remove <name>|test <name> [--json]
pantheon migrate <detect|show|plan|apply|validate> <hermes|openclaw|omp|claude> [path]
               [--kind K] [--json] [--yes] [--merge-providers]
```

`migrate apply` is the only one that writes (`backup, apply, check`, needs `--yes` or the source name typed out).

## Unattended work

```sh
pantheon schedule <task> [--every 30m | --cron "*/5 * * * *"] [--agent N] [--model M] [--provider P]
               [--timeout 10m] [--overlap skip|replace|queue]
pantheon schedule list|pause|resume|cancel|run <id>
pantheon schedule tick [--watch]      # fire due jobs now; --watch keeps looping
pantheon swarm status [<id>] | list   # query recorded collaborations (read-only)
pantheon swarm <N> "<task>" [--roles a,b] [--worktree] [--keep-worktrees]
pantheon gateway start|restart|stop|status|run [discord|telegram]
pantheon serve [--port N] [--host H]      # the local web page + API
pantheon pipeline --spec "task" [RUN_ID]
pantheon pipeline RUN_ID --approve plan|review | --deny plan|review
```

`pantheon swarm --worktree` creates a private git worktree per agent and binds
each turn's file tools to that tree, so agents editing the same code cannot
overwrite each other. Worktrees are removed after the run; `--keep-worktrees`
preserves them for review. Both flags require a git checkout.

## Environment variables

| Variable | What it does |
|---|---|
| `PANTHEON_DATA_DIR` | Data folder (default `~/.pantheon`) |
| `PANTHEON_REPO` | Release repo for the installer and `update` |
| `PANTHEON_VERSION` | Pin an installer version |
| `PANTHEON_LOG_LEVEL` | `debug` / `info` (default) / `warning` / `error` |
| `PANTHEON_PROVIDER` / `PANTHEON_MODEL` | Default model when nothing else is set |
| `PANTHEON_REASONING` | How hard it thinks: `off` (default), `minimal`, `low`, `medium`, `high`, `xhigh`, `max` |
| `PANTHEON_API_KEY` | API key fallback |
| `PANTHEON_DISCORD_TOKEN` / `PANTHEON_TELEGRAM_BOT_TOKEN` | Chat app tokens |
| `PANTHEON_GATEWAY_ALLOW` | **Required** for the gateway: who may talk to it |
| `PANTHEON_SERVE_TOKEN` | Password for `serve` |
| `PANTHEON_MEMORY_NAMESPACE` | Namespace for memory commands (default `anonymous`) |
| `PANTHEON_EXT_DIR` / `PANTHEON_SKILLS_DIR` | Where plugins live / extra skill folder |
| `PANTHEON_HTTP_TIMEOUT_MS` | How long to wait for the AI (default 120000) |
| `PANTHEON_STALL_BUDGET_MS` | Watchdog patience (default 30000) |
| `PANTHEON_RUN_LEASE_TTL_MS` | Run ownership timeout (default 30000) |
| `PANTHEON_PIPELINE_EVAL` | `=1` turns on the strict pipeline checker |
| `PANTHEON_KEY_<NAME>` | Backup keys (`k1,k2` rotate on 401/403/429) |
| `PANTHEON_<AUX>_PROVIDER` / `PANTHEON_<AUX>_MODEL` | Helper model overrides (JUDGE, COMPRESSION, TITLEGEN, EMBEDDINGS, SEARCH_SYNTHESIS, VISION, VIDEO, SCHEDULED, MCP_SYNTHESIS, EXTRACTION, RERANK, PLANNER, REPAIR, VERIFY, REFLECTION, CONSOLIDATION, NIGHTLY) |
