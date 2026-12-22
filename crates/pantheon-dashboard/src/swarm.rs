//! Swarm dashboard routes: fan-out multi-agent runs through real
//! subprocess turns, driven by [`pantheon_runtime::swarm_exec::SwarmOrchestrator`].
//!
//! - `POST /api/swarm` - body `{"task": "...", "agents": 3, "judge": false}`
//!   (agents defaults to 3, must be 1..=8). Returns 201 with the status view.
//! - `GET /api/swarm/status?id=<swarm_id>` - poll until the run settles;
//!   the orchestrator refreshes agent states and runs the judge on each
//!   call, so polling is all the client loop needs.
//! - `GET /api/swarm/transcript?id=<swarm_id>` - combined transcript text.
//! - `POST /api/swarm/<id>/retry` - start a new round on an incomplete
//!   swarm (judge feedback gets appended to each agent's task).
//!
//! Production agents run as real `pantheon run --taskID <run_id> --say
//! <task> [--agent <profile>] --deliver session` turn children (see
//! [`spawn_turn_child`]); handler tests drive the same orchestrator over
//! [`pantheon_runtime::swarm_exec::ScriptedWorker`], so no test launches
//! a subprocess.

use crate::{
    bad_json, body_json, created_json, err_json, json_ok, spawn_turn_child_with_stdin, App,
};
use pantheon_agent::TurnOutcome;
use pantheon_api::events::Event;
use pantheon_gateway::http::{Request, Response};
use pantheon_providers::http::{aux_complete, aux_request, aux_transport, resolve_aux_wire};
use pantheon_runtime::judge::JudgeTransport;
use pantheon_runtime::swarm_exec::{
    SwarmAgentStatus, SwarmError, SwarmOrchestrator, SwarmStatusView, SwarmWorker,
};
use pantheon_runtime::{new_run_id, Supervisor};
use pantheon_storage::Ledger;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// default agent count when `POST /api/swarm` omits `agents`, and for
/// `mode: "count"` when `subagent_count` is absent
const DEFAULT_AGENTS: u64 = 4;
/// longest `[judge]` response we need: a verdict plus a few notes
const JUDGE_MAX_TOKENS: u32 = 1024;
/// `[judge]` timeout fallback when the section sets none
const JUDGE_TIMEOUT_FALLBACK_SECS: u64 = 60;

// ---------------------------------------------------------------------------
// Production worker: real subprocess turns
// ---------------------------------------------------------------------------

/// [`SwarmWorker`] that runs each agent as a real Pantheon turn: a fresh run
/// admitted to the ledger, then a detached `pantheon run --taskID <run_id>
/// --say <task> [--agent <profile>] --deliver session` child (same path the
/// dashboard's `POST /api/runs` create uses). Profiles-mode agents run under
/// their declared profile via `--agent`, so the profile's SOUL.md / USER.md /
/// AGENTS.md reach the session prompt. Children are headless (stdio nulled,
/// results land in the ledger); `--deliver session` is the delivery target,
/// not an interactive session.
///
/// Status polling reads the ledger's run status and the child's liveness: a
/// terminal ledger status wins; a dead child with non-terminal status means
/// the turn died without settling and maps to `Failed`.
pub struct SubprocessWorker {
    data_dir: PathBuf,
    /// Turn-child PIDs keyed by run id, for the dead-child check.
    pids: Mutex<HashMap<String, u32>>,
}

impl SubprocessWorker {
    pub fn new(data_dir: PathBuf) -> Self {
        Self {
            data_dir,
            pids: Mutex::new(HashMap::new()),
        }
    }

    fn ledger(&self) -> Result<Ledger, SwarmError> {
        Ledger::open(&self.data_dir.join("ledger.db"))
            .map_err(|e| SwarmError::worker(format!("open ledger: {e}")))
    }

    /// Where a spawned child's PID is kept so a restarted dashboard can still
    /// tell a dead child from a live one.
    fn pid_file(&self, run_id: &str) -> PathBuf {
        self.data_dir.join(".swarm-pids").join(run_id)
    }

    fn record_pid(&self, run_id: &str, pid: u32) {
        let path = self.pid_file(run_id);
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(&path, pid.to_string());
    }

