# harness: CLI harnesses as Pantheon tools

A bundled tool plugin, native. No subprocess runner: the three tools are
implemented in-process in `pantheon-tools` (`crates/pantheon-tools/src/harness.rs`),
and this directory is only the registry entry. It exists so the harness
shows up in `pantheon plugins list` and can be turned off like any other
bundled plugin (`pantheon plugins disable harness`, the TUI toggle screen,
the agent's `enable_plugin` tool). Off means the tools are not registered,
cannot run, and no harness defs are loaded. On is the default.

## What it does

- `harness_list`: list the installed harnesses and the tools each one offers.
- `harness_session`: open, list, or close a session against a target file.
- `harness_run`: run one harness tool against an open session.

A harness drives one outside app through its own binary and returns JSON,
instead of one MCP server per app. A harness is a JSON def: name, app,
binary, and one tool per operation, each an argv template. `{target}` is
the session target, `{input}` is the caller's input string. No shell is
ever involved: argv goes to the binary as a list.

## Defs

Harness defs live in `<data_dir>/harnesses/`, one subdir per harness with
a `harness.json` inside. The sqlite proof harness ships in the binary
(`crates/pantheon-tools/bundled-harnesses/sqlite/`) and is used when the
dir holds no def of the same name. A def in the dir wins over the bundled
one; a def that fails to parse is counted and left out.

## Capabilities

`harness_list` and `harness_session` need FilesystemRead. `harness_run`
needs ShellExecute, plus FilesystemWrite for write tools (a read-only
tool also rejects non-read input before it spawns).
