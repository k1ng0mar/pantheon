//! Run lifecycle, quotas, recovery, and checkpointing.
//!
//! A run writes its events as it goes, so a process restart can pick it back
//! up. This crate also owns the JSON-RPC and AG-UI runtime paths.

/// Best-effort stderr diagnostic. Rust's `eprintln!` panics when the
/// write fails (closed pipe, full disk); on a long-lived server that
/// panic lands in a request thread and kills the connection. This
/// never panics: the message is dropped when stderr is unwritable.
/// Defined before the modules so every child module sees it.
macro_rules! log_warn {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stderr(), $($arg)*);
    }};
}

/// Loop-hygiene gate: refuses the third consecutive identical tool call
/// with a model-visible change-approach reason (dsh steal, plan doc §10).
pub mod session;

pub mod capacity;
mod control_group;
/// The host side of Design Studio: the browser renderer and the `[verify]`
/// critic the `design_*` tools run against, each wired only when the
/// operator granted it.
pub mod design_host;
mod orchestration_group;
pub mod prompt;
mod support_group;
pub use control_group::agui;
pub use control_group::agui::{
    dispatcher_for, dispatcher_for_with_hint, dispatcher_for_with_hint_and_base,
    dispatcher_for_with_hint_and_host,
};
pub use control_group::agui_serve;
pub use control_group::agui_serve::{remember_thread, snapshot_frames};
pub use control_group::computer;
pub use control_group::desktop_takeover;
pub use orchestration_group::delegate_budget;
pub use orchestration_group::harness;
pub use orchestration_group::judge;
pub use orchestration_group::operation;
pub use orchestration_group::operation::{
    run_tool_operation, DurableOperationRunner, JsonToolAdapter, ToolOperationAdapter,
};
pub use orchestration_group::partial_handoff;
pub use orchestration_group::pipeline;
pub use orchestration_group::pipeline::{run_model_stage, StageEvaluator, StageExecutor};
pub use orchestration_group::pipeline_runner;
pub use orchestration_group::pipeline_runner::{PipelineOutcome, PipelineRunner};
pub use orchestration_group::swarm;
pub use orchestration_group::swarm_exec;
pub use orchestration_group::swarm_persist;
pub use orchestration_group::temporal;
use pantheon_api::error::{Layer, PantheonError};
use pantheon_api::events::Event;
pub use pantheon_storage::LostLeaseError;
use pantheon_storage::{
    Ledger, Operation, OperationStatus, OperationStore, RunLease, RunLeaseStore,
};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::time::Duration;
pub use support_group::agent_runtime;
pub use support_group::agent_runtime::{profile_err, AgentRuntime};
pub use support_group::context_files;
pub use support_group::loop_guard;
pub use support_group::nightly_tools;
pub use support_group::project_instructions;
pub use support_group::rpc;
pub use support_group::rpc::{Dispatcher, Id, MethodHandler, Request, Response, RpcError};
pub use support_group::skill_exec_tool;
pub use support_group::tool_config;
pub use support_group::tool_config::ComputerToolConfig;
pub use support_group::tool_config::{
    browser_backend_config, build_browser_backend, resolve_browser_section, BrowserToolConfig,
    CamofoxToolConfig, WebsearchToolConfig,
};
pub use support_group::watchdog;

/// A subscriber to the run's event stream. Cheap to clone, shared across threads.
pub type EventObserver = std::sync::Arc<dyn Fn(&Event) + Send + Sync>;
pub use support_group::watchdog::{TurnWatchdog, WatchdogAction};

/// Default approval time-to-live: a parked approval request expires 24h
/// after it was raised. Stale decisions are dangerous - the run's context
/// (files, world state, the operator's intent) has moved on. Override
/// with `PANTHEON_APPROVAL_TTL_MS`.
pub const APPROVAL_TTL_MS: i64 = 24 * 60 * 60 * 1000;

/// Pure expiry predicate, kept separate so it is unit-testable without a
/// ledger. `requested_ts_ms` is the ledger ts_ms of the scope's
/// `ApprovalRequested`; `now_ms` is the current unix millis.
pub fn approval_request_expired(requested_ts_ms: i64, now_ms: i64, ttl_ms: i64) -> bool {
    now_ms.saturating_sub(requested_ts_ms) > ttl_ms
}

/// The configured approval TTL: `PANTHEON_APPROVAL_TTL_MS` when set to a
/// positive integer, else [`APPROVAL_TTL_MS`].
pub fn approval_ttl_ms() -> i64 {
    std::env::var("PANTHEON_APPROVAL_TTL_MS")
        .ok()
        .and_then(|v| v.parse::<i64>().ok())
        .filter(|v| *v > 0)
        .unwrap_or(APPROVAL_TTL_MS)
}

fn rerr(code: &str, cause: String) -> PantheonError {
    PantheonError::new(
        code,
        Layer::Runtime,
        false,
        cause,
        "check runtime state and ledger",
        "",
    )
}

/// Confirm `pid` really is the turn child for `run_id`: on Linux its
/// `/proc` cmdline must contain `--taskID <run_id>`. PID numbers alone
/// are never treated as ownership - a recycled PID must not be
/// signaled. The dashboard spawns turn children as
/// `pantheon run --taskID <run_id> --say ...`, so the flag is always
/// present on a genuine turn child.
#[cfg(target_os = "linux")]
fn verify_turn_child(run_id: &str, pid: u32) -> Result<(), PantheonError> {
    let cmdline = std::fs::read(format!("/proc/{pid}/cmdline")).map_err(|_| {
        rerr(
            "RT_NO_TURN",
            format!("turn process {pid} for run {run_id} is gone"),
        )
    })?;
    let mut args = cmdline.split(|b| *b == 0);
    let mut owned = false;
    while let Some(arg) = args.next() {
        if arg == b"--taskID" {
            owned = args.next().is_some_and(|v| v == run_id.as_bytes());
            break;
        }
    }
    if owned {
        Ok(())
    } else {
        Err(rerr(
            "RT_NO_TURN",
            format!("pid {pid} is not run {run_id}'s turn child"),
        ))
    }
}

/// Non-Linux: no `/proc` cmdline to check against. The caller recorded
/// the PID at spawn and the active-lease check in `kill_run_turn`
/// already gates the kill.
#[cfg(not(target_os = "linux"))]
fn verify_turn_child(_run_id: &str, _pid: u32) -> Result<(), PantheonError> {
    Ok(())
}

/// Supervisor handle. Cheap to clone, safe to share.
#[derive(Clone)]
pub struct Supervisor {
    inner: Arc<SupervisorInner>,
}

/// Guard returned by `register_observer`. Removes the observer on drop
/// by pointer identity, so multiple observers coexist safely.
pub struct ObserverGuard {
    supervisor: Supervisor,
    cb: std::sync::Arc<dyn Fn(&Event) + Send + Sync>,
}

impl Drop for ObserverGuard {
    fn drop(&mut self) {
        if let Ok(mut observers) = self.supervisor.inner.observers.lock() {
            if let Some(pos) = observers.iter().position(|o| Arc::ptr_eq(o, &self.cb)) {
                observers.remove(pos);
            }
        }
    }
}

struct SupervisorInner {
    ledger: Ledger,
    operations: OperationStore,
    leases: RunLeaseStore,
    /// Session search index (FTS5 sidecar in the ledger file). Every
    /// emitted message/tool/title event is chunked and indexed here so
    /// the `session_search` tool can find past work without a model call.
    search: std::sync::Arc<pantheon_storage::search::SessionSearch>,
    /// Embeddings client for the opt-in vector recall layer. `None` is
    /// the default: indexing and search are keyword-only (FTS5/BM25)
    /// unless an `[embeddings]` auxiliary is pinned and `Session::new`
    /// attaches its client via `set_embedder`.
    embedder: std::sync::Mutex<Option<std::sync::Arc<pantheon_providers::embeddings::EmbedClient>>>,
    data_dir: PathBuf,
    /// Where tools put their own state (safewrite journals, codegraph cache,
    /// screenshots, git-undo snapshots). Equal to `data_dir` for a durable
    /// session; a throwaway directory for a temporary chat, so a temp turn
    /// cannot leave tool residue in the real data dir.
    state_dir: PathBuf,
    lease_id: String,
    /// Live observers (TUI, gateway, tests). Called after each successful
    /// ledger append. Registration is via `register_observer` on the
    /// handle; the list itself lives behind a mutex because registration
    /// happens while runs are already in flight.
    observers: std::sync::Mutex<Vec<EventObserver>>,
    /// In-flight MCP elicitation requests, keyed by synthetic call id.
    /// The tool thread blocks on the receiver; the TUI's existing clarify
    /// answer path sends through the map before falling back to the
    /// ledger-based ask_user path.
    elicitations: std::sync::Mutex<HashMap<String, mpsc::Sender<String>>>,
    next_elicitation: AtomicU64,
    /// Claims this supervisor holds, keyed by run. Empty for read-mostly
    /// supervisors (an RPC handler that only cancels or reads), which is why
    /// plain `emit` still exists. A map, not a slot: a `/btw` background turn
    /// and the foreground turn can be in flight together.
    writer: std::sync::Mutex<HashMap<String, pantheon_storage::WriterClaim>>,
    /// Removes the temporary state dir when the last supervisor handle drops.
    /// Declared last so it is dropped after the tools that hold paths into it.
    ephemeral_state: Option<TempStateDir>,
}

/// Owns a throwaway state directory and deletes it on drop.
struct TempStateDir(PathBuf);

impl Drop for TempStateDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Holds a run lease until the work scope exits.  Dropping the guard is the
/// normal release path; a hard crash intentionally leaves the row behind so
/// another supervisor can take it over only after expiry.
pub struct RunLeaseGuard {
    supervisor: Supervisor,
    run_id: String,
    stop: Arc<std::sync::atomic::AtomicBool>,
    lost: Arc<std::sync::atomic::AtomicBool>,
    heartbeat: Option<std::thread::JoinHandle<()>>,
}

/// A pre-state hash recorded when a file-writing tool call parked for
/// approval. Used to detect stale grants: if the file's contents changed
/// between park and resume, the grant is refused.
#[derive(Debug, Clone)]
pub struct PreStateRecord {
    pub scope: String,
    pub path: String,
    pub sha256: String,
}

impl RunLeaseGuard {
    /// Acquire a run lease or fail. There is deliberately no panicking
    /// constructor: a busy lease is a normal operational condition, not a
    /// programmer error, and callers must handle it.
    pub fn try_new(
        supervisor: Supervisor,
        run_id: impl Into<String>,
    ) -> Result<Self, PantheonError> {
        let run_id = run_id.into();
        supervisor.assert_lease(&run_id).map_err(|e| {
            PantheonError::new(
                "LOST_LEASE",
                Layer::Runtime,
                true,
                e.to_string(),
                "acquire the run lease before starting work",
                "",
            )
        })?;
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let lost = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let interval =
            Duration::from_millis((supervisor.lease_ttl_ms() / 3).clamp(50, 1_000) as u64);
        let hb_supervisor = supervisor.clone();
        let hb_run_id = run_id.clone();
        let hb_stop = Arc::clone(&stop);
        let hb_lost = Arc::clone(&lost);
        let heartbeat = std::thread::spawn(move || {
            while !hb_stop.load(std::sync::atomic::Ordering::Acquire) {
                std::thread::sleep(interval);
                if hb_stop.load(std::sync::atomic::Ordering::Acquire) {
                    break;
                }
                if hb_supervisor.renew_lease(&hb_run_id).is_err() {
                    hb_lost.store(true, std::sync::atomic::Ordering::Release);
                    break;
                }
                // The ledger is the cancellation mailbox. A request from a
                // different Supervisor can safely ask the lease holder to stop
                // its process groups without that requester ever signaling a
                // potentially reused PGID.
                if matches!(
                    hb_supervisor
                        .ledger_status(&hb_run_id)
                        .ok()
                        .flatten()
                        .as_deref(),
                    Some("canceled")
                ) {
                    let _ = hb_supervisor.terminate_owned_process_groups(&hb_run_id);
                    let _ = hb_supervisor.settle_run_operation_cancellations(
                        &hb_run_id,
                        "run cancellation observed by lease holder",
                    );
                }
            }
        });
        Ok(Self {
            supervisor,
            run_id,
            stop,
            lost,
            heartbeat: Some(heartbeat),
        })
    }
    pub fn run_id(&self) -> &str {
        &self.run_id
    }
    pub fn is_healthy(&self) -> bool {
        !self.lost.load(std::sync::atomic::Ordering::Acquire)
            && self.supervisor.assert_lease(&self.run_id).is_ok()
    }
    /// The lease-lost flag (`true` once the heartbeat failed to renew).
    pub fn lost_flag(&self) -> Arc<std::sync::atomic::AtomicBool> {
        Arc::clone(&self.lost)
    }
}

impl Drop for RunLeaseGuard {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Release);
        if let Some(handle) = self.heartbeat.take() {
            let _ = handle.join();
        }
        // Do not signal a persisted PGID after losing the lease: the number may
        // have been reused by a replacement supervisor.
        if self.supervisor.assert_lease(&self.run_id).is_ok() {
            let _ = self.supervisor.terminate_owned_process_groups(&self.run_id);
        }
        let _ = self.supervisor.release_lease(&self.run_id);
    }
}

