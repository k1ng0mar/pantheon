# Sessions and recovery

- Sessions are durable in `<data_dir>/ledger.db`. A session is a
  run in the ledger, with an event trail, operation store, run
  lease, and session search on the same database.
- `pantheon --resume <id|"title"|latest>`, `pantheon --continue`,
  and `/resume` in the TUI resume a session. `/sessions` lists them,
  `/new` starts one, `/temp` starts a temporary one that lives in a
  throwaway state dir.
- Crash recovery: unfinished tool calls are retired as interrupted
  and rebuilt with an explicit unconfirmed result. The model is
  told to check the actual state before relying on the result.
  A recovered run parks awaiting input with a re-run and unknown
  summary. Resume it explicitly with
  `pantheon run --taskID <id> --resume-recovered`, or discard it
  with `--discard-recovered`. Three restarts in an hour auto-suspends
  it.
- /undo and /rewind go back in a session, /checkpoint saves one,
  /restore returns to one. The ledger is never rewritten, a rewind
  appends a marker.
- Checkpoints are content-addressed shadow stores under
  `<state_dir>/checkpoints/`, never in the user's `.git`. A restore
  refuses if the current files diverge from what the agent wrote.
- /compress compacts context in place under the same session id.
  Old rows are soft-archived, not deleted, so search and lineage
  stay intact.
