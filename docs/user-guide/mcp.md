# MCP servers

MCP (Model Context Protocol) servers are third-party programs that give the agent extra tools: a GitHub server, a database server, a codebase index, anything that speaks the protocol. Pantheon launches them (or connects to them over the network) and hands each of their tools to the model as `mcp_<server>_<tool>` - so the `echo` tool on a server you named `github` becomes `mcp_github_echo`.

## Declaring servers

Add them to `config.toml` (see [Configuration](../reference/configuration.md#mcp-servers)):

```toml
[mcp.servers.github]
transport = "http"
url = "http://localhost:8080/mcp"

[mcp.servers.github.env]
GITHUB_TOKEN = "env:GITHUB_TOKEN"
```

A stdio server runs with host network by default, like any local program you chose to run. Set `network = false` in its table to spawn it offline instead. The setting is part of the approval hash below, and approvals recorded before network defaulted on are still honoured, so existing servers do not need re-approving to keep working.

Servers imported from another agent setup by `pantheon migrate apply` also work: their declarations live under `<data_dir>/mcp/*.json` and fill in any names the config section doesn't define. The config section always wins on a name clash.

A codebase index is not special: it's just another `[mcp.servers.<name>]` entry pointing at whatever MCP server indexes your repo. There is no bespoke codebase-memory integration to configure.

When you add one with overlapping tools, a name collision is resolved by a
suffix (`mcp_<server>_<tool>_2`, `_3`, …) rather than overwriting a native or
another server's tool. Choose the tool by purpose instead: Pantheon's own
`codebase.*` for symbol-level navigation during a change, a third-party graph
such as Graphify for a mixed corpus, cross-language documents, and questions
you want to ask again later. Third-party graphs also carry `McpUnclassified`
status, so their calls park for approval by default, and may write their
output (e.g. `graphify-out/`) inside the checkout.

## Adding and testing a server

The CLI writes the same table you would type, so there is no second format to learn:

```sh
pantheon mcp add github --command npx --arg -y --arg @modelcontextprotocol/server-github \
  --env GITHUB_TOKEN=env:GITHUB_TOKEN
pantheon mcp add docs --url https://mcp.example.com/mcp --transport http
pantheon mcp test github          # connect, list its tools, disconnect
pantheon mcp remove github        # the table and its recorded approval
```

`add` refuses a server it cannot launch (no command or URL, both at once, an unknown transport, a zero timeout) before it touches `config.toml`, and it names the next step: `approve`. Adding enables the server but never approves it - approval is the separate, explicit step below.

`test` is the check `add` cannot make for you: it connects, asks the server for its tool list, prints it (`--json` for scripts), and shuts the child down again. A server that fails to answer here will fail to answer for the agent, and it is cheaper to find that out now. `test` needs the approval below first: an unapproved server refuses to connect, including for a test.

`remove` deletes only a config-defined server. One that came from a migration declaration is refused with the file to edit, because `migrate apply` would write it back.

## Approving servers

Nothing runs until you say so. `pantheon mcp approve <name>` shows you exactly what would launch (or where it would connect) and asks you to type the server name to confirm:

```sh
pantheon mcp approve github
```

The approval is bound to three things: the server's name, the version it reports, and a hash of what would run (the binary and its script arguments for `stdio`, the endpoint URL for remote servers). Upgrade the server or change its arguments and the approval stops matching - you're asked again. To see what's declared and whether it's approved: `pantheon mcp list`.

Approval is one of three gates, and all three are deliberate. The server must also be enabled (`enabled = true`, which `add` writes), and the session policy must allow the `mcp.enable` capability before a stdio server spawns: by default it parks for approval, and a spawn cannot park, so the server simply does not launch and `pantheon mcp status` shows `mcp.enable requires approval`. Set it to allow in `/permissions`, or in `<data_dir>/policy.toml`:

```toml
[[rules]]
capability = "mcp.enable"
decision = "allow"
```

Third-party tool calls then park for approval individually (`mcp.unclassified`) until you grant them, in the session or with `pantheon run --taskID <id> --grant '<scope>'`.

Secrets a server needs go in its `env` map as `"env:NAME"` references. They resolve from your vault (or environment) when the server launches and are never printed - `mcp list` and the dashboard only ever show variable *names*.

## Supplementary sources and corpus graphs

Agent Reach, Graphify and similar tools are ordinary third-party MCP or CLI
integrations, not Pantheon's own memory or codebase tools. The existing
`codebase.index`, `codebase.search`, `codebase.callers`, `codebase.callees`
and `codebase.overview` tools remain the first choice for Rust symbol
navigation: they read the current checkout with no third-party model involved.
Graphify is for cross-language work and a mixed corpus of docs, papers and
images; its graph is persistent, but every inferred edge must be treated as
a lead rather than a code fact. It is not enabled by default, and its
`graphify-out/` directory belongs in `.gitignore` so generated graphs do not
appear in diffs or turn changes.

## Composio: the SaaS tool catalog

Composio exposes Gmail, Slack, Notion, Linear, GitHub and hundreds of other
apps through one remote MCP server. Pantheon's existing MCP stack supports
both ways in: static API-key headers and MCP OAuth over streamable HTTP.

**Composio Connect**, the shared server:

```toml
[mcp.servers.composio]
transport = "http"
url = "https://connect.composio.dev/mcp"
auth = "oauth"
```

With `auth = "oauth"`, Pantheon discovers the server's protected-resource
metadata, uses dynamic client registration when needed, and opens the Composio
sign-in in a browser. Adding the server still requires the normal explicit
`pantheon mcp approve composio`. An alternative for clients that cannot use
OAuth is Composio's API-key header:

```toml
[mcp.servers.composio]
transport = "http"
url = "https://connect.composio.dev/mcp"
headers = { "x-consumer-api-key" = "env:COMPOSIO_API_KEY" }
```

**A per-user session endpoint**, created with Composio's SDK or API, uses the
session's own URL and its exported headers. Pantheon can consume those headers
directly — no Composio SDK is needed in the agent runtime:

```toml
[mcp.servers.composio-session]
transport = "http"
url = "<session.mcp.url>"
headers = { "x-api-key" = "env:COMPOSIO_API_KEY" }
```

Composio's meta-tools discover and execute app tools at runtime, so hundreds
of tool definitions do not enter the agent's context. Their tools still pass
through Pantheon's MCP approval and namespace machinery. A remote MCP
integration is also a network trust boundary: review what the server can do,
keep approvals for actions that need them, and note that Composio's own
`beforeExecute`/`afterExecute` SDK hooks do not run on the MCP route.

Pantheon's tests do not exercise Composio's OAuth sign-in: that leg needs your
Composio account and a real browser. The header and session-endpoint paths use
the same MCP transport as any other server, so they test like one.

## Watching them run

- `pantheon mcp list` - declared servers, transports, approval state.
- `pantheon mcp status` - live snapshot: status, tool counts, connects, failures.
- `pantheon mcp health <name>` - detail for one server, including the last error.
- `pantheon mcp enable|disable <name>` - toggle a declared server (config-defined servers are toggled in `config.toml`).
- Inside the TUI: `/mcp reload` re-reads config + declarations and hands the new specs to the launcher without dropping your session.

The dashboard's MCP page shows the same merged view with live health. A server that keeps failing backs off (2s, doubling, capped at 5 minutes) instead of hammering retries; a server that dies mid-call gets one reconnect and one retry, then the error goes to the model like any other tool failure.
