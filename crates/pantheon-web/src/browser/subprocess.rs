//! [`SubprocessBackend`]: [`BrowserBackend`] implemented by spawning the
//! `gsd-browser` CLI.
//!
//! Deliberately plain `std::process::Command` - NOT
//! `pantheon_exec::sandbox::runner::run_sandboxed` (see the crate docs in
//! [`crate`] for why the browser daemon needs real network egress and its
//! Unix socket, and why the `Capability::Browser` gate is the authorization
//! boundary instead).
//!
//! ## gsd-browser CLI shape (verified against 0.1.24)
//!
//! * Invocation: `gsd-browser --session <name> --json <cmd> [args]`
//!   global flags precede the subcommand. Verified via `--help` and a
//!   live daemon attached to Chrome over `--cdp-url`.
//! * `daemon stop` exists (`daemon {start,stop,health}`); GC uses it
//!   best-effort (see [`crate::lifecycle`]).
//! * `extract` requires `--schema <json>` shaped as
//!   `{"properties": {"title": {"_selector": "h1"}, ...}}` (properties
//!   carry `_selector`/`_attribute` hints); `--selector` only scopes.
//!   The tool layer builds this shape - see [`crate::tools`].
//! * `wait-for` takes `--condition <enum> [--value <v>] [--timeout
//!   <ms>]` where the condition is one of `selector_visible`,
//!   `selector_hidden`, `url_contains`, `network_idle`, `delay`,
//!   `text_visible`, `text_hidden`, `request_completed`,
//!   `console_message`, `element_count`, `region_stable`.
//! * `act` takes `--intent <enum>` (fixed intents: `submit_form`,
//!   `close_dialog`, `primary_cta`, `search_field`, `next_step`,
//!   `dismiss`, `auth_action`, `back_navigation`; optional `--scope`).
//!   0.1.24 has no natural-language `act-instruction` command
//!   `browser_act` maps to `act --intent`.
//! * Without Chrome on the host the daemon fails to start and the CLI
//!   exits 1 with a JSON `{"error": {"message": ...}}` object on stderr
//!   surfaced as [`BrowserError::Failed`], never a panic.

use super::backend::BrowserBackend;
use super::error::BrowserError;
use super::proc::{self, SpawnSpec};
use std::collections::HashMap;
use std::path::PathBuf;

/// Default per-command timeout (seconds) before the child is killed.
pub const DEFAULT_TIMEOUT_SECS: u64 = 120;

/// Substrings (lowercased) that mark a failed command as a stale-ref
/// version mismatch rather than a generic failure. Checked against both
/// stdout and stderr so the signal is found wherever the CLI prints it.
/// Defensive: the exact wording is gsd-version-dependent, so several
/// phrasings are matched.
const STALE_REF_MARKERS: &[&str] = &[
    "version mismatch",
    "stale ref",
    "invalid ref",
    "unknown ref",
    "ref expired",
    "ref not found",
    "ref version",
];

/// `BrowserBackend` over the `gsd-browser` binary on PATH (or at an
/// explicit path). `extra_env` is applied to every spawn - the tool layer
/// uses it to inject `GSD_BROWSER_VAULT_KEY` without ever logging the
/// value (env values are never included in any error string here).
pub struct SubprocessBackend {
    /// Binary to spawn: a bare name (`gsd-browser`) resolved via PATH,
    /// or an explicit path.
    pub binary: PathBuf,
    /// Extra environment for every child process.
    pub extra_env: HashMap<String, String>,
    /// Seconds before a child is killed. Defaults to
    /// [`DEFAULT_TIMEOUT_SECS`].
    pub timeout_secs: u64,
}

impl SubprocessBackend {
    pub fn new(binary: impl Into<PathBuf>) -> Self {
        Self {
            binary: binary.into(),
            extra_env: HashMap::new(),
            timeout_secs: DEFAULT_TIMEOUT_SECS,
        }
    }

    pub fn with_timeout(mut self, secs: u64) -> Self {
        self.timeout_secs = secs.max(1);
        self
    }

    /// True when the combined output indicates a ref version mismatch.
    fn is_stale_ref(text: &str) -> bool {
        let lower = text.to_lowercase();
        STALE_REF_MARKERS.iter().any(|m| lower.contains(m))
    }

    /// Run one canonical command against the CLI and parse its JSON result.
    fn run_json(&self, argv: &[String], session: &str) -> Result<serde_json::Value, BrowserError> {
        // Verified order: global flags first, then the subcommand.
        let mut args = vec![
            "--session".to_string(),
            session.to_string(),
            "--json".to_string(),
        ];
        args.extend(argv.iter().cloned());
        let out = proc::run_with_timeout(&SpawnSpec {
            binary: &self.binary,
            args: &args,
            extra_env: &self.extra_env,
            timeout_secs: self.timeout_secs,
            error_argv: argv,
        })?;
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);

