//! what a browser measured, and the seam through which a host provides it.
//!
//! this crate does not drive a browser and does not decode pixels: the host
//! renders (pantheon-web's browser backends, or the desktop's own webview)
//! and answers with measurements. a host with no renderer answers with
//! `unavailable`, and the gate reports `render-unverified` instead of
//! pretending the page was measured.

use crate::{DesignError, Result};
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct RenderRequest {
    /// the standalone document to render.
    pub file: PathBuf,
    /// the artboard width first, then the widths the gate always checks.
    pub widths: Vec<u32>,
    /// the artifact type id, so a deck renders at 1920 and a phone at 390.
    pub profile: String,
    pub dark: bool,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct TextContrast {
    /// a CSS selector for the text, so the finding points at something.
    pub selector: String,
    /// measured against the pixels behind it, scrim and photo included.
    pub ratio: f64,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct WidthReport {
    pub width: u32,
    pub height: u32,
    /// the document's scroll width: greater than `width` means the page
    /// scrolls sideways on that screen.
    pub scroll_width: u32,
    /// text a box cuts off, a fixed height hides, or an overlay covers.
    pub clipped: Vec<String>,
    pub text_over_image: Vec<TextContrast>,
    /// what this host saw and could not measure, one line each. A renderer
    /// that cannot sample what sits behind a piece of text says so here,
    /// rather than leaving the reader to assume the page measured clean.
    #[serde(default)]
    pub unmeasured: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct RenderReport {
    pub widths: Vec<WidthReport>,
    /// set when the host could not render at all, with the honest reason.
    pub unavailable: Option<String>,
}

impl RenderReport {
    pub fn unavailable(reason: impl Into<String>) -> Self {
        Self {
            widths: Vec::new(),
            unavailable: Some(reason.into()),
        }
    }

    pub fn is_measured(&self) -> bool {
        self.unavailable.is_none() && !self.widths.is_empty()
    }
}

/// The host's renderer. `&self` and `Send + Sync`, because a tool call and
/// a studio panel may both render through the same host.
pub trait Renderer: Send + Sync {
    fn render(&self, req: &RenderRequest) -> Result<RenderReport>;

    /// One picture of one screen, for the exports that need pixels rather
    /// than measurements (PDF, PPTX). The default refuses: a host that only
    /// measures must not hand out a picture it did not take.
    fn capture(&self, req: &CaptureRequest) -> Result<PageImage> {
        Err(DesignError::new(
            "DESIGN_NO_CAPTURE",
            format!(
                "this renderer cannot capture {} at {}px",
                req.file.display(),
                req.width
            ),
        )
        .with_remediation("export html or zip, which keep the design as it is written"))
    }
}

/// One rendered screen, as a JPEG the PDF and PPTX writers can embed without
/// re-encoding it.
#[derive(Clone, Debug, PartialEq)]
pub struct PageImage {
    pub width: u32,
    pub height: u32,
    pub jpeg: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct CaptureRequest {
    /// the standalone document to capture.
    pub file: PathBuf,
    /// the width the screen is rendered at.
    pub width: u32,
    pub height: u32,
    pub profile: String,
}

/// The honest default: a host that has no browser to drive. A gate run
/// through this reports `render-unverified` and still checks the document.
#[derive(Clone, Debug, Default)]
pub struct NoRenderer {
    pub reason: String,
}

impl NoRenderer {
    pub fn new(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
        }
    }
}

impl Renderer for NoRenderer {
    fn render(&self, _req: &RenderRequest) -> Result<RenderReport> {
        Ok(RenderReport::unavailable(if self.reason.is_empty() {
            "this host has no browser backend configured"
        } else {
            &self.reason
        }))
    }
}

/// The widths the gate checks a page at: a phone, a tablet and a laptop.
/// A deck is checked at its own frame size instead, so a slide is judged
/// as the picture it is.
pub fn widths_for(profile: &str, artboard: u32) -> Vec<u32> {
    let mut widths = match profile {
        "slides" => vec![1920],
        "mobile-app" => vec![artboard.max(390)],
        "social" => vec![artboard.max(1080)],
        "one-pager" => vec![794, 390],
        _ => vec![1280, 900, 390],
    };
    widths.push(artboard);
    widths.sort_unstable();
    widths.dedup();
    widths
}

/// `render_widths` as a stable string, for a report header.
pub fn width_list(report: &RenderReport) -> String {
    report
        .widths
        .iter()
        .map(|w| w.width.to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

/// A renderer that always fails is a misconfiguration, not a page defect:
/// the gate reports it as a gap and the tool says what to fix.
pub fn require_measured(report: &RenderReport) -> Result<()> {
    if report.is_measured() {
        return Ok(());
    }
    Err(DesignError::new(
        "DESIGN_NOT_RENDERED",
        report
            .unavailable
            .clone()
            .unwrap_or_else(|| "the renderer returned no widths".to_string()),
    )
    .with_remediation(
        "set a browser backend in [browser], or run the static gate only",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn widths_follow_the_artifact_type() {
        assert_eq!(widths_for("website", 1280), vec![390, 900, 1280]);
        assert_eq!(widths_for("slides", 1920), vec![1920]);
        assert_eq!(widths_for("mobile-app", 390), vec![390]);
        assert!(widths_for("dashboard", 1280).contains(&390));
    }

    #[test]
    fn no_renderer_is_an_honest_gap_not_a_failure() {
        let report = NoRenderer::new("no Chromium here")
            .render(&RenderRequest {
                file: PathBuf::from("/tmp/x.html"),
                widths: vec![390],
                profile: "website".into(),
                dark: false,
            })
            .unwrap();
        assert!(!report.is_measured());
        assert_eq!(report.unavailable.as_deref(), Some("no Chromium here"));
        let err = require_measured(&report).unwrap_err();
        assert_eq!(err.code, "DESIGN_NOT_RENDERED");
        assert_eq!(width_list(&report), "");
    }
}
