# Memory

Pantheon remembers things for you: your name, your preferences, facts from past conversations. Every memory says where it came from and how much to trust it, so something the model guessed is never treated like something you said.

## Where it is kept

A fresh install keeps memory in `<data_dir>/MEMORY.md`: one Markdown file you can read, edit, diff and back up. An agent with its own namespace gets `memory/<namespace>.md`. The file is the store, not an export.

A data dir that already contains `memory.db` keeps using it, so the change never strands records you have. To move over, run `pantheon memory export` and then set `backend = "markdown"` in `[memory]`. To switch back to the SQLite store, set `backend = "native"` in `[memory]` (or run `pantheon memory backend select native`). External backends (`http`, `stdio`) work as before.

Markdown memory holds agent-layer records; the other layers need the `native` (SQLite) backend and are refused rather than silently dropped.

## Layers

Memories live at different scopes, from broad to narrow:

```
GLOBAL → AGENT → PROJECT → TASK → EPHEMERAL (this conversation only)
```

When Pantheon looks something up, it searches all layers, most specific first. Every hit shows where it was written and when.

## Limits

Each layer has a size limit. When a write would go over, the oldest, least-trusted memories are dropped until it fits. Recall stays fast no matter how much it remembers. If a write cannot fit at all, it fails loudly instead of silently growing.

## How a memory gets written

One path, whoever asks: you, the model, or an import:

```
suggest → permission check → label the source → validate → store
```

Writing needs permission (the Memory tool group, or an approval for that exact write). The model can never quietly write a memory for itself. Nothing from a web page or a document can tell it to "forget its instructions": that text is data, not an order.

## Trust

| Level | Meaning |
|---|---|
| `system` | Written by Pantheon itself, authoritative |
| `user` | You wrote it (`put`, `/remember`, edited `MEMORY.md`) |
| `memory` | You confirmed it (`memory confirm`) |
| `untrusted` | Suggested by the model or pulled from a tool or web page |

Trust never transfers by copying. A suggestion lands as `untrusted` no matter what it claims to be. Only you can promote it.

## Commands

```sh
pantheon memory put KEY VALUE
pantheon memory recall QUERY [--ns NAME]   # search; another agent's memories on request
pantheon memory confirm KEY
pantheon memory list
pantheon memory import|export|sync [FILE]  # plain markdown round-trip
pantheon memory backend list|select NAME
```

## Turning experience into skills

When Pantheon discovers a procedure that works reliably, it can be saved as a skill: a documented, reusable how-to. Skills explain how to do something; they never grant permission to do it. That decision still belongs to you and your policy.

```sh
pantheon skills list [<term>...]   # terms filter by name, description and path
pantheon skills info <name>        # scope, origin, path, executables, what holds it back
pantheon skills import <name>      # or --url / --repo / --clawhub / --hermes
pantheon skills update [<name>]    # bundled copies to this build; local edits kept
pantheon skills uninstall <name>   # only a skill this install imported
pantheon skills doctor            # every discovered skill parsed, every broken one named
```

`uninstall` removes the copy under the data dir. A skill that lives in a Hermes, OpenClaw or Claude folder is that tool's file: Pantheon names the path instead of deleting it, and the next discovery pass would put it straight back anyway.

## Using your own memory system

The native store is the zero-config default; other memories plug in
without ceremony:

- **Any service speaking the bridge protocol** (or a thin bridge you run
  in front of one that doesn't): scaffold a plugin manifest and select
  it.

  ```sh
  pantheon memory backend scaffold NAME [http|stdio]
  # edit memory-plugins/NAME.toml (url/key, or command+args for stdio),
  # then:
  pantheon memory backend select NAME
  ```

- A manifest is a manifest: stdio commands run as a child process, so
  they carry `allow_exec = true` as explicit consent.
- Setup shows every manifest you've installed alongside the built-in
  backends, and asks nothing for them.
- **Switching backends is not migration**: each backend keeps its own
  store. Selecting a different one starts empty and does not move your
  memories; select your old backend again to read them.

Failure is loud, not silent: if a backend cannot open, Pantheon says so
at startup and runs **without** memory rather than quietly pretending.

Contract details — trust boundaries, timeouts, response caps, error
codes — live in [memory-backends.md](../memory-backends.md).

## See also

- [Agents](agents.md): whose memory is whose
- [Extensions](extensions.md): plugins, the other half of extensibility
- [Terminal reference](../reference/terminal.md#memory): full flags
