//! Bot Screen: watch the CUA desktop live, take over when a human needs to.
//!
//! Same take-control shape as `browser.rs`, except the backend is the CUA
//! driver (`cua-driver`, trycua/cua) the agent loop already talks to over MCP.
//! The dashboard gets its own [`McpManager`] w/ just that driver spec - same
//! approval store, same tool projection, same sanctioned path. No ad-hoc
//! second driver invocation.
//!
//! One exception: screenshots call [`McpManager::call_tool`] directly instead
//! of going through the projected registry. `result_text` drops image blocks,
//! and the stream needs the raw bytes.
//!
//! Endpoints, all under `/api/` so dashboard token auth applies:
//!
//! * `GET /api/desktop/status` → never fails, never spawns the driver.
//!   `state` is one of `disabled`, `unavailable`, `not_installed`,
//!   `unapproved`, `approved`, `streaming`, with `detail` / `next_step`
//!   naming the honest next move and `launch` showing exactly what
//!   approval would run. Approval is read through the same hash gate
//!   registration uses (`McpManager::pending_approval`), so a changed
//!   binary reads `unapproved` again, never stale-approved.
//! * `POST /api/desktop/approve` `{confirm: true}` → record consent for
//!   the configured driver only (no client-supplied name or command;
//!   token auth + the confirm gate + the approval card showing `launch`
//!   are the consent surface, mirroring `pantheon mcp approve`). The
//!   handshake spawns the driver once, like the CLI; a failed handshake
//!   records nothing. Already-approved is a no-op 200.
//! * `GET /api/desktop/stream?fps=<1-10>` → WebSocket: one
//!   `{"type":"ready",...}` text frame, then binary PNG/JPEG at that rate
//!   (default 2). Capture failures come as `{"type":"error",...}` and don't
//!   kill the stream. Client messages are ignored; input goes through POST.
//! * `POST /api/desktop/takeover` → `{lease_id, expires_in_ms}`. 409 while a
//!   live lease is held, 503 if computer-use is off.
//! * `POST /api/desktop/heartbeat` `{lease_id}` keeps a lease alive.
//! * `POST /api/desktop/input` `{lease_id, action, ...}` - closed action set:
//!   `click` (x, y), `type` (text), `press` (key), `scroll` (dx, dy, x?, y?),
//!   `drag` (x1, y1, x2, y2). Coordinates clamp to the reported screen.
//! * `POST /api/desktop/release` `{lease_id}` → `{ok, summary}`. The summary
//!   also shows up in the agent's next computer-use tool result (see
//!   `pantheon_runtime::desktop_takeover`).
//!
//! Lease state is `<data_dir>/desktop-takeover.json`, shared w/ the agent loop
//! in case it's a different process. While the lease is live the agent's
//! `PreToolCall` parks computer-use tools w/ "human has control". Frames only
//! go to the human viewer, never into model context.

use crate::{
    bad_json, body_json,
    browser::{ts_rfc3339, ws_text, HeadReplay},
    err_json, json_ok, App,
};
use pantheon_gateway::http::{Request, Response};
use pantheon_runtime::desktop_takeover as takeover;
use std::collections::HashSet;
use std::net::TcpStream;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const DEFAULT_FPS: u32 = 2;
const MAX_FPS: u32 = 10;

/// Raw driver tool names, discovered from the projected registry at startup.
/// `mcp_cua-driver_` is stripped.
#[derive(Debug)]
pub(crate) struct DesktopTools {
    screenshot: String,
    click: Option<String>,
    type_text: Option<String>,
    press: Option<String>,
    scroll: Option<String>,
    drag: Option<String>,
    screen_size: Option<String>,
}

/// One MCP manager (one driver process) per dashboard, shared by every viewer.
pub struct DesktopDriver {
    /// MCP server name from the spec (`cua-driver`, or `tapp` for the
    /// tapp driver) - never assume the cua name, or a configured tapp
    /// driver registers nothing and every call misses its server.
    server: String,
    manager: Arc<pantheon_mcp::manager::McpManager>,
    tools: DesktopTools,
    screen: Mutex<Option<(u32, u32)>>,
    viewers: Mutex<HashSet<String>>,
}

