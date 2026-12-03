//! Browser automation and web search, kept as separate tool surfaces.
//! `browser_*` acts on live sites; `web_search` looks things up. Both are
//! registered by `pantheon-runtime`, where their config and capability gates
//! are applied. `assets` is the design host's sourcing: the same provider
//! `web_search` uses, plus the bytes of the one file a person picked.
pub mod assets;
pub mod browser;
pub mod render;
pub mod websearch;