impl Supervisor {
    pub fn open(data_dir: PathBuf) -> Result<Self, PantheonError> {
        std::fs::create_dir_all(&data_dir).map_err(|e| rerr("RT_MKDIR", e.to_string()))?;
        let ledger = Ledger::open(&data_dir.join("ledger.db"))?;
        // Keep operations and leases in the same SQLite file as the event
        // ledger. Separate connections are safe because each store owns its
        // mutex and SQLite provides the cross-connection CAS semantics.
        let operations = OperationStore::open(&data_dir.join("ledger.db"))?;
        let leases = RunLeaseStore::open(&data_dir.join("ledger.db"))?;
        let search = std::sync::Arc::new(pantheon_storage::search::SessionSearch::open(
            &data_dir.join("ledger.db"),
        )?);
        let lease_id = format!("lease_{}_{}", std::process::id(), new_run_id());
        let supervisor = Self::from_stores(
            data_dir.clone(),
            data_dir,
            ledger,
            operations,
            leases,
            search,
            lease_id,
            None,
        );
        supervisor.startup_recovery();
        Ok(supervisor)
    }

    /// One factory for both constructors: durable and ephemeral differ only in
    /// which stores and paths they pass, and duplicating the literal is how the
    /// two drift.
    #[allow(clippy::too_many_arguments)]
    fn from_stores(
        data_dir: PathBuf,
        state_dir: PathBuf,
        ledger: Ledger,
        operations: OperationStore,
        leases: RunLeaseStore,
        search: Arc<pantheon_storage::search::SessionSearch>,
        lease_id: String,
        ephemeral_state: Option<TempStateDir>,
    ) -> Self {
        Self {
            inner: Arc::new(SupervisorInner {
                ledger,
                operations,
                leases,
                data_dir,
                state_dir,
                lease_id,
                search,
                embedder: std::sync::Mutex::new(None),
                observers: std::sync::Mutex::new(Vec::new()),
                elicitations: std::sync::Mutex::new(HashMap::new()),
                next_elicitation: AtomicU64::new(1),
                writer: std::sync::Mutex::new(HashMap::new()),
                ephemeral_state,
            }),
        }
    }

    /// A supervisor for a temporary chat: identical runtime, but every store
    /// lives only in this process. Dropping the session destroys the transcript.
    /// `data_dir` is still carried for config and skill lookups; it is never
    /// created or written to.
    pub fn open_ephemeral(data_dir: PathBuf) -> Result<Self, PantheonError> {
        let ledger = Ledger::open_in_memory()?;
        let operations = OperationStore::open_in_memory()?;
        let leases = RunLeaseStore::open_in_memory()?;
        let search =
            std::sync::Arc::new(pantheon_storage::search::SessionSearch::open_in_memory()?);
        let lease_id = format!("ephemeral_{}_{}", std::process::id(), new_run_id());
        let state_dir = std::env::temp_dir().join(format!(
            "pantheon-ephemeral-state-{}-{}",
            std::process::id(),
            new_run_id()
        ));
        // Owner-only directory under the shared temp dir: create it fresh
        // with mode 0700 rather than inheriting the umask.
        {
            #[allow(unused_mut)]
            let mut builder = std::fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            builder
                .create(&state_dir)
                .map_err(|e| rerr("RT_MKDIR", e.to_string()))?;
        }
        let ephemeral_state = Some(TempStateDir(state_dir.clone()));
        Ok(Self::from_stores(
            data_dir,
            state_dir,
            ledger,
            operations,
            leases,
            search,
            lease_id,
            ephemeral_state,
        ))
    }

