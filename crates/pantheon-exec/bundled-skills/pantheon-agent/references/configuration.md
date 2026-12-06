# Configuration

Config lives at `<data_dir>/config.toml`. It holds settings, never
secrets. Provider keys live in `<data_dir>/.env`.

- `pantheon config set <dotted.key> <value>` sets one scalar key.
  Booleans, ints, and floats are inferred, quote to force a string.
  Arrays and tables need `config edit`.
- `pantheon config get <dotted.key>` reads one key.
- `pantheon config edit` opens the file in an editor, `$PANTHEON_EDITOR`,
  then `$VISUAL`, then `$EDITOR`, then `vi`, then `nano`. It edits a
  staging copy, validates, then replaces the live file, keeping
  `config.toml.bak`.
- `pantheon config path` prints the file path.
- Writes are format preserving and atomic, temp file plus fsync plus
  rename. Unknown keys are rejected against the real schema.
- The dashboard also has a config endpoint, but it rewrites from
  parsed form and loses comments. Prefer the CLI.
- `[nightly]` is the authoritative nightly section. Nightly is off
  by default. Default schedule is `0 3 * * *` when enabled.
- `[tui]` holds TUI settings such as the theme. There is no vim
  mode, it was removed entirely.