/// What the configured desktop driver is doing right now, resolved
/// without spawning it. `spec` is present only when a driver binary was
/// found; `approved` is the hash-bound consent check, not a name lookup.
struct DriverProbe {
    enabled: bool,
    driver: String,
    server: String,
    state: &'static str,
    installed: bool,
    approved: bool,
    detail: String,
    next_step: String,
    launch: Option<String>,
    spec: Option<pantheon_mcp::manager::McpServerSpec>,
    /// Error code/status for the actions that need a live driver
    /// (stream, takeover, approve) when this probe blocks them.
    block: Option<(u16, &'static str)>,
}

impl DriverProbe {
    fn blocked(
        driver: String,
        state: &'static str,
        detail: String,
        next_step: String,
        block: (u16, &'static str),
    ) -> Self {
        Self {
            enabled: false,
            server: driver.clone(),
            driver,
            state,
            installed: false,
            approved: false,
            detail,
            next_step,
            launch: None,
            spec: None,
            block: Some(block),
        }
    }

    fn block_response(&self) -> Response {
        let (status, code) = self.block.unwrap_or((503, "DESKTOP"));
        err_json(status, code, &format!("{} {}", self.detail, self.next_step))
    }
}

/// Installed + approved + someone watching is `streaming`; the viewer
/// count is the only difference between that and plain `approved`.
fn driver_state(viewers: usize, approved: bool) -> &'static str {
    if viewers > 0 {
        "streaming"
    } else if approved {
        "approved"
    } else {
        "unapproved"
    }
}

fn launch_line(spec: &pantheon_mcp::manager::McpServerSpec) -> String {
    let mut line = spec.command.clone().unwrap_or_default();
    for arg in &spec.args {
        line.push(' ');
        line.push_str(arg);
    }
    line
}

/// Resolve config -> spec -> approval, in that order, spawning nothing.
/// Hashing the installed binary is the price of an honest `approved`:
/// the same fingerprint the registration gate checks, so consent for
/// different bytes never reads as consent for these.
fn probe_driver(app: &App, viewers: usize) -> DriverProbe {
    let cfg = match crate::session_factory::load_config(&app.data_dir) {
        Ok(cfg) => cfg,
        Err(e) => {
            return DriverProbe::blocked(
                "cua-driver".to_string(),
                "unavailable",
                format!("could not load config: {e}."),
                "Fix config.toml on the host, then refresh.".to_string(),
                (500, "DESKTOP"),
            )
        }
    };
    let section = cfg
        .as_ref()
        .and_then(|c| c.computer_use.clone())
        .unwrap_or_default();
    let driver = section
        .driver
        .clone()
        .unwrap_or_else(|| "cua-driver".to_string());
    let enablement = cfg
        .as_ref()
        .and_then(|c| c.tools.as_ref())
        .map(pantheon_runtime::tool_config::ToolEnablement::from_section)
        .unwrap_or_default();
    if !enablement.is_enabled(pantheon_api::config::ToolGroup::ComputerUse) {
        return DriverProbe::blocked(
            driver,
            "disabled",
            "Desktop control is disabled ([tools] computer_use = false).".to_string(),
            "Enable computer use on the host to use Bot Screen.".to_string(),
            (503, "COMPUTER_USE_DISABLED"),
        );
    }
    // The driver is an MCP server, so [mcp] off means no launching it
    // behind the session's back.
    let mcp_off = std::env::var("PANTHEON_MCP_ENABLED")
        .map(|v| v == "0")
        .unwrap_or(false)
        || cfg
            .as_ref()
            .and_then(|c| c.mcp.as_ref())
            .and_then(|m| m.enabled)
            == Some(false);
    if mcp_off {
        return DriverProbe::blocked(
            driver,
            "disabled",
            "Desktop control is disabled ([mcp] master switch off).".to_string(),
            "Enable MCP on the host to use Bot Screen.".to_string(),
            (503, "MCP_DISABLED"),
        );
    }
    let spec = pantheon_runtime::computer::cua_driver_spec(
        section.driver.as_deref(),
        section.binary.as_deref(),
    );
    let Some(spec) = spec else {
        let known = driver.eq_ignore_ascii_case(pantheon_runtime::computer::CUA_DRIVER_ID)
            || driver.eq_ignore_ascii_case(pantheon_runtime::computer::TAPP_DRIVER_ID);
        let (detail, next_step) = if !known {
            (
                format!("Unknown desktop driver '{driver}' in [computer_use]."),
                "Set [computer_use] driver to 'cua-driver' or 'tapp' on the host.".to_string(),
            )
        } else if section.binary.is_some() {
            (
                format!("The configured [computer_use] binary for '{driver}' was not found."),
                "Fix [computer_use] binary on the host, or remove it to resolve from PATH."
                    .to_string(),
            )
        } else if driver.eq_ignore_ascii_case(pantheon_runtime::computer::TAPP_DRIVER_ID) {
            (
                "The tapp driver (tapp-mcp) is not installed on the host.".to_string(),
                "Install tapp-mcp on the host and put it on PATH, or set [computer_use] binary to its path.".to_string(),
            )
        } else {
            (
                "cua-driver is not installed on the host.".to_string(),
                "Install it on the host: /bin/bash -c \"$(curl -fsSL https://cua.ai/driver/install.sh)\" then refresh. On Linux it also needs X11/XWayland and a running `cua-driver serve` daemon in the graphical session.".to_string(),
            )
        };
        let mut probe = DriverProbe::blocked(
            driver,
            "not_installed",
            detail,
            next_step,
            (503, "DRIVER_NOT_FOUND"),
        );
        probe.enabled = true;
        return probe;
    };
    let server = spec.name.clone();
    let launch = launch_line(&spec);
    let manager = pantheon_mcp::manager::McpManager::new(app.data_dir.clone());
    manager.configure(vec![spec.clone()]);
    let pending = manager
        .pending_approval()
        .into_iter()
        .find(|p| p.name == server);
    let approved = pending.is_none();
    let state = driver_state(viewers, approved);
    let (detail, next_step, block) = match state {
        "streaming" => (
            format!("{driver} is approved and streaming to {viewers} viewer(s)."),
            "Watch live, or take over when you need control.".to_string(),
            None,
        ),
        "approved" => (
            format!("{driver} is installed and approved."),
            "Watch live to start the stream.".to_string(),
            None,
        ),
        _ => {
            let hash_note = pending
                .as_ref()
                .and_then(|p| p.hash_error.as_ref())
                .map(|e| format!(" Its binary could not be fingerprinted: {e}."))
                .unwrap_or_default();
            (
                format!(
                    "{driver} is installed but not approved, so Pantheon will not launch it.{hash_note}"
                ),
                format!("Approve it here, or run `pantheon mcp approve {server}` on the host."),
                Some((503, "DRIVER_UNAPPROVED")),
            )
        }
    };
    DriverProbe {
        enabled: true,
        driver,
        server,
        state,
        installed: true,
        approved,
        detail,
        next_step,
        launch: Some(launch),
        spec: Some(spec),
        block,
    }
}

/// Lazy shared driver handle. The slow path (spawn + MCP handshake) can run
/// twice concurrently; whoever loses gets dropped.
fn driver_for(app: &App) -> Result<Arc<DesktopDriver>, Response> {
    {
        let guard = app.desktop.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(d) = guard.as_ref() {
            return Ok(Arc::clone(d));
        }
    }
    let driver = Arc::new(init_driver(app)?);
    let mut guard = app.desktop.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(d) = guard.as_ref() {
        return Ok(Arc::clone(d));
    }
    *guard = Some(Arc::clone(&driver));
    Ok(driver)
}

fn init_driver(app: &App) -> Result<DesktopDriver, Response> {
    // Like the CLI manager, this one installs no capability policy or
    // secrets/env resolver beyond the default process env. The dashboard
    // operator consents, the driver is a first-party bundled recipe, and
    // approval still gates the connect. Session policy means nothing here.
    let probe = probe_driver(app, 0);
    if !probe.approved {
        return Err(probe.block_response());
    }
    let spec = probe.spec.expect("approved probe carries a spec");
    let server = spec.name.clone();
    let manager = Arc::new(pantheon_mcp::manager::McpManager::new(app.data_dir.clone()));
    manager.configure(vec![spec]);
    let mut reg = pantheon_tools::tools::ToolRegistry::new();
    let report = manager.register_server_tools(
        &mut reg,
        &server,
        Some(pantheon_api::capability::Capability::ComputerUse),
    );
    if report.pending_approval.iter().any(|n| n == &server) {
        // Consent lapsed between the probe and registration (the binary
        // changed under us): same answer as a plain unapproved probe.
        return Err(err_json(
            503,
            "DRIVER_UNAPPROVED",
            &format!(
                "{} needs approval: approve it from Bot Screen or run pantheon mcp approve {server}",
                probe.driver
            ),
        ));
    }
    if let Some((_, reason)) = report.skipped.first() {
        return Err(err_json(
            502,
            "DRIVER_FAILED",
            &format!("{} unavailable: {reason}", probe.driver),
        ));
    }
    let tools =
        resolve_tools(&reg.names(), &server).map_err(|e| err_json(502, "DRIVER_TOOLS", &e))?;
    let driver = DesktopDriver {
        server,
        manager,
        tools,
        screen: Mutex::new(None),
        viewers: Mutex::new(HashSet::new()),
    };
    seed_screen_size(&driver);
    Ok(driver)
}

/// `POST /api/desktop/approve` `{confirm: true}`. Consent for the
/// configured driver and nothing else: the client names no server and
/// no command, it only confirms what `status` already showed in
/// `launch`. The handshake is the CLI's (`approve_server`): connect
/// once, bind name + version + content hash. A driver that cannot
/// start here (no display, no daemon, a sandbox that cannot mount
/// /proc) fails the handshake and records nothing - that failure is
/// reported as-is, never papered over as approved.
pub fn approve(app: &App, req: &Request) -> Response {
    let body = match body_json(req) {
        Ok(v) => v,
        Err(r) => return r,
    };
    if !body
        .get("confirm")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
    {
        return bad_json("approve requires confirm: true");
    }
    let probe = probe_driver(app, 0);
    if probe.approved {
        return json_ok(serde_json::json!({
            "ok": true,
            "approved": true,
            "already_approved": true,
            "driver": probe.driver,
            "server": probe.server,
            "state": probe.state,
        }));
    }
    let Some(spec) = probe.spec.clone() else {
        return probe.block_response();
    };
    let manager = pantheon_mcp::manager::McpManager::new(app.data_dir.clone());
    manager.configure(vec![spec]);
    let rec = match manager.approve_server(&probe.server) {
        Ok(rec) => rec,
        Err(e) => {
            manager.shutdown();
            return err_json(
                502,
                "DRIVER_APPROVE_FAILED",
                &format!(
                    "approval handshake failed, nothing was approved: {e}. Check the driver runs on the host (graphical session, daemon up), then try again."
                ),
            );
        }
    };
    manager.shutdown();
    json_ok(serde_json::json!({
        "ok": true,
        "approved": true,
        "already_approved": false,
        "driver": probe.driver,
        "server": probe.server,
        "state": "approved",
        "version": rec.version,
    }))
}

/// Strip `mcp_<server>_*` back to raw tool names. Screenshot is mandatory;
/// the rest are optional and checked per action.
fn resolve_tools(names: &[String], server: &str) -> Result<DesktopTools, String> {
    // Projection sanitizes the server segment (cua-driver projects as
    // mcp_cua_driver_*), so match that spelling, not the raw name.
    let san_server: String = server
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect();
    let prefix = format!("mcp_{san_server}_");
    let bare: Vec<&str> = names
        .iter()
        .filter_map(|n| n.strip_prefix(&prefix))
        .collect();
    let pick = |cands: &[&str]| -> Option<String> {
        cands
            .iter()
            .find_map(|c| bare.iter().find(|b| *b == c))
            .map(|s| s.to_string())
    };
    let screenshot = pick(&[
        "screenshot",
        "computer_screenshot",
        "take_screenshot",
        "capture_screenshot",
    ])
    .ok_or_else(|| {
        format!(
            "driver exposes no screenshot tool (projected tools: {})",
            bare.join(", ")
        )
    })?;
    Ok(DesktopTools {
        screenshot,
        click: pick(&["click", "computer_click"]),
        type_text: pick(&["type_text", "type", "computer_type"]),
        press: pick(&["press_key", "press", "computer_press_key"]),
        scroll: pick(&["scroll", "computer_scroll"]),
        drag: pick(&["drag", "computer_drag"]),
        screen_size: pick(&["get_screen_size", "computer_get_screen_size"]),
    })
}

/// best-effort screen size from the driver's own tool. Frames update the
/// cache on every capture anyway.
fn seed_screen_size(driver: &DesktopDriver) {
    let Some(tool) = driver.tools.screen_size.as_deref() else {
        return;
    };
    let Ok(value) = driver
        .manager
        .call_tool(&driver.server, tool, &serde_json::json!({}))
    else {
        return;
    };
    let size = value
        .get("width")
        .and_then(|v| v.as_u64())
        .zip(value.get("height").and_then(|v| v.as_u64()))
        .map(|(w, h)| (w as u32, h as u32))
        .or_else(|| {
            // fallback: grab the first two plausible numbers out of the text
            let text = value.to_string();
            let mut nums = text
                .split(|c: char| !c.is_ascii_digit())
                .filter_map(|s| s.parse::<u32>().ok())
                .filter(|&n| n >= 100);
            nums.next().zip(nums.next())
        });
    if let Some((w, h)) = size.filter(|&(w, h)| w > 0 && h > 0) {
        *driver.screen.lock().unwrap_or_else(|e| e.into_inner()) = Some((w, h));
    }
}

/// standard base64, not url-safe. hand-rolled: no base64 crate in the
/// workspace and this is the only place that needs one.
fn base64_decode(s: &str) -> Result<Vec<u8>, String> {
    fn val(c: char) -> Result<u8, String> {
        match c {
            'A'..='Z' => Ok(c as u8 - b'A'),
            'a'..='z' => Ok(c as u8 - b'a' + 26),
            '0'..='9' => Ok(c as u8 - b'0' + 52),
            '+' => Ok(62),
            '/' => Ok(63),
            _ => Err(format!("invalid base64 character {c:?}")),
        }
    }
    let mut out = Vec::new();
    let mut quad = [0u8; 4];
    let mut qlen = 0usize;
    let mut pad = 0u32;
    for c in s.chars() {
        if c == '=' {
            pad += 1;
            if pad > 2 {
                return Err("too much base64 padding".to_string());
            }
            quad[qlen] = 0;
            qlen += 1;
        } else {
            if pad > 0 {
                return Err("base64 data after padding".to_string());
            }
            quad[qlen] = val(c)?;
            qlen += 1;
        }
        if qlen == 4 {
            let n = ((quad[0] as u32) << 18)
                | ((quad[1] as u32) << 12)
                | ((quad[2] as u32) << 6)
                | quad[3] as u32;
            out.push((n >> 16) as u8);
            if pad < 2 {
                out.push((n >> 8) as u8);
            }
            if pad < 1 {
                out.push(n as u8);
            }
            qlen = 0;
            pad = 0;
        }
    }
    if qlen != 0 {
        return Err("truncated base64 input".to_string());
    }
    Ok(out)
}

/// (width, height) from PNG IHDR or JPEG SOF, None if unrecognized. Every
/// read is bounds-checked - a bad image gives None, never a panic.
fn image_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    let be_u32 = |i: usize| -> Option<u32> {
        Some(u32::from_be_bytes([
            *bytes.get(i)?,
            *bytes.get(i + 1)?,
            *bytes.get(i + 2)?,
            *bytes.get(i + 3)?,
        ]))
    };
    // PNG: signature, then length + "IHDR" + w + h. 24 bytes is enough;
    // the CRC and rest of the file don't matter for dimensions.
    if bytes.len() >= 24
        && bytes.get(..8) == Some(&b"\x89PNG\r\n\x1a\n"[..])
        && bytes.get(12..16) == Some(&b"IHDR"[..])
    {
        let (w, h) = (be_u32(16)?, be_u32(20)?);
        return (w > 0 && h > 0).then_some((w, h));
    }
    // JPEG: SOI, then segments; SOF0-SOF3 carry dimensions.
    if bytes.len() > 4 && bytes[0] == 0xFF && bytes[1] == 0xD8 {
        let mut i = 2usize;
        while i + 9 < bytes.len() {
            if bytes[i] != 0xFF {
                break;
            }
            let marker = bytes[i + 1];
            if (0xC0..=0xC3).contains(&marker) {
                let h = u16::from_be_bytes([*bytes.get(i + 5)?, *bytes.get(i + 6)?]) as u32;
                let w = u16::from_be_bytes([*bytes.get(i + 7)?, *bytes.get(i + 8)?]) as u32;
                return (w > 0 && h > 0).then_some((w, h));
            }
            if marker == 0xD8 || marker == 0xD9 || (0xD0..=0xD7).contains(&marker) {
                i += 2;
                continue;
            }
            let len = u16::from_be_bytes([*bytes.get(i + 2)?, *bytes.get(i + 3)?]) as usize;
            if len < 2 {
                break;
            }
            i += 2 + len;
        }
    }
    None
}