    /// Data dirs this process has already run startup recovery for.
    /// `Supervisor::open` happens per RPC in the AG-UI path and all over
    /// the TUI; the crash-orphan sweep is a once-per-process-per-dir
    /// affair, and the sweep itself is idempotent (only `running` runs
    /// with no live lease are settled), so a re-run would just find
    /// nothing.
    fn startup_recovered_dirs(
    ) -> &'static std::sync::Mutex<std::collections::HashSet<std::path::PathBuf>> {
        static DIRS: std::sync::OnceLock<
            std::sync::Mutex<std::collections::HashSet<std::path::PathBuf>>,
        > = std::sync::OnceLock::new();
        DIRS.get_or_init(|| std::sync::Mutex::new(std::collections::HashSet::new()))
    }

    /// Settle crash-orphaned runs once per process per data dir: runs
    /// whose status is still `running` but whose lease has expired
    /// (the driver died mid-turn) are parked `awaiting_input` with a
    /// recovery summary, so they wait for an explicit operator resume or
    /// discard instead of silently re-running. Live-lease runs and
    /// `awaiting_approval` parks are never touched (see
    /// [`Ledger::settle_expired_runs`]).
    ///
    /// Best-effort: a failed sweep must never prevent the daemon from
    /// starting, so errors are logged and dropped. This is the storage
    /// half of startup recovery; the gateway daemon startup also calls
    /// [`Supervisor::settle_expired_runs`] directly for an explicit
    /// once-at-boot sweep.
    fn startup_recovery(&self) {
        let already = Self::startup_recovered_dirs()
            .lock()
            .map(|mut set| !set.insert(self.inner.data_dir.clone()))
            .unwrap_or(true);
        if already {
            return;
        }
        // A turn child spawned for one admitted run must not park that
        // run in its own startup sweep (see settle_expired_runs_except).
        let own_run = std::env::var("PANTHEON_TURN_CHILD_RUN")
            .ok()
            .filter(|v| !v.is_empty());
        match self.ledger().settle_expired_runs_except(own_run.as_deref()) {
            Ok(settled) if !settled.is_empty() => {
                log_warn!(
                    "startup recovery: parked {} crash-orphaned run(s) awaiting operator input: {}",
                    settled.len(),
                    settled.join(", ")
                );
                let suspended: Vec<&String> = settled
                    .iter()
                    .filter(|id| self.ledger().auto_suspended(id).unwrap_or(false))
                    .collect();
                if !suspended.is_empty() {
                    log_warn!(
                        "startup recovery: auto-suspended after repeated restarts: {}",
                        suspended
                            .iter()
                            .map(|s| s.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    );
                }
            }
            Err(e) => {
                log_warn!("startup recovery: settle_expired_runs failed: {e}");
            }
            _ => {}
        }
        // Swarms whose process died mid-run still say "running" on disk:
        // flip them to "interrupted" so they show the crash and can be
        // resumed, instead of looking live forever.
        let interrupted =
            crate::swarm_persist::reconcile_interrupted_manifests(&self.inner.data_dir);
        if !interrupted.is_empty() {
            log_warn!(
                "startup recovery: {} interrupted swarm(s): {}",
                interrupted.len(),
                interrupted.join(", ")
            );
        }
        // Delegation budgets spent before the crash: restore the counters
        // so a restarted tree cannot re-spend its full budget.
        match self.restore_delegate_budgets() {
            Ok(restored) if !restored.is_empty() => {
                log_warn!(
                    "startup recovery: restored {} delegation budget(s)",
                    restored.len()
                );
            }
            Err(e) => {
                log_warn!("startup recovery: restore_delegate_budgets failed: {e}");
            }
            _ => {}
        }
    }
    /// Shared handle to the session search index (for tool wiring).
    pub fn shared_search(&self) -> std::sync::Arc<pantheon_storage::search::SessionSearch> {
        std::sync::Arc::clone(&self.inner.search)
    }

    /// The embeddings client used to index chunks, or None when no
    /// embeddings auxiliary is configured. The search tool needs the same
    /// client to embed a query: indexing and querying with different
    /// embedders would make the vector scores meaningless.
    pub fn shared_embedder(
        &self,
    ) -> Option<std::sync::Arc<pantheon_providers::embeddings::EmbedClient>> {
        self.inner.embedder.lock().ok().and_then(|g| g.clone())
    }

    /// Attach the embeddings client resolved from the session's model
    /// policy. Called by `Session::new` only when an `[embeddings]`
    /// auxiliary is pinned; without one, indexing stays keyword-only.
    pub fn set_embedder(&self, client: pantheon_providers::embeddings::EmbedClient) {
        if let Ok(mut slot) = self.inner.embedder.lock() {
            *slot = Some(std::sync::Arc::new(client));
        }
    }
    fn ledger(&self) -> &Ledger {
        &self.inner.ledger
    }

    /// Scrub a secrets broker's handed-out values from everything this
    /// supervisor's ledger stores, on top of the known-format redactor
    /// (audit SEC-16, decision D2).
    pub fn install_ledger_redaction(
        &self,
        registry: std::sync::Arc<pantheon_secrets::RedactionRegistry>,
    ) {
        self.ledger()
            .set_redactor(std::sync::Arc::new(move |text: &str| registry.scrub(text)));
    }
    pub fn data_dir(&self) -> &PathBuf {
        &self.inner.data_dir
    }

    /// Where tools write their own state. Same as `data_dir` for durable
    /// sessions, a throwaway directory for temporary chats.
    pub fn state_dir(&self) -> &PathBuf {
        &self.inner.state_dir
    }

    /// True for a temporary-chat supervisor whose state dir is throwaway.
    pub fn is_ephemeral(&self) -> bool {
        self.inner.ephemeral_state.is_some()
    }

    /// The stable lease identity owned by this supervisor handle.
    pub fn lease_id(&self) -> &str {
        &self.inner.lease_id
    }

    /// Default lease lifetime. Short enough for a crashed process to be recovered by
    /// the next session.
    pub fn lease_ttl_ms(&self) -> i64 {
        std::env::var("PANTHEON_RUN_LEASE_TTL_MS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(30_000)
    }

    pub fn operations(&self) -> &OperationStore {
        &self.inner.operations
    }

    pub fn acquire_lease(&self, run_id: &str) -> Result<RunLease, PantheonError> {
        let lease = self
            .inner
            .leases
            .acquire(run_id, &self.inner.lease_id, self.lease_ttl_ms())?
            .ok_or_else(|| {
                rerr(
                    "RT_LEASE_BUSY",
                    format!("run {run_id} is owned by another supervisor"),
                )
            })?;
        // Mirror the bumped epoch onto the run row so fenced appends can
        // tell the epoch moved (the lease store is authoritative; a failed
        // mirror must not pretend the lease was not won, so it only logs).
        if let Err(e) = self.ledger().set_owner_epoch(run_id, lease.owner_epoch) {
            log_warn!("owner epoch mirror: {e}");
        }
        Ok(lease)
    }

    pub fn renew_lease(&self, run_id: &str) -> Result<RunLease, PantheonError> {
        self.inner
            .leases
            .renew(run_id, &self.inner.lease_id, self.lease_ttl_ms())
    }

    pub fn release_lease(&self, run_id: &str) -> Result<bool, PantheonError> {
        self.inner.leases.release(run_id, &self.inner.lease_id)
    }

    pub fn assert_lease(&self, run_id: &str) -> Result<RunLease, LostLeaseError> {
        self.inner.leases.assert_owned(run_id, &self.inner.lease_id)
    }

    /// The owner epoch recorded for `run_id`, or `None` when the run was
    /// never leased. The epoch survives lease release (the lease row is
    /// expired in place), so a parked run still has one.
    pub fn owner_epoch(&self, run_id: &str) -> Result<Option<i64>, PantheonError> {
        self.inner.leases.owner_epoch(run_id)
    }

    /// Refuse work from a holder of a superseded owner epoch. `expected`
    /// is the epoch the caller held when it last owned the run; a lease
    /// acquisition or takeover since then bumps the recorded epoch and
    /// this fails with `RT_STALE_EPOCH`. A run that was never leased
    /// records no epoch, so only `0` passes for it.
    pub fn assert_owner_epoch(&self, run_id: &str, expected: i64) -> Result<(), PantheonError> {
        match self.owner_epoch(run_id)? {
            Some(current) if current == expected => Ok(()),
            Some(current) => Err(rerr(
                "RT_STALE_EPOCH",
                format!(
                    "run {run_id} owner epoch is {current}, caller held {expected}; the run was taken over"
                ),
            )),
            None if expected == 0 => Ok(()),
            None => Err(rerr(
                "RT_STALE_EPOCH",
                format!(
                    "run {run_id} has no recorded owner epoch, caller held {expected}; the run was taken over"
                ),
            )),
        }
    }

    /// Persist cancellation intent, terminate every process group owned by
    /// the run lease, then settle the operation as canceled. This is the
    /// operation-level form of `cancel_run`.
    pub fn cancel_operation_with_groups(
        &self,
        operation_id: &str,
        run_id: &str,
        reason: impl Into<String>,
    ) -> Result<Operation, PantheonError> {
        let reason = reason.into();
        let current = self.inner.operations.get(operation_id)?.ok_or_else(|| {
            rerr(
                "OPERATION_NOT_FOUND",
                format!("operation {operation_id} not found"),
            )
        })?;
        let linked_run = current
            .state
            .get("request")
            .and_then(|request| request.get("run_id"))
            .and_then(|run_id| run_id.as_str())
            == Some(run_id)
            || operation_id.starts_with(&format!("{run_id}:"));
        if !linked_run {
            return Err(rerr(
                "OPERATION_RUN_MISMATCH",
                format!("operation {operation_id} is not owned by run {run_id}"),
            ));
        }
        let canceling = self.cancel_operation(operation_id, reason.clone())?;
        if canceling.status.is_terminal() {
            return Ok(canceling);
        }
        self.terminate_owned_process_groups(run_id)?;
        let mut state = canceling.state.as_object().cloned().unwrap_or_default();
        state.insert("phase".into(), serde_json::Value::String("canceled".into()));
        state.insert("reason".into(), serde_json::Value::String(reason));
        self.inner.operations.cancel(
            operation_id,
            canceling.version,
            serde_json::Value::Object(state),
        )
    }

    /// Start a run only after winning its lease.  Callers doing actual work
    /// should use this instead of `start_run`.
    pub fn start_run_with_lease(&self, run_id: &str) -> Result<(bool, RunLease), PantheonError> {
        let lease = self.acquire_lease(run_id)?;
        match self.start_run(run_id) {
            Ok(recovered) => Ok((recovered, lease)),
            Err(error) => {
                let _ = self.release_lease(run_id);
                Err(error)
            }
        }
    }

    pub fn create_operation(
        &self,
        id: impl Into<String>,
        operation_type: impl Into<String>,
        state: serde_json::Value,
    ) -> Result<Operation, PantheonError> {
        self.inner.operations.create(id, operation_type, state)
    }

    pub fn operation(&self, id: &str) -> Result<Option<Operation>, PantheonError> {
        self.inner.operations.get(id)
    }

    /// Persist cancellation intent before a caller performs process-group
    /// termination. A second call settles the already-canceling operation.
    pub fn cancel_operation(
        &self,
        id: &str,
        reason: impl Into<String>,
    ) -> Result<Operation, PantheonError> {
        let op = self
            .inner
            .operations
            .get(id)?
            .ok_or_else(|| rerr("OPERATION_NOT_FOUND", format!("operation {id} not found")))?;
        if op.status.is_terminal() {
            return Ok(op);
        }
        let mut state = op.state.as_object().cloned().unwrap_or_default();
        state.insert(
            "cancel_reason".into(),
            serde_json::Value::String(reason.into()),
        );
        let state = serde_json::Value::Object(state);
        if op.status == OperationStatus::Canceling {
            Ok(op)
        } else {
            self.inner.operations.request_cancel(id, op.version, state)
        }
    }
    /// Start a run. If a previous ledger shows it unfinished, emit RunRecovered.
    /// A run parked on approval is NOT recoverable into a fresh chat: the
    /// caller must resume() or grant() first, never start over it.
    ///
    /// Goes through `emit`, not a bare ledger append, so live observers (TUI,
    /// the hook bridge) see the run boundary. Appending directly would make
    /// `RunStarted` invisible to every subscriber while still durable - the
    /// exact "durable but unobserved" split the observer contract forbids.
    pub fn start_run(&self, run_id: &str) -> Result<bool, PantheonError> {
        let status = self.ledger().status(run_id)?;
        let recovered = matches!(status.as_deref(), Some("running"));
        self.emit(Event::RunStarted {
            run_id: run_id.into(),
        })?;
        if recovered {
            self.emit(Event::RunRecovered {
                run_id: run_id.into(),
            })?;
        }
        Ok(recovered)
    }
    /// Claim this run's event stream for the current turn.
    ///
    /// Refused when a *live* claim exists for the run (`LEDGER_WRITER_BUSY`,
    /// naming the pid), which is what stops two processes - or a resumed
    /// session next to a running one - from interleaving a transcript. A claim
    /// left by a crashed process is taken over.
    pub fn claim_writer(
        &self,
        run_id: &str,
    ) -> Result<pantheon_storage::WriterClaim, PantheonError> {
        let token = format!("{}-{}", std::process::id(), new_scoped_id("w"));
        // Stamp the claim with the current lease epoch: the turn's
        // fenced appends carry it, and a takeover after this point
        // bumps the epoch and fences the old writer out. No lease
        // held yet reads as epoch 0; `chat_turn` acquires the lease
        // before claiming, so a turn always claims under its own epoch.
        let owner_epoch = self
            .inner
            .leases
            .owner_epoch(run_id)
            .ok()
            .flatten()
            .unwrap_or(0);
        let claim = self.ledger().claim_writer(
            run_id,
            &token,
            i64::from(std::process::id()),
            WRITER_CLAIM_STALE_MS,
            owner_epoch,
        )?;
        if let Ok(mut held) = self.inner.writer.lock() {
            held.insert(run_id.to_string(), claim.clone());
        }
        Ok(claim)
    }

    /// Give one run's claim back, if this supervisor still holds it.
    pub fn release_writer(&self, run_id: &str) {
        let held = self
            .inner
            .writer
            .lock()
            .ok()
            .and_then(|mut held| held.remove(run_id));
        if let Some(claim) = held {
            let _ = self.ledger().release_writer(&claim.run_id, &claim.token);
        }
    }

    /// The claim this supervisor currently holds for `run_id`.
    pub fn writer_token(&self, run_id: &str) -> Option<String> {
        self.inner
            .writer
            .lock()
            .ok()
            .and_then(|held| held.get(run_id).map(|c| c.token.clone()))
    }

    /// Record one model attempt. Best-effort: attempt bookkeeping must never
    /// fail a turn that otherwise succeeded.
    pub fn record_model_attempt(&self, attempt: pantheon_storage::ModelAttempt) {
        if let Err(e) = self.ledger().record_model_attempt(&attempt) {
            log_warn!("model attempt record: {e}");
        }
    }

    /// Attempts recorded for one run, oldest first.
    pub fn model_attempts(
        &self,
        run_id: &str,
    ) -> Result<Vec<pantheon_storage::ModelAttempt>, PantheonError> {
        self.ledger().model_attempts(run_id)
    }

    pub fn emit(&self, ev: Event) -> Result<(), PantheonError> {
        // A turn executor fences every append for the run it claimed; an
        // append after the claim is gone fails instead of landing in a
        // transcript that has moved on.
        let ev_run = pantheon_storage::ledger::run_id_of(&ev);
        let held = self
            .inner
            .writer
            .lock()
            .ok()
            .and_then(|held| held.get(ev_run).cloned());
        let entry = match &held {
            Some(claim) => self
                .ledger()
                .append_fenced(&ev, &claim.token, claim.owner_epoch)?,
            None => self.ledger().append(&ev)?,
        };
        // Index for session search (best-effort: a failed index write must
        // never break the run, same contract as observers). The chunk is
        // indexed under the seq append() returned for this event - never
        // recomputed via max_seq(), which would race with concurrent
        // writers and index the text under another chunk's id.
        if let Err(e) = self.index_for_search(&ev, entry.seq) {
            log_warn!("session search index: {e}");
        }
        // Fan out to live observers after the durable write. Observer
        // failures must never break the run: the ledger is the contract,
        // observers are best-effort views.
        if let Ok(observers) = self.inner.observers.lock() {
            for cb in observers.iter() {
                cb(&ev);
            }
        }
        Ok(())
    }
    /// Chunk-and-index one event into the session search sidecar. Only
    /// content-bearing events are indexed; bookkeeping events (started,
    /// completed, approvals) carry no searchable text.
    ///
    /// `seq` must be the seq `Ledger::append` returned for this event. It
    /// is a parameter (not recomputed via `max_seq()`) because recomputing
    /// races with concurrent writers: another chunk can land between the
    /// append and the index write, silently indexing the text under the
    /// wrong chunk id.
    fn index_for_search(&self, ev: &Event, seq: i64) -> Result<(), PantheonError> {
        use pantheon_api::events::Event as E;
        use pantheon_providers::embeddings::EmbedderClient;
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        let (run_id, kind, text) = match ev {
            E::AssistantMessage { run_id, message } => (run_id, "message", message.content.clone()),
            E::ToolMessage { run_id, message } => (run_id, "tool", message.content.clone()),
            E::SessionTitled { run_id, title, .. } => (run_id, "title", title.clone()),
            _ => return Ok(()),
        };
        // Same scrubbing as the ledger row: the search sidecar lives in the
        // same database file (audit SEC-16).
        let text = self.ledger().scrub_text(&text);
        let chunk = pantheon_storage::search::SessionChunk {
            chunk_id: format!("{run_id}:{seq}:{kind}"),
            run_id: run_id.clone(),
            seq,
            kind: kind.into(),
            text: text.clone(),
            ts_ms: ts,
        };
        // Embed only via an attached client (a pinned `[embeddings]`
        // auxiliary). No client = no vector for this chunk: the FTS5
        // index is the default recall layer. A failed embed likewise
        // degrades this chunk to lexical-only - indexing never breaks
        // the run.
        let attached = self
            .inner
            .embedder
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(std::sync::Arc::clone));
        let embedding = match attached {
            Some(client) => client
                .embed(std::slice::from_ref(&text))
                .ok()
                .and_then(|mut v| v.drain(..).next())
                .map(|e| e.vec),
            None => None,
        };
        self.inner
            .search
            .index_with_embedding(&chunk, embedding.as_deref())
    }

    /// Register a live event observer (TUI, gateway). Returns a handle
    /// that removes the observer when dropped.
    ///
    /// # Locking contract - read before writing an observer
    ///
    /// Observers are invoked while the supervisor's observer lock is held (see
    /// `emit`). An observer callback therefore has to:
    ///
    /// * be fast and non-blocking (the only current observer is a
    ///   non-blocking `mpsc::Sender::send` into the TUI event loop),
    /// * never block on a mutex another thread holds,
    /// * never call back into the `Supervisor` (`emit`, `register_observer`,
    ///   dropping its own `ObserverGuard`, ...) - `std::sync::Mutex` is not
    ///   reentrant, so this self-deadlocks,
    /// * never panic across the FFI-free boundary in a way that poisons the
    ///   lock for every later emit.
    ///
    /// A blocking observer would freeze the emitting thread, which is the
    /// agent loop worker, not the UI. Do not turn this into a synchronous
    /// callback path; if you need work done off the emit path, queue it and
    /// process it elsewhere.
    pub fn register_observer(
        &self,
        cb: std::sync::Arc<dyn Fn(&Event) + Send + Sync>,
    ) -> ObserverGuard {
        if let Ok(mut observers) = self.inner.observers.lock() {
            observers.push(cb.clone());
        }
        ObserverGuard {
            supervisor: self.clone(),
            cb,
        }
    }
    /// Terminal run boundary. Routed through `emit` so `on_session_end` (and
    /// the TUI) observe completion; a bare append would make the run finish
    /// durably while every live subscriber still believed it was running.
    pub fn complete(&self, run_id: &str) -> Result<(), PantheonError> {
        self.emit(Event::RunCompleted {
            run_id: run_id.into(),
        })
    }
    pub fn fail(&self, run_id: &str, code: &str) -> Result<(), PantheonError> {
        self.emit(Event::RunFailed {
            run_id: run_id.into(),
            code: code.into(),
        })
    }

    /// Atomically read and clear the run's queued message slot: one drain,
    /// one consumer. Used by the queue auto-drain (CLI `run` loops) and the
    /// dashboard's idle-path send.
    pub fn take_queued_message(&self, run_id: &str) -> Result<Option<String>, PantheonError> {
        self.ledger().take_queued_message(run_id)
    }

    /// Peek the run's queued-message list (FIFO, oldest first) without
    /// removing anything. The AG-UI turn worker peeks the head into the
    /// turn input and pops it via [`Self::take_queued_message`] once the
    /// turn has started, so a turn that fails to start never eats it.
    pub fn queued_messages(&self, run_id: &str) -> Result<Vec<String>, PantheonError> {
        self.ledger().queued_messages(run_id)
    }

    /// Append one prompt to the run's shared queue: the same FIFO the
    /// dashboard and the gateway write to, so `/queue` in the TUI and a
    /// message delivered from another surface are one list, run in order.
    /// The caller must ensure the run row exists first (`start_run`):
    /// appending to a run with no row writes nothing.
    pub fn queue_add(&self, run_id: &str, message: &str) -> Result<(), PantheonError> {
        self.ledger().set_queued_message(run_id, Some(message))
    }

    /// Drop every queued prompt for the run.
    pub fn queue_clear(&self, run_id: &str) -> Result<(), PantheonError> {
        self.ledger().set_queued_message(run_id, None)
    }

    /// Remove the queued prompt at `index` (0 = oldest). Returns `false`
    /// when the index is out of range.
    pub fn queue_remove_at(&self, run_id: &str, index: usize) -> Result<bool, PantheonError> {
        self.ledger().remove_queued_at(run_id, index)
    }

    /// Replace the queued prompt at `index` (0 = oldest) with new text.
    /// Returns `false` when the index is out of range.
    pub fn queue_update_at(
        &self,
        run_id: &str,
        index: usize,
        text: &str,
    ) -> Result<bool, PantheonError> {
        self.ledger().update_queued_at(run_id, index, text)
    }

    /// Move the queued prompt at `from` to position `to` (0-based, both
    /// ends counted on the same list). Returns `false` when either index
    /// is out of range. Atomic in the ledger, so a concurrent append
    /// cannot lose a prompt mid-move.
    pub fn queue_move(&self, run_id: &str, from: usize, to: usize) -> Result<bool, PantheonError> {
        self.ledger().move_queued_at(run_id, from, to)
    }

    /// One replay-scan for the approval surface. Returns `(requested,
    /// resolved)`: every `ApprovalRequested` scope in request order, and
    /// the set of scopes that have since been granted or denied. A scope
    /// is pending when requested and never resolved.
    ///
    /// Shared by `grant`, `deny`, and `pending_approvals`, which had
    /// drifted into three copy-pasted scans of the same events.
    fn approval_scan(
        entries: &[pantheon_storage::LedgerEntry],
    ) -> (Vec<&str>, std::collections::HashSet<&str>) {
        let mut requested: Vec<&str> = Vec::new();
        let mut resolved: std::collections::HashSet<&str> = std::collections::HashSet::new();
        for e in entries {
            match &e.event {
                // A resume re-emitting the same scope must not list it
                // twice (or refresh its age: freshness is measured
                // from the FIRST request, see require_approval_fresh).
                Event::ApprovalRequested { scope, .. } => {
                    if !requested.contains(&scope.as_str()) {
                        requested.push(scope);
                    }
                }
                Event::ApprovalGranted { scope, .. } | Event::ApprovalDenied { scope, .. } => {
                    resolved.insert(scope);
                }
                Event::ApprovalEdited {
                    scope, new_scope, ..
                } => {
                    resolved.insert(scope);
                    if !requested.contains(&new_scope.as_str()) {
                        requested.push(new_scope);
                    }
                }
                _ => {}
            }
        }
        (requested, resolved)
    }

    /// Every pre-state hash recorded for this run, in emission order.
    fn prestate_scan(entries: &[pantheon_storage::LedgerEntry]) -> Vec<PreStateRecord> {
        entries
            .iter()
            .filter_map(|e| match &e.event {
                Event::PreStateRecorded {
                    scope,
                    path,
                    sha256,
                    ..
                } => Some(PreStateRecord {
                    scope: scope.clone(),
                    path: path.clone(),
                    sha256: sha256.clone(),
                }),
                _ => None,
            })
            .collect()
    }

    /// The run must currently be parked on approval. Shared by `grant` and
    /// `deny`; `pending_approvals` is read-only and intentionally skips it.
    fn require_parked(&self, run_id: &str) -> Result<(), PantheonError> {
        match self.ledger().status(run_id)?.as_deref() {
            Some("awaiting_approval") => Ok(()),
            Some(other) => Err(rerr(
                "RT_NOT_PARKED",
                format!("run {run_id} is {other}, not parked on approval"),
            )),
            None => Err(rerr("RT_NO_RUN", format!("no run {run_id} in ledger"))),
        }
    }

    /// A parked approval expires `PANTHEON_APPROVAL_TTL_MS` (default
    /// [`APPROVAL_TTL_MS`]) after it was requested. Deciding on a stale
    /// scope is refused: the run's context has moved on, so the operator
    /// must send a new message and let the agent re-request. Called after
    /// the unknown/resolved checks so the error is specifically "expired".
    fn require_approval_fresh(
        run_id: &str,
        scope: &str,
        entries: &[pantheon_storage::LedgerEntry],
    ) -> Result<(), PantheonError> {
        // FIRST request wins: a resume that re-emits ApprovalRequested
        // for the same scope must not refresh the TTL, or a parked
        // approval could be kept alive forever by resuming it.
        // An edited scope inherits the original request's age: trace
        // the edit chain back to the first ApprovalRequested so
        // editing cannot refresh the TTL.
        let mut origin = scope;
        while let Some(prev) = entries.iter().find_map(|e| match &e.event {
            Event::ApprovalEdited {
                scope: s,
                new_scope,
                ..
            } if new_scope == origin => Some(s.as_str()),
            _ => None,
        }) {
            origin = prev;
        }
        let requested_ts = entries.iter().find_map(|e| match &e.event {
            Event::ApprovalRequested { scope: s, .. } if s == origin => Some(e.ts_ms),
            _ => None,
        });
        let now = pantheon_api::logging::now_ms();
        match requested_ts {
            Some(ts) if approval_request_expired(ts, now, approval_ttl_ms()) => Err(rerr(
                "RT_APPROVAL_EXPIRED",
                format!(
                    "approval scope {scope} on run {run_id} expired; send a new message so the agent can request approval again"
                ),
            )),
            _ => Ok(()),
        }
    }

    /// Record an approval grant for a parked run. Emits ApprovalGranted and
    /// flips the run back to running so resume() can continue it.
    ///
    /// Epoch-gated form: a client that held `expected_epoch` when the
    /// approval was requested is refused once a takeover moved the run
    /// on, so a lagging operator cannot grant an approval for a newer turn.
    pub fn grant_at_epoch(
        &self,
        run_id: &str,
        scope: &str,
        expected_epoch: i64,
    ) -> Result<(), PantheonError> {
        self.assert_owner_epoch(run_id, expected_epoch)?;
        self.grant(run_id, scope)
    }

    /// Record an approval grant for a parked run. Emits ApprovalGranted and
    /// flips the run back to running so resume() can continue it.
    pub fn grant(&self, run_id: &str, scope: &str) -> Result<(), PantheonError> {
        self.require_parked(run_id)?;
        let entries = self.ledger().replay(run_id)?;
        let (requested, resolved) = Self::approval_scan(&entries);
        if !requested.contains(&scope) {
            return Err(rerr(
                "RT_APPROVAL_UNKNOWN",
                format!("run {run_id} has no pending approval for scope {scope}"),
            ));
        }
        if resolved.contains(scope) {
            return Err(rerr(
                "RT_APPROVAL_RESOLVED",
                format!("approval scope {scope} was already resolved"),
            ));
        }
        Self::require_approval_fresh(run_id, scope, &entries)?;
        self.ledger().append(&Event::ApprovalGranted {
            run_id: run_id.into(),
            scope: scope.into(),
        })?;
        self.ledger().append(&Event::RunProgress {
            run_id: run_id.into(),
            detail: format!("approval granted for {scope}, run resumable"),
        })?;
        Ok(())
    }
    /// Every approval scope still awaiting an operator decision, in the
    /// order it was requested.
    ///
    /// This exists so a park message can name the exact scope instead of sending the
    /// user to a second command to find it. The scope is `call_id:tool:args` and the
    /// args are long JSON with embedded quotes, so "run the other command and copy it"
    /// is a real papercut on the approval path.
    ///
    /// Already granted or denied scopes are filtered out, so the result is exactly what
    /// still needs a human.
    /// Look up the pre-state hash recorded for an approval scope. Returns
    /// None when no PreStateRecorded event exists for that scope (e.g. a
    /// read-only tool, or a run from before this feature).
    pub fn prestate_for_scope(
        &self,
        run_id: &str,
        scope: &str,
    ) -> Result<Option<PreStateRecord>, PantheonError> {
        let entries = self.ledger().replay(run_id)?;
        Ok(Self::prestate_scan(&entries)
            .into_iter()
            .rev()
            .find(|p| p.scope == scope))
    }

    pub fn pending_approvals(&self, run_id: &str) -> Result<Vec<String>, PantheonError> {
        let entries = self.ledger().replay(run_id)?;
        let (requested, resolved) = Self::approval_scan(&entries);
        Ok(requested
            .into_iter()
            .filter(|s| !resolved.contains(s))
            .map(str::to_string)
            .collect())
    }

    /// Edit a parked call's arguments before it is decided. The
    /// pending approval moves to the edited scope; the caller must
    /// have canonicalised and classified `new_args` already, and
    /// resume re-gates the edited bytes before executing. Returns
    /// the new scope.
    pub fn edit_approval(
        &self,
        run_id: &str,
        scope: &str,
        new_args: &str,
    ) -> Result<String, PantheonError> {
        self.require_parked(run_id)?;
        let entries = self.ledger().replay(run_id)?;
        let (requested, resolved) = Self::approval_scan(&entries);
        if !requested.contains(&scope) || resolved.contains(scope) {
            return Err(rerr(
                "RT_APPROVAL_UNKNOWN",
                format!("run {run_id} has no pending approval for scope {scope}"),
            ));
        }
        Self::require_approval_fresh(run_id, scope, &entries)?;
        let mut parts = scope.splitn(3, ':');
        let (call_id, tool, old_args) = (
            parts.next().unwrap_or(""),
            parts.next().unwrap_or(""),
            parts.next().unwrap_or(""),
        );
        if call_id.is_empty() || tool.is_empty() {
            return Err(rerr(
                "RT_APPROVAL_SCOPE",
                format!("approval scope {scope} is malformed"),
            ));
        }
        if old_args == new_args {
            return Err(rerr(
                "RT_APPROVAL_UNCHANGED",
                "edited arguments are identical to the parked call".into(),
            ));
        }
        let new_scope = format!("{call_id}:{tool}:{new_args}");
        self.ledger().append(&Event::ApprovalEdited {
            run_id: run_id.into(),
            scope: scope.into(),
            new_scope: new_scope.clone(),
        })?;
        self.ledger().append(&Event::RunProgress {
            run_id: run_id.into(),
            detail: format!("approval edited for {tool}, awaiting decision on edited call"),
        })?;
        Ok(new_scope)
    }

    /// Pause a run cooperatively. With a turn in flight this records
    /// intent and the drive loop parks at its next boundary (returns
    /// `"running"` until then); with nothing in flight it parks now
    /// (returns `"paused"`).
    pub fn pause_run(&self, run_id: &str) -> Result<String, PantheonError> {
        match self.ledger().status(run_id)?.as_deref() {
            Some("paused") => return Ok("paused".into()),
            Some("completed") | Some("failed") | Some("canceled") => {
                return Err(rerr(
                    "RT_TERMINAL",
                    format!("run {run_id} is already terminal"),
                ));
            }
            Some(_) => {}
            None => return Err(rerr("RT_NO_RUN", format!("no run {run_id} in ledger"))),
        }
        self.ledger().set_pause_intent(run_id, true)?;
        if self.has_active_lease(run_id).unwrap_or(false) {
            return Ok("running".into());
        }
        self.emit(Event::RunPaused {
            run_id: run_id.into(),
        })?;
        Ok("paused".into())
    }

    /// Resume a paused run. Returns whether it was actually parked
    /// (the caller then spawns the resume turn); a run that only had
    /// pause intent pending just has the intent cleared.
    pub fn resume_run(&self, run_id: &str) -> Result<bool, PantheonError> {
        let status = match self.ledger().status(run_id)? {
            Some(s) => s,
            None => return Err(rerr("RT_NO_RUN", format!("no run {run_id} in ledger"))),
        };
        let intent = self.ledger().pause_intent(run_id)?;
        if status != "paused" && !intent {
            return Err(rerr(
                "RT_NOT_PAUSED",
                format!("run {run_id} is {status}, not paused"),
            ));
        }
        self.ledger().set_pause_intent(run_id, false)?;
        if status == "paused" {
            self.emit(Event::RunResumed {
                run_id: run_id.into(),
            })?;
            return Ok(true);
        }
        Ok(false)
    }

    pub fn pause_intent(&self, run_id: &str) -> Result<bool, PantheonError> {
        self.ledger().pause_intent(run_id)
    }

    /// Deny one approval scope and leave the run alive.  This is intentionally
    /// different from `fail`: a scoped denial may be followed by another tool
    /// call, a model explanation, or a normal completion.
    ///
    /// Epoch-gated form of [`Supervisor::deny`]: refuses when the caller's
    /// epoch predates a takeover (see [`Supervisor::grant_at_epoch`]).
    pub fn deny_at_epoch(
        &self,
        run_id: &str,
        scope: &str,
        expected_epoch: i64,
    ) -> Result<(), PantheonError> {
        self.assert_owner_epoch(run_id, expected_epoch)?;
        self.deny(run_id, scope)
    }

    /// Deny one approval scope and leave the run alive.  This is intentionally
    /// different from `fail`: a scoped denial may be followed by another tool
    /// call, a model explanation, or a normal completion.
    pub fn deny(&self, run_id: &str, scope: &str) -> Result<(), PantheonError> {
        if scope.is_empty() {
            return Err(rerr(
                "RT_APPROVAL_SCOPE",
                "approval scope is required".into(),
            ));
        }
        self.require_parked(run_id)?;
        let entries = self.ledger().replay(run_id)?;
        let (requested, resolved) = Self::approval_scan(&entries);
        if !requested.contains(&scope) {
            return Err(rerr(
                "RT_APPROVAL_UNKNOWN",
                format!("run {run_id} has no pending approval for scope {scope}"),
            ));
        }
        if resolved.contains(scope) {
            return Err(rerr(
                "RT_APPROVAL_RESOLVED",
                format!("approval scope {scope} was already resolved"),
            ));
        }
        Self::require_approval_fresh(run_id, scope, &entries)?;
        self.ledger().append(&Event::ApprovalDenied {
            run_id: run_id.into(),
            scope: scope.into(),
        })?;
        self.ledger().append(&Event::RunProgress {
            run_id: run_id.into(),
            detail: format!("approval denied for {scope}; run remains active"),
        })?;
        Ok(())
    }

    /// Answer a parked `ask_user` question. Records the answer durably,
    /// appends it as the `ask_user` tool result (so the resumed turn sees
    /// it in the ledger like any completed tool call), and leaves the run
    /// resumable. Mirrors [`Supervisor::grant`].
    /// Ask the operator for MCP elicitation input and block the calling
    /// server request until the TUI/ACP answer path resolves it. The
    /// synthetic call id is deliberately distinct from `ask_user` ids so
    /// a resumed turn never mistakes it for a tool result.
    pub fn elicit(
        &self,
        run_id: &str,
        server: &str,
        params: &serde_json::Value,
    ) -> Result<serde_json::Value, PantheonError> {
        let message = params
            .get("message")
            .and_then(|m| m.as_str())
            .unwrap_or("MCP server requests additional input");
        let schema = params
            .get("requestedSchema")
            .or_else(|| params.get("requested_schema"));
        let mut options: Vec<String> = Vec::new();
        let mut first_field: Option<String> = None;
        if let Some(props) = schema
            .and_then(|s| s.get("properties"))
            .and_then(|p| p.as_object())
        {
            for (name, prop) in props {
                if first_field.is_none() {
                    first_field = Some(name.clone());
                }
                if let Some(values) = prop.get("enum").and_then(|e| e.as_array()) {
                    for value in values {
                        if let Some(v) = value.as_str() {
                            if !options.iter().any(|x| x == v) {
                                options.push(v.to_string());
                            }
                        }
                    }
                }
            }
        }
        let call_id = format!(
            "mcp_elicit_{}",
            self.inner.next_elicitation.fetch_add(1, Ordering::Relaxed)
        );
        let question = format!("MCP server '{server}': {message}");
        let (tx, rx) = mpsc::channel();
        {
            let mut waiters =
                self.inner.elicitations.lock().map_err(|_| {
                    rerr("RT_ELICIT_LOCK", "elicitation waiters poisoned".to_string())
                })?;
            waiters.insert(call_id.clone(), tx);
        }
        if let Err(e) = self.emit(Event::UserInputRequested {
            run_id: run_id.to_string(),
            call_id: call_id.clone(),
            question,
            options,
        }) {
            if let Ok(mut waiters) = self.inner.elicitations.lock() {
                waiters.remove(&call_id);
            }
            return Err(e);
        }
        let answer = match rx.recv_timeout(Duration::from_secs(300)) {
            Ok(answer) => answer,
            Err(_) => {
                if let Ok(mut waiters) = self.inner.elicitations.lock() {
                    waiters.remove(&call_id);
                }
                return Err(rerr(
                    "RT_ELICIT_TIMEOUT",
                    "MCP elicitation timed out after 300s".to_string(),
                ));
            }
        };
        let content = match first_field {
            Some(field) => serde_json::json!({ field: answer }),
            None => serde_json::json!({ "value": answer }),
        };
        Ok(serde_json::json!({"action": "accept", "content": content}))
    }

    pub fn answer_input(
        &self,
        run_id: &str,
        call_id: &str,
        answer: &str,
    ) -> Result<(), PantheonError> {
        // MCP elicitation is not a ledger-parked turn: the tool call is
        // still executing on another thread. Hand the answer to its
        // waiter and record the operator decision for the transcript.
        let waiter = self
            .inner
            .elicitations
            .lock()
            .map_err(|_| rerr("RT_ELICIT_LOCK", "elicitation waiters poisoned".to_string()))?
            .remove(call_id);
        if let Some(tx) = waiter {
            let _ = tx.send(answer.to_string());
            self.ledger().append(&Event::UserInputProvided {
                run_id: run_id.into(),
                call_id: call_id.into(),
                answer: answer.into(),
            })?;
            return Ok(());
        }
        if call_id.starts_with("mcp_elicit_") {
            return Err(rerr(
                "RT_ELICIT_EXPIRED",
                format!("MCP elicitation {call_id} is no longer waiting for an answer"),
            ));
        }
        let entries = self.ledger().replay(run_id)?;
        let requested = entries.iter().any(
            |e| matches!(&e.event, Event::UserInputRequested { call_id: c, .. } if c == call_id),
        );
        if !requested {
            return Err(rerr(
                "RT_INPUT_UNKNOWN",
                format!("run {run_id} has no pending question for call {call_id}"),
            ));
        }
        if entries.iter().any(
            |e| matches!(&e.event, Event::UserInputProvided { call_id: c, .. } if c == call_id),
        ) {
            return Err(rerr(
                "RT_INPUT_RESOLVED",
                format!("question {call_id} was already answered"),
            ));
        }
        self.ledger().append(&Event::UserInputProvided {
            run_id: run_id.into(),
            call_id: call_id.into(),
            answer: answer.into(),
        })?;
        // The answer rides a ToolMessage so `rebuild_messages` feeds it to
        // the model as the ask_user result on resume.
        self.ledger().append(&Event::ToolMessage {
            run_id: run_id.into(),
            message: pantheon_api::message::Message::tool(call_id, answer),
        })?;
        self.ledger().append(&Event::RunProgress {
            run_id: run_id.into(),
            detail: format!("operator answered {call_id}; run resumable"),
        })?;
        Ok(())
    }

    /// Questions still awaiting an operator answer, in request order.
    /// Exists so a re-entered session re-renders the clarify card
    /// the approval equivalent is [`Supervisor::pending_approvals`].
    pub fn pending_input(
        &self,
        run_id: &str,
    ) -> Result<Vec<(String, String, Vec<String>)>, PantheonError> {
        let entries = self.ledger().replay(run_id)?;
        let mut answered: Vec<&str> = Vec::new();
        let mut out: Vec<(String, String, Vec<String>)> = Vec::new();
        for e in &entries {
            match &e.event {
                Event::UserInputRequested {
                    call_id,
                    question,
                    options,
                    ..
                } => out.push((call_id.clone(), question.clone(), options.clone())),
                Event::UserInputProvided { call_id, .. } => answered.push(call_id),
                _ => {}
            }
        }
        out.retain(|(c, _, _)| !answered.contains(&c.as_str()));
        // A synthetic MCP elicitation only exists while its tool thread is
        // blocked in this process; after a restart there is nothing to
        // answer, so do not re-render a stale card.
        out.retain(|(c, _, _)| !c.starts_with("mcp_elicit_"));
        Ok(out)
    }

    pub fn register_process_group(&self, run_id: &str, pgid: i32) -> Result<(), PantheonError> {
        self.assert_lease_owned(run_id)?;
        self.ledger()
            .register_process_group(run_id, pgid, &self.inner.lease_id)
    }

    pub fn process_groups(&self, run_id: &str) -> Result<Vec<i32>, PantheonError> {
        self.ledger().process_groups(run_id, &self.inner.lease_id)
    }

    /// Remove one process-group row the current lease registered (e.g.
    /// the `shell` tool's Exited hook). Scoped to this supervisor's
    /// lease like [`Self::register_process_group`]: the ledger's
    /// ownership check is not optional, and there is no unowned twin.
    /// Best-effort callers ignore the error - a stale row is reaped by
    /// the next cancel or overwritten by re-registration.
    pub fn unregister_process_group(&self, run_id: &str, pgid: i32) -> Result<(), PantheonError> {
        self.assert_lease_owned(run_id)?;
        self.ledger()
            .unregister_process_group_owned(run_id, pgid, &self.inner.lease_id)
    }

    fn operation_belongs_to_run(&self, operation: &Operation, run_id: &str) -> bool {
        operation
            .state
            .get("request")
            .and_then(|request| request.get("run_id"))
            .and_then(|value| value.as_str())
            == Some(run_id)
            || operation.id.starts_with(&format!("{run_id}:"))
    }

    fn request_run_operation_cancellations(
        &self,
        run_id: &str,
        reason: &str,
    ) -> Result<(), PantheonError> {
        for operation in self.inner.operations.list(None)? {
            if !self.operation_belongs_to_run(&operation, run_id)
                || operation.status.is_terminal()
                || operation.status == OperationStatus::Canceling
            {
                continue;
            }
            let mut state = operation.state.as_object().cloned().unwrap_or_default();
            state.insert(
                "cancel_reason".into(),
                serde_json::Value::String(reason.to_string()),
            );
            if let Err(error) = self.inner.operations.request_cancel(
                &operation.id,
                operation.version,
                serde_json::Value::Object(state),
            ) {
                if error.code != "OPERATION_CONFLICT" {
                    return Err(error);
                }
            }
        }
        Ok(())
    }

    fn settle_run_operation_cancellations(
        &self,
        run_id: &str,
        reason: &str,
    ) -> Result<(), PantheonError> {
        for operation in self.inner.operations.list(None)? {
            if !self.operation_belongs_to_run(&operation, run_id)
                || operation.status != OperationStatus::Canceling
            {
                continue;
            }
            let mut state = operation.state.as_object().cloned().unwrap_or_default();
            state.insert("phase".into(), serde_json::Value::String("canceled".into()));
            state.insert(
                "reason".into(),
                serde_json::Value::String(reason.to_string()),
            );
            if let Err(error) = self.inner.operations.cancel(
                &operation.id,
                operation.version,
                serde_json::Value::Object(state),
            ) {
                if error.code != "OPERATION_CONFLICT" {
                    return Err(error);
                }
            }
        }
        Ok(())
    }

    /// Terminate only groups registered by this supervisor's currently live
    /// lease. The lease is checked again before every signal to prevent PID
    /// reuse after a handoff.
    pub fn terminate_owned_process_groups(&self, run_id: &str) -> Result<(), PantheonError> {
        self.assert_lease_owned(run_id)?;
        let groups = self.process_groups(run_id)?;
        for pgid in groups {
            self.assert_lease_owned(run_id)?;
            if let Some(group) = pantheon_exec::process::ProcessGroup::new(pgid) {
                group.terminate(std::time::Duration::from_secs(5));
            }
            self.ledger()
                .unregister_process_group_owned(run_id, pgid, &self.inner.lease_id)?;
        }
        Ok(())
    }

    fn assert_lease_owned(&self, run_id: &str) -> Result<(), PantheonError> {
        self.assert_lease(run_id).map(|_| ()).map_err(|e| {
            PantheonError::new(
                "LOST_LEASE",
                Layer::Runtime,
                true,
                e.to_string(),
                "stop work and reacquire the run lease",
                "",
            )
        })
    }

    /// Cancel a run and all process groups registered by its current lease.
    /// TERM/KILL escalation is performed only after the cancellation intent is
    /// recorded in the ledger.
    /// Phase 1 of cancellation: record intent (RunCanceled event + operation
    /// cancel requests) without touching any process. Safe to call from a
    /// request handler thread; it only writes to the ledger.
    ///
    /// Epoch-gated form: refuses when the caller's epoch predates a
    /// takeover, so a lagging client cannot cancel a newer turn.
    pub fn cancel_run_intent_at_epoch(
        &self,
        run_id: &str,
        reason: &str,
        expected_epoch: i64,
    ) -> Result<(), PantheonError> {
        self.assert_owner_epoch(run_id, expected_epoch)?;
        self.cancel_run_intent(run_id, reason)
    }

    /// Cancel a run and all process groups registered by its current lease.
    /// TERM/KILL escalation is performed only after the cancellation intent is
    /// recorded in the ledger.
    /// Phase 1 of cancellation: record intent (RunCanceled event + operation
    /// cancel requests) without touching any process. Safe to call from a
    /// request handler thread; it only writes to the ledger.
    pub fn cancel_run_intent(&self, run_id: &str, reason: &str) -> Result<(), PantheonError> {
        match self.ledger().status(run_id)?.as_deref() {
            Some("canceled") => {
                self.settle_run_operation_cancellations(run_id, reason)?;
                return Ok(());
            }
            Some("completed") | Some("failed") => {
                return Err(rerr(
                    "RT_TERMINAL",
                    format!("run {run_id} is already terminal"),
                ));
            }
            Some(_) => {}
            None => return Err(rerr("RT_NO_RUN", format!("no run {run_id} in ledger"))),
        }
        self.emit(Event::RunCanceled {
            run_id: run_id.into(),
            reason: reason.to_string(),
        })?;
        // Cross-thread/process channel for worker-thread turns: the AG-UI
        // server builds a fresh `Session` per RPC, so its Cancel handler
        // cannot reach the in-process cancel token on the session driving
        // the turn. The drive loop polls this flag at every turn boundary
        // and winds down cooperatively. `reopen_run` clears it when the
        // run is continued.
        self.ledger().set_cancel_intent(run_id, true)?;
        self.request_run_operation_cancellations(run_id, reason)?;
        Ok(())
    }

    /// Phase 2 of cancellation: terminate process groups owned by this
    /// supervisor's lease and settle the canceled operations. Blocking (up
    /// to the TERM grace per group); call from a worker thread.
    pub fn finish_cancel(&self, run_id: &str, reason: &str) -> Result<(), PantheonError> {
        if self.assert_lease_owned(run_id).is_ok() {
            self.terminate_owned_process_groups(run_id)?;
            self.settle_run_operation_cancellations(run_id, reason)?;
        }
        Ok(())
    }

    /// Cancel a run and all process groups registered by its current lease.
    /// TERM/KILL escalation is performed only after the cancellation intent is
    /// recorded in the ledger. Blocking form; prefer the two-phase
    /// `cancel_run_intent` + `finish_cancel` from request handlers.
    ///
    /// Epoch-gated form of [`Supervisor::cancel_run`]: see
    /// [`Supervisor::cancel_run_intent_at_epoch`].
    pub fn cancel_run_at_epoch(
        &self,
        run_id: &str,
        reason: &str,
        expected_epoch: i64,
    ) -> Result<(), PantheonError> {
        self.assert_owner_epoch(run_id, expected_epoch)?;
        self.cancel_run(run_id, reason)
    }

    /// Cancel a run and all process groups registered by its current lease.
    /// TERM/KILL escalation is performed only after the cancellation intent is
    /// recorded in the ledger. Blocking form; prefer the two-phase
    /// `cancel_run_intent` + `finish_cancel` from request handlers.
    pub fn cancel_run(&self, run_id: &str, reason: &str) -> Result<(), PantheonError> {
        self.cancel_run_intent(run_id, reason)?;
        self.finish_cancel(run_id, "process groups terminated")
    }

    /// Hard-kill the run's in-flight turn child. Unlike `cancel_run`
    /// (cooperative - the loop winds down at its next boundary), this
    /// force-terminates the turn process itself: TERM, a short grace,
    /// then KILL of its whole process group.
    ///
    /// `turn_pid` is the PID recorded when the turn child was spawned
    /// (a process-group leader; see the dashboard's turn spawner). This
    /// runs in a different process than the turn, so the lease-ownership
    /// gate in `finish_cancel` cannot be used; instead the PID is
    /// identity-checked first ([`verify_turn_child`]) so a recycled PID
    /// is never signaled blindly.
    ///
    /// Blocking up to the TERM grace; call from a worker thread.
    pub fn kill_run_turn(&self, run_id: &str, turn_pid: u32) -> Result<(), PantheonError> {
        if !self.has_active_lease(run_id).unwrap_or(false) {
            return Err(rerr(
                "RT_NO_TURN",
                format!("run {run_id} has no turn in flight"),
            ));
        }
        verify_turn_child(run_id, turn_pid)?;
        // Durable intent first, so the ledger is honest even if the
        // process dies mid-write below. A still-dying canceled turn
        // passes through: the `canceled` branch of `cancel_run_intent`
        // settles operations and returns Ok.
        self.cancel_run_intent(run_id, "killed from dashboard")?;
        if let Some(group) = pantheon_exec::process::ProcessGroup::new(turn_pid as i32) {
            group.terminate(std::time::Duration::from_secs(5));
        }
        self.settle_run_operation_cancellations(run_id, "turn killed")?;
        Ok(())
    }

    pub fn render_run_log(&self, run_id: &str) -> Result<String, PantheonError> {
        self.ledger().render_run_log(run_id)
    }

    pub fn ledger_status(&self, run_id: &str) -> Result<Option<String>, PantheonError> {
        self.ledger().status(run_id)
    }

    /// Runs left in a non-terminal state by a crash. See
    /// [`Ledger::stuck_runs`](pantheon_storage::Ledger::stuck_runs).
    pub fn stuck_runs(&self) -> Result<Vec<pantheon_storage::RunListing>, PantheonError> {
        self.ledger().stuck_runs()
    }

    /// SQLite integrity check, verbatim. See
    /// [`Ledger::integrity_check`](pantheon_storage::Ledger::integrity_check).
    pub fn integrity_check(&self) -> Result<Vec<String>, PantheonError> {
        self.ledger().integrity_check()
    }

    /// Whether a live run lease exists for this run. A stuck run holding one
    /// is a session still working, not a corpse.
    pub fn has_active_lease(&self, run_id: &str) -> Result<bool, PantheonError> {
        self.ledger().has_active_lease(run_id)
    }

    /// Named alias of [`has_active_lease`] for the dashboard compress
    /// guard: compress must 409 while the run holds a live lease, and the
    /// dashboard leaf asked for this exact symbol. Same predicate, same
    /// fail-closed semantics.
    pub fn run_has_active_lease(&self, run_id: &str) -> Result<bool, PantheonError> {
        self.ledger().run_has_active_lease(run_id)
    }

    /// Cooperative-cancel intent for the run row, set by
    /// [`cancel_run_intent`](Self::cancel_run_intent). Worker-thread turns
    /// (AG-UI) poll this at every drive-loop turn boundary and wind down
    /// without needing a PID. Contract for the dashboard kill path: issue
    /// cancel through `cancel_run_intent` (or `cancel_run`); the flag is
    /// set there, and the turn observes it on its next boundary. Cleared
    /// by `reopen_run` when the run is continued.
    pub fn cancel_intent(&self, run_id: &str) -> Result<bool, PantheonError> {
        self.ledger().cancel_intent(run_id)
    }

    /// Force a stuck run terminal by appending real events. See
    /// [`Ledger::settle_stuck_run`](pantheon_storage::Ledger::settle_stuck_run).
    pub fn settle_stuck_run(&self, run_id: &str, reason: &str) -> Result<(), PantheonError> {
        self.ledger().settle_stuck_run(run_id, reason)
    }

    /// Settle every crash-orphaned run (status `running`, no live lease).
    /// See [`Ledger::settle_expired_runs`](pantheon_storage::Ledger::settle_expired_runs).
    /// The gateway daemon calls this once at startup so a crash mid-turn
    /// parks the run awaiting operator input instead of showing it as live
    /// in the dashboard. Returns the parked run ids, oldest first.
    pub fn settle_expired_runs(&self) -> Result<Vec<String>, PantheonError> {
        self.ledger().settle_expired_runs()
    }

    /// How many times this run has been recovered after a crash, inside
    /// the suspend window. See [`Ledger::restart_count`](pantheon_storage::Ledger::restart_count).
    pub fn restart_count(&self, run_id: &str) -> Result<u32, PantheonError> {
        self.ledger().restart_count(run_id)
    }

    /// Whether the run's FIFO is paused pending an operator decision on a
    /// recovered run. See [`Ledger::fifo_paused`](pantheon_storage::Ledger::fifo_paused).
    pub fn fifo_paused(&self, run_id: &str) -> Result<bool, PantheonError> {
        self.ledger().fifo_paused(run_id)
    }

    /// Whether the run auto-suspended after repeated restarts. See
    /// [`Ledger::auto_suspended`](pantheon_storage::Ledger::auto_suspended).
    pub fn auto_suspended(&self, run_id: &str) -> Result<bool, PantheonError> {
        self.ledger().auto_suspended(run_id)
    }

    /// The recovery summary parked with the run, if it was ever recovered.
    /// See [`Ledger::recovery_summary`](pantheon_storage::Ledger::recovery_summary).
    pub fn recovery_summary(&self, run_id: &str) -> Result<Option<String>, PantheonError> {
        self.ledger().recovery_summary(run_id)
    }

    /// Explicit operator resume of a recovered run: the only path back to
    /// `running` from `awaiting_input`. Returns the parked recovery
    /// summary. See [`Ledger::resume_recovered_run`](pantheon_storage::Ledger::resume_recovered_run).
    pub fn resume_recovered_run(&self, run_id: &str) -> Result<String, PantheonError> {
        self.ledger().resume_recovered_run(run_id)
    }

    /// Explicit operator discard of a recovered run. Returns how many
    /// queued messages were dropped with it. See
    /// [`Ledger::discard_recovered_run`](pantheon_storage::Ledger::discard_recovered_run).
    pub fn discard_recovered_run(&self, run_id: &str) -> Result<usize, PantheonError> {
        self.ledger().discard_recovered_run(run_id)
    }

    /// Persist one committed delegation against a root run's budget. See
    /// [`Ledger::record_delegation_budget`](pantheon_storage::Ledger::record_delegation_budget).
    pub fn record_delegation_budget(
        &self,
        root_run_id: &str,
        used: u64,
        max_delegations: u32,
    ) -> Result<(), PantheonError> {
        self.ledger()
            .record_delegation_budget(root_run_id, used, max_delegations)
    }

    /// Restore every persisted delegation budget into the process-wide
    /// store, so a restarted tree resumes from what it already spent.
    /// Returns the restored root run ids. A row for a budget that already
    /// exists in this process is skipped, never reset.
    pub fn restore_delegate_budgets(&self) -> Result<Vec<String>, PantheonError> {
        let rows = self.ledger().delegation_budgets()?;
        let store = crate::delegate_budget::DelegateBudgetStore::global();
        let mut restored = Vec::new();
        for (root_run_id, used, max) in rows {
            if store.restore(&root_run_id, used, max) {
                restored.push(root_run_id);
            }
        }
        // Child -> root links are durable too (the restriction
        // envelope rows): without them a child resumed after a
        // restart resolves to itself and forks a fresh budget.
        if let Ok(children) = self.ledger().child_restrictions() {
            for (child_run_id, _parent, root_run_id, _envelope) in children {
                store.link_child(&child_run_id, &root_run_id);
            }
        }
        Ok(restored)
    }

    /// Persist a delegated child's restriction envelope at spawn.
    /// See [`Ledger::record_child_restriction`](pantheon_storage::Ledger::record_child_restriction).
    pub fn record_child_restriction(
        &self,
        child_run_id: &str,
        parent_run_id: &str,
        root_run_id: &str,
        envelope_json: &str,
    ) -> Result<(), PantheonError> {
        self.ledger().record_child_restriction(
            child_run_id,
            parent_run_id,
            root_run_id,
            envelope_json,
        )
    }

    /// The persisted restriction envelope for a child run, as
    /// `(parent_run_id, root_run_id, envelope_json)`.
    pub fn child_restriction(
        &self,
        child_run_id: &str,
    ) -> Result<Option<(String, String, String)>, PantheonError> {
        self.ledger().child_restriction(child_run_id)
    }

    /// Parent run that spawned `child_run_id`, derived from the
    /// ledger's spawn rows (legacy children with no envelope).
    pub fn delegation_parent_of(
        &self,
        child_run_id: &str,
    ) -> Result<Option<String>, PantheonError> {
        self.ledger().delegation_parent_of(child_run_id)
    }

    /// Resolve (and record) the root run for a possibly-legacy
    /// child: walk spawn parentage up to the run nobody spawned,
    /// linking every hop into the budget store so the child's own
    /// delegations spend from the original root. Returns the root,
    /// or `run_id` itself when it has no recorded parent. Bounded
    /// and cycle-safe; a ledger error resolves to the run itself
    /// (the caller then ensures a budget for it, fail-closed on
    /// cap, rather than guessing a wider root).
    pub fn restore_delegation_link(&self, run_id: &str) -> String {
        let store = crate::delegate_budget::DelegateBudgetStore::global();
        let known = store.resolve_root(run_id);
        if known != run_id {
            return known;
        }
        // A run with its own ensured budget is a root: no scan.
        // (Every delegate path ensures the caller's budget first.)
        if store.has_budget(run_id) {
            return run_id.to_string();
        }
        // Envelope first: it carries the root directly.
        if let Ok(Some((_parent, root, _envelope))) = self.child_restriction(run_id) {
            if store.link_child(run_id, &root) {
                let _ = self.restore_delegate_budgets();
            }
            return root;
        }
        // Legacy: derive from AgentSpawned parentage, hop by hop.
        let mut chain = vec![run_id.to_string()];
        let mut current = run_id.to_string();
        for _ in 0..1024 {
            match self.delegation_parent_of(&current) {
                Ok(Some(parent)) if parent != current && !chain.contains(&parent) => {
                    chain.push(parent.clone());
                    current = parent;
                }
                _ => break,
            }
        }
        let root = current;
        if root != run_id {
            for child in &chain[..chain.len() - 1] {
                store.link_child(child, &root);
            }
            // Pull the root's persisted counter in with the link.
            let _ = self.restore_delegate_budgets();
        }
        root
    }
    pub fn ledger_list_runs(
        &self,
        limit: usize,
    ) -> Result<Vec<pantheon_storage::RunListing>, PantheonError> {
        self.ledger().list_runs(limit)
    }
    /// Auto-create the permanent home session if it has no run row yet
    /// (idempotent). See
    /// [`Ledger::ensure_home_session`](pantheon_storage::Ledger::ensure_home_session).
    pub fn ensure_home_session(&self) -> Result<(), PantheonError> {
        self.ledger().ensure_home_session()
    }
    /// Current display title of a run (`None` = never titled).
    pub fn ledger_title(&self, run_id: &str) -> Result<Option<String>, PantheonError> {
        self.ledger().run_title(run_id)
    }
    /// The run's stored agent mode (`"plan"`/`"build"`, default `"build"`).
    /// See [`Ledger::run_mode`](pantheon_storage::Ledger::run_mode).
    pub fn ledger_run_mode(&self, run_id: &str) -> Result<String, PantheonError> {
        self.ledger().run_mode(run_id)
    }
    /// The agent profile bound to a run, if any.
    ///
    /// `None` is a real answer, not a fallback: a run created before agent
    /// profiles existed has no owner, and reporting it as "default" would
    /// attribute old history to an agent that never ran it.
    pub fn ledger_run_agent(&self, run_id: &str) -> Result<Option<String>, PantheonError> {
        self.ledger().run_agent(run_id)
    }
    /// The run's named project (`None` = never assigned). See
    /// [`Ledger::run_project`](pantheon_storage::Ledger::run_project).
    pub fn ledger_run_project(&self, run_id: &str) -> Result<Option<String>, PantheonError> {
        self.ledger().run_project(run_id)
    }
    /// Workspace the run's latest turn executed in. See
    /// [`Ledger::run_workspace`](pantheon_storage::Ledger::run_workspace).
    pub fn ledger_run_workspace(&self, run_id: &str) -> Result<Option<String>, PantheonError> {
        self.ledger().run_workspace(run_id)
    }
    /// Record the workspace a turn is executing in.
    pub fn ledger_set_run_workspace(
        &self,
        run_id: &str,
        workspace: &str,
    ) -> Result<(), PantheonError> {
        self.ledger().set_run_workspace(run_id, workspace)
    }
    /// Assign a run to a named project (`None` unassigns). See
    /// [`Ledger::set_run_project`](pantheon_storage::Ledger::set_run_project).
    pub fn ledger_set_run_project(
        &self,
        run_id: &str,
        project: Option<&str>,
    ) -> Result<(), PantheonError> {
        self.ledger().set_run_project(run_id, project)
    }
    /// Every named project in use, most-recently-active first. See
    /// [`Ledger::list_projects`](pantheon_storage::Ledger::list_projects).
    pub fn ledger_list_projects(&self) -> Result<Vec<String>, PantheonError> {
        self.ledger().list_projects()
    }
    /// Delete a run, its events, and its session-search rows. The home
    /// session is protected (hard
    /// error). See [`Ledger::delete_run`](pantheon_storage::Ledger::delete_run).
    pub fn ledger_delete_run(&self, run_id: &str) -> Result<(usize, usize), PantheonError> {
        self.ledger().delete_run(run_id)
    }
    pub fn ledger_pin_message(
        &self,
        run_id: &str,
        message_id: &str,
        pinned: bool,
    ) -> Result<(), PantheonError> {
        self.ledger().pin_message(run_id, message_id, pinned)
    }
    pub fn ledger_pinned_messages(&self, run_id: &str) -> Result<Vec<String>, PantheonError> {
        self.ledger().pinned_messages(run_id)
    }
    pub fn ledger_append(
        &self,
        event: &pantheon_api::events::Event,
    ) -> Result<pantheon_storage::LedgerEntry, PantheonError> {
        self.ledger().append(event)
    }
    /// Clear the durable cancel flag for a run about to start a new
    /// turn. `reopen_run` only fires for terminal runs, so a running
    /// run interrupted by double-Esc would otherwise stay canceled
    /// for every later turn. Called by `start_turn` in the TUI.
    pub fn clear_cancel_intent(&self, run_id: &str) -> Result<(), PantheonError> {
        self.ledger().set_cancel_intent(run_id, false)
    }

    pub fn ledger_reopen_run(&self, run_id: &str) -> Result<bool, PantheonError> {
        self.ledger().reopen_run(run_id)
    }
    /// Replace the run's todo snapshot in the ledger's `todos` table. See
    /// [`Ledger::set_todos`](pantheon_storage::Ledger::set_todos).
    pub fn save_todos(
        &self,
        run_id: &str,
        items: &[pantheon_api::todo::TodoItem],
    ) -> Result<(), PantheonError> {
        self.ledger().set_todos(run_id, items)
    }
    /// The run's persisted todo snapshot (empty when never set). See
    /// [`Ledger::todos`](pantheon_storage::Ledger::todos).
    pub fn load_todos(
        &self,
        run_id: &str,
    ) -> Result<Vec<pantheon_api::todo::TodoItem>, PantheonError> {
        self.ledger().todos(run_id)
    }
    /// The run's persisted `/goal`, if one was set from a surface that
    /// cannot hold it in session memory (the dashboard). See
    /// [`Ledger::run_goal`](pantheon_storage::Ledger::run_goal).
    pub fn ledger_run_goal(
        &self,
        run_id: &str,
    ) -> Result<Option<pantheon_storage::RunGoal>, PantheonError> {
        self.ledger().run_goal(run_id)
    }
    /// The direct parent run this run was forked from, or `None` when the
    /// run was not created by a fork. Repeatedly following the chain yields
    /// the full lineage to the root run.
    pub fn ledger_forked_from(&self, run_id: &str) -> Result<Option<String>, PantheonError> {
        self.ledger().forked_from(run_id)
    }
    pub fn replay(
        &self,
        run_id: &str,
    ) -> Result<Vec<pantheon_storage::LedgerEntry>, PantheonError> {
        self.ledger().replay(run_id)
    }
    /// Fork run `src` at user turn `turn` into a brand-new run, returning
    /// the new run id and the number of turns it contains.
    ///
    /// `turn` is 1-based; `None` forks at the latest turn. The fork copies
    /// the durable event prefix - everything through the end of that turn
    /// verbatim into a fresh run, re-addressed via
    /// [`Event::with_run_id`](pantheon_api::events::Event::with_run_id).
    /// The source run is untouched. Replay already honors `TurnRewound`,
    /// so forking a rewound session branches from the rewound history,
    /// not from the hidden turns. The fork keeps the source title with a
    /// ` (fork)` suffix and records its provenance in a `RunProgress`
    /// marker, so the audit trail shows where the branch came from.
    ///
    /// Not copied, deliberately:
    /// - the source's run boundary (`RunStarted`): `start_run` already
    ///   emitted the fork's own;
    /// - run-terminal events (`RunCompleted`/`RunFailed`/`RunCanceled`):
    ///   copying them would mark the fresh fork terminal before it runs;
    /// - `UsageRecorded` rows: they are accounting, not conversation,
    ///   and copying them would double-count the source's spend in
    ///   `usage_between` (the fork's own later usage is still recorded).
    ///
    /// Copied alongside the events: the source's todo snapshot, its
    /// agent mode, and its queued-message list (FIFO order preserved):
    /// a fork continues the conversation, and queued follow-ups are
    /// part of the user's intent, not the source's private future.
    ///
    /// Epoch-gated form: refuses when the caller's epoch for the source
    /// run predates a takeover, so a lagging client cannot fork a run
    /// that has moved on to a newer turn.
    pub fn fork_run_at_epoch(
        &self,
        src: &str,
        turn: Option<usize>,
        expected_epoch: i64,
    ) -> Result<(String, usize), PantheonError> {
        self.assert_owner_epoch(src, expected_epoch)?;
        self.fork_run(src, turn)
    }

    pub fn fork_run(
        &self,
        src: &str,
        turn: Option<usize>,
    ) -> Result<(String, usize), PantheonError> {
        let entries = self.replay(src)?;
        let mut user_at: Vec<usize> = Vec::new();
        for (i, e) in entries.iter().enumerate() {
            if let Event::AssistantMessage { message, .. } = &e.event {
                if message.role == pantheon_api::message::Role::User {
                    user_at.push(i);
                }
            }
        }
        if user_at.is_empty() {
            return Err(rerr(
                "RT_FORK_EMPTY",
                format!("run {src} has no turns to fork"),
            ));
        }
        let n = match turn {
            None => user_at.len(),
            Some(0) => {
                return Err(rerr(
                    "RT_FORK_RANGE",
                    format!("turn 0 out of range (1..={})", user_at.len()),
                ))
            }
            Some(t) if t > user_at.len() => {
                return Err(rerr(
                    "RT_FORK_RANGE",
                    format!("turn {t} out of range (1..={})", user_at.len()),
                ))
            }
            Some(t) => t,
        };
        // The turn's events run from its user message up to (excluding)
        // the next turn's user message; the last turn owns the tail.
        let cut = user_at.get(n).copied().unwrap_or(entries.len());
        let source_title = self
            .ledger_title(src)
            .ok()
            .flatten()
            .filter(|t| !t.is_empty());
        let new_id = new_run_id();
        self.start_run(&new_id)?;
        // Record lineage: this run was forked from `src`. Written once,
        // before any events are replayed into it, so the parent pointer
        // exists even if the fork dies mid-replay.
        self.ledger().set_run_forked_from(&new_id, src)?;
        for e in &entries[..cut] {
            // Skip the source's run boundary: start_run already emitted
            // the fork's own RunStarted, and a boundary is per-run.
            // Skip run-terminal events and usage rows too (see the doc
            // above): a fork must start live, and must not double-count
            // the source's spend.
            if matches!(
                e.event,
                Event::RunStarted { .. }
                    | Event::RunCompleted { .. }
                    | Event::RunFailed { .. }
                    | Event::RunCanceled { .. }
                    | Event::UsageRecorded { .. }
                    // Approval requests/decisions are one-shot authority
                    // for the source run: copying a grant would let the
                    // fork execute the approved call without asking.
                    | Event::ApprovalRequested { .. }
                    | Event::ApprovalGranted { .. }
                    | Event::ApprovalDenied { .. }
                    | Event::ApprovalEdited { .. }
                    // Only the fork's own title event is emitted below; a
                    // copied source title would duplicate SessionTitled.
                    | Event::SessionTitled { .. }
            ) {
                continue;
            }
            self.emit(e.event.with_run_id(&new_id))?;
        }
        // Resume state: the source's todo snapshot, agent mode, and
        // queued-message list move to the fork (a fork continues the
        // conversation, and queued follow-ups are part of the user's
        // intent). Failures propagate rather than leaving a fork that
        // silently lost its plan or its queued follow-ups.
        let items = self.ledger().todos(src)?;
        if !items.is_empty() {
            self.ledger().set_todos(&new_id, &items)?;
        }
        let mode = self.ledger().run_mode(src)?;
        self.ledger().set_run_mode(&new_id, &mode)?;
        let queued = self.ledger().queued_messages(src)?;
        for msg in &queued {
            self.ledger().set_queued_message(&new_id, Some(msg))?;
        }
        if let Some(title) = source_title {
            self.emit(Event::SessionTitled {
                run_id: new_id.clone(),
                title: pantheon_api::model::bound_title(
                    &format!("{title} (fork)"),
                    pantheon_api::model::TITLE_MAX_CHARS,
                ),
                model: String::new(),
                source: "fork".into(),
            })?;
        }
        self.emit(Event::RunProgress {
            run_id: new_id.clone(),
            detail: format!("forked from {src} at turn {n}"),
        })?;
        Ok((new_id, n))
    }
    /// Per-run counters folded from the event log.
    pub fn run_metrics(&self, run_id: &str) -> Result<pantheon_storage::RunMetrics, PantheonError> {
        self.ledger().metrics(run_id)
    }
    pub fn max_seq(&self) -> Result<i64, PantheonError> {
        self.ledger().max_seq()
    }
    pub fn put_artifact(
        &self,
        task_id: &str,
        mime: &str,
        bytes: &[u8],
    ) -> Result<pantheon_storage::Artifact, PantheonError> {
        self.ledger().put_artifact(task_id, mime, bytes)
    }
    pub fn artifact(
        &self,
        task_id: &str,
    ) -> Result<Option<pantheon_storage::Artifact>, PantheonError> {
        self.ledger().artifact(task_id)
    }
}