        if !out.status.success() {
            let combined = format!("{stdout}\n{stderr}");
            if Self::is_stale_ref(&combined) {
                return Err(BrowserError::StaleRef {
                    message: combined.trim().to_string(),
                });
            }
            return Err(BrowserError::Failed {
                argv: argv.to_vec(),
                exit: out.status.code(),
                stderr: proc::snip(stderr.trim(), 2000),
            });
        }

        let text = stdout.trim();
        if text.is_empty() {
            return Err(BrowserError::BadOutput {
                argv: argv.to_vec(),
                detail: "command succeeded but stdout was empty; expected JSON".into(),
            });
        }
        let v: serde_json::Value =
            serde_json::from_str(text).map_err(|e| BrowserError::BadOutput {
                argv: argv.to_vec(),
                detail: format!("{e}; stdout began with {:?}", proc::snip(text, 300)),
            })?;
        // Verified live: some gsd-browser failures print a top-level
        // {"error": ...} object on stdout and still exit 0. Treat that
        // as a command failure, not success (no success shape carries a
        // top-level "error" key).
        if let Some(err) = v.get("error") {
            return Err(BrowserError::Failed {
                argv: argv.to_vec(),
                exit: Some(0),
                stderr: proc::snip(&format!("{err}"), 2000),
            });
        }
        Ok(v)
    }

    /// Read the page's actual URL through `eval location.href` and apply the
    /// navigation guard. An unreadable or rejected URL tears the session down
    /// so no blocked response can be read later.
    fn guard_current_url(&self, session: &str, argv: &[String]) -> Result<String, BrowserError> {
        let eval_argv = vec!["eval".to_string(), "location.href".to_string()];
        let mut last_err: Option<BrowserError> = None;
        for attempt in 0..10 {
            match self.run_json(&eval_argv, session) {
                Ok(v) => {
                    if let Some(url) = eval_result_url(&v) {
                        return self.guard_url(session, &url);
                    }
                    last_err = Some(BrowserError::BadOutput {
                        argv: argv.to_vec(),
                        detail: "eval location.href returned no URL".into(),
                    });
                }
                Err(e) => {
                    if matches!(&e, BrowserError::BinaryMissing { .. }) {
                        return Err(e);
                    }
                    let transient = {
                        let msg = e.to_string().to_ascii_lowercase();
                        msg.contains("context")
                            || msg.contains("navigat")
                            || msg.contains("destroyed")
                    };
                    if !transient {
                        let _ = self.stop_daemon(session);
                        return Err(e);
                    }
                    last_err = Some(e);
                }
            }
            if attempt < 9 {
                std::thread::sleep(std::time::Duration::from_millis(150));
            }
        }
        let _ = self.stop_daemon(session);
        Err(BrowserError::BlockedUrl {
            message: format!(
                "could not verify post-navigation URL: {}",
                last_err
                    .map(|e| e.to_string())
                    .unwrap_or_else(|| "no URL returned".into())
            ),
        })
    }

    /// Apply the navigation guard to `url`, tearing down the session on a
    /// refused URL.
    fn guard_url(&self, session: &str, url: &str) -> Result<String, BrowserError> {
        match super::tools::guard_navigate_url(url) {
            Ok(u) => Ok(u),
            Err(e) => {
                let _ = self.stop_daemon(session);
                Err(BrowserError::BlockedUrl {
                    message: e.to_string(),
                })
            }
        }
    }
}

/// Pull `location.href` out of a gsd-browser `eval` result.
fn eval_result_url(v: &serde_json::Value) -> Option<String> {
    v.get("result").and_then(|r| {
        r.as_str()
            .map(str::to_string)
            .or_else(|| r.get("value").and_then(|x| x.as_str()).map(str::to_string))
    })
}

