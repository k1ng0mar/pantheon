//! The desktop's side of Design Studio's two seams.
//!
//! `pantheon-design` owns the artboards, the gate, the versions and the
//! export formats, and declares a renderer and a critic as host traits. This
//! is the desktop host: one headless browser for the life of the process, and
//! the critic the operator pinned in `[verify]`.
//!
//! Both are grants, not defaults, and neither is implied by opening the
//! studio:
//!
//!   - rendering needs the browser capability, so it is wired only when
//!     `[tools] browser` allows it. Without it the gate reports
//!     `render-unverified` - a finding, never a pass - and PDF/PPTX refuse
//!     with the reason instead of shipping a document with no pictures.
//!   - the critic is the `[verify]` auxiliary slot, which is off unless it is
//!     pinned. Without it `design_critique` reports `DESIGN_NO_CRITIC`.
//!
//! A studio with neither grant still lists, writes, gates what it can read,
//! restores and exports html and zip: the gaps are named, the work is not
//! blocked.

use pantheon_api::config::Config;
use pantheon_api::model::{AuxiliaryKind, DefaultModel};
use pantheon_design::critic_group::{CallbackCritic, Critic};
use pantheon_design::tools_group::DesignOptions;
use pantheon_design::DesignError;
use pantheon_providers::OneShotClient;
use pantheon_web::render::ChromeRenderer;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};

/// The options a desktop design call runs with, resolved from the same
/// `config.toml` the agent reads.
pub fn options(root: &Path, data_dir: &Path) -> DesignOptions {
    options_with(root, data_dir, &config(data_dir))
}

/// The same options with the config named, so a test never depends on the
/// operator's own `[tools]` and `[verify]`.
pub fn options_with(root: &Path, data_dir: &Path, config: &Config) -> DesignOptions {
    let mut options = DesignOptions::new(root, data_dir);
    if browser_granted(config) {
        options.renderer = renderer(data_dir);
    }
    options.critic = critic(config);
    options
}

/// The operator's config. A file that cannot be read counts as absent, which
/// is the same grant a fresh install has: the sections the studio cares about
/// are missing, so it reports the gaps.
pub fn config(data_dir: &Path) -> Config {
    Config::load(data_dir).unwrap_or_default()
}

/// `[tools] browser`, resolved the way the runtime resolves it: an absent
/// flag stays on, so the studio measures a page exactly when the agent's own
/// browser tools would be available.
pub fn browser_granted(config: &Config) -> bool {
    config
        .tools
        .as_ref()
        .and_then(|tools| tools.browser)
        .unwrap_or(true)
}

