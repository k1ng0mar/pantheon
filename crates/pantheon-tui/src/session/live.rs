//! Live providers and models for the slash commands.
//!
//! Two rules, so a picker describes what this machine can actually do:
//!
//! - A provider is offered only when a key for it is already on file (the
//!   process environment or `<data_dir>/.env`). A key added with `pantheon
//!   model` therefore makes the provider appear in the TUI on the next
//!   command, with no restart and no second list to keep in sync.
//! - Model ids come from the provider's own `/models` endpoint. The catalog
//!   supplies provider metadata only (endpoint, wire format, key variable),
//!   never a model list, so a picker cannot offer an id nobody listed.
//!
//! A fetch is one bounded HTTP request made on the keypress that asks for a
//! model list. Nothing here runs on a render path.

use std::path::Path;

use crate::model_group::model::{order_providers_key_first, read_stored_key};
use crate::model_group::model_catalog::{fetch_live_models_keyed, FetchError, LiveModel};
use pantheon_providers::catalog::ApiMode;

/// One provider that has a key on file, with everything a fetch needs.
#[derive(Debug, Clone)]
pub struct Provider {
    pub id: String,
    pub label: String,
    base_url: String,
    api_mode: ApiMode,
    key_env: String,
}

impl Provider {
    /// The models this provider reports right now. A failure is returned
    /// as-is; callers say so instead of falling back to catalog ids.
    pub fn models(&self, data_dir: &Path) -> Result<Vec<LiveModel>, FetchError> {
        let key = read_stored_key(data_dir, &self.key_env).unwrap_or_default();
        fetch_live_models_keyed(&self.base_url, &key, self.api_mode)
    }
}

/// Every selectable provider with a key on file, recommended first. Empty on
/// a fresh install, which is the honest answer before a key is set.
pub fn keyed(data_dir: &Path) -> Vec<Provider> {
    let Some(cfg) = crate::config::Config::load_or_report(data_dir) else {
        return Vec::new();
    };
    order_providers_key_first(
        data_dir,
        &cfg,
        pantheon_providers::catalog::selectable_providers(),
    )
    .into_iter()
    .filter_map(|row| {
        let key_env = row.stored_key_env?;
        Some(Provider {
            id: row.meta.id.clone(),
            label: row.meta.label.clone(),
            base_url: row.meta.base_url.clone(),
            api_mode: row.meta.api_mode,
            key_env,
        })
    })
    .collect()
}

/// The provider `provider_id` names, when it has a key on file. Aliases
/// (`claude` for `anthropic`) match through the catalog's canonical id, the
/// same way `/model` accepts either spelling.
pub fn find(data_dir: &Path, provider_id: &str) -> Option<Provider> {
    let wanted = pantheon_providers::catalog::canonical_provider_id(provider_id);
    keyed(data_dir)
        .into_iter()
        .find(|p| pantheon_providers::catalog::canonical_provider_id(&p.id) == wanted)
}
