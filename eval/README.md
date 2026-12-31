# Pantheon eval harness

Regression suite derived from real Pantheon features and from behaviors
in the history of the Hermes agent that Pantheon migrates from.

Stdlib-only (`python3 eval/run.py`); drives the real `pantheon` CLI built
from this workspace. Every case runs in a fresh environment
(`PANTHEON_DATA_DIR`/`PANTHEON_EXT_DIR` under a temp dir), so re-running
never inherits state from a previous run.

## Usage

```bash
cargo build --locked -p pantheon-tui    # or point PANTHEON_BIN at an existing binary
python3 eval/run.py                # run all active cases
python3 eval/run.py --list         # show cases + why they would skip
python3 eval/run.py --only <id>    # run a single case
python3 eval/run.py --cargo-tests  # gate on `cargo test --workspace` first
```

Exit code is 0 only when every non-skipped case passes - wire it into CI
or a pre-merge hook as the feature gate.

## Current cases (31)

The authoritative list is `eval/cases.json`; the table below is a summary
and drifts when cases are added. `python3 eval/run.py --list` prints the
live set with per-case skip reasons.

| Case | Origin |
|---|---|
| run-completes-and-logs | cli: supervisor run lifecycle; Hermes session runs |
| logs-unknown-run-is-empty | cli: offline log replay path |
| run-failure-records-code | cli: structured errors (recovery classes) |
| rerun-of-completed-run-keeps-history | cli: append-only ledger semantics |
| hook-fires-and-dedups-per-session | Hermes history: once-per-session plugins (anti-ai-writing) |
| hook-stays-silent-without-plugins | Hermes port: time-gap plugin, since removed; native [temporal] covers the behavior |
| doctor-rejects-missing-manifest | Hermes history: OpenClaw silent-death preflights |
| doctor-rejects-ts-entry | doctor flags TS_ENTRY |
| doctor-accepts-valid-plugin | eval/fixtures/time-gap-plugin (sample Python plugin; the bundled time-gap plugin was removed once [temporal] made it native) |
| compaction-keeps-head-and-tail | cli: noisegate-style compaction in pantheon-exec |
| audit-exports-valid-jsonl | cli: JSONL audit log, eval interface |
| memory-put-recall-roundtrip | feature: native memory wiring |
| plugins-list-shows-bundled-set | feature: plugin discovery |
| setup-writes-complete-config | setup: onboarding |
| doctor-system-form-fails-without-config | setup: system doctor |
| setup-reset-roundtrip | setup: scoped reset |
| config-invalid-toml-is-reported-loudly | setup: config validation |
| swarm-spawn-refuses-without-ledger-writes | regression: spawn path created `running` runs with no worker; refusal must precede any ledger write |
| send-home-posts-to-home-session | send: /send + CLI push a message to a gateway surface |
| send-mobile-posts-to-home-session | send: /send + CLI push a message to a gateway surface |
| send-rejects-unknown-target | send: unknown targets are loud errors, never silent |
| send-telegram-loud-without-token | send: missing tokens are loud errors, never silent |
| harness-single-tool-edit | harness: single feature per session with a clean final state |
| harness-reset-handoff | harness: structured reset carries task state across sessions |
| coding-tools-gated-and-confined | coding surface: native search, structured edit, capability gate |
| project-instructions-discovered | coding surface: project instruction files, trust boundary |
| codegraph-multilanguage | coding surface: language-agnostic symbol graph |
| lsp-navigation-formatters | coding surface: go-to-definition, references, outline |
| run-headless-flag-surface | coding surface: headless UX |
| coding-doctor-checks | coding surface: doctor preflight for a coding workspace |
| worktree-isolated-swarm | coding surface: isolated swarms |

The compaction case mirrors `pantheon-exec::compact_output` (default
policy: head 60 / max 200 lines / 64 KiB, FNV-1a hash of the dropped
middle) in the runner, so a change to the Rust compaction behavior that
breaks the documented contract fails the eval even though no CLI command
exposes compaction yet.

## Adding a case

Append to `eval/cases.json`:

```json
{
  "id": "unique-id",
  "title": "what behavior is pinned",
  "origin": "where the behavior comes from",
  "commands": [["run", "--id", "demo", "--say", "hi"]],
  "expect": { "unique-id": ["demo"] },
  "post": [["runs", "demo", "contains:started"]]
}
```

- `commands`: argv lists; first command's stdout is checked against
  `expect["<id>"]`, command *n* against `expect["<id>__<n>"]`. Harness
  probes: `_compact <file>` (compaction mirror), `_audit_check <file>`
  (JSONL trajectory check), `_break_config <text>` (writes a broken
  config.toml into the sandbox), and `_cargo_test <spec>` to run a Rust
  test. The spec is `<crate>:<filter>` (substring of the test path) or
  `<crate>:--test=<target>` (one integration test target); a filter that
  matches zero tests fails the case.
- `expect` assertions: `contains:X` (or bare string), `equals:X`,
  `ANY`, and `not:` prefix to invert.
- `post`: extra CLI checks after the main commands; last element is an
  assertion, or `exists:<path>` to check the case's filesystem.
- `expect_fail`: command indices expected to exit non-zero.
- `setup`: `dirs` + `files` materialized in the case environment;
  `#GENERATE_LINES:N` content expands to `line 0..N-1`.
- Placeholders: `<TMP>` = case environment dir, `<VENDOR>` = `vendor/`.
- `skip`: reason string (`needs binary`, `python3`, `cargo`) to skip when the
  prerequisite is missing. Cases with CLI commands skip automatically when
  no built binary is found, so the harness degrades cleanly on a machine
  without a build.

Add one case per regression that ever bit a real session.
