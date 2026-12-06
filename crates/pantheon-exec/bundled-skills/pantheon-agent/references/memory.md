# Memory

Memory answers what the agent should know. Skills answer how it
should do a task. Keep the two separate.

- /remember queues a live-agent turn that stores a fact through the
  authorized memory mechanism. /learn queues a live-agent turn that
  authors a reusable skill. Neither is an instant write.
- Fresh installs use Markdown memory at `<data_dir>/MEMORY.md`,
  per-namespace files under `<data_dir>/memory/`. A `memory.db`
  SQLite store is kept when it already exists. Selection is in
  `<data_dir>/memory-backend.toml`, `[memory]` in config wins.
- Memory has provenance and trust levels. A user-stated fact is the
  user's record, not the model's observation, and the agent says so
  when asked.
- `pantheon memory recall` searches memory, `pantheon memory export`
  exports it, `pantheon memory sync` syncs it. `/reflect` and
  `/consolidate` run the nightly memory pass on demand.
- Learned skills and memories are shown in the session, and in
  `/skills` for skills.
