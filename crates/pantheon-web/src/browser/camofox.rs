//! Camoufox backend: patched-Firefox anti-detect browser, driven through a
//! long-lived Python shim over JSON-over-stdio.
//!
//! Camoufox (upstream spelling; `camofox` is Pantheon's stable config id)
//! speaks the patched Juggler protocol, not CDP, so the chromiumoxide
//! backends can't talk to it. Instead we spawn `python3` running the embedded
//! shim ([`SHIM_SOURCE`], materialized into a private cache file on first
//! use), one shim
//! process per session, and exchange one JSON command per stdin line / one
//! JSON response per stdout line.
//!
//! The shim speaks the canonical vocabulary (`navigate`/`snapshot`/
//! `click-ref`/...), so the tool layer needs nothing new. `wait-for` is done
//! Rust-side by polling a JS probe through the shim's `eval` (sharing
//! [`wait_plan`](super::cdp::wait_plan) with Playwright); `act`/`act-instruction`
//! are unsupported (no semantic-intent engine here either).
//!
//! ## Graceful degradation
//!
//! Construction is lazy (no subprocess until first `invoke`). If the
//! `camoufox` package or its fetched browser binary
//! (`python -m camoufox fetch`) is missing, the handshake reports
//! `{"ready": false, "kind": "missing"}` and we return
//! [`BrowserError::BinaryMissing`] with [`CAMOFOX_INSTALL_INSTRUCTIONS`]. Never
//! crashes, never fails at registration — builds keyless, reports unavailable
//! on first use, like the other optional backends.
//!
//! ## Fingerprint config (`[browser.camofox]`)
//!
//! [`CamofoxConfig`] maps 1:1 onto the launcher options. Unset properties are
//! auto-filled from BrowserForge fingerprints by the launcher — prefer
//! leaving them unset over inventing inconsistent values.

use super::backend::{BrowserBackend, WAIT_CAP};
use super::cdp::{build_extract_arrow, wait_plan, WaitPlan};
use super::error::BrowserError;
use super::proc::{snip, spawn_error};
use std::collections::hash_map::DefaultHasher;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// install instructions when the package or browser binary is missing. don't
/// crash on a missing optional dep — tell the user how to get it.
pub const CAMOFOX_INSTALL_INSTRUCTIONS: &str =
    "the Camoufox browser backend needs the `camoufox` Python package and its \
fetched browser binary. Install with `pip install \"camoufox[geoip]\"` then \
run `python -m camoufox fetch` (one-time ~150MB download). See \
https://github.com/daijro/camoufox.";

/// embedded shim source (see `shims/camofox_shim.py`)
const SHIM_SOURCE: &str = include_str!("shims/camofox_shim.py");

/// poll interval for `wait-for` probes through the shim's `eval`
const WAIT_POLL: Duration = Duration::from_millis(500);

/// grace period for the shim's `close` handshake during `stop_daemon`
const CLOSE_GRACE: Duration = Duration::from_secs(5);

/// `[browser.camofox]` keys; secrets (proxy password) arrive resolved and are
/// never logged
#[derive(Debug, Clone)]
pub struct CamofoxConfig {
    /// python interpreter for the shim; `None` = `python3` on PATH
    pub python: Option<PathBuf>,
    /// explicit shim script path (debugging); `None` = embedded shim,
    /// materialized to a temp file on first spawn
    pub shim_path: Option<PathBuf>,
    /// headless launch, default true. (`headless="virtual"` when
    /// [`CamofoxConfig::headless_virtual`] is set — needs `xvfb`.)
    pub headless: bool,
    /// Xvfb "virtual" headless mode instead of true headless
    pub headless_virtual: bool,
    /// `windows`, `macos` or `linux`; `None` = the launcher's BrowserForge
    /// default
    pub os: Option<String>,
    /// human-like cursor movement, in seconds; `None` = off
    pub humanize_secs: Option<f64>,
    /// derive timezone/locale/geolocation from the proxy IP (needs the
    /// `[geoip]` install extra)
    pub geoip: bool,
    /// explicit locale override, e.g. `"en-US"`
    pub locale: Option<String>,
    /// explicit timezone override, e.g. `"America/New_York"`
    pub timezone: Option<String>,
    /// e.g. `"http://proxy:8080"`
    pub proxy_server: Option<String>,
    pub proxy_username: Option<String>,
    /// secret — never logged
    pub proxy_password: Option<String>,
    /// block image loads (perf)
    pub block_images: bool,
    /// block WebRTC (IP-leak prevention)
    pub block_webrtc: bool,
    /// BrowserForge real fingerprint presets, default true (upstream
    /// recommendation)
    pub fingerprint_preset: bool,
    pub timeout_secs: u64,
    /// wait for browser launch on session start; first launch after a fetch
    /// can take minutes
    pub startup_timeout_secs: u64,
}

