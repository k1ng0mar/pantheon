//! the seam between the tool layer and whatever actually drives the browser.
//! the tool layer builds canonical argv (`navigate`, `snapshot`, `click-ref`,
//! ...) and each backend translates it to its own transport.
//!
//!   gsd          default, gsd-browser subprocess, full command surface
//!                including `act --intent` (checked against 0.1.24)
//!   chromiumoxide  native CDP, no subprocess, pinned =0.9.1
//!   steel        REST sessions + raw CDP ws, hosted or self-hosted
//!   browserbase  POST /v1/sessions then raw CDP wss, no SDK
//!   playwright   playwright-cli, ref-based snapshots
//!   camofox      python shim over json-stdio, patched firefox, no CDP
//!
//! selection is `[browser] backend` in config. see `registry` for per-backend
//! settings and `tools::BrowserOptions` for how the surface adapts.
//!
//! we don't wrap other agent frameworks. they aren't browsers, and wrapping one
//! turns the design inside out - pantheon is the agent, the backend is infra.

use super::error::BrowserError;
use std::time::Duration;

/// one cap for every wait path, including the gsd `--timeout` passthrough. no
/// wait-for runs longer than this whatever the backend timeout says, so the
/// same call doesn't wait differently depending on which backend is active.
pub const WAIT_CAP: Duration = Duration::from_secs(30);

/// Canonical vocabulary (beyond navigate/snapshot/click-ref/...):
/// `eval <js>`, `viewport --width W --height H
/// [--device-scale-factor F] [--mobile]`, `emulate
/// [--color-scheme S] [--reduced-motion M] [--user-agent UA]
/// [--locale L] [--timezone TZ]`, `screenshot [--output P]
/// [--format F] [--full-page] [--quality Q]`. Support is per backend
/// and honest: a backend that cannot do a command/option returns
/// [`BrowserError::UnsupportedCommand`], never a silent substitute
/// browser or a silently dropped option. (CDP backends: all of it.
/// Camofox: viewport w/h, emulate media features, screenshot options.
/// Playwright CLI: eval; viewport/emulate and screenshot
/// --full-page/--quality unsupported until their CLI spelling is
/// verified. GSD: passed through to gsd-browser.)
///
/// `argv` is one canonical command plus args. on success you get the parsed
/// json back.
///
/// ignore transport-level unknowns you can safely skip (unrecognised CDP event
/// types, the schema drifts). unknown *commands* in `argv` become
/// [`BrowserError::UnsupportedCommand`].
pub trait BrowserBackend: Send + Sync {
    /// run one command in `session`
    fn invoke(&self, argv: &[String], session: &str) -> Result<serde_json::Value, BrowserError>;

    /// tear down whatever backs `session`. best effort: Ok if it's already
    /// gone, and callers treat failures as non-fatal.
    fn stop_daemon(&self, session: &str) -> Result<(), BrowserError>;
}

/// Canonical commands that can navigate the page (directly, via a redirect,
/// or through page JavaScript/event handlers). Backends re-check the final URL
/// after these commands so a redirect cannot land on a blocked host.
pub(crate) fn may_navigate(cmd: &str) -> bool {
    matches!(
        cmd,
        "navigate"
            | "back"
            | "forward"
            | "reload"
            | "click"
            | "click-ref"
            | "hover-ref"
            | "fill-ref"
            | "type"
            | "press"
            | "eval"
            | "extract"
            | "page-source"
            | "wait-for"
            | "act"
            | "act-instruction"
    )
}

/// Chromium's internal error page after a failed navigation. It is not a
/// readable remote document, so error paths may keep the original navigation
/// error instead of turning it into a blocked-URL error.
pub(crate) fn is_browser_error_page(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.starts_with("chrome-error://") || lower.starts_with("about:neterror")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn navigation_capable_commands_are_guarded() {
        for cmd in [
            "navigate",
            "back",
            "forward",
            "reload",
            "click",
            "click-ref",
            "press",
            "eval",
            "wait-for",
        ] {
            assert!(may_navigate(cmd), "{cmd} must be post-checked");
        }
        assert!(!may_navigate("snapshot"));
        assert!(!may_navigate("screenshot"));
        assert!(!may_navigate("viewport"));
    }

    #[test]
    fn browser_error_pages_are_recognized() {
        assert!(is_browser_error_page("chrome-error://chromewebdata/"));
        assert!(is_browser_error_page("about:neterror?e=dnsNotFound"));
        assert!(!is_browser_error_page("http://169.254.169.254/"));
    }
}
