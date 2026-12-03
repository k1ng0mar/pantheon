//! The host side of Design Studio: what a session's `design_*` tools get.
//!
//! The crate `pantheon-design` owns the artboards, the gate, the versions and
//! the export formats, and declares three seams it never implements itself: a
//! renderer, a critic and an asset source. Each is a *grant* here, not a
//! default.
//!
//!   - rendering needs a browser, so it is wired only when the operator
//!     granted the Browser group. Without it the gate reports
//!     `render-unverified`, which is a finding, never a pass.
//!   - the critic is the `[verify]` auxiliary model, which is off unless it
//!     is configured. Without it `design_critique` fails with the reason.
//!   - asset search is the `[websearch]` provider `web_search` uses, so the
//!     studio and the agent search one index with one key. Without it
//!     `design_asset search` and `fetch` report `DESIGN_NO_SOURCING`.
//!
//! Nothing in this module makes a decision the runtime did not already make.

use pantheon_api::model::AuxiliaryKind;
use pantheon_design::assets_group::Sourcing;
use pantheon_design::critic_group::{CallbackCritic, Critic};
use pantheon_design::tools_group::DesignOptions;
use pantheon_design::DesignError;
use pantheon_providers::OneShotClient;
use pantheon_web::render::ChromeRenderer;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The source an asset search runs through: the same `[websearch]`
/// provider and key `web_search` resolves, so a provider switch moves
/// both and the two surfaces never search different indexes.
///
/// `None` when `[websearch]` is off, the provider id is unknown, or a
/// keyed provider has no key: the studio then names the gap instead of
/// searching nothing. A keyless provider (Marginalia, the `*_free`
/// fallbacks, `ddgs`, self-hosted SearXNG) needs none.
pub fn sourcing(
    config: &crate::tool_config::WebsearchToolConfig,
    api_key: Option<pantheon_secrets::SecretValue>,
) -> Option<Arc<dyn Sourcing>> {
    if !config.enabled {
        return None;
    }
    let key = api_key.map(|value| value.expose().trim().to_string());
    let keyed = pantheon_web::websearch::default_key_env(&config.provider).is_some();
    if keyed && key.as_deref().unwrap_or("").is_empty() {
        return None;
    }
    let provider = pantheon_web::websearch::build_provider(
        &config.provider,
        key,
        config.base_url_for(&config.provider),
    )
    .ok()?;
    Some(Arc::new(pantheon_web::assets::WebSourcing::new(provider)))
}

/// The critic: the `[verify]` auxiliary model, asked the design rubric.
///
/// The rubric, the request shape and the parse are the design crate's; this
/// supplies the one model call, so the desktop can reuse the same critic with
/// its own provider settings and no second implementation.
pub fn critic(
    policy: &pantheon_api::model::ModelPolicy,
    api_key: Option<pantheon_secrets::SecretValue>,
) -> Option<Arc<dyn Critic>> {
    let client = OneShotClient::from_policy(policy, AuxiliaryKind::Verify, api_key, 900)?;
    let model = client.target.model.clone();
    Some(Arc::new(CallbackCritic {
        model,
        complete: Arc::new(move |prompt: &str| {
            client.complete(prompt).map_err(|e| {
                DesignError::new(
                    "DESIGN_CRITIC_FAILED",
                    format!("the critic model call failed: {}", e.cause),
                )
                .with_remediation("check the [verify] slot's endpoint and model")
            })
        }),
    }))
}

/// The options the `design_*` tools run with.
///
/// `chrome` is `Some(binary)` only when the operator granted Browser;
/// `None` for the binary leaves Chromium's own discovery to find it. With
/// `chrome` at `None` the gate measures the document and reports that it
/// could not measure the page.
pub fn options(
    workspace: &Path,
    data_dir: &Path,
    chrome: Option<Option<PathBuf>>,
    critic: Option<Arc<dyn Critic>>,
    sourcing: Option<Arc<dyn Sourcing>>,
) -> DesignOptions {
    let mut options = DesignOptions::new(workspace, data_dir);
    if let Some(binary) = chrome {
        // The gate and the export each stage their own copy of the artboard in
        // the crate's render folder, and that folder is the only root: neither
        // the checkout nor the data dir can be read through the renderer.
        let roots = vec![pantheon_design::stage_dir()];
        options.renderer = Arc::new(ChromeRenderer::new(binary, roots));
    }
    options.critic = critic;
    if let Some(sourcing) = sourcing {
        options.sourcing = sourcing;
    }
    options
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_browser_grant_means_no_renderer_and_no_critic_by_default() {
        let dir = std::env::temp_dir();
        let options = options(&dir, &dir, None, None, None);
        assert!(options.critic.is_none());
        let report = options
            .renderer
            .render(&pantheon_design::RenderRequest {
                file: dir.join("nothing.html"),
                widths: vec![390],
                profile: "website".into(),
                dark: false,
            })
            .unwrap();
        assert!(
            !report.is_measured(),
            "the default renderer measures nothing"
        );
        assert!(report.unavailable.is_some());
    }
}
