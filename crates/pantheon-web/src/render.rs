//! The host side of `pantheon_design::Renderer`: a real browser measures an
//! artboard, and takes the picture a PDF or PPTX embeds.
//!
//! The design crate owns the gate and the export formats and never drives a
//! browser. This module is the only place that does, so a host with no
//! Chrome reports `unavailable` and the gate says `render-unverified`. It is
//! deliberately not part of the `design` tool group: a `design_*` call never
//! launches a browser on its own, and the runtime wires this only when the
//! operator granted `Browser`.
//!
//! Only files under the roots handed in at construction are rendered. Both
//! hosts hand in one root, the crate's staging folder, so a page is never
//! opened from the project or the data dir: rendering a page is not a way to
//! read an arbitrary local file into a process the agent drives.

use crate::browser::cdp::CdpDriver;
use pantheon_design::{
    CaptureRequest, DesignError, PageImage, RenderReport, RenderRequest, Renderer, WidthReport,
};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// A headless Chrome the design surface owns, separate from the agent's
/// `browser_*` session so a render never disturbs a run's page.
pub struct ChromeRenderer {
    driver: CdpDriver,
    /// canonical folders a page may be rendered from.
    roots: Vec<PathBuf>,
    session: String,
    /// one render at a time: one page, one viewport, measured in order.
    gate: Mutex<()>,
}

impl ChromeRenderer {
    /// `chrome` is the executable to launch, or `None` for Chromium's own
    /// discovery. `roots` are the only folders a document may come from.
    pub fn new(chrome: Option<PathBuf>, roots: Vec<PathBuf>) -> Self {
        // A root that does not exist yet cannot be canonicalised, and the
        // staging folder is only created when the first document is staged:
        // create it here so the first render is not refused by its own host.
        for root in &roots {
            let _ = std::fs::create_dir_all(root);
        }
        Self {
            driver: CdpDriver::launch_lazy(chrome, true, "design-render").with_op_timeout(120),
            roots: roots
                .into_iter()
                .filter_map(|root| root.canonicalize().ok())
                .collect(),
            session: "design".to_string(),
            gate: Mutex::new(()),
        }
    }

    /// The path to render, or the reason this host will not open it.
    fn open(&self, file: &Path) -> Result<String, DesignError> {
        let canonical = file.canonicalize().map_err(|e| {
            DesignError::new("DESIGN_RENDER_REFUSED", format!("{}: {e}", file.display()))
        })?;
        if !canonical.is_file() {
            return Err(DesignError::new(
                "DESIGN_RENDER_REFUSED",
                format!("{} is not a file", canonical.display()),
            ));
        }
        if !self.roots.iter().any(|root| canonical.starts_with(root)) {
            return Err(DesignError::new(
                "DESIGN_RENDER_REFUSED",
                format!(
                    "{} is outside the folders this renderer may open",
                    canonical.display()
                ),
            )
            .with_remediation("write the artboard into the project and render that"));
        }
        Ok(canonical.display().to_string())
    }

    fn execute(&self, argv: &[String]) -> Result<serde_json::Value, DesignError> {
        let outcome = self
            .driver
            .execute(argv, &self.session)
            .map_err(|e| DesignError::new("DESIGN_RENDER", format!("the browser said: {e:?}")));
        if outcome.is_err() {
            // A command that failed may have left the page mid-navigation or
            // holding a viewport it did not finish setting. Drop it, so the
            // next render measures a fresh page rather than the last one.
            self.driver.close_session(&self.session);
        }
        outcome
    }
}

impl Drop for ChromeRenderer {
    fn drop(&mut self) {
        self.driver.close_session(&self.session);
    }
}

/// A fresh file for one capture. Two captures never share a name, so a retry
/// or a second request cannot read the other's picture, and the file lands in
/// the staging folder the renderer is rooted at - nowhere else.
fn shot_path(width: u32) -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    pantheon_design::stage_dir().join(format!("shot-{}-{width}-{seq}.jpg", std::process::id()))
}

impl Renderer for ChromeRenderer {
    fn render(&self, req: &RenderRequest) -> Result<RenderReport, DesignError> {
        let file = self.open(&req.file)?;
        let _one_at_a_time = self.gate.lock();
        let mut widths = Vec::new();
        for width in &req.widths {
            let argv = vec![
                "render".to_string(),
                "--file".to_string(),
                file.clone(),
                "--width".to_string(),
                width.to_string(),
            ];
            let value = match self.execute(&argv) {
                Ok(value) => value,
                // A browser that could not be reached is a gap in the
                // measurement, not a defect in the page.
                Err(e) => return Ok(RenderReport::unavailable(e.cause)),
            };
            let report: WidthReport = serde_json::from_value(value).map_err(|e| {
                DesignError::new(
                    "DESIGN_RENDER_BAD_OUTPUT",
                    format!("the renderer returned an unexpected report: {e}"),
                )
            })?;
            widths.push(report);
        }
        Ok(RenderReport {
            widths,
            unavailable: None,
        })
    }

