# Background systems

- /goal is a loop, not a sticky note. Setting a goal kicks off a
  turn at once. After every turn the judge returns Done, Continue,
  Blocked, or Wait. Done stops, Blocked auto-pauses with the reason,
  Wait parks without burning a turn, budget exhaustion auto-pauses.
  Three straight judge failures auto-pause. A goal persists across
  /new and new tabs.
- Swarm runs a batch of workers with a manifest, via the CLI
  `pantheon tasks swarm` or `/swarm` in the TUI. Child records
  persist in the ledger, budgets persist per root run, and a
  restarted tree reconciles running manifests to interrupted.
- Delegation: the delegate tool spawns a child session with its own
  brief, isolated context, and a structured result. Stopped children
  are resumable state.
- Cron: `pantheon tasks schedule` creates durable jobs with
  occurrence claims, catch-up, and queued-fire recovery. A job
  carries its own instructions and context, it does not rely on a
  previous conversation.
- Nightly: one pass, scan, propose, gate, apply, repair, audit.
  Config is `[nightly]`, off by default, default `0 3 * * *` when
  enabled. Repair has a budget and stops after 3 failures.
- Hooks: plugins can hook pre and post tool calls, model calls,
  session start and end. The bundled guard plugins are
  security-guidance, hookify, and noisegate.
