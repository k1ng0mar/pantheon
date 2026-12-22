//! Agent-facing `browser_*` tools on a [`ToolRegistry`].
//!
//! Every tool gates on [`Capability::Browser`]; `browser_act` additionally
//! picks up [`Capability::BrowserAct`] (approval-gated in the default
//! presets) when [`BrowserOptions::act_require_approval`] is true - the
//! same `extra_capabilities` pattern the `shell` tool uses for `git push`.
//!
//! The tool surface adapts to the active backend ([`BackendKind`]):
//!
//! * GSD (default): the full 16-tool interactive surface, including
//!   `browser_act` (`act --intent`, verified against gsd-browser 0.1.24),
//!   plus `browser_fill_login` when a login vault is wired
//!   ([`BrowserOptions::login_store`]) - approval-gated credential
//!   autofill on any interactive backend.
//! * Other interactive backends (chromiumoxide, Steel, Browserbase,
//!   Playwright): the interactive surface without `browser_act` - none of
//!   them has gsd's semantic-intent engine, so the tool is not offered.
//!
//! Search-vs-browse is taught in the tool descriptions: `web_search` is
//! for *looking something up* (facts, docs, prices, error messages);
//! `browser_*` is for *doing things on a live site* - navigate, click,
//! type, extract from JS-heavy pages that snippets cannot cover.

use super::backend::{BrowserBackend, WAIT_CAP};

/// Narration sink: invoked with `(session, action, detail)` before every
/// backend call so the app can subtitle what the agent is doing.
pub type ActivitySink = Arc<dyn Fn(&str, &str, &str) + Send + Sync>;
use super::error::BrowserError;
use super::fill::{find_login_fields, host_matches_site, FillError};
use super::lifecycle::{sanitize_session_name, SessionManager, DEFAULT_IDLE_TIMEOUT_SECS};
use super::registry::{build_backend, BackendConfig, BackendKind};
use pantheon_api::capability::Capability;
use pantheon_api::error::{Layer, PantheonError};
use pantheon_api::message::ToolSchema;
use pantheon_exec::compact_output;
use pantheon_secrets::LoginStore;
use pantheon_tools::tools::{arg_str, parse_args, ArgCapabilities, ToolRegistry};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// Options for [`register_browser_tools`].
pub struct BrowserOptions {
    /// Master switch. When false, no tools are registered.
    pub enabled: bool,
    /// Which backend drives the tools. Default [`BackendKind::Gsd`].
    pub backend: BackendKind,
    /// Per-backend settings (binaries, base URLs, resolved secrets).
    /// Secrets arrive as resolved values - never logged.
    pub backend_config: BackendConfig,
    /// Gate `browser_act` behind `Capability::BrowserAct` (approval in
    /// the default presets). Default true; when false the tool carries
    /// only `Capability::Browser`. Only meaningful on the GSD backend
    /// (the only one that registers `browser_act`).
    pub act_require_approval: bool,
    /// Seconds of disuse after which a session's daemon is stopped.
    pub idle_timeout_secs: u64,
    /// Produces the current Pantheon run id; mapped to a session name
    /// via [`sanitize_session_name`].
    pub run_id: Arc<dyn Fn() -> String + Send + Sync>,
    /// Optional narration sink: invoked with `(session, action, detail)`
    /// before every backend call so the app can subtitle what the agent
    /// is doing ("Tapping...", "Opening example.com..."). The runtime wires
    /// this to the event ledger; `detail` is display-safe by construction
    /// (see [`activity_of`]) - hosts only, never full URLs or typed text.
    pub on_activity: Option<ActivitySink>,
    /// Website-login vault for [`register_fill_login`]. When `None` the
    /// tool is not registered. The runtime opens it from the data dir
    /// (`logins.json` + `logins.env`); passwords only ever leave through
    /// the fill path - never into model context or error text.
    pub login_store: Option<Arc<LoginStore>>,
    /// Directory `browser_screenshot` paths are confined to. The runtime
    /// wires `<data_dir>/screenshots`. When `None` (direct API use),
    /// absolute paths and `..` escapes are still rejected, so a
    /// model-supplied path can only name a file relative to the
    /// backend process's working directory - never an arbitrary
    /// location like `/etc` or a sibling's home directory.
    pub screenshot_dir: Option<std::path::PathBuf>,
}

impl Default for BrowserOptions {
    fn default() -> Self {
        Self {
            enabled: false,
            backend: BackendKind::Gsd,
            backend_config: BackendConfig::default(),
            act_require_approval: true,
            idle_timeout_secs: DEFAULT_IDLE_TIMEOUT_SECS,
            run_id: Arc::new(|| "default".to_string()),
            on_activity: None,
            login_store: None,
            screenshot_dir: None,
        }
    }
}

fn berr(code: &str, cause: String) -> PantheonError {
    PantheonError::new(
        code,
        Layer::Execution,
        false,
        cause,
        "check tool arguments",
        "",
    )
}

/// Refuse browser navigations that turn the browser into a local-file reader
/// or a cloud-metadata SSRF primitive. `file:` reads anything the user can
/// read; link-local addresses (169.254.0.0/16, fe80::/10) and the cloud
/// metadata names resolve to instance credentials. Ordinary loopback and LAN
/// URLs stay allowed: local dev servers are a real browser use, and the
/// capability gate still covers actions on the page.
///
/// The host check covers literal addresses (including the decimal/octal/hex
/// IPv4 spellings the URL parser normalizes), exact metadata names after
/// stripping a trailing FQDN dot, and DNS names whose resolved addresses are
/// link-local or the metadata ULA. It is a guard on the URL being opened;
/// backends that follow HTTP redirects re-check the final URL after every
/// navigation-capable command (CDP, GSD, Playwright and Camoufox; Camoufox
/// also blocks requests in its shim route guard).
pub fn guard_navigate_url(url: &str) -> Result<String, PantheonError> {
    let trimmed = url.trim();
    let (scheme, rest) = match trimmed.split_once(':') {
        Some(parts) => parts,
        None => {
            return Err(berr(
                "BROWSER_BAD_URL",
                format!("navigate needs an absolute URL, got {trimmed:?}"),
            ))
        }
    };
    let scheme = scheme.to_ascii_lowercase();
    if scheme == "about" {
        return if rest.trim_start_matches('/').eq_ignore_ascii_case("blank") {
            Ok(trimmed.to_string())
        } else {
            Err(berr(
                "BROWSER_BAD_URL",
                "only about:blank is allowed for the about scheme".to_string(),
            ))
        };
    }
    if scheme != "http" && scheme != "https" {
        return Err(berr(
            "BROWSER_BAD_URL",
            format!("navigate only accepts http(s) URLs, got {scheme}:"),
        ));
    }
    // Parse, don't pattern-match the authority: browsers accept decimal,
    // octal and hex IPv4 spellings (http://2852039166/ is 169.254.169.254).
    // The URL parser normalizes all of them, so the address checks below see
    // the real host.
    let parsed = url::Url::parse(trimmed)
        .map_err(|e| berr("BROWSER_BAD_URL", format!("navigate URL is not valid: {e}")))?;
    let blocked = match parsed.host() {
        Some(url::Host::Ipv4(v4)) => ipv4_is_blocked(v4),
        Some(url::Host::Ipv6(v6)) => ipv6_is_blocked(v6),
        Some(url::Host::Domain(host)) => {
            // A trailing dot is the same DNS name; strip it before matching
            // the metadata names and drop it for the resolver too.
            let name = host.trim_end_matches('.').to_ascii_lowercase();
            if matches!(
                name.as_str(),
                "metadata.google.internal" | "metadata" | "instance-data"
            ) || name.eq_ignore_ascii_case("fd00:ec2::254")
            {
                true
            } else {
                domain_resolves_to_blocked(&name, parsed.port_or_known_default())
            }
        }
        None => {
            return Err(berr(
                "BROWSER_BAD_URL",
                format!("navigate URL has no host: {trimmed:?}"),
            ))
        }
    };
    if blocked {
        return Err(berr(
            "BROWSER_BLOCKED_URL",
            format!(
                "navigate refused a link-local or metadata host: {}",
                parsed.host_str().unwrap_or("?")
            ),
        ));
    }
    Ok(trimmed.to_string())
}

