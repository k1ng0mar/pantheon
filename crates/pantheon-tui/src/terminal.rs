//! pantheon terminal: thin dispatch over the runtime. No business logic here.
use crate::cli_surface::{Invocation, ALL_VERBS, PUBLIC_COMMANDS, PUBLIC_VERBS};
use pantheon_api::capability::Policy;
use pantheon_extensions::{ExtensionManager, Hook, RunnerConfig};
use pantheon_memory::{markdown, BackendSelection, LayerKind, MemoryStore, Proposal, Provenance};
use pantheon_runtime::Supervisor;
use std::collections::{HashMap, HashSet};
use std::io::IsTerminal;
use std::path::{Path, PathBuf};

pub fn data_dir() -> PathBuf {
    // Owner-only before any store opens: the ledgers hold full transcripts
    // (audit F2). Idempotent and cheap; see `pantheon_api::data_dir`.
    pantheon_api::data_dir::ensure_private()
}
/// Report a fatal error and exit. Every user-reachable failure path goes
/// through here so the process never panics on bad state.
fn die(msg: &str) -> ! {
    eprintln!("pantheon: {}", crate::sanitize::strip_control(msg));
    std::process::exit(1);
}

/// Resolve `[browser]` for the bridge exactly like the agent loop,
/// with no silent fallback: an unknown configured backend or a
/// disabled browser tool is an error, never a different browser.
/// (`resolve_browser_section` warns and falls back to gsd on an
/// unknown id, which is fine for a session but not for a caller that
/// asked for the chosen backend by name.)
fn browser_bridge_config() -> Result<
    (
        pantheon_runtime::BrowserToolConfig,
        Option<crate::config::Config>,
    ),
    String,
> {
    let file_cfg = crate::config::Config::load_or_report(&data_dir());
    let section = file_cfg
        .as_ref()
        .and_then(|c| c.browser.clone())
        .unwrap_or_default();
    let configured = std::env::var("PANTHEON_BROWSER_BACKEND")
        .ok()
        .or_else(|| section.backend.clone());
    if let Some(id) = &configured {
        if pantheon_web::browser::BackendKind::parse(id).is_none() {
            return Err(format!(
                "unknown [browser] backend '{id}'; refusing to fall back to a different browser"
            ));
        }
    }
    let tool_cfg = pantheon_runtime::resolve_browser_section(&section);
    if !tool_cfg.enabled {
        return Err("browser tool is disabled ([browser] enabled = false)".into());
    }
    Ok((tool_cfg, file_cfg))
}

/// Spawn this binary as the detached holder for one bridge session.
/// The holder inherits the environment (data dir, backend overrides)
/// and re-resolves config itself; stdio is detached so it outlives
/// the invoking process.
fn spawn_browser_holder(session: &str, backend: &str) -> std::io::Result<std::process::Child> {
    let exe = std::env::current_exe()?;
    let mut cmd = std::process::Command::new(exe);
    cmd.args([
        "browser",
        "hold",
        "--session",
        session,
        "--backend",
        backend,
    ])
    .stdin(std::process::Stdio::null())
    .stdout(std::process::Stdio::null())
    .stderr(std::process::Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // Own process group: terminal signals aimed at the invoking
        // process must not take the session holder with them.
        cmd.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP.
        cmd.creation_flags(0x0000_0008 | 0x0000_0200);
    }
    cmd.spawn()
}

/// `pantheon browser invoke --json [--session NAME] -- <canonical argv...>`
///
/// The one bridge skills/scripts use to drive a browser. A detached
/// holder process per session name owns the configured backend (see
/// `crate::browser_bridge`), so repeated invocations with the same
/// `--session` reuse the same browser, page and cookies on every
/// backend, in-process ones included. The holder idle-expires after
/// `[browser] idle_timeout_secs`; `-- close` ends a session now.
/// Output is one JSON object: `{ok, backend, session, result}` or
/// `{ok:false, error}`.
///
/// `pantheon browser hold --session NAME --backend ID` is the holder
/// itself, spawned by `invoke`; it is not a user command.
fn cmd_browser(args: &[String]) {
    fn fail(msg: String, code: i32) -> ! {
        println!("{}", serde_json::json!({"ok": false, "error": msg}));
        std::process::exit(code);
    }
    match args.get(2).map(String::as_str) {
        Some("invoke") => {}
        Some("hold") => {
            let mut session = String::new();
            let mut backend = String::new();
            let mut i = 3;
            while i + 1 < args.len() {
                match args[i].as_str() {
                    "--session" => session = args[i + 1].clone(),
                    "--backend" => backend = args[i + 1].clone(),
                    _ => {}
                }
                i += 2;
            }
            if let Err(e) = crate::browser_bridge::validate_session_name(&session) {
                eprintln!("browser hold: {e}");
                std::process::exit(2);
            }
            let (tool_cfg, file_cfg) = match browser_bridge_config() {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("browser hold: {e}");
                    std::process::exit(1);
                }
            };
            // The client spawned us for a specific backend; if config
            // moved since, refuse rather than hold a different browser
            // under the recorded session.
            if tool_cfg.backend.id() != backend {
                eprintln!(
                    "browser hold: configured backend '{}' does not match requested '{backend}'",
                    tool_cfg.backend.id()
                );
                std::process::exit(1);
            }
            let secrets = crate::config::chat_secrets(file_cfg.as_ref());
            let owned = match pantheon_runtime::build_browser_backend(&tool_cfg, &secrets) {
                Ok(Some(b)) => b,
                Ok(None) => {
                    eprintln!("browser hold: browser tool is disabled");
                    std::process::exit(1);
                }
                Err(e) => {
                    eprintln!("browser hold: build browser backend: {e}");
                    std::process::exit(1);
                }
            };
            let invoke = |argv: &[String]| owned.invoke(argv, &session).map_err(|e| e.to_string());
            let stop = || owned.stop_daemon(&session).map_err(|e| e.to_string());
            if let Err(e) = crate::browser_bridge::hold(
                &data_dir(),
                &session,
                &backend,
                std::time::Duration::from_secs(tool_cfg.idle_timeout_secs.max(1)),
                &invoke,
                &stop,
            ) {
                eprintln!("browser hold: {e}");
                std::process::exit(1);
            }
        }
        _ => {
            eprintln!(
                "usage: pantheon browser invoke --json [--session NAME] -- <canonical argv...>"
            );
            std::process::exit(2);
        }
    }
    let mut json = false;
    let mut session = "default".to_string();
    let mut argv: Vec<String> = Vec::new();
    let mut i = 3;
    while i < args.len() {
        match args[i].as_str() {
            "--json" if argv.is_empty() => json = true,
            "--session" if argv.is_empty() => {
                i += 1;
                session = args
                    .get(i)
                    .cloned()
                    .unwrap_or_else(|| fail("--session needs a name".into(), 2));
            }
            "--" if argv.is_empty() => {
                argv.extend(args[i + 1..].iter().cloned());
                break;
            }
            _ => {
                // First bare word starts the canonical argv; the rest is
                // verbatim (flags belong to the browser command).
                argv.extend(args[i..].iter().cloned());
                break;
            }
        }
        i += 1;
    }
    if !json {
        fail(
            "browser invoke requires --json (machine interface)".into(),
            2,
        );
    }
    if argv.is_empty() {
        fail(
            "browser invoke needs a canonical command after --".into(),
            2,
        );
    }
    if let Err(e) = crate::browser_bridge::validate_session_name(&session) {
        fail(e, 2);
    }
    // Same navigation guard as the agent tools: the bridge must not be
    // a way around it. The holder re-checks it on its socket too.
    if argv.first().map(String::as_str) == Some("navigate") {
        match argv.get(1) {
            Some(url) => {
                if let Err(e) = pantheon_web::browser::tools::guard_navigate_url(url) {
                    fail(e.to_string(), 1);
                }
            }
            None => fail("navigate needs a URL".into(), 2),
        }
    }
    // Config is resolved on every invoke, holder or not, so disabling
    // the browser or changing the backend takes effect immediately
    // instead of being masked by a long-lived holder.
    let (tool_cfg, _file_cfg) = match browser_bridge_config() {
        Ok(v) => v,
        Err(e) => fail(e, 1),
    };
    let backend_id = tool_cfg.backend.id();
    let spawn = || spawn_browser_holder(&session, backend_id);
    match crate::browser_bridge::invoke(&data_dir(), &session, backend_id, &argv, &spawn) {
        Ok(result) => {
            println!(
                "{}",
                serde_json::json!({
                    "ok": true,
                    "backend": backend_id,
                    "session": session,
                    "result": result,
                })
            );
        }
        Err(e) => fail(e, 1),
    }
}

/// `pantheon dashboard [--port 7171] [--host 127.0.0.1] [--open]`.
/// Starts the web control plane. The dashboard prints a tokenized URL at
/// startup; that token is the dashboard's password. Binding a
/// non-loopback address is allowed but warned about loudly at startup
/// public exposure belongs behind a reverse proxy with real
/// authentication.
///
/// `--host` is the canonical bind-address flag (B-14); `--bind` is kept
/// as an alias so muscle memory and scripts keep working.
fn cmd_dashboard(args: &[String]) {
    let mut port: u16 = 7171;
    let mut bind = "127.0.0.1".to_string();
    let mut open = false;
    let mut i = 2;
    while i < args.len() {
        match args[i].as_str() {
            "--port" => {
                i += 1;
                port = args
                    .get(i)
                    .and_then(|s| s.parse().ok())
                    .unwrap_or_else(|| die("--port needs a number"));
            }
            // Canonical name first; the historic alias still works.
            "--host" | "--bind" => {
                i += 1;
                bind = args
                    .get(i)
                    .cloned()
                    .unwrap_or_else(|| die("--host/--bind needs an address"));
            }
            "--open" => open = true,
            "--help" | "-h" => {
                println!(
                    "pantheon dashboard [--port 7171] [--host 127.0.0.1] [--open]\n\
                     \n\
                     Start the web control plane: runs, approvals, schedule,\n\
                     usage stats, memory, config, keys, logs, skills/MCP, and\n\
                     gateway - over a std-only HTTP server on localhost.\n\
                     \n\
                     --host is the canonical bind-address flag; --bind is an\n\
                     alias. Same flags as `pantheon serve`.\n\
                     \n\
                     Every /api/* request needs the per-instance token printed\n\
                     at startup. Keep it on 127.0.0.1; exposing it publicly\n\
                     requires a reverse proxy with real authentication."
                );
                return;
            }
            other => die(&format!("dashboard: unknown flag '{other}'")),
        }
        i += 1;
    }
    // Unified serve surface: the dashboard control plane and the AG-UI
    // routes share one listener and one token - one front door. This
    // command reuses `pantheon serve`'s builders; it just owns `--open`
    // and keeps the dashboard's historic default port.
    let dir = data_dir();
    let token = crate::agui::resolve_serve_token("pantheon dashboard");
    // Exposed = anything but loopback (audit SEC-05): a LAN bind is as
    // reachable as a wildcard one.
    let bind_all = !pantheon_gateway::http::is_loopback_bind(&bind);
    let dash_mount = std::sync::Arc::new(pantheon_dashboard::DashboardMount::new(
        pantheon_dashboard::App {
            data_dir: dir.clone(),
            token: token.clone(),
            bind: bind.clone(),
            bind_all,
            on_approval: Some(crate::agui::approval_callback()),
            send_locks: Default::default(),
            ui_action_locks: Default::default(),
            turn_children: Default::default(),
            swarm: pantheon_dashboard::swarm::orchestrator_for(&dir),
            desktop: Default::default(),
        },
    ));
    // Single-token invariant: the gateway's auth context comes from the
    // dashboard mount's own `auth_ctx()`, so both mounts enforce the
    // same token.
    let auth = dash_mount.auth_ctx();
    let agui_cfg = crate::agui::build_agui_serve_parts(&dir, &bind, port, &token);
    let agui_mount = std::sync::Arc::new(pantheon_runtime::agui_serve::AguiMount { cfg: agui_cfg });
    let url = format!("http://{bind}:{port}");
    println!("pantheon dashboard on {url}");
    eprintln!("dashboard token: {token} (paste it in the browser; it never appears in the URL)");
    if bind_all {
        eprintln!(
            "WARNING: dashboard is bound to a non-loopback address. The token is the only \
             protection, and it crosses the network in cleartext (the session cookie included) \
             because this is plain HTTP. Put a TLS-terminating reverse proxy with real auth in \
             front, or keep it on 127.0.0.1."
        );
    } else {
        eprintln!("keep this token private: it is the dashboard's password.");
    }
    if open {
        open_browser(&url);
    }
    let cfg = pantheon_gateway::http::ServerConfig {
        bind_addr: format!("{bind}:{port}"),
        auth,
        mounts: vec![dash_mount, agui_mount],
        label: "pantheon dashboard".to_string(),
    };
    if let Err(e) = pantheon_gateway::http::serve(cfg) {
        die(&format!("dashboard: {e}"));
    }
}

/// Best-effort `--open`: hand the URL to the OS browser; never fatal.
fn open_browser(url: &str) {
    #[cfg(target_os = "macos")]
    let prog = "open";
    #[cfg(target_os = "windows")]
    let prog = "cmd";
    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    let prog = "xdg-open";
    #[cfg(target_os = "windows")]
    let mut cmd = {
        let mut c = std::process::Command::new(prog);
        c.args(["/C", "start", "", url]);
        c
    };
    #[cfg(not(target_os = "windows"))]
    let mut cmd = {
        let mut c = std::process::Command::new(prog);
        c.arg(url);
        c
    };
    if let Err(e) = cmd.spawn() {
        eprintln!("dashboard: could not open browser ({prog}): {e}");
    }
}

/// Drain the run's FIFO queue after a turn settles: pop each queued
/// follow-up (oldest first) and run it as a new turn until the queue
/// is empty. Best-effort: a failed step is reported, not fatal.
pub(crate) fn drain_queued_turns(
    session: &pantheon_runtime::session::Session,
    run_id: &str,
    _channel: &str,
) {
    let ledger = match pantheon_storage::Ledger::open(&data_dir().join("ledger.db")) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("queue drain: open ledger: {e}");
            return;
        }
    };
    loop {
        let mut queued = match ledger.queued_messages(run_id) {
            Ok(q) => q,
            Err(e) => {
                eprintln!("queue drain: read queue: {e}");
                return;
            }
        };
        if queued.is_empty() {
            return;
        }
        let msg = queued.remove(0);
        // Pop-oldest: clear the queue, then re-append the remainder.
        if let Err(e) = ledger.set_queued_message(run_id, None) {
            eprintln!("queue drain: clear queue: {e}");
            return;
        }
        for rest in &queued {
            if let Err(e) = ledger.set_queued_message(run_id, Some(rest)) {
                eprintln!("queue drain: re-queue: {e}");
                return;
            }
        }
        let turn_id = pantheon_runtime::new_turn_id();
        match session.chat_turn(run_id, &turn_id, &msg) {
            Ok(_) => println!("run {run_id} continued (queued follow-up)"),
            Err(e) => {
                eprintln!(
                    "queue drain: turn failed: {}",
                    crate::sanitize::strip_control(&e.to_string())
                );
                return;
            }
        }
    }
}
pub(crate) fn ext_dir() -> PathBuf {
    if let Ok(d) = std::env::var("PANTHEON_EXT_DIR") {
        return PathBuf::from(d);
    }
    data_dir().join("extensions")
}
fn load_backend_selection(data_dir: &Path) -> BackendSelection {
    pantheon_memory::load_selection(data_dir)
}
fn save_backend_selection(data_dir: &Path, sel: &BackendSelection) {
    if let Err(e) = pantheon_memory::save_selection(data_dir, sel) {
        eprintln!("memory backend: {e}");
    }
}
/// Print a value as pretty JSON, or a plain error if it cannot be
/// serialized. Serializing a struct that just round-tripped through serde is
/// not expected to fail, but a panic here would replace a report with a
/// backtrace, which is the worst possible output for whatever went wrong
/// upstream that the report was describing.
pub(crate) fn print_json<T: serde::Serialize>(label: &str, v: &T) {
    match serde_json::to_string_pretty(v) {
        Ok(s) => println!("{s}"),
        Err(e) => {
            eprintln!("{label}: could not serialize the report as JSON: {e}");
            std::process::exit(1);
        }
    }
}

