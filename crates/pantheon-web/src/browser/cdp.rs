//! Shared raw-CDP driver over `chromiumoxide` (=0.9.1, pinned) that turns
//! canonical browser argv (see [`super::backend`]) into CDP commands. Shared
//! by native (launched Chrome), Steel and Browserbase (both hand us a
//! websocket URL, raw-CDP subset).
//!
//! ## CDP schema drift
//!
//! Chrome's CDP schema moves under the client (Chrome 142 broke chromiumoxide
//! 0.6's protocol types). Two defenses: pin the crate exact (`=0.9.1`), and
//! never hard-fail on unknown *events* — chromiumoxide 0.9 deserializes
//! unrecognized event methods into `CdpEvent::Other(serde_json::Value)` and
//! the handler keeps going (verified in the vendored source,
//! `chromiumoxide_cdp-0.9.1/src/cdp.rs`, the
//! `_ => CdpEvent::Other(..)` arm). Command responses drop unknown fields via
//! default serde behavior.
//!
//! ## Ref model
//!
//! `snapshot` walks `Accessibility.getFullAXTree` and assigns versioned refs
//! (`@v{n}:e{m}`) anchored on `backendDOMNodeId`. Refs invalidate every new
//! snapshot; using an old version is [`BrowserError::StaleRef`], matching
//! gsd-browser.
//!
//! ## Threading
//!
//! chromiumoxide is async (tokio); [`BrowserBackend`] is sync, so the driver
//! owns one shared multi-thread tokio runtime and `block_on`s each call. The
//! handler future is parked on a spawned task per connection (chromiumoxide
//! needs it polled).

use super::backend::WAIT_CAP;
use super::error::BrowserError;
use super::measure;
use chromiumoxide::cdp::browser_protocol::{accessibility, dom, emulation, page as cdp_page};
use chromiumoxide::cdp::js_protocol::runtime;
use chromiumoxide::error::CdpError;
use chromiumoxide::{Browser, BrowserConfig, Handler, Page};
use futures::StreamExt;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::Duration;

/// per-command op timeout default (seconds)
pub const DEFAULT_OP_TIMEOUT_SECS: u64 = 120;

/// poll interval for `wait-for` conditions
const WAIT_POLL: Duration = Duration::from_millis(250);

/// one shared tokio runtime for all CDP drivers in the process
pub(crate) fn shared_runtime() -> &'static tokio::runtime::Runtime {
    static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .thread_name("pantheon-cdp")
            .build()
            .expect("failed to build CDP tokio runtime")
    })
}

/// one versioned ref target: an AX node anchored on its backend DOM id
#[derive(Debug, Clone)]
pub struct RefTarget {
    pub backend_node_id: i64,
    pub role: String,
    pub name: String,
}

/// versioned ref table for one session page
#[derive(Debug, Default)]
pub struct RefTable {
    version: u64,
    entries: HashMap<String, RefTarget>,
}

impl RefTable {
    /// rebuild from a fresh AX snapshot; returns the new version and the
    /// JSON-serializable element list
    pub fn rebuild(&mut self, nodes: &[(i64, String, String)]) -> (u64, Vec<serde_json::Value>) {
        self.version += 1;
        self.entries.clear();
        let v = self.version;
        let mut out = Vec::with_capacity(nodes.len());
        for (i, (backend_node_id, role, name)) in nodes.iter().enumerate() {
            let r = format!("@v{v}:e{i}");
            self.entries.insert(
                r.clone(),
                RefTarget {
                    backend_node_id: *backend_node_id,
                    role: role.clone(),
                    name: name.clone(),
                },
            );
            out.push(serde_json::json!({
                "ref": r,
                "role": role,
                "name": name,
            }));
        }
        (v, out)
    }

    /// resolve a ref string, enforcing version freshness
    pub fn resolve(&self, r: &str) -> Result<&RefTarget, BrowserError> {
        let v: u64 = r
            .strip_prefix("@v")
            .and_then(|s| s.split(':').next())
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| BrowserError::StaleRef {
                message: format!("malformed ref '{r}': take a fresh snapshot"),
            })?;
        if v != self.version {
            return Err(BrowserError::StaleRef {
                message: format!(
                    "ref {r} is from snapshot v{v}, current is v{}: take a fresh snapshot",
                    self.version
                ),
            });
        }
        self.entries.get(r).ok_or_else(|| BrowserError::StaleRef {
            message: format!("unknown ref '{r}': take a fresh snapshot"),
        })
    }
}

/// per-session driver state: one page plus its ref table
struct SessionState {
    page: Page,
    refs: RefTable,
}

struct DriverInner {
    browser: Option<Browser>,
    /// parked handler-poll task; dropped with the driver
    _handler_task: Option<tokio::task::JoinHandle<()>>,
    sessions: HashMap<String, SessionState>,
}

/// how the driver reaches a browser
enum Connector {
    Launch {
        chrome_path: Option<PathBuf>,
        headless: bool,
        request_timeout: Duration,
        /// explicit `--no-sandbox` opt-in; `false` unless
        /// [`CdpDriver::with_no_sandbox`] was called with `true`. never
        /// default to unsandboxed.
        no_sandbox: bool,
    },
    Connect {
        url: String,
    },
}

/// raw-CDP driver shared by native, Steel and Browserbase. lazy: nothing
/// dials out until the first command.
pub struct CdpDriver {
    connector: Connector,
    /// async mutex: `Browser::new_page` needs `&Browser` across an await,
    /// which a std mutex can't lend. one lock guards init + page creation;
    /// command dispatch runs unlocked.
    inner: tokio::sync::Mutex<DriverInner>,
    op_timeout_secs: u64,
    /// backend name used in [`BrowserError::UnsupportedCommand`]
    backend_name: String,
}

