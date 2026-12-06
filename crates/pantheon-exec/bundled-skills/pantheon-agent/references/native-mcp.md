# Native MCP

Pantheon speaks MCP as a client, stdio plus HTTP/SSE, protocol
2025-06-18, with older versions accepted.

- `pantheon tools mcp list` shows configured servers.
  `pantheon tools mcp add <name> --command ...` or `--url ...`,
  then `pantheon tools mcp test <name>`, then
  `pantheon tools mcp approve <name>`.
- Servers are declared in config under `[mcp.servers]`, or in
  `<data_dir>/mcp/*.json` files.
- `pantheon tools mcp resources`, `templates`, `read`, `prompts`,
  and `prompt` read server resources and prompts.
- `pantheon tools mcp login` and `logout` manage OAuth for a server.
- MCP tools are loaded progressively, like other tools, not all at
  once into every model call.