/// Run a real model turn and hand the answer to a delivery target.
///
/// `--deliver session` is the default and just prints. A channel name means
/// the reply is queued in the durable outbox for the running gateway to pick
/// up, so the user sees it where they asked for it instead of on a terminal
/// nobody is watching.
/// Where the answer goes and how it is rendered: one decision, so one value.
struct Delivery {
    target: String,
    format: OutputFormat,
}

// 8 args: one entry point, every arg used; a params struct would only
// move the same list one level down.
#[allow(clippy::too_many_arguments)]
fn run_delivered_task(
    task_id: &Option<String>,
    say: &Option<String>,
    delivery: &Delivery,
    verdict_tool: bool,
    agent_profile: Option<&str>,
    resume: bool,
    mode: Option<pantheon_api::mode::AgentMode>,
    model: &crate::entry::ModelOverride,
) {
    let Delivery {
        target,
        format: output_format,
    } = delivery;
    let target = target.as_str();
    let text = match say {
        Some(s) => s.clone(),
        // A resume (`run --taskID <id> --resume`) carries no new user
        // message: the empty turn rebuilds the transcript from the ledger
        // and settles the granted/denied call.
        None if resume => String::new(),
        None => {
            eprintln!("run needs --say \"text\" (or --say - / PANTHEON_SAY_STDIN=1 for stdin)");
            std::process::exit(2);
        }
    };
    if !matches!(target, "telegram" | "discord" | "session") {
        eprintln!("unknown delivery target '{target}'; use session, telegram, or discord");
        std::process::exit(2);
    }
    // Reuse an existing run when the caller named one, so a delivered task
    // continues its conversation instead of starting an orphan.
    let run_id = task_id.clone().unwrap_or_else(pantheon_runtime::new_run_id);

    let file_cfg = crate::config::Config::load_or_report(&data_dir());
    // Re-install from the freshly loaded config (init_env_and_catalog
    // already did at startup; this picks up a config written since).
    pantheon_providers::http::install_policies_from_config(
        file_cfg
            .as_ref()
            .unwrap_or(&crate::config::Config::default()),
    );
    let model_policy = crate::config::build_routed_model_policy(
        file_cfg.as_ref(),
        model.provider.clone(),
        model.model.clone(),
        Some("chat"),
    );
    // Tool selection honored verbatim: a config with Terminal off must stay
    // without a shell here, not silently widen on this path.
    let policy = crate::config_schema::policy_for_config(&file_cfg);
    let secrets = crate::config::chat_secrets(file_cfg.as_ref());
    let session =
        match pantheon_runtime::session::Session::new(data_dir(), policy, model_policy, secrets) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("open session: {e}");
                std::process::exit(1);
            }
        };
    // Headless turns serve real turns, so they get the same config
    // wiring as the TUI, /agui, gateway, and resume paths: without
    // this, a headless `run --deliver` turn silently ignored the
    // [tools] enablement, [budget] tiers, and [delegation] section
    // the interactive session honors.
    crate::config::apply_session_config(&session, file_cfg.as_ref());
    // The dashboard passes the ledger's run mode on every turn child
    // (`--mode plan|build`); without it a resumed plan-mode run would
    // silently run in Build. Default (no flag) keeps Build.
    if let Some(m) = mode {
        session.set_mode(m);
    }
    // Attach the declared profile so this run executes under its identity.
    // This is what registers the delegation and agent-to-agent messaging
    // tools (`agent_message`/`agent_inbox`) for a swarm child: without an
    // attached AgentRuntime, `Session::agent()` is None and the whole
    // collaboration tool surface stays unregistered. A profile that cannot
    // resolve is a hard error - silently running anonymous would hide the
    // very mailbox the caller asked for.
    if let Some(name) = agent_profile {
        match file_cfg.as_ref() {
            None => {
                eprintln!("--agent {name:?} needs a config to resolve the profile");
                std::process::exit(1);
            }
            Some(cfg) => {
                let reg = match cfg.profile_registry() {
                    Ok(r) => r,
                    Err(e) => {
                        eprintln!("profile registry: {e}");
                        std::process::exit(1);
                    }
                };
                // Resolve the profile on its own identity fields. What the
                // agent may do comes from the config's `[tools]` selection,
                // which every session shares.
                let effective = match reg.resolve(name) {
                    Ok(e) => e,
                    Err(e) => {
                        eprintln!("resolve --agent {name:?}: {e}");
                        std::process::exit(1);
                    }
                };
                let agent = match pantheon_runtime::AgentRuntime::new(
                    session.supervisor.clone(),
                    reg,
                    effective,
                    data_dir(),
                ) {
                    Ok(a) => a,
                    Err(e) => {
                        eprintln!("build agent runtime for {name:?}: {e}");
                        std::process::exit(1);
                    }
                };
                if let Err(e) = session.with_agent(agent) {
                    eprintln!("attach agent {name:?}: {e}");
                    std::process::exit(1);
                }
            }
        }
    }
    if verdict_tool {
        session.set_verdict_tool(true);
    }
    match session.chat_turn(&run_id, "", &text) {
        Ok(outcome) => {
            let answer = crate::sanitize::strip_control(&outcome_text(&outcome));
            if target == "session" {
                match output_format {
                    // Model output goes to the terminal verbatim here, and
                    // this path is not ratatui-rendered, so escape sequences
                    // would reach the tty as-is.
                    OutputFormat::Text => {
                        println!("{answer}");
                        println!("{run_id}");
                    }
                    OutputFormat::Plain => println!("{answer}"),
                    OutputFormat::Json => print_json(
                        "run",
                        &serde_json::json!({
                            "run_id": run_id,
                            "status": "answered",
                            "answer": answer,
                        }),
                    ),
                }
            } else if let Err(e) =
                crate::gateway::enqueue_outbound(&data_dir(), target, &answer, target)
            {
                eprintln!("queue for {target}: {e}");
                std::process::exit(1);
            } else if *output_format == OutputFormat::Json {
                print_json(
                    "run",
                    &serde_json::json!({
                        "run_id": run_id,
                        "status": "queued",
                        "target": target,
                    }),
                );
            } else {
                println!("queued for {target} - run {run_id}");
            }
        }
        Err(e) if e.code == "RUN_PARKED" => {
            // A parked run is a real outcome, not a failure. The error names
            // the exact grant/deny command with the scope inlined, so it is
            // printed verbatim instead of being restated with a placeholder.
            // Everything goes to stderr: a script piping stdout is reading
            // the answer, and a park is not one.
            if *output_format == OutputFormat::Json {
                print_json(
                    "run",
                    &serde_json::json!({
                        "run_id": run_id,
                        "status": "parked",
                        // The scope contains raw tool arguments; strip before
                        // it reaches any output.
                        "detail": crate::sanitize::strip_control(&e.to_string()),
                    }),
                );
            } else {
                eprintln!("parked - run {run_id}");
                eprintln!("{}", crate::sanitize::strip_control(&e.to_string()));
            }
        }
        Err(e) => {
            if *output_format == OutputFormat::Json {
                print_json(
                    "run",
                    &serde_json::json!({
                        "run_id": run_id,
                        "status": "failed",
                        "error": e.code,
                        "detail": crate::sanitize::strip_control(&e.to_string()),
                    }),
                );
            } else {
                eprintln!(
                    "run {run_id}: {}",
                    crate::sanitize::strip_control(&e.to_string())
                );
            }
            std::process::exit(1);
        }
    }
}

/// Best-effort extraction of the assistant text from a loop outcome. The
/// ledger has the authoritative transcript; this only shapes what gets
/// delivered, so a shape we do not recognize falls back to empty rather than
/// inventing text.
pub(crate) fn outcome_text(outcome: &pantheon_agent::LoopOutcome) -> String {
    use pantheon_agent::LoopOutcome;
    match outcome {
        LoopOutcome::Answered { text, .. } => text.clone(),
        _ => String::new(),
    }
}

/// Canonical `pantheon --help`: the twelve nouns a user needs, with the
/// historic top-level verbs left out of the advertisement.
pub(crate) fn usage() -> String {
    let mut s = String::new();
    s.push_str("pantheon - a durable agent runtime\n\n");
    s.push_str("USAGE\n");
    s.push_str("  pantheon                      open a session (the terminal interface)\n");
    s.push_str("  pantheon --help | --version\n");
    s.push_str("  pantheon -r <session-id> [message]  resume and continue a session\n");
    s.push_str("  pantheon --resume <id|\"title\"|latest> [--in DIR] [message]\n");
    s.push_str("  pantheon --continue [message]       resume the newest session\n");
    s.push_str("  pantheon --model PROVIDER/MODEL [--provider NAME]\n");
    s.push_str(
        "                                open a session with that model, this session only\n",
    );
    s.push_str(
        "  pantheon -w [-z \"task\"]        open a session in a fresh isolated git worktree\n",
    );
    s.push_str("  pantheon --temporary [message]      in-memory chat, nothing saved\n\n");

    s.push_str("COMMANDS\n");
    for (verb, description) in PUBLIC_COMMANDS {
        s.push_str(&format!("  {verb:<12} {description}\n"));
    }
    s.push_str("\n  pantheon <command> --help    details for a command\n\n");

    s.push_str("APPROVALS\n");
    s.push_str("  Approvals are answered in the session that raised them. The terminal\n");
    s.push_str("  interface shows a permission card (y/n). A run parked on approval can\n");
    s.push_str("  also be answered out of band:\n");
    s.push_str("    pantheon run --taskID <id> --grant <scope>   allow one exact call\n");
    s.push_str("    pantheon run --taskID <id> --grant <scope> --grant-choice always\n");
    s.push_str("                                                and that exact call from now on\n");
    s.push_str("    pantheon run --taskID <id> --deny  <scope>   refuse it\n");
    s.push_str("\nLegacy top-level spellings (mcp, worktree, runs, ...) still work.\n");
    s
}

/// Classification of argv[1] before it can become a prompt or session input.
#[derive(Debug, PartialEq, Eq)]
enum FirstArg {
    /// No argv[1] (bare `pantheon`): the terminal interface.
    NoArgs,
    /// A `-`/`--` flag (e.g. `--help`, `--resume`): never a verb.
    Flag,
    /// A known dispatch verb.
    Known,
    /// Anything else: rejected with exit code 2, never swallowed.
    Unknown(String),
}

fn is_flag_arg(s: &str) -> bool {
    s.starts_with('-')
}

fn is_known_verb(s: &str) -> bool {
    ALL_VERBS.contains(&s)
}

fn classify_first_arg(argv: &[String]) -> FirstArg {
    if argv.len() < 2 {
        return FirstArg::NoArgs;
    }
    let first = argv[1].as_str();
    if is_flag_arg(first) {
        return FirstArg::Flag;
    }
    if is_known_verb(first) {
        return FirstArg::Known;
    }
    FirstArg::Unknown(first.to_string())
}

/// `pantheon --temporary [prompt]`: start an in-memory session.
#[derive(Debug, PartialEq, Eq)]
enum TemporaryArgs {
    /// The flag was not present.
    Absent,
    /// The flag was present, with an optional first prompt and profile.
    Start {
        prompt: Option<String>,
        profile: Option<String>,
    },
}

/// Parse the top-level flags that can appear alongside `--temporary`.
///
/// The old parser only looked at `argv[1]`, so `pantheon --profile work
/// --temporary` fell through to the profile branch and opened a durable
/// session, while `pantheon --temporary --profile work` sent `"--profile
/// work"` to the model as the prompt. Both are the opposite of what the flag
/// promises. Scan the whole argument list instead and reject combinations
/// this mode cannot honour.
fn temporary_args(args: &[String]) -> Result<TemporaryArgs, String> {
    // Only a top-level invocation can be a temporary chat. `pantheon run
    // --say "--temporary"` is a prompt value, not this mode.
    let first = match args.get(1) {
        Some(word) => word.as_str(),
        None => return Ok(TemporaryArgs::Absent),
    };
    if !matches!(
        first,
        "--temporary" | "--profile" | "-p" | "--agent" | "--resume" | "-r"
    ) {
        return Ok(TemporaryArgs::Absent);
    }
    // Leave every other invocation untouched: this parser must not turn an
    // unrelated flag error into a temporary-mode error.
    if !args.iter().skip(1).any(|word| word == "--temporary") {
        return Ok(TemporaryArgs::Absent);
    }
    let mut profile = None;
    let mut prompt = Vec::new();
    let mut words = args.iter().skip(1);
    while let Some(word) = words.next() {
        match word.as_str() {
            "--temporary" => {}
            "--profile" | "-p" | "--agent" => {
                let name = words
                    .next()
                    .ok_or_else(|| format!("{word} needs a profile name"))?;
                if name.starts_with('-') {
                    return Err(format!("{word} needs a profile name, got {name:?}"));
                }
                profile = Some(name.clone());
            }
            "--resume" | "-r" => {
                return Err("--temporary cannot be combined with --resume".into());
            }
            other if other.starts_with('-') => {
                return Err(format!("--temporary does not support {other:?}"));
            }
            other => prompt.push(other.to_string()),
        }
    }
    Ok(TemporaryArgs::Start {
        prompt: (!prompt.is_empty()).then(|| prompt.join(" ")),
        profile,
    })
}

/// Top-level `--model` / `--provider` flags, for a bare `pantheon` (or a
/// `--resume` / `--continue` / `--temporary` / `--profile` invocation).
/// There is no `chat` verb in Pantheon: the interactive session IS the bare
/// command, so these flags live on it. `--model` takes `provider/model` or a
/// bare model name; `--provider` on its own keeps the configured model under
/// that provider. Values are stripped from the argv so they never become a
/// prompt or a verb; a missing value is an error, not a silent default.
fn take_model_flags(
    words: &[String],
) -> Result<(crate::entry::ModelOverride, Vec<String>), String> {
    let mut out = crate::entry::ModelOverride::default();
    let mut explicit_provider: Option<String> = None;
    let mut rest = Vec::new();
    let mut i = 0;
    while i < words.len() {
        let word = &words[i];
        let (flag, inline) = match word.split_once('=') {
            Some((f, v)) if matches!(f, "--model" | "--provider") => (f, Some(v.to_string())),
            _ => (word.as_str(), None),
        };
        match flag {
            "--model" | "--provider" => {
                let value = match inline {
                    Some(v) => v,
                    None => {
                        i += 1;
                        match words.get(i) {
                            Some(v) if !v.starts_with('-') => v.clone(),
                            _ => return Err(format!("{flag} needs a value")),
                        }
                    }
                };
                if value.trim().is_empty() {
                    return Err(format!("{flag} needs a value"));
                }
                if flag == "--model" {
                    let split = crate::entry::ModelOverride::from_model_arg(&value);
                    if split.provider.is_some() {
                        out.provider = split.provider;
                    }
                    out.model = split.model;
                } else {
                    explicit_provider = Some(value.clone());
                    out.provider = Some(value);
                }
            }
            _ => rest.push(word.clone()),
        }
        i += 1;
    }
    // `--provider` wins over the provider part of `--model`, any order.
    if explicit_provider.is_some() {
        out.provider = explicit_provider;
    }
    Ok((out, rest))
}