fn ipv4_is_blocked(v4: std::net::Ipv4Addr) -> bool {
    v4.is_link_local()
}

fn ipv6_is_blocked(v6: std::net::Ipv6Addr) -> bool {
    v6.is_unicast_link_local()
        // IMDSv6: ULA, not link-local, so it needs the exact check here
        // (the Domain arm never sees a bracketed literal).
        || v6 == std::net::Ipv6Addr::new(0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x254)
        || v6
            .to_ipv4_mapped()
            .is_some_and(|v4: std::net::Ipv4Addr| ipv4_is_blocked(v4))
}

/// Resolve `host` and report whether any address is link-local or the
/// metadata ULA. Resolution is best-effort and bounded: a failed or slow
/// lookup is not treated as blocked (the browser will fail the navigation
/// itself), while a successful answer naming a metadata address is refused.
fn domain_resolves_to_blocked(host: &str, port: Option<u16>) -> bool {
    use std::net::ToSocketAddrs;
    let port = port.unwrap_or(80);
    let host_owned = host.to_string();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let result = (host_owned.as_str(), port)
            .to_socket_addrs()
            .map(|addrs| addrs.map(|a| a.ip()).collect::<Vec<_>>());
        let _ = tx.send(result);
    });
    match rx.recv_timeout(std::time::Duration::from_secs(2)) {
        Ok(Ok(ips)) => ips.into_iter().any(|ip| match ip {
            std::net::IpAddr::V4(v4) => ipv4_is_blocked(v4),
            std::net::IpAddr::V6(v6) => ipv6_is_blocked(v6),
        }),
        _ => false,
    }
}

fn arg_opt_str(v: &serde_json::Value, key: &str) -> Option<String> {
    v.get(key).and_then(|x| x.as_str()).map(|s| s.to_string())
}

/// Normalize a `browser_extract` schema argument for `gsd-browser
/// extract --schema`: the CLI requires a top-level `properties` object
/// (verified live against 0.1.24 - a bare property map is rejected with
/// "schema must have a 'properties' object"), so a bare map is wrapped
/// automatically. Non-JSON input passes through untouched and fails at
/// the backend with its own error.
fn normalize_extract_schema(raw: &str) -> String {
    match serde_json::from_str::<serde_json::Value>(raw) {
        Ok(serde_json::Value::Object(mut map)) if !map.contains_key("properties") => {
            let inner = std::mem::take(&mut map);
            serde_json::json!({"properties": serde_json::Value::Object(inner)}).to_string()
        }
        _ => raw.to_string(),
    }
}

/// Shared per-call context: backend + session manager + run id source.
/// Cloned into every tool closure.
#[derive(Clone)]
struct Ctx {
    backend: Arc<dyn BrowserBackend>,
    sessions: Arc<SessionManager>,
    run_id: Arc<dyn Fn() -> String + Send + Sync>,
    on_activity: Option<ActivitySink>,
    login_store: Option<Arc<LoginStore>>,
    /// Directory `browser_screenshot` paths are confined to (see
    /// [`BrowserOptions::screenshot_dir`]).
    screenshot_dir: Option<std::path::PathBuf>,
    /// Last navigated URL per session name. The canonical command
    /// vocabulary has no "current URL" query, so `browser_fill_login`
    /// defaults its credential match to the current page's host via this
    /// record (tracked on successful `navigate` calls).
    last_url: Arc<Mutex<HashMap<String, String>>>,
}

impl Ctx {
    /// Resolve the current run id to a session name and touch it (GCs
    /// idle sessions as a side effect).
    fn session(&self) -> String {
        let name = sanitize_session_name(&(self.run_id)());
        self.sessions.touch(&name, self.backend.as_ref());
        name
    }

    fn call(&self, argv: Vec<String>) -> Result<serde_json::Value, PantheonError> {
        let session = self.session();
        // Narrate before invoking: the subtitle ("Tapping...") should be
        // live while the action runs, not after it lands.
        if let Some(sink) = &self.on_activity {
            let (action, detail) = activity_of(&argv);
            sink(&session, &action, &detail);
        }
        let result = self
            .backend
            .invoke(&argv, &session)
            .map_err(PantheonError::from);
        // Track the current page URL per session so browser_fill_login
        // can verify the credential site against the actual page host.
        // Any successful response carrying a URL updates the record
        // (navigate/back/forward/reload/snapshot on backends that
        // report it). A navigation-capable action whose response
        // carries no URL invalidates the record instead: a click or
        // keypress may have moved the page, and a stale host must
        // never vouch for a credential fill. Only on success: a failed
        // navigation must not poison the record.
        if let Ok(value) = &result {
            let cmd = argv.first().map(String::as_str).unwrap_or("");
            if let Ok(mut map) = self.last_url.lock() {
                match extract_url(value) {
                    Some(url) => {
                        map.insert(session.clone(), url);
                    }
                    None if cmd == "navigate" => {
                        // Backend reported no final URL: the requested
                        // URL is pre-redirect, so it cannot vouch for
                        // the page. Record nothing.
                        map.remove(&session);
                    }
                    None if matches!(
                        cmd,
                        "click"
                            | "click-ref"
                            | "back"
                            | "forward"
                            | "reload"
                            | "press"
                            | "type"
                            | "act"
                            | "act-instruction"
                    ) =>
                    {
                        map.remove(&session);
                    }
                    None => {}
                }
            }
        }
        result
    }

    fn call_text(&self, argv: Vec<String>) -> Result<String, PantheonError> {
        let v = self.call(argv)?;
        serde_json::to_string_pretty(&v).map_err(|e| {
            berr(
                "BROWSER_BAD_OUTPUT",
                format!("serialize browser output: {e}"),
            )
        })
    }

    /// For large outputs (snapshot, page source, extract): compact before
    /// the text reaches model context.
    fn call_compacted(&self, argv: Vec<String>) -> Result<String, PantheonError> {
        Ok(compact_output(&self.call_text(argv)?, &Default::default()).text)
    }

    /// Host of the page this session last navigated to, if any. Used by
    /// `browser_fill_login` to default its credential match to the
    /// current page. No session-manager touch: a read must not keep an
    /// idle session alive.
    fn current_host(&self) -> Option<String> {
        let session = sanitize_session_name(&(self.run_id)());
        let url = self.last_url.lock().ok()?.get(&session)?.clone();
        let host = host_of(&url);
        if host.is_empty() {
            None
        } else {
            Some(host)
        }
    }