/// Pull the final page URL out of a gsd-browser command response: direct
/// `url` on navigate/back/forward/reload, `state.url` on click/click-ref.
fn response_url(v: &serde_json::Value) -> Option<String> {
    v.get("url")
        .and_then(|u| u.as_str())
        .or_else(|| {
            v.get("state")
                .and_then(|s| s.get("url"))
                .and_then(|u| u.as_str())
        })
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn response_url_reads_direct_and_state_urls() {
        let direct = serde_json::json!({"url": "https://example.com/final"});
        assert_eq!(
            response_url(&direct).as_deref(),
            Some("https://example.com/final")
        );
        let state = serde_json::json!({"state": {"url": "https://example.com/clicked"}});
        assert_eq!(
            response_url(&state).as_deref(),
            Some("https://example.com/clicked")
        );
        assert_eq!(response_url(&serde_json::json!({"result": "ok"})), None);
    }

    #[test]
    fn eval_result_url_reads_gsd_eval_shape() {
        let v = serde_json::json!({"result": "http://127.0.0.1:8080/"});
        assert_eq!(
            eval_result_url(&v).as_deref(),
            Some("http://127.0.0.1:8080/")
        );
        assert_eq!(eval_result_url(&serde_json::json!({"result": 1})), None);
    }

    #[cfg(unix)]
    #[test]
    fn navigate_redirect_to_blocked_host_is_refused_and_daemon_stopped() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!(
            "pantheon-gsd-guard-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("gsd-browser");
        let log = dir.join("calls.log");
        let body = format!(
            "#!/bin/sh\necho \"$@\" >> '{}'\n\
             if [ \"$4\" = \"navigate\" ]; then\n\
               printf '{{\"url\":\"http://example.com/\"}}'\n\
             elif [ \"$4\" = \"eval\" ]; then\n\
               printf '{{\"result\":\"http://169.254.169.254/latest/meta-data/\"}}'\n\
             else\n\
               printf '{{}}'\n\
             fi\n",
            log.display()
        );
        std::fs::write(&script, body).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let backend = SubprocessBackend::new(&script);
        let err = backend
            .invoke(
                &["navigate".into(), "http://example.com/".into()],
                "guard-test",
            )
            .unwrap_err();
        assert!(
            matches!(err, BrowserError::BlockedUrl { .. }),
            "unexpected error: {err}"
        );
        let calls = std::fs::read_to_string(&log).unwrap();
        assert!(
            calls.contains("daemon stop"),
            "blocked redirect must tear the session down: {calls}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}

impl BrowserBackend for SubprocessBackend {
    fn invoke(&self, argv: &[String], session: &str) -> Result<serde_json::Value, BrowserError> {
        let cmd = argv.first().map(String::as_str).unwrap_or("");
        // Verify the current page before every command except navigate (which
        // is about to replace it): a page that redirected asynchronously must
        // not be read or acted on.
        if cmd != "navigate" && !cmd.is_empty() {
            self.guard_current_url(session, argv)?;
        }
        let result = self.run_json(argv, session);
        if !super::backend::may_navigate(cmd) {
            return result;
        }
        match result {
            Ok(v) => {
                // `navigate` always verifies the real `location.href` rather
                // than trusting any URL echoed by the CLI. Other commands that
                // report the final URL (back/forward/reload/click/click-ref)
                // are checked from that response; commands that can navigate
                // but do not report a URL (eval, keypress, typing, wait-for)
                // are checked with a fresh eval.
                if cmd == "navigate" {
                    self.guard_current_url(session, argv)?;
                } else if let Some(url) = response_url(&v) {
                    self.guard_url(session, &url)?;
                } else {
                    self.guard_current_url(session, argv)?;
                }
                Ok(v)
            }
            Err(e) => {
                // Best effort: if a failed command left the page on a blocked
                // http(s) URL, report the block and tear the session down.
                // Chromium's error page keeps the original navigation error.
                if matches!(
                    &e,
                    BrowserError::BinaryMissing { .. } | BrowserError::Timeout { .. }
                ) {
                    return Err(e);
                }
                if let Ok(v) = self.run_json(&["eval".into(), "location.href".into()], session) {
                    if let Some(url) = eval_result_url(&v) {
                        if !super::backend::is_browser_error_page(&url) {
                            if let Err(blocked) = super::tools::guard_navigate_url(&url) {
                                let _ = self.stop_daemon(session);
                                return Err(BrowserError::BlockedUrl {
                                    message: blocked.to_string(),
                                });
                            }
                        }
                    }
                }
                Err(e)
            }
        }
    }

    fn stop_daemon(&self, session: &str) -> Result<(), BrowserError> {
        // Verified: `daemon stop` exists (gsd-browser 0.1.24 prints
        // "Daemon stopped." on stdout with exit 0).
        let argv = vec!["daemon".to_string(), "stop".to_string()];
        let args = vec![
            "--session".to_string(),
            session.to_string(),
            "daemon".to_string(),
            "stop".to_string(),
        ];
        let out = proc::run_with_timeout(&SpawnSpec {
            binary: &self.binary,
            args: &args,
            extra_env: &self.extra_env,
            timeout_secs: self.timeout_secs,
            error_argv: &argv,
        })?;
        if out.status.success() {
            Ok(())
        } else {
            Err(BrowserError::Failed {
                argv,
                exit: out.status.code(),
                stderr: proc::snip(String::from_utf8_lossy(&out.stderr).trim(), 500),
            })
        }
    }
}