impl Default for CamofoxConfig {
    fn default() -> Self {
        Self {
            python: None,
            shim_path: None,
            headless: true,
            headless_virtual: false,
            os: None,
            humanize_secs: None,
            geoip: false,
            locale: None,
            timezone: None,
            proxy_server: None,
            proxy_username: None,
            proxy_password: None,
            block_images: false,
            block_webrtc: false,
            fingerprint_preset: true,
            timeout_secs: 120,
            startup_timeout_secs: 300,
        }
    }
}

impl CamofoxConfig {
    fn timeout(&self) -> Duration {
        Duration::from_secs(self.timeout_secs.max(1))
    }

    fn startup_timeout(&self) -> Duration {
        Duration::from_secs(self.startup_timeout_secs.max(1))
    }

    fn python(&self) -> PathBuf {
        self.python
            .clone()
            .unwrap_or_else(|| PathBuf::from("python3"))
    }

    /// launch config handed to the shim as its first stdin line — never argv:
    /// it carries the proxy password, and argv is visible to every local
    /// user via ps / /proc/PID/cmdline
    fn launch_config_json(&self) -> serde_json::Value {
        let headless = if self.headless_virtual {
            serde_json::json!("virtual")
        } else {
            serde_json::json!(self.headless)
        };
        let proxy = match self
            .proxy_server
            .as_deref()
            .filter(|s| !s.trim().is_empty())
        {
            Some(server) => {
                let mut p = serde_json::Map::new();
                p.insert(
                    "server".into(),
                    serde_json::Value::String(server.to_string()),
                );
                if let Some(u) = self.proxy_username.as_deref().filter(|s| !s.is_empty()) {
                    p.insert("username".into(), serde_json::Value::String(u.to_string()));
                }
                // secret goes to the shim only; never logged or in error strings
                if let Some(pw) = self.proxy_password.as_deref().filter(|s| !s.is_empty()) {
                    p.insert("password".into(), serde_json::Value::String(pw.to_string()));
                }
                serde_json::Value::Object(p)
            }
            None => serde_json::Value::Null,
        };
        let mut cfg = serde_json::Map::new();
        cfg.insert("headless".into(), headless);
        cfg.insert("os".into(), opt_str(&self.os));
        cfg.insert(
            "humanize".into(),
            self.humanize_secs
                .map(serde_json::Number::from_f64)
                .and_then(|n| n.map(serde_json::Value::Number))
                .unwrap_or(serde_json::Value::Null),
        );
        cfg.insert("geoip".into(), serde_json::Value::Bool(self.geoip));
        cfg.insert("locale".into(), opt_str(&self.locale));
        cfg.insert("timezone".into(), opt_str(&self.timezone));
        cfg.insert("proxy".into(), proxy);
        cfg.insert(
            "block_images".into(),
            serde_json::Value::Bool(self.block_images),
        );
        cfg.insert(
            "block_webrtc".into(),
            serde_json::Value::Bool(self.block_webrtc),
        );
        cfg.insert(
            "fingerprint_preset".into(),
            serde_json::Value::Bool(self.fingerprint_preset),
        );
        serde_json::Value::Object(cfg)
    }