    /// Fill a field with a secret value through the canonical `fill-ref`
    /// command. [`BrowserError`] echoes the full argv on failure (Failed,
    /// Timeout, BadOutput) and its `Display` prints it - so the secret
    /// payload is redacted before the error reaches the model. Success
    /// and narration carry no secret either (see [`activity_of`]).
    fn fill_secret(&self, r: &str, secret: &str) -> Result<(), PantheonError> {
        let session = self.session();
        if let Some(sink) = &self.on_activity {
            sink(&session, "fill-ref", "typing into a field");
        }
        self.backend
            .invoke(
                &["fill-ref".to_string(), r.to_string(), secret.to_string()],
                &session,
            )
            .map(|_| ())
            .map_err(|e| PantheonError::from(redact_secret_error(e, secret)))
    }
}

/// Pull a navigated URL out of a backend's `navigate` response. Shapes
/// differ by backend (`{"url": ...}` direct, or wrapped in `"result"`);
/// returns None when the backend reports no URL.
fn extract_url(v: &serde_json::Value) -> Option<String> {
    v.get("url")
        .and_then(|u| u.as_str())
        .or_else(|| {
            v.get("result")
                .and_then(|r| r.get("url"))
                .and_then(|u| u.as_str())
        })
        .map(str::to_string)
}

/// Redact a secret payload from a backend error: `fill-ref <ref>
/// <secret>` becomes `fill-ref <ref> •••` in argv, and every occurrence
/// of the secret value is scrubbed from the free-text fields too
/// (`stderr`, `detail`, `StaleRef` message). Argv-only redaction used
/// to leave the value in place whenever a backend echoed it back in
/// its own stderr or message text - the exact path a failed fill takes
/// into the tool error the model reads. Empty secrets scrub nothing
/// (replacing on an empty needle would corrupt every string).
fn redact_secret_error(e: BrowserError, secret: &str) -> BrowserError {
    fn redact_argv(mut argv: Vec<String>) -> Vec<String> {
        if argv.len() > 2 && (argv[0] == "fill-ref" || argv[0] == "type") {
            argv[2] = "•••".to_string();
        }
        argv
    }
    let scrub = |s: String| {
        if secret.is_empty() {
            s
        } else {
            s.replace(secret, "•••")
        }
    };
    match e {
        BrowserError::Failed { argv, exit, stderr } => BrowserError::Failed {
            argv: redact_argv(argv),
            exit,
            stderr: scrub(stderr),
        },
        BrowserError::Timeout { argv, secs } => BrowserError::Timeout {
            argv: redact_argv(argv),
            secs,
        },
        BrowserError::BadOutput { argv, detail } => BrowserError::BadOutput {
            argv: redact_argv(argv),
            detail: scrub(detail),
        },
        BrowserError::StaleRef { message } => BrowserError::StaleRef {
            message: scrub(message),
        },
        other => other,
    }
}

/// Map a canonical backend argv to narration `(action, detail)`.
/// Pure function - unit-tested. `detail` is display-safe by construction:
/// hosts only for `navigate` (never full URLs with query strings), refs /
/// selectors / key names otherwise, and never typed text (it may contain
/// secrets - `fill-ref`/`type` report a placeholder instead).
pub fn activity_of(argv: &[String]) -> (String, String) {
    let arg = |i: usize| argv.get(i).map(String::as_str).unwrap_or("");
    let action = arg(0);
    let detail = match action {
        "navigate" => host_of(arg(1)),
        "click-ref" | "click" | "hover-ref" => arg(1).to_string(),
        // Typed text may contain secrets: narrate the gesture, not the text.
        "fill-ref" | "type" => "typing into a field".to_string(),
        "press" => arg(1).to_string(),
        "act" => {
            // argv: ["act", "--intent", <intent>, ...]
            let mut intent = "";
            let mut it = argv.iter().map(String::as_str);
            while let Some(a) = it.next() {
                if a == "--intent" {
                    intent = it.next().unwrap_or("");
                    break;
                }
            }
            intent.to_string()
        }
        _ => String::new(),
    };
    (action.to_string(), detail)
}

/// Host portion of a URL for narration (`https://example.com/a?b=c` →
/// `example.com`). Never returns the path, query, or fragment. Public so
/// the dashboard's take-control input path narrates the same way.
pub fn host_of(url: &str) -> String {
    let u = url.trim();
    let after_scheme = u.split("://").nth(1).unwrap_or(u);
    let host_port = after_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("")
        .trim();
    // Strip userinfo and port; keep it to the bare host.
    let host = host_port.split('@').next_back().unwrap_or(host_port);
    // IPv6 literals are bracketed and contain colons: keep the bracketed
    // form intact instead of splitting at the first ':'.
    if let Some(rest) = host.strip_prefix('[') {
        if let Some(end) = rest.find(']') {
            return format!("[{}]", &rest[..end]);
        }
    }
    host.split(':').next().unwrap_or(host).to_string()
}

/// Lexically normalize a path: drop `.`, resolve `..` against what
/// precedes it, keep a leading `..` for relative paths (it escapes)
/// and the root for absolute ones. No filesystem access, so it works
/// for not-yet-existing screenshot files.
fn lexically_normalize(path: &std::path::Path) -> std::path::PathBuf {
    use std::path::{Component, PathBuf};
    let mut norm = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                if !norm.pop() {
                    norm.push("..");
                }
            }
            other => norm.push(other.as_os_str()),
        }
    }
    norm
}

/// Resolve symlinks in `path` component by component, without
/// requiring the path to exist. A plain `canonicalize` cannot do this
/// job: it fails on a not-yet-existing file, and it fails on a
/// *dangling* symlink - exactly what an attacker plants (a link whose
/// target does not exist yet, so the screenshot write would create
/// it outside confinement). Here a symlink component is replaced by
/// its target (absolute targets reset the path, relative ones resolve
/// against the link's parent) and resolution continues through the
/// remaining components, so planted file links and planted directory
/// links both surface. Loops are bounded: after 40 resolutions the
/// walk stops, and the operating system itself refuses to follow a
/// loop at write time, so a loop can deny the write but never escape
/// the check. The result is NOT lexically normalized (a target may
/// contain `..`); callers normalize after.
fn resolve_symlinks(path: &std::path::Path) -> std::path::PathBuf {
    use std::collections::VecDeque;
    use std::ffi::OsString;
    let mut out = std::path::PathBuf::new();
    let mut pending: VecDeque<OsString> = path
        .components()
        .map(|c| c.as_os_str().to_os_string())
        .collect();
    let mut resolutions = 0;
    while let Some(comp) = pending.pop_front() {
        out.push(&comp);
        let is_link = std::fs::symlink_metadata(&out)
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false);
        if !is_link {
            continue;
        }
        resolutions += 1;
        if resolutions > 40 {
            break;
        }
        let Ok(target) = std::fs::read_link(&out) else {
            break;
        };
        out.pop();
        if target.is_absolute() {
            out = std::path::PathBuf::new();
        }
        let mut target_comps: VecDeque<OsString> = target
            .components()
            .map(|c| c.as_os_str().to_os_string())
            .collect();
        target_comps.append(&mut pending);
        pending = target_comps;
    }
    out
}