/// Get image bytes out of an MCP image block. `result_text` drops images,
/// hence the direct `call_tool` for screenshots.
fn extract_image_bytes(value: &serde_json::Value) -> Result<Vec<u8>, String> {
    let blocks = value
        .get("content")
        .and_then(|c| c.as_array())
        .ok_or("screenshot result has no content blocks")?;
    for b in blocks {
        if b.get("type").and_then(|t| t.as_str()) != Some("image") {
            continue;
        }
        let data = b
            .get("data")
            .and_then(|d| d.as_str())
            .ok_or("image block has no data")?;
        let b64 = data
            .strip_prefix("data:")
            .and_then(|r| r.split_once(";base64,"))
            .map(|(_, d)| d)
            .unwrap_or(data);
        let bytes =
            base64_decode(b64).map_err(|e| format!("image data is not valid base64: {e}"))?;
        if image_dimensions(&bytes).is_none() {
            return Err("screenshot is not a PNG or JPEG image".to_string());
        }
        return Ok(bytes);
    }
    Err("screenshot result contained no image block".to_string())
}

/// one screenshot -> validated bytes, and refresh the cached screen size.
fn capture_png(driver: &DesktopDriver) -> Result<Vec<u8>, String> {
    let value = driver
        .manager
        .call_tool(
            &driver.server,
            &driver.tools.screenshot,
            &serde_json::json!({}),
        )
        .map_err(|e| format!("screenshot tool failed: {e}"))?;
    let bytes = extract_image_bytes(&value)?;
    if let Some((w, h)) = image_dimensions(&bytes) {
        *driver.screen.lock().unwrap_or_else(|e| e.into_inner()) = Some((w, h));
    }
    Ok(bytes)
}

