//! Playwright backend: the official stateful `@playwright/cli` subprocess
//! fallback.
//!
//! The CLI keeps one browser session per `-s=<session>` name, so Pantheon
//! sessions map 1:1 onto CLI sessions. Canonical commands translate to
//! CLI commands ([`translate`], pure and unit-tested); `wait-for` polls a
//! condition probe through `eval`; `act`/`act-instruction` are unsupported
//! (no agent in this loop).
//!
//! Verified against the live CLI (`npx -y @playwright/cli
//! --help`): `playwright-cli -s=<session> --json <command>...` (`--json`
//! is a global option). `snapshot` captures the page to obtain element
//! refs (`e15`-style); `click`/`fill`/`hover` take a ref or unique
//! selector; `type <text>` has no selector slot (canonical `type
//! <selector> <text>` is scoped via `eval`); `screenshot --filename
//! --type <png|jpeg|webp>`; `close` ends the session.

use super::backend::{BrowserBackend, WAIT_CAP};
use super::cdp::{build_extract_arrow, js_str, wait_plan, WaitPlan};
use super::error::BrowserError;
use super::proc::{run_with_timeout, snip, SpawnSpec};
use std::path::PathBuf;
use std::time::Duration;

/// Default CLI binary name (on `PATH` after `npm i -g @playwright/cli`).
pub const DEFAULT_BINARY: &str = "playwright-cli";

/// Poll interval for `wait-for` probes.
const WAIT_POLL: Duration = Duration::from_millis(500);

/// Playwright backend configuration.
#[derive(Debug, Clone)]
pub struct PlaywrightConfig {
    /// CLI binary. `None` = [`DEFAULT_BINARY`].
    pub binary: Option<PathBuf>,
    /// Command timeout, in seconds.
    pub timeout_secs: u64,
}

impl Default for PlaywrightConfig {
    fn default() -> Self {
        Self {
            binary: None,
            timeout_secs: 120,
        }
    }
}

impl PlaywrightConfig {
    fn binary(&self) -> PathBuf {
        self.binary
            .clone()
            .unwrap_or_else(|| PathBuf::from(DEFAULT_BINARY))
    }
}

/// Translate a canonical argv (without the program name) to
/// `playwright-cli` command args. `None` means the command needs special
/// handling (`wait-for`) or is unsupported (`act*`) - see [`invoke_kind`].
fn translate(argv: &[String]) -> Result<Vec<String>, InvokeKind> {
    let s = |i: usize| argv.get(i).cloned().unwrap_or_default();
    let flag = |name: &str| {
        argv.iter()
            .position(|a| a == name)
            .and_then(|i| argv.get(i + 1))
            .cloned()
    };
    let cmd = argv.first().map(String::as_str).unwrap_or("");
    let args: Vec<String> = match cmd {
        "navigate" => vec!["goto".into(), s(1)],
        "back" => vec!["go-back".into()],
        "forward" => vec!["go-forward".into()],
        "reload" => vec!["reload".into()],
        "snapshot" => vec!["snapshot".into()],
        "click-ref" => vec!["click".into(), s(1)],
        "hover-ref" => vec!["hover".into(), s(1)],
        "fill-ref" => vec!["fill".into(), s(1), s(2)],
        "click" => vec!["click".into(), s(1)],
        // `type <text>` has no selector slot; scope via eval on the target.
        "type" => vec!["eval".into(), type_fn(&s(2)), s(1)],
        "press" => vec!["press".into(), s(1)],
        "extract" => vec![
            "eval".into(),
            build_extract_arrow(flag("--schema").as_deref(), flag("--selector").as_deref()),
        ],
        // Canonical eval passes straight to the CLI's eval.
        "eval" => vec!["eval".into(), s(1)],
        // viewport/emulate have no verified playwright-cli spelling;
        // unsupported honestly rather than guessing a command name.
        "viewport" | "emulate" => return Err(InvokeKind::Unsupported(cmd.to_string())),
        "screenshot" => {
            if argv.iter().any(|a| a == "--full-page" || a == "--quality") {
                return Err(InvokeKind::Unsupported(
                    "screenshot --full-page/--quality".to_string(),
                ));
            }
            let mut a = vec!["screenshot".into()];
            if let Some(out) = flag("--output") {
                a.push("--filename".into());
                a.push(out);
            }
            if let Some(fmt) = flag("--format") {
                a.push("--type".into());
                a.push(fmt);
            }
            a
        }
        "page-source" => vec![
            "eval".into(),
            "()=>document.documentElement.outerHTML".into(),
        ],
        "wait-for" => return Err(InvokeKind::WaitFor),
        "act" | "act-instruction" => return Err(InvokeKind::Unsupported(cmd.to_string())),
        other => return Err(InvokeKind::Unsupported(other.to_string())),
    };
    Ok(args)
}