/// Strip a `--in <dir>` / `--in=<dir>` flag from resume words. The dir is
/// the session's workspace: the ledger records no cwd per run, so `--in`
/// cannot filter sessions by directory, it only decides where the resumed
/// session runs. Latest is therefore the newest session overall.
fn strip_in_flag(words: &[String]) -> Result<(Option<PathBuf>, Vec<String>), String> {
    let mut dir = None;
    let mut rest = Vec::new();
    let mut i = 0;
    while i < words.len() {
        let word = &words[i];
        if word == "--in" {
            i += 1;
            let value = words
                .get(i)
                .filter(|v| !v.starts_with('-'))
                .ok_or_else(|| "--in needs a directory".to_string())?;
            dir = Some(PathBuf::from(value));
        } else if let Some(v) = word.strip_prefix("--in=") {
            if v.is_empty() {
                return Err("--in needs a directory".to_string());
            }
            dir = Some(PathBuf::from(v));
        } else {
            rest.push(word.clone());
        }
        i += 1;
    }
    Ok((dir, rest))
}

/// Resolve one `--resume` / `--continue` argument against the ledger: an
/// exact run id, the newest session for `latest`, or an exact title.
fn resolve_resume_arg(data_dir: &Path, arg: &str) -> Result<String, String> {
    let sup = Supervisor::open(data_dir.to_path_buf()).map_err(|e| format!("open runtime: {e}"))?;
    let rows = sup
        .ledger_list_runs(200)
        .map_err(|e| format!("list runs: {e}"))?;
    crate::entry::resolve_resume(&rows, arg)
}

/// Name for a `-w` worktree: unique per process, and a valid worktree name
/// (alphanumerics plus `-`, checked by the manager).
fn worktree_session_name() -> String {
    format!(
        "session-{}-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0),
        std::process::id()
    )
}

/// `pantheon -w`: open a session in a fresh isolated git worktree, reusing
/// the managed worktree code (`pantheon worktree create` / `enter`). The
/// worktree is left in place for review: `pantheon worktree remove <name>`
/// cleans it up. `-z "task"` runs that one task headlessly in the worktree
/// instead of opening an interactive session.
fn run_worktree(rest: &[String]) -> ! {
    let (model, rest) = match take_model_flags(rest) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("pantheon: {e}");
            std::process::exit(2);
        }
    };
    let mut task: Option<String> = None;
    let mut i = 0;
    while i < rest.len() {
        match rest[i].as_str() {
            "-z" => {
                i += 1;
                task = match rest.get(i) {
                    Some(v) if !v.starts_with('-') => Some(v.clone()),
                    _ => {
                        eprintln!("pantheon: -z needs a task");
                        std::process::exit(2);
                    }
                };
            }
            other => {
                eprintln!("pantheon: -w does not take {other:?}");
                eprintln!("pantheon: usage: pantheon -w [-z \"task\"] [--model PROVIDER/MODEL] [--provider NAME]");
                std::process::exit(2);
            }
        }
        i += 1;
    }
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let manager = match pantheon_exec::worktree::WorktreeManager::new(&cwd, data_dir()) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("pantheon: worktree: {e}");
            std::process::exit(1);
        }
    };
    let name = worktree_session_name();
    let wt = match manager.create(&name, None, None) {
        Ok(w) => w,
        Err(e) => {
            eprintln!("pantheon: worktree: create failed: {e}");
            std::process::exit(1);
        }
    };
    println!("created {}", wt.path.display());
    if let Some(b) = &wt.branch {
        println!("branch  {b}");
    }
    println!("remove with: pantheon worktree remove {name}");
    let exe = match std::env::current_exe() {
        Ok(e) => e,
        Err(e) => {
            eprintln!("pantheon: worktree: locate current executable: {e}");
            std::process::exit(1);
        }
    };
    let mut cmd = std::process::Command::new(exe);
    cmd.current_dir(&wt.path);
    if let Some(task) = task {
        cmd.args(["run", "--say", &task]);
    }
    if let (Some(p), Some(m)) = (&model.provider, &model.model) {
        cmd.args(["--model", &format!("{p}/{m}")]);
    } else if let Some(m) = &model.model {
        cmd.args(["--model", m]);
    } else if let Some(p) = &model.provider {
        cmd.args(["--provider", p]);
    }
    println!("entering {}", wt.path.display());
    match cmd.status() {
        Ok(status) => std::process::exit(status.code().unwrap_or(1)),
        Err(e) => {
            eprintln!("pantheon: worktree: launch session: {e}");
            std::process::exit(1);
        }
    }
}

/// Tiny Levenshtein distance over chars (verbs are ASCII; no new deps).
fn levenshtein(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    if a.is_empty() {
        return b.len();
    }
    if b.is_empty() {
        return a.len();
    }
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0; b.len() + 1];
    for (i, &ca) in a.iter().enumerate() {
        cur[0] = i + 1;
        for (j, &cb) in b.iter().enumerate() {
            let sub = prev[j] + usize::from(ca != cb);
            cur[j + 1] = (prev[j + 1] + 1).min(cur[j] + 1).min(sub);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

/// Guard for verbs that take a positional argument (`audit <run_id>`,
/// `runs [<run_id>]`): a `--*` token is never taken as the positional value, so
/// `doctor --ping` doesn't run the plugin doctor on a directory named "--ping".
/// `--help`/`-h` prints the verb help and exits 0; any other flag-like token not
/// in `allowed_flags` is a usage error (exit 2).
fn reject_flag_positional(
    verb: &str,
    args: &[String],
    index: usize,
    allowed_flags: &[&str],
    help: fn(),
) {
    match args.get(index).map(String::as_str) {
        Some("--help") | Some("-h") => {
            help();
            std::process::exit(0);
        }
        Some(a) if a.starts_with('-') && !allowed_flags.contains(&a) => {
            eprintln!("{verb}: unexpected flag {a:?} in a positional slot");
            help();
            std::process::exit(2);
        }
        _ => {}
    }
}

fn audit_help() {
    eprintln!("usage: pantheon audit <run_id> [OUT.jsonl]");
    eprintln!("  sequence-validated JSONL trajectory for one run;");
    // The implementation writes `<run_id>.jsonl` when OUT is omitted, never
    // stdout.
    eprintln!("  writes OUT.jsonl when given, <run_id>.jsonl otherwise");
}

/// Pure parse for `pantheon memory recall [--ns <name>] <query...>`: returns
/// `(namespaces, query)`. `args` is the full argv; args[2] is the literal verb
/// "recall". Pure so the indexing stays testable.
fn parse_memory_recall(args: &[String], default_namespace: &str) -> (Vec<String>, String) {
    if args.get(3).map(String::as_str) == Some("--ns") {
        let ns = args.get(4).cloned().unwrap_or_else(|| "*".to_string());
        (
            vec![ns],
            args.get(5..).map(|a| a.join(" ")).unwrap_or_default(),
        )
    } else {
        (vec![default_namespace.to_string()], args[3..].join(" "))
    }
}

/// Pure parse for `pantheon runs [--metrics|-m] [<run_id>]`: the first
/// non-flag positional is the run id, wherever the flag sits, so
/// `runs --metrics <id>` no longer folds metrics for a run literally
/// named "--metrics" (all zeros, exit 0).
fn parse_runs_metrics_id(args: &[String]) -> Option<String> {
    args.iter().skip(2).find(|a| !a.starts_with('-')).cloned()
}

fn runs_help() {
    eprintln!("usage: pantheon runs [--metrics] [--json] [<run_id>]");
    eprintln!("  no run id: list runs and their status");
    eprintln!("  <run_id>:  full event trace for one run");
    eprintln!("  --metrics: one-line counts folded from the ledger");
    eprintln!("  --json:    the list as JSON on stdout, nothing else");
}

/// Closest known verbs to `unknown`, nearest first (up to `max_n`).
/// Only candidates within edit distance 3 are returned.
fn suggest_verbs(unknown: &str, max_n: usize) -> Vec<&'static str> {
    let mut scored: Vec<(usize, &'static str)> = PUBLIC_VERBS
        .iter()
        .map(|&v| (levenshtein(unknown, v), v))
        .collect();
    scored.sort_by(|x, y| x.0.cmp(&y.0).then(x.1.cmp(y.1)));
    scored
        .into_iter()
        .filter(|(d, _)| *d <= 3)
        .take(max_n)
        .map(|(_, v)| v)
        .collect()
}

fn reject_unknown_verb(unknown: &str) -> ! {
    eprintln!("pantheon: unknown verb '{unknown}'");
    let suggestions = suggest_verbs(unknown, 3);
    if !suggestions.is_empty() {
        let list = suggestions
            .iter()
            .map(|s| format!("'{s}'"))
            .collect::<Vec<_>>()
            .join(", ");
        eprintln!("did you mean {list}?");
    }
    // Canonical surface; hidden legacy aliases are intentionally omitted.
    eprint!("{}", usage());
    std::process::exit(2);
}

fn load_mgr() -> ExtensionManager {
    // Operator-direct CLI path: there is no capability policy here (the
    // operator typing at their own terminal is the authorization), so
    // spawns are un-gated by policy - but the approval store IS still
    // checked at load and again immediately before every spawn
    // (`verify_hook_spawn`). Documented exception, not an oversight:
    // production sessions always attach the session policy instead.
    let dd = data_dir();
    let mut m = ExtensionManager::new(RunnerConfig::default())
        .with_data_dir(dd.clone())
        .with_project_root(std::env::current_dir().unwrap_or_else(|_| dd.clone()));
    let d = ext_dir();
    if d.exists() {
        // Report a failed load. Swallowing it made a broken plugin directory
        // look identical to an empty one, so `pantheon extensions` cheerfully
        // reported "no extensions loaded" while the user's plugins were
        // sitting right there, broken.
        if let Err(e) = m.load_dir(&d) {
            eprintln!(
                "warning: could not load extensions from {}: {e}",
                d.display()
            );
        }
        for err in m.load_errors() {
            eprintln!("warning: {err}");
        }
        for conflict in m.conflicts() {
            eprintln!("warning: {conflict}");
        }
    }
    m
}

/// Persisted seen-(plugin, hook, session) set so `hook` CLI invocations
/// (fresh process per call) still honor once-per-session. Daemon/API path
/// uses the in-memory set; CLI path merges file state then writes back.
fn seen_file() -> PathBuf {
    data_dir().join("hook_seen.json")
}

fn read_seen() -> HashSet<(String, String, String)> {
    let mut out = HashSet::new();
    let Ok(text) = std::fs::read_to_string(seen_file()) else {
        return out;
    };
    if let Ok(arr) = serde_json::from_str::<Vec<Vec<String>>>(&text) {
        for row in arr {
            if row.len() == 3 {
                out.insert((row[0].clone(), row[1].clone(), row[2].clone()));
            }
        }
    }
    out
}

fn write_seen(keys: &HashSet<(String, String, String)>) {
    let mut arr: Vec<Vec<String>> = keys
        .iter()
        .map(|(a, b, c)| vec![a.clone(), b.clone(), c.clone()])
        .collect();
    arr.sort();
    if let Some(parent) = seen_file().parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(text) = serde_json::to_string(&arr) {
        let _ = std::fs::write(seen_file(), text);
    }
}

/// CLI hook fire, routed by hook class. Calling only `mgr.fire` for every hook
/// meant a gate hook's deny had no effect and an unwired hook fired live while
/// `pantheon doctor` said its handler would not run.
/// - Unwired hooks are refused (same as `compat::map_hook`).
/// - Gate hooks go through `fire_gate` and report deny/allow.
/// - Transform hooks have no CLI payload, so they error instead of doing nothing.
/// - Context and observer hooks use the context path.
///
/// Returns `Err` for refused hooks so the caller can exit non-zero.
fn cli_fire(hook: Hook, session: &str, platform: &str) -> Result<Option<String>, String> {
    if !hook.is_wired() {
        return Err(format!(
            "hook '{}' is not wired in this runtime and will not run (see `pantheon doctor`)",
            hook.name()
        ));
    }
    let mgr = load_mgr();
    mgr.preseed_seen(read_seen());
    let out = match hook.class() {
        pantheon_extensions::HookClass::Gate => {
            match mgr.fire_gate(hook, session, platform, Default::default()) {
                pantheon_extensions::GateDecision::Allow => Some("(allowed)".to_string()),
                pantheon_extensions::GateDecision::Deny { reason, plugin } => {
                    return Err(format!("denied by extension '{plugin}': {reason}"));
                }
            }
        }
        pantheon_extensions::HookClass::Transform => {
            return Err(format!(
                "hook '{}' is a transform hook and needs a payload; it cannot be fired from the CLI (use a live tool call)",
                hook.name()
            ));
        }
        _ => mgr.fire(hook, session, platform, Default::default()),
    };
    write_seen(&mgr.seen_snapshot());
    Ok(out)
}

fn memory_file() -> PathBuf {
    std::env::var_os("PANTHEON_MEMORY_FILE")
        .map(PathBuf::from)
        .unwrap_or_else(|| data_dir().join("MEMORY.md"))
}

fn open_memory() -> MemoryStore {
    let db = data_dir().join("memory.db");
    let fresh = !db.exists();
    let store = MemoryStore::open(&db).unwrap_or_else(|e| {
        eprintln!("open memory: {e}");
        std::process::exit(1);
    });
    // A Markdown-native install has no database yet. Importing MEMORY.md
    // once, as the database is created, keeps the agent records these
    // verbs are about to read and rewrite.
    if fresh {
        let md = memory_file();
        if md.exists() {
            let policy = pantheon_api::capability::Policy::default()
                .allow(pantheon_api::capability::Capability::MemoryRead)
                .allow(pantheon_api::capability::Capability::MemoryWrite);
            let _ = pantheon_memory::markdown::import_agent(&store, &policy, "anonymous", &md);
        }
    }
    store
}

fn memory_help() {
    eprintln!(
        "usage: pantheon memory <import|export|list|recall|put|confirm|sync|backend|vault> ..."
    );
    eprintln!("  import [FILE]       import MEMORY.md into native memory");
    eprintln!("  export [FILE]       export native agent memory to MEMORY.md");
    eprintln!("  sync [FILE]         reconcile MEMORY.md and the native store");
    eprintln!("  list                show every memory in the agent namespace");
    eprintln!("  recall QUERY        search native memory");
    eprintln!("  put KEY VALUE       store an agent memory (explicit write)");
    eprintln!("  backend list        show registered memory backends");
    eprintln!("  backend select NAME [k=v] choose the active backend");
    eprintln!("  backend scaffold NAME [http|stdio]  create a custom plugin manifest");
    eprintln!("  vault search QUERY  search notes/archives in Obsidian vault");
    eprintln!("  vault read PATH     read document from Obsidian vault");
    eprintln!("  vault list [CAT]    list files in Obsidian vault");
}

/// Resolve the `run --say` message (A-10): turn text must not travel via
/// argv, where it is visible in process listings (`ps`). Two stdin paths:
///
/// - `--say -`: the message is read from stdin instead of argv.
/// - `PANTHEON_SAY_STDIN=1` with no `--say` at all: same, for callers that
///   cannot pass the flag (e.g. the dashboard spawner).
///
/// A `--say` value other than `-` is returned unchanged. Empty stdin is an
/// error: silently running with no message would seed a confusing turn.
fn resolve_say_stdin(say: Option<String>) -> Option<String> {
    let from_stdin = match &say {
        Some(s) if s == "-" => true,
        None => matches!(
            std::env::var("PANTHEON_SAY_STDIN").as_deref(),
            Ok("1") | Ok("true")
        ),
        _ => false,
    };
    if !from_stdin {
        return say;
    }
    use std::io::Read;
    let mut buf = String::new();
    if let Err(e) = std::io::stdin().read_to_string(&mut buf) {
        eprintln!("run: could not read the message from stdin: {e}");
        std::process::exit(1);
    }
    let text = buf.trim_end_matches(['\r', '\n']).to_string();
    if text.is_empty() {
        eprintln!("run: stdin was empty; nothing to say");
        std::process::exit(2);
    }
    Some(text)
}

/// Delivered and synthetic `run` flags are disjoint. --tool/--fail/--ext seed
/// synthetic ledger events and mean nothing on a real turn, while
/// --resume/--mode/--agent/--verdict-tool only shape a delivered turn. A
/// mismatch is an error rather than silently ignored. Pure so the exit-2 cases
/// stay testable without spawning a process.
#[allow(clippy::too_many_arguments)]
/// Reject flag combinations that would do something other than what was asked:
/// `--resume` with no id, and `--no-resume` outside the approval path.
fn check_run_flag_mix(
    has_id: bool,
    resume: bool,
    no_resume: bool,
    grant_deny: bool,
    synthetic: bool,
) -> Result<(), String> {
    if resume && !has_id {
        return Err(
            "run: --resume needs --taskID <id> - it continues an existing run; without an id this would start a new one"
                .to_string(),
        );
    }
    if resume && synthetic {
        return Err(
            "run: --resume drives a real turn; --synthetic only writes ledger events - drop one"
                .to_string(),
        );
    }
    if no_resume && !grant_deny {
        return Err(
            "run: --no-resume only applies to --grant/--deny (settle the approval without continuing the run)"
                .to_string(),
        );
    }
    Ok(())
}

/// Write ledger events without calling a model: the deterministic path the
/// eval harness and recovery tests depend on. It does not execute the tool
/// named by `--tool` and does not answer a prompt.
fn run_synthetic(
    id: &Option<String>,
    say: &Option<String>,
    tool: Option<String>,
    fail: Option<String>,
    output_format: OutputFormat,
) {
    if say.is_none() && tool.is_none() && fail.is_none() {
        eprintln!("run: --synthetic needs --say, --tool, or --fail to have something to record");
        std::process::exit(2);
    }
    let sup = match Supervisor::open(data_dir()) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("open runtime: {e}");
            std::process::exit(1);
        }
    };
    let run_id = id.clone().unwrap_or_else(pantheon_runtime::new_run_id);
    let recovered = sup.start_run(&run_id).unwrap_or_else(|e| {
        eprintln!("start: {e}");
        std::process::exit(1);
    });
    if recovered && output_format != OutputFormat::Json {
        println!("(recovered unfinished run {run_id})");
    }
    if let Some(t) = tool {
        // Started and completed, so the run does not end with a dangling
        // call id. An unfinished call makes the next resume treat the run
        // as interrupted and re-drive it.
        let prov = pantheon_api::provenance::Provenance::system("cli");
        sup.emit(pantheon_api::events::Event::ToolStarted {
            run_id: run_id.clone(),
            call_id: "cli".into(),
            tool: t.clone(),
            args: String::new(),
            provenance: prov.clone(),
        })
        .unwrap_or_else(|e| die(&format!("ledger: {e}")));
        sup.emit(pantheon_api::events::Event::ToolCompleted {
            run_id: run_id.clone(),
            call_id: "cli".into(),
            tool: t,
            provenance: prov,
        })
        .unwrap_or_else(|e| die(&format!("ledger: {e}")));
    }
    if let Some(s) = say {
        sup.emit(pantheon_api::events::Event::RunProgress {
            run_id: run_id.clone(),
            detail: s.clone(),
        })
        .unwrap_or_else(|e| die(&format!("ledger: {e}")));
    }
    let failed = fail.is_some();
    if let Some(code) = fail {
        sup.fail(&run_id, &code)
            .unwrap_or_else(|e| die(&format!("ledger: {e}")));
    } else {
        sup.complete(&run_id)
            .unwrap_or_else(|e| die(&format!("ledger: {e}")));
    }
    match output_format {
        OutputFormat::Json => print_json(
            "run",
            &serde_json::json!({
                "run_id": run_id,
                "status": if failed { "failed" } else { "answered" },
                "answer": say.clone().unwrap_or_default(),
                "synthetic": true,
            }),
        ),
        _ => println!("{run_id}"),
    }
}

