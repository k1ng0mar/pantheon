# Troubleshooting

- `pantheon doctor` is the first check. It reports by subsystem:
  runtime, providers, memory, tools, security, config. Exit 0
  healthy, 1 degraded, 2 bad args, 3 incomplete. `pantheon doctor
  --check <subsystem>` narrows it, `--ping` probes the configured
  provider.
- `pantheon doctor` is not a fix command. `pantheon doctor repair`
  runs repair, and `pantheon repair` is the separate repair verb.
- Terminal errors name the configured backend. `EXEC_BACKEND_UNCONFIGURED`
  means no explicit choice was saved, and `EXEC_BACKEND_INVALID` means the
  saved backend is not `direct` or `ssh`. Run `pantheon setup` and choose
  Local or SSH; never edit a legacy `[sandbox]` table by hand.
- "No channel tokens set, gateway is idle" means no token is set,
  not that the gateway is broken.
- "Nightly pass disabled" means nightly is off by default, not
  that it failed.
- A skill that does not load is usually a parse failure: no
  frontmatter, bad YAML, no name, or one bad `exec:` entry fails
  the whole skill. `pantheon tools skills doctor` gives the
  per-skill breakdown.
- If a tool is missing from a session, check `load_tools` first.
  Tools load progressively, a missing tool may only need a search,
  not a reinstall.
- Logs are in `<data_dir>/logs/`: `agent.log`, `errors.log`,
  `gateway.log`.