/// A writer claim older than this, or held by a dead pid, may be taken over.
/// A turn that legitimately runs longer than this keeps its claim fresh by
/// re-claiming at each turn boundary, so this is a crash detector, not a
/// turn timeout.
pub const WRITER_CLAIM_STALE_MS: i64 = 10 * 60 * 1000;

/// RAII guard for a turn's writer claim: dropped on success, error and
/// panic alike, so a failed turn cannot leave the run permanently busy.
pub struct TurnWriter {
    supervisor: Supervisor,
    run_id: String,
}

impl TurnWriter {
    pub fn claim(supervisor: &Supervisor, run_id: &str) -> Result<Self, PantheonError> {
        supervisor.claim_writer(run_id)?;
        Ok(Self {
            supervisor: supervisor.clone(),
            run_id: run_id.to_string(),
        })
    }
}

impl Drop for TurnWriter {
    fn drop(&mut self) {
        self.supervisor.release_writer(&self.run_id);
    }
}

static ID_COUNTER: AtomicU64 = AtomicU64::new(0);

/// The one place runtime ids are minted: `pantheon_api::ids` owns the shape
/// (`session_20261128095150k3f9`), this maps the historic prefix names onto
/// its kinds so every call site keeps its name.
fn new_scoped_id(prefix: &str) -> String {
    // The counter is no longer part of the id; it keeps this helper's tick
    // observable in a debugger and costs nothing on modern hardware.
    let _ = ID_COUNTER.fetch_add(1, Ordering::Relaxed);
    let kind = match prefix {
        "run" => pantheon_api::ids::IdKind::Session,
        "turn" => pantheon_api::ids::IdKind::Turn,
        "msg" => pantheon_api::ids::IdKind::Message,
        _ => pantheon_api::ids::IdKind::Task,
    };
    pantheon_api::ids::new(kind)
}