    /// fail fast on contradictory fingerprint settings, before any
    /// subprocess spawns; never includes secret values
    pub fn validate(&self) -> Result<(), BrowserError> {
        if let Some(os) = self.os.as_deref() {
            match os.trim().to_ascii_lowercase().as_str() {
                "windows" | "macos" | "linux" => {}
                other => {
                    return Err(BrowserError::Failed {
                        argv: Vec::new(),
                        exit: None,
                        stderr: format!(
                            "camofox backend: [browser.camofox] os must be windows, macos, or linux, got {other:?}"
                        ),
                    });
                }
            }
        }
        if let Some(s) = self.humanize_secs {
            if !s.is_finite() || s < 0.0 {
                return Err(BrowserError::Failed {
                    argv: Vec::new(),
                    exit: None,
                    stderr: format!(
                        "camofox backend: [browser.camofox] humanize_secs must be >= 0, got {s}"
                    ),
                });
            }
        }
        Ok(())
    }
}

fn opt_str(v: &Option<String>) -> serde_json::Value {
    match v.as_deref().filter(|s| !s.is_empty()) {
        Some(s) => serde_json::Value::String(s.to_string()),
        None => serde_json::Value::Null,
    }
}

/// write the embedded shim to a private per-user directory (once per
/// process) and return it to spawn. an explicit `shim_path` override skips
/// the embedded copy (shim dev).
///
/// The directory is created owner-only with create-new semantics and the
/// file is written with `create_new` (never following a symlink). A
/// pre-existing directory is reused only when it is a real private
/// directory holding byte-identical shim source; anything else fails closed
/// instead of executing a planted script.
fn materialize_shim(shim_path: Option<&Path>) -> Result<PathBuf, BrowserError> {
    if let Some(p) = shim_path {
        return Ok(p.to_path_buf());
    }
    static SHIM: std::sync::OnceLock<Result<PathBuf, String>> = std::sync::OnceLock::new();
    match SHIM.get_or_init(write_embedded_shim) {
        Ok(p) => Ok(p.clone()),
        Err(e) => Err(BrowserError::Failed {
            argv: Vec::new(),
            exit: None,
            stderr: format!("camofox backend: cannot materialize shim: {e}"),
        }),
    }
}

fn shim_base_dir() -> Result<PathBuf, String> {
    if let Some(x) = std::env::var_os("XDG_CACHE_HOME").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(x).join("pantheon"));
    }
    for var in ["HOME", "USERPROFILE"] {
        if let Some(h) = std::env::var_os(var).filter(|v| !v.is_empty()) {
            return Ok(PathBuf::from(h).join(".cache").join("pantheon"));
        }
    }
    Err("no private cache directory: set XDG_CACHE_HOME or HOME".to_string())
}

#[cfg(unix)]
fn current_uid() -> u32 {
    extern "C" {
        fn getuid() -> u32;
    }
    // SAFETY: getuid is a side-effect-free libc call on every Unix target.
    unsafe { getuid() }
}

#[cfg(unix)]
fn owned_by_current_user(md: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    md.uid() == current_uid()
}

fn shim_is_intact(dir: &Path, path: &Path) -> bool {
    let Ok(dir_md) = std::fs::symlink_metadata(dir) else {
        return false;
    };
    if !dir_md.file_type().is_dir() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if !owned_by_current_user(&dir_md) || dir_md.permissions().mode() & 0o077 != 0 {
            return false;
        }
    }
    let Ok(file_md) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if !file_md.file_type().is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if !owned_by_current_user(&file_md) || file_md.permissions().mode() & 0o077 != 0 {
            return false;
        }
    }
    std::fs::read(path).is_ok_and(|bytes| bytes == SHIM_SOURCE.as_bytes())
}