impl CdpDriver {
    /// lazy local-Chrome driver
    pub fn launch_lazy(
        chrome_path: Option<PathBuf>,
        headless: bool,
        backend_name: impl Into<String>,
    ) -> Self {
        Self {
            connector: Connector::Launch {
                chrome_path,
                headless,
                request_timeout: Duration::from_secs(DEFAULT_OP_TIMEOUT_SECS),
                no_sandbox: false,
            },
            inner: tokio::sync::Mutex::new(DriverInner {
                browser: None,
                _handler_task: None,
                sessions: HashMap::new(),
            }),
            op_timeout_secs: DEFAULT_OP_TIMEOUT_SECS,
            backend_name: backend_name.into(),
        }
    }

    /// lazy websocket driver (Steel/Browserbase URL). Empty URL fails at
    /// construction, not on first tool call.
    pub fn connect_lazy(
        url: String,
        backend_name: impl Into<String>,
    ) -> Result<Self, BrowserError> {
        if url.trim().is_empty() {
            return Err(BrowserError::Failed {
                argv: vec![],
                exit: None,
                stderr: "CDP websocket URL is empty".into(),
            });
        }
        Ok(Self {
            connector: Connector::Connect { url },
            inner: tokio::sync::Mutex::new(DriverInner {
                browser: None,
                _handler_task: None,
                sessions: HashMap::new(),
            }),
            op_timeout_secs: DEFAULT_OP_TIMEOUT_SECS,
            backend_name: backend_name.into(),
        })
    }

    /// explicit `--no-sandbox` opt-in for local Chrome. off by default:
    /// [`launch_lazy`] never passes it unless this is called with `true`
    /// (wired from `[browser] no_sandbox`). kept for environments that
    /// need it — headless CI containers running as root, where Chrome
    /// refuses to launch without it — but opting in warns loudly at launch
    /// (see [`start_browser`]). remote (`Connect`) drivers ignore it: they
    /// launch nothing locally.
    pub fn with_no_sandbox(mut self, no_sandbox: bool) -> Self {
        if let Connector::Launch {
            no_sandbox: flag, ..
        } = &mut self.connector
        {
            *flag = no_sandbox;
        }
        self
    }

    pub fn with_op_timeout(mut self, secs: u64) -> Self {
        self.op_timeout_secs = secs.max(1);
        if let Connector::Launch {
            request_timeout, ..
        } = &mut self.connector
        {
            *request_timeout = Duration::from_secs(self.op_timeout_secs);
        }
        self
    }

    fn cdp_err(&self, argv: &[String], e: impl std::fmt::Display) -> BrowserError {
        // never include the websocket URL (it can carry an API key query
        // param, e.g. Steel's `&apiKey=`)
        BrowserError::Failed {
            argv: argv.to_vec(),
            exit: None,
            stderr: format!("CDP error: {e}"),
        }
    }

    /// Launch or connect, returning the browser and its event handler.
    async fn start_browser(&self, argv: &[String]) -> Result<(Browser, Handler), BrowserError> {
        let start = async {
            match &self.connector {
                Connector::Launch {
                    chrome_path,
                    headless,
                    request_timeout,
                    no_sandbox,
                } => {
                    // `--no-sandbox` is Chrome's own flag, not Pantheon's,
                    // and strictly opt-in (see `with_no_sandbox`), never
                    // default. backends are documented as unsandboxed by
                    // design — the control is the capability gate, not
                    // Chrome's sandbox — but that choice must not silently
                    // become a sandboxed-off Chrome, so warn loudly at every
                    // opting-in launch. remote (`Connect`) never launches a
                    // browser, so this touches only the local path.
                    let mut builder = BrowserConfig::builder().request_timeout(*request_timeout);
                    if *no_sandbox {
                        eprintln!(
                            "WARNING: launching local Chrome with --no-sandbox (explicit [browser] no_sandbox opt-in): the browser runs without Chrome's sandbox; the capability gate is the only control"
                        );
                        builder = builder.no_sandbox();
                    }
                    if let Some(p) = chrome_path {
                        builder = builder.chrome_executable(p);
                    }
                    if !headless {
                        builder = builder.with_head();
                    }
                    let config = builder
                        .build()
                        .map_err(|e| CdpError::msg(format!("invalid browser config: {e}")))?;
                    Browser::launch(config).await
                }
                Connector::Connect { url } => Browser::connect(url.clone()).await,
            }
        };
        start.await.map_err(|e| self.cdp_err(argv, e))
    }

    /// get (creating) the page for a session, initializing the browser on
    /// first use
    async fn session_page(&self, session: &str, argv: &[String]) -> Result<Page, BrowserError> {
        let mut inner = self.inner.lock().await;
        if let Some(s) = inner.sessions.get(session) {
            return Ok(s.page.clone());
        }
        if inner.browser.is_none() {
            let (browser, mut handler) = self.start_browser(argv).await?;
            // chromiumoxide needs the handler future polled; park it on a
            // task for the connection's lifetime. unknown CDP events arrive
            // as `CdpEvent::Other` and are ignored — schema drift never
            // wedges the driver.
            //
            // The task finishing is how the driver learns the browser is
            // gone (see `replace_dead_browser`), so an ended stream and a
            // broken one must both end it: swallowing the error would leave a
            // dead browser looking alive and every later request waiting for
            // a reply that cannot come.
            inner._handler_task = Some(tokio::spawn(async move {
                while let Some(event) = handler.next().await {
                    if event.is_err() {
                        break;
                    }
                }
            }));
            inner.browser = Some(browser);
        }
        let page = inner
            .browser
            .as_ref()
            .expect("browser initialized above")
            .new_page("about:blank")
            .await
            .map_err(|e| self.cdp_err(argv, e))?;
        inner.sessions.insert(
            session.to_string(),
            SessionState {
                page: page.clone(),
                refs: RefTable::default(),
            },
        );
        Ok(page)
    }