/// The critic: the `[verify]` auxiliary model, asked this crate's rubric.
///
/// The rubric, the request shape and the parse are the design crate's; this
/// supplies the one model call, so a review here is the review a run gets.
/// `None` when the slot is absent or resolves to no provider, which the
/// critique reports as `DESIGN_NO_CRITIC`.
pub fn critic(config: &Config) -> Option<Arc<dyn Critic>> {
    let verify = config.verify.as_ref()?;
    // The slot's target is resolved here, explicitly, against `[model]`: the
    // studio must not inherit a provider that no section names.
    let default = pantheon_api::config_resolve::resolve_default_model(Some(config), None, None);
    let (provider, model) = pantheon_providers::catalog::resolve_aux_target(
        Some(verify.provider.as_str()),
        Some(verify.model.as_str()),
        &default,
    );
    if provider.trim().is_empty() || model.trim().is_empty() {
        return None;
    }
    let timeout = verify
        .timeout
        .filter(|secs| *secs > 0)
        .unwrap_or_else(|| AuxiliaryKind::Verify.default_timeout_secs());
    let client = OneShotClient::from_target(
        DefaultModel {
            provider: provider.clone(),
            model: model.clone(),
            key_env: None,
        },
        aux_key(&provider),
        timeout,
        900,
    );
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

/// The aux key, resolved the way a run resolves it: the provider's own key
/// (where `pantheon setup` stores it), then the shared `PANTHEON_API_KEY`.
/// Never read from the document, never written anywhere.
fn aux_key(provider: &str) -> Option<pantheon_secrets::SecretValue> {
    let env = pantheon_providers::catalog::provider(provider)
        .map(|entry| {
            if entry.key_env.is_empty() {
                format!("PANTHEON_KEY_{}", entry.id.to_uppercase())
            } else {
                entry.key_env.clone()
            }
        })
        .unwrap_or_else(|| format!("PANTHEON_KEY_{}", provider.to_uppercase()));
    let broker = pantheon_secrets::SecretsBroker::from_system_env();
    broker
        .inject(&env)
        .ok()
        .flatten()
        .or_else(|| broker.inject("PANTHEON_API_KEY").ok().flatten())
}

/// One browser for the whole process: a Chrome per studio click would cost
/// seconds each time and leave the previous one running. Rendering is
/// serialised inside the renderer, so one browser serves every call.
///
/// The gate renders its own copy of the artboard in the system temp dir and
/// the export renders one there too, so those are the only folders it opens:
/// no project root is needed, and no document outside them can be read
/// through the renderer.
fn renderer(data_dir: &Path) -> Arc<ChromeRenderer> {
    let mut slot = browser_slot();
    if let Some(existing) = slot.as_ref() {
        return Arc::clone(existing);
    }
    let created = Arc::new(ChromeRenderer::new(
        None,
        vec![std::env::temp_dir(), data_dir.to_path_buf()],
    ));
    *slot = Some(Arc::clone(&created));
    created
}

fn browser_slot() -> MutexGuard<'static, Option<Arc<ChromeRenderer>>> {
    static BROWSER: Mutex<Option<Arc<ChromeRenderer>>> = Mutex::new(None);
    // A design call that panicked must not wedge the studio: a poisoned lock
    // still holds a usable browser.
    BROWSER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Close the browser when the app quits, so a headless Chrome the studio
/// started does not outlive it. A call still in flight holds its own handle;
/// the browser closes when that call finishes.
pub fn shutdown() {
    // Taking it out of the slot is what closes it: the renderer's Drop closes
    // its session.
    let _ = browser_slot().take();
}

#[cfg(test)]
mod tests {
    use super::*;
    use pantheon_api::config::{ModelSection, ToolsSection, VerifySection};
    use pantheon_design::render_group::{RenderRequest, Renderer};

    fn browser_off() -> Config {
        Config {
            tools: Some(ToolsSection {
                browser: Some(false),
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    fn temp_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "pantheon-desktop-design-host-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn the_browser_grant_follows_the_tools_section() {
        // Absent `[tools]` leaves the groups on, as the runtime resolves it.
        assert!(browser_granted(&Config::default()));
        assert!(!browser_granted(&browser_off()));
        let on = Config {
            tools: Some(ToolsSection {
                browser: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(browser_granted(&on));
    }

    #[test]
    fn a_pinned_verify_slot_is_a_critic_and_an_absent_one_is_not() {
        assert!(critic(&Config::default()).is_none(), "[verify] is off");
        let pinned = Config {
            model: Some(ModelSection {
                provider: "openai".into(),
                model: "gpt-4o-mini".into(),
                ..Default::default()
            }),
            // Both fields inherit the default model, which is the point: the
            // slot does not have to repeat what [model] already says.
            verify: Some(VerifySection::default()),
            ..Default::default()
        };
        assert!(critic(&pinned).is_some());
        // A slot that resolves to no provider at all is off, not a call to
        // nowhere.
        let nothing = Config {
            verify: Some(VerifySection::default()),
            ..Default::default()
        };
        assert!(critic(&nothing).is_none());
    }

    #[test]
    fn a_studio_with_no_browser_grant_names_the_gap_instead_of_passing() {
        let dir = temp_dir("no-grant");
        let options = options_with(&dir, &dir, &browser_off());
        assert!(options.critic.is_none());
        let report = options
            .renderer
            .render(&RenderRequest {
                file: dir.join("home.html"),
                widths: vec![390],
                profile: "website".into(),
                dark: false,
            })
            .unwrap();
        assert!(!report.is_measured());
        assert!(report.unavailable.is_some());
        let captured = options.renderer.capture(&pantheon_design::CaptureRequest {
            file: dir.join("home.html"),
            width: 390,
            height: 0,
            profile: "website".into(),
        });
        assert_eq!(
            captured.unwrap_err().code,
            "DESIGN_NO_CAPTURE",
            "a host with no browser must not hand out a picture"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