fn write_embedded_shim() -> Result<PathBuf, String> {
    let mut hasher = DefaultHasher::new();
    SHIM_SOURCE.hash(&mut hasher);
    let tag = format!("{:016x}", hasher.finish());
    let user: String = std::env::var("USER")
        .or_else(|_| std::env::var("USERNAME"))
        .unwrap_or_default()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    let dir_name = if user.is_empty() {
        format!("pantheon-camofox-shim-{tag}")
    } else {
        format!("pantheon-camofox-shim-{user}-{tag}")
    };
    let dir = shim_base_dir()?.join(dir_name);
    let path = dir.join("camofox_shim.py");
    if shim_is_intact(&dir, &path) {
        return Ok(path);
    }
    // A stale or partial directory can be replaced; a symlink or non-directory
    // is never removed or overwritten.
    match std::fs::symlink_metadata(&dir) {
        Ok(md) if md.file_type().is_dir() => {
            let _ = std::fs::remove_dir_all(&dir);
        }
        Ok(_) => {
            return Err(format!(
                "refusing to replace non-directory shim path {}",
                dir.display()
            ));
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("stat {}: {e}", dir.display())),
    }
    if let Some(parent) = dir.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = std::fs::DirBuilder::new();
        builder.mode(0o700);
        builder
            .create(&dir)
            .map_err(|e| format!("create {}: {e}", dir.display()))?;
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("chmod {}: {e}", dir.display()))?;
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir(&dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts
        .open(&path)
        .map_err(|e| format!("write {}: {e}", path.display()))?;
    f.write_all(SHIM_SOURCE.as_bytes())
        .and_then(|_| f.sync_all())
        .map_err(|e| format!("write {}: {e}", path.display()))?;
    Ok(path)
}

/// one live shim process: stdin for commands, a reader thread feeding stdout
/// lines into `lines`, and the child handle for kills
struct ShimSession {
    stdin: ChildStdin,
    lines: mpsc::Receiver<String>,
    child: Child,
}

impl ShimSession {
    fn send(&mut self, payload: &serde_json::Value, argv: &[String]) -> Result<(), BrowserError> {
        let mut line = serde_json::to_string(payload).map_err(|e| BrowserError::Failed {
            argv: argv.to_vec(),
            exit: None,
            stderr: format!("camofox backend: cannot encode command: {e}"),
        })?;
        line.push('\n');
        self.stdin
            .write_all(line.as_bytes())
            .map_err(|e| BrowserError::Failed {
                argv: argv.to_vec(),
                exit: None,
                stderr: format!("camofox backend: shim stdin write failed: {e}"),
            })?;
        self.stdin.flush().map_err(|e| BrowserError::Failed {
            argv: argv.to_vec(),
            exit: None,
            stderr: format!("camofox backend: shim stdin flush failed: {e}"),
        })
    }
}

/// how a canonical argv reaches the shim
#[derive(Debug)]
enum InvokeKind {
    /// passed to the shim as-is (it speaks the canonical vocabulary)
    Shim(Vec<String>),
    /// Rust-side `wait-for` (probe polling through the shim's `eval`)
    WaitFor,
    /// not implemented on this backend
    Unsupported(String),
}

fn invoke_kind(argv: &[String]) -> InvokeKind {
    let flag = |name: &str| {
        argv.iter()
            .position(|a| a == name)
            .and_then(|i| argv.get(i + 1))
            .cloned()
    };
    let cmd = argv.first().map(String::as_str).unwrap_or("");
    match cmd {
        "wait-for" => InvokeKind::WaitFor,
        "act" | "act-instruction" => InvokeKind::Unsupported(cmd.to_string()),
        // `extract` reuses the shared extraction arrow JS, evaluated in the
        // page through the shim's `eval` — same as Playwright's `eval`
        // mapping, minus the CLI
        "extract" => InvokeKind::Shim(vec![
            "eval".to_string(),
            build_extract_arrow(flag("--schema").as_deref(), flag("--selector").as_deref()),
        ]),
        "navigate" | "back" | "forward" | "reload" | "snapshot" | "click-ref" | "hover-ref"
        | "fill-ref" | "click" | "type" | "press" | "screenshot" | "page-source" | "eval"
        | "viewport" | "emulate" => InvokeKind::Shim(argv.to_vec()),
        other => InvokeKind::Unsupported(other.to_string()),
    }
}

