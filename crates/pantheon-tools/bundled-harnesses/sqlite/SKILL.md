---
name: pantheon-harness-sqlite
description: "Use SQLite through the sqlite harness: open a session, run its tools, read JSON back."
---

# SQLite harness

Drives SQLite through the `sqlite3` binary. The binary must be installed (apt install sqlite3). Every tool returns JSON: `{"ok": true, "harness", "tool", "output"}`.

## Session first

Open a session before running any tool, and pass its id to every run:

```
harness_session {"action": "open", "harness": "sqlite", "target": "/path/to/target"}
harness_run {"harness": "sqlite", "tool": "query", "session": "sqlite-<id>", "input": "..."}
harness_session {"action": "close", "session": "sqlite-<id>"}
```

## Tools

- `query` (read-only): Run a read-only SELECT against the session database. Returns rows as JSON.
- `tables` (read-only): List tables in the session database.
- `exec` (writes): Run SQL that changes the database: CREATE TABLE, INSERT, UPDATE, DELETE, and similar. Returns the command output as text.

## Rules

- Read before writing. Run a read tool and look at what came back before any write tool.
- The read-only tools refuse any statement that writes, wherever the write word sits. Use the write tool for the rest.
- Check the result by reading it back. A call that returns without an error has not necessarily done what you asked.
- Close the session when done.