    fn recorded_pid(&self, run_id: &str) -> Option<u32> {
        let text = std::fs::read_to_string(self.pid_file(run_id)).ok()?;
        text.trim().parse::<u32>().ok()
    }

    fn clear_recorded_pid(&self, run_id: &str) {
        let _ = std::fs::remove_file(self.pid_file(run_id));
    }
}

/// whether a swarm worker child should carry `--agent <profile>`.
///
/// A named profile runs as that profile. Count mode's workers have no
/// profile, so they get no `--agent` flag at all - the child runs
/// anonymous. An empty profile string is the only anonymous marker;
/// there is no made-up profile name.
fn agent_flag_for(profile: &str) -> Option<String> {
    if profile.is_empty() {
        return None;
    }
    Some(profile.to_string())
}

/// argv for a swarm worker child: `pantheon run --taskID <run_id> --say
/// <task> [--agent <profile>] --deliver session`.
///
/// Pure constructor so the profile threading stays assertable without spawning
/// anything.
///
/// `--deliver session` drives a real model turn in the child (same path as
/// `POST /api/runs`); without it `run` only writes synthetic ledger events
/// and `--agent` would never reach a session prompt.
fn swarm_child_argv<'a>(
    run_id: &'a str,
    agent: Option<&'a str>,
    verdict_tool: bool,
) -> Vec<&'a str> {
    // task text travels on stdin (`--say -`), never argv, so it stays out of
    // process listings. the caller pipes it via `spawn_turn_child_with_stdin`.
    let mut args = vec!["run", "--taskID", run_id, "--say", "-"];
    if let Some(profile) = agent {
        args.push("--agent");
        args.push(profile);
    }
    if verdict_tool {
        args.push("--verdict-tool");
    }
    args.push("--deliver");
    args.push("session");
    args
}

impl SubprocessWorker {
    /// spawn one child turn. `verdict_tool` registers the reviewer `verdict`
    /// tool - set only for staged review stages via [`SwarmWorker::spawn_reviewer`].
    fn spawn_agent_inner(
        &self,
        swarm_id: &str,
        agent_name: &str,
        profile: &str,
        task: &str,
        verdict_tool: bool,
    ) -> Result<String, SwarmError> {
        let run_id = new_run_id();
        // admit the run before the turn starts (same ordering as
        // `runs::create`); the Supervisor is dropped before spawning so a
        // second live writer never blocks on the busy timeout
        {
            let sup = Supervisor::open(self.data_dir.clone())
                .map_err(|e| SwarmError::worker(format!("open runtime: {e}")))?;
            sup.start_run(&run_id)
                .map_err(|e| SwarmError::worker(format!("start run: {e}")))?;
            // profile rides in the title for visibility, and is threaded into
            // the child via `--agent` so the subprocess runs under it
            let mut title = if profile.is_empty() {
                format!("swarm {swarm_id} · {agent_name}")
            } else {
                format!("swarm {swarm_id} · {agent_name} ({profile})")
            };
            if title.chars().count() > 120 {
                title = title.chars().take(120).collect();
            }
            let _ = sup.emit(Event::SessionTitled {
                run_id: run_id.clone(),
                title,
                model: String::new(),
                source: "swarm".into(),
            });
        }
        // borrow dance: `spawn_turn_child` takes `&[&str]` with one lifetime,
        // so the slices must outlive the call
        let task_id = run_id.clone();
        let agent = agent_flag_for(profile);
        let args = swarm_child_argv(task_id.as_str(), agent.as_deref(), verdict_tool);
        let pid = spawn_turn_child_with_stdin(&args, task.as_bytes())
            .map_err(|e| SwarmError::worker(format!("spawn turn child: {e}")))?;
        self.pids
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(run_id.clone(), pid);
        self.record_pid(&run_id, pid);
        Ok(run_id)
    }
}

impl SwarmWorker for SubprocessWorker {
    fn spawn_agent(
        &self,
        swarm_id: &str,
        agent_name: &str,
        profile: &str,
        task: &str,
    ) -> Result<String, SwarmError> {
        self.spawn_agent_inner(swarm_id, agent_name, profile, task, false)
    }