/// clamp to the reported screen; unknown size passes through and the driver
/// validates. This is a client-bug backstop, not the security boundary -
/// token auth and the closed action set are.
fn clamp_xy(x: f64, y: f64, screen: Option<(u32, u32)>) -> (i64, i64) {
    match screen {
        Some((w, h)) => (
            (x.round() as i64).clamp(0, w as i64),
            (y.round() as i64).clamp(0, h as i64),
        ),
        None => (x.round() as i64, y.round() as i64),
    }
}

/// action -> (raw driver tool, args, audit detail). Pure and unit-tested.
/// `detail` is display-safe: typed text never goes in it, since it could be
/// a credential. Same rule as `browser.rs`'s `takeover_activity`.
pub(crate) fn input_plan(
    action: &str,
    body: &serde_json::Value,
    screen: Option<(u32, u32)>,
    tools: &DesktopTools,
) -> Result<(String, serde_json::Value, String), String> {
    let num = |key: &str| -> Result<f64, String> {
        body.get(key)
            .and_then(|v| v.as_f64())
            .filter(|f| f.is_finite())
            .ok_or_else(|| format!("'{key}' must be a finite number"))
    };
    let str_field = |key: &str| -> Result<String, String> {
        body.get(key)
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .ok_or_else(|| format!("'{key}' must be a non-empty string"))
    };
    let need = |tool: Option<&String>, what: &str| -> Result<String, String> {
        tool.cloned()
            .ok_or_else(|| format!("driver exposes no {what} tool"))
    };
    match action {
        "click" => {
            let (x, y) = clamp_xy(num("x")?, num("y")?, screen);
            Ok((
                need(tools.click.as_ref(), "click")?,
                serde_json::json!({"x": x, "y": y}),
                format!("click at ({x}, {y})"),
            ))
        }
        "type" => {
            let text = str_field("text")?;
            Ok((
                need(tools.type_text.as_ref(), "type")?,
                serde_json::json!({"text": text}),
                "typing into a field".to_string(),
            ))
        }
        "press" => {
            let key = str_field("key")?;
            Ok((
                need(tools.press.as_ref(), "press")?,
                serde_json::json!({"key": key}),
                format!("pressed {key}"),
            ))
        }
        "scroll" => {
            let dx = body
                .get("dx")
                .and_then(|v| v.as_f64())
                .filter(|f| f.is_finite())
                .unwrap_or(0.0);
            let dy = body
                .get("dy")
                .and_then(|v| v.as_f64())
                .filter(|f| f.is_finite())
                .unwrap_or(0.0);
            let (x, y) = match (
                body.get("x").and_then(|v| v.as_f64()),
                body.get("y").and_then(|v| v.as_f64()),
            ) {
                (Some(x), Some(y)) => clamp_xy(x, y, screen),
                // screen center works as a scroll anchor; the driver
                // applies deltas relative to it
                _ => screen
                    .map(|(w, h)| (w as i64 / 2, h as i64 / 2))
                    .unwrap_or((0, 0)),
            };
            Ok((
                need(tools.scroll.as_ref(), "scroll")?,
                serde_json::json!({"x": x, "y": y, "dx": dx, "dy": dy}),
                format!("scroll ({dx}, {dy})"),
            ))
        }
        "drag" => {
            let (x1, y1) = clamp_xy(num("x1")?, num("y1")?, screen);
            let (x2, y2) = clamp_xy(num("x2")?, num("y2")?, screen);
            Ok((
                need(tools.drag.as_ref(), "drag")?,
                serde_json::json!({"x1": x1, "y1": y1, "x2": x2, "y2": y2}),
                format!("drag ({x1}, {y1}) to ({x2}, {y2})"),
            ))
        }
        other => Err(format!(
            "unknown action '{other}': click | type | press | scroll | drag"
        )),
    }
}