/// How `pantheon run` reports a real turn's result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OutputFormat {
    /// Assistant text, then the run id (the historical default).
    Text,
    /// One JSON object with the run id, status, and answer.
    Json,
    /// Only the assistant text; nothing else goes to stdout. This is the
    /// shape a script or a pipe wants - no run id, no status line.
    Plain,
}

impl OutputFormat {
    fn parse(s: &str) -> Option<Self> {
        match s {
            "text" => Some(Self::Text),
            "json" => Some(Self::Json),
            "plain" => Some(Self::Plain),
            _ => None,
        }
    }
}

/// Parsed `pantheon run` flags. Extracted so the flag surface is unit-testable: a
/// swallowed or mistyped flag is an error, not a `_ => {}` fallthrough.
struct RunArgs {
    id: Option<String>,
    say: Option<String>,
    verdict_tool: bool,
    grant_scope: Option<String>,
    deny_scope: Option<String>,
    /// How far an out-of-band `--grant` reaches. `session` is answered in the
    /// app (the card owns a live session); here it is `once` or `always`.
    grant_choice: Option<pantheon_api::approval::InvocationChoice>,
    deliver: Option<String>,
    agent_profile: Option<String>,
    /// Resume a parked run with an empty turn (no --say needed).
    resume: bool,
    /// Resolve a run parked by crash recovery (`--resume-recovered`) or
    /// discard it (`--discard-recovered`). Out-of-band like --grant/--deny:
    /// they settle the park and return, never starting a turn.
    resume_recovered: bool,
    discard_recovered: bool,
    /// Ledger run mode the turn runs in (`plan`|`build`).
    mode: Option<pantheon_api::mode::AgentMode>,
    no_resume: bool,
    /// `--print`: real turn, answer only.
    print: bool,
    output_format: OutputFormat,
    /// `--synthetic`: write ledger events without calling a model. The
    /// deterministic path the eval harness and recovery tests use; never
    /// the default, because a caller asking for an answer must get an
    /// answer rather than an event trace.
    synthetic: bool,
    /// Synthetic-only: record a `ToolStarted`/`ToolCompleted` pair.
    tool: Option<String>,
    /// Synthetic-only: end the run with this failure code.
    fail: Option<String>,
    /// `--help`/`-h`: print run usage and exit 0 at the call site.
    help: bool,
    /// `--model PROVIDER/MODEL` / `--provider NAME`: this run only, the
    /// saved default is untouched.
    model: crate::entry::ModelOverride,
}

/// Parse `pantheon run` argv (argv[1] is `run`). Unknown `--*` flags
/// are an error (exit 2 at the call site), never swallowed: a typo
/// like `--resum` must not silently become a different run.
fn parse_run_args(args: &[String]) -> Result<RunArgs, String> {
    let mut out = RunArgs {
        id: None,
        say: None,
        verdict_tool: false,
        grant_scope: None,
        deny_scope: None,
        grant_choice: None,
        deliver: None,
        agent_profile: None,
        resume: false,
        resume_recovered: false,
        discard_recovered: false,
        mode: None,
        no_resume: false,
        print: false,
        output_format: OutputFormat::Text,
        synthetic: false,
        tool: None,
        fail: None,
        help: false,
        model: crate::entry::ModelOverride::default(),
    };
    let mut explicit_provider: Option<String> = None;
    let mut i = 2;
    while i < args.len() {
        let take_value = |i: &mut usize| -> Option<String> {
            *i += 1;
            if *i < args.len() {
                Some(args[*i].clone())
            } else {
                None
            }
        };
        match args[i].as_str() {
            "--help" | "-h" => out.help = true,
            "--model" => {
                let v = take_value(&mut i).ok_or_else(|| "--model needs a value".to_string())?;
                let split = crate::entry::ModelOverride::from_model_arg(&v);
                if split.provider.is_some() {
                    out.model.provider = split.provider;
                }
                out.model.model = split.model;
            }
            "--provider" => {
                let v = take_value(&mut i).ok_or_else(|| "--provider needs a value".to_string())?;
                explicit_provider = Some(v.clone());
                out.model.provider = Some(v);
            }
            // `--taskID` is the documented name; `--id` stays as an
            // alias because eval/run.py and muscle memory use it.
            "--taskID" | "--id" => out.id = take_value(&mut i),
            "--deliver" => out.deliver = take_value(&mut i),
            "--grant" => out.grant_scope = take_value(&mut i),
            "--grant-choice" => {
                let v = take_value(&mut i)
                    .ok_or_else(|| "--grant-choice needs once or always".to_string())?;
                match pantheon_api::approval::InvocationChoice::parse(&v) {
                    Some(c) => out.grant_choice = Some(c),
                    None => {
                        return Err(format!(
                            "--grant-choice: unknown choice {v:?} (once|always)"
                        ))
                    }
                }
            }
            "--deny" => out.deny_scope = take_value(&mut i),
            "--say" => out.say = take_value(&mut i),
            "--synthetic" => out.synthetic = true,
            // These two only make sense against the synthetic writer, so
            // they select it rather than demanding a second flag.
            "--tool" => {
                out.synthetic = true;
                out.tool = take_value(&mut i);
            }
            "--fail" => {
                out.synthetic = true;
                out.fail = take_value(&mut i);
            }
            "--verdict-tool" => out.verdict_tool = true,
            "--print" | "-p" => out.print = true,
            "--output-format" => match take_value(&mut i) {
                Some(v) => match OutputFormat::parse(&v) {
                    Some(f) => out.output_format = f,
                    None => {
                        return Err(format!(
                            "run: unknown --output-format {v:?} (want text, json, or plain)"
                        ));
                    }
                },
                None => {
                    return Err(
                        "run: --output-format needs a value (text, json, or plain)".to_string()
                    )
                }
            },
            "--agent" => out.agent_profile = take_value(&mut i),
            "--resume" => out.resume = true,
            "--resume-recovered" => out.resume_recovered = true,
            "--discard-recovered" => out.discard_recovered = true,
            "--no-resume" => out.no_resume = true,
            "--mode" => match take_value(&mut i) {
                Some(v) => match pantheon_api::mode::AgentMode::parse(&v) {
                    Some(m) => out.mode = Some(m),
                    None => {
                        return Err(format!(
                            "run: unknown --mode {v:?} (want \"plan\" or \"build\")"
                        ));
                    }
                },
                None => return Err("run: --mode needs a value (\"plan\" or \"build\")".to_string()),
            },
            other if other.starts_with('-') => {
                return Err(format!(
                    "run: unknown flag {other:?} (see `pantheon run --help`)"
                ));
            }
            // A stray positional is an error too: it isn't a documented `run`
            // argument.
            other => return Err(format!("run: unexpected argument {other:?}")),
        }
        i += 1;
    }
    if explicit_provider.is_some() {
        out.model.provider = explicit_provider;
    }
    Ok(out)
}

/// `pantheon://session/<id>` (also `pantheon://runs/<id>`): the session
/// deep link phones and other clients hand back to this binary.
pub fn parse_session_link(text: &str) -> Option<String> {
    let rest = text.strip_prefix("pantheon://")?;
    let (kind, id) = rest.split_once('/')?;
    if !matches!(kind, "session" | "sessions" | "run" | "runs") {
        return None;
    }
    let id = id.trim_end_matches('/').split(['?', '#']).next()?;
    (!id.is_empty() && !id.contains('/')).then(|| id.to_string())
}

/// `pantheon token create|list|revoke`: named access tokens for phones.
/// Only the hash is stored; the token prints once at creation.
fn cmd_token(args: &[String]) {
    use pantheon_gateway::http::access_tokens;
    let dir = data_dir();
    match args.first().map(String::as_str) {
        Some("create") => {
            let name = args.get(1).map(String::as_str).unwrap_or("device");
            match access_tokens::create(&dir, name) {
                Ok((record, plain)) => {
                    println!("{plain}");
                    eprintln!(
                        "token {} ({}) created. Paste it into the app; it will not be shown again.",
                        record.id, record.name
                    );
                }
                Err(e) => {
                    eprintln!("token create: {e}");
                    std::process::exit(1);
                }
            }
        }
        Some("list") => {
            let tokens = access_tokens::list(&dir);
            if tokens.is_empty() {
                println!("no access tokens - `pantheon token create [name]` makes one");
            }
            for t in tokens {
                println!("{}  {}  created {}", t.id, t.name, t.created_unix);
            }
        }
        Some("revoke") => match args.get(1) {
            Some(id) => match access_tokens::revoke(&dir, id) {
                Ok(true) => println!("revoked {id}"),
                Ok(false) => {
                    eprintln!("token revoke: no token with id or name {id:?}");
                    std::process::exit(1);
                }
                Err(e) => {
                    eprintln!("token revoke: {e}");
                    std::process::exit(1);
                }
            },
            None => {
                eprintln!("usage: pantheon token revoke <id|name>");
                std::process::exit(2);
            }
        },
        _ => {
            eprintln!("usage: pantheon token create [name] | list | revoke <id|name>");
            std::process::exit(2);
        }
    }
}