    /// reviewer spawn for staged review stages: like `spawn_agent`, but the
    /// child turn registers the `verdict` tool so the reviewer emits its
    /// verdict as a structured tool call instead of prose
    fn spawn_reviewer(
        &self,
        swarm_id: &str,
        agent_name: &str,
        profile: &str,
        task: &str,
    ) -> Result<String, SwarmError> {
        self.spawn_agent_inner(swarm_id, agent_name, profile, task, true)
    }

    fn agent_status(&self, run_id: &str) -> Result<SwarmAgentStatus, SwarmError> {
        let status = self
            .ledger()?
            .status(run_id)
            .map_err(|e| SwarmError::worker(format!("run status: {e}")))?;
        match status.as_deref() {
            Some("completed") => {
                self.clear_recorded_pid(run_id);
                Ok(SwarmAgentStatus::Done)
            }
            Some("failed") | Some("canceled") => {
                self.clear_recorded_pid(run_id);
                Ok(SwarmAgentStatus::Failed)
            }
            _ => {
                // non-terminal (or unknown) status: the child may have died
                // without settling. a dead recorded PID means the turn is
                // gone for good - fail it so the swarm can judge on what's
                // there instead of polling forever. The PID is also persisted
                // at spawn so a dashboard restart can still tell a dead child
                // from a live one.
                let pid = self
                    .pids
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(run_id)
                    .copied()
                    .or_else(|| self.recorded_pid(run_id));
                match pid {
                    Some(pid) if pid != 0 && !pid_alive(pid) => {
                        self.clear_recorded_pid(run_id);
                        Ok(SwarmAgentStatus::Failed)
                    }
                    _ => Ok(SwarmAgentStatus::Working),
                }
            }
        }
    }

    fn agent_transcript(&self, run_id: &str) -> Result<String, SwarmError> {
        let entries = self
            .ledger()?
            .replay(run_id)
            .map_err(|e| SwarmError::worker(format!("replay run: {e}")))?;
        Ok(transcript_text(&entries))
    }

    /// every tool call the agent's run issued, replayed from the ledger's
    /// `ToolStarted` events in issue order. unknown runs replay to an empty
    /// list, same as `agent_transcript`.
    fn agent_tool_calls(
        &self,
        run_id: &str,
    ) -> Result<Vec<pantheon_runtime::swarm_exec::ToolCall>, SwarmError> {
        let entries = self
            .ledger()?
            .replay(run_id)
            .map_err(|e| SwarmError::worker(format!("replay run: {e}")))?;
        Ok(entries
            .iter()
            .filter_map(|entry| match &entry.event {
                Event::ToolStarted { tool, args, .. } => {
                    Some(pantheon_runtime::swarm_exec::ToolCall {
                        tool: tool.clone(),
                        args: args.clone(),
                    })
                }
                _ => None,
            })
            .collect())
    }
}

/// `true` when the process still exists. `kill(pid, 0)` fails EPERM for
/// another user's process, which still counts as alive.
#[cfg(unix)]
fn pid_alive(pid: u32) -> bool {
    // SAFETY: signal 0 does nothing; only error-checking here.
    unsafe {
        if libc::kill(pid as i32, 0) == 0 {
            return true;
        }
    }
    std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// Windows: `OpenProcess` fails access-denied for processes this user can't
/// query, which still counts as alive - mirrors the unix EPERM case.
#[cfg(target_os = "windows")]
fn pid_alive(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, ERROR_ACCESS_DENIED, STILL_ACTIVE,
    };
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    // SAFETY: OpenProcess with query rights is read-only; GetExitCodeProcess
    // only reads it; the handle is always closed.
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        // HANDLE is a raw pointer in windows-sys 0.61, so null is the failure.
        if !handle.is_null() {
            let mut code = 0u32;
            let ok = GetExitCodeProcess(handle, &mut code);
            CloseHandle(handle);
            // opened but exit status unreadable: treat alive rather than
            // reporting a live child dead. STILL_ACTIVE is an NTSTATUS
            // (i32); the exit code out-param is u32.
            return ok == 0 || code == STILL_ACTIVE as u32;
        }
        GetLastError() == ERROR_ACCESS_DENIED
    }
}

