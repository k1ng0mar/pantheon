# Bundled plugins: content contract

This directory is the content side of Pantheon's bundled-plugin
mechanism. **Content workers add plugins by adding directories - no
code changes, no per-plugin hand edits.** The machinery (embedding,
seeding, enable/disable) lives in `build.rs`,
`build-support/gen_plugins.rs`, and `src/plugins.rs`.

## One directory per plugin

```
bundled-plugins/<name>/
```

- `<name>` is the plugin's registry key: ASCII alphanumerics plus
  `-`/`_`, 1..=64 chars. It should match the manifest's `name`.
- Dot-directories (`.foo`) are ignored.

## Exactly one manifest per directory

Each directory holds **either**:

- `manifest.yaml` - a **tool plugin** (Pantheon tool-plugin schema:
  `name`, `description`, `version`, `capabilities`, `env_vars`,
  `runner` default `run.sh`, `enabled`). Its tools are projected into
  the agent's tool registry behind the capability gate. Seeds to
  `<data_dir>/plugins/bundled/<name>/`. A tool plugin whose tools are
  implemented in-process sets `native: true` and has no runner; the
  runtime never spawns it, it only reads the manifest for the registry
  entry, the toggle, and the tool list.
- `plugin.yaml` - a **hook plugin** (extensions shape: `name`,
  `version`, `description`, `provides_hooks` and/or `hooks`). Fired
  per hook point as a child process with a scrubbed environment
  (PATH plus `PANTHEON_DATA_DIR` when configured). Seeds to
  `<data_dir>/extensions/bundled/<name>/`.

A directory with both manifests is skipped with a build warning; a
directory with neither is ignored.

## Text files only

Every file under the directory is embedded into the binary.
Only UTF-8 text files are embedded - anything else (binaries,
images) is skipped with a build warning. Keep plugins source-only.

A sha256 over the (path, content) pairs is embedded per plugin.
Seeding re-hashes the materialized directory and fails closed on
mismatch, so what ships in the binary is exactly what lands on disk.

## Enablement

Seeding is inert: an existing target directory is **never**
overwritten, and most bundled plugins ship disabled. A few ship on
because they are useless unless present from the start: `noisegate`
(compacts noisy tool output), `security-guidance` (advisory review of
tool calls, never blocks), and `harness` (the CLI harness tools).
Everything else ships off, including plugins that write files, fetch
URLs, or persist session logs (`doc-pack`, `skill-vetter`,
`planning-with-files`, `self-improving-agent`, `hookify`): turning one
on is the operator's explicit consent to run its code. The
manifest's `enabled` is the default; the config file's
`[plugins.<name>]` table is the single enablement state
(`pantheon plugins enable <name>`, the dashboard, the TUI toggle
screen, the agent's `enable_plugin` tool). For bundled plugins it
wins over the manifest's own `enabled` flag.

## Trust

A plugin is code Pantheon runs on the operator's machine. Tool
plugins run as spawned runner processes sandboxed at the manifest
level (`high` by default, `very_high` opt in) through immutable
content-addressed staging plus `build_sandboxed_checked`: filesystem
is read-only except the per-plugin work directory, network is denied
unless the manifest declares it, and the spawn fails closed with
`PLUGIN_SANDBOX_UNAVAILABLE` when the wrapper cannot initialize
(there is no direct-spawn fallback unless the manifest opts in).
Hook plugins run behind the capability policy at the VeryHigh sandbox
level whenever a policy is configured, and spawn directly only when
no policy is configured. Bundled plugins are first-party (shipped in
this repo, reviewed in-tree), so they skip the third-party approval
store, but they do not skip enablement: enabling one is consent to
run its code under that gate.