/// Confine a model-supplied `browser_screenshot` path to the screenshots
/// directory. With a dir configured, a relative path joins under it and
/// an absolute path must already be inside it; without one, absolute
/// paths and `..` escapes are rejected outright. The check runs in two
/// stages: first on the lexically normalized *candidate* (a naive
/// `starts_with` on the joined path is component-based, so
/// `screenshots/../escape.png` still "starts with" the screenshots
/// dir while escaping it), then on the canonicalized candidate against
/// the canonicalized dir - lexical confinement alone is not enough,
/// because a symlink planted inside the dir can point outside it.
/// Returns the canonical path to hand the backend. Without a dir there
/// is no boundary to canonicalize against, so only the lexical checks
/// apply (a residual the caller accepts by running dir-less).
fn confine_screenshot_path(
    dir: Option<&std::path::Path>,
    requested: &str,
) -> Result<std::path::PathBuf, PantheonError> {
    use std::path::{Component, Path};
    let requested = requested.trim();
    if requested.is_empty() {
        return Err(berr(
            "BROWSER_BAD_ARGS",
            "screenshot path must not be empty".to_string(),
        ));
    }
    let norm = lexically_normalize(Path::new(requested));
    if norm.as_os_str().is_empty() {
        return Err(berr(
            "BROWSER_BAD_ARGS",
            "screenshot path must name a file".to_string(),
        ));
    }
    match dir {
        Some(d) => {
            let d = lexically_normalize(d);
            let candidate = lexically_normalize(&if norm.is_absolute() {
                norm
            } else {
                d.join(&norm)
            });
            if !candidate.starts_with(&d) {
                return Err(berr(
                    "BROWSER_BAD_ARGS",
                    format!("screenshot path escapes the screenshots directory: {requested}"),
                ));
            }
            // Symlink stage: resolve both sides (absolutizing first,
            // so a relative dir still compares against the same root)
            // and re-check containment on resolved paths. A planted
            // symlink inside the dir that points outside fails here -
            // including a dangling one, which `canonicalize` would
            // miss entirely (see `resolve_symlinks`).
            let cwd = std::env::current_dir().unwrap_or_default();
            let absolutize = |p: &std::path::Path| {
                if p.is_absolute() {
                    p.to_path_buf()
                } else {
                    cwd.join(p)
                }
            };
            let canon_dir = lexically_normalize(&resolve_symlinks(&absolutize(&d)));
            let canon_candidate = lexically_normalize(&resolve_symlinks(&absolutize(&candidate)));
            if canon_candidate.starts_with(&canon_dir) {
                Ok(canon_candidate)
            } else {
                Err(berr(
                    "BROWSER_BAD_ARGS",
                    format!(
                        "screenshot path escapes the screenshots directory through a symlink: {requested}"
                    ),
                ))
            }
        }
        None => {
            if norm.is_absolute() || norm.components().any(|c| c == Component::ParentDir) {
                Err(berr(
                    "BROWSER_BAD_ARGS",
                    format!("screenshot path must be a plain relative file name: {requested}"),
                ))
            } else {
                Ok(norm)
            }
        }
    }
}

/// Short search-vs-browse blurb appended to interactive tool descriptions.
const SEARCH_VS_BROWSE: &str = "Search-vs-browse: use web_search to look something up (facts, docs, prices); use browser_* only to act on a live site.";

fn str_prop(desc: &str) -> serde_json::Value {
    serde_json::json!({"type": "string", "description": desc})
}

fn schema(
    name: &str,
    description: &str,
    properties: serde_json::Value,
    required: &[&str],
) -> ToolSchema {
    ToolSchema {
        name: name.to_string(),
        description: description.to_string(),
        parameters: serde_json::json!({
            "type": "object",
            "properties": properties,
            "required": required,
        }),
    }
}

/// Register one browser tool: parse args, build argv, invoke, return text.
#[allow(clippy::too_many_arguments)]
fn register_tool(
    reg: &mut ToolRegistry,
    ctx: &Ctx,
    name: &str,
    description: &str,
    properties: serde_json::Value,
    required: &[&str],
    compact: bool,
    extra: Option<ArgCapabilities>,
    build: impl Fn(&Ctx, serde_json::Value) -> Result<Vec<String>, PantheonError>
        + Send
        + Sync
        + 'static,
) {
    let c = ctx.clone();
    reg.register_with(
        schema(name, description, properties, required),
        Capability::Browser,
        move |args| {
            let v = parse_args(args)?;
            let argv = build(&c, v)?;
            if compact {
                c.call_compacted(argv)
            } else {
                c.call_text(argv)
            }
        },
        extra,
    );
}

/// Register `browser_fill_login`: fill a saved website-login credential
/// into the current page's login form on any interactive backend.
///
/// Flow: resolve the credential from the vault (explicit `login` id, or
/// matched against `site` / the current page's host) → snapshot →
/// locate the username/password fields ([`find_login_fields`]) →
/// fill via canonical `fill-ref`.
///
/// Approval-gated: the tool carries `Capability::BrowserFillLogin` on
/// top of `Capability::Browser`, and the default policies mark it
/// Approval - the run loop parks for a human before the closure runs,
/// so a denied approval aborts without touching the page or the vault.
/// Secrets never reach the model: the result names only the login id
/// and the filled field labels, and backend errors have their argv
/// redacted (see [`redact_secret_error`]).
///
/// The tool does NOT submit the form: the model clicks the submit
/// button itself afterwards with `browser_click_ref`.
fn register_fill_login(reg: &mut ToolRegistry, ctx: &Ctx) {
    let Some(store) = ctx.login_store.clone() else {
        return;
    };
    let c = ctx.clone();
    let extra: Option<ArgCapabilities> =
        Some(Box::new(|_args: &str| vec![Capability::BrowserFillLogin]));
    reg.register_with(
        schema(
            "browser_fill_login",
            "Fill a saved website-login credential into the page's login form. Finds the username/email and password fields from a fresh snapshot and fills them with the vault credential - works on any configured browser backend. APPROVAL-GATED: the run parks for a human before anything is filled; a denial aborts cleanly. Never returns secret values: the result names only the login id and which field labels were filled. Does NOT submit the form - click the submit button yourself afterwards with browser_click_ref.",
            serde_json::json!({
                "login": str_prop("Vault login id (see the app's More → Logins list). If omitted, the login is matched against the site."),
                "site": str_prop("URL or host to match a saved login against. Defaults to the current page's host (tracked from the last browser_navigate)."),
            }),
            &[],
        ),
        Capability::Browser,
        move |args| fill_login(&c, &store, args),
        extra,
    );
}

fn login_err(code: &str, cause: String) -> PantheonError {
    PantheonError::new(
        code,
        Layer::Execution,
        false,
        cause,
        "add or fix the login in the app under More → Logins (or the dashboard's logins API), then retry",
        "",
    )
}

fn vault_err(e: pantheon_secrets::SecretsError) -> PantheonError {
    PantheonError::new(
        "LOGIN_VAULT_UNAVAILABLE",
        Layer::Execution,
        false,
        format!("login vault unavailable: {e}"),
        "check the data directory is writable and logins.json is valid",
        "",
    )
}