/// Fold one run's ledger events into plain-text transcript lines.
///
/// `AssistantMessage` is the persisted-message row, not proof of
/// authorship: a live turn also stores the prompt there with
/// Role::User, beside the raw `UserMessage`. Label by role and
/// pair the two prompt rows in ledger order, so the prompt prints
/// once as `user:` and is never echoed as an assistant line.
/// Imported runs have only the persisted row; it still prints.
fn transcript_text(entries: &[pantheon_storage::LedgerEntry]) -> String {
    let mut lines = Vec::new();
    let mut pending_user: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    for entry in entries {
        let line: Option<String> = match &entry.event {
            Event::UserMessage { text, .. } => {
                *pending_user.entry(text.as_str()).or_default() += 1;
                Some(format!("user: {text}"))
            }
            Event::AssistantMessage { message, .. } => match message.role {
                pantheon_api::message::Role::Assistant => {
                    Some(format!("assistant: {}", message.text_with_image_notes()))
                }
                pantheon_api::message::Role::User => {
                    let paired = pending_user
                        .get_mut(message.content.as_str())
                        .is_some_and(|n| {
                            if *n > 0 {
                                *n -= 1;
                                true
                            } else {
                                false
                            }
                        });
                    if paired {
                        None
                    } else {
                        Some(format!("user: {}", message.text_with_image_notes()))
                    }
                }
                // System/tool rows are not transcript lines; tool
                // results print via ToolMessage below.
                _ => None,
            },
            Event::ToolMessage { message, .. } => {
                Some(format!("tool: {}", message.text_with_image_notes()))
            }
            Event::RunFailed { code, .. } => Some(format!("run failed: {code}")),
            Event::RunCanceled { reason, .. } => Some(format!("run canceled: {reason}")),
            Event::RunCompleted { .. } => Some("[run completed]".to_string()),
            _ => None,
        };
        if let Some(line) = line {
            lines.push(line);
        }
    }
    lines.join("\n")
}

// ---------------------------------------------------------------------------
// Judge transport: one-shot call to the configured `[judge]` aux model
// ---------------------------------------------------------------------------

/// [`JudgeTransport`] resolving `[judge]` from the dashboard's config.toml
/// and making one non-streaming aux call. `provider: "default"` (or empty)
/// inherits `[model]`'s provider, like the TUI's aux resolution.
pub struct ConfigJudgeTransport {
    provider: String,
    model: String,
    api_key_env: Option<String>,
    timeout_secs: u64,
}

impl JudgeTransport for ConfigJudgeTransport {
    fn judge(&self, prompt: &str) -> Result<String, String> {
        let configured = self
            .api_key_env
            .as_deref()
            .and_then(|env| std::env::var(env).ok())
            .unwrap_or_default();
        let wire = resolve_aux_wire(&self.provider, &configured, JUDGE_MAX_TOKENS)
            .map_err(|e| e.cause.clone())?;
        let request = aux_request(&wire, &self.model, prompt.to_string());
        let transport = aux_transport(self.timeout_secs);
        let turn = aux_complete(transport.as_ref(), &wire, request).map_err(|e| e.cause.clone())?;
        match turn.outcome {
            TurnOutcome::Text { text, .. } => Ok(text),
            _ => Err("judge model returned a non-text turn".to_string()),
        }
    }
}

/// build the judge transport from `[judge]` in config.toml. `None` when the
/// section is absent or the provider can't resolve - the caller then runs
/// swarms judge-free.
pub fn judge_transport_for(data_dir: &Path) -> Option<ConfigJudgeTransport> {
    let cfg = crate::session_factory::load_config(data_dir).ok()??;
    let section = cfg.judge.as_ref()?;
    let model_cfg = cfg.model.as_ref();
    let mut provider = section.provider.clone();
    if provider.is_empty() || provider == "default" {
        provider = model_cfg.map(|m| m.provider.clone()).unwrap_or_default();
    }
    if provider.is_empty() {
        return None;
    }
    let mut model = section.model.clone();
    if model.is_empty() {
        model = model_cfg.map(|m| m.model.clone()).unwrap_or_default();
    }
    Some(ConfigJudgeTransport {
        provider,
        model,
        api_key_env: model_cfg.and_then(|m| m.api_key_env.clone()),
        timeout_secs: section
            .timeout
            .filter(|&t| t > 0)
            .unwrap_or(JUDGE_TIMEOUT_FALLBACK_SECS),
    })
}

