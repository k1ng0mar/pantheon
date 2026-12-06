# Project context files

Pantheon reads project instruction files into the system prompt,
verbatim, root to leaf.

- `SOUL.md`, `AGENTS.md`, and `BULLETPROOF.md` from the data dir
  and the workspace root.
- Project instructions: `AGENTS.md` / `CLAUDE.md` in the workspace,
  `AGENTS.md` preferred over `CLAUDE.md` in the same directory.
- These files are operating rules, not suggestions. A missing
  `AGENTS.md` must not fail a delegation silently.
- Skills live in `<data_dir>/skills`, `<project>/.pantheon/skills`,
  extra roots from `PANTHEON_SKILLS_DIR`, and other tools' skill
  folders. First name wins on collision. Bundled skills ship in the
  binary and materialize into `<data_dir>/skills/<name>/`.
- Plugins live in `<data_dir>/plugins/<name>/` and
  `./.pantheon/plugins/<name>/` in a project, when the project opts
  in via config.
- Do not invent a project file Pantheon does not read. If a file is
  not in this list, check the repo before claiming Pantheon reads it.