/// Resolve which vault credential to fill: explicit `login` id wins;
/// otherwise match the stored sites against `site` (or the current
/// page's host when omitted).
fn resolve_credential(
    store: &LoginStore,
    login: Option<&str>,
    site: Option<&str>,
    ctx: &Ctx,
) -> Result<pantheon_secrets::LoginCredential, PantheonError> {
    if let Some(id) = login {
        return store.get(id).map_err(vault_err)?.ok_or_else(|| {
            login_err(
                "LOGIN_UNKNOWN",
                format!("unknown login '{id}': no vault entry with that id"),
            )
        });
    }
    let host = match site {
        Some(s) => {
            let h = host_of(s);
            if h.is_empty() {
                return Err(login_err(
                    "LOGIN_NO_HOST",
                    format!("could not read a host from site '{s}': pass a bare host like \"example.com\""),
                ));
            }
            h
        }
        None => ctx.current_host().ok_or_else(|| {
            login_err(
                "LOGIN_NO_HOST",
                "could not determine the current page's host: navigate to the login page with browser_navigate first".to_string(),
            )
        })?,
    };
    let all = store.list().map_err(vault_err)?;
    let matches: Vec<&pantheon_secrets::LoginCredential> = all
        .iter()
        .filter(|c| host_matches_site(&c.site, &host))
        .collect();
    match matches.len() {
        0 => Err(login_err(
            "LOGIN_NO_MATCH",
            format!("no saved login matches '{host}': add one in the app under More → Logins, or pass an explicit login id"),
        )),
        1 => Ok(matches[0].clone()),
        _ => {
            let ids: Vec<&str> = matches.iter().map(|c| c.id.as_str()).collect();
            Err(login_err(
                "LOGIN_AMBIGUOUS",
                format!(
                    "multiple saved logins match '{host}': {} - pass the login id explicitly",
                    ids.join(", ")
                ),
            ))
        }
    }
}

/// The credential site must match the actual current page host on
/// every resolution path - explicit login id and explicit site
/// included. Unknown host fails closed: a vault password is never
/// filled into a page whose origin was not verified.
fn verify_credential_host(
    cred: &pantheon_secrets::LoginCredential,
    actual_host: Option<&str>,
) -> Result<(), PantheonError> {
    match actual_host {
        Some(host) if host_matches_site(&cred.site, host) => Ok(()),
        Some(host) => Err(login_err(
            "LOGIN_HOST_MISMATCH",
            format!(
                "refusing to fill login '{}' (site {}) on current page host {host}: navigate to the login's site first",
                cred.id, cred.site
            ),
        )),
        None => Err(login_err(
            "LOGIN_HOST_MISMATCH",
            format!(
                "refusing to fill login '{}' (site {}): could not verify the current page host; navigate to the login page with browser_navigate first",
                cred.id, cred.site
            ),
        )),
    }
}

fn fill_login(ctx: &Ctx, store: &LoginStore, args: &str) -> Result<String, PantheonError> {
    let v = parse_args(args)?;
    let login = arg_opt_str(&v, "login");
    let site = arg_opt_str(&v, "site");

    // 1. Resolve the credential. Only metadata (id/site/username) is
    //    read here; the password leaves the vault straight into the
    //    backend argv in step 3 - never into model-visible text.
    let cred = resolve_credential(store, login.as_deref(), site.as_deref(), ctx)?;

    // 2. Snapshot first, then verify the credential site against the
    //    actual page host (the snapshot's own URL when the backend
    //    reports one, else the tracked record, which navigation-
    //    capable actions invalidate). The password is read only after
    //    the host check passes.
    let snap = ctx.call(vec!["snapshot".into()])?;
    let actual_host = extract_url(&snap)
        .map(|u| host_of(&u))
        .filter(|h| !h.is_empty())
        .or_else(|| ctx.current_host());
    verify_credential_host(&cred, actual_host.as_deref())?;
    let password = store
        .password_for(&cred.id)
        .map_err(vault_err)?
        .ok_or_else(|| {
            login_err(
                "LOGIN_NO_PASSWORD",
                format!("login '{}' has no password stored", cred.id),
            )
        })?;

    // 3. Locate the fields in the snapshot taken above.
    let fields = find_login_fields(&snap).map_err(|e| match e {
        FillError::NoFields => login_err(
            "LOGIN_NO_FIELDS",
            "no username or password fields found on the current page: navigate to the login page first, then retry".to_string(),
        ),
        FillError::AmbiguousPasswordFields(n) => login_err(
            "LOGIN_AMBIGUOUS_FIELDS",
            format!(
                "found {n} password fields - ambiguous which form to fill: snapshot the page and fill the exact refs with browser_fill_ref instead"
            ),
        ),
    })?;

    // 4. Fill. Secrets go only into the backend argv; failures are
    //    redacted by `Ctx::fill_secret`.
    let mut filled = Vec::new();
    if let Some(u) = &fields.username {
        ctx.fill_secret(&u.r, &cred.username)?;
        // The result names the field label and ref, never the username
        // value itself: the docstring promises the result carries only
        // the login id and filled field labels, and a username is
        // credential material the model does not need echoed back.
        filled.push(format!("username → \"{}\" ({})", u.label, u.r));
    }
    if let Some(p) = &fields.password {
        ctx.fill_secret(&p.r, password.expose())?;
        filled.push(format!("password → \"{}\" ({})", p.label, p.r));
    }

    Ok(format!(
        "Filled saved login '{}' ({}): {}. The form was not submitted.",
        cred.id,
        cred.site,
        filled.join(", ")
    ))
}