/// production orchestrator for an `App`: subprocess agents + the configured
/// `[judge]` transport when one resolves.
///
/// Persists a manifest to `<data_dir>/swarms/` on every create / retry /
/// settle, so CLI `swarm list` / `swarm status` see orchestrator swarms
/// alongside CLI swarms.
pub fn orchestrator_for(data_dir: &Path) -> Arc<SwarmOrchestrator> {
    let worker = Arc::new(SubprocessWorker::new(data_dir.to_path_buf()));
    let judge: Option<Arc<dyn JudgeTransport>> =
        judge_transport_for(data_dir).map(|t| Arc::new(t) as Arc<dyn JudgeTransport>);
    let orch = SwarmOrchestrator::with_data_dir(data_dir.to_path_buf(), worker, judge);
    let names = crate::session_factory::load_config(data_dir)
        .ok()
        .flatten()
        .map(|c| c.agents.into_keys().collect::<Vec<_>>())
        .unwrap_or_default();
    orch.set_declared_profiles(names);
    Arc::new(orch)
}

/// Refresh the runtime's declared-profile registry from config, so the
/// hard error on a named-but-undeclared profile holds at the runtime
/// spawn paths (create/resume/retry), not only at this HTTP edge, and
/// tracks config edits made while the dashboard runs. No config = no
/// declared profiles: named profiles refuse, count mode still runs.
pub(crate) fn refresh_declared_profiles(app: &App) {
    let names = crate::session_factory::load_config(&app.data_dir)
        .ok()
        .flatten()
        .map(|c| c.agents.into_keys().collect::<Vec<_>>())
        .unwrap_or_default();
    app.swarm.set_declared_profiles(names);
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

fn swarm_err(e: SwarmError) -> Response {
    err_json(e.http_status, &e.code, &e.message)
}

fn status_json(view: &SwarmStatusView) -> serde_json::Value {
    serde_json::to_value(view).unwrap_or(serde_json::Value::Null)
}

/// `POST /api/swarm`: create a swarm - body
/// `{"task": "...", "mode": "count"|"profiles", "subagent_count": 4,
///   "profiles": ["nyx", "zeus"], "judge": true}`.
/// `mode` defaults to `"count"`; `subagent_count` 1..=8 defaults to 4
/// (legacy `"agents"` integer is accepted as an alias); `profiles` mode
/// needs 1..=8 names that exist in the config's `[agents]` table;
/// `judge` defaults to true. Count mode runs anonymous subagents: no
/// profile is invented for them, so children spawn with no `--agent` flag.
pub fn create(app: &App, req: &Request) -> Response {
    let body = match body_json(req) {
        Ok(b) => b,
        Err(r) => return r,
    };
    let task = body
        .get("task")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("");
    if task.is_empty() {
        return bad_json("field \"task\" is required");
    }
    let mode = body.get("mode").and_then(|v| v.as_str()).unwrap_or("count");
    if mode != "count" && mode != "profiles" {
        return bad_json("field \"mode\" must be \"count\" or \"profiles\"");
    }
    let judge = body.get("judge").and_then(|v| v.as_bool()).unwrap_or(true);
    let specs: Vec<pantheon_runtime::swarm_exec::AgentSpec> = if mode == "profiles" {
        let profiles: Vec<String> = match body.get("profiles").and_then(|v| v.as_array()) {
            Some(arr) => arr
                .iter()
                .filter_map(|v| v.as_str().map(|s| s.trim().to_string()))
                .filter(|s| !s.is_empty())
                .collect(),
            None => Vec::new(),
        };
        if profiles.is_empty() || profiles.len() > 8 {
            return bad_json("field \"profiles\" must be 1..=8 profile names");
        }
        // every named profile must be declared - never silently run one that
        // doesn't exist. Subagents are what you get when no profiles are
        // given (count mode), not a fallback for a misspelled name.
        let cfg = crate::session_factory::load_config(&app.data_dir)
            .ok()
            .flatten();
        let mut specs = Vec::with_capacity(profiles.len());
        for name in profiles {
            let known = cfg
                .as_ref()
                .map(|c| c.agents.contains_key(&name))
                .unwrap_or(false);
            if !known {
                return bad_json(&format!(
                    "unknown profile \"{name}\": not declared in [agents]"
                ));
            }
            specs.push(pantheon_runtime::swarm_exec::AgentSpec {
                name: name.clone(),
                profile: name,
            });
        }
        specs
    } else {
        // Profiles given with count mode contradict it: subagents are
        // what you get when no profiles are given, not a silent drop
        // for names that were spelled out.
        if let Some(arr) = body.get("profiles").and_then(|v| v.as_array()) {
            if arr
                .iter()
                .any(|v| !v.as_str().map(str::trim).unwrap_or("").is_empty())
            {
                return bad_json(
                    "mode is \"count\" but \"profiles\" was given; use mode \"profiles\" or drop the profiles",
                );
            }
        }
        let count = match body.get("subagent_count").or_else(|| body.get("agents")) {
            None => DEFAULT_AGENTS,
            Some(v) => match v.as_u64() {
                Some(n) => n,
                None => return bad_json("field \"subagent_count\" must be an integer"),
            },
        };
        // Range-check before allocating: the specs are built from the
        // count, so an unbounded count would materialize the whole vec
        // before the runtime's own 1..=8 check ever ran.
        if count == 0 || count > 8 {
            return bad_json("field \"subagent_count\" must be 1..=8");
        }
        (1..=count)
            .map(|i| pantheon_runtime::swarm_exec::AgentSpec {
                name: format!("subagent-{i}"),
                profile: String::new(),
            })
            .collect()
    };
    refresh_declared_profiles(app);
    match app.swarm.create_with_specs(task, specs, judge) {
        Ok(created) => {
            let names: Vec<&str> = created
                .status
                .agents
                .iter()
                .map(|a| a.name.as_str())
                .collect();
            let mut body = serde_json::json!({
                "swarm_id": created.id,
                "id": created.id,
                "agents": names,
            });
            // full first status view rides along for clients that want it
            // (run ids, per-agent profiles); the documented keys above are
            // all a launcher needs
            body["status_view"] = status_json(&created.status);
            created_json(body)
        }
        Err(e) => swarm_err(e),
    }
}

fn swarm_id_param(req: &Request) -> Result<&str, Response> {
    req.query
        .get("swarm")
        .or_else(|| req.query.get("id"))
        .map(String::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| bad_json("query param \"swarm\" (or \"id\") is required"))
}

/// `GET /api/swarm`: list all persisted swarms, newest first.
pub fn list(app: &App, _req: &Request) -> Response {
    let manifests = pantheon_runtime::swarm_persist::load_all_manifests(&app.data_dir);
    let items: Vec<serde_json::Value> = manifests
        .into_iter()
        .map(|m| {
            serde_json::json!({
                "swarm_id": m.swarm_id,
                "id": m.swarm_id,
                "created_ms": m.created_ms,
                "status": m.status,
                "task": m.task,
            })
        })
        .collect();
    json_ok(serde_json::json!({"swarms": items}))
}

/// `GET /api/swarm/status?swarm=<swarm_id>`: refresh agent states (and run
/// the judge when everyone settles), then return the status view.
pub fn status(app: &App, req: &Request) -> Response {
    let id = match swarm_id_param(req) {
        Ok(id) => id,
        Err(r) => return r,
    };
    match app.swarm.status(id) {
        Ok(view) => {
            let mut v = status_json(&view);
            // `swarm_id` is the documented key; keep `id` as an alias
            v["swarm_id"] = serde_json::Value::String(view.id.clone());
            json_ok(v)
        }
        Err(e) => swarm_err(e),
    }
}

/// `GET /api/swarm/transcript?swarm=<swarm_id>[&agent=<name>]`: one agent's
/// live transcript when `agent` is given, else the combined transcript.
pub fn transcript(app: &App, req: &Request) -> Response {
    let id = match swarm_id_param(req) {
        Ok(id) => id,
        Err(r) => return r,
    };
    match req.query.get("agent").map(String::as_str) {
        Some(agent) if !agent.trim().is_empty() => match app.swarm.agent_transcript(id, agent) {
            Ok(t) => json_ok(serde_json::json!({
                "swarm_id": id,
                "id": id,
                "agent": t.name,
                "profile": t.profile,
                "status": t.status.as_str(),
                "transcript": t.transcript,
            })),
            Err(e) => swarm_err(e),
        },
        _ => match app.swarm.transcript(id) {
            Ok(text) => json_ok(serde_json::json!({
                "swarm_id": id,
                "id": id,
                "transcript": text,
            })),
            Err(e) => swarm_err(e),
        },
    }
}

/// `POST /api/swarm/<id>/retry`: start a new round on an incomplete swarm,
/// or resume an interrupted one (crashed mid-run) from its ledger transcripts.
pub fn retry(app: &App, id: &str, _req: &Request) -> Response {
    refresh_declared_profiles(app);
    match app.swarm.retry(id) {
        Ok(view) => json_ok(serde_json::json!({
            "swarm_id": id,
            "id": id,
            "round": view.round,
        })),
        Err(e) => swarm_err(e),
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    /// The prompt is recorded twice on a live turn (raw UserMessage +
    /// persisted Role::User row); the transcript prints it once, as
    /// user - never echoed as an assistant line. An imported run's
    /// persisted-only user row still prints.
    #[test]
    fn transcript_text_never_echoes_the_prompt_as_assistant() {
        use pantheon_api::message::Message;
        let entry = |id: i64, event: Event| pantheon_storage::LedgerEntry {
            id,
            run_id: "run-1".to_string(),
            seq: id,
            run_seq: id,
            version: 1,
            ts_ms: id,
            event,
        };
        let live = vec![
            entry(
                1,
                Event::UserMessage {
                    run_id: "run-1".to_string(),
                    text: "do work".to_string(),
                },
            ),
            entry(
                2,
                Event::AssistantMessage {
                    run_id: "run-1".to_string(),
                    message: Message::user("do work"),
                },
            ),
            entry(
                3,
                Event::AssistantMessage {
                    run_id: "run-1".to_string(),
                    message: Message::assistant("done"),
                },
            ),
        ];
        assert_eq!(transcript_text(&live), "user: do work\nassistant: done");
        let imported = vec![entry(
            1,
            Event::AssistantMessage {
                run_id: "run-1".to_string(),
                message: Message::user("old prompt"),
            },
        )];
        assert_eq!(transcript_text(&imported), "user: old prompt");
    }

    /// Anonymous subagents carry no `--agent` flag: the child runs
    /// anonymous instead of failing on a profile that was never declared.
    #[test]
    fn anonymous_swarm_child_gets_no_agent_flag() {
        assert_eq!(agent_flag_for(""), None);
        let argv = swarm_child_argv("run-1", None, false);
        assert!(
            !argv.contains(&"--agent"),
            "anonymous child argv must not name a profile: {argv:?}"
        );
        assert_eq!(
            argv,
            vec![
                "run",
                "--taskID",
                "run-1",
                "--say",
                "-",
                "--deliver",
                "session"
            ]
        );
    }

    /// A named profile runs as that profile. Declaration is checked at
    /// swarm creation (`create` refuses an undeclared name with a 400),
    /// so by the time a worker spawns a child the name is already known
    /// good - the flag does not re-check the config here. An undeclared
    /// name never reaches a worker: subagents are what you get when no
    /// profiles are given (count mode), not a fallback for a misspelled
    /// name.
    #[test]
    fn declared_profile_swarm_child_gets_its_agent_flag() {
        assert_eq!(
            agent_flag_for("nyx"),
            Some("nyx".to_string()),
            "a named profile keeps its flag"
        );
        let argv = swarm_child_argv("run-1", Some("nyx"), false);
        assert_eq!(
            argv,
            vec![
                "run",
                "--taskID",
                "run-1",
                "--say",
                "-",
                "--agent",
                "nyx",
                "--deliver",
                "session"
            ]
        );
    }

    #[test]
    fn recorded_pid_survives_a_new_worker_instance() {
        let dir = std::env::temp_dir().join(format!(
            "pantheon-swarm-pids-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        let first = SubprocessWorker::new(dir.clone());
        first.record_pid("run-1", 4242);
        let second = SubprocessWorker::new(dir.clone());
        assert_eq!(second.recorded_pid("run-1"), Some(4242));
        second.clear_recorded_pid("run-1");
        assert_eq!(second.recorded_pid("run-1"), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
