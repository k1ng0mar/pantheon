# Extensions

Two ways to teach Pantheon new tricks. **Skills** are portable know-how: written instructions for how to do something (see [Memory](memory.md)). **Extensions** are actual code: plugins that run when something happens, or new tools. This page is about extensions.

## Write one

```
my-plugin/
├── plugin.yaml      # describes the plugin (required)
└── __init__.py      # the code (Python)
```

```yaml
name: my-plugin
version: "1.0.0"
provides_hooks:
- pre_llm_call
```

Pantheon sends your code one JSON line, your code answers with one JSON line. Answer `{"context": "..."}` to add background the model should see, or `{}` to stay quiet. Hooks have 10 seconds to answer, so do slow work elsewhere.

## How they behave

- **Most hooks fail open**: if your plugin crashes, times out, or returns garbage, the hook is skipped and the conversation continues. A broken plugin never breaks Pantheon.
- **The permission hook fails closed**: it can deny tool calls, so its failures count as denials.
- Three crashes in a row disables the plugin for the session, loudly. A new session gives it another chance.
- Nothing bypasses your permissions. A plugin's tools need capabilities like any built-in tool.

## Security: approval and privileges

Tool plugins and hook plugins do not have the same isolation, so Pantheon does not make one blanket sandbox claim for both.

- **Tool plugins** (spawned runner processes in `pantheon-exec`) run sandboxed at the manifest level (`high` by default, `very_high` opt in) through immutable content addressed staging plus `build_sandboxed_checked`. Filesystem is read only except the per plugin work directory under the data dir plugin work folder, network is denied unless the manifest declares it, and the child fails closed with `PLUGIN_SANDBOX_UNAVAILABLE` when the wrapper cannot initialize. Same uid ptrace outside the sandbox is not prevented, and non Linux hosts have no namespace backend yet, so the spawn refuses there unless the manifest explicitly opts into direct fallback.
- **Hook plugins** (per-fire child processes in `pantheon-extensions`) run behind the capability policy when one is configured, which is the production path. `PluginEnable` maps to the VeryHigh sandbox level, the runner builds the child through `build_sandboxed_checked`, and a boundary whose wrapper cannot initialize refuses the spawn instead of running un-isolated, unless the direct fallback is explicitly opted in. Their environment is scrubbed to `PATH` plus `PANTHEON_DATA_DIR` when configured. When no policy is configured (standalone and test use only), the hook runner spawns directly, as before.

Because of that, a third-party plugin never runs until you explicitly approve it:

```sh
pantheon extensions approve my-plugin
pantheon plugins approve my-plugin
```

You will see a warning describing exactly what approval means. **Approving is informed consent to the plugin running with your full privileges** - only approve plugins from sources you trust. The approval is recorded (name, version, content hash, timestamp); if the plugin's code changes afterwards, the approval lapses and you are asked again.

Plugins shipped with Pantheon (under `bundled/`) are first-party and don't need approval. Everything else is third-party.

## Bundled plugins: one enablement state

Pantheon ships a set of first-party plugins through the embedded registry (cf-ops, noisegate, hookify, doc-pack, and friends - tool and hook kinds). Like bundled MCP servers, they follow one lifecycle: **disabled by default unless the plugin ships on**, toggleable in the config file, the dashboard, and the mobile app, which all share a single enablement state.

Two hook plugins ship on, because each one only helps if it runs before you think about it, and both are fail-open: `noisegate` (compacts tool output) and `security-guidance` (prepends a short advisory when a tool call carries a known vulnerability pattern). Each one is a Python process per fire, so `pantheon plugins disable <name>` is one command if you would rather pay neither. `hookify` (blocks a dangerous `rm`, warns on a curl-pipe-shell and on writes to sensitive files) and `self-improving-agent` (injects the logging protocol plus the pending-triage note at session start, and books the session end) are opt-in: they ship disabled, so enable one with `pantheon plugins enable <name>`.

One tool plugin ships on: `harness` (drives outside apps through their own binaries and returns JSON, implemented natively in Pantheon). `doc-pack` (create and read Word, Excel and PowerPoint files) and `skill-vetter` (static vetting of a community plugin before you install it) are opt-in: enable one with `pantheon plugins enable <name>` and its schemas join every turn. When enabled, a tool whose Python library is missing fails that one call with the pip package named, so a partial install costs nothing. Everything else is opt-in: another tool plugin adds its schemas to every turn and a workflow plugin claims part of the session, so those arrive only when you ask.