/// Camoufox backend: one long-lived Python shim per session
pub struct CamofoxBackend {
    config: CamofoxConfig,
    sessions: Mutex<HashMap<String, Arc<Mutex<ShimSession>>>>,
}

impl CamofoxBackend {
    pub fn new(config: CamofoxConfig) -> Self {
        Self {
            config,
            sessions: Mutex::new(HashMap::new()),
        }
    }

    /// get the live shim for `session`, spawning it on first use
    fn session(&self, name: &str) -> Result<Arc<Mutex<ShimSession>>, BrowserError> {
        let mut map = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(h) = map.get(name) {
            return Ok(h.clone());
        }
        // map lock is held across the spawn so two threads can't launch
        // duplicate shims for one session; the per-session lock (not the map
        // lock) serializes commands afterwards
        let sess = self.spawn_session(name)?;
        let handle = Arc::new(Mutex::new(sess));
        map.insert(name.to_string(), handle.clone());
        Ok(handle)
    }

    /// remove `name` from the map and kill its child. idempotent
    fn kill_session(&self, name: &str) {
        let handle = self
            .sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(name);
        if let Some(h) = handle {
            if let Ok(mut sess) = h.lock() {
                let _ = sess.child.kill();
                let _ = sess.child.wait();
            }
        }
    }

    /// Apply the navigation guard to `url`, killing the session on a refused
    /// URL. The shim also blocks requests via a Playwright route guard; this
    /// Rust-side check covers old builds where routing could not be installed.
    fn guard_url(&self, name: &str, url: &str) -> Result<String, BrowserError> {
        match super::tools::guard_navigate_url(url) {
            Ok(u) => Ok(u),
            Err(e) => {
                self.kill_session(name);
                Err(BrowserError::BlockedUrl {
                    message: e.to_string(),
                })
            }
        }
    }

