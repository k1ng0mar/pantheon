//! The host side of Design Studio: what a session's `design_*` tools get.
//!
//! The crate `pantheon-design` owns the artboards, the gate, the versions and
//! the export formats, and declares two seams it never implements itself: a
//! renderer and a critic. Both are a *grant* here, not a default.
//!
//!   - rendering needs a browser, so it is wired only when the operator
//!     granted the Browser group. Without it the gate reports
//!     `render-unverified`, which is a finding, never a pass.
//!   - the critic is the `[verify]` auxiliary model, which is off unless it
//!     is configured. Without it `design_critique` fails with the reason.
//!
//! Nothing in this module makes a decision the runtime did not already make.

use pantheon_api::model::AuxiliaryKind;
use pantheon_design::critic_group::{messages, parse, Critic, Critique, CritiqueRequest};
use pantheon_design::tools_group::DesignOptions;
use pantheon_design::DesignError;
use pantheon_providers::OneShotClient;
use pantheon_web::render::ChromeRenderer;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The critic: the `[verify]` auxiliary model, asked the design rubric.
struct AuxCritic {
    client: OneShotClient,
}

impl Critic for AuxCritic {
    fn critique(&self, req: &CritiqueRequest) -> Result<Critique, DesignError> {
        let (system, user) = messages(req);
        let reply = self
            .client
            .complete(&format!("{system}\n\n{user}"))
            .map_err(|e| {
                DesignError::new(
                    "DESIGN_CRITIC_FAILED",
                    format!("the critic model call failed: {}", e.cause),
                )
                .with_remediation("check the [verify] slot's endpoint and model")
            })?;
        // An answer that is not the rubric's object is no review at all: it
        // must never become a silent pass.
        let mut critique = parse(&reply).ok_or_else(|| {
            DesignError::new(
                "DESIGN_CRITIC_UNREADABLE",
                "the critic's reply was not the JSON object the rubric asks for",
            )
            .with_remediation("run design_critique again, or read the design yourself")
        })?;
        critique.model = self.client.target.model.clone();
        Ok(critique)
    }
}

/// The critic for this session, or `None` when `[verify]` is unconfigured
/// (the slot is off by default, so this is the ordinary case).
pub fn critic(
    policy: &pantheon_api::model::ModelPolicy,
    api_key: Option<pantheon_secrets::SecretValue>,
) -> Option<Arc<dyn Critic>> {
    let client = OneShotClient::from_policy(policy, AuxiliaryKind::Verify, api_key, 900)?;
    Some(Arc::new(AuxCritic { client }))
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
) -> DesignOptions {
    let mut options = DesignOptions::new(workspace, data_dir);
    if let Some(binary) = chrome {
        // The gate renders its own copy of the artboard in the system temp
        // dir; the studio may render the document where it lives.
        let roots = vec![
            std::env::temp_dir(),
            workspace.to_path_buf(),
            data_dir.to_path_buf(),
        ];
        options.renderer = Arc::new(ChromeRenderer::new(binary, roots));
    }
    options.critic = critic;
    options
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_browser_grant_means_no_renderer_and_no_critic_by_default() {
        let dir = std::env::temp_dir();
        let options = options(&dir, &dir, None, None);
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