/// `GET /api/desktop/status`. Never fails and never spawns the driver:
/// config, the installed binary's fingerprint, and the approval store
/// decide `state` (see the module docs for the state set).
pub fn status(app: &App, _req: &Request) -> Response {
    let viewers = app
        .desktop
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .map(|d| d.viewers.lock().unwrap_or_else(|e| e.into_inner()).len())
        .unwrap_or(0);
    let probe = probe_driver(app, viewers);
    let (controller, taken_since, last_activity) =
        match std::fs::read_to_string(takeover::lease_path(&app.data_dir)) {
            Ok(raw) => match serde_json::from_str::<takeover::TakeoverFile>(&raw) {
                Ok(file) => {
                    let live = file
                        .lease
                        .as_ref()
                        .filter(|l| takeover::now_ms() < l.expires_at_ms);
                    let last_activity = live
                        .and_then(|l| l.actions.last())
                        .map(|a| {
                            serde_json::json!({
                                "action": a.action,
                                "detail": a.detail,
                                "at": ts_rfc3339(a.at_ms),
                            })
                        })
                        .or_else(|| {
                            file.last_release.as_ref().map(|r| {
                                serde_json::json!({
                                    "action": "release",
                                    "detail": r.summary,
                                    "at": ts_rfc3339(r.at_ms),
                                })
                            })
                        })
                        .unwrap_or(serde_json::Value::Null);
                    (
                        live.map(|l| l.holder.clone()),
                        live.map(|l| ts_rfc3339(l.acquired_at_ms)),
                        last_activity,
                    )
                }
                Err(_) => (None, None, serde_json::Value::Null),
            },
            Err(_) => (None, None, serde_json::Value::Null),
        };
    json_ok(serde_json::json!({
        "enabled": probe.enabled,
        "driver": probe.driver,
        "server": probe.server,
        "state": probe.state,
        "installed": probe.installed,
        "approved": probe.approved,
        "streaming": viewers > 0,
        "detail": probe.detail,
        "next_step": probe.next_step,
        "launch": probe.launch,
        "controller": controller,
        "viewers": viewers,
        "taken_since": taken_since,
        "last_activity": last_activity,
    }))
}

/// `POST /api/desktop/takeover`. 409 while a live, heartbeating lease is
/// held; a lease that's been silent >30s is claimable.
pub fn takeover(app: &App, _req: &Request) -> Response {
    // A lease over a driver that cannot run is fake control: the human
    // would hold a desktop they cannot see or touch. Same gate as the
    // stream - installed and approved, or the probe's honest refusal.
    let probe = probe_driver(app, 0);
    if !probe.approved {
        return probe.block_response();
    }
    let now = takeover::now_ms();
    let res = takeover::with_takeover_locked(&app.data_dir, |file| {
        if !takeover::claimable(file) {
            let holder = file
                .lease
                .as_ref()
                .map(|l| l.holder.clone())
                .unwrap_or_default();
            let since = file.lease.as_ref().map(|l| l.acquired_at_ms).unwrap_or(0);
            return Err((holder, since));
        }
        let lease = takeover::TakeoverLease {
            lease_id: takeover::new_lease_id(),
            holder: "dashboard".to_string(),
            acquired_at_ms: now,
            expires_at_ms: now + takeover::LEASE_TTL_MS,
            last_heartbeat_ms: now,
            actions: Vec::new(),
        };
        let id = lease.lease_id.clone();
        file.lease = Some(lease);
        // new takeover clears any release note; the next tool result should
        // narrate this holder's actions
        file.last_release = None;
        Ok(id)
    });
    match res {
        Err(e) => err_json(
            500,
            "DESKTOP_LOCK",
            &format!("takeover state unavailable: {e}"),
        ),
        Ok(Err((holder, since))) => err_json(
            409,
            "DESKTOP_CONTROLLED",
            &format!(
                "desktop is already controlled by {holder} (since {})",
                ts_rfc3339(since)
            ),
        ),
        Ok(Ok(id)) => json_ok(serde_json::json!({
            "lease_id": id,
            "expires_in_ms": takeover::LEASE_TTL_MS,
        })),
    }
}