/// Register the `browser_*` toolset. When `opts.enabled` is false this
/// registers nothing and returns `Ok`. The tool surface adapts to
/// `opts.backend`: the full interactive surface on GSD, the interactive
/// surface without `browser_act` on the other backends.
pub fn register_browser_tools(
    reg: &mut ToolRegistry,
    opts: BrowserOptions,
) -> Result<(), PantheonError> {
    if !opts.enabled {
        return Ok(());
    }
    // Fail fast on config misconfiguration (missing API key, bad endpoint shape) instead
    // of registering dead tools: that is what `build_backend` validates. It deliberately
    // does not prove the backend works - the GSD/Playwright binary's presence on PATH and
    // endpoint reachability are only observable on first `invoke` (construction is lazy:
    // no network, no subprocess, no browser launch), so a missing binary surfaces on the
    // first tool call, not at registration.
    let backend = build_backend(opts.backend, &opts.backend_config)?;
    let kind = opts.backend;
    let ctx = Ctx {
        backend,
        sessions: Arc::new(SessionManager::new(opts.idle_timeout_secs)),
        run_id: opts.run_id,
        on_activity: opts.on_activity,
        login_store: opts.login_store,
        screenshot_dir: opts.screenshot_dir,
        last_url: Arc::new(Mutex::new(HashMap::new())),
    };

    register_tool(
        reg,
        &ctx,
        "browser_navigate",
        &format!("Navigate the browser to a URL. {SEARCH_VS_BROWSE}"),
        serde_json::json!({ "url": str_prop("The URL to navigate to") }),
        &["url"],
        false,
        None,
        |_, v| {
            let url = arg_str(&v, "url")?;
            Ok(vec!["navigate".into(), guard_navigate_url(&url)?])
        },
    );
    // The interactive surface: history, snapshots, refs, typing,
    // waiting. Every remaining backend serves it.
    register_tool(
        reg,
        &ctx,
        "browser_back",
        "Go back one page in the browser history.",
        serde_json::json!({}),
        &[],
        false,
        None,
        |_, _| Ok(vec!["back".into()]),
    );
    register_tool(
        reg,
        &ctx,
        "browser_forward",
        "Go forward one page in the browser history.",
        serde_json::json!({}),
        &[],
        false,
        None,
        |_, _| Ok(vec!["forward".into()]),
    );
    register_tool(
    reg,
    &ctx,
    "browser_reload",
    "Reload the current page. Refs from the previous snapshot are invalidated - snapshot again before interacting.",
    serde_json::json!({}),
    &[],
    false,
    None,
    |_, _| Ok(vec!["reload".into()]),
    );
    register_tool(
        reg,
        &ctx,
        "browser_snapshot",
        &format!(
            "Capture the page's interactive elements as a list of refs like @v1:e1. \
         Always snapshot before clicking/typing: refs are INVALIDATED on any page change \
         (stale refs error - take a fresh snapshot, never retry the old ref). {SEARCH_VS_BROWSE}"
        ),
        serde_json::json!({}),
        &[],
        true,
        None,
        |_, _| Ok(vec!["snapshot".into()]),
    );
    register_tool(
        reg,
        &ctx,
        "browser_click_ref",
        "Click the element identified by a ref from the latest browser_snapshot (e.g. @v1:e1).",
        serde_json::json!({ "ref": str_prop("Ref from the latest snapshot, e.g. @v1:e1") }),
        &["ref"],
        false,
        None,
        |_, v| Ok(vec!["click-ref".into(), arg_str(&v, "ref")?]),
    );
    register_tool(
        reg,
        &ctx,
        "browser_hover_ref",
        "Hover over the element identified by a ref from the latest browser_snapshot.",
        serde_json::json!({ "ref": str_prop("Ref from the latest snapshot, e.g. @v1:e1") }),
        &["ref"],
        false,
        None,
        |_, v| Ok(vec!["hover-ref".into(), arg_str(&v, "ref")?]),
    );
    register_tool(
        reg,
        &ctx,
        "browser_fill_ref",
        "Fill a form field identified by a ref from the latest browser_snapshot with text.",
        serde_json::json!({
            "ref": str_prop("Ref from the latest snapshot, e.g. @v1:e1"),
            "text": str_prop("Text to fill into the field"),
        }),
        &["ref", "text"],
        false,
        None,
        |_, v| {
            Ok(vec![
                "fill-ref".into(),
                arg_str(&v, "ref")?,
                arg_str(&v, "text")?,
            ])
        },
    );
    register_tool(
    reg,
    &ctx,
    "browser_click",
    "Click an element by CSS selector. Prefer browser_snapshot + browser_click_ref when you can see the element - selectors are brittle.",
    serde_json::json!({ "selector": str_prop("CSS selector of the element to click") }),
    &["selector"],
    false,
    None,
    |_, v| Ok(vec!["click".into(), arg_str(&v, "selector")?]),
    );
    register_tool(
    reg,
    &ctx,
    "browser_type",
    "Type text into an element by CSS selector. Prefer browser_snapshot + browser_fill_ref when you can see the field.",
    serde_json::json!({
        "selector": str_prop("CSS selector of the input"),
        "text": str_prop("Text to type"),
    }),
    &["selector", "text"],
    false,
    None,
    |_, v| {
        Ok(vec![
            "type".into(),
            arg_str(&v, "selector")?,
            arg_str(&v, "text")?,
        ])
    },
    );
    register_tool(
        reg,
        &ctx,
        "browser_press",
        "Press a keyboard key (e.g. Enter, Escape, Tab, ArrowDown).",
        serde_json::json!({ "key": str_prop("Key name, e.g. Enter") }),
        &["key"],
        false,
        None,
        |_, v| Ok(vec!["press".into(), arg_str(&v, "key")?]),
    );
    register_tool(
    reg,
    &ctx,
    "browser_wait_for",
    "Wait until a condition holds on the page. Conditions: selector_visible, selector_hidden, url_contains, text_visible, text_hidden, delay (pauses --value milliseconds), network_idle. Use after navigation before snapshotting a JS-heavy page.",
    serde_json::json!({
        "condition": str_prop("Condition to wait for: selector_visible | selector_hidden | url_contains | text_visible | text_hidden | delay | network_idle"),
        "value": str_prop("Condition value: CSS selector, URL substring, text, or milliseconds for delay"),
        "timeout_ms": str_prop("Maximum wait in milliseconds (gsd-browser only; clamped to the shared 30 s wait cap like every backend)"),
    }),
    &["condition"],
    false,
    None,
    |_, v| {
        let mut argv = vec![
            "wait-for".into(),
            "--condition".into(),
            arg_str(&v, "condition")?,
        ];
        if let Some(val) = arg_opt_str(&v, "value") {
            argv.push("--value".into());
            argv.push(val);
        }
        if let Some(ms) = arg_opt_str(&v, "timeout_ms") {
            argv.push("--timeout".into());
            // The gsd path is the only one that honors a caller timeout;
            // clamp it to the single shared wait cap so no wait path
            // outlives WAIT_CAP. An unparsable value passes through
            // untouched for the CLI to reject as before.
            let capped = ms
                .trim()
                .parse::<u64>()
                .map(|n| n.min(WAIT_CAP.as_millis() as u64).to_string())
                .unwrap_or(ms);
            argv.push(capped);
        }
        Ok(argv)
    },
    );

    // Credential autofill: snapshot → locate fields → fill from the
    // vault. Inside the interactive surface, and only when a login
    // store is wired - otherwise the tool is not registered at all.
    register_fill_login(reg, &ctx);

    register_tool(
        reg,
        &ctx,
        "browser_extract",
        &format!(
            "Extract structured data from the page using a JSON schema whose properties carry \
             _selector / _attribute hints, e.g. {{\"properties\":{{\"title\":{{\"_selector\":\"h1\"}}}}}}. \
             For JS-heavy pages this sees what web_search snippets cannot. {SEARCH_VS_BROWSE}"
        ),
        serde_json::json!({
            "schema": str_prop("JSON schema with a \"properties\" object; each property is {\"_selector\": \"css\", \"_attribute\": \"href\"?} (a bare property map is wrapped automatically)"),
            "selector": str_prop("Optional CSS selector to scope extraction to part of the page"),
            "multiple": str_prop("Set to \"true\" to extract an array of items in container-selector mode"),
        }),
        &["schema"],
        true,
        None,
        |_, v| {
            let mut argv = vec![
                "extract".to_string(),
                "--schema".to_string(),
                normalize_extract_schema(&arg_str(&v, "schema")?),
            ];
            if let Some(sel) = arg_opt_str(&v, "selector") {
                argv.push("--selector".into());
                argv.push(sel);
            }
            if arg_opt_str(&v, "multiple").as_deref() == Some("true") {
                argv.push("--multiple".into());
            }
            Ok(argv)
        },
    );

    // browser_act: GSD only - it is the one backend with a semantic-intent
    // engine (`act --intent`, verified against gsd-browser 0.1.24).
    // `act` clicks the top intent candidate with NO minimum score
    // threshold upstream. Mirrors the git-push pattern: when
    // act_require_approval is on, the call picks up Capability::BrowserAct
    // so the run loop parks for human approval. The description steers
    // the model to the safer pattern first.
    //
    // On every other backend the tool is still registered, but as an erroring stub:
    // omitting it surfaces as a bare TOOL_UNKNOWN, which reads like a registry bug and
    // invites retries. The stub names the backend, the GSD-only reason, and the safer
    // pattern, so the model self-corrects in one step.
    if kind != BackendKind::Gsd {
        let backend_name = kind.id().to_string();
        reg.register_with(
            schema(
                "browser_act",
                "AUTONOMOUS ACTION - GSD backend only; this backend does not offer it. Use browser_snapshot, verify the target yourself, then browser_click_ref / browser_fill_ref on the exact ref.",
                serde_json::json!({
                    "intent": str_prop("Semantic intent (accepted, then refused: this backend has no intent engine)"),
                    "scope": str_prop("Optional CSS selector to narrow the search area"),
                }),
                &["intent"],
            ),
            Capability::Browser,
            move |_args| {
                Err(berr(
                    "BROWSER_UNSUPPORTED_COMMAND",
                    format!(
                        "browser_act is only available on the gsd backend (active backend: {backend_name}): snapshot the page and use browser_click_ref / browser_fill_ref on the exact ref instead"
                    ),
                ))
            },
            None,
        );
    }
    if kind == BackendKind::Gsd {
        let act_extra: Option<ArgCapabilities> = if opts.act_require_approval {
            Some(Box::new(|_args: &str| vec![Capability::BrowserAct]))
        } else {
            None
        };
        register_tool(
        reg,
        &ctx,
        "browser_act",
        "AUTONOMOUS ACTION - use only as a last resort. Performs a low-confidence semantic action, clicking the top intent candidate with NO minimum score threshold. SAFER PATTERN FIRST: browser_snapshot, verify the target yourself, then browser_click_ref / browser_fill_ref on the exact ref. Approval-gated by policy.",
        serde_json::json!({
            "intent": str_prop("Semantic intent: submit_form | close_dialog | primary_cta | search_field | next_step | dismiss | auth_action | back_navigation"),
            "scope": str_prop("Optional CSS selector to narrow the search area"),
        }),
        &["intent"],
        false,
        act_extra,
        |_, v| {
            let mut argv = vec![
                "act".to_string(),
                "--intent".to_string(),
                arg_str(&v, "intent")?,
            ];
            if let Some(scope) = arg_opt_str(&v, "scope") {
                argv.push("--scope".into());
                argv.push(scope);
            }
            Ok(argv)
        },
    );
    }

    register_tool(
        reg,
        &ctx,
        "browser_screenshot",
        "Capture a screenshot of the current page to a file path. The path is confined to the screenshots directory: a bare file name lands there, and an absolute path must already be inside it.",
        serde_json::json!({
            "path": str_prop("File path to write the screenshot to (confined to the screenshots directory)"),
            "format": str_prop("Image format, e.g. png (default)"),
        }),
        &["path"],
        false,
        None,
        |c, v| {
            let confined =
                confine_screenshot_path(c.screenshot_dir.as_deref(), &arg_str(&v, "path")?)?;
            if let Some(d) = &c.screenshot_dir {
                let _ = std::fs::create_dir_all(d);
            }
            Ok(vec![
                "screenshot".into(),
                "--output".into(),
                confined.display().to_string(),
                "--format".into(),
                arg_opt_str(&v, "format").unwrap_or_else(|| "png".to_string()),
            ])
        },
    );
    register_tool(
        reg,
        &ctx,
        "browser_page_source",
        &format!(
            "Return the current page's raw HTML source. Large output is compacted. \
             Prefer browser_extract for readable content; use this when you need markup or scripts. {SEARCH_VS_BROWSE}"
        ),
        serde_json::json!({}),
        &[],
        true,
        None,
        |_, _| Ok(vec!["page-source".into()]),
    );

    Ok(())
}