    /// close the page for `session`, dropping its ref table
    pub fn close_session(&self, session: &str) {
        let page = shared_runtime().block_on(async {
            self.inner
                .lock()
                .await
                .sessions
                .remove(session)
                .map(|s| s.page)
        });
        if let Some(page) = page {
            let _ = shared_runtime().block_on(page.close());
        }
    }

    /// execute one canonical command in `session`
    ///
    /// A browser that has died leaves its event-handler task finished, so a
    /// failed command checks that before it is reported: a dead connection is
    /// replaced once, and the retry's own error - not a stale one - is what
    /// the caller sees. A failure on a live browser is that command's
    /// failure and is returned unchanged.
    pub fn execute(
        &self,
        argv: &[String],
        session: &str,
    ) -> Result<serde_json::Value, BrowserError> {
        match self.run(argv, session) {
            Ok(value) => Ok(value),
            Err(e) => {
                if !self.replace_dead_browser() {
                    return Err(e);
                }
                self.run(argv, session)
            }
        }
    }

    /// One attempt at one command on the browser this driver has.
    fn run(&self, argv: &[String], session: &str) -> Result<serde_json::Value, BrowserError> {
        let cmd = argv.first().map(String::as_str).unwrap_or("");
        if cmd.is_empty() {
            return Err(self.unsupported("(empty command)"));
        }
        let timeout = Duration::from_secs(self.op_timeout_secs);
        // render/capture load a trusted local file:// document for the design
        // gate; every browser-tool command is guarded before and after so a
        // redirect or page script cannot leave a blocked URL readable.
        let guard = !matches!(cmd, "render" | "capture");
        shared_runtime().block_on(async {
            let page = self.session_page(session, argv).await?;
            tokio::time::timeout(timeout, async {
                if guard && cmd != "navigate" {
                    self.guard_current_url(&page, session, argv).await?;
                }
                match self.dispatch(&page, session, argv).await {
                    Ok(value) => {
                        if guard && cmd != "navigate" {
                            self.guard_current_url(&page, session, argv).await?;
                        }
                        Ok(value)
                    }
                    Err(e) => {
                        if guard && super::backend::may_navigate(cmd) {
                            if let Ok(actual) = self.read_current_url(&page, argv).await {
                                if !super::backend::is_browser_error_page(&actual) {
                                    if let Err(blocked) = super::tools::guard_navigate_url(&actual)
                                    {
                                        self.close_blocked_session(&page, session).await;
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
            })
            .await
            .map_err(|_| BrowserError::Timeout {
                argv: argv.to_vec(),
                secs: self.op_timeout_secs,
            })?
        })
    }

    /// Close the page and drop its session so a blocked response can never be
    /// read through a later command.
    async fn close_blocked_session(&self, page: &Page, session: &str) {
        self.inner.lock().await.sessions.remove(session);
        let _ = page.clone().close().await;
    }

    /// Read `location.href`, retrying briefly while a navigation is swapping
    /// execution contexts. A closed page or non-transient error fails at once.
    async fn read_current_url(&self, page: &Page, argv: &[String]) -> Result<String, BrowserError> {
        let mut last_err = None;
        for attempt in 0..50 {
            match self.eval_js::<String>(page, argv, "location.href").await {
                Ok(url) => return Ok(url),
                Err(e) => {
                    let transient = {
                        let msg = e.to_string().to_ascii_lowercase();
                        msg.contains("context")
                            || msg.contains("navigat")
                            || msg.contains("destroyed")
                    };
                    last_err = Some(e);
                    if !transient || attempt == 49 {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            }
        }
        Err(last_err.expect("at least one attempt"))
    }

    /// Read the page's actual URL and refuse it if the guard rejects it. An
    /// unreadable URL fails closed: the session is torn down and the command
    /// errors instead of trusting the requested URL.
    async fn guard_current_url(
        &self,
        page: &Page,
        session: &str,
        argv: &[String],
    ) -> Result<String, BrowserError> {
        let actual: String = match self.read_current_url(page, argv).await {
            Ok(url) => url,
            Err(e) => {
                self.close_blocked_session(page, session).await;
                return Err(BrowserError::BlockedUrl {
                    message: format!("could not verify post-navigation URL: {e}"),
                });
            }
        };
        if let Err(e) = super::tools::guard_navigate_url(&actual) {
            self.close_blocked_session(page, session).await;
            return Err(BrowserError::BlockedUrl {
                message: e.to_string(),
            });
        }
        Ok(actual)
    }

    /// Drop the browser when its connection has gone, so the next command
    /// launches a fresh one. The handler future ends when Chrome's end of the
    /// pipe closes, which is the one signal that cannot be confused with a
    /// command that merely failed.
    fn replace_dead_browser(&self) -> bool {
        shared_runtime().block_on(async {
            let mut inner = self.inner.lock().await;
            let dead = inner
                ._handler_task
                .as_ref()
                .is_some_and(|task| task.is_finished());
            if dead {
                inner.browser = None;
                inner.sessions.clear();
                inner._handler_task = None;
            }
            dead
        })
    }

    fn unsupported(&self, command: &str) -> BrowserError {
        BrowserError::UnsupportedCommand {
            command: command.to_string(),
            backend: self.backend_name.clone(),
        }
    }

    async fn dispatch(
        &self,
        page: &Page,
        session: &str,
        argv: &[String],
    ) -> Result<serde_json::Value, BrowserError> {
        let err = |e: chromiumoxide::error::CdpError| self.cdp_err(argv, e);
        match argv[0].as_str() {
            "navigate" => {
                let url = argv
                    .get(1)
                    .ok_or_else(|| self.unsupported("navigate (missing url)"))?;
                let params = cdp_page::NavigateParams::builder()
                    .url(url.clone())
                    .build()
                    .map_err(|e| self.cdp_err(argv, e))?;
                page.goto(params).await.map_err(err)?;
                // Report the actual post-redirect URL, never the requested
                // one: credential fill verifies against it. A redirect can
                // land on a link-local/metadata host or a non-http(s) scheme
                // even when the requested URL passed the guard; an unreadable
                // URL also fails closed and drops the session.
                let actual = self.guard_current_url(page, session, argv).await?;
                Ok(serde_json::json!({"ok": true, "url": actual}))
            }
            "back" => {
                self.history_step(page, argv, -1).await?;
                Ok(serde_json::json!({"ok": true}))
            }
            "forward" => {
                self.history_step(page, argv, 1).await?;
                Ok(serde_json::json!({"ok": true}))
            }
            "reload" => {
                page.reload().await.map_err(err)?;
                Ok(serde_json::json!({"ok": true}))
            }
            "snapshot" => self.snapshot(page, session, argv).await,
            "click-ref" => {
                let r = ref_arg(argv)?;
                let oid = self.resolve_ref_object_id(page, session, argv, r).await?;
                self.call_fn_on(page, argv, &oid, "(el) => el.click()", None)
                    .await?;
                Ok(serde_json::json!({"ok": true}))
            }
            "hover-ref" => {
                let r = ref_arg(argv)?;
                let oid = self.resolve_ref_object_id(page, session, argv, r).await?;
                self.call_fn_on(
                    page,
                    argv,
                    &oid,
                    "(el) => { el.scrollIntoView({block:'nearest'}); el.dispatchEvent(new MouseEvent('mouseover',{bubbles:true})); }",
                    None,
                )
                .await?;
                Ok(serde_json::json!({"ok": true}))
            }
            "fill-ref" => {
                let r = ref_arg(argv)?;
                let oid = self.resolve_ref_object_id(page, session, argv, r).await?;
                let text = argv.get(2).cloned().unwrap_or_default();
                self.call_fn_on(
                    page,
                    argv,
                    &oid,
                    "(el, text) => { el.focus(); el.value = text; el.dispatchEvent(new Event('input',{bubbles:true})); el.dispatchEvent(new Event('change',{bubbles:true})); }",
                    Some(text),
                )
                .await?;
                Ok(serde_json::json!({"ok": true}))
            }
            "click" => {
                let sel = argv
                    .get(1)
                    .ok_or_else(|| self.unsupported("click (missing selector)"))?;
                page.find_element(sel.clone())
                    .await
                    .map_err(err)?
                    .click()
                    .await
                    .map_err(err)?;
                Ok(serde_json::json!({"ok": true}))
            }
            "type" => {
                let sel = argv
                    .get(1)
                    .ok_or_else(|| self.unsupported("type (missing selector)"))?;
                let text = argv.get(2).cloned().unwrap_or_default();
                page.find_element(sel.clone())
                    .await
                    .map_err(err)?
                    .type_str(&text)
                    .await
                    .map_err(err)?;
                Ok(serde_json::json!({"ok": true}))
            }
            "press" => {
                let key = argv
                    .get(1)
                    .ok_or_else(|| self.unsupported("press (missing key)"))?;
                page.find_element("body".to_string())
                    .await
                    .map_err(err)?
                    .press_key(key)
                    .await
                    .map_err(err)?;
                Ok(serde_json::json!({"ok": true}))
            }
            // Canonical eval: JS expression, by-value JSON result.
            "eval" => {
                let js = argv
                    .get(1)
                    .ok_or_else(|| self.unsupported("eval (missing js)"))?;
                let value: serde_json::Value = self.eval_js(page, argv, js).await?;
                Ok(serde_json::json!({"ok": true, "result": value}))
            }
            "viewport" => {
                let width = self.pixel_flag(argv, "viewport", "--width")?;
                let height = self.pixel_flag(argv, "viewport", "--height")?;
                let scale = flag_value(argv, "--device-scale-factor")
                    .and_then(|v| v.trim().parse::<f64>().ok())
                    .filter(|s| *s > 0.0 && *s <= 4.0)
                    .unwrap_or(1.0);
                let mobile = argv.iter().any(|a| a == "--mobile");
                let params = emulation::SetDeviceMetricsOverrideParams::new(
                    width as i64,
                    height as i64,
                    scale,
                    mobile,
                );
                page.execute(params).await.map_err(err)?;
                Ok(serde_json::json!({"ok": true, "width": width, "height": height}))
            }
            "emulate" => self.emulate(page, argv).await,
            "wait-for" => self.wait_for(page, argv).await,
            "extract" => self.extract(page, argv).await,
            "screenshot" => self.screenshot(page, argv).await,
            "page-source" => {
                let html = page.content().await.map_err(err)?;
                Ok(serde_json::json!({"html": html}))
            }
            // Design rendering: the two commands the design subsystem needs
            // a real browser for. See `crate::render`.
            "render" => self.render(page, argv).await,
            "capture" => self.capture(page, argv).await,
            other => Err(self.unsupported(other)),
        }
    }

    /// history navigation via getNavigationHistory + navigateToHistoryEntry
    async fn history_step(
        &self,
        page: &Page,
        argv: &[String],
        delta: i64,
    ) -> Result<(), BrowserError> {
        let err = |e: chromiumoxide::error::CdpError| self.cdp_err(argv, e);
        let hist = page
            .execute(cdp_page::GetNavigationHistoryParams::default())
            .await
            .map_err(err)?;
        let idx = hist.current_index + delta;
        let entry = hist
            .entries
            .get(idx as usize)
            .ok_or_else(|| BrowserError::Failed {
                argv: argv.to_vec(),
                exit: None,
                stderr: "no further history in that direction".into(),
            })?;
        let params = cdp_page::NavigateToHistoryEntryParams::builder()
            .entry_id(entry.id)
            .build()
            .map_err(|e| self.cdp_err(argv, e))?;
        page.execute(params).await.map_err(err)?;
        Ok(())
    }

    /// `snapshot`: AX tree -> versioned refs
    async fn snapshot(
        &self,
        page: &Page,
        session: &str,
        argv: &[String],
    ) -> Result<serde_json::Value, BrowserError> {
        let err = |e: chromiumoxide::error::CdpError| self.cdp_err(argv, e);
        let params = accessibility::GetFullAxTreeParams::builder().build();
        let tree = page.execute(params).await.map_err(err)?;
        // keep interactive roles; skip ignored / subtree-hidden nodes
        let mut nodes: Vec<(i64, String, String)> = Vec::new();
        for n in &tree.nodes {
            if n.ignored {
                continue;
            }
            let role = n
                .role
                .as_ref()
                .and_then(|r| r.value.as_ref())
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            if !is_interactive_role(&role) {
                continue;
            }
            let backend_id = match n.backend_dom_node_id {
                Some(id) => *id.inner(),
                None => continue,
            };
            let name = n
                .name
                .as_ref()
                .and_then(|r| r.value.as_ref())
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            nodes.push((backend_id, role, name));
        }
        let (version, elements) = self
            .inner
            .lock()
            .await
            .sessions
            .get_mut(session)
            .map(|s| s.refs.rebuild(&nodes))
            .unwrap_or((0, vec![]));
        let url: String = self
            .eval_js(page, argv, "location.href")
            .await
            .unwrap_or_default();
        Ok(serde_json::json!({"version": version, "elements": elements, "url": url}))
    }

    /// resolve `argv[1]` to the live remote object id of the ref's node
    async fn resolve_ref_object_id(
        &self,
        page: &Page,
        session: &str,
        argv: &[String],
        r: &str,
    ) -> Result<runtime::RemoteObjectId, BrowserError> {
        let err = |e: chromiumoxide::error::CdpError| self.cdp_err(argv, e);
        let target = {
            let inner = self.inner.lock().await;
            let s = inner
                .sessions
                .get(session)
                .ok_or_else(|| BrowserError::StaleRef {
                    message: "no snapshot taken yet in this session".into(),
                })?;
            s.refs.resolve(r)?.clone()
        };
        let params = dom::ResolveNodeParams::builder()
            .backend_node_id(dom::BackendNodeId::new(target.backend_node_id))
            .build();
        let resolved = page.execute(params).await.map_err(err)?;
        resolved
            .object
            .object_id
            .clone()
            .ok_or_else(|| BrowserError::Failed {
                argv: argv.to_vec(),
                exit: None,
                stderr: format!("ref {r} no longer resolves to a live node"),
            })
    }

    /// `Runtime.callFunctionOn` against a remote object id, with an
    /// optional single string arg
    async fn call_fn_on(
        &self,
        page: &Page,
        argv: &[String],
        object_id: &runtime::RemoteObjectId,
        function: &str,
        arg: Option<String>,
    ) -> Result<(), BrowserError> {
        let err = |e: chromiumoxide::error::CdpError| self.cdp_err(argv, e);
        let mut builder = runtime::CallFunctionOnParams::builder()
            .function_declaration(function.to_string())
            .object_id(object_id.clone());
        if let Some(a) = arg {
            builder = builder.argument(
                runtime::CallArgument::builder()
                    .value(serde_json::Value::String(a))
                    .build(),
            );
        }
        let params = builder.build().map_err(|e| self.cdp_err(argv, e))?;
        page.execute(params).await.map_err(err)?;
        Ok(())
    }

    /// `wait-for --condition <enum> [--value <v>]`: canonical gsd-browser
    /// conditions (see [`super::backend`]); ones the raw-CDP path can't do
    /// honestly become `UnsupportedCommand` via [`wait_plan`].
    async fn wait_for(
        &self,
        page: &Page,
        argv: &[String],
    ) -> Result<serde_json::Value, BrowserError> {
        match wait_plan(argv, &self.backend_name)? {
            WaitPlan::Delay(ms) => {
                let capped = ms.min(WAIT_CAP.as_millis() as u64);
                tokio::time::sleep(Duration::from_millis(capped)).await;
                Ok(serde_json::json!({"ok": true, "slept_ms": capped}))
            }
            WaitPlan::Probe(probe) => {
                let js = format!("(()=>{{ return {}; }})()", probe);
                let deadline = tokio::time::Instant::now() + WAIT_CAP;
                loop {
                    let hit: bool = self.eval_js(page, argv, &js).await?;
                    if hit {
                        // gsd-browser's verified shape carries "met"; keep
                        // "ok" for the existing unit expectations
                        return Ok(serde_json::json!({"ok": true, "met": true}));
                    }
                    if tokio::time::Instant::now() >= deadline {
                        return Err(BrowserError::Failed {
                            argv: argv.to_vec(),
                            exit: None,
                            stderr: format!(
                                "wait-for condition not met within {}s",
                                WAIT_CAP.as_secs()
                            ),
                        });
                    }
                    tokio::time::sleep(WAIT_POLL).await;
                }
            }
        }
    }

    /// `extract [--schema <json>] [--selector <sel>]`: structured
    /// extraction driven by `_selector`/`_attribute` hints per property, or
    /// readable text when no schema is given
    async fn extract(
        &self,
        page: &Page,
        argv: &[String],
    ) -> Result<serde_json::Value, BrowserError> {
        let schema = flag_value(argv, "--schema");
        let selector = flag_value(argv, "--selector");
        let js = build_extract_js(schema.as_deref(), selector.as_deref());
        let v: serde_json::Value = self.eval_js(page, argv, &js).await?;
        Ok(v)
    }

    /// `screenshot --output <path> --format <png|jpeg>`
    async fn screenshot(
        &self,
        page: &Page,
        argv: &[String],
    ) -> Result<serde_json::Value, BrowserError> {
        let err = |e: chromiumoxide::error::CdpError| self.cdp_err(argv, e);
        let path = flag_value(argv, "--output")
            .ok_or_else(|| self.unsupported("screenshot (missing --output)"))?;
        let format = match flag_value(argv, "--format").as_deref() {
            Some("jpeg") | Some("jpg") => cdp_page::CaptureScreenshotFormat::Jpeg,
            _ => cdp_page::CaptureScreenshotFormat::Png,
        };
        let mut builder = cdp_page::CaptureScreenshotParams::builder().format(format);
        if argv.iter().any(|a| a == "--full-page") {
            builder = builder.capture_beyond_viewport(true);
        }
        if let Some(quality) = flag_value(argv, "--quality")
            .and_then(|v| v.trim().parse::<i64>().ok())
            .filter(|q| (0..=100).contains(q))
        {
            builder = builder.quality(quality);
        }
        let bytes = page.screenshot(builder.build()).await.map_err(err)?;
        write_output_atomic(&path, &bytes).map_err(|e| BrowserError::Failed {
            argv: argv.to_vec(),
            exit: None,
            stderr: format!("failed writing screenshot to {path}: {e}"),
        })?;
        Ok(serde_json::json!({"ok": true, "path": path, "bytes": bytes.len()}))
    }

    /// `emulate [--color-scheme dark|light|no-preference]
    /// [--reduced-motion reduce|no-preference] [--user-agent UA]
    /// [--locale L] [--timezone TZ]`: media features plus the CDP
    /// user-agent/locale/timezone overrides. At least one option.
    async fn emulate(
        &self,
        page: &Page,
        argv: &[String],
    ) -> Result<serde_json::Value, BrowserError> {
        let err = |e: chromiumoxide::error::CdpError| self.cdp_err(argv, e);
        let mut applied: Vec<&str> = Vec::new();
        let mut features: Vec<emulation::MediaFeature> = Vec::new();
        if let Some(scheme) = flag_value(argv, "--color-scheme") {
            features.push(emulation::MediaFeature::new("prefers-color-scheme", scheme));
            applied.push("color-scheme");
        }
        if let Some(motion) = flag_value(argv, "--reduced-motion") {
            features.push(emulation::MediaFeature::new(
                "prefers-reduced-motion",
                motion,
            ));
            applied.push("reduced-motion");
        }
        if !features.is_empty() {
            let params = emulation::SetEmulatedMediaParams::builder()
                .features(features)
                .build();
            page.execute(params).await.map_err(err)?;
        }
        if let Some(ua) = flag_value(argv, "--user-agent") {
            let params = emulation::SetUserAgentOverrideParams::builder()
                .user_agent(ua)
                .build()
                .map_err(|e| self.cdp_err(argv, e))?;
            page.execute(params).await.map_err(err)?;
            applied.push("user-agent");
        }
        if let Some(locale) = flag_value(argv, "--locale") {
            let params = emulation::SetLocaleOverrideParams::builder()
                .locale(locale)
                .build();
            page.execute(params).await.map_err(err)?;
            applied.push("locale");
        }
        if let Some(tz) = flag_value(argv, "--timezone") {
            let params = emulation::SetTimezoneOverrideParams::builder()
                .timezone_id(tz)
                .build()
                .map_err(|e| self.cdp_err(argv, e))?;
            page.execute(params).await.map_err(err)?;
            applied.push("timezone");
        }
        if applied.is_empty() {
            return Err(self.unsupported(
                "emulate (needs --color-scheme/--reduced-motion/--user-agent/--locale/--timezone)",
            ));
        }
        Ok(serde_json::json!({"ok": true, "applied": applied}))
    }

    /// evaluate JS and deserialize the by-value result
    async fn eval_js<T: serde::de::DeserializeOwned>(
        &self,
        page: &Page,
        argv: &[String],
        js: &str,
    ) -> Result<T, BrowserError> {
        let err = |e: chromiumoxide::error::CdpError| self.cdp_err(argv, e);
        let params = runtime::EvaluateParams::builder()
            .expression(js.to_string())
            .return_by_value(true)
            .build()
            .map_err(|e| self.cdp_err(argv, e))?;
        let res = page.execute(params).await.map_err(err)?;
        let value = res
            .result
            .result
            .value
            .clone()
            .ok_or_else(|| BrowserError::Failed {
                argv: argv.to_vec(),
                exit: None,
                stderr: "JS evaluation returned no value".into(),
            })?;
        serde_json::from_value(value).map_err(|e| BrowserError::BadOutput {
            argv: argv.to_vec(),
            detail: format!("JS result was not the expected shape: {e}"),
        })
    }

    /// `render --file <path> --width <w>`: pin the layout viewport to `w`,
    /// load the document, and answer with what the browser laid out. This is
    /// the design gate's only source of measured truth.
    async fn render(
        &self,
        page: &Page,
        argv: &[String],
    ) -> Result<serde_json::Value, BrowserError> {
        let file = flag_value(argv, "--file")
            .ok_or_else(|| self.unsupported("render (missing --file)"))?;
        let width = self.pixel_flag(argv, "render", "--width")?;
        self.viewport(page, argv, width, 900).await?;
        self.load_file(page, argv, &file).await?;
        self.eval_js(page, argv, &measure::measure_js(width)).await
    }

    /// `capture --file <path> --width <w> --output <jpg>`: the whole page as
    /// one JPEG at the width asked for, which is the picture a PDF or PPTX
    /// embeds. Measuring first is what makes "whole page" true.
    async fn capture(
        &self,
        page: &Page,
        argv: &[String],
    ) -> Result<serde_json::Value, BrowserError> {
        let file = flag_value(argv, "--file")
            .ok_or_else(|| self.unsupported("capture (missing --file)"))?;
        let output = flag_value(argv, "--output")
            .ok_or_else(|| self.unsupported("capture (missing --output)"))?;
        let width = self.pixel_flag(argv, "capture", "--width")?;
        self.viewport(page, argv, width, 900).await?;
        self.load_file(page, argv, &file).await?;
        let measured: serde_json::Value = self
            .eval_js(page, argv, &measure::measure_js(width))
            .await?;
        let height = flag_value(argv, "--height")
            .and_then(|value| value.trim().parse::<u32>().ok())
            .filter(|height| *height > 0)
            .unwrap_or_else(|| {
                measured
                    .get("height")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(900) as u32
            })
            .clamp(200, 12_000);
        self.viewport(page, argv, width, height).await?;
        let params = cdp_page::CaptureScreenshotParams::builder()
            .format(cdp_page::CaptureScreenshotFormat::Jpeg)
            .quality(82)
            .build();
        let bytes = page
            .screenshot(params)
            .await
            .map_err(|e| self.cdp_err(argv, e))?;
        write_output_atomic(&output, &bytes).map_err(|e| BrowserError::Failed {
            argv: argv.to_vec(),
            exit: None,
            stderr: format!("failed writing the capture to {output}: {e}"),
        })?;
        Ok(serde_json::json!({
            "width": width,
            "height": height,
            "path": output,
            "bytes": bytes.len(),
        }))
    }

    /// A pixel width argument: a whole number, and wide enough to be a page
    /// rather than a thumbnail.
    fn pixel_flag(&self, argv: &[String], command: &str, flag: &str) -> Result<u32, BrowserError> {
        let raw = flag_value(argv, flag)
            .ok_or_else(|| self.unsupported(&format!("{command} (missing {flag})")))?;
        raw.trim()
            .parse::<u32>()
            .ok()
            .filter(|pixels| *pixels >= 120)
            .ok_or_else(|| BrowserError::Failed {
                argv: argv.to_vec(),
                exit: None,
                stderr: format!("{flag} needs a width in pixels, got {raw:?}"),
            })
    }

    /// Pin the layout viewport, so media queries and `100vw` see the width
    /// the gate is judging rather than the browser's default window.
    async fn viewport(
        &self,
        page: &Page,
        argv: &[String],
        width: u32,
        height: u32,
    ) -> Result<(), BrowserError> {
        let params =
            emulation::SetDeviceMetricsOverrideParams::new(width as i64, height as i64, 1.0, false);
        page.execute(params)
            .await
            .map_err(|e| self.cdp_err(argv, e))?;
        Ok(())
    }

    /// Load a local document and wait for it to finish parsing. A page that
    /// never reports complete is measured as it stands: the gate's finding
    /// about a half-built page is more useful than a timeout.
    async fn load_file(
        &self,
        page: &Page,
        argv: &[String],
        file: &str,
    ) -> Result<(), BrowserError> {
        let params = cdp_page::NavigateParams::builder()
            .url(file_url(file))
            .build()
            .map_err(|e| self.cdp_err(argv, e))?;
        page.goto(params).await.map_err(|e| self.cdp_err(argv, e))?;
        let deadline = tokio::time::Instant::now() + WAIT_CAP;
        loop {
            let ready: bool = self
                .eval_js(page, argv, "document.readyState === 'complete'")
                .await?;
            if ready || tokio::time::Instant::now() >= deadline {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

/// Write a screenshot/capture to `path` atomically via a unique sibling temp
/// created with `create_new`, fsynced, then renamed. The rename replaces a
/// symlink at the destination instead of following it, and a crash never
/// leaves a half-written image. Callers still own directory confinement.
fn write_output_atomic(path: &str, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let dest = std::path::Path::new(path);
    let dir = dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(std::path::Path::new("."));
    std::fs::create_dir_all(dir)?;
    let name = dest
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "output".into());
    let tmp = dir.join(format!(
        ".{name}.{}.{}.tmp",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let result = (|| {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, dest)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// A local path as a `file:` URL. Windows paths get the extra slash the URL
/// grammar wants; separators are normalised either way. Reserved characters
/// and non-ASCII bytes are percent-encoded so spaces, `#`, `?`, `%`, and
/// non-ASCII names survive as a single path.
fn file_url(path: &str) -> String {
    let normalised = path.trim().replace('\\', "/");
    let mut encoded = String::with_capacity(normalised.len());
    for b in normalised.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~' | b'/' | b':') {
            encoded.push(b as char);
        } else {
            encoded.push_str(&format!("%{b:02X}"));
        }
    }
    if encoded.starts_with('/') {
        format!("file://{encoded}")
    } else {
        format!("file:///{encoded}")
    }
}

/// roles worth exposing as refs (interactive elements)
fn is_interactive_role(role: &str) -> bool {
    matches!(
        role,
        "button"
            | "link"
            | "textbox"
            | "checkbox"
            | "radio"
            | "combobox"
            | "listbox"
            | "menuitem"
            | "menuitemcheckbox"
            | "menuitemradio"
            | "tab"
            | "switch"
            | "searchbox"
            | "spinbutton"
            | "slider"
    )
}

/// `argv` flag lookup: `["--flag", "value"]`
fn flag_value(argv: &[String], flag: &str) -> Option<String> {
    argv.iter()
        .position(|a| a == flag)
        .and_then(|i| argv.get(i + 1))
        .cloned()
}

/// the ref arg of a `*-ref` command (`argv[1]`)
fn ref_arg(argv: &[String]) -> Result<&str, BrowserError> {
    argv.get(1).map(String::as_str).ok_or(BrowserError::Failed {
        argv: argv.to_vec(),
        exit: None,
        stderr: "ref command missing ref argument".into(),
    })
}

/// render a Rust string as a JS string literal
pub(crate) fn js_str(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".to_string())
}

/// build the extraction JS. with a schema, each property's
/// `_selector`/`_attribute` hints drive per-property scraping (string value
/// = shorthand for `{"_selector": value}`); without one, return the
/// readable text of the scope (or whole page). schema may be gsd's
/// `{"properties": {...}}` envelope or a bare property map; both work.
fn build_extract_js(schema: Option<&str>, selector: Option<&str>) -> String {
    format!("(()=>{{{}}})()", extract_js_body(schema, selector))
}

/// same extraction as an arrow function, for `playwright-cli eval`
pub(crate) fn build_extract_arrow(schema: Option<&str>, selector: Option<&str>) -> String {
    format!("()=>{{{}}}", extract_js_body(schema, selector))
}

fn extract_js_body(schema: Option<&str>, selector: Option<&str>) -> String {
    let scope = match selector {
        Some(sel) => format!("document.querySelector({})", js_str(sel)),
        None => "document.body".to_string(),
    };
    match schema {
        Some(s) => {
            // canonical `--schema` shape is gsd's `{"properties": {...}}`
            // envelope (see `normalize_extract_schema` in [`super::tools`]);
            // unwrap it so the same argv works on every backend. bare map
            // passes through.
            let schema_js = js_str(&unwrap_properties_envelope(s));
            format!(
                r#"
  const schema=JSON.parse({schema_js});
  const scope={scope};
  if(!scope)return{{error:"extraction scope not found"}};
  const out={{}};
  for(const [key,hint] of Object.entries(schema)){{
    const h=(typeof hint==="string")?{{_selector:hint}}:hint;
    const el=h._selector?scope.querySelector(h._selector):scope;
    if(!el){{out[key]=null;continue;}}
    out[key]=h._attribute?el.getAttribute(h._attribute):el.innerText.trim();
  }}
  return out;
"#,
                schema_js = schema_js,
                scope = scope
            )
        }
        None => format!(
            r#"
  const scope={scope};
  if(!scope)return{{error:"extraction scope not found"}};
  return{{text:scope.innerText}};
"#,
            scope = scope
        ),
    }
}

/// unwrap a gsd-style `{"properties": {...}}` envelope so the canonical
/// `--schema` shape works on the raw-CDP backends too
fn unwrap_properties_envelope(schema: &str) -> String {
    match serde_json::from_str::<serde_json::Value>(schema) {
        Ok(serde_json::Value::Object(mut map)) => match map.remove("properties") {
            Some(props) => props.to_string(),
            None => schema.to_string(),
        },
        _ => schema.to_string(),
    }
}

/// parse `wait-for --condition <c> [--value <v>]`, using canonical
/// gsd-browser condition names (see [`super::backend`])
pub(crate) fn parse_wait_args(argv: &[String]) -> Result<(String, String), BrowserError> {
    let condition = flag_value(argv, "--condition").ok_or_else(|| BrowserError::Failed {
        argv: argv.to_vec(),
        exit: None,
        stderr: "wait-for needs --condition <selector_visible|selector_hidden|url_contains|network_idle|delay|text_visible|text_hidden|request_completed|console_message|element_count|region_stable>".into(),
    })?;
    let value = flag_value(argv, "--value").unwrap_or_default();
    Ok((condition, value))
}

/// how a canonical `wait-for` is satisfied on the raw-CDP backends
/// (native, Steel, Browserbase, Playwright)
pub(crate) enum WaitPlan {
    /// poll a JS boolean expression until true
    Probe(String),
    /// sleep once for N ms, then succeed
    Delay(u64),
}

/// Build the [`WaitPlan`] for a canonical `wait-for`.
///
/// Conditions the raw-CDP path can't do honestly — `network_idle` (no
/// request tracker), `request_completed`, `console_message`, `element_count`,
/// `region_stable` — become [`BrowserError::UnsupportedCommand`] naming the
/// backend, never silent approximations. `selector_visible` probes *presence*
/// (a true visibility check needs per-element layout info; the approximation
/// is documented, not hidden).
pub(crate) fn wait_plan(argv: &[String], backend: &str) -> Result<WaitPlan, BrowserError> {
    let (condition, value) = parse_wait_args(argv)?;
    let v = js_str(&value);
    let probe = match condition.as_str() {
        "selector_visible" => format!("!!document.querySelector({v})"),
        "selector_hidden" => format!("!document.querySelector({v})"),
        "url_contains" => format!("location.href.includes({v})"),
        "text_visible" => {
            format!("(document.body?document.body.innerText.includes({v}):false)")
        }
        "text_hidden" => format!("!(document.body&&document.body.innerText.includes({v}))"),
        "delay" => {
            let ms: u64 = value.trim().parse().map_err(|_| BrowserError::Failed {
                argv: argv.to_vec(),
                exit: None,
                stderr: format!("wait-for delay needs --value <milliseconds>, got {value:?}"),
            })?;
            return Ok(WaitPlan::Delay(ms));
        }
        other @ ("network_idle" | "request_completed" | "console_message" | "element_count"
        | "region_stable") => {
            return Err(BrowserError::UnsupportedCommand {
                command: format!("wait-for --condition {other}"),
                backend: backend.to_string(),
            });
        }
        other => {
            return Err(BrowserError::Failed {
                argv: argv.to_vec(),
                exit: None,
                stderr: format!("unknown wait-for condition: {other}"),
            })
        }
    };
    Ok(WaitPlan::Probe(probe))
}