/// `POST /api/desktop/heartbeat` `{lease_id}`.
pub fn heartbeat(app: &App, req: &Request) -> Response {
    let body = match body_json(req) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let lease_id = match body
        .get("lease_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(id) => id.to_string(),
        None => return bad_json("lease_id is required"),
    };
    let now = takeover::now_ms();
    let res = takeover::with_takeover_locked(&app.data_dir, |file| match file.lease.as_mut() {
        Some(l) if l.lease_id == lease_id && now < l.expires_at_ms => {
            l.last_heartbeat_ms = now;
            l.expires_at_ms = now + takeover::LEASE_TTL_MS;
            Ok(())
        }
        _ => Err(()),
    });
    match res {
        Err(e) => err_json(
            500,
            "DESKTOP_LOCK",
            &format!("takeover state unavailable: {e}"),
        ),
        Ok(Err(())) => err_json(
            409,
            "DESKTOP_NO_LEASE",
            "no live takeover for this lease_id",
        ),
        Ok(Ok(())) => json_ok(serde_json::json!({
            "ok": true,
            "expires_in_ms": takeover::LEASE_TTL_MS,
        })),
    }
}

/// `POST /api/desktop/input` `{lease_id, action, ...}`. One human input; a
/// live, matching lease is required.
pub fn input(app: &App, req: &Request) -> Response {
    let body = match body_json(req) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let lease_id = match body
        .get("lease_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(id) => id.to_string(),
        None => return bad_json("lease_id is required"),
    };
    let action = match body
        .get("action")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(a) => a.to_string(),
        None => return bad_json("action is required"),
    };
    // verify the lease BEFORE touching the driver - a wrong lease_id must
    // not spawn anything
    let live = takeover::with_takeover_locked(
        &app.data_dir,
        |file| matches!(&file.lease, Some(l) if l.lease_id == lease_id && takeover::now_ms() < l.expires_at_ms),
    );
    match live {
        Err(e) => {
            return err_json(
                500,
                "DESKTOP_LOCK",
                &format!("takeover state unavailable: {e}"),
            )
        }
        Ok(false) => {
            return err_json(
                409,
                "DESKTOP_NO_LEASE",
                "no live takeover for this lease_id",
            )
        }
        Ok(true) => {}
    }
    let driver = match driver_for(app) {
        Ok(d) => d,
        Err(r) => return r,
    };
    let screen = *driver.screen.lock().unwrap_or_else(|e| e.into_inner());
    let (tool, args, detail) = match input_plan(&action, &body, screen, &driver.tools) {
        Ok(t) => t,
        Err(e) => return bad_json(&e),
    };
    let result = match driver.manager.call_tool(&driver.server, &tool, &args) {
        Ok(v) => pantheon_mcp::result_text(&v),
        Err(e) => return err_json(502, "DESKTOP_INPUT", &format!("driver input failed: {e}")),
    };
    // record it for the audit + release summary. best-effort: the input
    // already happened, a dead ledger shouldn't fail it. re-verify the lease
    // matches before appending.
    let now = takeover::now_ms();
    let _ = takeover::with_takeover_locked(&app.data_dir, |file| {
        if let Some(l) = file.lease.as_mut() {
            if l.lease_id == lease_id {
                l.actions.push(takeover::TakeoverAction {
                    action: action.clone(),
                    detail: detail.clone(),
                    at_ms: now,
                });
            }
        }
    });
    // keep it short. may echo coordinates, never secrets - typed text is
    // never in `detail`, and this is the driver's terse acknowledgement
    let short = {
        let line = result.lines().next().unwrap_or("ok");
        const MAX: usize = 300;
        if line.len() > MAX {
            format!("{}...", &line[..MAX])
        } else {
            line.to_string()
        }
    };
    json_ok(serde_json::json!({
        "ok": true,
        "action": action,
        "detail": detail,
        "result": short,
    }))
}

/// `POST /api/desktop/release` `{lease_id}` → `{ok, summary}`. The summary
/// also goes to the agent's next computer-use tool result, and the lease
/// file keeps it as the audit record.
pub fn release(app: &App, req: &Request) -> Response {
    let body = match body_json(req) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let lease_id = match body
        .get("lease_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(id) => id.to_string(),
        None => return bad_json("lease_id is required"),
    };
    // corrupt state (409, take over again) is different from no lease at
    // all - with_takeover_locked reads corrupt as default and hides that
    match std::fs::read_to_string(takeover::lease_path(&app.data_dir)) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return err_json(409, "DESKTOP_NO_LEASE", "no live takeover to release")
        }
        Ok(raw) => {
            if serde_json::from_str::<takeover::TakeoverFile>(&raw).is_err() {
                return err_json(
                    409,
                    "DESKTOP_STATE_CORRUPT",
                    "takeover state unreadable; take over again to establish a fresh lease",
                );
            }
        }
        Err(e) => {
            return err_json(
                500,
                "DESKTOP_LOCK",
                &format!("takeover state unavailable: {e}"),
            )
        }
    }
    let now = takeover::now_ms();
    let res = takeover::with_takeover_locked(&app.data_dir, |file| match file.lease.take() {
        Some(lease) if lease.lease_id == lease_id => {
            let summary = takeover::release_summary(&lease);
            file.last_release = Some(takeover::ReleaseRecord {
                summary: summary.clone(),
                at_ms: now,
                consumed: false,
            });
            Ok(summary)
        }
        Some(lease) => {
            file.lease = Some(lease);
            Err("lease_id does not match the live takeover".to_string())
        }
        None => Err("no live takeover to release".to_string()),
    });
    match res {
        Err(e) => err_json(
            500,
            "DESKTOP_LOCK",
            &format!("takeover state unavailable: {e}"),
        ),
        Ok(Err(msg)) => err_json(409, "DESKTOP_NO_LEASE", &msg),
        Ok(Ok(summary)) => json_ok(serde_json::json!({ "ok": true, "summary": summary })),
    }
}

