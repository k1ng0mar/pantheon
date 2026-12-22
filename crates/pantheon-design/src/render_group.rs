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
    .with_remediation("set a browser backend in [browser], or run the static gate only"))
}

/* ---- the copy a browser is given ---- */

/// Where a document is staged for rendering.
///
/// Deliberately not the whole temporary directory: the renderer's roots should
/// hold nothing but what this crate put there, so "render this file" cannot
/// become "screenshot anything under /tmp".
pub fn stage_dir() -> std::path::PathBuf {
    // Prefer the per-user runtime dir when the session provides one; on
    // Linux that is a 0700 directory owned by the user, not shared /tmp.
    if let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR") {
        if !runtime.is_empty() {
            return std::path::PathBuf::from(runtime).join("pantheon-design-render");
        }
    }
    // Shared temp dir: give each user their own subdirectory name so another
    // account cannot pre-create it (and the 0700 check below fails closed).
    let user = std::env::var("HOME").unwrap_or_default();
    std::env::temp_dir().join(format!(
        "pantheon-design-render-{}",
        crate::digest_bytes(user.as_bytes())
            .get(..12)
            .unwrap_or_default()
    ))
}

/// What a staged document may load: inline styles and `data:` images, and
/// nothing else.
///
/// A design is a document, not a program. With this on the copy, a script in an
/// artboard never runs, a `fetch`/`<img>` to a remote host never leaves the
/// machine, and a `file:` reference to another local file never resolves -
/// which is what `design_write` already promises, now enforced by the document
/// rather than by advice.
pub const STAGE_CSP: &str = "default-src 'none'; style-src 'unsafe-inline'; \
img-src data: blob:; font-src data:; media-src data:";

/// `html` with [`STAGE_CSP`] declared in its head. The document as written is
/// untouched; this is only ever the copy handed to a browser.
pub fn stage_html(html: &str) -> String {
    let meta = format!("<meta http-equiv=\"Content-Security-Policy\" content=\"{STAGE_CSP}\">");
    // `<head` must be the tag name, not a prefix of `<header>`: a fragment
    // starting with `<header>` has no head, and a meta placed inside the
    // body is ignored by browsers (which would silently drop the CSP).
    let lower = html.to_ascii_lowercase();
    let mut open = None;
    let mut from = 0;
    while let Some(rel) = lower[from..].find("<head") {
        let at = from + rel;
        let after = lower.as_bytes().get(at + 5).copied();
        if matches!(
            after,
            Some(b'>') | Some(b' ') | Some(b'\t') | Some(b'\n') | Some(b'\r') | Some(b'/')
        ) {
            if let Some(end) = html[at..].find('>') {
                open = Some(at + end + 1);
                break;
            }
        }
        from = at + 5;
    }
    match open {
        Some(at) => {
            let mut out = String::with_capacity(html.len() + meta.len());
            out.push_str(&html[..at]);
            out.push_str(&meta);
            out.push_str(&html[at..]);
            out
        }
        // No head: a bare fragment. The meta still applies as the document's
        // first element once the browser parses it as a page.
        None => format!("{meta}{html}"),
    }
}

/// Stage one document for a render and return its path.
///
/// Every call gets a name of its own, so two gate runs on the same artboard -
/// in one process or two - cannot delete each other's copy mid-render. The
/// caller removes it once the renderer has answered.
pub fn stage(html: &str) -> Result<std::path::PathBuf> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let dir = stage_dir();
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&dir)
            .map_err(|e| DesignError::new("DESIGN_WRITE", format!("{}: {e}", dir.display())))?;
        // Ours alone: where the temp dir is shared (Linux's /tmp), another
        // account must not be able to read or replace a copy that is about to
        // be rendered. Fail closed if the directory is not ours to chmod.
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| DesignError::new("DESIGN_WRITE", format!("{}: {e}", dir.display())))?;
    }
    #[cfg(not(unix))]
    std::fs::create_dir_all(&dir)
        .map_err(|e| DesignError::new("DESIGN_WRITE", format!("{}: {e}", dir.display())))?;
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let path = dir.join(format!(
        "page-{}-{seq}-{}.html",
        std::process::id(),
        crate::digest(html).get(..16).unwrap_or_default()
    ));
    // create_new refuses a pre-created path or symlink at the predictable
    // name, and sets 0600 at creation instead of chmod-after-write.
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts
        .open(&path)
        .map_err(|e| DesignError::new("DESIGN_WRITE", format!("{}: {e}", path.display())))?;
    use std::io::Write;
    file.write_all(stage_html(html).as_bytes())
        .map_err(|e| DesignError::new("DESIGN_WRITE", format!("{}: {e}", path.display())))?;
    Ok(path)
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

    #[test]
    fn a_staged_copy_declares_the_policy_and_keeps_the_document() {
        let html = "<!doctype html><html lang=\"en\"><head><title>x</title>\
<style>body{margin:0}</style></head><body><h1>Hi</h1><script>steal()</script></body></html>";
        let staged = stage_html(html);
        assert!(staged.contains(STAGE_CSP), "{staged}");
        // Inside the head, before anything the document declares.
        let head = staged.find("<head").unwrap();
        let meta = staged.find("Content-Security-Policy").unwrap();
        let title = staged.find("<title>").unwrap();
        assert!(head < meta && meta < title, "{staged}");
        // The document's own content is untouched: the copy is what runs, the
        // artboard on disk is what ships.
        assert!(staged.contains("<h1>Hi</h1>"));
        assert!(html.contains("<script>steal()</script>"));
        // A fragment with no head still carries it.
        assert!(stage_html("<h1>Hi</h1>").starts_with("<meta http-equiv"));
    }

    #[test]
    fn a_header_fragment_gets_the_policy_before_the_body() {
        let html = "<header><h1>Hi</h1></header><script>steal()</script>";
        let staged = stage_html(html);
        let meta = staged.find("Content-Security-Policy").unwrap();
        let header = staged.find("<header>").unwrap();
        assert!(
            meta < header,
            "meta must precede the body fragment: {staged}"
        );
    }

    #[test]
    fn staging_never_reuses_a_name() {
        let first = stage("<h1>a</h1>").unwrap();
        let second = stage("<h1>a</h1>").unwrap();
        assert_ne!(first, second, "two renders must not share a file");
        assert!(first.starts_with(stage_dir()));
        let body = std::fs::read_to_string(&first).unwrap();
        assert!(body.contains("Content-Security-Policy"), "{body}");
        let _ = std::fs::remove_file(&first);
        let _ = std::fs::remove_file(&second);
    }
}