pub fn run() {
    let args: Vec<String> = std::env::args().collect();
    // Canonical namespaces are rewritten to the legacy argv shape before
    // any command implementation sees them. Help and bad subcommands exit
    // here, before config/secret initialization has side effects.
    let args = match crate::cli_surface::normalize(&args) {
        Invocation::Command(args) => args,
        Invocation::Help(help) => {
            print!("{help}");
            return;
        }
        Invocation::Unknown { group, sub } => {
            eprintln!("pantheon: unknown {group} subcommand '{sub}'");
            if let Some(help) = crate::cli_surface::group_help(group) {
                eprint!("{help}");
            }
            std::process::exit(2);
        }
    };
    // The pantheon folder's own key store: `<data_dir>/.env` fills in any
    // process env var that is not already set (exports always win).
    // Custom endpoints from config are registered before any verb runs.
    crate::config::init_env_and_catalog(&data_dir());
    // A temporary chat is a whole-process mode: no on-disk ledger, no
    // memory backend. Decide that before the logger is pointed at the data
    // dir, or the first turn still writes `<data_dir>/logs/agent.log`.
    // `-w` first: it creates a worktree and re-execs, so nothing below runs
    // in the original checkout.
    if args.get(1).map(String::as_str) == Some("-w") {
        run_worktree(&args[2..]);
    }
    // `--model` / `--provider` are top-level flags on a bare or flag-led
    // invocation (there is no `chat` verb); strip them here so they never
    // become a prompt, a verb, or a `--temporary` error. Verb invocations
    // (`pantheon run ...`) keep their own parsers and are untouched.
    let mut args = args;
    let mut model = crate::entry::ModelOverride::default();
    if args.len() < 2 || args[1].starts_with('-') {
        match take_model_flags(&args[1..]) {
            Ok((m, rest)) => {
                model = m;
                args = std::iter::once(args[0].clone()).chain(rest).collect();
            }
            Err(e) => {
                eprintln!("pantheon: {e}");
                std::process::exit(2);
            }
        }
    }
    let temporary = temporary_args(&args);
    // Point the logger at the data dir before any verb runs, so a failure in
    // setup is already recorded by the time anyone goes looking. Level comes
    // from PANTHEON_LOG_LEVEL and defaults to INFO, because a DEBUG default
    // would fill the disk with records nobody reads. Temporary chats skip
    // this entirely: their promise is that no durable trace is written.
    if !matches!(&temporary, Ok(TemporaryArgs::Start { .. })) {
        let level = std::env::var("PANTHEON_LOG_LEVEL")
            .ok()
            .and_then(|v| pantheon_api::logging::Level::parse(&v))
            .unwrap_or(pantheon_api::logging::Level::Info);
        pantheon_api::logging::init(&data_dir(), level);
    }
    if args.len() < 2 {
        // The TUI is the terminal interface. There is no second interactive
        // surface and no line-based fallback: if this cannot open, it says so
        // and exits, rather than silently becoming a different program.
        if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
            eprintln!("pantheon: the terminal interface needs a terminal on stdin and stdout.");
            eprintln!("pantheon: for a non-interactive turn use:");
            eprintln!("pantheon:   pantheon run --taskID <id> --say \"text\"");
            eprintln!("pantheon:   pantheon run --taskID <id> --say \"text\" --deliver telegram");
            std::process::exit(1);
        }
        crate::entry::run(model);
        return;
    }
    // A temporary chat is a whole-process mode: no on-disk ledger, no
    // memory backend. It must be decided before any session is constructed.
    // Parse the whole argv, not just argv[1], so `--profile` cannot smuggle
    // a durable session past the flag.
    match temporary {
        Ok(TemporaryArgs::Start { prompt, profile }) => {
            crate::entry::run_temporary(prompt, profile, model);
            return;
        }
        Ok(TemporaryArgs::Absent) => {}
        Err(message) => {
            eprintln!("pantheon: {message}");
            eprintln!("pantheon: for a temporary chat use `pantheon --temporary [prompt]`.");
            std::process::exit(2);
        }
    }
    // `--continue` (also `-c`): resume the newest session. `--resume` takes
    // a run id, an exact title, or `latest`; `--in <dir>` only decides where
    // the resumed session runs, the ledger records no cwd per run. Remaining
    // argv words form an optional continuation message.
    if args.len() >= 2 && matches!(args[1].as_str(), "--continue" | "-c") {
        let (in_dir, rest) = match strip_in_flag(&args[2..]) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("pantheon: {e}");
                std::process::exit(2);
            }
        };
        let prompt = (!rest.is_empty()).then(|| rest.join(" "));
        if let Some(dir) = in_dir {
            let dir = dir.canonicalize().unwrap_or(dir);
            if let Err(e) = std::env::set_current_dir(&dir) {
                eprintln!("pantheon: --in {}: {e}", dir.display());
                std::process::exit(1);
            }
        }
        let resume_id = match resolve_resume_arg(&data_dir(), "latest") {
            Ok(id) => id,
            Err(e) => {
                eprintln!("pantheon: --continue: {e}");
                std::process::exit(1);
            }
        };
        crate::entry::run_with_resume_and_prompt(Some(resume_id), prompt, model);
        return;
    }
    // `-r` is the short form of `--resume`. Remaining argv words form an
    // optional continuation message, allowing a quoted string or shell words.
    if args.len() >= 2 && matches!(args[1].as_str(), "--resume" | "-r") {
        let (in_dir, rest) = match strip_in_flag(&args[2..]) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("pantheon: {e}");
                std::process::exit(2);
            }
        };
        if let Some(dir) = in_dir {
            let dir = dir.canonicalize().unwrap_or(dir);
            if let Err(e) = std::env::set_current_dir(&dir) {
                eprintln!("pantheon: --in {}: {e}", dir.display());
                std::process::exit(1);
            }
        }
        let (resume_id, prompt) = match rest.first() {
            None => (None, None),
            Some(arg) => {
                let resume_id = match resolve_resume_arg(&data_dir(), arg) {
                    Ok(id) => Some(id),
                    Err(e) => {
                        eprintln!("pantheon: --resume: {e}");
                        std::process::exit(1);
                    }
                };
                let prompt = if rest.len() > 1 {
                    Some(rest[1..].join(" "))
                } else {
                    None
                };
                (resume_id, prompt)
            }
        };
        crate::entry::run_with_resume_and_prompt(resume_id, prompt, model);
        return;
    }
    // `pantheon --profile <name>` (also `-p`, `--agent <name>`): open the
    // TUI as the named agent profile instead of the configured default.
    if args.len() >= 3 && matches!(args[1].as_str(), "--profile" | "-p" | "--agent") {
        crate::entry::run_with_profile(&args[2], model);
        return;
    }
    // A deep link handed straight to the binary: `pantheon pantheon://session/<id>`
    if let Some(id) = parse_session_link(&args[1]) {
        let prompt = (args.len() > 2).then(|| args[2..].join(" "));
        crate::entry::run_with_resume_and_prompt(Some(id), prompt, model);
        return;
    }
    match args[1].as_str() {
        "token" => cmd_token(&args[2..]),
        "link" => match args.get(2).map(String::as_str) {
            Some(id) if !id.starts_with('-') => {
                println!("pantheon://session/{id}");
            }
            _ => {
                eprintln!("usage: pantheon link <session-id>");
                eprintln!("  prints the pantheon:// deep link for that session");
                std::process::exit(2);
            }
        },
        "open" => match args.get(2).and_then(|a| parse_session_link(a)) {
            Some(id) => {
                let prompt = (args.len() > 3).then(|| args[3..].join(" "));
                crate::entry::run_with_resume_and_prompt(Some(id), prompt, model);
            }
            None => {
                eprintln!("usage: pantheon open pantheon://session/<id> [message]");
                std::process::exit(2);
            }
        },
        "memory" => {
            if args.len() < 3 {
                memory_help();
                std::process::exit(2);
            }
            let store = open_memory();
            let namespace =
                std::env::var("PANTHEON_MEMORY_NAMESPACE").unwrap_or_else(|_| "anonymous".into());
            match args[2].as_str() {
                "import" => {
                    let path = args.get(3).map(PathBuf::from).unwrap_or_else(memory_file);
                    let n = markdown::import_agent(&store, &Policy::baseline(), &namespace, &path)
                        .unwrap_or_else(|e| {
                            eprintln!("memory import: {e}");
                            std::process::exit(1);
                        });
                    println!("imported {n} memories from {}", path.display());
                }
                "export" => {
                    let path = args.get(3).map(PathBuf::from).unwrap_or_else(memory_file);
                    markdown::export_agent(&store, &namespace, &path).unwrap_or_else(|e| {
                        eprintln!("memory export: {e}");
                        std::process::exit(1);
                    });
                    println!("exported agent memory to {}", path.display());
                }
                "sync" => {
                    let path = args.get(3).map(PathBuf::from).unwrap_or_else(memory_file);
                    let last_hash_path = path.with_extension("md.sync-hash");
                    let last_hash = std::fs::read_to_string(&last_hash_path).ok();
                    let policy = pantheon_api::capability::Policy::baseline();
                    if markdown::detect_conflict(&store, &namespace, &path, last_hash.as_deref())
                        .unwrap_or(None)
                        .is_some()
                    {
                        eprintln!(
                            "memory sync: conflict between file and store; resolve manually before syncing"
                        );
                        std::process::exit(2);
                    }
                    let report =
                        markdown::sync(&store, &policy, &namespace, &path, last_hash.as_deref())
                            .unwrap_or_else(|e| {
                                eprintln!("memory sync: {e}");
                                std::process::exit(1);
                            });
                    if let Err(e) = std::fs::write(&last_hash_path, &report.file_hash) {
                        eprintln!("memory sync: writing hash file failed: {e}");
                    }
                    if report.imported {
                        println!("imported MEMORY.md changes into the store");
                    }
                    if report.exported {
                        println!("wrote MEMORY.md from the store");
                    }
                    if !report.imported && !report.exported {
                        println!("already in sync");
                    }
                }
                "recall" => {
                    if args.len() < 4 {
                        memory_help();
                        std::process::exit(2);
                    }
                    let backend = pantheon_memory::open_selected(&data_dir()).unwrap_or_else(|e| {
                        eprintln!("memory recall: backend: {e}");
                        std::process::exit(1);
                    });
                    // Recalls the same namespace `put` writes to, so `memory put k v`
                    // then `memory recall k` finds it. The layout is
                    // `memory recall [--ns <name>] <query...>`: args[2] is always the
                    // literal verb, so `--ns` sits at args[3] and the query starts at
                    // args[4] (or args[3] without the flag). Reading args[2] as the
                    // flag/query joins "recall" into every query and sends `--ns`
                    // searches to the agent namespace.
                    //
                    // `--ns <name>` (or `--ns '*'`) is the explicit way to
                    // read another agent's memory. Nothing defaults to it.
                    let (namespaces, query) = parse_memory_recall(&args, &namespace);
                    let namespaces: Vec<&str> = namespaces.iter().map(String::as_str).collect();
                    let hits = pantheon_memory::recall_via(
                        backend.as_ref(),
                        &Policy::baseline(),
                        &namespaces,
                        &[
                            LayerKind::TaskSession,
                            LayerKind::Project,
                            LayerKind::Agent,
                            LayerKind::Global,
                        ],
                        &query,
                        20,
                    )
                    .unwrap_or_else(|e| {
                        eprintln!("memory recall: {e}");
                        std::process::exit(1);
                    });
                    for hit in hits {
                        println!(
                            "[{:?}] {} = {} ({})",
                            hit.record.layer,
                            hit.record.key,
                            hit.record.value,
                            hit.record.provenance.origin
                        );
                    }
                }
                // `recall` needs a query, so there was no way to see what
                // was stored. This lists the agent namespace directly.
                "list" => {
                    let backend = pantheon_memory::open_selected(&data_dir()).unwrap_or_else(|e| {
                        eprintln!("memory list: backend: {e}");
                        std::process::exit(1);
                    });
                    let rows = backend.list_agent(&namespace).unwrap_or_else(|e| {
                        eprintln!("memory list: {e}");
                        std::process::exit(1);
                    });
                    if rows.is_empty() {
                        println!("no memories in namespace {namespace}");
                    } else {
                        for (key, value) in &rows {
                            println!("{key} = {value}");
                        }
                        println!("({} in namespace {namespace})", rows.len());
                    }
                }
                "confirm" => {
                    if args.len() < 4 {
                        eprintln!("usage: pantheon memory confirm KEY");
                        std::process::exit(2);
                    }
                    let key = args[3].clone();
                    let backend = pantheon_memory::open_selected(&data_dir()).unwrap_or_else(|e| {
                        eprintln!("memory confirm: backend: {e}");
                        std::process::exit(1);
                    });
                    // Confirm targets the Agent layer: that is where `memory
                    // put` writes, so the roundtrip is symmetric. The
                    // default policy marks memory.confirm as approval-gated,
                    // and typing this command IS the user vouching.
                    let record = pantheon_memory::confirm_via(
                        backend.as_ref(),
                        &Policy::baseline(),
                        pantheon_memory::LayerKind::Agent,
                        &namespace,
                        &key,
                    )
                    .unwrap_or_else(|e| {
                        eprintln!("memory confirm: {e}");
                        std::process::exit(1);
                    });
                    println!("confirmed {} (memory tier)", record.key);
                }
                "put" => {
                    if args.len() < 5 {
                        memory_help();
                        std::process::exit(2);
                    }
                    let key = args[3].clone();
                    let value = args[4..].join(" ");
                    let backend = pantheon_memory::open_selected(&data_dir()).unwrap_or_else(|e| {
                        eprintln!("memory put: backend: {e}");
                        std::process::exit(1);
                    });
                    let record = pantheon_memory::write_via(
                        backend.as_ref(),
                        &Policy::baseline(),
                        Proposal {
                            layer: LayerKind::Agent,
                            namespace,
                            key,
                            value,
                            provenance: Provenance {
                                source: "cli".into(),
                                origin: "user".into(),
                                trust: pantheon_api::provenance::TrustTier::User,
                                recorded_at_ms: pantheon_api::logging::now_ms(),
                            },
                        },
                        4096,
                    )
                    .unwrap_or_else(|e| {
                        eprintln!("memory put: {e}");
                        std::process::exit(1);
                    });
                    println!("stored {}", record.key);
                }
                "vault" => {
                    let vault_dir =
                        pantheon_tools::vault_tools::VaultToolOptions::default().vault_dir;
                    let mut reg = pantheon_tools::tools::ToolRegistry::new();
                    pantheon_tools::vault_tools::register_vault_tools(
                        &mut reg,
                        pantheon_tools::vault_tools::VaultToolOptions { vault_dir },
                    );
                    // Same resolution order the agent loop uses, so
                    // `pantheon memory vault ...` obeys the policy the user
                    // configured rather than running ungated.
                    let vault_cfg = crate::config::Config::load_or_report(&data_dir());
                    let policy = crate::config_schema::policy_for_config(&vault_cfg);
                    match args.get(3).map(|s| s.as_str()) {
                        Some("search") => {
                            if args.len() < 5 {
                                eprintln!("usage: pantheon memory vault search <QUERY>");
                                std::process::exit(2);
                            }
                            let query = args[4..].join(" ");
                            let json_arg = serde_json::json!({ "query": query }).to_string();
                            // Gated: the vault tools read files, and an interactive `pantheon
                            // memory vault ...` must obey the same policy the agent loop enforces.
                            match reg.execute_gated(&policy, "vault_search", &json_arg) {
                                Ok(res) => println!("{res}"),
                                Err(e) => {
                                    eprintln!("vault search: {e}");
                                    std::process::exit(1);
                                }
                            }
                        }
                        Some("read") => {
                            if args.len() < 5 {
                                eprintln!("usage: pantheon memory vault read <PATH>");
                                std::process::exit(2);
                            }
                            let p = &args[4];
                            let json_arg = serde_json::json!({ "path": p }).to_string();
                            // Gated: the vault tools read files, and an interactive `pantheon
                            // memory vault ...` must obey the same policy the agent loop enforces.
                            match reg.execute_gated(&policy, "vault_read", &json_arg) {
                                Ok(res) => println!("{res}"),
                                Err(e) => {
                                    eprintln!("vault read: {e}");
                                    std::process::exit(1);
                                }
                            }
                        }
                        Some("list") => {
                            let cat = args.get(4).map(|s| s.as_str());
                            let json_arg = serde_json::json!({ "category": cat }).to_string();
                            // Gated: the vault tools read files, and an interactive `pantheon
                            // memory vault ...` must obey the same policy the agent loop enforces.
                            match reg.execute_gated(&policy, "vault_list", &json_arg) {
                                Ok(res) => println!("{res}"),
                                Err(e) => {
                                    eprintln!("vault list: {e}");
                                    std::process::exit(1);
                                }
                            }
                        }
                        _ => {
                            eprintln!("usage: pantheon memory vault <search|read|list> ...");
                            std::process::exit(2);
                        }
                    }
                }
                "backend" => {
                    let dd = data_dir();
                    let registry = pantheon_memory::BackendRegistry::with_plugins(&dd);
                    match args.get(3).map(|s| s.as_str()) {
                        Some("list") => {
                            let sel = load_backend_selection(&dd);
                            for b in registry.list() {
                                let mark = if sel.name == b.name { " *" } else { "" };
                                println!("{}{}\t{}", b.name, mark, b.label);
                            }
                        }
                        Some("select") => {
                            if args.len() < 5 {
                                eprintln!("memory backend select <NAME>");
                                eprintln!(
                                    "registered: {}",
                                    registry
                                        .list()
                                        .iter()
                                        .map(|b| b.name.as_str())
                                        .collect::<Vec<_>>()
                                        .join(", ")
                                );
                                std::process::exit(2);
                            }
                            let name = &args[4];
                            if !registry.contains(name) {
                                eprintln!("memory backend select: unknown backend '{name}'");
                                std::process::exit(1);
                            }
                            // Extra args are `k=v` options persisted with
                            // the selection (e.g. url=http://127.0.0.1:8016/v1).
                            let mut options = HashMap::new();
                            for kv in &args[5..] {
                                match kv.split_once('=') {
                                    Some((k, v)) if !k.is_empty() => {
                                        options.insert(k.to_string(), v.to_string());
                                    }
                                    _ => {
                                        eprintln!("memory backend select: expected k=v option, got '{kv}'");
                                        std::process::exit(2);
                                    }
                                }
                            }
                            let sel = BackendSelection {
                                name: name.clone(),
                                options,
                            };
                            save_backend_selection(&dd, &sel);
                            println!("active backend: {}", name);
                            println!(
                                "selection saved: {}",
                                dd.join("memory-backend.toml").display()
                            );
                            // Selection is not migration: each backend owns
                            // its own store, so the previous backend's
                            // memories stay with it until it is selected
                            // again. Saying so prevents "it lost my notes"
                            // as a bug report.
                            println!("existing memories stay with their backend; nothing is migrated - select it again to read them");
                        }
                        Some("scaffold") => {
                            let name = match args.get(4) {
                                Some(n) if !n.is_empty() => n.clone(),
                                _ => {
                                    eprintln!(
                                        "usage: pantheon memory backend scaffold NAME [http|stdio]"
                                    );
                                    std::process::exit(2);
                                }
                            };
                            let kind = args.get(5).map(|s| s.as_str()).unwrap_or("http");
                            if kind != "http" && kind != "stdio" {
                                eprintln!("memory backend scaffold: kind must be http or stdio");
                                std::process::exit(2);
                            }
                            let dir = dd.join("memory-plugins");
                            if let Err(e) = std::fs::create_dir_all(&dir) {
                                eprintln!("memory backend scaffold: {e}");
                                std::process::exit(1);
                            }
                            let path = dir.join(format!("{name}.toml"));
                            let template = if kind == "http" {
                                format!(
                                    r#"# Custom memory plugin: edit url/key, then select with
#   pantheon memory backend select {name}
name = "{name}"
label = "{name} memory service"
kind = "http"
url = "http://127.0.0.1:9000"
# key = "token"
# prefix = "/v1/memory"
"#
                                )
                            } else {
                                format!(
                                    r#"# Custom memory plugin (subprocess bridge). The command must
# read ONE JSON request line and write ONE JSON response line.
#   requests:  {{"op":"recall"|"write"|"list_agent"|"get"|"forget"|"confirm", ...}}
#   responses: {{"ok":true,...}} or {{"ok":false,"code":"...","cause":"..."}}
name = "{name}"
label = "{name} bridge"
kind = "stdio"
# kind=stdio makes pantheon spawn this command with your user privileges.
# allow_exec is the consent gate: without it the manifest is rejected and
# the backend never runs. Read the command below before you set it true.
allow_exec = false
command = "python3"
args = ["/absolute/path/to/{name}_bridge.py"]
timeout_ms = 5000
"#
                                )
                            };
                            // Operator-only permissions: the manifest
                            // carries a service key in plaintext
                            // (`key = "..."`), so the file is created
                            // 0600 in one step (same posture as .env) -
                            // no window as 0644, and a permission
                            // failure cannot follow the "scaffolded"
                            // line silently.
                            let written: std::io::Result<()> = {
                                #[cfg(unix)]
                                {
                                    use std::io::Write;
                                    use std::os::unix::fs::OpenOptionsExt;
                                    std::fs::OpenOptions::new()
                                        .write(true)
                                        .create(true)
                                        .truncate(true)
                                        .mode(0o600)
                                        .open(&path)
                                        .and_then(|mut f| f.write_all(template.as_bytes()))
                                }
                                #[cfg(not(unix))]
                                std::fs::write(&path, template)
                            };
                            if let Err(e) = written {
                                eprintln!("memory backend scaffold: {e}");
                                std::process::exit(1);
                            }
                            println!("scaffolded {}", path.display());
                            println!("edit it, then: pantheon memory backend select {name}");
                        }
                        _ => {
                            memory_help();
                            std::process::exit(2);
                        }
                    }
                }
                _ => {
                    memory_help();
                    std::process::exit(2);
                }
            }
        }
        "plugins" => {
            crate::plugins_verb::cmd_plugins(&args);
        }
        "run" => {
            let parsed = match parse_run_args(&args) {
                Ok(p) => p,
                Err(e) => {
                    eprintln!("{e}");
                    std::process::exit(2);
                }
            };
            if parsed.help {
                println!("usage: pantheon run [--say TEXT|--say -] [--id ID] [--agent PROFILE]");
                println!(
                    "                      [--mode plan|build] [--output-format text|json|plain]"
                );
                println!("       pantheon run --taskID <id> --resume [--mode plan|build]");
                println!("       pantheon run --taskID <id> --grant <scope> [--grant-choice once|always] | --deny <scope> [--no-resume]");
                println!(
                    "       pantheon run --taskID <id> --resume-recovered | --discard-recovered"
                );
                println!();
                println!("--say TEXT runs a real model turn and prints the answer. That is the");
                println!("default: no flag is needed to get a real answer.");
                println!("  --output-format text   answer, then the run id (default)");
                println!("  --output-format plain  answer only - for a pipe or a script");
                println!("  --output-format json   {{\"run_id\",\"status\",\"answer\"}}");
                println!("  --print / -p           shorthand for --output-format plain");
                println!("--taskID sets the run id (alias: --id), so a follow-up turn or a");
                println!("  --resume continues that conversation.");
                println!("--say - reads the message from stdin (never via argv, so it never");
                println!("  appears in process listings); PANTHEON_SAY_STDIN=1 does the same.");
                println!("--model PROVIDER/MODEL and --provider NAME pick the model for this");
                println!("  run only; the saved default is untouched.");
                println!("--deliver telegram|discord queues the answer in the gateway outbox");
                println!("  instead of printing it.");
                println!();
                println!("examples:");
                println!("  pantheon run --say 'fix the failing test'");
                println!(
                    "  pantheon run --say - < prompt.txt --output-format json | jq -r .answer"
                );
                println!("  pantheon run --say 'add a test' -p > patch-notes.md");
                println!("  pantheon run --taskID abc --say 'now run it'");
                return;
            }
            let id = parsed.id;
            let say = parsed.say;
            // Reviewer-only tool for staged teams: the dashboard's swarm
            // worker passes this to reviewer child runs (`--deliver
            // session`), registering the `verdict` tool on the turn so the
            // orchestrator can read a structured verdict.
            let verdict_tool = parsed.verdict_tool;
            // Approvals are normally answered inside the session that raised
            // them. These two flags are the out-of-band path: a run parked
            // from a script, a gateway message, or a second terminal. They
            // live on `run` rather than as top-level verbs so the verb list
            // stays short and the approval surface stays one place.
            let grant_scope = parsed.grant_scope;
            let deny_scope = parsed.deny_scope;
            // How far an out-of-band grant reaches: once (the default) or
            // always. A session answer belongs to the app's card.
            let grant_choice = parsed.grant_choice;
            // Where the run's output goes. `session` is the default and means
            // an ordinary in-process turn; the channel names hand the turn to
            // the gateway so the reply lands where the user is.
            let deliver = parsed.deliver;
            // Which agent profile this run belongs to. The dashboard's swarm
            // worker threads `--agent <profile>` so a swarm child executes
            // under its declared identity - and therefore attaches an
            // AgentRuntime, which is what registers the delegation and
            // agent-to-agent messaging tools. Without it the child is an
            // anonymous session with no mailbox.
            let agent_profile = parsed.agent_profile;
            let resume = parsed.resume;
            let mode = parsed.mode;
            let no_resume = parsed.no_resume;
            let output_format = if parsed.print {
                OutputFormat::Plain
            } else {
                parsed.output_format
            };
            // A-10: resolve the message before anything consumes it, so
            // `--say -` / PANTHEON_SAY_STDIN keep turn text out of argv.
            let say = resolve_say_stdin(say);
            // Out-of-band approval: settle a parked scope, then continue the
            // run unless the caller opted out. The supervisor is scoped so
            // its SQLite write handle closes before the Session opens - two
            // live writers on one file make the Session's `BEGIN IMMEDIATE`
            // block on the busy timeout, which presents as a silent hang.
            if grant_scope.is_some() || deny_scope.is_some() {
                let run_id = id.clone().unwrap_or_else(|| {
                    eprintln!("run --grant/--deny needs --id <run_id>");
                    std::process::exit(2);
                });
                let is_grant = grant_scope.is_some();
                let scope = grant_scope.or(deny_scope).unwrap_or_default();
                let choice = grant_choice.unwrap_or_default();
                if is_grant && choice == pantheon_api::approval::InvocationChoice::Session {
                    eprintln!(
                        "run: a session approval is answered in the app, where the session is; --grant-choice takes once or always"
                    );
                    std::process::exit(2);
                }
                let run_workspace = {
                    let sup = Supervisor::open(data_dir()).unwrap_or_else(|e| {
                        eprintln!("open runtime: {e}");
                        std::process::exit(1);
                    });
                    let workspace = sup.ledger_run_workspace(&run_id).ok().flatten();
                    let res = if is_grant {
                        sup.grant(&run_id, &scope)
                    } else {
                        sup.deny(&run_id, &scope)
                    };
                    if let Err(e) = res {
                        eprintln!("approval: {e}");
                        std::process::exit(1);
                    }
                    workspace
                };
                // "Always" outlives this call: record the tool and its exact
                // argument bytes, bound to the run's recorded workspace
                // (never this process's cwd). Unknown workspace: the
                // grant stands once, nothing is recorded against a guess.
                if is_grant && choice == pantheon_api::approval::InvocationChoice::Always {
                    let mut parts = scope.splitn(3, ':');
                    parts.next();
                    let tool = parts.next().unwrap_or("");
                    let args = parts.next().unwrap_or("");
                    match run_workspace {
                        Some(workspace) => {
                            let dd = data_dir();
                            let mut store =
                                pantheon_api::approval::InvocationApprovals::load(dd.as_path());
                            if let Err(e) =
                                store.grant_in(tool, args, std::path::Path::new(&workspace))
                            {
                                eprintln!("approval: {e}");
                                std::process::exit(1);
                            }
                        }
                        None => eprintln!(
                            "approval: run has no recorded workspace; always answer not recorded"
                        ),
                    }
                }
                let verb = if is_grant { "granted" } else { "denied" };
                println!("{verb} {scope} for {run_id}");
                if !no_resume {
                    crate::agui::resume_after_grant(&run_id);
                }
                return;
            }
            // Out-of-band crash-recovery resolution: resume or discard a run
            // parked `awaiting_input` by the startup sweep. Same shape as
            // the approval block above: settle the park and return, never
            // starting a turn - the next message or --resume drives it.
            if parsed.resume_recovered || parsed.discard_recovered {
                if parsed.resume_recovered && parsed.discard_recovered {
                    eprintln!(
                        "run: --resume-recovered and --discard-recovered conflict - pick one"
                    );
                    std::process::exit(2);
                }
                let run_id = id.clone().unwrap_or_else(|| {
                    eprintln!("run --resume-recovered/--discard-recovered needs --id <run_id>");
                    std::process::exit(2);
                });
                let sup = Supervisor::open(data_dir()).unwrap_or_else(|e| {
                    eprintln!("open runtime: {e}");
                    std::process::exit(1);
                });
                if parsed.resume_recovered {
                    match sup.resume_recovered_run(&run_id) {
                        Ok(summary) => println!("resumed {run_id} ({summary})"),
                        Err(e) => {
                            eprintln!("resume: {e}");
                            std::process::exit(1);
                        }
                    }
                } else {
                    match sup.discard_recovered_run(&run_id) {
                        Ok(dropped) => println!(
                            "discarded recovered run {run_id} ({dropped} queued message(s) dropped)"
                        ),
                        Err(e) => {
                            eprintln!("discard: {e}");
                            std::process::exit(1);
                        }
                    }
                }
                return;
            }
            if let Err(e) = check_run_flag_mix(
                id.is_some(),
                resume,
                no_resume,
                grant_scope.is_some() || deny_scope.is_some(),
                parsed.synthetic,
            ) {
                eprintln!("{e}");
                std::process::exit(2);
            }
            // The synthetic writer: ledger events, no model. Deterministic
            // on purpose, so `eval/run.py` and the recovery tests can assert
            // exact ledger state without a provider.
            if parsed.synthetic {
                if deliver.is_some() {
                    eprintln!(
                        "run: --synthetic writes ledger events and never delivers; drop --deliver"
                    );
                    std::process::exit(2);
                }
                return run_synthetic(&id, &say, parsed.tool, parsed.fail, output_format);
            }
            // Agent profiles, plan/build mode, and the verdict tool are all
            // properties of a real turn, so they are accepted with or without
            // a delivery target rather than demanding one.
            let target = deliver.unwrap_or_else(|| "session".to_string());
            if !matches!(target.as_str(), "session" | "telegram" | "discord") {
                eprintln!("unknown --deliver target '{target}'; use session, telegram, or discord");
                std::process::exit(2);
            }
            if say.is_none() && !resume {
                eprintln!(
                    "run: nothing to do - pass --say TEXT (or --say - for stdin), or --taskID <id> --resume"
                );
                eprintln!("     `pantheon run --help` for the full surface");
                std::process::exit(2);
            }
            run_delivered_task(
                &id,
                &say,
                &Delivery {
                    target,
                    format: output_format,
                },
                verdict_tool,
                agent_profile.as_deref(),
                resume,
                mode,
                &parsed.model,
            );
        }
        "schedule" => {
            crate::schedule::cmd_schedule(&args, &data_dir());
        }
        "reflect" => {
            crate::reflect_cli::cmd_reflect(&args, &data_dir());
        }
        "consolidate" => {
            crate::consolidate_cli::cmd_consolidate(&args, &data_dir());
        }
        "nightly" => {
            crate::nightly_cli::cmd_nightly(&args, &data_dir());
        }
        "swarm" => {
            crate::swarm::cmd_swarm(&args, &data_dir());
        }
        "runs" => {
            // No run id: the operator wants to know what exists and what
            // state each run is in. The run id is positional: `--metrics`
            // is the one real flag; any other `--*` in its slot is a
            // usage error, not a run id.
            reject_flag_positional("runs", &args, 2, &["--metrics", "-m", "--json"], runs_help);
            if args.len() < 3 {
                let as_json = args.iter().any(|a| a == "--json");
                let sup = Supervisor::open(data_dir()).unwrap_or_else(|e| {
                    eprintln!("open runtime: {e}");
                    std::process::exit(1);
                });
                match sup.ledger_list_runs(50) {
                    Ok(rows) if rows.is_empty() && !as_json => println!("no runs yet"),
                    Ok(rows) => {
                        if as_json {
                            // Structured output only: the human table below is
                            // never mixed in, so a script can parse stdout.
                            let runs: Vec<serde_json::Value> = rows
                                .iter()
                                .map(|(run_id, status, ts, title, ..)| {
                                    serde_json::json!({
                                        "id": run_id,
                                        "short": pantheon_api::ids::short(run_id),
                                        "status": status,
                                        "title": title,
                                        "updated_ms": ts,
                                    })
                                })
                                .collect();
                            println!("{}", serde_json::json!({ "runs": runs }));
                        } else {
                            // Same status vocabulary as the TUI `/runs` view,
                            // so the two never disagree about a run. Run
                            // titles are model-generated, so control bytes
                            // are stripped before they reach the terminal.
                            let body: Vec<Vec<String>> = rows
                                .iter()
                                .map(|(run_id, status, _ts, title, ..)| {
                                    vec![
                                        run_id.clone(),
                                        status.clone(),
                                        crate::sanitize::strip_control(
                                            title.clone().unwrap_or_default().as_str(),
                                        ),
                                    ]
                                })
                                .collect();
                            for line in crate::verb_fmt::table(
                                &["RUN", "STATUS", "TITLE"],
                                &body,
                                &[],
                                crate::verb_fmt::width(),
                            ) {
                                println!("{line}");
                            }
                        }
                    }
                    Err(e) => {
                        eprintln!("logs: {e}");
                        std::process::exit(1);
                    }
                }
                return;
            }
            let sup = Supervisor::open(data_dir()).unwrap_or_else(|e| {
                eprintln!("open runtime: {e}");
                std::process::exit(1);
            });
            // `--metrics` answers "what actually happened in this run" in one
            // line: counts folded from the ledger, so it cannot disagree with
            // the trace above. Without it, spotting a run that has been
            // quietly dropping context means scrolling a hundred events.
            if args.iter().any(|a| a == "--metrics" || a == "-m") {
                let Some(id) = parse_runs_metrics_id(&args) else {
                    eprintln!("runs: --metrics needs a run id");
                    runs_help();
                    std::process::exit(2);
                };
                match sup.run_metrics(&id) {
                    Ok(m) => println!("{m}"),
                    Err(e) => {
                        eprintln!("runs: {e}");
                        std::process::exit(1);
                    }
                }
                return;
            }
            match sup.render_run_log(&args[2]) {
                // The run log interleaves model and tool text.
                Ok(t) => println!("{}", crate::sanitize::strip_control(&t)),
                Err(e) => {
                    eprintln!("logs: {e}");
                    std::process::exit(1);
                }
            }
        }
        "logs" => {
            crate::logs::cmd_logs(&args);
        }

        "audit" => {
            // Export a run's ledger as a sequence-validated JSONL trajectory.
            // Usage: pantheon audit <run_id> [OUT]  (default: <run_id>.jsonl)
            // The run id is positional: a `--*` token there is a misplaced
            // flag, not a run id.
            reject_flag_positional("audit", &args, 2, &[], audit_help);
            if args.len() < 3 {
                audit_help();
                std::process::exit(2);
            }
            let sup = Supervisor::open(data_dir()).unwrap_or_else(|e| {
                eprintln!("open runtime: {e}");
                std::process::exit(1);
            });
            let entries = sup.replay(&args[2]).unwrap_or_else(|e| {
                eprintln!("audit: {e}");
                std::process::exit(1);
            });
            let out = args
                .get(3)
                .cloned()
                .unwrap_or_else(|| format!("{}.jsonl", args[2]));
            let n = pantheon_storage::export_jsonl(&entries, std::path::Path::new(&out))
                .unwrap_or_else(|e| {
                    eprintln!("audit: {e}");
                    std::process::exit(1);
                });
            println!("wrote {n} events to {out}");
        }
        "extensions" => {
            let mgr = load_mgr();
            let ext_dir = ext_dir();
            match args.get(2).map(String::as_str) {
                Some("approve") => {
                    let name = match args.get(3) {
                        Some(n) if !n.is_empty() => n.clone(),
                        _ => {
                            eprintln!("usage: pantheon extensions approve <name> [--yes]");
                            std::process::exit(2);
                        }
                    };
                    let yes = args.iter().any(|a| a == "--yes" || a == "-y");
                    let pending_list = mgr.pending();
                    let pending = pending_list.iter().find(|p| p.name == name);
                    match pending {
                        Some(p) => {
                            // Same as `pantheon mcp approve`: show the privilege
                            // warning and require the operator to type the name, unless
                            // --yes. `record_approval_for` expects the caller to have
                            // shown the warning and obtained explicit consent.
                            println!("{}", pantheon_api::approval::warning_text(&p.name));
                            println!();
                            println!("plugin: {} (v{}) at {}", p.name, p.version, p.dir.display());
                            println!();
                            if !yes {
                                use std::io::Write as _;
                                print!("Type the plugin name to approve it: ");
                                let _ = std::io::stdout().flush();
                                let mut line = String::new();
                                if std::io::stdin().read_line(&mut line).is_err()
                                    || line.trim() != name
                                {
                                    println!("extensions: approval aborted");
                                    std::process::exit(1);
                                }
                            }
                            match pantheon_api::approval::record_approval_for(
                                &ext_dir, &p.name, &p.version, &p.dir,
                            ) {
                                Ok(_) => println!("approved {name} (v{})", p.version),
                                Err(e) => {
                                    eprintln!("extensions approve: {e}");
                                    std::process::exit(1);
                                }
                            }
                        }
                        None => {
                            eprintln!("extensions approve: no pending plugin named '{name}'");
                            eprintln!("pending:");
                            for p in pending_list {
                                eprintln!("  {} (v{})", p.name, p.version);
                            }
                            std::process::exit(1);
                        }
                    }
                }
                Some("revoke") => {
                    let name = match args.get(3) {
                        Some(n) if !n.is_empty() => n.clone(),
                        _ => {
                            eprintln!("usage: pantheon extensions revoke <name>");
                            std::process::exit(2);
                        }
                    };
                    match pantheon_api::approval::revoke_approval_for(&ext_dir, &name) {
                        Ok(true) => println!("revoked {name}"),
                        Ok(false) => {
                            // An error printed with exit 0 reads as
                            // success to every script wrapping this.
                            eprintln!("extensions revoke: no approval for '{name}'");
                            std::process::exit(1);
                        }
                        Err(e) => {
                            eprintln!("extensions revoke: {e}");
                            std::process::exit(1);
                        }
                    }
                }
                Some("pending") => {
                    let pending_list = mgr.pending();
                    if pending_list.is_empty() {
                        println!("no pending extensions");
                    } else {
                        println!("pending extensions:");
                        for p in pending_list {
                            println!("  {} (v{})", p.name, p.version);
                        }
                    }
                }
                _ => {
                    let names = mgr.names();
                    if names.is_empty() {
                        println!("no extensions loaded");
                        println!("drop a plugin.yaml in {}", ext_dir.display());
                    } else {
                        for n in &names {
                            println!("{n}");
                        }
                    }
                    let pending_list = mgr.pending();
                    if !pending_list.is_empty() {
                        println!("pending approval:");
                        for p in pending_list {
                            println!("  {} (v{})", p.name, p.version);
                        }
                    }
                }
            }
        }
        "hook" => {
            if args.len() < 3 {
                eprintln!("usage: pantheon hook <name> [--session S]");
                std::process::exit(2);
            }
            let hook = match Hook::parse(&args[2]) {
                Some(h) => h,
                None => {
                    eprintln!("unknown hook {}", args[2]);
                    std::process::exit(2);
                }
            };
            let mut session = String::from("default");
            let mut platform = String::from("cli");
            let mut i = 3;
            while i < args.len() {
                match args[i].as_str() {
                    "--session" => {
                        i += 1;
                        match args.get(i) {
                            Some(v) => session = v.clone(),
                            None => {
                                eprintln!("hook: --session needs a value");
                                std::process::exit(2);
                            }
                        }
                    }
                    "--platform" => {
                        i += 1;
                        match args.get(i) {
                            Some(v) => platform = v.clone(),
                            None => {
                                eprintln!("hook: --platform needs a value");
                                std::process::exit(2);
                            }
                        }
                    }
                    other if other.starts_with('-') => {
                        eprintln!("hook: unknown flag '{other}' (see `pantheon hook <name> [--session S] [--platform P]`)");
                        std::process::exit(2);
                    }
                    other => {
                        eprintln!("hook: unexpected argument '{other}'");
                        std::process::exit(2);
                    }
                }
                i += 1;
            }
            match cli_fire(hook, &session, &platform) {
                Ok(Some(c)) => println!("{c}"),
                Ok(None) => println!("(silent)"),
                Err(e) => {
                    eprintln!("hook: {e}");
                    std::process::exit(1);
                }
            }
        }
        "doctor" => {
            // The diagnostics engine owns arg parsing, rendering, and
            // exit codes; terminal dispatch just hands off.
            crate::doctor::cmd_doctor(&args, &data_dir())
        }
        "serve" => {
            crate::agui::cmd_serve(&args);
        }
        "desktop" => {
            crate::desktop::cmd_desktop(&args);
        }
        "dashboard" => {
            cmd_dashboard(&args);
        }
        "browser" => {
            cmd_browser(&args);
        }
        "gateway" => {
            crate::gateway::cmd_gateway(&args);
        }
        "handoff" => {
            // Not built yet: handing a live session to a messaging
            // platform needs the gateway to rebind the destination to
            // this session id, replay the transcript, and forge the
            // confirming turn, plus a home channel per platform
            // (`/sethome` from the destination chat). None of that
            // exists, so refuse mid-turn or not, loudly and plainly,
            // instead of faking a move.
            let platform = args.get(2).map(String::as_str).unwrap_or("");
            const PLATFORMS: [&str; 6] = [
                "telegram", "discord", "slack", "whatsapp", "signal", "matrix",
            ];
            if matches!(platform, "--help" | "-h" | "help") || platform.is_empty() {
                eprintln!(
                    "usage: pantheon handoff <telegram|discord|slack|whatsapp|signal|matrix>"
                );
                eprintln!(
                    "not available yet: no session is handed anywhere; this prints why and exits."
                );
                std::process::exit(2);
            }
            if !PLATFORMS.contains(&platform) {
                eprintln!("handoff: unknown platform '{platform}' (use telegram, discord, slack, whatsapp, signal, or matrix)");
                std::process::exit(2);
            }
            eprintln!("handoff: {platform} is not available yet - the gateway cannot rebind this session to {platform}, no home channel is configured for it, and /sethome does not exist yet.");
            eprintln!("handoff: nothing moved; this session is still here. Resume it locally any time with /resume.");
            std::process::exit(1);
        }
        "oauth" => {
            crate::oauth::cmd_oauth(&args);
        }
        "init" => {
            crate::init::cmd_init(&args);
        }
        "setup" => {
            crate::setup::cmd_setup(&args);
        }

        "update" => {
            crate::update::cmd_update(&args);
        }
        "backup" => {
            crate::backup::cmd_backup(&args);
        }
        "secrets" => {
            crate::secrets::cmd_secrets(&args);
        }
        "uninstall" => {
            crate::uninstall::cmd_uninstall(&args);
        }
        "model" => {
            crate::model::cmd_model(&args);
        }
        "provider" => {
            crate::provider::cmd_provider(&args);
        }
        "auth" => {
            crate::auth::cmd_auth(&args);
        }
        "config" => {
            crate::config_verb::cmd_config(&args);
        }
        "reset" => {
            crate::reset::cmd_reset(&args);
        }
        "pipeline" => {
            crate::pipeline::cmd_pipeline(&args);
        }
        "worktree" => {
            crate::worktree::cmd_worktree(&args[2..]);
        }
        "codebase" => {
            crate::codebase::cmd_codebase(&args[2..]);
        }
        "image" => {
            crate::image_cmd::start(&args[2..]);
        }
        "providers" => {
            // List the providers a user can choose, plus the custom-provider
            // passthrough (any URL used with --provider URL). Development
            // endpoints are filtered out: this is the list someone reads to
            // decide what to configure, and a loopback address is not an
            // answer to that.
            println!("cataloged providers:");
            for p in pantheon_providers::catalog::selectable_providers() {
                let models: Vec<&str> = p.models.iter().map(|m| m.model.as_str()).collect();
                let mode = match p.api_mode {
                    pantheon_providers::catalog::ApiMode::OpenAi => "OpenAI",
                    pantheon_providers::catalog::ApiMode::Anthropic => "Anthropic",
                    pantheon_providers::catalog::ApiMode::Gemini => "Gemini",
                };
                let tag = if p.prominent { "*" } else { " " };
                let label = if p.models.is_empty() {
                    format!("({} only)", p.label)
                } else {
                    p.label.clone()
                };
                println!("  {tag} {} ({}): {} -- {}", label, p.id, mode, p.base_url);
                println!("    models: {}", models.join(", "));
                if !p.tag.is_empty() {
                    println!("    tag: {}", p.tag);
                }
            }
            println!();
            println!("custom: --provider <base-url> uses that URL directly (OpenAI shape)");
            if pantheon_providers::catalog::all_providers().len()
                != pantheon_providers::catalog::selectable_providers().len()
            {
                println!(
                    "note: development-only endpoints are hidden here and remain usable by id"
                );
            }
            println!("example: pantheon run --taskID t1 --say \"hi\" --deliver session");
            println!("setup:   pantheon model  (picker → keys land in <data_dir>/.env)");
        }
        "skills" => {
            if args.len() < 3 {
                eprintln!("usage: pantheon skills <list|info|import|update|uninstall|doctor> ...");
                std::process::exit(2);
            }
            match args[2].as_str() {
                "list" => crate::skills::cmd_skills_list(&args),
                "info" => crate::skills::cmd_skills_info(&args),
                "import" => crate::skills::cmd_skills_import(&args[2..]),
                "update" => crate::skills::cmd_skills_update(&args),
                "uninstall" => crate::skills::cmd_skills_uninstall(&args),
                "doctor" => crate::skills::cmd_skills_doctor(&args),
                _ => {
                    eprintln!(
                        "usage: pantheon skills <list|info|import|update|uninstall|doctor> ..."
                    );
                    std::process::exit(2);
                }
            }
        }
        "fallback" => {
            crate::fallback::cmd_fallback(&args);
        }
        "stats" => {
            crate::stats::cmd_stats(&args, &data_dir());
        }
        "repair" => {
            crate::repair::cmd_repair(&args);
        }
        "migrate" => {
            crate::migrate::cmd_migrate(&args[2..]);
        }
        "mcp" => {
            crate::mcp::cmd_mcp(&args[2..]);
        }
        "send" => {
            crate::send::cmd_send(&args);
        }
        _ => {
            match classify_first_arg(&args) {
                // `--help` and `--version` are questions with real answers.
                // They were treated as bare flags, so both printed the whole
                // usage block to stderr and exited 2. `pantheon --version`
                // must print a version, and `--help` is the one place a user
                // looks first, so it goes to stdout with exit 0.
                FirstArg::Flag if args[1] == "--version" || args[1] == "-V" => {
                    println!("pantheon {}", env!("CARGO_PKG_VERSION"));
                }
                FirstArg::Flag if args[1] == "--help" || args[1] == "-h" => {
                    print!("{}", usage());
                }
                FirstArg::Flag => {
                    eprint!("{}", usage());
                    std::process::exit(2);
                }
                FirstArg::Unknown(verb) => reject_unknown_verb(&verb),
                // Known/NoArgs are unreachable here (this is the
                // catch-all arm with len >= 2), handled defensively.
                FirstArg::Known | FirstArg::NoArgs => {
                    eprint!("{}", usage());
                    std::process::exit(2);
                }
            }
        }
    }
}

