//! Design Studio: artboards, design systems, the mechanical gate, the critic
//! contract, versions and export.
//!
//! three pillars, none of them optional:
//!
//!   - generation: artifact types, directions, design systems, briefs. the
//!     model does the writing through ordinary pantheon tools; there is no
//!     second agent engine here.
//!   - the workspace: artboards, comments, versions, sliders, editable props.
//!     documents stay HTML files in the checkout, so turn changes, diffs and
//!     worktree merges cover them like any other file.
//!   - the quality gate: a model-free rule engine over the document and the
//!     rendered widths, mechanical repairs, and a critic review the host
//!     runs through an auxiliary model.
//!
//! what this crate deliberately does not own: who may write (policy and
//! capabilities), which browser renders a page, which model answers the
//! critic, which search returns an asset, and where a run's events land.
//! those are the host's, passed in through [`render_group::Renderer`],
//! [`critic_group::Critic`], [`assets_group::Sourcing`] and the tool group
//! registration.

pub mod assets_group;
pub mod colour_group;
pub mod critic_group;
pub mod document_group;
pub mod export_group;
pub mod gate_group;
pub mod render_group;
pub mod store_group;
pub mod systems_group;
pub mod tools_group;
pub mod types_group;

pub use assets_group::{
    placeholder, preview, Asset, AssetState, Embedded, Found, License, NoSourcing, Preview,
    RecordRequest, Sourcing, SLOT,
};
pub use critic_group::{
    CallbackCritic, Critic, Critique, CritiqueIssue, CritiqueRequest, CritiqueVerdict,
};
pub use document_group::{
    artboard_name, artboard_path, comments, list, read, resolve_comment, save_comments, write,
    Artboard, Bbox, Comment, CommentStatus,
};
pub use export_group::{export, export_with_pages, ExportFormat, ExportOutcome};
pub use gate_group::{audit, repair, AuditRequest, Finding, GateReport, Repair, Severity};
pub use render_group::{
    stage, stage_dir, stage_html, CaptureRequest, PageImage, RenderReport, RenderRequest, Renderer,
    WidthReport, STAGE_CSP,
};
pub use store_group::DesignStore;
pub use systems_group::{DesignSystem, SystemKind};
pub use types_group::ArtifactType;

/// Every failure this crate reports: `code` is stable for surfaces and
/// tests, `cause` is what happened, `remediation` is what to do next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesignError {
    pub code: &'static str,
    pub cause: String,
    pub remediation: String,
}

impl DesignError {
    pub fn new(code: &'static str, cause: impl Into<String>) -> Self {
        Self {
            code,
            cause: cause.into(),
            remediation: String::new(),
        }
    }

    pub fn with_remediation(mut self, remediation: impl Into<String>) -> Self {
        self.remediation = remediation.into();
        self
    }
}

impl std::fmt::Display for DesignError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.cause)
    }
}

impl std::error::Error for DesignError {}

pub type Result<T> = std::result::Result<T, DesignError>;

/// The host's error type, so a tool call reports the same shape as every
/// other pantheon tool.
pub fn to_pantheon_error(err: DesignError) -> pantheon_api::error::PantheonError {
    let remediation = if err.remediation.is_empty() {
        "check the argument and try again".to_string()
    } else {
        err.remediation.clone()
    };
    pantheon_api::error::PantheonError::new(
        err.code,
        pantheon_api::error::Layer::Execution,
        false,
        err.cause,
        &remediation,
        "",
    )
}

/// sha256 of a string, hex-lowercase. Used for asset identity and for the
/// "unchanged document" shortcut in the version store.
pub fn digest(text: &str) -> String {
    digest_bytes(text.as_bytes())
}

/// The same digest over bytes, for a copy that never was text.
pub fn digest_bytes(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// True when `value` is one of `allowed` (case-insensitive).
pub fn one_of(value: &str, allowed: &[&str]) -> bool {
    let v = value.trim().to_ascii_lowercase();
    allowed.iter().any(|a| *a == v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digest_is_stable_and_hex() {
        let a = digest("<h1>Hi</h1>");
        assert_eq!(a, digest("<h1>Hi</h1>"));
        assert_ne!(a, digest("<h1>Bye</h1>"));
        assert_eq!(a.len(), 64);
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn one_of_ignores_case_and_space() {
        assert!(one_of(" PDF ", &["html", "pdf"]));
        assert!(!one_of("pptx", &["html", "pdf"]));
    }

    #[test]
    fn an_error_carries_a_code_and_a_next_step() {
        let err = DesignError::new("DESIGN_NOPE", "there is no artboard")
            .with_remediation("run design_list");
        assert_eq!(err.to_string(), "DESIGN_NOPE: there is no artboard");
        let host = to_pantheon_error(err);
        assert_eq!(host.code, "DESIGN_NOPE");
    }
}
