# CLI reference

Public verbs, the only ones `pantheon --help` shows: run, session,
memory, agent, tools, workspace, tasks, desktop, serve, config,
setup, doctor, maintenance, auth, image. Legacy aliases exist for
most of these but are not advertised, and canonical forms are what
to teach.

- `pantheon` opens the TUI, or setup if unconfigured.
- `pantheon run --say "text"` runs one task headless. `--say -`
  reads stdin. `--taskID <id> --resume` resumes a run, `--grant` and
  `--deny` settle approvals, `--resume-recovered` and
  `--discard-recovered` settle a parked recovered run.
- `pantheon --resume <id|"title"|latest> [--in DIR] [message]`,
  `--continue` / `-c` resumes newest, `-r` is the short resume flag.
  Exact run id wins over a title, an ambiguous title errors.
- `pantheon --model PROVIDER/MODEL [--provider NAME]` is session
  only. `--provider` alone keeps the configured model under that
  provider. Also accepted on `run`.
- `pantheon -w` opens a session in a fresh isolated git worktree.
  `pantheon -w -z "task"` runs that one task headlessly in the
  worktree. Cleanup is `pantheon worktree remove <name>`.
- `pantheon agent model` sets the saved default model, interactive
  picker when run bare. `pantheon agent provider` manages providers.
- `pantheon tools plugins <list|info|install|update|uninstall|
  approve|revoke|enable|disable>`. Install accepts `name`,
  `owner/repo`, or a URL.
- `pantheon tools skills <list|info|import|update|uninstall|doctor>`.
- `pantheon tools mcp <list|status|health|add|remove|test|approve|
  enable|disable|resources|templates|read|prompts|prompt|login|
  logout|auth>`.
- `pantheon tasks schedule <task> (--every 30m | --cron '0 9 * * *' |
  --at <time>)`, plus `schedule template <list|get|save|delete>`,
  and `schedule list|pause|resume|cancel|run|tick|prune <id>`.
- `pantheon serve [--port 18789] [--host 127.0.0.1]`, dashboard plus
  AG-UI on one listener, one token. `pantheon serve acp` is ACP over
  stdio.
- `pantheon doctor [--ping] [--verbose] [--json] [--check
  <subsystem>]`. Exit 0 healthy, 1 degraded, 2 bad args, 3
  incomplete. `pantheon doctor repair` runs repair.
- `pantheon config <set|get|edit|path>`. Set is scalars only.
- `pantheon memory <import|export|sync|recall>`, plus reflect and
  consolidate.
- `pantheon workspace worktree` and `pantheon workspace codebase`.