/// Session IDs. The historic name stays: the runtime calls a session a run.
pub fn new_run_id() -> String {
    new_scoped_id("run")
}

/// Turn IDs are host-assigned and stable across streaming/parking/recovery.
pub fn new_turn_id() -> String {
    new_scoped_id("turn")
}

/// Message IDs are process-local and unique per `agent_message` tool call.
pub fn new_message_id() -> String {
    new_scoped_id("msg")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_supervisor() -> (Supervisor, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "pantheon-fts-race-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let sup = Supervisor::open(dir.clone()).expect("test supervisor opens");
        (sup, dir)
    }

    /// Temporary chats must not leave a ledger on disk. The whole point of
    /// the mode is that leaving the session destroys the transcript.
    #[test]
    fn ephemeral_supervisor_never_creates_a_ledger_file() {
        let root = tempfile::TempDir::new().expect("temp dir");
        let dir = root.path().join("data");
        let sup = Supervisor::open_ephemeral(dir.clone()).expect("ephemeral supervisor");
        let run_id = new_run_id();
        sup.ledger()
            .append(&Event::RunStarted {
                run_id: run_id.clone(),
            })
            .expect("append run start");
        sup.ledger()
            .append(&Event::UserMessage {
                run_id: run_id.clone(),
                text: "temporary secret".into(),
            })
            .expect("append user message");

        assert!(
            !dir.join("ledger.db").exists(),
            "ephemeral mode wrote ledger.db to disk"
        );
        assert!(!dir.exists(), "ephemeral mode created the durable data dir");
        let replay = sup.ledger().replay(&run_id).expect("replay ephemeral run");
        assert!(
            replay.iter().any(|e| matches!(
                &e.event,
                Event::UserMessage { text, .. } if text == "temporary secret"
            )),
            "ephemeral ledger should still hold the live transcript"
        );
    }

    #[test]
    fn ephemeral_state_dir_is_removed_on_drop() {
        let root = tempfile::TempDir::new().expect("temp dir");
        let dir = root.path().join("data");
        let state_dir = {
            let sup = Supervisor::open_ephemeral(dir.clone()).expect("ephemeral supervisor");
            assert!(sup.is_ephemeral());
            sup.state_dir().clone()
        };
        assert!(
            !state_dir.exists(),
            "ephemeral state dir survived the supervisor"
        );
        assert!(!dir.exists(), "ephemeral mode created the durable data dir");
    }

    /// Regression test for the FTS `chunk_id` TOCTOU race: the chunk for an event must
    /// be indexed under the seq `append` returned for that event, not under whatever
    /// `max_seq()` returns when indexing runs. This deterministically simulates the
    /// interleaving: chunk B lands between A's ledger append and A's FTS insert, and
    /// recomputing `max_seq()` indexes A's text under B's seq (silent FTS corruption).
    #[test]
    fn fts_chunk_indexed_under_append_seq_not_max_seq() {
        let (sup, dir) = temp_supervisor();
        let run_id = new_run_id();
        // A's ledger row; seq captured as append() returned it.
        let ev_a = Event::SessionTitled {
            run_id: run_id.clone(),
            title: "alpha zzzunique chunk".into(),
            model: "test".into(),
            source: "test".into(),
        };
        let entry_a = sup.ledger().append(&ev_a).expect("append A");
        // The racing writer: lands after A's append, before A's indexing.
        let ev_b = Event::SessionTitled {
            run_id: run_id.clone(),
            title: "beta zzzother chunk".into(),
            model: "test".into(),
            source: "test".into(),
        };
        let entry_b = sup.ledger().append(&ev_b).expect("append B");
        assert!(entry_b.seq > entry_a.seq, "test setup: B must land after A");

        // Index A's chunk using the seq append() returned for A. The buggy
        // code recomputed seq via max_seq() here and picked up B's seq
        // instead of A's.
        sup.index_for_search(&ev_a, entry_a.seq).expect("index A");

        let hits = sup.shared_search().search("zzzunique", 10).expect("search");
        assert_eq!(hits.len(), 1, "expected exactly the alpha chunk");
        assert_eq!(
            hits[0].chunk.seq, entry_a.seq,
            "FTS chunk indexed under wrong seq (TOCTOU race)"
        );
        assert_eq!(
            hits[0].chunk.chunk_id,
            format!("{run_id}:{}:title", entry_a.seq)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Item 8: `Supervisor::open` runs startup recovery once per data
    /// dir - a crash-orphaned `running` run (no live lease) is parked
    /// `awaiting_input` with a recovery summary and a paused FIFO, while a
    /// live-lease run and an `awaiting_approval` park are left alone. The
    /// orphan is seeded through a raw `Ledger` so it predates the
    /// supervisor's open (the once-per-dir guard only skips a *second*
    /// open of the same dir). The parked run does not auto-resume: only an
    /// explicit resume flips it back to `running`.
    #[test]
    fn supervisor_open_settles_crash_orphaned_running_run() {
        let dir = std::env::temp_dir().join(format!(
            "pantheon-startup-recovery-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).expect("test dir");
        let db = dir.join("ledger.db");
        {
            let ledger = pantheon_storage::ledger::Ledger::open(&db).expect("raw ledger");
            ledger
                .append(&Event::RunStarted {
                    run_id: "orphan".to_string(),
                })
                .expect("orphan start");
            ledger
                .append(&Event::RunStarted {
                    run_id: "live".to_string(),
                })
                .expect("live start");
            // A live lease (heartbeat-fresh) must survive the sweep.
            pantheon_storage::leases::RunLeaseStore::open(&db)
                .expect("lease store")
                .acquire("live", "lease-holder", 60_000)
                .expect("acquire lease");
        }
        let sup = Supervisor::open(dir.clone()).expect("supervisor opens");
        assert_eq!(
            sup.ledger_status("orphan").expect("status").as_deref(),
            Some("awaiting_input"),
            "crash-orphaned run parks awaiting input on startup"
        );
        assert_eq!(
            sup.ledger_status("live").expect("status").as_deref(),
            Some("running"),
            "live-lease run untouched"
        );
        assert_eq!(
            sup.recovery_summary("orphan").expect("summary").as_deref(),
            Some("recovered, 0 calls re-run / 0 unknown")
        );
        assert_eq!(sup.restart_count("orphan").expect("count"), 1);
        assert!(sup.fifo_paused("orphan").expect("paused"));
        let entries = sup.ledger().replay("orphan").expect("replay orphan");
        assert!(
            entries
                .iter()
                .any(|e| matches!(&e.event, Event::RunRecovered { .. })),
            "park carries the RunRecovered marker"
        );
        // No auto-resume: still parked after the sweep, until the operator
        // resumes it explicitly.
        assert_eq!(
            sup.ledger_status("orphan").expect("status").as_deref(),
            Some("awaiting_input")
        );
        sup.resume_recovered_run("orphan").expect("explicit resume");
        assert_eq!(
            sup.ledger_status("orphan").expect("status").as_deref(),
            Some("running"),
            "explicit resume flips the run back to running"
        );
        assert!(!sup.fifo_paused("orphan").expect("unpaused"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod fork_tests {
    use super::*;

    fn fork_supervisor() -> (Supervisor, tempfile::TempDir) {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let sup = Supervisor::open(dir.path().to_path_buf()).expect("test supervisor opens");
        (sup, dir)
    }

    #[test]
    fn fork_run_skips_terminal_and_usage_and_copies_todos_and_mode() {
        let (sup, _dir) = fork_supervisor();
        let src = new_run_id();
        sup.start_run(&src).unwrap();
        sup.emit(Event::AssistantMessage {
            run_id: src.clone(),
            message: pantheon_api::message::Message::user("hello"),
        })
        .unwrap();
        sup.emit(Event::AssistantMessage {
            run_id: src.clone(),
            message: pantheon_api::message::Message::assistant("hi"),
        })
        .unwrap();
        sup.emit(Event::ApprovalDenied {
            run_id: src.clone(),
            scope: "test-scope".into(),
        })
        .unwrap();
        sup.emit(Event::PreStateRecorded {
            run_id: src.clone(),
            scope: "test-scope".into(),
            path: "/tmp/x".into(),
            sha256: "abc".into(),
        })
        .unwrap();
        sup.emit(Event::UsageRecorded {
            run_id: src.clone(),
            model: "m".into(),
            provider: "p".into(),
            input_tokens: 10,
            output_tokens: 5,
            total_tokens: 15,
            cost_usd: Some(0.01),
        })
        .unwrap();
        sup.emit(Event::RunCompleted {
            run_id: src.clone(),
        })
        .unwrap();
        sup.save_todos(
            &src,
            &[pantheon_api::todo::TodoItem {
                content: "do the thing".into(),
                status: pantheon_api::todo::TodoStatus::Pending,
                active_form: None,
            }],
        )
        .unwrap();
        sup.ledger().set_run_mode(&src, "plan").unwrap();

        let (fork, turns) = sup.fork_run(&src, None).unwrap();
        assert_eq!(turns, 1);
        let entries = sup.replay(&fork).unwrap();
        assert!(
            !entries
                .iter()
                .any(|e| matches!(e.event, Event::UsageRecorded { .. })),
            "forked usage must not double-count the source's spend"
        );
        assert!(
            !entries
                .iter()
                .any(|e| matches!(e.event, Event::RunCompleted { .. })),
            "a fork must not start terminal"
        );
        // Event-level run ids must agree with the ledger row: no
        // "<redacted>" leftovers from with_run_id.
        for e in &entries {
            if let Event::ApprovalDenied { run_id, .. } = &e.event {
                assert_eq!(run_id, &fork);
            }
            if let Event::PreStateRecorded { run_id, .. } = &e.event {
                assert_eq!(run_id, &fork);
            }
        }
        assert!(
            !entries.iter().any(|e| matches!(
                e.event,
                Event::ApprovalDenied { .. }
                    | Event::ApprovalGranted { .. }
                    | Event::ApprovalRequested { .. }
            )),
            "approval authority is one-shot for the source run and never forks"
        );
        assert_eq!(
            sup.ledger_status(&fork).unwrap().as_deref(),
            Some("running"),
            "fork stays live after skipping the terminal event"
        );
        assert_eq!(
            sup.load_todos(&fork).unwrap().len(),
            1,
            "todo snapshot copies"
        );
        assert_eq!(
            sup.ledger_run_mode(&fork).unwrap(),
            "plan",
            "agent mode copies"
        );
        // The source is untouched by the fork.
        assert_eq!(
            sup.ledger_status(&src).unwrap().as_deref(),
            Some("completed")
        );
    }

    #[test]
    fn fork_run_copies_queued_messages_in_order() {
        let (sup, _dir) = fork_supervisor();
        let src = new_run_id();
        sup.start_run(&src).unwrap();
        sup.emit(Event::AssistantMessage {
            run_id: src.clone(),
            message: pantheon_api::message::Message::user("hello"),
        })
        .unwrap();
        sup.ledger()
            .set_queued_message(&src, Some("first follow-up"))
            .unwrap();
        sup.ledger()
            .set_queued_message(&src, Some("second follow-up"))
            .unwrap();

        let (fork, _) = sup.fork_run(&src, None).unwrap();
        assert_eq!(
            sup.ledger().queued_messages(&fork).unwrap(),
            vec![
                "first follow-up".to_string(),
                "second follow-up".to_string()
            ],
            "queued follow-ups are part of the user's intent and move to the fork"
        );
        // The source keeps its own queue: forking copies, it does not drain.
        assert_eq!(sup.ledger().queued_messages(&src).unwrap().len(), 2);
    }

    fn forkable_run(sup: &Supervisor) -> String {
        let src = new_run_id();
        sup.start_run(&src).unwrap();
        sup.emit(Event::AssistantMessage {
            run_id: src.clone(),
            message: pantheon_api::message::Message::user("hello"),
        })
        .unwrap();
        src
    }

    #[test]
    fn epoch_gated_fork_grant_and_cancel_refuse_a_stale_epoch() {
        let (sup, _dir) = fork_supervisor();
        let src = forkable_run(&sup);
        let first = sup.acquire_lease(&src).unwrap();
        assert_eq!(first.owner_epoch, 1);
        // A second acquisition is a takeover as far as the epoch is
        // concerned: the old epoch is stale from here on.
        let second = sup.acquire_lease(&src).unwrap();
        assert_eq!(second.owner_epoch, 2);

        let err = sup.fork_run_at_epoch(&src, None, 1).unwrap_err();
        assert_eq!(err.code, "RT_STALE_EPOCH", "{}", err.cause);
        let (fork, _) = sup.fork_run_at_epoch(&src, None, 2).unwrap();
        assert_eq!(
            sup.ledger_status(&fork).unwrap().as_deref(),
            Some("running")
        );

        let err = sup
            .cancel_run_at_epoch(&src, "stale cancel", 1)
            .unwrap_err();
        assert_eq!(err.code, "RT_STALE_EPOCH", "{}", err.cause);
        sup.cancel_run_at_epoch(&src, "current cancel", 2).unwrap();
        assert_eq!(
            sup.ledger_status(&src).unwrap().as_deref(),
            Some("canceled")
        );
    }

    #[test]
    fn epoch_gated_grant_refuses_a_stale_epoch_and_accepts_the_current_one() {
        let (sup, _dir) = fork_supervisor();
        let run = new_run_id();
        sup.start_run(&run).unwrap();
        sup.emit(Event::ApprovalRequested {
            run_id: run.clone(),
            scope: "call-1:shell:{}".into(),
        })
        .unwrap();
        assert_eq!(
            sup.ledger_status(&run).unwrap().as_deref(),
            Some("awaiting_approval")
        );
        let first = sup.acquire_lease(&run).unwrap();
        assert_eq!(first.owner_epoch, 1);
        sup.acquire_lease(&run).unwrap();
        let err = sup.grant_at_epoch(&run, "call-1:shell:{}", 1).unwrap_err();
        assert_eq!(err.code, "RT_STALE_EPOCH", "{}", err.cause);
        assert_eq!(
            sup.ledger_status(&run).unwrap().as_deref(),
            Some("awaiting_approval"),
            "a refused grant must not settle the approval"
        );
        sup.grant_at_epoch(&run, "call-1:shell:{}", 2).unwrap();
        assert_eq!(sup.ledger_status(&run).unwrap().as_deref(), Some("running"));
    }

    #[test]
    fn approval_freshness_uses_first_request_not_resume_reemit() {
        // A resume re-emitting ApprovalRequested must not refresh
        // the TTL: first request is ancient, re-emit is now, the
        // scope is still expired. Pending list dedups it too.
        let now = pantheon_api::logging::now_ms();
        let entry = |id: i64, ts_ms: i64| pantheon_storage::LedgerEntry {
            id,
            run_id: "run".into(),
            seq: id,
            run_seq: id,
            version: 1,
            ts_ms,
            event: Event::ApprovalRequested {
                run_id: "run".into(),
                scope: "call-1:shell:{}".into(),
            },
        };
        let entries = vec![entry(1, now - APPROVAL_TTL_MS - 1), entry(2, now)];
        let err = Supervisor::require_approval_fresh("run", "call-1:shell:{}", &entries)
            .expect_err("re-emit must not refresh the TTL");
        assert_eq!(err.code, "RT_APPROVAL_EXPIRED");
        let (requested, _resolved) = Supervisor::approval_scan(&entries);
        assert_eq!(requested, vec!["call-1:shell:{}"]);
        // A genuinely fresh first request passes.
        let fresh = vec![entry(1, now)];
        Supervisor::require_approval_fresh("run", "call-1:shell:{}", &fresh)
            .expect("fresh request is decidable");
    }

    #[test]
    fn edit_approval_moves_the_pending_scope_to_the_edited_bytes() {
        let (sup, _dir) = fork_supervisor();
        let run = new_run_id();
        sup.start_run(&run).unwrap();
        let scope = r#"call-1:shell:{"cmd":"rm -rf /tmp/x"}"#;
        sup.emit(Event::ApprovalRequested {
            run_id: run.clone(),
            scope: scope.into(),
        })
        .unwrap();
        let new_scope = sup
            .edit_approval(&run, scope, r#"{"cmd":"ls /tmp/x"}"#)
            .unwrap();
        assert_eq!(new_scope, r#"call-1:shell:{"cmd":"ls /tmp/x"}"#);
        assert_eq!(
            sup.pending_approvals(&run).unwrap(),
            vec![new_scope.clone()]
        );
        assert_eq!(
            sup.ledger_status(&run).unwrap().as_deref(),
            Some("awaiting_approval"),
            "editing does not decide; the run stays parked"
        );
        assert!(sup.grant(&run, scope).is_err());
        sup.grant(&run, &new_scope).unwrap();
        assert_eq!(sup.ledger_status(&run).unwrap().as_deref(), Some("running"));
        assert!(sup.pending_approvals(&run).unwrap().is_empty());
    }

    #[test]
    fn pause_and_resume_round_trip_through_the_ledger() {
        let (sup, _dir) = fork_supervisor();
        let run = new_run_id();
        sup.start_run(&run).unwrap();
        assert_eq!(sup.pause_run(&run).unwrap(), "paused");
        assert_eq!(sup.ledger_status(&run).unwrap().as_deref(), Some("paused"));
        assert!(sup.pause_intent(&run).unwrap());
        assert_eq!(sup.pause_run(&run).unwrap(), "paused");
        assert!(sup.resume_run(&run).unwrap());
        assert_eq!(sup.ledger_status(&run).unwrap().as_deref(), Some("running"));
        assert!(!sup.pause_intent(&run).unwrap());
        assert_eq!(sup.resume_run(&run).unwrap_err().code, "RT_NOT_PAUSED");
        assert_eq!(sup.pause_run("nope").unwrap_err().code, "RT_NO_RUN");
    }

    #[test]
    fn ungated_fork_grant_and_cancel_are_unaffected() {
        let (sup, _dir) = fork_supervisor();
        let src = forkable_run(&sup);
        let (fork, turns) = sup.fork_run(&src, None).unwrap();
        assert_eq!(turns, 1);
        assert_eq!(
            sup.ledger_status(&fork).unwrap().as_deref(),
            Some("running")
        );
        sup.cancel_run(&src, "plain cancel").unwrap();
        assert_eq!(
            sup.ledger_status(&src).unwrap().as_deref(),
            Some("canceled")
        );
    }
}