#[cfg(test)]
mod tools_tests {
    use super::*;
    use crate::browser::backend::BrowserBackend;

    struct StubBackend;

    impl BrowserBackend for StubBackend {
        fn invoke(
            &self,
            argv: &[String],
            _session: &str,
        ) -> Result<serde_json::Value, BrowserError> {
            match argv.first().map(String::as_str) {
                Some("navigate") => {
                    let url = argv.get(1).cloned().unwrap_or_default();
                    if url.contains("fail") {
                        Err(BrowserError::Failed {
                            argv: argv.to_vec(),
                            exit: Some(1),
                            stderr: "navigation failed".to_string(),
                        })
                    } else {
                        Ok(serde_json::json!({"url": url}))
                    }
                }
                _ => Ok(serde_json::json!({})),
            }
        }

        fn stop_daemon(&self, _session: &str) -> Result<(), BrowserError> {
            Ok(())
        }
    }

    fn stub_ctx() -> Ctx {
        Ctx {
            backend: Arc::new(StubBackend),
            sessions: Arc::new(SessionManager::new(60)),
            run_id: Arc::new(|| "default".to_string()),
            on_activity: None,
            login_store: None,
            screenshot_dir: None,
            last_url: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    #[test]
    fn failed_navigation_does_not_poison_last_url() {
        let ctx = stub_ctx();
        ctx.call(vec!["navigate".into(), "https://ok.example/".into()])
            .expect("ok navigate");
        assert_eq!(ctx.current_host().as_deref(), Some("ok.example"));
        assert!(ctx
            .call(vec!["navigate".into(), "https://fail.example/".into()])
            .is_err());
        // Still the old page: the failed navigation recorded nothing.
        assert_eq!(ctx.current_host().as_deref(), Some("ok.example"));
    }

    /// Backend whose snapshot reports a fixed page URL and records fills.
    struct PageBackend {
        url: String,
        fills: Arc<Mutex<Vec<String>>>,
    }

    impl BrowserBackend for PageBackend {
        fn invoke(
            &self,
            argv: &[String],
            _session: &str,
        ) -> Result<serde_json::Value, BrowserError> {
            match argv.first().map(String::as_str) {
                Some("snapshot") => Ok(serde_json::json!({
                    "version": 1,
                    "url": self.url,
                    "elements": [
                        {"ref": "@v1:e0", "role": "textbox", "name": "Username"},
                        {"ref": "@v1:e1", "role": "textbox", "name": "Password", "type": "password"}
                    ]
                })),
                Some("fill-ref") => {
                    self.fills
                        .lock()
                        .expect("fills lock")
                        .push(argv.get(2).cloned().unwrap_or_default());
                    Ok(serde_json::json!({"ok": true}))
                }
                _ => Ok(serde_json::json!({})),
            }
        }

        fn stop_daemon(&self, _session: &str) -> Result<(), BrowserError> {
            Ok(())
        }
    }

    fn login_store_with_github() -> (std::path::PathBuf, LoginStore, String) {
        let dir = std::env::temp_dir().join(format!(
            "pantheon-fill-login-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let store = LoginStore::open(&dir);
        let cred = store
            .create("github.com", "octo", "hunter2-secret")
            .expect("create login");
        (dir, store, cred.id)
    }

    #[test]
    fn fill_login_refuses_credential_on_wrong_page_host() {
        let (dir, store, id) = login_store_with_github();
        for args in [
            format!(r#"{{"login":"{id}"}}"#),
            r#"{"site":"github.com"}"#.to_string(),
        ] {
            let fills = Arc::new(Mutex::new(Vec::new()));
            let mut ctx = stub_ctx();
            ctx.backend = Arc::new(PageBackend {
                url: "https://evil.example/login".into(),
                fills: Arc::clone(&fills),
            });
            let err = fill_login(&ctx, &store, &args).expect_err("wrong host refused");
            assert_eq!(err.code, "LOGIN_HOST_MISMATCH", "{args}: {err:?}");
            assert!(
                fills.lock().expect("fills lock").is_empty(),
                "nothing filled on mismatch: {args}"
            );
        }
        // Same credential on its own host fills.
        let fills = Arc::new(Mutex::new(Vec::new()));
        let mut ctx = stub_ctx();
        ctx.backend = Arc::new(PageBackend {
            url: "https://github.com/login".into(),
            fills: Arc::clone(&fills),
        });
        let out = fill_login(&ctx, &store, &format!(r#"{{"login":"{id}"}}"#))
            .expect("matching host fills");
        assert!(out.contains("Filled saved login"), "{out}");
        assert_eq!(fills.lock().expect("fills lock").len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn click_without_reported_url_invalidates_tracked_host() {
        let ctx = stub_ctx();
        ctx.call(vec!["navigate".into(), "https://ok.example/".into()])
            .expect("navigate");
        assert_eq!(ctx.current_host().as_deref(), Some("ok.example"));
        // A click may navigate; with no URL in the response the old
        // host must not vouch for a later credential fill.
        ctx.call(vec!["click-ref".into(), "@v1:e0".into()])
            .expect("click");
        assert_eq!(ctx.current_host(), None);
    }

    #[test]
    fn secret_scrubbed_from_argv_stderr_detail_and_stale_ref() {
        let secret = "hunter2-secret";
        let failed = redact_secret_error(
            BrowserError::Failed {
                argv: vec!["fill-ref".into(), "@v1:e2".into(), secret.to_string()],
                exit: Some(1),
                stderr: format!("backend echoed {secret} back"),
            },
            secret,
        );
        let text = format!("{failed}");
        assert!(!text.contains(secret), "stderr leak: {text}");
        assert!(text.contains("•••"));

        let bad = redact_secret_error(
            BrowserError::BadOutput {
                argv: vec!["fill-ref".into(), "@v1:e2".into(), secret.into()],
                detail: format!("weird output mentioning {secret}"),
            },
            secret,
        );
        assert!(!format!("{bad}").contains(secret));

        let stale = redact_secret_error(
            BrowserError::StaleRef {
                message: format!("ref expired after {secret}"),
            },
            secret,
        );
        assert!(!format!("{stale}").contains(secret));
    }

    #[test]
    fn screenshot_paths_are_confined() {
        use std::path::Path;
        let dir = Path::new("/data/screenshots");
        assert_eq!(
            confine_screenshot_path(Some(dir), "shot.png").unwrap(),
            Path::new("/data/screenshots/shot.png")
        );
        assert_eq!(
            confine_screenshot_path(Some(dir), "sub/shot.png").unwrap(),
            Path::new("/data/screenshots/sub/shot.png")
        );
        assert_eq!(
            confine_screenshot_path(Some(dir), "/data/screenshots/a.png").unwrap(),
            Path::new("/data/screenshots/a.png")
        );
        assert!(confine_screenshot_path(Some(dir), "/etc/passwd").is_err());
        assert!(confine_screenshot_path(Some(dir), "../escape.png").is_err());
        assert!(confine_screenshot_path(Some(dir), "sub/../../escape.png").is_err());
        // Interior `..` that escapes after joining: a component-wise
        // starts_with check would wrongly pass these.
        assert!(confine_screenshot_path(Some(dir), "/data/screenshots/../escape.png").is_err());
        assert!(
            confine_screenshot_path(Some(dir), "/data/screenshots/sub/../../escape.png").is_err()
        );
        // Interior `..` that stays inside normalizes to the file.
        assert_eq!(
            confine_screenshot_path(Some(dir), "a/../shot.png").unwrap(),
            Path::new("/data/screenshots/shot.png")
        );
        // No dir configured: bare names pass, absolute and escapes fail.
        assert_eq!(
            confine_screenshot_path(None, "shot.png").unwrap(),
            Path::new("shot.png")
        );
        assert!(confine_screenshot_path(None, "/tmp/shot.png").is_err());
        assert!(confine_screenshot_path(None, "../shot.png").is_err());
        assert!(confine_screenshot_path(None, "").is_err());
    }

    /// A symlink planted inside the screenshots dir must not smuggle
    /// the write outside it: lexical confinement alone passes these,
    /// the canonical stage rejects them.
    #[test]
    #[cfg(unix)]
    fn screenshot_symlink_planting_is_rejected() {
        use std::os::unix::fs::symlink;
        let base = std::env::temp_dir().join(format!("pantheon-shot-conf-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let dir = base.join("screenshots");
        let outside = base.join("outside");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        symlink(outside.join("secret.png"), dir.join("planted.png")).unwrap();
        assert!(confine_screenshot_path(Some(&dir), "planted.png").is_err());
        symlink(&outside, dir.join("linkdir")).unwrap();
        assert!(confine_screenshot_path(Some(&dir), "linkdir/shot.png").is_err());
        std::fs::write(dir.join("real.png"), b"x").unwrap();
        assert_eq!(
            confine_screenshot_path(Some(&dir), "real.png").unwrap(),
            std::fs::canonicalize(&dir).unwrap().join("real.png")
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn browser_act_on_non_gsd_is_an_erroring_stub_not_unknown() {
        let mut reg = ToolRegistry::new();
        let opts = BrowserOptions {
            enabled: true,
            backend: BackendKind::Playwright,
            ..BrowserOptions::default()
        };
        register_browser_tools(&mut reg, opts).expect("register");
        assert!(reg.names().contains(&"browser_act".to_string()));
        let err = reg
            .execute("browser_act", r#"{"intent":"dismiss"}"#)
            .expect_err("stub must refuse");
        assert_eq!(err.code, "BROWSER_UNSUPPORTED_COMMAND");
        assert!(err.cause.contains("gsd"), "cause: {}", err.cause);
    }

    #[test]
    fn browser_act_on_gsd_is_registered() {
        let mut reg = ToolRegistry::new();
        let opts = BrowserOptions {
            enabled: true,
            backend: BackendKind::Gsd,
            ..BrowserOptions::default()
        };
        register_browser_tools(&mut reg, opts).expect("register");
        assert!(reg.names().contains(&"browser_act".to_string()));
    }

    #[test]
    fn navigate_refuses_local_files_and_cloud_metadata() {
        for url in [
            "file:///home/ubuntu/.ssh/id_rsa",
            "data:text/html,<h1>x</h1>",
            "javascript:alert(1)",
            "http://169.254.169.254/latest/meta-data/",
            "http://2852039166/latest/meta-data/",
            "http://0xa9fea9fe/latest/meta-data/",
            "http://[fe80::1]/",
            "http://[fd00:ec2::254]/latest/meta-data/",
            "http://[::ffff:169.254.169.254]/",
            "http://metadata.google.internal/computeMetadata/v1/",
            "http://metadata.google.internal./computeMetadata/v1/",
            "http://METADATA.GOOGLE.INTERNAL./",
            "http://metadata/",
            "http://instance-data/",
        ] {
            let err = guard_navigate_url(url).expect_err(url);
            assert!(
                err.code == "BROWSER_BAD_URL" || err.code == "BROWSER_BLOCKED_URL",
                "{url}: {}",
                err.code
            );
        }
    }

    #[test]
    fn navigate_allows_ordinary_http_and_local_dev_servers() {
        for url in [
            "https://example.com/path?q=1",
            "http://localhost:3000",
            "http://127.0.0.1:8080/",
            "about:blank",
        ] {
            assert_eq!(guard_navigate_url(url).unwrap(), url);
        }
    }

    #[test]
    fn navigate_blocks_link_local_addresses_and_metadata_ula() {
        assert!(ipv4_is_blocked("169.254.169.254".parse().unwrap()));
        assert!(ipv4_is_blocked("169.254.0.1".parse().unwrap()));
        assert!(!ipv4_is_blocked("127.0.0.1".parse().unwrap()));
        assert!(!ipv4_is_blocked("10.0.0.1".parse().unwrap()));
        assert!(ipv6_is_blocked("fe80::1".parse().unwrap()));
        assert!(ipv6_is_blocked("fd00:ec2::254".parse().unwrap()));
        assert!(ipv6_is_blocked("::ffff:169.254.169.254".parse().unwrap()));
        assert!(!ipv6_is_blocked("::1".parse().unwrap()));
    }
}
