# Providers and models

Pantheon is provider agnostic. Providers are configured with
`pantheon model`, which writes keys to `<data_dir>/.env` and the
saved default to config. The live `/models` list from the provider
is authoritative. The static catalog is fallback only, it carries
metadata such as context limits for known models, and it is never
the truth about what a provider offers.

- `pantheon --model PROVIDER/MODEL` and `/model` are session only.
- `pantheon model` sets the saved default for new sessions.
- A model the provider does not list is soft-accepted with a note,
  never blocked, because providers omit models from their listings.
  A typo fails at the provider with a real error.
- Auxiliary models exist for judge, compression, title generation,
  embeddings, search synthesis, vision, video, scheduled runs, MCP
  synthesis, extraction, rerank, planner, repair, verify, reflect,
  consolidation, and nightly. They are set with
  `pantheon model --auxiliary <kind>`.
- Fallback: a default model plus a fallback model, configured in the
  provider settings. The runtime falls back on provider failure,
  it does not route by task.
