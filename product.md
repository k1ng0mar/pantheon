# Pantheon

> Your AI. Your way of working.
> An open, general-purpose AI agent harness.

Pantheon turns a model you choose into an agent you control. You connect a
provider, give the agent tools, and put it to work on your own machine. It
handles sessions, memory, permissions and recovery. You decide what the agent
does and what it can reach.

No cloud account. No server to keep alive. One binary and a config file in
your home directory.

## What it is

Pantheon is a Rust workspace that ships as one binary. The runtime owns the
session lifecycle, approvals, recovery and a durable event ledger. The model
is one replaceable part inside it. Swap providers, restart the machine, close
the app: the assistant stays the same, and everything it learned stays with
it.

Coding is a capability here, not the identity. The same agent can research,
write, schedule and operate tools. Four groups recognize themselves in it:

| You want to | What that looks like |
| --- | --- |
| Get everyday work off your plate | Organize information, research a topic, handle repetitive tasks, keep track of what you asked last week |
| Run a small business or a team | Automate admin work, process documents, keep recurring jobs on schedule, connect tools you already use |
| Build software | Debug, review changes, manage a repository, run tests, work across several models without rebuilding your setup |
| Build something specialized | Gather sources, run scheduled research, add plugins and skills, shape an agent around a workflow nobody else has |

The common thread: you have work you want done, and you would rather do it
with an agent than build an agent framework first.

## How you use it

Every surface drives the same assistant off the same record. Pick the one that
fits the moment.

| Surface | What it is |
| --- | --- |
| Terminal app | A full screen interface, not a chat box in a shell. Pick a provider, pick a model, get to work. |
| CLI verbs | One-shot tasks and operations. `pantheon run` for a single task, `pantheon setup`, `pantheon doctor`, `pantheon update`. |
| Desktop | A Tauri workspace: the same agent in a task board, a file view and a diff review. Shipped as a first-party client. |
| Mobile app | A companion client built against the same API, including the swarm page. |
| Web dashboard | `pantheon serve` exposes the dashboard and AG-UI surface on one port, with a config editor, schedules and logs. |
| Chat gateways | Drive the agent from Discord or Telegram, with allowlists and delivery handling. |
| JSON-RPC API | The runtime speaks JSON-RPC over `serve`/`rpc`, so external surfaces can drive it directly. |