/// JS for canonical `type <selector> <text>`: focus, append, dispatch.
fn type_fn(text: &str) -> String {
    let t = js_str(text);
    format!(
        "(el)=>{{el.focus();const cur=(el.value!==undefined)?el.value:(el.textContent||'');\
         if(el.value!==undefined){{el.value=cur+{t};}}else{{el.textContent=cur+{t};}}\
         el.dispatchEvent(new Event('input',{{bubbles:true}}));\
         el.dispatchEvent(new Event('change',{{bubbles:true}}));}}"
    )
}

#[derive(Debug)]
enum InvokeKind {
    Cli(Vec<String>),
    WaitFor,
    Unsupported(String),
}

fn invoke_kind(argv: &[String]) -> InvokeKind {
    match translate(argv) {
        Ok(args) => InvokeKind::Cli(args),
        Err(k) => k,
    }
}

/// Parse `--json` CLI output defensively: JSON when it parses, otherwise
/// a wrapped text blob.
fn parse_output(stdout: &str) -> serde_json::Value {
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return serde_json::json!({"ok": true});
    }
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(trimmed) {
        return v;
    }
    serde_json::json!({"output": trimmed})
}

/// Pull a URL out of `playwright-cli --json eval location.href` regardless of
/// whether the CLI prints a bare JSON string, a `{result}` wrapper, or plain
/// text.
fn parse_eval_url(v: &serde_json::Value) -> Option<String> {
    if let Some(s) = v.as_str() {
        return Some(s.to_string());
    }
    let obj = v.as_object()?;
    for key in ["result", "value", "url"] {
        if let Some(x) = obj.get(key) {
            if let Some(s) = x.as_str() {
                return Some(s.to_string());
            }
            if let Some(s) = x.get("value").and_then(|y| y.as_str()) {
                return Some(s.to_string());
            }
        }
    }
    obj.get("output").and_then(|x| x.as_str()).map(|s| {
        let t = s.trim();
        serde_json::from_str::<serde_json::Value>(t)
            .ok()
            .and_then(|parsed| parsed.as_str().map(str::to_string))
            .unwrap_or_else(|| t.to_string())
    })
}

/// Playwright subprocess backend.
pub struct PlaywrightBackend {
    config: PlaywrightConfig,
}

impl PlaywrightBackend {
    pub fn new(config: PlaywrightConfig) -> Self {
        Self { config }
    }

    fn timeout(&self) -> Duration {
        Duration::from_secs(self.config.timeout_secs.max(1))
    }

    /// Run one CLI command: `playwright-cli -s=<session> --json <args...>`.
    fn run_cli(&self, session: &str, args: &[String]) -> Result<serde_json::Value, BrowserError> {
        let mut argv: Vec<String> = vec![format!("-s={session}"), "--json".to_string()];
        argv.extend(args.iter().cloned());
        let binary = self.config.binary();
        let empty_env = std::collections::HashMap::new();
        let spec = SpawnSpec {
            binary: &binary,
            args: &argv,
            extra_env: &empty_env,
            timeout_secs: self.config.timeout_secs,
            error_argv: args,
        };
        let out = run_with_timeout(&spec)?;
        if !out.status.success() {
            return Err(BrowserError::Failed {
                argv: args.to_vec(),
                exit: out.status.code(),
                stderr: snip(&String::from_utf8_lossy(&out.stderr), 2000),
            });
        }
        Ok(parse_output(&String::from_utf8_lossy(&out.stdout)))
    }

    /// Read the page's actual URL through `eval location.href`.
    fn current_url(&self, session: &str, argv: &[String]) -> Result<String, BrowserError> {
        let v = self.run_cli(session, &["eval".to_string(), "location.href".to_string()])?;
        parse_eval_url(&v).ok_or_else(|| BrowserError::BadOutput {
            argv: argv.to_vec(),
            detail: format!("playwright eval location.href returned an unexpected shape: {v}"),
        })
    }

    /// Apply the navigation guard to `url`, tearing down the CLI session on a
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