/// replay the consumed request head, then hand the socket to `tungstenite`
/// so it can parse the WS handshake itself - same trick `browser.rs` (and
/// live voice) uses.
fn ws_head(req: &Request) -> Vec<u8> {
    let qs: Vec<String> = req.query.iter().map(|(k, v)| format!("{k}={v}")).collect();
    let target = if qs.is_empty() {
        req.path.clone()
    } else {
        format!("{}?{}", req.path, qs.join("&"))
    };
    let mut head = format!("{} {target} HTTP/1.1\r\n", req.method);
    for (k, v) in &req.headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    head.into_bytes()
}

/// `GET /api/desktop/stream?fps=<1-10>`: WebSocket upgrade, binary
/// PNG/JPEG frames.
pub fn stream(app: &App, req: &Request) -> Response {
    let driver = match driver_for(app) {
        Ok(d) => d,
        Err(r) => return r,
    };
    let fps = req
        .query
        .get("fps")
        .and_then(|v| v.parse::<u32>().ok())
        .unwrap_or(DEFAULT_FPS)
        .clamp(1, MAX_FPS);
    let head = ws_head(req);
    let viewer = pantheon_runtime::new_run_id();
    Response::Takeover {
        run: Box::new(move |stream| serve_stream(stream, head, driver, fps, viewer)),
    }
}

