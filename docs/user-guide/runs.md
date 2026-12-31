# Runs

Every piece of work Pantheon does, a chat reply, a tool call, a scheduled job, is a run. Everything it does is written down event by event, so it can pick up after anything short of losing the disk.

## What happens during a run

Roughly: the run starts, the model is asked, it may use tools, it finishes, the run is marked done, failed, or canceled. A run's status is always derived from what actually happened, never guessed.

## Permissions

Every tool says what it needs; your policy answers allow, deny, or "ask me". Asking parks the run (the program can even exit) until you decide:

```sh
pantheon run --taskID <id> --grant <scope> [--no-resume]
pantheon run --taskID <id> --deny  <scope> [--no-resume]
```

Each permission is decided exactly once. Allowing continues the work with the real result; denying writes "denied by operator" into the conversation and the model adapts.

A grant covers one exact call, not a kind of call: the scope binds the call id, tool name, and argument bytes, so an approved `shell` running `git status` can never authorize a different command. Answering "always" (the card's `a`, the dashboard's Always, or `--grant-choice always`) drops the call id and keeps the tool and its exact argument bytes, so that same call stops asking in later sessions while a different one still asks. On resume every granted call is gated against the policy again, so a stricter policy since the approval still applies.

File writes get one extra guard. When a `write_file` call parks for approval, Pantheon records a hash of the target file; on resume it re-reads and compares. If the file changed while the run was parked, the grant is refused and the agent must re-read and re-plan instead of clobbering your edits. This stale-write check covers `write_file` only: `shell` commands and MCP tools execute exactly the bytes you approved, but their effects on the world are not re-validated — a shell command's write targets cannot be enumerated from its arguments. Shell writes are confined to the workspace plus declared writable paths on Linux when the bubblewrap boundary is active, while the rest of the host filesystem stays readable read-only with credential files and the data dir masked; macOS, Windows and the Linux direct-spawn fallback have no filesystem boundary at all (see [Sandboxing by platform](../getting-started.md#sandboxing-by-platform)). MCP servers only run after you approve the server itself (`pantheon mcp approve`).

## Surviving crashes

Kill the process mid-run and everything up to the last recorded event is safe. Start it again with the same run id: finished steps are skipped using their recorded results, interrupted ones run again or get a recorded error, so the conversation stays coherent. Only one supervisor can drive a run at a time, so a second one cannot accidentally do the same work twice.

If something looks stuck, `pantheon repair` tidies up stranded runs and rebuilds indexes, backing up first. `pantheon doctor` only diagnoses.

## Pipelines

For work you want checked at the plan and at the review, like a small assembly line:

```
intake → research → plan → [CHECK] → build → review → [CHECK] → done
```

Each stage feeds the next. Every stage is saved, so a crash resumes mid-pipeline and approved checks are never asked twice. Denying a check stops the pipeline on purpose.

```sh
pantheon pipeline --spec "build a login page" [run_id]
pantheon pipeline <run_id> --approve plan|review | --deny plan|review
```

## Scheduling

Jobs can run on their own, on a timer:

```sh
pantheon schedule "nightly review" --every 24h
pantheon schedule list|pause|resume|cancel|run <id>
```

Each firing runs as your agent, with its memory, tools, and permissions. The full details, background service, where results go, templates, live in [Scheduling](scheduling.md).

## See also

- [Sessions](sessions.md): talking to runs, answering permissions in the terminal
- [Agents](agents.md): whose work this is
- [Terminal reference](../reference/terminal.md): `run`, `runs`, `pipeline`, `schedule`, `swarm`, `repair`