    /// Read and guard the current URL. An unreadable or rejected URL tears
    /// the session down so no blocked response can be read later.
    fn guard_current_url(&self, session: &str, argv: &[String]) -> Result<String, BrowserError> {
        let mut last_err: Option<BrowserError> = None;
        for attempt in 0..3 {
            match self.current_url(session, argv) {
                Ok(url) => return self.guard_url(session, &url),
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
                    if attempt == 2 {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(200));
                }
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

    /// `wait-for`: poll a condition probe through `eval` until it is true
    /// or the command timeout elapses. `delay` sleeps once instead.
    fn wait_for(&self, session: &str, argv: &[String]) -> Result<serde_json::Value, BrowserError> {
        match wait_plan(argv, "playwright")? {
            WaitPlan::Delay(ms) => {
                let capped = ms.min(WAIT_CAP.as_millis() as u64);
                std::thread::sleep(Duration::from_millis(capped));
                Ok(serde_json::json!({"ok": true, "slept_ms": capped}))
            }
            WaitPlan::Probe(probe) => {
                let probe = format!("()=>{{return {};}}", probe);
                // The single shared wait cap, not the command timeout:
                // a wait must not outlive WAIT_CAP on any backend.
                let deadline = std::time::Instant::now() + self.timeout().min(WAIT_CAP);
                loop {
                    let v = self.run_cli(session, &["eval".to_string(), probe.clone()])?;
                    // `--json` eval of a boolean expression yields JSON `true`/`false`.
                    let hit = v.as_bool().unwrap_or(false);
                    if hit {
                        return Ok(serde_json::json!({"ok": true}));
                    }
                    if std::time::Instant::now() >= deadline {
                        return Err(BrowserError::Failed {
                            argv: argv.to_vec(),
                            exit: None,
                            stderr: "wait-for condition not met in time".into(),
                        });
                    }
                    std::thread::sleep(WAIT_POLL);
                }
            }
        }
    }
}

impl BrowserBackend for PlaywrightBackend {
    fn invoke(&self, argv: &[String], session: &str) -> Result<serde_json::Value, BrowserError> {
        let kind = invoke_kind(argv);
        if let InvokeKind::Unsupported(command) = &kind {
            return Err(BrowserError::UnsupportedCommand {
                command: command.clone(),
                backend: "playwright".to_string(),
            });
        }
        let cmd = argv.first().map(String::as_str).unwrap_or("");
        // Verify the current page before every command except navigate (which
        // is about to replace it): a page that redirected asynchronously must
        // not be read or acted on.
        if cmd != "navigate" && !cmd.is_empty() {
            self.guard_current_url(session, argv)?;
        }
        let result = match kind {
            InvokeKind::Cli(args) => self.run_cli(session, &args),
            InvokeKind::WaitFor => self.wait_for(session, argv),
            InvokeKind::Unsupported(command) => Err(BrowserError::UnsupportedCommand {
                command,
                backend: "playwright".to_string(),
            }),
        };
        if !super::backend::may_navigate(cmd) {
            return result;
        }
        match result {
            Ok(mut v) => {
                let actual = self.guard_current_url(session, argv)?;
                if cmd == "navigate" {
                    if let Some(obj) = v.as_object_mut() {
                        obj.insert("url".into(), serde_json::Value::String(actual));
                    } else {
                        v = serde_json::json!({"ok": true, "url": actual, "output": v});
                    }
                }
                Ok(v)
            }
            Err(e) => {
                // Best effort: if a failed command left the page on a blocked
                // http(s) URL, report the block and tear the session down.
                if matches!(
                    &e,
                    BrowserError::BinaryMissing { .. } | BrowserError::Timeout { .. }
                ) {
                    return Err(e);
                }
                if let Ok(v) =
                    self.run_cli(session, &["eval".to_string(), "location.href".to_string()])
                {
                    if let Some(url) = parse_eval_url(&v) {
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
        // Best-effort: a missing/closed CLI session is not an error.
        let _ = self.run_cli(session, &["close".to_string()]);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_eval_url_handles_cli_output_shapes() {
        assert_eq!(
            parse_eval_url(&serde_json::json!("https://example.com/")).as_deref(),
            Some("https://example.com/")
        );
        assert_eq!(
            parse_eval_url(&serde_json::json!({"result": "https://example.com/r"})).as_deref(),
            Some("https://example.com/r")
        );
        assert_eq!(
            parse_eval_url(&serde_json::json!({"output": "\"https://example.com/o\""})).as_deref(),
            Some("https://example.com/o")
        );
        assert_eq!(parse_eval_url(&serde_json::json!({"ok": true})), None);
    }

    #[cfg(unix)]
    #[test]
    fn navigate_redirect_to_blocked_host_is_refused_and_session_closed() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!(
            "pantheon-playwright-guard-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("playwright-cli");
        let log = dir.join("calls.log");
        let body = format!(
            "#!/bin/sh\necho \"$@\" >> '{}'\n\
             case \"$3\" in\n\
               eval) printf '\"http://169.254.169.254/latest/meta-data/\"' ;;\n\
               close) printf '{{}}' ;;\n\
               *) printf '{{\"ok\":true}}' ;;\n\
             esac\n",
            log.display()
        );
        std::fs::write(&script, body).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let backend = PlaywrightBackend::new(PlaywrightConfig {
            binary: Some(script),
            timeout_secs: 5,
        });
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
            calls.contains("close"),
            "blocked redirect must close the session: {calls}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