#[cfg(test)]
mod run_args_tests {
    use super::*;

    fn argv(words: &[&str]) -> Vec<String> {
        std::iter::once("pantheon".to_string())
            .chain(words.iter().map(|w| w.to_string()))
            .collect()
    }

    #[test]
    fn temporary_flag_is_recognized_with_optional_prompt() {
        assert_eq!(
            temporary_args(&argv(&["--temporary"])),
            Ok(TemporaryArgs::Start {
                prompt: None,
                profile: None
            }),
            "flag with no prompt"
        );
        assert_eq!(
            temporary_args(&argv(&["--temporary", "hello", "world"])),
            Ok(TemporaryArgs::Start {
                prompt: Some("hello world".to_string()),
                profile: None
            }),
            "remaining words form the first prompt"
        );
        assert_eq!(
            temporary_args(&argv(&["--resume", "r"])),
            Ok(TemporaryArgs::Absent),
            "unrelated flags must not start a temporary session"
        );
    }

    #[test]
    fn temporary_flag_wins_over_profile_regardless_of_order() {
        assert_eq!(
            temporary_args(&argv(&["--profile", "work", "--temporary"])),
            Ok(TemporaryArgs::Start {
                prompt: None,
                profile: Some("work".to_string())
            }),
            "profile before the flag must not open a durable session"
        );
        assert_eq!(
            temporary_args(&argv(&["--temporary", "--profile", "work", "hi"])),
            Ok(TemporaryArgs::Start {
                prompt: Some("hi".to_string()),
                profile: Some("work".to_string())
            }),
            "profile name must not leak into the prompt"
        );
    }

