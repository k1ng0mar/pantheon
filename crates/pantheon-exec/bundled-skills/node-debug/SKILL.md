---
name: node-debug
description: "Use when debugging Node.js through the sandbox: scripted `node inspect` sessions, trace flags, and heap snapshots for memory issues."
origin: bundled
prerequisites: ["node installed by the setup wizard's Skill dependencies step (`pantheon setup`)"]
---

# Node debugging

> **Needs setup.** `node` must exist in the sandbox, installed by the
> setup wizard's Skill dependencies step.

Exec sessions are non-interactive, so the built-in `node inspect`
debugger is driven by scripted stdin, not by a person at a `debug>`
prompt. The full Chrome DevTools `--inspect` flow needs a live client
the sandbox does not provide. This skill does not pretend otherwise.

## How to use it

1. Reproduce with a plain `node script.js` run. Capture the full stack.
2. **Scripted inspector.** Pipe commands into `node inspect`:
   ```
   printf '%s\n' 'sb("app.js", 42)' 'c' 'exec("JSON.stringify(state)")' 'c' '.exit' | node inspect app.js
   ```
   Useful commands: `sb(<file>, <line>)` sets a breakpoint, `c`
   continues, `n` steps over, `s` steps in, `exec("<expr>")` evaluates,
   `bt` prints the backtrace, `list(n)`, `watch("<expr>")`, `.exit`.
   Read the output, then run a second pass with refined commands. One
   pass, read, next pass.
3. **Trace flags** for the quick wins before reaching for the debugger:
   `node --trace-uncaught --trace-warnings app.js`,
   `node --unhandled-rejections=strict app.js`,
   `node --trace-event-categories` for perf-adjacent mysteries.
4. **Memory issues**: run with
   `node --heapsnapshot-near-heap-limit=3 --heapsnapshot-signal=SIGUSR2 app.js`,
   then send SIGUSR2 and analyze the snapshot offline. A heap that keeps
   growing across scripted runs is the signal; the snapshot names the
   retainer.
5. Fix the root cause, add a regression test, and check the result with
   the `investigate-first` skill's evidence-first discipline if the cause
   is still unclear.

## What comes back

- Repro command and stack trace.
- Scripted inspector session: commands run and the state they revealed.
- Root cause and fix, with regression test result.

## Rules

1. Script every debugger interaction. If you need to react to output
   mid-session, split into passes.
2. `exec()` evaluates in the target: keep expressions side-effect free.
3. Async bugs: `node inspect` pauses per tick, which lies about timing.
   Prefer trace flags and targeted logging for race conditions; the
   step debugger will mislead you.
4. `--inspect` and `--inspect-brk` with a DevTools client are out of
   scope here. No live client exists in the sandbox. Do not start the
   process with `--inspect` and wait for a connection that never comes.

## Ideal State
- The failure is reproduced with a plain `node script.js` run and the full stack captured before any debugger session.
- Every inspector interaction is scripted through stdin and read in passes, with `exec()` expressions kept side-effect free, and the session ends with root cause, fix, and a regression test result.
- Memory issues are diagnosed from a heap snapshot taken with `--heapsnapshot-near-heap-limit` and a SIGUSR2 trigger, naming the retainer.

## Anti-criteria
- Never start `--inspect` or `--inspect-brk` and wait for a DevTools client that does not exist in the sandbox, and never trust step-debugger timing for async bugs.
