# Slash commands

Slash commands live in the TUI, driven by one `COMMANDS` table.
Enter on a command completes it into the composer first, a second
Enter runs it. Tab completes and closes.

Main commands: /help, /model, /reasoning, /remember, /goal, /learn,
/skills, /tools, /settings, /gateway, /send, /doctor, /import,
/sessions, /new, /temp, /rewind, /undo, /checkpoint, /restore,
/swarm, /team, /plugins, /theme, /queue, /nightly, /reflect,
/consolidate, /design, /todos, /compress, /clear-context, /export,
/yank, /steer, /runs, /resume, /title, /project, /worktree, /status,
/stats, /agents, /tasks, /inbox, /approvals, /permissions, /approve,
/deny, /schedule, /mcp, /migrate, /oauth, /secrets, /voice, /clear,
/reset, /exit.

- /model picks the model for this session only. The saved default
  changes only via `pantheon model`.
- /goal verbs: bare shows status, `start` sets a goal and kicks off
  a turn, `clear` ends it, `cancel` is the same as clear, `pause`
  pauses it, `stop` ends it, `iterations` sets the budget,
  `criteria` manages completion criteria. Bare text sets a goal.
- /learn queues a live-agent turn that authors a skill. /remember
  queues a live-agent turn that stores a memory. Neither is an
  instant write.
- /import picks a harness, then a session to continue from. The
  harness list is shown at runtime, run /import to see it.
- /secrets opens the masked entry form. Values go to the secrets
  broker, never to config.
- /compress compacts context in place. /clear-context clears it.
- /undo and /rewind go back in a session, /restore returns to a
  checkpoint. The ledger is never rewritten.