On the desktop, access modes select a Pantheon policy: Standard, Accept edits,
Plan mode (read-only, enforced by the host), and Full access (answers prompts
for you but still obeys the runtime's own gate).

## What it does

Capabilities come from tools granted to the agent, each mapped to a
capability the permission system enforces. Knowing something never means being
allowed to do it: skills, memories and tool descriptions inform the model;
only policy permits.

- **Tools and execution.** File, shell, git and browser tools run through the
  configured Direct or SSH execution backend. There is no per-command
  sandbox: children inherit the local or remote user's operating-system
  permissions. File writes go through atomic apply with checkpoints and rollback.
- **Providers and models.** OpenAI-compatible, Anthropic, Gemini, custom and
  templated cloud endpoints. The agent never picks its own model: you set a
  default, a failure-only backup chain, and small specialist models for
  specific jobs (judge, compression, titles, embeddings, vision, scheduled
  runs). Switch mid-conversation with `/model`; the conversation and memory
  carry over.
- **Memory.** Five layers behind one write path, with a trust tier and an
  origin on every record. Switching backends never moves data.
- **Recovery and durability.** Every turn, tool call and approval is appended
  to a SQLite event ledger. Close the app and the run picks up from the ledger,
  not a transcript. Writes are redacted as they land.
- **Scheduling.** Cron, one-shot and interval jobs claim their ticks through a
  table that survives restarts, so a job does not fire twice.
- **Swarms and subagents.** Fan one task out to N subagents in parallel, run a
  judge pass over their transcripts, and bound retries with judge feedback.
- **Design Studio.** HTML artboards in the checkout, with design systems, a
  model-free quality gate, a critic, versions and export.
- **Image generation.** Provider-agnostic, with editing, upscaling and spend
  accounting, under `[image]` and `pantheon image`.
- **Web and browser.** Web search and browser automation as tool surfaces.
- **Skills and plugins.** Skills are portable know-how; plugins are code:
  hooks and new tools through a manifest and a stdio contract. Third-party
  plugins run only after recorded approval.
- **MCP servers.** Talk to third-party systems over Model Context Protocol,
  projected to capabilities with their approvals kept separate.
- **Device sharing.** With permission, read data a phone has uploaded and
  queue commands for it. Every write waits for approval.
- **Agent-native UI.** Tools publish typed UI documents to the dashboard and
  mobile app, including suggestion chips and checklists that answer back.

## Architecture

Small at the center, huge at the edges. The model is one replaceable part;
the center owns state, permissions and recovery, and everything else plugs
in.

```
                 CLI / TUI / Web / API / Gateways
                                   |
                    RUNTIME API (JSON-RPC + events)
                                   |
                               SUPERVISOR
              runs · permissions · approvals · recovery
              quotas · scheduling
                   +---------------+----------------+
              AGENT ENGINE                  EXECUTION ENGINE
         parents · specialists           tools · processes
         swarms · delegation             execution · files/git
                                             browser/MCP
                   +---------------+----------------+
                           PERMISSION PLANE
                  tools · skills · extensions · MCP
                                       |
                           PROVIDER ABSTRACTION
                    models · search · voice · embeddings
                                       |
              Memory · Storage · Secrets · Scheduler
```

### The supervisor

The supervisor owns conversations, approvals, scheduling and crash recovery.
Every meaningful change is recorded as an `Event` in a SQLite database; that
record is the source of truth for replays, debugging and recovery. Only one
supervisor can drive a run at a time, enforced with leases and heartbeats, so
a crash cannot leave a run half-owned by a dead process.

### The agent engine

The loop is `receive, load state, build context, infer, interpret, execute,
observe, update state, continue`, with a permission check at every tool call
(Allow, Deny or Ask). Denials and approvals are written into the conversation
as normal events, not crashes. Budgets bound the number of turns and tool
calls, and agent delegation runs under runtime caps.

### The permission plane

Fine-grained capabilities (`filesystem.read`, `filesystem.write`,
`shell.execute`, `git.push`, `memory.write`, `agent.spawn`, and so on) are
mapped through per-agent policies and role maps. A tool declaring a capability
is not the same thing as being granted it: skills, memories and tool
descriptions inform the model, but only the policy permits an action.
Approvals pause a run and can be granted from the terminal, the web UI or a
chat gateway.

### The execution engine

Tools run through the configured Direct or SSH execution backend. There is
no per-command sandbox: Direct children inherit the local user's normal
operating-system permissions, and SSH children inherit the remote user's.
The runtime keeps generic hygiene around them - scrubbed environments,
resource limits, timeouts, bounded output, and process-group cleanup - but
those are not filesystem or network isolation. Tool plugins use the standard
or constrained resource profile chosen by their manifest. File writes go
through atomic apply with checkpoints and rollback, and the checkpoints live
under `safewrite/`.

### Provider abstraction

Transport adapters only. OpenAI-compatible and Anthropic protocols sit behind
one model-turn interface, with no SDKs above the provider crate. Model policy
is a default, a failure-only backup chain, and small specialist models for
specific jobs. There is no routing: agents never pick models.

### Memory and storage

Five memory layers (global, agent, project, task, ephemeral) sit behind one
write path: suggest, permission, label the source, validate, store. Records
keep a trust tier and a source. Outside material is clamped to Untrusted, and
writes are scanned for secret patterns, so memory informs the agent without
granting it authority. Storage is SQLite by default: the event record, durable
operation state and a session-search index all live in one file. Keyword
search is FTS5/BM25; pin an embeddings model to add a semantic layer.

### Secrets

Secrets resolve where they are used, through a broker that tries the OS
keychain, then an encrypted file, then the environment. Values never appear in
prompts, logs or the record. Config names the variables; the values stay
outside it, under `<data_dir>/.env`.

### Scheduler

Cron, one-shot and interval jobs claim their ticks through a durable table, so
a job cannot fire twice just because the process came back.

### Swarms

Multi-agent fan-out: one task, N subagents in parallel, a judge pass over
their transcripts, and bounded retries with judge feedback. Fan out by count
(1 to 8 generic subagents) or by named agent profiles. The runtime crate owns
the orchestration; the dashboard exposes the whole lifecycle over HTTP.

### Design Studio

Artboards are HTML files in the checkout under `.pantheon/design/`, so turn
changes, diffs and worktree merges cover them like any other file. Around them
is the Design Studio: artifact types and their build contracts, design systems
with measured contrast, a model-free gate and its repairs, versions and
export. The gate has two halves. The static half reads HTML and CSS and needs
nothing else. The rendered half reads what a browser measured at real widths,
and the crate never drives that browser itself: a host implements a renderer
seam, so a machine with no browser reports `render-unverified` as a finding
instead of a silent pass. The critic works the same way: the crate owns the
rubric and the answer shape, the host makes the auxiliary model call. The
document and its history have different lifetimes: the file belongs to the
checkout, while versions, gate runs and slider values belong to the surface,
in `design.db`.

### Nightly self-improvement

One ledger scan feeds signal proposals (skill, persona, lesson) and memory
promotion, with eval-gating, replay validation (strict improvement),
approvals, application and an audit trail. A failing proposal runs through a
bounded fix loop; after the bound it is marked `NeedsAttention` and recorded,
never queued and never applied. This is driven by the TUI and replaces the
older reflect and consolidate split.

### Migration

`pantheon migrate hermes|openclaw|omp|claude` detects, plans, approves, backs
up, applies and validates. The apply is transactional: stage, validate,
commit. Everything found is imported or archived with a reason, nothing is
silently dropped, and credentials are written only to `<data_dir>/.env`.

### Extensions

Two tiers: skills (knowledge) and extensions (code). Plugins ship a manifest
and code, talking one JSON line at a time. Most hooks fail open: if a plugin
crashes, times out or returns garbage, the hook is skipped and the
conversation continues. The permission hook fails closed, because it can deny
tool calls. Three crashes in a row disables the plugin for the session. A
third-party plugin never runs until you explicitly approve it, and the
approval binds the plugin name, version and a content hash, so any change
lapses it and asks again.

## Data directory

Everything lives under `$PANTHEON_DATA_DIR` or `~/.pantheon/`, so backing up
this folder backs up everything.

| Path | What it is |
| --- | --- |
| `config.toml` | The settings file. Setup writes it, doctor checks it |
| `.env` | Your keys, readable only by you |
| `ledger.db` | The record of everything that happened |
| `memory.db` | What it remembers |
| `memory-backend.toml` | Chosen memory backend |
| `design.db` | Artboard versions, gate runs and slider values |
| `extensions/` | Installed plugins |
| `skills/` | Imported skills |
| `design-systems/` | Imported design systems, one folder per name |
| `agents/` | Agent personality files (`AGENTS.md`, `SOUL.md`) |
| `gateway/` | Chat app state and outgoing messages |
| `logs/` | `agent.log`, `errors.log`, `gateway.log` |
| `safewrite/` | File-edit checkpoints, for undoing changes |

## The crate map

A Rust workspace. The runtime owns the center; tools, memory, plugins and the
terminal UI sit at the edges.

| Crate | Role |
| --- | --- |
| `pantheon` | Facade. Re-exports every library crate; nothing depends on it |
| `pantheon-storage` | The record, claims, leases, session search |
| `pantheon-runtime` | Supervisor, recovery, sessions, runtime API (`serve`/`rpc`), swarm coordination |
| `pantheon-api` | Events, errors, capabilities, model policy, identifiers, config document, plugin approval, agent profiles, nightly protocol |
| `pantheon-agent` | Agent loop, permission gate, budgets, capability policy and role maps |
| `pantheon-exec` | Process and file execution engine, skills, plugins, supervision, execution profiles and enforcement |
| `pantheon-tools` | Callable tools and registry (built-ins, memory, vault, session search, skill tools) |
| `pantheon-memory` | Memory layers, write path, backends |
| `pantheon-secrets` | Vaults and broker |
| `pantheon-providers` | Adapters, catalog, backup chain |
| `pantheon-web` | Browser automation and web search |
| `pantheon-design` | Design Studio: artboards, design systems, gate, critic, versions, export |
| `pantheon-mcp` | Token to capability projection |
| `pantheon-extensions` | Hooks, manifests, runners |
| `pantheon-scheduler` | Triggers, durable claims |
| `pantheon-gateway` | Channels, allowlist, delivery |
| `pantheon-migration` | Source importers, foreign-plugin compat adapter |
| `pantheon-dashboard` | Web control plane (config editor, schedules, logs) |
| `pantheon-tui` | The terminal application: interactive session plus non-interactive commands |
| `pantheon-doctor` | Diagnostics engine behind `pantheon doctor` and `GET /api/health` |
| `pantheon-helper` | Self-update handoff binary |
| `pantheon-release-verify` | Offline minisign verification of release archives |
| `pantheon-nightly` | Unified nightly self-improvement |
| `eval` | Behavioral, integration and eval test suite. Not shipped |

## Trust and security

The model never sets policy. Tools declare the capability they need; the
runtime decides whether to allow, deny or pause for a human. A clever prompt
cannot talk its way past the gate, because the gate is not in the prompt.

- Shell and terminal commands run through the configured Direct or SSH
  backend and inherit the local or remote user's operating-system
  permissions. There is no namespace, container, or credential-mask boundary
  around them; approvals remain the human gate.
- Secrets resolve where they are used and never appear in prompts, logs or the
  record.
- Memory writes are scanned for secret patterns.
- Third-party plugins and MCP servers require explicit, recorded approval
  before they run.
- `pantheon doctor` checks config, key, storage and memory, reports the
  configured Direct or SSH terminal backend, and prints every registered
  default with its effective value and source.

## Distribution and updates

- One binary, plus `pantheon-helper` for the updater. Install on Linux, macOS
  and Windows. No VM, no daemon to babysit.
- Signed, verified updates. Release archives carry minisign signatures and
  SHA-256 checksums. `install.sh`, `install.ps1` and `pantheon update` refuse
  an archive that does not verify against a single pinned key.
- Self-update with rollback. `pantheon update` hands off to the detached
  helper, which downloads, verifies and swaps the binary via `rename(2)` and
  keeps the previous version for `pantheon update --rollback`.
- Container option. `docker compose up` runs the dashboard and AG-UI surface
  on one port with data in a volume, as a non-root user under `/data`, probing
  `/agui/health`. The port is loopback-only; put a reverse proxy with real
  authentication in front before exposing it.
- Migration from other harnesses, as described above.

## Platforms and license

- Rust is the only runtime language dependency. Source builds also need a C
  toolchain, clang/libclang, cmake and perl for the `rquickjs` bindgen.
- Release assets for Linux, macOS and Windows on x86_64, and Linux and macOS
  on aarch64. No Windows arm64 CLI build.
- MIT, except where a subdirectory carries its own license. The desktop app
  under `desktop/` is a PandaCode fork, MIT with an attribution requirement.

## Locked decisions

The architecture rests on a set of decisions that are intentional, not
accidental.

1. The runtime owns conversations, state, permissions, execution, recovery and
   events.
2. Model policy is a default, failure-only backups and helper models. No
   routing.
3. Memory writes go suggest, permission, label the source, validate.
4. Secrets resolve where used; values never appear in context or logs.
5. MCP is for talking to outside systems; inside, the native capability API.
6. Durability comes from SQLite-backed state machines, not hope.
7. Skills (knowledge) and extensions (code) stay two separate tiers.
8. Migration keeps provenance; anything unmappable is archived, not dropped.