/// the stream loop: capture -> PNG -> binary frame at `fps`, on the
/// connection thread until the client leaves. capture errors are text
/// frames; the loop keeps going (driver may still be starting, display may
/// be asleep).
fn serve_stream(
    stream: TcpStream,
    head: Vec<u8>,
    driver: Arc<DesktopDriver>,
    fps: u32,
    viewer: String,
) {
    driver
        .viewers
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(viewer.clone());
    let replay = HeadReplay {
        head,
        pos: 0,
        stream,
    };
    let mut ws = match tungstenite::accept(replay) {
        Ok(ws) => ws,
        Err(e) => {
            eprintln!("desktop stream: websocket handshake failed: {e}");
            driver
                .viewers
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&viewer);
            return;
        }
    };
    ws_text(&mut ws, &format!("{{\"type\":\"ready\",\"fps\":{fps}}}"));
    let interval = Duration::from_secs_f64(1.0 / f64::from(fps));
    let _ = ws.get_mut().stream_mut().set_read_timeout(Some(interval));
    loop {
        match capture_png(&driver) {
            Ok(bytes) => {
                if ws.send(tungstenite::Message::Binary(bytes.into())).is_err() {
                    break;
                }
            }
            Err(e) => ws_text(
                &mut ws,
                &format!(
                    "{{\"type\":\"error\",\"message\":{}}}",
                    serde_json::to_string(&e).unwrap_or_else(|_| "\"capture failed\"".into())
                ),
            ),
        }
        match ws.read() {
            Ok(tungstenite::Message::Close(_)) => break,
            Ok(_) => {} // client → server messages are ignored by design
            Err(tungstenite::Error::ConnectionClosed) => break,
            Err(tungstenite::Error::AlreadyClosed) => break,
            Err(tungstenite::Error::Io(e))
                if e.kind() == std::io::ErrorKind::TimedOut
                    || e.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(_) => break,
        }
    }
    driver
        .viewers
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&viewer);
    let _ = ws.close(None);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_tools() -> DesktopTools {
        DesktopTools {
            screenshot: "screenshot".to_string(),
            click: Some("click".to_string()),
            type_text: Some("type_text".to_string()),
            press: Some("press_key".to_string()),
            scroll: Some("scroll".to_string()),
            drag: Some("drag".to_string()),
            screen_size: Some("get_screen_size".to_string()),
        }
    }

    #[test]
    fn driver_state_names_each_rung() {
        assert_eq!(driver_state(0, false), "unapproved");
        assert_eq!(driver_state(0, true), "approved");
        assert_eq!(driver_state(2, true), "streaming");
        // A viewer on a since-lapsed approval is still a live stream;
        // the state says what is happening, `approved` says the consent.
        assert_eq!(driver_state(1, false), "streaming");
    }

    #[test]
    fn resolve_tools_uses_the_configured_server_name() {
        // The tapp driver projects as mcp_tapp_*; resolving against the
        // cua name found nothing and Bot Screen could never stream it.
        let names = vec![
            "mcp_tapp_screenshot".to_string(),
            "mcp_tapp_click".to_string(),
        ];
        let tools = resolve_tools(&names, "tapp").expect("resolve tapp tools");
        assert_eq!(tools.screenshot, "screenshot");
        assert_eq!(tools.click.as_deref(), Some("click"));
        resolve_tools(&names, "cua-driver").expect_err("wrong server finds nothing");
    }

    #[test]
    fn unknown_action_rejected_with_valid_set() {
        let err = input_plan("rm", &serde_json::json!({}), None, &test_tools())
            .expect_err("unknown action");
        assert!(
            err.contains("click | type | press | scroll | drag"),
            "{err}"
        );
    }

    #[test]
    fn click_maps_and_clamps() {
        let (tool, args, detail) = input_plan(
            "click",
            &serde_json::json!({"x": 5000.0, "y": -10.0}),
            Some((1920, 1080)),
            &test_tools(),
        )
        .expect("click");
        assert_eq!(tool, "click");
        assert_eq!(args, serde_json::json!({"x": 1920, "y": 0}));
        assert_eq!(detail, "click at (1920, 0)");
    }

    #[test]
    fn click_without_screen_passes_through() {
        let (_, args, _) = input_plan(
            "click",
            &serde_json::json!({"x": 100.0, "y": 200.0}),
            None,
            &test_tools(),
        )
        .expect("click");
        assert_eq!(args, serde_json::json!({"x": 100, "y": 200}));
    }

    #[test]
    fn click_rejects_non_numbers() {
        input_plan(
            "click",
            &serde_json::json!({"x": "a", "y": 1.0}),
            None,
            &test_tools(),
        )
        .expect_err("non-numeric x");
    }

    #[test]
    fn type_never_echoes_text_in_detail() {
        let (tool, args, detail) = input_plan(
            "type",
            &serde_json::json!({"text": "s3cr3t-p@ssw0rd"}),
            None,
            &test_tools(),
        )
        .expect("type");
        assert_eq!(tool, "type_text");
        assert_eq!(args, serde_json::json!({"text": "s3cr3t-p@ssw0rd"}));
        assert_eq!(detail, "typing into a field");
        assert!(
            !detail.contains("s3cr3t"),
            "typed text must never land in the audit detail"
        );
        input_plan(
            "type",
            &serde_json::json!({"text": "   "}),
            None,
            &test_tools(),
        )
        .expect_err("blank text");
    }

    #[test]
    fn missing_driver_tool_is_a_clear_error() {
        let mut tools = test_tools();
        tools.drag = None;
        let err = input_plan(
            "drag",
            &serde_json::json!({"x1": 1.0, "y1": 1.0, "x2": 2.0, "y2": 2.0}),
            None,
            &tools,
        )
        .expect_err("missing drag tool");
        assert!(err.contains("no drag tool"), "{err}");
    }

    #[test]
    fn resolve_tools_requires_screenshot() {
        let names = vec!["mcp_cua_driver_click".to_string()];
        let err = resolve_tools(&names, "cua-driver").expect_err("no screenshot tool");
        assert!(err.contains("no screenshot tool"), "{err}");
    }

    #[test]
    fn resolve_tools_picks_bare_and_computer_names() {
        let names = vec![
            "mcp_cua_driver_screenshot".to_string(),
            "mcp_cua_driver_computer_click".to_string(),
            "mcp_cua_driver_type_text".to_string(),
        ];
        let tools = resolve_tools(&names, "cua-driver").expect("resolve");
        assert_eq!(tools.screenshot, "screenshot");
        assert_eq!(tools.click.as_deref(), Some("computer_click"));
        assert_eq!(tools.type_text.as_deref(), Some("type_text"));
        assert_eq!(tools.press, None);
    }

    #[test]
    fn base64_vectors() {
        assert_eq!(base64_decode("TWFu").unwrap(), b"Man");
        assert_eq!(base64_decode("TQ==").unwrap(), b"M");
        assert_eq!(base64_decode("").unwrap(), b"");
        assert_eq!(base64_decode("TQ==TQ==").unwrap(), b"MM");
        base64_decode("TWFu!").expect_err("bad char");
        base64_decode("TWF").expect_err("truncated");
        base64_decode("TQ=TQ==").expect_err("data after padding");
    }

    /// minimal valid PNG: signature + IHDR (800x600)
    fn tiny_png() -> Vec<u8> {
        let mut v = b"\x89PNG\r\n\x1a\n".to_vec();
        v.extend_from_slice(&13u32.to_be_bytes());
        v.extend_from_slice(b"IHDR");
        v.extend_from_slice(&800u32.to_be_bytes());
        v.extend_from_slice(&600u32.to_be_bytes());
        v.extend_from_slice(&[8, 2, 0, 0, 0]); // bit depth etc. (content irrelevant)
        v
    }

    #[test]
    fn png_dimensions_parsed() {
        assert_eq!(image_dimensions(&tiny_png()), Some((800, 600)));
        assert_eq!(image_dimensions(b"not an image"), None);
        assert_eq!(image_dimensions(&b"\x89PNG\r\n\x1a\n"[..]), None);
    }

    /// minimal JPEG: SOI, APP0, SOF0 w/ 480x640
    fn tiny_jpeg() -> Vec<u8> {
        let mut v = vec![0xFF, 0xD8]; // SOI
        v.extend_from_slice(&[0xFF, 0xE0, 0x00, 0x10]); // APP0, len 16
        v.extend_from_slice(&[0u8; 14]); // APP0 payload
        v.extend_from_slice(&[0xFF, 0xC0, 0x00, 0x0B]); // SOF0, len 11
        v.push(8); // precision
        v.extend_from_slice(&480u16.to_be_bytes()); // height
        v.extend_from_slice(&640u16.to_be_bytes()); // width
        v.extend_from_slice(&[0u8; 6]);
        v
    }

    #[test]
    fn jpeg_dimensions_parsed() {
        assert_eq!(image_dimensions(&tiny_jpeg()), Some((640, 480)));
    }

    #[test]
    fn extract_image_bytes_handles_data_uri_and_raw() {
        let png_b64 = {
            // base64 of tiny_png, computed in code to avoid a literal
            const ALPH: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
            let bytes = tiny_png();
            let mut s = String::new();
            for chunk in bytes.chunks(3) {
                let mut n = 0u32;
                for (i, b) in chunk.iter().enumerate() {
                    n |= (*b as u32) << (16 - 8 * i);
                }
                for i in 0..4 {
                    if i <= chunk.len() {
                        s.push(ALPH[((n >> (18 - 6 * i)) & 63) as usize] as char);
                    } else {
                        s.push('=');
                    }
                }
            }
            s
        };
        let raw = serde_json::json!({
            "content": [{"type": "image", "mimeType": "image/png", "data": png_b64}]
        });
        assert_eq!(extract_image_bytes(&raw).unwrap(), tiny_png());
        let uri = serde_json::json!({
            "content": [{"type": "image", "data": format!("data:image/png;base64,{png_b64}")}]
        });
        assert_eq!(extract_image_bytes(&uri).unwrap(), tiny_png());
        let no_image = serde_json::json!({"content": [{"type": "text", "text": "hi"}]});
        extract_image_bytes(&no_image).expect_err("no image block");
    }
}