    /// Read and guard the current URL. An unreadable or rejected URL kills
    /// the session so no blocked response can be read later.
    fn guard_current_url(&self, name: &str, argv: &[String]) -> Result<String, BrowserError> {
        let eval_argv = vec!["eval".to_string(), "location.href".to_string()];
        let mut last_err: Option<BrowserError> = None;
        for attempt in 0..5 {
            match self.invoke_shim(name, &eval_argv, argv) {
                Ok(v) => {
                    if let Some(url) = v.as_str() {
                        return self.guard_url(name, url);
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
                        self.kill_session(name);
                        return Err(e);
                    }
                    last_err = Some(e);
                }
            }
            if attempt < 4 {
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        self.kill_session(name);
        Err(BrowserError::BlockedUrl {
            message: format!(
                "could not verify post-navigation URL: {}",
                last_err
                    .map(|e| e.to_string())
                    .unwrap_or_else(|| "no URL returned".into())
            ),
        })
    }

    fn spawn_error(&self, python: &Path, e: std::io::Error) -> BrowserError {
        match spawn_error(python, &[], e) {
            BrowserError::BinaryMissing { binary, detail } => BrowserError::BinaryMissing {
                binary,
                detail: format!("{detail}\n{CAMOFOX_INSTALL_INSTRUCTIONS}"),
            },
            other => other,
        }
    }

    /// spawn the shim, run the launch handshake, return the live session. a
    /// missing `camoufox` package / unfetched binary becomes
    /// [`BrowserError::BinaryMissing`] with install instructions, never a panic
    fn spawn_session(&self, _session: &str) -> Result<ShimSession, BrowserError> {
        let shim = materialize_shim(self.config.shim_path.as_deref())?;
        let python = self.config.python();
        let cfg_json = serde_json::to_string(&self.config.launch_config_json())
            .unwrap_or_else(|_| "{}".into());
        let mut child = Command::new(&python)
            .arg(&shim)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| self.spawn_error(&python, e))?;
        let mut stdin = child.stdin.take().ok_or_else(|| BrowserError::Failed {
            argv: Vec::new(),
            exit: None,
            stderr: "camofox backend: could not pipe shim stdin".into(),
        })?;
        // launch config goes as the first stdin line, NOT argv: it carries
        // the proxy password, and argv is world-readable via ps(1) /
        // /proc/PID/cmdline while the shim runs
        if writeln!(stdin, "{cfg_json}").is_err() || stdin.flush().is_err() {
            let _ = child.kill();
            let _ = child.wait();
            return Err(BrowserError::Failed {
                argv: Vec::new(),
                exit: None,
                stderr: "camofox backend: could not write launch config to shim stdin".into(),
            });
        }
        let stdout = child.stdout.take().ok_or_else(|| BrowserError::Failed {
            argv: Vec::new(),
            exit: None,
            stderr: "camofox backend: could not pipe shim stdout".into(),
        })?;
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                match line {
                    Ok(l) => {
                        if tx.send(l).is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        });
        // Drain stderr on its own thread so a chatty shim cannot block on a
        // full pipe while it waits for the next command.
        if let Some(stderr) = child.stderr.take() {
            std::thread::spawn(move || for _ in BufReader::new(stderr).lines() {});
        }
        let mut sess = ShimSession {
            stdin,
            lines: rx,
            child,
        };
        // launch handshake: shim prints one JSON line once the browser is up
        // (or reports the package/binary as missing)
        let fail = |sess: &mut ShimSession, err: BrowserError| -> BrowserError {
            let _ = sess.child.kill();
            let _ = sess.child.wait();
            err
        };
        let line = match sess.lines.recv_timeout(self.config.startup_timeout()) {
            Ok(l) => l,
            Err(_) => {
                return Err(fail(
                    &mut sess,
                    BrowserError::Failed {
                        argv: Vec::new(),
                        exit: None,
                        stderr: format!(
                            "camofox backend: shim produced no handshake in {}s \
                             (browser launch hung or python3 failed silently; \
                             check that `python3 -c \"import camoufox\"` works)",
                            self.config.startup_timeout_secs.max(1)
                        ),
                    },
                ));
            }
        };
        let v: serde_json::Value = serde_json::from_str(line.trim()).map_err(|e| {
            fail(
                &mut sess,
                BrowserError::BadOutput {
                    argv: Vec::new(),
                    detail: format!(
                        "camofox backend: shim handshake was not JSON: {e}; \
                             line began with {:?}",
                        snip(&line, 300)
                    ),
                },
            )
        })?;
        if v.get("ready").and_then(|b| b.as_bool()) == Some(true) {
            return Ok(sess);
        }
        let shim_err = v
            .get("error")
            .and_then(|e| e.as_str())
            .unwrap_or("shim failed to start")
            .to_string();
        if v.get("kind").and_then(|k| k.as_str()) == Some("missing") {
            return Err(fail(
                &mut sess,
                BrowserError::BinaryMissing {
                    binary: python.display().to_string(),
                    detail: format!("{shim_err}\n{CAMOFOX_INSTALL_INSTRUCTIONS}"),
                },
            ));
        }
        Err(fail(
            &mut sess,
            BrowserError::Failed {
                argv: Vec::new(),
                exit: None,
                stderr: format!(
                    "camofox backend: shim failed to start: {}",
                    snip(&shim_err, 2000)
                ),
            },
        ))
    }

    /// one command round-trip against a live session. transport death
    /// (timeout / shim exit) kills the session so the next call starts clean;
    /// command-level failures keep the session alive.
    fn invoke_shim(
        &self,
        name: &str,
        cmd: &[String],
        argv: &[String],
    ) -> Result<serde_json::Value, BrowserError> {
        let handle = self.session(name)?;
        // transport round-trip runs under the per-session lock; on transport
        // death the session is killed (outside the lock) so the next call
        // starts clean. command-level failures keep it alive.
        let line: String = {
            let mut sess = handle.lock().unwrap_or_else(|e| e.into_inner());
            let payload = serde_json::json!({"argv": cmd});
            let roundtrip: Result<String, BrowserError> = (|| {
                sess.send(&payload, argv)?;
                match sess.lines.recv_timeout(self.config.timeout()) {
                    Ok(line) => Ok(line),
                    Err(mpsc::RecvTimeoutError::Timeout) => Err(BrowserError::Timeout {
                        argv: argv.to_vec(),
                        secs: self.config.timeout_secs.max(1),
                    }),
                    Err(mpsc::RecvTimeoutError::Disconnected) => Err(BrowserError::Failed {
                        argv: argv.to_vec(),
                        exit: None,
                        stderr: "camofox backend: shim exited unexpectedly".into(),
                    }),
                }
            })();
            match roundtrip {
                Ok(line) => line,
                Err(e) => {
                    drop(sess);
                    self.kill_session(name);
                    return Err(e);
                }
            }
        };
        let v: serde_json::Value =
            serde_json::from_str(line.trim()).map_err(|e| BrowserError::BadOutput {
                argv: argv.to_vec(),
                detail: format!(
                    "camofox backend: shim returned non-JSON: {e}; line began with {:?}",
                    snip(&line, 300)
                ),
            })?;
        if v.get("ok").and_then(|b| b.as_bool()) == Some(true) {
            Ok(v.get("result").cloned().unwrap_or(serde_json::Value::Null))
        } else if v.get("stale").and_then(|b| b.as_bool()) == Some(true) {
            Err(BrowserError::StaleRef {
                message: v
                    .get("error")
                    .and_then(|e| e.as_str())
                    .unwrap_or("stale browser ref: take a fresh snapshot")
                    .to_string(),
            })
        } else {
            Err(BrowserError::Failed {
                argv: argv.to_vec(),
                exit: None,
                stderr: snip(
                    v.get("error")
                        .and_then(|e| e.as_str())
                        .unwrap_or("shim command failed"),
                    2000,
                ),
            })
        }
    }

    /// `wait-for`: poll a condition probe through the shim's `eval` until
    /// true or the command timeout elapses; `delay` sleeps once. shares
    /// [`wait_plan`](super::cdp::wait_plan) with Playwright, so condition
    /// semantics are identical.
    fn wait_for(&self, session: &str, argv: &[String]) -> Result<serde_json::Value, BrowserError> {
        match wait_plan(argv, "camofox")? {
            WaitPlan::Delay(ms) => {
                let capped = ms.min(WAIT_CAP.as_millis() as u64);
                std::thread::sleep(Duration::from_millis(capped));
                Ok(serde_json::json!({"ok": true, "slept_ms": capped}))
            }
            WaitPlan::Probe(probe) => {
                let probe_js = format!("()=>{{return {probe};}}");
                // single shared wait cap, not the command timeout
                let deadline = std::time::Instant::now() + self.config.timeout().min(WAIT_CAP);
                loop {
                    let v =
                        self.invoke_shim(session, &["eval".to_string(), probe_js.clone()], argv)?;
                    if v.as_bool().unwrap_or(false) {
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

impl BrowserBackend for CamofoxBackend {
    fn invoke(&self, argv: &[String], session: &str) -> Result<serde_json::Value, BrowserError> {
        let kind = invoke_kind(argv);
        if let InvokeKind::Unsupported(command) = &kind {
            return Err(BrowserError::UnsupportedCommand {
                command: command.clone(),
                backend: "camofox".to_string(),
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
            InvokeKind::Shim(cmd) => self.invoke_shim(session, &cmd, argv),
            InvokeKind::WaitFor => self.wait_for(session, argv),
            InvokeKind::Unsupported(command) => Err(BrowserError::UnsupportedCommand {
                command,
                backend: "camofox".to_string(),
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
                    }
                }
                Ok(v)
            }
            Err(e) => Err(e),
        }
    }

    fn stop_daemon(&self, session: &str) -> Result<(), BrowserError> {
        let handle = self
            .sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(session);
        let Some(h) = handle else {
            return Ok(());
        };
        // best-effort: the GC path must never fail on a dead shim
        if let Ok(mut sess) = h.lock() {
            let _ = sess.send(&serde_json::json!({"argv": ["close"]}), &[]);
            let _ = sess.lines.recv_timeout(CLOSE_GRACE);
            let _ = sess.child.kill();
            let _ = sess.child.wait();
        }
        Ok(())
    }
}
