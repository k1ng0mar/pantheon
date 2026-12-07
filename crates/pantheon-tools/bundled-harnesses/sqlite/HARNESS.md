# Harness: sqlite

Drives SQLite through its own `sqlite3` binary. The binary is a hard requirement: this harness calls the real application, it never reimplements it, and when the binary is missing every call fails with install instructions instead of falling back to something else.

## Sessions

Open a session against a target first, run tools against it, close it when done. The target file on disk holds the state; the session is only the handle that points at it. Session ids look like `sqlite-1`.

## Tools

- `query` (read-only): Run a read-only SELECT against the session database. Returns rows as JSON.
- `tables` (read-only): List tables in the session database.
- `exec` (writes): Run SQL that changes the database: CREATE TABLE, INSERT, UPDATE, DELETE, and similar. Returns the command output as text.

## Output

Every call returns one JSON object: `{"ok": true, "harness", "tool", "output"}`. Tools marked JSON return parsed JSON in `output`; the rest return raw stdout as a string. A failed call is an error with the backend's own message, never an empty success.

## Rules

- Run the probe command first. If the app is not installed, stop and say how to install it.
- Inspect before changing: run a read tool before a write tool.
- Verify the result by reading it back. An exit code of zero does not prove the output is right.
- The read-only guard checks the first word of the input only. It catches mistakes, it is not a parser and not a sandbox.
- Session targets are not confined to the workspace in this version. The capability gate is the boundary: a write tool needs FilesystemWrite, every run needs ShellExecute.