(The separate vendored-extension catalog that once carried the `time-gap` hook is empty - time-gap went native via `[temporal]`, which is on by default with nothing to enable.)

```toml
[plugins.<name>]
enabled = true
```

- The config file is the source of truth. The dashboard's plugin list and the mobile app read and write the same `[plugins.<name>]` entries, so the three surfaces can never disagree.
- A catalog plugin's files are materialized automatically: on startup the runtime copies the shipped source into `<data_dir>/plugins/bundled/<name>/` for tool plugins and `<data_dir>/extensions/bundled/<name>/` for hook plugins (without touching anything already there). Seeding never enables - files sit inert until you flip the flag.
- For a bundled plugin, the config entry wins over the plugin manifest's own `enabled` flag. For a third-party plugin, the approval store (above) remains the gate - unapproved third-party code never loads no matter what any flag says.
- The agent can propose enabling a bundled plugin (embedded registry or vendored catalog), but never silently: the proposal goes through the normal approval flow (the run parks, the request is audit-logged, and the plugin switches on only if you grant). Only bundled names can be proposed - there is no agent path to install arbitrary plugins.

Four bundled skills are worth knowing by name:

- `spec-draft` - interview, argue trade-offs, write `docs/designs/<name>.md`, with no code written in that session.
- `spec-review` - review that document in a fresh context through `delegate`: comprehension, a hostile critic, then implementation readiness, each writing a report file. If `delegate` is unavailable it stops, because a review that remembers the conversation is not that review.
- `harness-setup` - a read-only pass over a repository that recommends at most a couple of automations per category, each naming the Pantheon verb that installs it.
- `laziest-senior-dev` - the ladder (does this need to exist, is it already here, standard library, platform, an installed dependency, one line, the minimum), applied after reading the code the change touches, and never at the cost of validation, error handling, secrets, the capability gate or `--json`.

`spec-draft` and `spec-review` adapt Google's Elephant-Goldfish Model (Apache-2.0); `harness-setup` adapts Anthropic's `claude-code-setup` plugin (Apache-2.0); `laziest-senior-dev` adapts Ponytail (MIT). The text here is Pantheon's own.

## Plugins vs MCPs: the trust distinction

Both extend what the agent can do, and they are trusted completely differently - the approval UI surfaces this on purpose:

- A **plugin** is code Pantheon itself runs on your machine: the runtime loads its manifest and executes it. Tool plugins run as spawned runner processes behind the capability gate, inside the sandbox (High by default, VeryHigh on request) with a scrubbed environment, a private writable work directory and no network unless the manifest enables it. Hook plugins run as per-fire child processes with a scrubbed environment, sandboxed at the VeryHigh level whenever a capability policy is configured and spawned directly only when no policy is configured. See the security section above for which kind gets which isolation.
- An **MCP server** is an out-of-process integration: Pantheon speaks the MCP protocol to it but never executes its code - the server may run on another machine entirely. Trust there is in the endpoint and its configuration, not in shipped code.

## Manage and debug

```sh
pantheon plugins list [<term>...]|info <name>
pantheon plugins install <name>        # from the catalog, at its pinned sha
pantheon plugins update <name>|--all   # re-install at the sha the catalog pins today
pantheon plugins uninstall <name>      # remove the directory and its [plugins] entry
pantheon plugins approve <name>|revoke <name>|enable|disable <name>
pantheon extensions                 # what actually loaded (+ pending approvals)
pantheon extensions approve <name>  # approve a hook extension
pantheon hook <name> [--session S]  # run a hook once and see what it adds
pantheon doctor <plugin_dir>        # preflight check: manifest, hooks, files
```

An update lands disabled and drops the old approval, because new bytes are not the bytes you approved: review it, then `approve` and `enable`. Uninstalling a bundled plugin is refused - `disable` it instead, or the next run would seed it again.

When something does not work, check in this order: `doctor` (usually a typo in the manifest), `extensions` (did it load?), then run the hook by hand (`echo '{"hook":"pre_llm_call",...}' | python3 __init__.py`).

A note on MCP servers: `pantheon mcp` is a full surface — `list`, `add`, `remove`, `enable`, `disable`, `approve`, `status`, `health`, `login`/`logout`/`auth`, and `resources`/`templates`/`prompts` for inspection. Agents reach declared servers through the capability-gated `tools/call` path, with per-server approval, health reporting and backoff; see [MCP](mcp.md).

## See also

- [Memory](memory.md): skills, the knowledge half of extensibility
- [Terminal reference](../reference/terminal.md#extend): plugin and hook commands
- [Architecture](../developer/architecture.md): hooks and capabilities