    #[test]
    fn temporary_rejects_combinations_it_cannot_honour() {
        assert!(temporary_args(&argv(&["--temporary", "--resume", "r"])).is_err());
        assert!(temporary_args(&argv(&["--temporary", "--profile"])).is_err());
        assert!(temporary_args(&argv(&["--temporary", "--wat"])).is_err());
    }

    #[test]
    fn temporary_inside_a_prompt_is_not_a_mode() {
        assert_eq!(
            temporary_args(&argv(&["run", "--say", "--temporary"])),
            Ok(TemporaryArgs::Absent)
        );
    }

    #[test]
    fn usage_documents_temporary_flag() {
        assert!(
            usage().contains("pantheon --temporary"),
            "help must mention temporary mode"
        );
    }

    #[test]
    fn dashboard_resume_argv_parses() {
        // The exact argv the dashboard's answer_input / approval /
        // ui_action resume paths spawn.
        let args = argv(&[
            "run",
            "--taskID",
            "run-1",
            "--resume",
            "--deliver",
            "session",
            "--mode",
            "plan",
        ]);
        let p = parse_run_args(&args).expect("dashboard resume argv must parse");
        assert_eq!(p.id.as_deref(), Some("run-1"));
        assert!(p.resume);
        assert_eq!(p.deliver.as_deref(), Some("session"));
        assert_eq!(p.mode, Some(pantheon_api::mode::AgentMode::Plan));
        assert!(p.say.is_none());
    }