    fn capture(&self, req: &CaptureRequest) -> Result<PageImage, DesignError> {
        let file = self.open(&req.file)?;
        let _one_at_a_time = self.gate.lock();
        let output = shot_path(req.width);
        let argv = vec![
            "capture".to_string(),
            "--file".to_string(),
            file,
            "--width".to_string(),
            req.width.to_string(),
            "--output".to_string(),
            output.display().to_string(),
        ];
        let value = self.execute(&argv);
        // The file is ours whether or not the browser wrote it: read it, then
        // remove it before any error can return, so a failed capture leaves
        // nothing behind.
        let jpeg = std::fs::read(&output);
        let _ = std::fs::remove_file(&output);
        let value = value?;
        let jpeg = jpeg.map_err(|e| {
            DesignError::new(
                "DESIGN_NO_CAPTURE",
                format!("the browser wrote no picture to {}: {e}", output.display()),
            )
        })?;
        if jpeg.is_empty() {
            return Err(DesignError::new(
                "DESIGN_NO_CAPTURE",
                "the browser returned an empty picture",
            ));
        }
        // The page's size is measured, never assumed: a PDF built on a guess
        // would crop the design or leave half a page blank.
        let measured = |name: &str| {
            value
                .get(name)
                .and_then(serde_json::Value::as_u64)
                .filter(|pixels| *pixels > 0)
                .map(|pixels| pixels as u32)
        };
        let (width, height) = match (measured("width"), measured("height")) {
            (Some(width), Some(height)) => (width, height),
            _ => {
                return Err(DesignError::new(
                    "DESIGN_RENDER_BAD_OUTPUT",
                    "the browser did not report the size of the page it captured",
                )
                .with_remediation("export html or zip, which need no rendered page"))
            }
        };
        Ok(PageImage {
            width,
            height,
            jpeg,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "pantheon-render-roots-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.canonicalize().unwrap()
    }

    fn request(file: PathBuf) -> RenderRequest {
        RenderRequest {
            file,
            widths: vec![390],
            profile: "website".into(),
            dark: false,
        }
    }

    /// A refused path never reaches the browser, so this needs no Chrome: what
    /// is being checked is the folder rule, not the render.
    #[test]
    fn only_a_document_inside_a_root_is_opened() {
        let root = temp_dir("root");
        let outside = temp_dir("outside");
        let inside = root.join("page.html");
        std::fs::write(&inside, "<h1>in</h1>").unwrap();
        let secret = outside.join("secret.html");
        std::fs::write(&secret, "<h1>secret</h1>").unwrap();
        let renderer = ChromeRenderer::new(None, vec![root.clone()]);

        let refused = renderer.render(&request(secret.clone())).unwrap_err();
        assert_eq!(refused.code, "DESIGN_RENDER_REFUSED");
        assert!(refused.cause.contains("outside"), "{}", refused.cause);

        // A link that points out of the folder resolves to its target, so the
        // check sees where it really lands rather than where it sits.
        #[cfg(unix)]
        {
            let link = root.join("link.html");
            let _ = std::os::unix::fs::symlink(&secret, &link);
            let refused = renderer.render(&request(link)).unwrap_err();
            assert_eq!(refused.code, "DESIGN_RENDER_REFUSED");
        }

        // A folder is not a document, even inside a root.
        let refused = renderer.render(&request(root.clone())).unwrap_err();
        assert_eq!(refused.code, "DESIGN_RENDER_REFUSED");

        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&outside);
    }

    /// The gate and the export both stage through the crate, and the staged
    /// copy is what carries the policy: a document written by an agent never
    /// reaches the browser with its own.
    #[test]
    fn a_staged_copy_is_the_document_the_browser_sees() {
        let file = pantheon_design::stage("<html><head></head><body>x</body></html>").unwrap();
        let body = std::fs::read_to_string(&file).unwrap();
        assert!(body.contains(pantheon_design::STAGE_CSP), "{body}");
        assert!(file.starts_with(pantheon_design::stage_dir()));
        let _ = std::fs::remove_file(&file);
    }
}