    #[test]
    fn dashboard_message_argv_parses() {
        let args = argv(&[
            "run",
            "--taskID",
            "run-1",
            "--say",
            "-",
            "--deliver",
            "session",
            "--mode",
            "build",
        ]);
        let p = parse_run_args(&args).expect("dashboard message argv must parse");
        assert!(!p.resume);
        assert_eq!(p.mode, Some(pantheon_api::mode::AgentMode::Build));
    }

    #[test]
    fn unknown_flag_is_an_error_not_a_swallow() {
        // Pre-fix this token vanished into `_ => {}` and the run
        // silently did something else (or exited 2 downstream with no
        // hint that the flag was the problem).
        for bad in ["--resum", "--bogus", "--modee"] {
            let args = argv(&["run", "--taskID", "r", bad]);
            assert!(parse_run_args(&args).is_err(), "{bad} must be rejected");
        }
    }

    #[test]
    fn unknown_mode_is_an_error() {
        let args = argv(&[
            "run",
            "--taskID",
            "r",
            "--resume",
            "--deliver",
            "session",
            "--mode",
            "fast",
        ]);
        assert!(parse_run_args(&args).is_err());
        let args = argv(&["run", "--taskID", "r", "--mode"]);
        assert!(parse_run_args(&args).is_err());
    }

    #[test]
    fn known_flags_still_parse() {
        let args = argv(&[
            "run",
            "--id",
            "r",
            "--say",
            "hi",
            "--verdict-tool",
            "--agent",
            "lead",
            "--grant",
            "s",
            "--no-resume",
        ]);
        let p = parse_run_args(&args).expect("known flags must parse");
        assert_eq!(p.id.as_deref(), Some("r"));
        assert!(p.verdict_tool && p.no_resume);
        assert_eq!(p.grant_scope.as_deref(), Some("s"));

        // How far an out-of-band grant reaches: once by default, always when
        // asked. An unknown word is an error, never a broader choice.
        assert_eq!(p.grant_choice, None);
        let p = parse_run_args(&argv(&[
            "run",
            "--taskID",
            "r",
            "--grant",
            "s",
            "--grant-choice",
            "always",
        ]))
        .expect("parses");
        assert_eq!(
            p.grant_choice,
            Some(pantheon_api::approval::InvocationChoice::Always)
        );
        assert!(parse_run_args(&argv(&[
            "run",
            "--taskID",
            "r",
            "--grant",
            "s",
            "--grant-choice",
            "sometimes",
        ]))
        .is_err());
    }

    #[test]
    fn stray_positional_is_an_error() {
        let args = argv(&["run", "oops"]);
        assert!(parse_run_args(&args).is_err());
    }

    /// `--say TEXT` alone is a real turn: it must need no other flag.
    #[test]
    fn say_alone_parses_as_a_real_turn() {
        let p = parse_run_args(&argv(&["run", "--say", "fix it"])).expect("parses");
        assert_eq!(p.say.as_deref(), Some("fix it"));
        assert_eq!(p.deliver, None, "default delivery is session");
        assert_eq!(p.output_format, OutputFormat::Text);
        assert!(!p.print);
    }

    #[test]
    fn print_flag_selects_plain_output() {
        let p = parse_run_args(&argv(&["run", "--say", "x", "--print"])).expect("parses");
        assert!(p.print);
        let p = parse_run_args(&argv(&["run", "--say", "x", "-p"])).expect("parses");
        assert!(p.print, "-p is an alias");
    }

    #[test]
    fn output_format_parses_all_three_shapes() {
        for (flag, want) in [
            ("text", OutputFormat::Text),
            ("json", OutputFormat::Json),
            ("plain", OutputFormat::Plain),
        ] {
            let p = parse_run_args(&argv(&["run", "--say", "x", "--output-format", flag]))
                .expect("parses");
            assert_eq!(p.output_format, want);
        }
        assert!(
            parse_run_args(&argv(&["run", "--say", "x", "--output-format", "yaml"])).is_err(),
            "unknown format must be a loud error"
        );
        assert!(
            parse_run_args(&argv(&["run", "--say", "x", "--output-format"])).is_err(),
            "missing value must be a loud error"
        );
    }

    /// The removed synthetic flags now select the synthetic writer instead of
    /// being silently ignored: `--tool`/`--fail` still record ledger-only
    /// events, so the eval harness keeps working, but they never pretend to
    /// be a real turn.
    #[test]
    fn synthetic_flags_select_the_synthetic_writer() {
        let p = parse_run_args(&argv(&["run", "--tool", "read_file"])).expect("parses");
        assert!(p.synthetic);
        assert_eq!(p.tool.as_deref(), Some("read_file"));

        let p = parse_run_args(&argv(&["run", "--fail", "EVAL_CAP_DENIED"])).expect("parses");
        assert!(p.synthetic);
        assert_eq!(p.fail.as_deref(), Some("EVAL_CAP_DENIED"));

        let p = parse_run_args(&argv(&["run", "--say", "x"])).expect("parses");
        assert!(!p.synthetic, "--say alone is a real turn");
    }

    #[test]
    fn resume_without_an_id_is_rejected() {
        assert!(check_run_flag_mix(false, true, false, false, false).is_err());
        assert!(check_run_flag_mix(true, true, false, false, false).is_ok());
    }

    #[test]
    fn recovery_resolution_flags_parse() {
        let p =
            parse_run_args(&argv(&["run", "--taskID", "r", "--resume-recovered"])).expect("parses");
        assert!(p.resume_recovered);
        assert!(!p.discard_recovered);
        let p = parse_run_args(&argv(&["run", "--taskID", "r", "--discard-recovered"]))
            .expect("parses");
        assert!(p.discard_recovered);
        assert!(!p.resume_recovered);
        let p = parse_run_args(&argv(&["run", "--say", "x"])).expect("parses");
        assert!(!p.resume_recovered && !p.discard_recovered);
    }

    #[test]
    fn resume_and_synthetic_do_not_mix() {
        assert!(check_run_flag_mix(true, true, false, false, true).is_err());
    }

    #[test]
    fn no_resume_is_approval_only() {
        assert!(check_run_flag_mix(false, false, true, false, false).is_err());
        assert!(check_run_flag_mix(true, false, true, true, false).is_ok());
    }

    #[test]
    fn model_flag_splits_provider_and_model() {
        let (m, rest) = take_model_flags(&argv(&[
            "--model",
            "anthropic/claude-sonnet-4",
            "--resume",
            "latest",
        ]))
        .expect("parses");
        assert_eq!(m.provider.as_deref(), Some("anthropic"));
        assert_eq!(m.model.as_deref(), Some("claude-sonnet-4"));
        assert_eq!(rest, argv(&["--resume", "latest"]));
    }

    #[test]
    fn model_flag_bare_name_keeps_provider_unset() {
        let (m, _) = take_model_flags(&argv(&["--model", "gpt-6"])).expect("parses");
        assert_eq!(m.provider, None);
        assert_eq!(m.model.as_deref(), Some("gpt-6"));
    }

    #[test]
    fn provider_flag_wins_over_the_model_prefix() {
        let (m, _) = take_model_flags(&argv(&[
            "--model",
            "anthropic/claude-sonnet-4",
            "--provider",
            "openrouter",
        ]))
        .expect("parses");
        assert_eq!(m.provider.as_deref(), Some("openrouter"));
        assert_eq!(m.model.as_deref(), Some("claude-sonnet-4"));
    }

    #[test]
    fn model_flag_equals_form_and_missing_value() {
        let (m, _) = take_model_flags(&argv(&["--model=openai/gpt-6"])).expect("parses");
        assert_eq!(m.provider.as_deref(), Some("openai"));
        assert!(take_model_flags(&argv(&["--model"])).is_err());
        assert!(take_model_flags(&argv(&["--provider", "--resume"])).is_err());
    }

    #[test]
    fn in_flag_strips_and_keeps_the_rest() {
        let (dir, rest) = strip_in_flag(&argv(&["latest", "--in", "./dir"])).expect("parses");
        assert_eq!(dir, Some(PathBuf::from("./dir")));
        assert_eq!(rest, argv(&["latest"]));
        let (dir, rest) = strip_in_flag(&argv(&["--in=./dir", "hi"])).expect("parses");
        assert_eq!(dir, Some(PathBuf::from("./dir")));
        assert_eq!(rest, argv(&["hi"]));
        assert!(strip_in_flag(&argv(&["--in"])).is_err());
    }

    #[test]
    fn run_accepts_model_and_provider_flags() {
        let p = parse_run_args(&argv(&[
            "run",
            "--say",
            "hi",
            "--model",
            "anthropic/claude-sonnet-4",
            "--provider",
            "openrouter",
        ]))
        .expect("parses");
        assert_eq!(p.model.provider.as_deref(), Some("openrouter"));
        assert_eq!(p.model.model.as_deref(), Some("claude-sonnet-4"));
    }

    #[test]
    fn model_override_is_session_only_and_leaves_config_alone() {
        let cfg = crate::config::Config {
            model: Some(crate::config::ModelSection {
                provider: "cfg-provider".to_string(),
                model: "cfg-model".to_string(),
                ..Default::default()
            }),
            ..Default::default()
        };
        let policy = crate::config::build_model_policy(
            Some(&cfg),
            Some("flag-provider".into()),
            Some("flag-model".into()),
        );
        assert_eq!(policy.default.provider, "flag-provider");
        assert_eq!(policy.default.model, "flag-model");
        // The builder takes the config by reference and returns a policy; it
        // never writes the file, so the saved default is unchanged.
        assert_eq!(cfg.model.as_ref().unwrap().provider, "cfg-provider");
        assert_eq!(cfg.model.as_ref().unwrap().model, "cfg-model");
    }

    #[test]
    fn worktree_session_name_is_a_valid_name() {
        let name = worktree_session_name();
        assert!(name.starts_with("session-"));
        assert!(name.len() <= 64);
        assert!(name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.'));
    }
}

#[cfg(test)]
mod recall_and_runs_parse_tests {
    use super::*;

    fn argv(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn recall_query_excludes_the_verb() {
        let args = argv(&["pantheon", "memory", "recall", "zzznomatch"]);
        let (ns, query) = parse_memory_recall(&args, "anonymous");
        assert_eq!(ns, vec!["anonymous".to_string()]);
        assert_eq!(query, "zzznomatch");
    }

    #[test]
    fn recall_ns_flag_reads_named_namespace() {
        let args = argv(&[
            "pantheon", "memory", "recall", "--ns", "foo", "hello", "world",
        ]);
        let (ns, query) = parse_memory_recall(&args, "anonymous");
        assert_eq!(ns, vec!["foo".to_string()]);
        assert_eq!(query, "hello world");
    }

    #[test]
    fn runs_metrics_flag_first_finds_the_id() {
        let args = argv(&["pantheon", "runs", "--metrics", "run-123"]);
        assert_eq!(parse_runs_metrics_id(&args).as_deref(), Some("run-123"));
        let args = argv(&["pantheon", "runs", "run-123", "--metrics"]);
        assert_eq!(parse_runs_metrics_id(&args).as_deref(), Some("run-123"));
        let args = argv(&["pantheon", "runs", "--metrics"]);
        assert_eq!(parse_runs_metrics_id(&args), None);
    }
}
