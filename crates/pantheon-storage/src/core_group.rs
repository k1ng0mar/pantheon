pub mod ledger {
    //! Event-sourced execution ledger. Every run persists its events to SQLite;
    //! ``pantheon logs run_X`` replays them. During normal operation history is
    //! append-only (events are never updated in place); retention pruning
    //! ([`Ledger::prune_events_before_active_safe`]) and explicit run deletion
    //! ([`Ledger::delete_run`]) are the only paths that remove rows. Events carry
    //! no hash chain and no format version, so this is a local audit trail, not
    //! tamper-evident evidence against someone with write access to the file.
    use pantheon_api::error::{Layer, PantheonError};
    use pantheon_api::events::Event;
    use pantheon_api::logging::now_ms;
    use pantheon_api::todo::TodoItem;
    use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
    use serde::{Deserialize, Serialize};
    use std::path::Path;
    use std::sync::Mutex;

    /// Per-run counters, folded from the ledger's event log.
    ///
    /// `ContextTrimmed`/`ContextCompressed` are here because an operator watching
    /// those numbers is the one who needs to know a run has been quietly losing
    /// context, and the raw event stream is far too noisy to notice it in.
    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
    pub struct RunMetrics {
        pub runs_started: u64,
        pub runs_completed: u64,
        pub runs_failed: u64,
        pub runs_canceled: u64,
        pub tool_calls: u64,
        pub model_turns: u64,
        pub approvals_requested: u64,
        pub approvals_granted: u64,
        pub approvals_denied: u64,
        pub agents_spawned: u64,
        pub context_trims: u64,
        pub context_compressions: u64,
    }

    impl std::fmt::Display for RunMetrics {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(
                f,
                "{} started / {} completed / {} failed / {} canceled; {} tool calls; {} model turns; {} approvals ({} granted, {} denied); {} sub-agents; {} context trims ({} compressed)",
                self.runs_started,
                self.runs_completed,
                self.runs_failed,
                self.runs_canceled,
                self.tool_calls,
                self.model_turns,
                self.approvals_requested,
                self.approvals_granted,
                self.approvals_denied,
                self.agents_spawned,
                self.context_trims,
                self.context_compressions,
            )
        }
    }

    /// One provider attempt, recorded for diagnostics: which chain entry ran,
    /// whether it succeeded, how long it took and why it failed.
    /// One recorded image generation: which service drew it, how many frames,
    /// what it cost (when the operator declared a price), and how it ended.
    #[derive(Debug, Clone, PartialEq)]
    pub struct ImageGeneration {
        pub run_id: String,
        pub provider: String,
        pub backend: String,
        pub model: String,
        pub images: usize,
        pub ok: bool,
        /// `None` when the service has no declared price - recorded as unknown
        /// rather than guessed.
        pub cost_usd: Option<f64>,
        pub duration_ms: i64,
        pub code: Option<String>,
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct ModelAttempt {
        pub run_id: String,
        pub chain_index: usize,
        pub provider: String,
        pub model: String,
        pub ok: bool,
        pub duration_ms: u64,
        pub code: Option<String>,
    }

    /// One persisted row.
    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct LedgerEntry {
        pub id: i64,
        pub run_id: String,
        pub seq: i64,
        pub run_seq: i64,
        pub version: i64,
        pub ts_ms: i64,
        pub event: Event,
    }

    /// Latest browser narration for one browser session: the read model behind
    /// `GET /api/browser/status`'s `last_activity`. Written by
    /// [`Ledger::append`] from `Event::BrowserActivity`; keyed by session so
    /// the dashboard can poll it cheaply without scanning the events table.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct BrowserActivityView {
        pub session: String,
        pub action: String,
        pub detail: String,
        pub ts_ms: i64,
    }

    /// An artifact stored in the ledger database and served through a signed
    /// generative-UI URL. Bytes never need to be reconstructed from event JSON.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Artifact {
        pub task_id: String,
        pub mime: String,
        pub bytes: Vec<u8>,
        pub created_ms: i64,
    }

    /// A run's persisted `/goal`: objective plus its iteration budget.
    /// The TUI keeps its goal in session memory; this row is what lets a
    /// goal set from another surface (the dashboard) reach the turn
    /// child that actually runs the next turn, and survive restarts.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct RunGoal {
        pub text: String,
        pub iterations_used: u32,
        pub max_iterations: u32,
    }

    /// One `/btw` background task: the child run it drives and the run
    /// that spawned it. Status and output are not stored here; they are
    /// read from the child run's own ledger rows, so this table can
    /// never disagree with the run it points at.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct BackgroundTask {
        pub id: i64,
        pub parent_run_id: String,
        pub run_id: String,
        pub label: String,
        pub started_ms: i64,
    }

    pub struct Ledger {
        conn: Mutex<Connection>,
        /// Extra scrubber applied to every string in an event before it is
        /// stored, on top of [`pantheon_api::logging::redact`]: the
        /// runtime installs the secrets broker's exact-value registry here
        /// (see [`Ledger::set_redactor`]).
        redactor: std::sync::RwLock<Option<Redactor>>,
    }

    /// A scrubber for ledger text: returns its input with secrets replaced.
    pub type Redactor = std::sync::Arc<dyn Fn(&str) -> String + Send + Sync>;

    /// Scrub every string leaf of a JSON value in place. Keys and structure
    /// are untouched, so the row still deserializes into its `Event`.
    fn scrub_strings(v: &mut serde_json::Value, scrub: &dyn Fn(&str) -> String) {
        match v {
            serde_json::Value::String(s) => {
                let cleaned = scrub(s);
                if cleaned != *s {
                    *s = cleaned;
                }
            }
            serde_json::Value::Array(items) => {
                for item in items {
                    scrub_strings(item, scrub);
                }
            }
            serde_json::Value::Object(map) => {
                for (_, item) in map.iter_mut() {
                    scrub_strings(item, scrub);
                }
            }
            _ => {}
        }
    }

    /// Artifact size cap: generative-UI blobs are small by design; the ledger
    /// is not a blob store. 8 MiB covers SVG/PNG/JSON artifacts comfortably.
    const MAX_ARTIFACT_BYTES: usize = 8 * 1024 * 1024;

    fn valid_artifact_id(task_id: &str) -> bool {
        !task_id.is_empty()
            && task_id.len() <= 128
            && task_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    }

    fn valid_mime(mime: &str) -> bool {
        !mime.is_empty() && mime.len() <= 256 && mime.bytes().all(|b| b >= 0x20 && b != 0x7f)
    }

    fn err(code: &str, cause: String) -> PantheonError {
        PantheonError::new(
            code,
            Layer::Storage,
            false,
            cause,
            "check ledger path permissions and disk space",
            "",
        )
    }

    /// Apply `TurnRewound` markers to an ordered event stream. The named turn
    /// and everything after it up to the marker is dropped; the marker itself
    /// is kept so the audit trail shows a rewind happened. Turns started after
    /// the marker replay normally. The `events` table is never rewritten - this
    /// is a read-time projection, so raw history survives for forensics while
    /// resume and transcript rebuilds see the rewound run as if those turns
    /// never happened.
    /// Apply `TurnRewound` markers as a read-time projection: truncating at
    /// the rewound turn's `TurnStarted` also drops any earlier `TurnRewound`
    /// markers inside the truncated range from the replayed stream. That is
    /// inherent to truncation (those markers described rewinds of turns that
    /// no longer exist in the projection); the raw table is intact, and a
    /// consumer needing full rewind history must read raw rows, not replay.
    fn apply_rewinds(entries: Vec<LedgerEntry>) -> Vec<LedgerEntry> {
        let mut out: Vec<LedgerEntry> = Vec::with_capacity(entries.len());
        for entry in entries {
            if let Event::TurnRewound { turn_id, .. } = &entry.event {
                if let Some(pos) = out.iter().rposition(
                    |e| matches!(&e.event, Event::TurnStarted { turn_id: t, .. } if t == turn_id),
                ) {
                    out.truncate(pos);
                }
            }
            out.push(entry);
        }
        out
    }

    /// Extract the run id from any event.
    pub fn run_id_of(event: &Event) -> &str {
        match event {
            Event::RunStarted { run_id }
            | Event::RunProgress { run_id, .. }
            | Event::RunCompleted { run_id }
            | Event::RunFailed { run_id, .. }
            | Event::RunCanceled { run_id, .. }
            | Event::RunRecovered { run_id }
            | Event::RunPaused { run_id }
            | Event::RunResumed { run_id }
            | Event::ApprovalEdited { run_id, .. }
            | Event::AgentBound { run_id, .. }
            | Event::TurnStarted { run_id, .. }
            | Event::UserMessage { run_id, .. }
            | Event::TurnParked { run_id, .. }
            | Event::TurnCompleted { run_id, .. }
            | Event::TurnFailed { run_id, .. }
            | Event::TurnRewound { run_id, .. }
            | Event::CheckpointCreated { run_id, .. }
            | Event::ModelRequested { run_id, .. }
            | Event::ModelDelta { run_id, .. }
            | Event::ModelCompleted { run_id }
            | Event::ToolRequested { run_id, .. }
            | Event::ToolStarted { run_id, .. }
            | Event::ToolOutput { run_id, .. }
            | Event::ToolCompleted { run_id, .. }
            | Event::ToolInterrupted { run_id, .. }
            | Event::AgentSpawned { run_id, .. }
            | Event::AgentMessage { run_id, .. }
            | Event::AgentCompleted { run_id, .. }
            | Event::MemoryProposed { run_id }
            | Event::ApprovalRequested { run_id, .. }
            | Event::ApprovalGranted { run_id, .. }
            | Event::ApprovalDenied { run_id, .. }
            | Event::PreStateRecorded { run_id, .. }
            | Event::DecisionRequested { run_id, .. }
            | Event::DecisionMade { run_id, .. }
            | Event::DecisionRecorded { run_id, .. }
            | Event::ContextTrimmed { run_id, .. }
            | Event::ContextCompressed { run_id, .. }
            | Event::SessionTitled { run_id, .. }
            | Event::AssistantMessage { run_id, .. }
            | Event::ToolMessage { run_id, .. }
            | Event::ImportedReasoning { run_id, .. }
            | Event::UsageRecorded { run_id, .. }
            | Event::SteeringProvided { run_id, .. }
            | Event::AgentMessageDelivered { run_id, .. }
            | Event::UserInputRequested { run_id, .. }
            | Event::UserInputProvided { run_id, .. }
            | Event::BrowserActivity { run_id, .. }
            | Event::ScheduledTaskFailed { run_id, .. }
            | Event::ScheduledTaskRecovered { run_id, .. }
            | Event::TodosUpdated { run_id, .. }
            | Event::UiContent { run_id, .. }
            | Event::UiUpdated { run_id, .. }
            | Event::UiActionRequested { run_id, .. }
            | Event::UiActionSubmitted { run_id, .. } => run_id,
        }
    }

    const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS runs (
      run_id TEXT PRIMARY KEY,
      created_ms INTEGER NOT NULL,
      status TEXT NOT NULL DEFAULT 'running',
      title TEXT,
      agent_id TEXT,
      project TEXT,
      cancel_intent INTEGER NOT NULL DEFAULT 0,
      pause_intent INTEGER NOT NULL DEFAULT 0,
      pinned INTEGER NOT NULL DEFAULT 0,
      archived INTEGER NOT NULL DEFAULT 0,
      restart_count INTEGER NOT NULL DEFAULT 0,
      last_restart_ms INTEGER,
      fifo_paused INTEGER NOT NULL DEFAULT 0,
      auto_suspended INTEGER NOT NULL DEFAULT 0,
      recovery_summary TEXT,
      owner_epoch INTEGER NOT NULL DEFAULT 0,
      workspace TEXT
    );
    CREATE TABLE IF NOT EXISTS model_attempts (
      id INTEGER PRIMARY KEY AUTOINCREMENT,
      run_id TEXT NOT NULL,
      chain_index INTEGER NOT NULL,
      provider TEXT NOT NULL,
      model TEXT NOT NULL,
      ok INTEGER NOT NULL,
      duration_ms INTEGER NOT NULL,
      code TEXT,
      ts_ms INTEGER NOT NULL
    );
    CREATE INDEX IF NOT EXISTS idx_model_attempts_run ON model_attempts(run_id, id);
    CREATE TABLE IF NOT EXISTS image_generations (
      id INTEGER PRIMARY KEY AUTOINCREMENT,
      run_id TEXT NOT NULL,
      provider TEXT NOT NULL,
      backend TEXT NOT NULL,
      model TEXT NOT NULL,
      images INTEGER NOT NULL,
      ok INTEGER NOT NULL,
      cost_usd REAL,
      duration_ms INTEGER NOT NULL,
      code TEXT,
      ts_ms INTEGER NOT NULL
    );
    CREATE INDEX IF NOT EXISTS idx_image_generations_run ON image_generations(run_id, id);
    CREATE TABLE IF NOT EXISTS writer_claims (
      run_id TEXT PRIMARY KEY,
      token TEXT NOT NULL,
      pid INTEGER NOT NULL,
      claimed_ms INTEGER NOT NULL,
      owner_epoch INTEGER NOT NULL DEFAULT 0
    );
    CREATE TABLE IF NOT EXISTS events (
      id INTEGER PRIMARY KEY AUTOINCREMENT,
      run_id TEXT NOT NULL,
      seq INTEGER NOT NULL,
      run_seq INTEGER NOT NULL DEFAULT 0,
      version INTEGER NOT NULL DEFAULT 1,
      ts_ms INTEGER NOT NULL,
      event_json TEXT NOT NULL
    );
    CREATE INDEX IF NOT EXISTS idx_events_run ON events(run_id, seq);
    CREATE TABLE IF NOT EXISTS claims (
      key TEXT PRIMARY KEY,
      ts_ms INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS artifacts (
      task_id TEXT PRIMARY KEY,
      mime TEXT NOT NULL,
      bytes BLOB NOT NULL,
      created_ms INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS run_process_groups (
      run_id TEXT NOT NULL,
      pgid INTEGER NOT NULL,
      lease_id TEXT NOT NULL,
      created_ms INTEGER NOT NULL,
      PRIMARY KEY (run_id, pgid)
    );
    CREATE TABLE IF NOT EXISTS todos (
      run_id TEXT PRIMARY KEY,
      todos_json TEXT NOT NULL,
      updated_ms INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS message_pins (
      run_id TEXT NOT NULL,
      message_id TEXT NOT NULL,
      pinned INTEGER NOT NULL DEFAULT 1,
      ts_ms INTEGER NOT NULL,
      PRIMARY KEY (run_id, message_id)
    );
    CREATE TABLE IF NOT EXISTS browser_activity (
      session TEXT PRIMARY KEY,
      action TEXT NOT NULL,
      detail TEXT NOT NULL DEFAULT '',
      ts_ms INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS delegate_budgets (
      root_run_id TEXT PRIMARY KEY,
      used INTEGER NOT NULL,
      max_delegations INTEGER NOT NULL,
      updated_ms INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS child_restrictions (
      child_run_id TEXT PRIMARY KEY,
      parent_run_id TEXT NOT NULL,
      root_run_id TEXT NOT NULL,
      envelope_json TEXT NOT NULL,
      updated_ms INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS run_goals (
      run_id TEXT PRIMARY KEY,
      text TEXT NOT NULL,
      iterations_used INTEGER NOT NULL DEFAULT 0,
      max_iterations INTEGER NOT NULL,
      updated_ms INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS background_tasks (
      id INTEGER PRIMARY KEY AUTOINCREMENT,
      parent_run_id TEXT NOT NULL,
      run_id TEXT NOT NULL,
      label TEXT NOT NULL,
      started_ms INTEGER NOT NULL
    );
    CREATE INDEX IF NOT EXISTS idx_background_tasks_parent
      ON background_tasks(parent_run_id, id);";

    /// One row of [`Ledger::list_runs`]:
    /// `(run_id, status, created_ms, title, project, pinned, archived)`.
    /// `title` is `None` when the run has never been titled; `project` is
    /// `None` when the run was never assigned to a named project; `pinned`
    /// and `archived` are operator flags (see `set_run_pinned` /
    /// `set_run_archived`).
    pub type RunListing = (
        String,
        String,
        i64,
        Option<String>,
        Option<String>,
        bool,
        bool,
    );

    /// Well-known id of the permanent home session: the pinned, never-deleted
    /// session that is the default delivery target for scheduled jobs and the
    /// `--deliver mobile` target.
    pub const HOME_SESSION_ID: &str = "home";
    /// Display title written onto the home session's run row at creation.
    const HOME_SESSION_TITLE: &str = "Home";
    /// Restarts inside this window count toward the auto-suspend streak:
    /// a run that crashes three times in an hour is looping, not unlucky.
    /// A restart after the window has passed starts a fresh streak.
    const RESTART_SUSPEND_WINDOW_MS: i64 = 3_600_000;
    /// Restarts inside the window after which the session FIFO suspends
    /// until the operator resolves the recovered run explicitly.
    const MAX_RESTARTS_BEFORE_SUSPEND: u32 = 3;

    /// Forward-only column migrations for ledgers created before a column
    /// existed. "duplicate column name" is ignored so the migration stays
    /// idempotent (fresh databases already carry every column from SCHEMA);
    /// any other failure propagates as LEDGER_MIGRATE.
    fn migrate(conn: &Connection) -> Result<(), PantheonError> {
        let add = |sql: &str| {
            crate::add_column_once(conn, sql)
                .map_err(|e| err("LEDGER_MIGRATE", format!("migration failed ({sql}): {e}")))
        };
        add("ALTER TABLE runs ADD COLUMN title TEXT")?;
        // Run -> agent binding. A run belongs to exactly one agent profile for
        // its whole life, so this is written once when the run row is created
        // and never updated. NULL means "pre-binding run" (created before
        // profiles existed) and is read back as such rather than guessed.
        add("ALTER TABLE runs ADD COLUMN agent_id TEXT")?;
        conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_runs_agent ON runs(agent_id, created_ms DESC)",
            [],
        )
        .map_err(|e| {
            err(
                "LEDGER_MIGRATE",
                format!("migration failed (idx_runs_agent): {e}"),
            )
        })?;
        // FIFO queued follow-up messages per run (queue/steer), and the
        // run's agent mode ("plan"|"build"). The queue column holds a JSON
        // array of message strings; a pre-migration bare string is treated
        // as a one-element queue on read (see `parse_queue`). NULL = empty.
        add("ALTER TABLE runs ADD COLUMN queued_message TEXT")?;
        add("ALTER TABLE runs ADD COLUMN mode TEXT NOT NULL DEFAULT 'build'")?;
        // Named projects: user-created buckets that sessions are assigned
        // to by hand (`/project`). NULL = never assigned.
        add("ALTER TABLE runs ADD COLUMN project TEXT")?;
        conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_runs_project ON runs(project, created_ms DESC)",
            [],
        )
        .map_err(|e| {
            err(
                "LEDGER_MIGRATE",
                format!("migration failed (idx_runs_project): {e}"),
            )
        })?;
        // Cooperative cancel flag for worker-thread turns (AG-UI). The
        // in-process `AtomicBool` on `Session` cannot reach a turn running on
        // a different `Session` object (the AG-UI server builds a fresh
        // `Session` per RPC, and the dashboard kills from yet another
        // process), so cancel intent is recorded on the run row and the
        // drive loop polls it at every turn boundary. 0 = no intent,
        // 1 = wind down. `reopen_run` clears it so a continued run never
        // inherits a stale flag.
        add("ALTER TABLE runs ADD COLUMN cancel_intent INTEGER NOT NULL DEFAULT 0")?;
        // Cooperative pause flag, same channel as cancel_intent: set by
        // the pause endpoint, polled by the drive loop at turn
        // boundaries, cleared on resume/reopen.
        add("ALTER TABLE runs ADD COLUMN pause_intent INTEGER NOT NULL DEFAULT 0")?;
        // Operator session metadata: `pinned` keeps a run visually pinned
        // in the session picker; `archived` hides it from the run list
        // unless explicitly included. Direct writes like `project`: operator
        // metadata, not agent events.
        add("ALTER TABLE runs ADD COLUMN pinned INTEGER NOT NULL DEFAULT 0")?;
        add("ALTER TABLE runs ADD COLUMN archived INTEGER NOT NULL DEFAULT 0")?;
        // Crash-recovery bookkeeping: how many times the run has been
        // recovered, when the last recovery happened, whether its FIFO is
        // paused pending an operator decision, whether it auto-suspended
        // after repeated restarts, and the recovery summary shown to the
        // operator. NULL summary = never recovered.
        add("ALTER TABLE runs ADD COLUMN restart_count INTEGER NOT NULL DEFAULT 0")?;
        add("ALTER TABLE runs ADD COLUMN last_restart_ms INTEGER")?;
        add("ALTER TABLE runs ADD COLUMN fifo_paused INTEGER NOT NULL DEFAULT 0")?;
        add("ALTER TABLE runs ADD COLUMN auto_suspended INTEGER NOT NULL DEFAULT 0")?;
        add("ALTER TABLE runs ADD COLUMN recovery_summary TEXT")?;
        // Fork lineage: when a run was created by forking another run, the
        // source run id is recorded here. NULL for runs that were not forked.
        // Written once at fork creation; never updated (a fork-of-a-fork
        // points at its direct parent only, giving a clean chain, not a tree).
        add("ALTER TABLE runs ADD COLUMN forked_from TEXT")?;
        add("ALTER TABLE events ADD COLUMN run_seq INTEGER NOT NULL DEFAULT 0")?;
        add("ALTER TABLE events ADD COLUMN version INTEGER NOT NULL DEFAULT 1")?;
        // Owner epoch: bumped on every lease acquisition/takeover (see
        // `leases::RunLeaseStore::acquire`) and mirrored onto the run row
        // when a writer claim is taken, so a lagging client holding an
        // old epoch can be refused after a takeover. 0 = never leased.
        add("ALTER TABLE runs ADD COLUMN owner_epoch INTEGER NOT NULL DEFAULT 0")?;
        add("ALTER TABLE writer_claims ADD COLUMN owner_epoch INTEGER NOT NULL DEFAULT 0")?;
        // Workspace the run's latest turn executed in. An "always"
        // approval granted out-of-band (dashboard/gateway/CLI) binds to
        // this, never to the deciding process's cwd.
        add("ALTER TABLE runs ADD COLUMN workspace TEXT")?;
        Ok(())
    }

    fn has_pending_approval(
        conn: &Connection,
        run_id: &str,
        resolved_scope: Option<&str>,
    ) -> Result<bool, PantheonError> {
        let mut stmt = conn
            .prepare("SELECT event_json FROM events WHERE run_id=?1 ORDER BY id")
            .map_err(|e| err("LEDGER_APPROVAL", e.to_string()))?;
        let rows = stmt
            .query_map(params![run_id], |r| r.get::<_, String>(0))
            .map_err(|e| err("LEDGER_APPROVAL", e.to_string()))?;
        let mut requested = std::collections::HashSet::new();
        let mut resolved = std::collections::HashSet::new();
        for row in rows {
            let raw = row.map_err(|e| err("LEDGER_APPROVAL", e.to_string()))?;
            let event: Event =
                serde_json::from_str(&raw).map_err(|e| err("LEDGER_APPROVAL", e.to_string()))?;
            match event {
                Event::ApprovalRequested { scope, .. } => {
                    requested.insert(scope);
                }
                Event::ApprovalGranted { scope, .. } | Event::ApprovalDenied { scope, .. } => {
                    resolved.insert(scope);
                }
                Event::ApprovalEdited {
                    scope, new_scope, ..
                } => {
                    resolved.insert(scope);
                    requested.insert(new_scope);
                }
                _ => {}
            }
        }
        Ok(requested
            .iter()
            .any(|scope| Some(scope.as_str()) != resolved_scope && !resolved.contains(scope)))
    }

    /// One tool call that started and never completed, with the
    /// provenance a recovery pass can actually confirm from the ledger.
    /// `output_seen`/`result_seen` are about ledger rows, not about the
    /// outside world: a `ToolOutput` or `ToolMessage` row may exist while
    /// the tool's side effect is still unknown, so neither flag may be
    /// read as "the tool finished".
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct UnfinishedCall {
        pub call_id: String,
        pub tool: String,
        pub args: String,
        pub output_seen: bool,
        pub result_seen: bool,
    }

    impl Ledger {
        pub fn open(path: &Path) -> Result<Self, PantheonError> {
            if let Some(parent) = path.parent() {
                if !parent.as_os_str().is_empty() {
                    std::fs::create_dir_all(parent)
                        .map_err(|e| err("LEDGER_MKDIR", e.to_string()))?;
                }
            }
            let conn = Connection::open(path).map_err(|e| err("LEDGER_OPEN", e.to_string()))?;
            crate::configure_durability(&conn, "LEDGER")?;
            // Schema + migrations under the state-dir init lock: two processes
            // starting together must not race a forward-only migration.
            let _init = path
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .map(crate::InitLock::acquire)
                .transpose()?;
            conn.execute_batch(SCHEMA)
                .map_err(|e| err("LEDGER_SCHEMA", e.to_string()))?;
            migrate(&conn)?;
            drop(_init);
            Ok(Self {
                conn: Mutex::new(conn),
                redactor: std::sync::RwLock::new(None),
            })
        }
        pub fn open_in_memory() -> Result<Self, PantheonError> {
            let conn =
                Connection::open_in_memory().map_err(|e| err("LEDGER_OPEN", e.to_string()))?;
            crate::configure_durability(&conn, "LEDGER")?;
            conn.execute_batch(SCHEMA)
                .map_err(|e| err("LEDGER_SCHEMA", e.to_string()))?;
            migrate(&conn)?;
            Ok(Self {
                conn: Mutex::new(conn),
                redactor: std::sync::RwLock::new(None),
            })
        }

        /// Install an extra scrubber for every append (replacing any
        /// previous one). The runtime passes the secrets broker's
        /// redaction registry, so values the broker handed out are
        /// scrubbed even when they match no known key format.
        pub fn set_redactor(&self, redactor: Redactor) {
            if let Ok(mut slot) = self.redactor.write() {
                *slot = Some(redactor);
            }
        }

        /// The event as stored: every string scrubbed by the known-format redactor and
        /// the installed registry (audit SEC-16, decision D2). A key pasted into a
        /// prompt (`UserMessage`) or echoed in tool output must not reach disk.
        fn redacted_json(&self, event: &Event) -> Result<String, PantheonError> {
            let mut value =
                serde_json::to_value(event).map_err(|e| err("LEDGER_SER", e.to_string()))?;
            scrub_strings(&mut value, &|t: &str| self.scrub_text(t));
            serde_json::to_string(&value).map_err(|e| err("LEDGER_SER", e.to_string()))
        }

        /// The append-time scrubber, for other text this database stores
        /// (the session-search sidecar indexes event text in the same file).
        pub fn scrub_text(&self, text: &str) -> String {
            let text = pantheon_api::logging::redact(text);
            match self.redactor.read().ok().and_then(|r| r.clone()) {
                Some(f) => f(&text),
                None => text,
            }
        }

        /// Append without a writer claim.
        ///
        /// Turn executors use [`Ledger::append_fenced`] instead: this path is
        /// for writers that do not own a turn (cancel intents, maintenance,
        /// imports, tests). See [`Ledger::claim_writer`] for the guarantee.
        pub fn append(&self, event: &Event) -> Result<LedgerEntry, PantheonError> {
            self.append_with_claim(event, None)
        }

        /// Append only if `token` still holds the run's writer claim and
        /// `owner_epoch` still matches the epoch the claim was taken under.
        ///
        /// The check runs inside the same `BEGIN IMMEDIATE` transaction as the
        /// insert, so a superseded turn (or a second process that stole the
        /// claim) cannot commit a stale event even if it was mid-stream.
        /// A lease takeover bumps the epoch, so a writer from before the
        /// takeover fails here with `LEDGER_STALE_EPOCH` instead of
        /// clobbering the new owner's transcript.
        pub fn append_fenced(
            &self,
            event: &Event,
            token: &str,
            owner_epoch: i64,
        ) -> Result<LedgerEntry, PantheonError> {
            self.append_with_claim(event, Some((token, owner_epoch)))
        }

        /// Claim the right to write `run_id`'s event stream.
        ///
        /// A claim that is both live (its pid exists) and fresh (younger than
        /// `stale_ms`) belongs to someone else and is refused with
        /// `LEDGER_WRITER_BUSY`, naming the holder. A dead pid or a stale
        /// claim is taken over: that is what recovery after a crash needs.
        /// `owner_epoch` is the lease epoch the claim is taken under; it is
        /// stored on the claim and mirrored onto the run row, and every
        /// fenced append must carry it back.
        pub fn claim_writer(
            &self,
            run_id: &str,
            token: &str,
            pid: i64,
            stale_ms: i64,
            owner_epoch: i64,
        ) -> Result<crate::WriterClaim, PantheonError> {
            let now = now_ms();
            let mut raw = self
                .conn
                .lock()
                .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
            let conn = raw
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|e| err("LEDGER_CLAIM", e.to_string()))?;
            let existing: Option<(String, i64, i64)> = conn
                .query_row(
                    "SELECT token, pid, claimed_ms FROM writer_claims WHERE run_id = ?1",
                    params![run_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()
                .map_err(|e| err("LEDGER_CLAIM", e.to_string()))?;
            if let Some((held, held_pid, claimed_ms)) = existing {
                let same = held == token;
                let fresh = now.saturating_sub(claimed_ms) < stale_ms.max(0);
                if !same && fresh && crate::pid_is_alive(held_pid) {
                    return Err(PantheonError::new(
                        "LEDGER_WRITER_BUSY",
                        Layer::Storage,
                        false,
                        format!(
                            "run {run_id} is being written by pid {held_pid}                              (claim {claimed_ms}); refusing a second writer"
                        ),
                        "close the other session, or wait for it to finish",
                        "",
                    ));
                }
            }
            conn.execute(
                "INSERT INTO writer_claims (run_id, token, pid, claimed_ms, owner_epoch) VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(run_id) DO UPDATE SET token = excluded.token, pid = excluded.pid, claimed_ms = excluded.claimed_ms, owner_epoch = excluded.owner_epoch",
                params![run_id, token, pid, now, owner_epoch],
            )
            .map_err(|e| err("LEDGER_CLAIM", e.to_string()))?;
            // Mirror the epoch onto the run row when one exists, in the
            // same transaction as the claim, so the run row keeps the
            // epoch even after the lease row is released.
            conn.execute(
                "UPDATE runs SET owner_epoch = ?2 WHERE run_id = ?1",
                params![run_id, owner_epoch],
            )
            .map_err(|e| err("LEDGER_CLAIM", e.to_string()))?;
            conn.commit()
                .map_err(|e| err("LEDGER_CLAIM", e.to_string()))?;
            Ok(crate::WriterClaim {
                run_id: run_id.to_string(),
                token: token.to_string(),
                pid,
                claimed_ms: now,
                owner_epoch,
            })
        }

        /// Drop the claim, but only if `token` still owns it. A superseded
        /// turn must not release the claim its replacement is using.
        pub fn release_writer(&self, run_id: &str, token: &str) -> Result<(), PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
            conn.execute(
                "DELETE FROM writer_claims WHERE run_id = ?1 AND token = ?2",
                params![run_id, token],
            )
            .map_err(|e| err("LEDGER_CLAIM", e.to_string()))?;
            Ok(())
        }

        /// Current holder of `run_id`'s writer claim, if any.
        pub fn writer_claim(&self, run_id: &str) -> Option<crate::WriterClaim> {
            let conn = self.conn.lock().ok()?;
            conn.query_row(
                "SELECT token, pid, claimed_ms, owner_epoch FROM writer_claims WHERE run_id = ?1",
                params![run_id],
                |r| {
                    Ok(crate::WriterClaim {
                        run_id: run_id.to_string(),
                        token: r.get(0)?,
                        pid: r.get(1)?,
                        claimed_ms: r.get(2)?,
                        owner_epoch: r.get(3)?,
                    })
                },
            )
            .optional()
            .ok()
            .flatten()
        }

        /// The owner epoch mirrored onto `run_id`'s run row by the last
        /// writer claim, or `None` when the run has no row yet. 0 means
        /// the run was never leased.
        pub fn owner_epoch(&self, run_id: &str) -> Result<Option<i64>, PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
            conn.query_row(
                "SELECT owner_epoch FROM runs WHERE run_id = ?1",
                params![run_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| err("LEDGER_READ", e.to_string()))
        }

        /// Mirror a lease acquisition's epoch onto the run row, so a
        /// fenced append can tell the epoch moved even though the writer
        /// claim itself was never re-taken. Called by the supervisor
        /// right after a lease win; the lease store stays authoritative.
        pub fn set_owner_epoch(&self, run_id: &str, owner_epoch: i64) -> Result<(), PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
            conn.execute(
                "INSERT OR IGNORE INTO runs (run_id, created_ms, status, owner_epoch) VALUES (?1, ?2, 'running', ?3)",
                params![run_id, now_ms(), owner_epoch],
            )
            .map_err(|e| err("LEDGER_RUN", e.to_string()))?;
            conn.execute(
                "UPDATE runs SET owner_epoch = ?2 WHERE run_id = ?1",
                params![run_id, owner_epoch],
            )
            .map_err(|e| err("LEDGER_RUN", e.to_string()))?;
            Ok(())
        }

        fn append_with_claim(
            &self,
            event: &Event,
            claim: Option<(&str, i64)>,
        ) -> Result<LedgerEntry, PantheonError> {
            let run_id = run_id_of(event).to_string();
            let json = self.redacted_json(event)?;
            let ts = now_ms();
            let mut raw_conn = self
                .conn
                .lock()
                .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
            let conn = raw_conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|e| err("LEDGER_APPEND", e.to_string()))?;
            // Fenced writer: the claim must still be ours, at the epoch
            // it was taken under. Read inside the transaction so the
            // check and the insert cannot be reordered.
            if let Some((token, owner_epoch)) = claim {
                let held: Option<(String, i64)> = conn
                    .query_row(
                        "SELECT token, owner_epoch FROM writer_claims WHERE run_id = ?1",
                        params![run_id],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()
                    .map_err(|e| err("LEDGER_CLAIM", e.to_string()))?;
                match held {
                    Some((held_token, held_epoch)) if held_token == token => {
                        // The epoch that counts is the run row's mirror of
                        // the latest lease acquisition, not the claim's own
                        // stamp: a takeover bumps the lease epoch without
                        // ever re-taking the claim, and that is exactly the
                        // writer this check must fence out. A run with no
                        // row yet falls back to the claim's stamp.
                        let current_epoch: i64 = conn
                            .query_row(
                                "SELECT owner_epoch FROM runs WHERE run_id = ?1",
                                params![run_id],
                                |r| r.get(0),
                            )
                            .optional()
                            .map_err(|e| err("LEDGER_CLAIM", e.to_string()))?
                            .unwrap_or(held_epoch);
                        if current_epoch != owner_epoch {
                            return Err(PantheonError::new(
                                "LEDGER_STALE_EPOCH",
                                Layer::Storage,
                                false,
                                format!(
                                    "run {run_id}: owner epoch moved to {current_epoch}, writer held {owner_epoch}; refusing a stale append"
                                ),
                                "the run was taken over; reacquire the lease and reclaim the writer",
                                "",
                            ));
                        }
                    }
                    Some((held_token, _)) => {
                        return Err(PantheonError::new(
                            "LEDGER_STALE_WRITER",
                            Layer::Storage,
                            false,
                            format!(
                                "run {run_id}: writer claim is {held_token}, not the finished/superseded                              attempt's token; refusing a stale append"
                            ),
                            "the turn was superseded; its events stay out of the transcript",
                            "",
                        ));
                    }
                    None => {
                        return Err(PantheonError::new(
                            "LEDGER_STALE_WRITER",
                            Layer::Storage,
                            false,
                            format!(
                                "run {run_id}: writer claim is gone, not the finished/superseded                              attempt's token; refusing a stale append"
                            ),
                            "the turn was superseded; its events stay out of the transcript",
                            "",
                        ));
                    }
                }
            }
            let entry = Self::append_event_row(&conn, event, &run_id, &json, ts)?;
            conn.commit()
                .map_err(|e| err("LEDGER_APPEND", e.to_string()))?;
            Ok(entry)
        }

        /// Append `events` in one IMMEDIATE transaction, only when no run row
        /// exists for `run_id`. Returns `false` (appending nothing) when the
        /// run already exists. Migration's session import uses this so a crash
        /// partway can never leave a partial run that a retry then reports as
        /// already imported.
        pub fn append_batch_if_run_absent(
            &self,
            run_id: &str,
            events: &[Event],
        ) -> Result<bool, PantheonError> {
            let mut raw_conn = self
                .conn
                .lock()
                .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
            let conn = raw_conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|e| err("LEDGER_APPEND", e.to_string()))?;
            let exists: Option<i64> = conn
                .query_row(
                    "SELECT 1 FROM runs WHERE run_id = ?1",
                    params![run_id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|e| err("LEDGER_STATUS", e.to_string()))?;
            if exists.is_some() {
                return Ok(false);
            }
            for event in events {
                let json = self.redacted_json(event)?;
                let ts = now_ms();
                Self::append_event_row(&conn, event, run_id, &json, ts)?;
            }
            conn.commit()
                .map_err(|e| err("LEDGER_APPEND", e.to_string()))?;
            Ok(true)
        }

        /// Insert one event row and update the derived read models on an open
        /// transaction. Shared by [`Ledger::append_with_claim`] and
        /// [`Ledger::append_batch_if_run_absent`].
        fn append_event_row(
            conn: &Connection,
            event: &Event,
            run_id: &str,
            json: &str,
            ts: i64,
        ) -> Result<LedgerEntry, PantheonError> {
            if matches!(event, Event::RunStarted { .. }) {
                conn.execute(
                    "INSERT OR IGNORE INTO runs (run_id, created_ms, status) VALUES (?1, ?2, 'running')",
                    params![run_id, ts],
                ).map_err(|e| err("LEDGER_RUN", e.to_string()))?;
            }
            // Derived read model: the run's owning agent. Written once and
            // only once - a run that is already bound to a different agent is
            // a hard error, not an overwrite. Identity is immutable for the
            // life of a run; that is what makes "resume the anonymous session" safe.
            if let Event::AgentBound { agent_id, .. } = event {
                let current: Option<String> = conn
                    .query_row(
                        "SELECT agent_id FROM runs WHERE run_id = ?1",
                        params![run_id],
                        |r| r.get(0),
                    )
                    .optional()
                    .map_err(|e| err("LEDGER_AGENT_BIND", e.to_string()))?
                    .flatten();
                match current {
                    Some(existing) if existing != *agent_id => {
                        return Err(err(
                            "LEDGER_AGENT_REBOUND",
                            format!(
                                "run {run_id} is already bound to agent {existing:?}; \
                                 refusing to rebind to {agent_id:?}"
                            ),
                        ));
                    }
                    Some(_) => {}
                    None => {
                        conn.execute(
                            "UPDATE runs SET agent_id = ?2 WHERE run_id = ?1",
                            params![run_id, agent_id],
                        )
                        .map_err(|e| err("LEDGER_AGENT_BIND", e.to_string()))?;
                    }
                }
            }
            // Derived read model: the latest title event is the run's display
            // title. Overwrites unconditionally so a manual rename or a newer
            // model pass wins (last write is authoritative).
            if let Event::SessionTitled { title, .. } = event {
                conn.execute(
                    "UPDATE runs SET title = ?2 WHERE run_id = ?1",
                    params![run_id, title],
                )
                .map_err(|e| err("LEDGER_UPDATE", e.to_string()))?;
            }
            // Derived read model: latest browser narration per session. Powers
            // `GET /api/browser/status`'s `last_activity` without scanning the
            // events table (the app polls it every couple of seconds).
            if let Event::BrowserActivity {
                session,
                action,
                detail,
                ..
            } = event
            {
                conn.execute(
                    "INSERT INTO browser_activity (session, action, detail, ts_ms) VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(session) DO UPDATE SET action = excluded.action, detail = excluded.detail, ts_ms = excluded.ts_ms",
                    params![session, action, detail, ts],
                )
                .map_err(|e| err("LEDGER_UPDATE", e.to_string()))?;
            }
            if matches!(event, Event::RunFailed { .. } | Event::TurnFailed { .. }) {
                conn.execute(
                    "UPDATE runs SET status = 'failed' WHERE run_id = ?1 AND status NOT IN ('completed','failed','canceled')",
                    params![run_id],
                )
                .map_err(|e| err("LEDGER_UPDATE", e.to_string()))?;
            }
            if matches!(event, Event::RunCanceled { .. }) {
                conn.execute(
                    "UPDATE runs SET status = 'canceled' WHERE run_id = ?1 AND status NOT IN ('completed','failed','canceled')",
                    params![run_id],
                )
                .map_err(|e| err("LEDGER_UPDATE", e.to_string()))?;
            }
            if matches!(event, Event::ApprovalRequested { .. }) {
                conn.execute(
                    "UPDATE runs SET status = 'awaiting_approval' WHERE run_id = ?1 AND status NOT IN ('completed','failed','canceled')",
                    params![run_id],
                )
                .map_err(|e| err("LEDGER_UPDATE", e.to_string()))?;
            }
            if matches!(
                event,
                Event::ApprovalGranted { .. } | Event::ApprovalDenied { .. }
            ) {
                // Cancel wins the race, atomically: a decision landing
                // after the run went terminal/canceled (or cancel intent
                // was recorded) is refused inside this transaction, so
                // grant-then-resume can never resurrect a canceled run.
                let row: Option<(String, i64)> = conn
                    .query_row(
                        "SELECT status, cancel_intent FROM runs WHERE run_id = ?1",
                        params![run_id],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()
                    .map_err(|e| err("LEDGER_UPDATE", e.to_string()))?;
                if let Some((status, cancel_intent)) = row {
                    if matches!(status.as_str(), "completed" | "failed" | "canceled")
                        || cancel_intent != 0
                    {
                        return Err(err(
                            "LEDGER_APPROVAL_CANCELED",
                            format!("run {run_id} is {status}; approval decision refused"),
                        ));
                    }
                }
                let resolved_scope = match event {
                    Event::ApprovalGranted { scope, .. } | Event::ApprovalDenied { scope, .. } => {
                        Some(scope.as_str())
                    }
                    _ => None,
                };
                let status = if has_pending_approval(&conn, &run_id, resolved_scope)? {
                    "awaiting_approval"
                } else {
                    "running"
                };
                conn.execute(
                    "UPDATE runs SET status = ?2 WHERE run_id = ?1 AND status NOT IN ('completed','failed','canceled')",
                    params![run_id, status],
                )
                .map_err(|e| err("LEDGER_UPDATE", e.to_string()))?;
            }
            if matches!(event, Event::RunPaused { .. }) {
                conn.execute(
                    "UPDATE runs SET status = 'paused' WHERE run_id = ?1 AND status NOT IN ('completed','failed','canceled')",
                    params![run_id],
                )
                .map_err(|e| err("LEDGER_UPDATE", e.to_string()))?;
            }
            if matches!(event, Event::RunResumed { .. }) {
                conn.execute(
                    "UPDATE runs SET status = 'running', pause_intent = 0 WHERE run_id = ?1 AND status NOT IN ('completed','failed','canceled')",
                    params![run_id],
                )
                .map_err(|e| err("LEDGER_UPDATE", e.to_string()))?;
            }
            if matches!(event, Event::RunCompleted { .. }) {
                conn.execute(
                    "UPDATE runs SET status = 'completed' WHERE run_id = ?1 AND status NOT IN ('completed','failed','canceled')",
                    params![run_id],
                )
                .map_err(|e| err("LEDGER_UPDATE", e.to_string()))?;
            }
            conn.execute(
                "INSERT INTO events (run_id, seq, run_seq, version, ts_ms, event_json) VALUES (?1, (SELECT COALESCE(MAX(seq),0)+1 FROM events), (SELECT COALESCE(MAX(run_seq),0)+1 FROM events WHERE run_id=?1), 1, ?2, ?3)",
                params![run_id, ts, json],
            )
            .map_err(|e| err("LEDGER_APPEND", e.to_string()))?;
            let id: i64 = conn.last_insert_rowid();
            // The rowid and the global `seq` coincide only while no event row is
            // ever deleted; the stored seq is the authority, so read it back
            // rather than assuming they match.
            let (seq, run_seq, version): (i64, i64, i64) = conn
                .query_row(
                    "SELECT seq, run_seq, version FROM events WHERE id = ?1",
                    params![id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .map_err(|e| err("LEDGER_APPEND", e.to_string()))?;
            Ok(LedgerEntry {
                id,
                run_id: run_id.to_string(),
                seq,
                run_seq,
                version,
                ts_ms: ts,
                event: event.clone(),
            })
        }

        /// Latest browser narration for one browser session, from the
        /// `browser_activity` read model (maintained by [`Ledger::append`]).
        /// `None` when the session has no recorded activity yet.
        pub fn browser_activity(
            &self,
            session: &str,
        ) -> Result<Option<BrowserActivityView>, PantheonError> {
            let raw_conn = self
                .conn
                .lock()
                .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
            let row: Option<(String, String, i64)> = raw_conn
                .query_row(
                    "SELECT action, detail, ts_ms FROM browser_activity WHERE session = ?1",
                    params![session],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()
                .map_err(|e| err("LEDGER_READ", e.to_string()))?;
            Ok(row.map(|(action, detail, ts_ms)| BrowserActivityView {
                session: session.to_string(),
                action,
                detail,
                ts_ms,
            }))
        }

        /// Replay a run's events in append order, with `TurnRewound` markers
        /// applied: rewound turns are excluded as if they never happened. Raw
        /// history is preserved in the `events` table; this is the effective
        /// projection used by resume, transcript rebuilds, and the run log.
        /// Record one model attempt's outcome. Attempts are the unit the
        /// provider chain actually retries, so they are stored beside the
        /// run - not as transcript events - and read back for diagnostics
        /// ("attempt 2 of 3 timed out at 180s") without replaying the stream.
        /// Book one image generation. Best-effort by contract: the picture was
        /// already produced (and billed), so a bookkeeping failure must not
        /// turn a successful generation into an error for the user.
        pub fn record_image_generation(&self, g: &ImageGeneration) -> Result<(), PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
            conn.execute(
                "INSERT INTO image_generations (run_id, provider, backend, model, images, ok, cost_usd, duration_ms, code, ts_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![
                    g.run_id,
                    g.provider,
                    g.backend,
                    g.model,
                    g.images as i64,
                    g.ok as i64,
                    g.cost_usd,
                    g.duration_ms,
                    g.code,
                    now_ms()
                ],
            )
            .map_err(|e| err("LEDGER_IMAGE_GEN", e.to_string()))?;
            Ok(())
        }

        /// Every generation recorded for a run, oldest first.
        pub fn image_generations(
            &self,
            run_id: &str,
        ) -> Result<Vec<ImageGeneration>, PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
            let mut stmt = conn
                .prepare(
                    "SELECT run_id, provider, backend, model, images, ok, cost_usd, duration_ms, code
                     FROM image_generations WHERE run_id = ?1 ORDER BY id ASC",
                )
                .map_err(|e| err("LEDGER_IMAGE_GEN", e.to_string()))?;
            let rows = stmt
                .query_map(params![run_id], |r| {
                    Ok(ImageGeneration {
                        run_id: r.get(0)?,
                        provider: r.get(1)?,
                        backend: r.get(2)?,
                        model: r.get(3)?,
                        images: r.get::<_, i64>(4)? as usize,
                        ok: r.get::<_, i64>(5)? != 0,
                        cost_usd: r.get(6)?,
                        duration_ms: r.get(7)?,
                        code: r.get(8)?,
                    })
                })
                .map_err(|e| err("LEDGER_IMAGE_GEN", e.to_string()))?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(|e| err("LEDGER_IMAGE_GEN", e.to_string()))?);
            }
            Ok(out)
        }

        /// Total images and spend recorded for a run, for `/status` and the CLI.
        pub fn image_spend(&self, run_id: &str) -> Result<(usize, f64), PantheonError> {
            let gens = self.image_generations(run_id)?;
            let images = gens.iter().filter(|g| g.ok).map(|g| g.images).sum();
            let cost = gens.iter().filter_map(|g| g.cost_usd).sum();
            Ok((images, cost))
        }

        /// Persist one committed delegation against a root run's budget:
        /// `(root_run_id, used, max)`. Upsert, never reset: `used` only
        /// grows (a rollback never reaches this call - it happens before
        /// commit), so a restarted tree resumes from what it already spent
        /// instead of re-spending its full budget. See
        /// [`Ledger::delegation_budgets`].
        pub fn record_delegation_budget(
            &self,
            root_run_id: &str,
            used: u64,
            max_delegations: u32,
        ) -> Result<(), PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
            conn.execute(
                "INSERT INTO delegate_budgets (root_run_id, used, max_delegations, updated_ms)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(root_run_id) DO UPDATE SET used = excluded.used, max_delegations = excluded.max_delegations, updated_ms = excluded.updated_ms",
                params![root_run_id, used as i64, max_delegations as i64, now_ms()],
            )
            .map_err(|e| err("LEDGER_DELEGATE_BUDGET", e.to_string()))?;
            Ok(())
        }

        /// Every persisted delegation budget, as `(root_run_id, used, max)`.
        /// Startup recovery restores these into the process-wide budget
        /// store; an empty table means no tree ever persisted a delegation.
        pub fn delegation_budgets(&self) -> Result<Vec<(String, u64, u32)>, PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
            let mut stmt = conn
                .prepare("SELECT root_run_id, used, max_delegations FROM delegate_budgets")
                .map_err(|e| err("LEDGER_DELEGATE_BUDGET", e.to_string()))?;
            let rows = stmt
                .query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, i64>(1)? as u64,
                        r.get::<_, i64>(2)? as u32,
                    ))
                })
                .map_err(|e| err("LEDGER_DELEGATE_BUDGET", e.to_string()))?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(|e| err("LEDGER_DELEGATE_BUDGET", e.to_string()))?);
            }
            Ok(out)
        }

        /// Persist one delegated child's restriction envelope: the
        /// intersected policy / credential grants / depth / modes /
        /// workspace / root link captured at spawn, as opaque JSON
        /// the runtime owns the shape of. An out-of-band resume of
        /// the child run reapplies it instead of rebuilding a fresh
        /// root session. Upsert: a re-spawn of the same child id
        /// replaces the envelope wholesale.
        pub fn record_child_restriction(
            &self,
            child_run_id: &str,
            parent_run_id: &str,
            root_run_id: &str,
            envelope_json: &str,
        ) -> Result<(), PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
            conn.execute(
                "INSERT INTO child_restrictions (child_run_id, parent_run_id, root_run_id, envelope_json, updated_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(child_run_id) DO UPDATE SET parent_run_id = excluded.parent_run_id, root_run_id = excluded.root_run_id, envelope_json = excluded.envelope_json, updated_ms = excluded.updated_ms",
                params![child_run_id, parent_run_id, root_run_id, envelope_json, now_ms()],
            )
            .map_err(|e| err("LEDGER_CHILD_RESTRICTION", e.to_string()))?;
            Ok(())
        }

        /// The persisted restriction envelope for one child run, as
        /// `(parent_run_id, root_run_id, envelope_json)`. `None` for
        /// a root run, or a child spawned before envelopes existed.
        pub fn child_restriction(
            &self,
            child_run_id: &str,
        ) -> Result<Option<(String, String, String)>, PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
            conn.query_row(
                "SELECT parent_run_id, root_run_id, envelope_json FROM child_restrictions WHERE child_run_id = ?1",
                params![child_run_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
            .map_err(|e| err("LEDGER_CHILD_RESTRICTION", e.to_string()))
        }

        /// Every persisted child restriction, as
        /// `(child_run_id, parent_run_id, root_run_id, envelope_json)`.
        /// Startup recovery restores the child -> root budget links
        /// from these rows.
        pub fn child_restrictions(
            &self,
        ) -> Result<Vec<(String, String, String, String)>, PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
            let mut stmt = conn
                .prepare(
                    "SELECT child_run_id, parent_run_id, root_run_id, envelope_json FROM child_restrictions",
                )
                .map_err(|e| err("LEDGER_CHILD_RESTRICTION", e.to_string()))?;
            let rows = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
                .map_err(|e| err("LEDGER_CHILD_RESTRICTION", e.to_string()))?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(|e| err("LEDGER_CHILD_RESTRICTION", e.to_string()))?);
            }
            Ok(out)
        }

        /// The parent run that spawned `child_run_id`, derived from
        /// the ledger's `AgentSpawned` rows. This is the fallback
        /// for children spawned before restriction envelopes (and
        /// their durable root links) existed: their parentage is
        /// still on the parent's event stream. Latest spawn row
        /// wins. `None` when no spawn row names the child.
        pub fn delegation_parent_of(
            &self,
            child_run_id: &str,
        ) -> Result<Option<String>, PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
            let mut stmt = conn
                .prepare(
                    "SELECT run_id, event_json FROM events WHERE event_json LIKE '%AgentSpawned%' ORDER BY id",
                )
                .map_err(|e| err("LEDGER_CHILD_RESTRICTION", e.to_string()))?;
            let rows = stmt
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
                .map_err(|e| err("LEDGER_CHILD_RESTRICTION", e.to_string()))?;
            let mut parent = None;
            for row in rows {
                let (run_id, json) =
                    row.map_err(|e| err("LEDGER_CHILD_RESTRICTION", e.to_string()))?;
                if let Ok(Event::AgentSpawned {
                    child_run_id: Some(child),
                    ..
                }) = serde_json::from_str::<Event>(&json)
                {
                    if child == child_run_id {
                        parent = Some(run_id);
                    }
                }
            }
            Ok(parent)
        }

        pub fn record_model_attempt(&self, attempt: &ModelAttempt) -> Result<(), PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
            conn.execute(
                "INSERT INTO model_attempts (run_id, chain_index, provider, model, ok, duration_ms, code, ts_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    attempt.run_id,
                    attempt.chain_index as i64,
                    attempt.provider,
                    attempt.model,
                    attempt.ok as i64,
                    attempt.duration_ms as i64,
                    attempt.code,
                    now_ms()
                ],
            )
            .map_err(|e| err("LEDGER_ATTEMPT", e.to_string()))?;
            Ok(())
        }

        /// Attempts for one run, oldest first.
        pub fn model_attempts(&self, run_id: &str) -> Result<Vec<ModelAttempt>, PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
            let mut stmt = conn
                .prepare(
                    "SELECT run_id, chain_index, provider, model, ok, duration_ms, code
                     FROM model_attempts WHERE run_id = ?1 ORDER BY id ASC",
                )
                .map_err(|e| err("LEDGER_ATTEMPT", e.to_string()))?;
            let rows = stmt
                .query_map(params![run_id], |r| {
                    Ok(ModelAttempt {
                        run_id: r.get(0)?,
                        chain_index: r.get::<_, i64>(1)? as usize,
                        provider: r.get(2)?,
                        model: r.get(3)?,
                        ok: r.get::<_, i64>(4)? != 0,
                        duration_ms: r.get::<_, i64>(5)? as u64,
                        code: r.get(6)?,
                    })
                })
                .map_err(|e| err("LEDGER_ATTEMPT", e.to_string()))?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(|e| err("LEDGER_ATTEMPT", e.to_string()))?);
            }
            Ok(out)
        }

        pub fn replay(&self, run_id: &str) -> Result<Vec<LedgerEntry>, PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
            let mut stmt = conn
                .prepare(
                    "SELECT id, run_id, seq, run_seq, version, ts_ms, event_json FROM events WHERE run_id = ?1 ORDER BY run_seq, id",
                )
                .map_err(|e| err("LEDGER_REPLAY", e.to_string()))?;
            let rows = stmt
                .query_map(params![run_id], |row| {
                    let json: String = row.get(6)?;
                    let event: Event = serde_json::from_str(&json).map_err(|e| {
                        rusqlite::Error::FromSqlConversionFailure(
                            6,
                            rusqlite::types::Type::Text,
                            e.into(),
                        )
                    })?;
                    Ok(LedgerEntry {
                        id: row.get(0)?,
                        run_id: row.get(1)?,
                        seq: row.get(2)?,
                        run_seq: row.get(3)?,
                        version: row.get(4)?,
                        ts_ms: row.get(5)?,
                        event,
                    })
                })
                .map_err(|e| err("LEDGER_RETRY", e.to_string()))?;
            let mut out = vec![];
            for r in rows {
                out.push(r.map_err(|e| err("LEDGER_RECON", e.to_string()))?);
            }
            Ok(apply_rewinds(out))
        }

        /// Usage accounting rows in `[from_ms, to_ms)`, for `pantheon stats`.
        /// Filters on the serialized variant tag in SQL so a month of events
        /// doesn't need full deserialization; only `UsageRecorded` rows are
        /// decoded. Rewind truncation is intentionally NOT applied: stats
        /// reports tokens actually consumed, including rewound turns.
        pub fn usage_between(
            &self,
            from_ms: i64,
            to_ms: i64,
        ) -> Result<Vec<LedgerEntry>, PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
            let mut stmt = conn
                .prepare(
                    "SELECT id, run_id, seq, run_seq, version, ts_ms, event_json FROM events \
                     WHERE ts_ms >= ?1 AND ts_ms < ?2 AND event_json LIKE '%\"UsageRecorded\"%' \
                     ORDER BY ts_ms, id",
                )
                .map_err(|e| err("LEDGER_USAGE", e.to_string()))?;
            let rows = stmt
                .query_map(params![from_ms, to_ms], |row| {
                    let json: String = row.get(6)?;
                    let event: Event = serde_json::from_str(&json).map_err(|e| {
                        rusqlite::Error::FromSqlConversionFailure(
                            6,
                            rusqlite::types::Type::Text,
                            e.into(),
                        )
                    })?;
                    Ok(LedgerEntry {
                        id: row.get(0)?,
                        run_id: row.get(1)?,
                        seq: row.get(2)?,
                        run_seq: row.get(3)?,
                        version: row.get(4)?,
                        ts_ms: row.get(5)?,
                        event,
                    })
                })
                .map_err(|e| err("LEDGER_USAGE", e.to_string()))?;
            let mut out = vec![];
            for r in rows {
                out.push(r.map_err(|e| err("LEDGER_USAGE", e.to_string()))?);
            }
            Ok(out)
        }

        /// Idempotency claim for the scheduler (spec section 21): occurrence key,
        /// replay-safe. Returns true if this claimer was the first.
        ///
        /// Shares the `claims` table with `ClaimStore`: a key claimed here is
        /// also claimed as far as `ClaimStore::claim` is concerned, and vice
        /// versa, whenever both stores are opened on the same database file.
        pub fn claim(&self, key: &str) -> Result<bool, PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
            let inserted = conn
                .execute(
                    "INSERT OR IGNORE INTO claims (key, ts_ms) VALUES (?1, ?2)",
                    params![key, now_ms()],
                )
                .map_err(|e| err("LEDGER_CLAIM", e.to_string()))?;
            Ok(inserted == 1)
        }

        /// Store generative-UI bytes by task id.  `INSERT OR REPLACE` makes
        /// retries of the same task deterministic while the signed URL remains
        /// the only client-visible locator.
        pub fn put_artifact(
            &self,
            task_id: &str,
            mime: &str,
            bytes: &[u8],
        ) -> Result<Artifact, PantheonError> {
            if !valid_artifact_id(task_id) {
                return Err(err(
                    "ARTIFACT_ID",
                    "artifact task id is not a safe path component".into(),
                ));
            }
            if !valid_mime(mime) {
                return Err(err(
                    "ARTIFACT_MIME",
                    "artifact mime type contains invalid header characters".into(),
                ));
            }
            if bytes.len() > MAX_ARTIFACT_BYTES {
                return Err(err(
                    "ARTIFACT_TOO_LARGE",
                    format!(
                        "artifact is {} bytes; the cap is {MAX_ARTIFACT_BYTES}",
                        bytes.len()
                    ),
                ));
            }
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
            let ts = now_ms();
            conn.execute(
                "INSERT INTO artifacts (task_id, mime, bytes, created_ms) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(task_id) DO UPDATE SET mime=excluded.mime, bytes=excluded.bytes, created_ms=excluded.created_ms",
                params![task_id, mime, bytes, ts],
            )
            .map_err(|e| err("LEDGER_ARTIFACT", e.to_string()))?;
            Ok(Artifact {
                task_id: task_id.to_string(),
                mime: mime.to_string(),
                bytes: bytes.to_vec(),
                created_ms: ts,
            })
        }

        pub fn artifact(&self, task_id: &str) -> Result<Option<Artifact>, PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
            conn.query_row(
                "SELECT task_id, mime, bytes, created_ms FROM artifacts WHERE task_id=?1",
                params![task_id],
                |r| {
                    Ok(Artifact {
                        task_id: r.get(0)?,
                        mime: r.get(1)?,
                        bytes: r.get(2)?,
                        created_ms: r.get(3)?,
                    })
                },
            )
            .optional()
            .map_err(|e| err("LEDGER_ARTIFACT", e.to_string()))
        }

        /// Replace the run's todo snapshot (upsert). The event stream keeps
        /// every `TodosUpdated` change for the transcript; this table is the
        /// restart-safe *current* list, reloaded into the session on resume.
        pub fn set_todos(&self, run_id: &str, items: &[TodoItem]) -> Result<(), PantheonError> {
            let json =
                serde_json::to_string(items).map_err(|e| err("LEDGER_TODO", e.to_string()))?;
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
            let ts = now_ms();
            conn.execute(
                "INSERT INTO todos (run_id, todos_json, updated_ms) VALUES (?1, ?2, ?3)
                 ON CONFLICT(run_id) DO UPDATE SET todos_json=excluded.todos_json, updated_ms=excluded.updated_ms",
                params![run_id, json, ts],
            )
            .map_err(|e| err("LEDGER_TODO", e.to_string()))?;
            Ok(())
        }

        /// The run's persisted todo snapshot. Empty when the run never set
        /// one; a corrupt row is an error, not a silent empty list, so a
        /// broken snapshot can never masquerade as "no plan".
        pub fn todos(&self, run_id: &str) -> Result<Vec<TodoItem>, PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
            let json: Option<String> = conn
                .query_row(
                    "SELECT todos_json FROM todos WHERE run_id=?1",
                    params![run_id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|e| err("LEDGER_TODO", e.to_string()))?;
            match json {
                None => Ok(Vec::new()),
                Some(j) => serde_json::from_str(&j).map_err(|e| err("LEDGER_TODO", e.to_string())),
            }
        }

        /// The run's persisted goal, if one is set.
        pub fn run_goal(&self, run_id: &str) -> Result<Option<RunGoal>, PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
            conn.query_row(
                "SELECT text, iterations_used, max_iterations FROM run_goals WHERE run_id=?1",
                params![run_id],
                |r| {
                    Ok(RunGoal {
                        text: r.get(0)?,
                        iterations_used: r.get::<_, i64>(1)?.max(0) as u32,
                        max_iterations: r.get::<_, i64>(2)?.max(0) as u32,
                    })
                },
            )
            .optional()
            .map_err(|e| err("LEDGER_GOAL", e.to_string()))
        }

        /// Set (or replace) the run's goal. Replacing resets the
        /// iteration count: the budget belongs to the objective, and a
        /// new objective has spent none of it.
        pub fn set_run_goal(
            &self,
            run_id: &str,
            text: &str,
            max_iterations: u32,
        ) -> Result<RunGoal, PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
            conn.execute(
                "INSERT INTO run_goals (run_id, text, iterations_used, max_iterations, updated_ms)
                 VALUES (?1, ?2, 0, ?3, ?4)
                 ON CONFLICT(run_id) DO UPDATE SET text=excluded.text,
                   iterations_used=0, max_iterations=excluded.max_iterations,
                   updated_ms=excluded.updated_ms",
                params![run_id, text, max_iterations, now_ms()],
            )
            .map_err(|e| err("LEDGER_GOAL", e.to_string()))?;
            Ok(RunGoal {
                text: text.to_string(),
                iterations_used: 0,
                max_iterations,
            })
        }

        /// Drop the run's goal. True when one was set.
        pub fn clear_run_goal(&self, run_id: &str) -> Result<bool, PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
            let n = conn
                .execute("DELETE FROM run_goals WHERE run_id=?1", params![run_id])
                .map_err(|e| err("LEDGER_GOAL", e.to_string()))?;
            Ok(n > 0)
        }

        /// Retune the goal's iteration cap, keeping the count spent.
        /// `None` when no goal is set, so the caller can say so instead
        /// of inventing a goal to retune.
        pub fn set_run_goal_max(
            &self,
            run_id: &str,
            max_iterations: u32,
        ) -> Result<Option<RunGoal>, PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
            let n = conn
                .execute(
                    "UPDATE run_goals SET max_iterations=?2, updated_ms=?3 WHERE run_id=?1",
                    params![run_id, max_iterations, now_ms()],
                )
                .map_err(|e| err("LEDGER_GOAL", e.to_string()))?;
            if n == 0 {
                return Ok(None);
            }
            drop(conn);
            self.run_goal(run_id)
        }

        /// Spend one goal iteration on a turn about to start.
        /// `None` = no goal set (nothing to spend), `Some(true)` =
        /// spent, `Some(false)` = cap exhausted and nothing spent.
        /// The increment is one conditional UPDATE, so two surfaces
        /// starting turns at once cannot both spend the last iteration.
        pub fn consume_run_goal_iteration(
            &self,
            run_id: &str,
        ) -> Result<Option<bool>, PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
            let n = conn
                .execute(
                    "UPDATE run_goals SET iterations_used=iterations_used+1, updated_ms=?2
                     WHERE run_id=?1 AND iterations_used < max_iterations",
                    params![run_id, now_ms()],
                )
                .map_err(|e| err("LEDGER_GOAL", e.to_string()))?;
            if n > 0 {
                return Ok(Some(true));
            }
            let exists: bool = conn
                .query_row(
                    "SELECT COUNT(*) FROM run_goals WHERE run_id=?1",
                    params![run_id],
                    |r| r.get::<_, i64>(0),
                )
                .map(|c| c > 0)
                .map_err(|e| err("LEDGER_GOAL", e.to_string()))?;
            Ok(exists.then_some(false))
        }

        /// Record a `/btw` background task driving `run_id` for
        /// `parent_run_id`. The id is the table's autoincrement, so
        /// `bg-<id>` names one task across every run.
        pub fn create_background_task(
            &self,
            parent_run_id: &str,
            run_id: &str,
            label: &str,
        ) -> Result<BackgroundTask, PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
            let started_ms = now_ms();
            conn.execute(
                "INSERT INTO background_tasks (parent_run_id, run_id, label, started_ms)
                 VALUES (?1, ?2, ?3, ?4)",
                params![parent_run_id, run_id, label, started_ms],
            )
            .map_err(|e| err("LEDGER_BG", e.to_string()))?;
            Ok(BackgroundTask {
                id: conn.last_insert_rowid(),
                parent_run_id: parent_run_id.to_string(),
                run_id: run_id.to_string(),
                label: label.to_string(),
                started_ms,
            })
        }

        fn background_task_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<BackgroundTask> {
            Ok(BackgroundTask {
                id: r.get(0)?,
                parent_run_id: r.get(1)?,
                run_id: r.get(2)?,
                label: r.get(3)?,
                started_ms: r.get(4)?,
            })
        }

        /// Every background task spawned from `parent_run_id`, oldest first.
        pub fn background_tasks(
            &self,
            parent_run_id: &str,
        ) -> Result<Vec<BackgroundTask>, PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
            let mut stmt = conn
                .prepare(
                    "SELECT id, parent_run_id, run_id, label, started_ms
                     FROM background_tasks WHERE parent_run_id=?1 ORDER BY id",
                )
                .map_err(|e| err("LEDGER_BG", e.to_string()))?;
            let rows = stmt
                .query_map(params![parent_run_id], Self::background_task_row)
                .map_err(|e| err("LEDGER_BG", e.to_string()))?;
            rows.collect::<Result<Vec<_>, _>>()
                .map_err(|e| err("LEDGER_BG", e.to_string()))
        }

        /// One background task by id.
        pub fn background_task(&self, id: i64) -> Result<Option<BackgroundTask>, PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
            conn.query_row(
                "SELECT id, parent_run_id, run_id, label, started_ms
                 FROM background_tasks WHERE id=?1",
                params![id],
                Self::background_task_row,
            )
            .optional()
            .map_err(|e| err("LEDGER_BG", e.to_string()))
        }

        /// Associate a process group with a run and the lease that owns it.
        pub fn register_process_group(
            &self,
            run_id: &str,
            pgid: i32,
            lease_id: &str,
        ) -> Result<(), PantheonError> {
            if pgid <= 1 {
                return Err(err("LEDGER_PGID", "invalid process group id".into()));
            }
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
            conn.execute(
                "INSERT OR REPLACE INTO run_process_groups (run_id, pgid, lease_id, created_ms) VALUES (?1, ?2, ?3, ?4)",
                params![run_id, pgid, lease_id, now_ms()],
            )
            .map_err(|e| err("LEDGER_PGID", e.to_string()))?;
            Ok(())
        }

        pub fn process_groups(
            &self,
            run_id: &str,
            lease_id: &str,
        ) -> Result<Vec<i32>, PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
            let mut stmt = conn
                .prepare(
                    "SELECT pgid FROM run_process_groups WHERE run_id=?1 AND lease_id=?2 ORDER BY pgid",
                )
                .map_err(|e| err("LEDGER_PGID", e.to_string()))?;
            let rows = stmt
                .query_map(params![run_id, lease_id], |r| r.get(0))
                .map_err(|e| err("LEDGER_PGID", e.to_string()))?;
            let mut out = vec![];
            for row in rows {
                out.push(row.map_err(|e| err("LEDGER_PGID", e.to_string()))?);
            }
            Ok(out)
        }

        /// Delete a run's process-group row. Takes `lease_id` deliberately:
        /// an unowned variant would let any process with ledger access reap
        /// another lease's process group, so the ownership check is not
        /// optional and there is no ungated twin of this method.
        pub fn unregister_process_group_owned(
            &self,
            run_id: &str,
            pgid: i32,
            lease_id: &str,
        ) -> Result<(), PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
            conn.execute(
                "DELETE FROM run_process_groups WHERE run_id=?1 AND pgid=?2 AND lease_id=?3",
                params![run_id, pgid, lease_id],
            )
            .map_err(|e| err("LEDGER_PGID", e.to_string()))?;
            Ok(())
        }

        /// Does a durable claim already exist for this key?
        pub fn is_claimed(&self, key: &str) -> Result<bool, PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
            Ok(conn
                .query_row(
                    "SELECT COUNT(*) FROM claims WHERE key = ?1",
                    params![key],
                    |r| r.get::<_, i64>(0),
                )
                .map(|n| n > 0)
                .optional()
                .map_err(|e| err("LEDGER_CLAIM", e.to_string()))?
                .unwrap_or(false))
        }

        pub fn status(&self, run_id: &str) -> Result<Option<String>, PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
            conn.query_row(
                "SELECT status FROM runs WHERE run_id=?1",
                params![run_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| err("LEDGER_STATUS", e.to_string()))
        }

        /// The agent profile bound to this run, if any.
        ///
        /// `None` means the run predates profiles (or was never bound); it is
        /// never defaulted to a profile name, because guessing an owner would
        /// make a run look like it belongs to an agent that never ran it.
        pub fn run_agent(&self, run_id: &str) -> Result<Option<String>, PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
            conn.query_row(
                "SELECT agent_id FROM runs WHERE run_id=?1",
                params![run_id],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()
            .map(|o| o.flatten())
            .map_err(|e| err("LEDGER_AGENT_BIND", e.to_string()))
        }

        /// List recent runs, newest first. Powers the REPL `/runs` picker and
        /// auto-resume. `limit` bounds the row count. The fourth element is the
        /// run's current display title (`None` = never titled).
        pub fn list_runs(&self, limit: usize) -> Result<Vec<RunListing>, PantheonError> {
            self.list_runs_filtered(limit, false)
        }

        /// Like [`Ledger::list_runs`], but archived runs are excluded by the
        /// SQL query itself unless `include_archived` is set. Session-list
        /// surfaces use this: filtering archived rows in Rust after `LIMIT`
        /// starved the list whenever the newest window was archive-heavy (the
        /// dashboard fetched `limit * 4` rows and still underfilled past 75%
        /// archived, and the home row could fall outside the window entirely).
        pub fn list_runs_visible(
            &self,
            limit: usize,
            include_archived: bool,
        ) -> Result<Vec<RunListing>, PantheonError> {
            self.list_runs_filtered(limit, !include_archived)
        }

        /// Like [`Self::list_runs_visible`], but `status` and `query`
        /// (substring over run id or title, case-insensitive) filter in SQL
        /// before LIMIT. Filtering in Rust after LIMIT starved filtered
        /// pages: a page of the newest `limit` rows could contain zero
        /// matches even when older rows matched.
        pub fn list_runs_visible_filtered(
            &self,
            limit: usize,
            include_archived: bool,
            status: Option<&str>,
            query: Option<&str>,
        ) -> Result<Vec<RunListing>, PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
            let mut sql = "SELECT run_id, status, created_ms, title, project, pinned, archived FROM runs WHERE (?2 = 0 OR archived = 0)".to_string();
            let mut params: Vec<rusqlite::types::Value> =
                vec![(limit as i64).into(), i64::from(!include_archived).into()];
            // Numbered placeholders must match the positional params slice
            // (rusqlite binds ?N by position), so number them dynamically:
            // a missing status filter must not shift the query's numbers.
            let mut next_param = 3;
            if let Some(s) = status.filter(|s| !s.is_empty()) {
                sql.push_str(&format!(" AND status = ?{next_param}"));
                next_param += 1;
                params.push(s.to_string().into());
            }
            if let Some(q) = query.filter(|q| !q.is_empty()) {
                // Escape LIKE wildcards so the query is a literal substring.
                let escaped = q
                    .replace('\\', "\\\\")
                    .replace('%', "\\%")
                    .replace('_', "\\_");
                let a = next_param;
                let b = next_param + 1;
                sql.push_str(&format!(
                    " AND (LOWER(run_id) LIKE LOWER(?{a}) ESCAPE '\\' OR LOWER(COALESCE(title, '')) LIKE LOWER(?{b}) ESCAPE '\\')"
                ));
                let pat = format!("%{escaped}%");
                params.push(pat.clone().into());
                params.push(pat.into());
            }
            sql.push_str(" ORDER BY created_ms DESC, rowid DESC LIMIT ?1");
            let mut stmt = conn
                .prepare(&sql)
                .map_err(|e| err("LEDGER_QUERY", e.to_string()))?;
            let param_refs: Vec<&dyn rusqlite::types::ToSql> = params
                .iter()
                .map(|v| v as &dyn rusqlite::types::ToSql)
                .collect();
            let rows = stmt
                .query_map(&param_refs[..], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, Option<String>>(3)?,
                        r.get::<_, Option<String>>(4)?,
                        r.get::<_, i64>(5)? != 0,
                        r.get::<_, i64>(6)? != 0,
                    ))
                })
                .map_err(|e| err("LEDGER_QUERY", e.to_string()))?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(|e| err("LEDGER_QUERY", e.to_string()))?);
            }
            Ok(out)
        }

        fn list_runs_filtered(
            &self,
            limit: usize,
            exclude_archived: bool,
        ) -> Result<Vec<RunListing>, PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
            let mut stmt = conn
                .prepare(
                    "SELECT run_id, status, created_ms, title, project, pinned, archived FROM runs WHERE (?2 = 0 OR archived = 0) ORDER BY created_ms DESC, rowid DESC LIMIT ?1",
                )
                .map_err(|e| err("LEDGER_QUERY", e.to_string()))?;
            let rows = stmt
                .query_map(params![limit as i64, i64::from(exclude_archived)], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, Option<String>>(3)?,
                        r.get::<_, Option<String>>(4)?,
                        r.get::<_, i64>(5)? != 0,
                        r.get::<_, i64>(6)? != 0,
                    ))
                })
                .map_err(|e| err("LEDGER_QUERY", e.to_string()))?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(|e| err("LEDGER_QUERY", e.to_string()))?);
            }
            Ok(out)
        }

        /// Auto-create the home session on first access. Idempotent: when the
        /// run row already exists this is a no-op. Delivery surfaces call
        /// this before writing, because the row has to exist before an event
        /// lands in it; a session *list* does not, so opening one never
        /// creates a session nobody asked for. A fresh install therefore has
        /// no home row until the first delivery.
        /// The row is created directly (single statement, so two racing first
        /// accesses cannot both win) and gets a `RunStarted` birth event, which
        /// keeps `replay("home")` non-empty for the run-detail endpoints.
        pub fn ensure_home_session(&self) -> Result<(), PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
            let inserted = conn
                .execute(
                    "INSERT OR IGNORE INTO runs (run_id, created_ms, status, title) VALUES (?1, ?2, 'running', ?3)",
                    params![HOME_SESSION_ID, now_ms(), HOME_SESSION_TITLE],
                )
                .map_err(|e| err("LEDGER_HOME", e.to_string()))?;
            drop(conn);
            if inserted > 0 {
                self.append(&Event::RunStarted {
                    run_id: HOME_SESSION_ID.to_string(),
                })?;
            }
            Ok(())
        }

        /// Move the home session to the front of a run listing, keeping the
        /// relative order of everything else. Session-list surfaces call this
        /// after fetching their (recency-sorted) rows so the pinned session
        /// always leads, no matter how old its last activity is.
        pub fn pin_home_first(mut listings: Vec<RunListing>) -> Vec<RunListing> {
            if let Some(pos) = listings
                .iter()
                .position(|(id, _, _, _, _, _, _)| id == HOME_SESSION_ID)
            {
                let home = listings.remove(pos);
                listings.insert(0, home);
            }
            listings
        }

        /// The current display title for one run (latest `SessionTitled`
        /// event), or `None` when the run was never titled.
        pub fn run_title(&self, run_id: &str) -> Result<Option<String>, PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
            conn.query_row(
                "SELECT title FROM runs WHERE run_id=?1",
                params![run_id],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()
            .map_err(|e| err("LEDGER_STATUS", e.to_string()))
            .map(|o| o.flatten())
        }

        /// The run's named project, if it was ever assigned one (`/project`).
        /// `None` = unassigned, which the session picker treats as its own
        /// implicit group rather than guessing.
        pub fn run_project(&self, run_id: &str) -> Result<Option<String>, PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
            conn.query_row(
                "SELECT project FROM runs WHERE run_id=?1",
                params![run_id],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()
            .map_err(|e| err("LEDGER_PROJECT", e.to_string()))
            .map(|o| o.flatten())
        }

        /// Assign a run to a named project, or pass `None` to unassign it.
        /// Direct write like `agent_id`: project membership is operator
        /// metadata, not an agent event.
        pub fn set_run_project(
            &self,
            run_id: &str,
            project: Option<&str>,
        ) -> Result<(), PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
            conn.execute(
                "UPDATE runs SET project = ?2 WHERE run_id = ?1",
                params![run_id, project],
            )
            .map_err(|e| err("LEDGER_PROJECT", e.to_string()))?;
            Ok(())
        }

        /// Workspace the run's latest turn executed in (`None` = run
        /// predates workspace recording). Out-of-band "always" grants
        /// bind to this instead of the deciding process's cwd.
        pub fn run_workspace(&self, run_id: &str) -> Result<Option<String>, PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
            conn.query_row(
                "SELECT workspace FROM runs WHERE run_id=?1",
                params![run_id],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()
            .map_err(|e| err("LEDGER_WORKSPACE", e.to_string()))
            .map(|o| o.flatten())
        }

        /// Record the workspace a turn is executing in.
        pub fn set_run_workspace(
            &self,
            run_id: &str,
            workspace: &str,
        ) -> Result<(), PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
            conn.execute(
                "UPDATE runs SET workspace = ?2 WHERE run_id = ?1",
                params![run_id, workspace],
            )
            .map_err(|e| err("LEDGER_WORKSPACE", e.to_string()))?;
            Ok(())
        }

        /// Every named project in use, most-recently-active first. Drives
        /// the `/project` list and the sessions picker's project filter.
        /// Archived runs do not keep a project listed: the exclusion lives in
        /// this query so every consumer (dashboard, TUI picker) agrees.
        pub fn list_projects(&self) -> Result<Vec<String>, PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
            let mut stmt = conn
                .prepare(
                    "SELECT project, MAX(created_ms) FROM runs \
                     WHERE project IS NOT NULL AND project != '' AND archived = 0 \
                     GROUP BY project ORDER BY 2 DESC",
                )
                .map_err(|e| err("LEDGER_PROJECT", e.to_string()))?;
            let rows = stmt
                .query_map([], |r| r.get::<_, String>(0))
                .map_err(|e| err("LEDGER_PROJECT", e.to_string()))?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(|e| err("LEDGER_PROJECT", e.to_string()))?);
            }
            Ok(out)
        }

        /// Parse the queue column: a JSON array of messages (current
        /// format), or a bare pre-migration string, which is treated as a
        /// one-element queue. NULL, empty, or malformed = empty queue.
        fn parse_queue(raw: Option<String>) -> Vec<String> {
            let text = raw.map(|t| t.trim().to_string()).unwrap_or_default();
            if text.is_empty() {
                return Vec::new();
            }
            if let Ok(arr) = serde_json::from_str::<Vec<String>>(&text) {
                return arr;
            }
            vec![text]
        }

        /// The run's queued follow-up messages, oldest first. `None` =
        /// nothing queued.
        pub fn queued_message(&self, run_id: &str) -> Result<Option<String>, PantheonError> {
            Ok(self.queued_messages(run_id)?.into_iter().next())
        }

        /// The run's queued follow-up messages as a FIFO list, oldest
        /// first. Empty = nothing queued. This is the accessor the
        /// dashboard exposes to clients.
        pub fn queued_messages(&self, run_id: &str) -> Result<Vec<String>, PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
            let raw: Option<String> = conn
                .query_row(
                    "SELECT queued_message FROM runs WHERE run_id=?1",
                    params![run_id],
                    |r| r.get::<_, Option<String>>(0),
                )
                .optional()
                .map_err(|e| err("LEDGER_STATUS", e.to_string()))?
                .flatten();
            Ok(Self::parse_queue(raw))
        }

        /// Read-modify-write helper for the queued-message list. The SELECT
        /// and the UPDATE run inside one IMMEDIATE transaction: the write
        /// lock is taken up front, so a second process or handle blocks here
        /// instead of interleaving its own SELECT between our read and our
        /// write - otherwise concurrent appends would silently lose all but
        /// the last writer's message. (The in-process `Mutex<Connection>`
        /// serializes threads of this process; the transaction serializes
        /// across processes.)
        ///
        /// The closure receives the current queue and returns the queue to
        /// persist (`Some`) or `None` to leave the row untouched - dropping
        /// the tx rolls back the no-op - plus a caller-chosen return value.
        fn with_queue<R>(
            &self,
            run_id: &str,
            f: impl FnOnce(Vec<String>) -> (Option<Vec<String>>, R),
        ) -> Result<R, PantheonError> {
            let mut conn = self
                .conn
                .lock()
                .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|e| err("LEDGER_STATUS", e.to_string()))?;
            let raw: Option<String> = tx
                .query_row(
                    "SELECT queued_message FROM runs WHERE run_id=?1",
                    params![run_id],
                    |r| r.get::<_, Option<String>>(0),
                )
                .optional()
                .map_err(|e| err("LEDGER_STATUS", e.to_string()))?
                .flatten();
            let queue = Self::parse_queue(raw);
            let (new_queue, ret) = f(queue);
            if let Some(new_queue) = new_queue {
                let stored: Option<String> = if new_queue.is_empty() {
                    None
                } else {
                    Some(
                        serde_json::to_string(&new_queue)
                            .map_err(|e| err("LEDGER_SER", e.to_string()))?,
                    )
                };
                tx.execute(
                    "UPDATE runs SET queued_message=?2 WHERE run_id=?1",
                    params![run_id, stored],
                )
                .map_err(|e| err("LEDGER_STATUS", e.to_string()))?;
                tx.commit()
                    .map_err(|e| err("LEDGER_STATUS", e.to_string()))?;
            }
            // `None`: the tx is dropped without commit - a rolled-back no-op.
            Ok(ret)
        }

        /// Append to the run's queued-message list (`None` clears the
        /// whole queue, e.g. for steer/cancel). The read-modify-write is
        /// atomic across processes (see [`Self::with_queue`]): concurrent
        /// appends cannot lose each other's messages.
        pub fn set_queued_message(
            &self,
            run_id: &str,
            message: Option<&str>,
        ) -> Result<(), PantheonError> {
            self.with_queue(run_id, |mut queue| {
                match message {
                    Some(msg) => queue.push(msg.to_string()),
                    None => queue.clear(),
                }
                (Some(queue), ())
            })
        }

        /// Atomically pop the OLDEST queued message (FIFO): one drain, one
        /// consumer. Returns the popped message, if any; the rest of the
        /// queue stays queued for subsequent turns. Atomic across processes
        /// via [`Self::with_queue`]: each queued message is handed to
        /// exactly one consumer; none is lost or duplicated.
        ///
        /// Refuses while the run's FIFO is paused (crash recovery park or
        /// auto-suspend): the queue is held, not drained, until the operator
        /// resolves the recovered run with an explicit resume or discard.
        /// Callers that ignore the error leave the message queued.
        pub fn take_queued_message(&self, run_id: &str) -> Result<Option<String>, PantheonError> {
            if self.fifo_paused(run_id)? || self.auto_suspended(run_id)? {
                return Err(err(
                    "LEDGER_FIFO_PAUSED",
                    format!(
                        "run {run_id} FIFO is paused until its recovered run is resolved (resume or discard)"
                    ),
                ));
            }
            self.with_queue(run_id, |mut queue| {
                if queue.is_empty() {
                    // Nothing to do; the row stays untouched.
                    (None, None)
                } else {
                    let head = queue.remove(0);
                    (Some(queue), Some(head))
                }
            })
        }

        /// Remove the queued message at `index` (0 = oldest). Returns
        /// `false` when the index is out of range (also 404s in the API).
        /// Atomic across processes via [`Self::with_queue`].
        pub fn remove_queued_at(&self, run_id: &str, index: usize) -> Result<bool, PantheonError> {
            self.with_queue(run_id, |mut queue| {
                if index >= queue.len() {
                    (None, false)
                } else {
                    queue.remove(index);
                    (Some(queue), true)
                }
            })
        }

        /// Move the queued message at `from` to position `to` (0-based,
        /// both ends counted on the same list). Returns `false` when
        /// either index is out of range. Atomic across processes via
        /// [`Self::with_queue`]: the reorder is one transaction, so a
        /// prompt appended by another surface mid-move is kept, in place.
        pub fn move_queued_at(
            &self,
            run_id: &str,
            from: usize,
            to: usize,
        ) -> Result<bool, PantheonError> {
            self.with_queue(run_id, |mut queue| {
                if from >= queue.len() || to >= queue.len() {
                    (None, false)
                } else {
                    let msg = queue.remove(from);
                    queue.insert(to, msg);
                    (Some(queue), true)
                }
            })
        }

        /// Replace the queued message at `index` (0 = oldest) with new
        /// text. Returns `false` when the index is out of range. An empty
        /// `text` is a validation error (`QUEUE_EMPTY`), not a removal
        /// use [`Self::remove_queued_at`] to delete. Atomic across processes
        /// via [`Self::with_queue`].
        pub fn update_queued_at(
            &self,
            run_id: &str,
            index: usize,
            text: &str,
        ) -> Result<bool, PantheonError> {
            if text.trim().is_empty() {
                return Err(err(
                    "QUEUE_EMPTY",
                    "queued message text must not be empty".to_string(),
                ));
            }
            self.with_queue(run_id, |mut queue| {
                if index >= queue.len() {
                    (None, false)
                } else {
                    queue[index] = text.to_string();
                    (Some(queue), true)
                }
            })
        }

        /// The run's agent mode (`"plan"` or `"build"`). A missing row or an
        /// unexpected value reads as `"build"` - the mode is advisory, and a
        /// corrupt value must never break a turn.
        pub fn run_mode(&self, run_id: &str) -> Result<String, PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
            let mode: Option<String> = conn
                .query_row(
                    "SELECT mode FROM runs WHERE run_id=?1",
                    params![run_id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|e| err("LEDGER_STATUS", e.to_string()))?
                .flatten();
            Ok(match mode.as_deref() {
                Some("plan") => "plan".to_string(),
                _ => "build".to_string(),
            })
        }

        /// Persist the run's agent mode. Only `"plan"`/`"build"` are stored;
        /// anything else is a caller bug.
        pub fn set_run_mode(&self, run_id: &str, mode: &str) -> Result<(), PantheonError> {
            // Checked in release builds too: a `debug_assert!` let any
            // string be persisted, and an unknown mode read back as "build".
            if mode != "plan" && mode != "build" {
                return Err(err(
                    "LEDGER_BAD_MODE",
                    format!("run mode must be \"plan\" or \"build\", got {mode:?}"),
                ));
            }
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
            conn.execute(
                "UPDATE runs SET mode=?2 WHERE run_id=?1",
                params![run_id, mode],
            )
            .map_err(|e| err("LEDGER_STATUS", e.to_string()))?;
            Ok(())
        }

        /// Whether the run is operator-pinned. A missing row or an unset
        /// flag reads as `false`.
        pub fn run_pinned(&self, run_id: &str) -> Result<bool, PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
            conn.query_row(
                "SELECT pinned FROM runs WHERE run_id=?1",
                params![run_id],
                |r| r.get::<_, i64>(0),
            )
            .optional()
            .map_err(|e| err("LEDGER_STATUS", e.to_string()))
            .map(|o| o.map(|v| v != 0).unwrap_or(false))
        }

        /// Whether the run is archived. A missing row or an unset flag reads
        /// as `false`.
        pub fn run_archived(&self, run_id: &str) -> Result<bool, PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
            conn.query_row(
                "SELECT archived FROM runs WHERE run_id=?1",
                params![run_id],
                |r| r.get::<_, i64>(0),
            )
            .optional()
            .map_err(|e| err("LEDGER_STATUS", e.to_string()))
            .map(|o| o.map(|v| v != 0).unwrap_or(false))
        }

        /// Set the operator-pinned flag on a run. Direct write like
        /// `set_run_mode`: operator metadata, not an agent event.
        pub fn pin_message(
            &self,
            run_id: &str,
            message_id: &str,
            pinned: bool,
        ) -> Result<(), PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
            conn.execute(
                "INSERT INTO message_pins (run_id, message_id, pinned, ts_ms) VALUES (?1, ?2, ?3, ?4) ON CONFLICT(run_id, message_id) DO UPDATE SET pinned=excluded.pinned, ts_ms=excluded.ts_ms",
                params![run_id, message_id, pinned as i64, now_ms()],
            ).map_err(|e| err("LEDGER_PIN", e.to_string()))?;
            Ok(())
        }

        pub fn pinned_messages(&self, run_id: &str) -> Result<Vec<String>, PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
            let mut stmt = conn.prepare("SELECT message_id FROM message_pins WHERE run_id=?1 AND pinned=1 ORDER BY ts_ms").map_err(|e| err("LEDGER_PIN", e.to_string()))?;
            let rows = stmt
                .query_map(params![run_id], |r| r.get::<_, String>(0))
                .map_err(|e| err("LEDGER_PIN", e.to_string()))?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r.map_err(|e| err("LEDGER_PIN", e.to_string()))?);
            }
            Ok(out)
        }

        pub fn set_run_pinned(&self, run_id: &str, pinned: bool) -> Result<(), PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
            conn.execute(
                "UPDATE runs SET pinned=?2 WHERE run_id=?1",
                params![run_id, i64::from(pinned)],
            )
            .map_err(|e| err("LEDGER_STATUS", e.to_string()))?;
            Ok(())
        }

        /// Set the archived flag on a run: `true` hides it from the run list
        /// unless explicitly included, `false` restores it. Direct write
        /// like `set_run_mode`: operator metadata, not an agent event.
        pub fn set_run_archived(&self, run_id: &str, archived: bool) -> Result<(), PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
            conn.execute(
                "UPDATE runs SET archived=?2 WHERE run_id=?1",
                params![run_id, i64::from(archived)],
            )
            .map_err(|e| err("LEDGER_STATUS", e.to_string()))?;
            Ok(())
        }

        /// Record fork lineage on a freshly-created run row. The forked-from
        /// pointer is written exactly once, when the fork is created, and
        /// never afterward: it is immutable provenance, not mutable metadata.
        /// A run that already has a parent is a hard error (a fork-of-a-fork
        /// should point at its direct parent, set at its own creation).
        pub fn set_run_forked_from(
            &self,
            run_id: &str,
            parent_run: &str,
        ) -> Result<(), PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
            let existing: Option<String> = conn
                .query_row(
                    "SELECT forked_from FROM runs WHERE run_id=?1",
                    params![run_id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|e| err("LEDGER_FORK_READ", e.to_string()))?
                .flatten();
            if existing.is_some() {
                return Err(err(
                    "LEDGER_FORK_REBIND",
                    format!(
                        "run {run_id} already has a fork parent ({existing:?}); refusing to rebind"
                    ),
                ));
            }
            conn.execute(
                "UPDATE runs SET forked_from=?2 WHERE run_id=?1",
                params![run_id, parent_run],
            )
            .map_err(|e| err("LEDGER_FORK_WRITE", e.to_string()))?;
            Ok(())
        }

        /// The direct parent run this run was forked from, or `None` when the
        /// run was not created by a fork. Following the chain repeatedly yields
        /// the full lineage to the root. A NULL column and a missing row both
        /// resolve to `None`; the fetcher is typed `Option<String>` so NULL
        /// never surfaces as an error.
        pub fn forked_from(&self, run_id: &str) -> Result<Option<String>, PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
            conn.query_row(
                "SELECT forked_from FROM runs WHERE run_id=?1",
                params![run_id],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()
            .map(|inner| inner.flatten())
            .map_err(|e| err("LEDGER_FORK_READ", e.to_string()))
        }

        /// Reopen a terminal run for continued conversation. Only terminal
        /// statuses flip back to running; a running/awaiting run is untouched
        /// (the caller then follows the normal path). Returns whether a
        /// reopen happened. The event trail keeps its original shape; the
        /// status flip is the continuation marker.
        ///
        /// Reopening also clears `cancel_intent`: the flag belongs to the turn
        /// that was canceled, and a continued run must never inherit a stale
        /// wind-down order.
        pub fn reopen_run(&self, run_id: &str) -> Result<bool, PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
            let n = conn
                .execute(
                    "UPDATE runs SET status='running', cancel_intent=0, pause_intent=0 WHERE run_id=?1
                     AND status IN ('completed','failed','canceled')",
                    params![run_id],
                )
                .map_err(|e| err("LEDGER_UPDATE", e.to_string()))?;
            Ok(n > 0)
        }

        /// Record cooperative-cancel intent for a worker-thread turn.
        ///
        /// The in-process cancel token on `Session` is an `Arc<AtomicBool>` that
        /// only reaches turns running on that same `Session` object. AG-UI
        /// turns run on a fresh `Session` per RPC (see `agui.rs` `SendMsg`), and
        /// the dashboard issues kill from yet another process, so neither can
        /// flip the token. This flag is the cross-thread/process channel: set
        /// by `Supervisor::cancel_run_intent`, polled by the drive loop at
        /// every turn boundary, cleared by [`reopen_run`].
        pub fn set_cancel_intent(&self, run_id: &str, intent: bool) -> Result<(), PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
            conn.execute(
                "UPDATE runs SET cancel_intent=?2 WHERE run_id=?1",
                params![run_id, intent as i64],
            )
            .map_err(|e| err("LEDGER_UPDATE", e.to_string()))?;
            Ok(())
        }

        /// Whether cooperative cancel has been requested for this run. Fail
        /// closed: a missing row reads as no intent (the run does not exist),
        /// a DB error propagates.
        pub fn cancel_intent(&self, run_id: &str) -> Result<bool, PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
            let v: Option<i64> = conn
                .query_row(
                    "SELECT cancel_intent FROM runs WHERE run_id=?1",
                    params![run_id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|e| err("LEDGER_QUERY", e.to_string()))?;
            Ok(v.unwrap_or(0) != 0)
        }
        /// Record cooperative-pause intent; mirrors `set_cancel_intent`.
        pub fn set_pause_intent(&self, run_id: &str, intent: bool) -> Result<(), PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
            conn.execute(
                "UPDATE runs SET pause_intent=?2 WHERE run_id=?1",
                params![run_id, intent as i64],
            )
            .map_err(|e| err("LEDGER_UPDATE", e.to_string()))?;
            Ok(())
        }

        /// Whether cooperative pause has been requested for this run.
        pub fn pause_intent(&self, run_id: &str) -> Result<bool, PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
            let v: Option<i64> = conn
                .query_row(
                    "SELECT pause_intent FROM runs WHERE run_id=?1",
                    params![run_id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|e| err("LEDGER_QUERY", e.to_string()))?;
            Ok(v.unwrap_or(0) != 0)
        }

        /// Highest global ledger sequence (== highest event id). Checkpoints
        /// anchor to this, so `rollback --seq N` maps to a real position.
        pub fn max_seq(&self) -> Result<i64, PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
            conn.query_row("SELECT COALESCE(MAX(seq),0) FROM events", [], |r| r.get(0))
                .map_err(|e| err("LEDGER_STATUS", e.to_string()))
        }

        /// Delete a run outright: its events, its `runs` row, its
        /// session-search chunks and FTS rows, its `todos` snapshot, and
        /// its `run_process_groups` rows, all in a single transaction. A
        /// deleted run must not leave searchable text behind - orphaned FTS
        /// rows would make `session_search` return hits for a run that no
        /// longer exists. Returns `(events_deleted, run_row_deleted)`. Used by
        /// the dashboard's prune action; there is no soft-delete - the caller
        /// confirms first. Deleting a run that does not exist is `Ok((0, 0))`,
        /// not an error. The home session can never be deleted: this is a
        /// hard error, not a silent no-op, so a caller that meant to delete
        /// something real learns it targeted the wrong id.
        ///
        /// Deliberately NOT deleted here, because no run link exists to
        /// delete by (deleting by guess would destroy other runs' data):
        /// - `claims`: global idempotency keys, not run-scoped;
        /// - `artifacts`: keyed by `task_id`, which carries no run id;
        /// - `browser_activity`: keyed by browser `session`, not run id;
        /// - `collaboration.db` tasks/messages: a separate file this store
        ///   does not own, keyed by collaboration/task, not run id.
        ///   Those leftovers are documented, not silently dropped on the
        ///   floor: a future run-keyed schema could extend this list.
        pub fn delete_run(&self, run_id: &str) -> Result<(usize, usize), PantheonError> {
            if run_id == HOME_SESSION_ID {
                return Err(err(
                    "LEDGER_HOME_PROTECTED",
                    "the home session can never be deleted".to_string(),
                ));
            }
            let mut conn = self
                .conn
                .lock()
                .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
            // Immediate: take the write lock before the live-claim check, so a
            // concurrent writer cannot claim the run between the check and the
            // delete.
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|e| err("LEDGER_DELETE", e.to_string()))?;
            // A live run is not deletable: its turn would keep executing
            // against a deleted ledger row and orphan its state. Cancel
            // it first (or let it settle); a stuck run with no live
            // lease/claim still prunes.
            let writer_live = tx
                .query_row(
                    "SELECT pid FROM writer_claims WHERE run_id = ?1",
                    params![run_id],
                    |r| r.get::<_, i64>(0),
                )
                .optional()
                .map_err(|e| err("LEDGER_DELETE", e.to_string()))?
                .is_some_and(crate::pid_is_alive);
            if writer_live || lease_is_live(&tx, run_id)? {
                return Err(err(
                    "LEDGER_RUN_LIVE",
                    format!("run {run_id} is live; cancel it before deleting"),
                ));
            }
            let events = tx
                .execute("DELETE FROM events WHERE run_id = ?1", params![run_id])
                .map_err(|e| err("LEDGER_DELETE", e.to_string()))?;
            let runs = tx
                .execute("DELETE FROM runs WHERE run_id = ?1", params![run_id])
                .map_err(|e| err("LEDGER_DELETE", e.to_string()))?;
            // The FTS sidecar lives in the same DB file, but its tables are
            // created by SessionSearch::open, not by the ledger schema: a
            // ledger opened without the sidecar has no tables to clean, and
            // the delete must still succeed.
            let has_fts: i64 = tx
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' \
                     AND name IN ('session_chunks', 'session_fts')",
                    [],
                    |r| r.get(0),
                )
                .map_err(|e| err("LEDGER_DELETE", e.to_string()))?;
            if has_fts == 2 {
                // FTS first, then chunks - mirrors prune_before: no dangling
                // references either way, and one transaction keeps it atomic.
                tx.execute("DELETE FROM session_fts WHERE run_id = ?1", params![run_id])
                    .map_err(|e| err("LEDGER_DELETE", e.to_string()))?;
                tx.execute(
                    "DELETE FROM session_chunks WHERE run_id = ?1",
                    params![run_id],
                )
                .map_err(|e| err("LEDGER_DELETE", e.to_string()))?;
            }
            // Run-scoped side tables in this same file: the todo snapshot
            // would otherwise resurrect the run's plan on resume-by-id, and
            // stale process-group rows would let a later lease query reap
            // (or signal) pgids that belong to a dead run.
            tx.execute("DELETE FROM todos WHERE run_id = ?1", params![run_id])
                .map_err(|e| err("LEDGER_DELETE", e.to_string()))?;
            // Same reasoning for the goal row and the background-task
            // rows naming this run on either side: a goal would ride
            // into a recreated run id, and a task row would point at a
            // child (or parent) that no longer exists.
            tx.execute("DELETE FROM run_goals WHERE run_id = ?1", params![run_id])
                .map_err(|e| err("LEDGER_DELETE", e.to_string()))?;
            tx.execute(
                "DELETE FROM background_tasks WHERE parent_run_id = ?1 OR run_id = ?1",
                params![run_id],
            )
            .map_err(|e| err("LEDGER_DELETE", e.to_string()))?;
            tx.execute(
                "DELETE FROM run_process_groups WHERE run_id = ?1",
                params![run_id],
            )
            .map_err(|e| err("LEDGER_DELETE", e.to_string()))?;
            // Pinned messages are run-keyed too; leaving them orphaned let
            // a recreated run id resurrect another run's pins (audit
            // COR-09). There are no foreign keys to cascade this.
            tx.execute(
                "DELETE FROM message_pins WHERE run_id = ?1",
                params![run_id],
            )
            .map_err(|e| err("LEDGER_DELETE", e.to_string()))?;
            // Dead writer/lease rows go too, or a recreated run id
            // inherits another run's claim.
            tx.execute(
                "DELETE FROM writer_claims WHERE run_id = ?1",
                params![run_id],
            )
            .map_err(|e| err("LEDGER_DELETE", e.to_string()))?;
            let has_leases: i64 = tx
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' \
                     AND name = 'run_leases'",
                    [],
                    |r| r.get(0),
                )
                .map_err(|e| err("LEDGER_DELETE", e.to_string()))?;
            if has_leases == 1 {
                tx.execute("DELETE FROM run_leases WHERE run_id = ?1", params![run_id])
                    .map_err(|e| err("LEDGER_DELETE", e.to_string()))?;
            }
            // Run-keyed telemetry/budget rows: leaving them behind kept
            // per-attempt, per-image and delegation rows alive forever and let
            // a recreated run id inherit old budgets/restrictions.
            tx.execute(
                "DELETE FROM model_attempts WHERE run_id = ?1",
                params![run_id],
            )
            .map_err(|e| err("LEDGER_DELETE", e.to_string()))?;
            tx.execute(
                "DELETE FROM image_generations WHERE run_id = ?1",
                params![run_id],
            )
            .map_err(|e| err("LEDGER_DELETE", e.to_string()))?;
            tx.execute(
                "DELETE FROM delegate_budgets WHERE root_run_id = ?1",
                params![run_id],
            )
            .map_err(|e| err("LEDGER_DELETE", e.to_string()))?;
            tx.execute(
                "DELETE FROM child_restrictions WHERE child_run_id = ?1 OR parent_run_id = ?1 OR root_run_id = ?1",
                params![run_id],
            )
            .map_err(|e| err("LEDGER_DELETE", e.to_string()))?;
            tx.commit()
                .map_err(|e| err("LEDGER_DELETE", e.to_string()))?;
            Ok((events, runs))
        }

        /// Retention prune: events with `ts_ms` older than `cutoff_ts_ms`, except
        /// those of runs whose status is not terminal. The active run's transcript
        /// survives even when its oldest events predate the cutoff, because a run
        /// that stays open for months must not lose the history a resume rebuilds
        /// from. Only finished runs (`completed`, `failed`, `canceled`) lose old
        /// history. Derived `runs` rows are left alone: a pruned run keeps its
        /// status row and loses its event history, which is what "keep titles and
        /// outcomes, drop transcripts" retention means. Returns the number of event
        /// rows pruned. Pair with `SessionSearch::prune_before` so the FTS sidecar
        /// does not retain text the ledger has already pruned. Nothing here runs
        /// automatically on open; a maintenance cadence (the scheduler worker) calls
        /// it.
        pub fn prune_events_before_active_safe(
            &self,
            cutoff_ts_ms: i64,
        ) -> Result<usize, PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
            let pruned = conn
                .execute(
                    "DELETE FROM events WHERE ts_ms < ?1 \
                     AND run_id NOT IN (SELECT run_id FROM runs WHERE status NOT IN ('completed','failed','canceled'))",
                    params![cutoff_ts_ms],
                )
                .map_err(|e| err("LEDGER_PRUNE", e.to_string()))?;
            // Run-keyed telemetry grows per attempt/image, not per run: prune
            // it with the same active-run guard so it cannot grow unbounded.
            conn.execute(
                "DELETE FROM model_attempts WHERE ts_ms < ?1 \
                 AND run_id NOT IN (SELECT run_id FROM runs WHERE status NOT IN ('completed','failed','canceled'))",
                params![cutoff_ts_ms],
            )
            .map_err(|e| err("LEDGER_PRUNE", e.to_string()))?;
            conn.execute(
                "DELETE FROM image_generations WHERE ts_ms < ?1 \
                 AND run_id NOT IN (SELECT run_id FROM runs WHERE status NOT IN ('completed','failed','canceled'))",
                params![cutoff_ts_ms],
            )
            .map_err(|e| err("LEDGER_PRUNE", e.to_string()))?;
            Ok(pruned)
        }
        /// A run whose persisted status says it is still live.
        ///
        /// `running` and `awaiting_approval` are the two non-terminal states, and
        /// both are wrong once the process holding them is gone. A crash between
        /// "tool started" and "tool completed" leaves a `running` row forever,
        /// because only the terminal events clear it and they never arrive.
        pub fn stuck_runs(&self) -> Result<Vec<RunListing>, PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
            let mut stmt = conn
                .prepare(
                    "SELECT run_id, status, created_ms, title, project, pinned, archived FROM runs \
                     WHERE status IN ('running','awaiting_approval') \
                     ORDER BY created_ms ASC",
                )
                .map_err(|e| err("LEDGER_QUERY", e.to_string()))?;
            let rows = stmt
                .query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, Option<String>>(3)?,
                        r.get::<_, Option<String>>(4)?,
                        r.get::<_, i64>(5)? != 0,
                        r.get::<_, i64>(6)? != 0,
                    ))
                })
                .map_err(|e| err("LEDGER_QUERY", e.to_string()))?;
            let mut out = Vec::new();
            for row in rows {
                let row = row.map_err(|e| err("LEDGER_QUERY", e.to_string()))?;
                // A run in a non-terminal state is only *stuck* if nobody is
                // driving it. One holding a live lease is a session mid-turn, and
                // reporting it as a corpse would have repair settle live work.
                //
                // The lease test is inlined rather than calling
                // `has_active_lease` because this method already holds `conn`, and
                // a second `lock()` on the same std Mutex would deadlock.
                if lease_is_live(&conn, &row.0)? {
                    continue;
                }
                // The home session is a permanent session, never a corpse: it
                // sits at `running` by design, so repair must never settle it.
                if row.0 == HOME_SESSION_ID {
                    continue;
                }
                out.push(row);
            }
            Ok(out)
        }

        /// Whether a run lease is held by a process that is actually alive.
        ///
        /// A lease row outlives a `kill -9` - nothing gets to release it and its
        /// TTL keeps counting - so testing `lease_until_ms > now` alone reports a
        /// crashed run as busy for a full TTL, precisely when the operator most
        /// needs `repair` to work. See [`lease_is_live`] for the full argument;
        /// this is the `&self` form of the same predicate.
        pub fn has_active_lease(&self, run_id: &str) -> Result<bool, PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
            lease_is_live(&conn, run_id)
        }

        /// Named alias of [`has_active_lease`] for the dashboard compress
        /// guard: compress must 409 while the run holds a live lease, and the
        /// dashboard leaf asked for this exact symbol. Same predicate, same
        /// fail-closed semantics (a lease row outliving a `kill -9` still
        /// reports busy until the heartbeat-freshness check fails).
        pub fn run_has_active_lease(&self, run_id: &str) -> Result<bool, PantheonError> {
            self.has_active_lease(run_id)
        }

        /// SQLite's own integrity check, verbatim. Returns the rows it reports,
        /// which is `["ok"]` on a healthy database.
        ///
        /// Without it a corrupted ledger surfaces as a confusing downstream read error,
        /// with no way to tell "your data is damaged" from "this query has a bug".
        pub fn integrity_check(&self) -> Result<Vec<String>, PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
            let mut stmt = conn
                .prepare("PRAGMA integrity_check")
                .map_err(|e| err("LEDGER_QUERY", e.to_string()))?;
            let rows = stmt
                .query_map([], |r| r.get::<_, String>(0))
                .map_err(|e| err("LEDGER_QUERY", e.to_string()))?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(|e| err("LEDGER_QUERY", e.to_string()))?);
            }
            Ok(out)
        }

        /// Tool calls of one run that started and were never completed or
        /// interrupted, in first-started order. This is the ledger-level
        /// form of the runtime's `unfinished_calls` helper, with tool and
        /// args attached so a recovery record can name what was in flight.
        /// Rewind markers are already applied by [`Ledger::replay`], so a
        /// rewound call is not reported as unfinished.
        pub fn unfinished_calls(&self, run_id: &str) -> Result<Vec<UnfinishedCall>, PantheonError> {
            let entries = self.replay(run_id)?;
            let mut started: Vec<UnfinishedCall> = Vec::new();
            let mut index: std::collections::HashMap<String, usize> =
                std::collections::HashMap::new();
            let mut done: std::collections::HashSet<String> = std::collections::HashSet::new();
            let mut interrupted: std::collections::HashSet<String> =
                std::collections::HashSet::new();
            let mut output_seen: std::collections::HashSet<String> =
                std::collections::HashSet::new();
            let mut result_seen: std::collections::HashSet<String> =
                std::collections::HashSet::new();
            for e in &entries {
                match &e.event {
                    Event::ToolStarted {
                        call_id,
                        tool,
                        args,
                        ..
                    } => {
                        if !index.contains_key(call_id) {
                            index.insert(call_id.clone(), started.len());
                            started.push(UnfinishedCall {
                                call_id: call_id.clone(),
                                tool: tool.clone(),
                                args: args.clone(),
                                output_seen: false,
                                result_seen: false,
                            });
                        }
                    }
                    Event::ToolOutput { call_id, .. } => {
                        output_seen.insert(call_id.clone());
                    }
                    Event::ToolMessage { message, .. } => {
                        if let Some(call_id) = message.tool_call_id.as_deref() {
                            result_seen.insert(call_id.to_string());
                        }
                    }
                    Event::ToolCompleted { call_id, .. } => {
                        done.insert(call_id.clone());
                    }
                    Event::ToolInterrupted { call_id, .. } => {
                        interrupted.insert(call_id.clone());
                    }
                    _ => {}
                }
            }
            let mut out = Vec::new();
            for mut call in started {
                if done.contains(&call.call_id) || interrupted.contains(&call.call_id) {
                    continue;
                }
                call.output_seen = output_seen.contains(&call.call_id);
                call.result_seen = result_seen.contains(&call.call_id);
                out.push(call);
            }
            Ok(out)
        }

        /// Retire every unfinished tool call of one run as interrupted.
        /// Each retired call gets one [`Event::ToolInterrupted`] row carrying
        /// its tool, issued args, and what the ledger had already confirmed
        /// about it. Idempotent: a call that already has a `ToolInterrupted`
        /// (or a `ToolCompleted`) row is skipped, so a second pass returns
        /// an empty vec and writes nothing. This does not change the run's
        /// status. Call it before a terminal event, as
        /// [`Ledger::settle_stuck_run`] does, if the run itself must end.
        /// It does not retire approval-parked calls (they never emitted
        /// `ToolStarted`) and it does not touch `ApprovalRequested` rows:
        /// operator decisions are not recovery residue.
        pub fn retire_unfinished_calls(&self, run_id: &str) -> Result<Vec<String>, PantheonError> {
            let mut retired = Vec::new();
            for call in self.unfinished_calls(run_id)? {
                self.append(&Event::ToolInterrupted {
                    run_id: run_id.to_string(),
                    call_id: call.call_id.clone(),
                    tool: call.tool.clone(),
                    args: call.args.clone(),
                    output_seen: call.output_seen,
                    result_seen: call.result_seen,
                    detail: "interrupted before completion; outcome unconfirmed — \
                             do not assume the tool's side effect completed or failed"
                        .to_string(),
                })?;
                retired.push(call.call_id);
            }
            Ok(retired)
        }

        /// Force a stuck run to a terminal state, refusing while a live lease
        /// exists.
        ///
        /// This appends a real `RunFailed` rather than issuing an `UPDATE`, so the
        /// event trail explains itself: a reader replaying the ledger sees why the
        /// run ended instead of finding a status that contradicts its last event.
        /// A `repair` that rewrites history is a `repair` you cannot audit.
        pub fn settle_stuck_run(&self, run_id: &str, reason: &str) -> Result<(), PantheonError> {
            if self.has_active_lease(run_id)? {
                return Err(err(
                    "REPAIR_LEASE_ACTIVE",
                    format!("run {run_id} still holds a live lease; stop the session first"),
                ));
            }
            let status = self
                .status(run_id)?
                .ok_or_else(|| err("REPAIR_NO_RUN", format!("no run {run_id} in ledger")))?;
            if !matches!(status.as_str(), "running" | "awaiting_approval") {
                return Err(err(
                    "REPAIR_NOT_STUCK",
                    format!("run {run_id} is {status}, which is already terminal"),
                ));
            }
            // Retire in-flight calls first, while the run is still
            // non-terminal: once the run is failed, its unfinished calls
            // would otherwise keep looking pending to every replay consumer
            // even though they can never complete. Idempotent, and a no-op
            // when there are none.
            self.retire_unfinished_calls(run_id)?;
            // `RunFailed` carries only a code, so the reason goes out as a
            // progress event first. That is what a reader replaying the ledger
            // actually needs: the terminal event says the run was repaired, and
            // the event before it says what was wrong.
            self.append(&Event::RunProgress {
                run_id: run_id.into(),
                detail: format!("repair: {reason}"),
            })?;
            self.append(&Event::RunFailed {
                run_id: run_id.into(),
                code: "REPAIRED".into(),
            })
            .map(|_| ())
        }

        /// Settle every crash-orphaned run: status `running` with no live
        /// lease. This is the automatic half of `repair`, meant to run once at
        /// (gateway) startup so a server crash mid-turn stops showing the run
        /// as live in the dashboard.
        ///
        /// A settled run is parked `awaiting_input`, not failed: its
        /// unfinished calls are retired as interrupted (outcome unconfirmed,
        /// never silently re-run) and the run waits for an explicit operator
        /// decision ([`Self::resume_recovered_run`] or
        /// [`Self::discard_recovered_run`]). No turn starts on it until then,
        /// and its FIFO stays paused, so queued work is held, not dropped.
        /// Only `running` runs are parked. `awaiting_approval` parks are
        /// operator decisions, not crash victims: their `ApprovalRequested`
        /// rows survive a restart and the operator can still grant or deny
        /// them, so auto-settling those would destroy a pending decision.
        /// The home session is already excluded by [`stuck_runs`].
        ///
        /// Each park goes through [`park_recovered_run`], which re-checks the
        /// lease fail-closed - a run whose driver came back between the scan
        /// and the park is left alone - and retires that run's unfinished
        /// tool calls as [`Event::ToolInterrupted`] first, so the parked
        /// run leaves no pending-call residue behind. Returns the parked
        /// run ids, oldest first.
        pub fn settle_expired_runs(&self) -> Result<Vec<String>, PantheonError> {
            self.settle_expired_runs_except(None)
        }

        /// [`Self::settle_expired_runs`], sparing one run: the run this
        /// process was spawned to drive. A dashboard-admitted run is
        /// `running` with no lease until its turn child acquires one, so
        /// the child's own startup sweep would park the very run it is
        /// about to start. The lease acquisition that follows still
        /// arbitrates ownership; if the child dies first, the next
        /// process's sweep parks it as usual.
        pub fn settle_expired_runs_except(
            &self,
            except: Option<&str>,
        ) -> Result<Vec<String>, PantheonError> {
            let mut settled = Vec::new();
            for (run_id, status, _, _, _, _, _) in self.stuck_runs()? {
                if status != "running" || except == Some(run_id.as_str()) {
                    continue;
                }
                // A run whose holder renewed its lease between the scan and
                // the park is alive, not stuck: skip it and keep going.
                // Propagating that refusal aborted the whole startup sweep,
                // leaving every later stuck run unsettled (audit COR-07).
                match self.park_recovered_run(&run_id) {
                    Ok(_) => settled.push(run_id),
                    Err(e) if e.code == "REPAIR_LEASE_ACTIVE" || e.code == "REPAIR_NOT_STUCK" => {}
                    Err(e) => return Err(e),
                }
            }
            Ok(settled)
        }

        /// How many times this run has been recovered after a crash, inside
        /// the suspend window. Missing row = never recovered.
        pub fn restart_count(&self, run_id: &str) -> Result<u32, PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
            let v: Option<i64> = conn
                .query_row(
                    "SELECT restart_count FROM runs WHERE run_id=?1",
                    params![run_id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|e| err("LEDGER_QUERY", e.to_string()))?;
            Ok(v.unwrap_or(0).max(0) as u32)
        }

        /// Whether the run's FIFO is paused: set when the run is parked by
        /// crash recovery, cleared only by an explicit operator resolution
        /// (resume or discard). While paused, [`Self::take_queued_message`]
        /// refuses to drain, so queued work waits instead of being lost.
        /// Missing row = not paused.
        pub fn fifo_paused(&self, run_id: &str) -> Result<bool, PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
            let v: Option<i64> = conn
                .query_row(
                    "SELECT fifo_paused FROM runs WHERE run_id=?1",
                    params![run_id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|e| err("LEDGER_QUERY", e.to_string()))?;
            Ok(v.unwrap_or(0) != 0)
        }

        /// Whether the run auto-suspended after repeated restarts inside
        /// the window. Surfaced, never silent: the recovery summary says so,
        /// and only an explicit resume or discard clears it.
        pub fn auto_suspended(&self, run_id: &str) -> Result<bool, PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
            let v: Option<i64> = conn
                .query_row(
                    "SELECT auto_suspended FROM runs WHERE run_id=?1",
                    params![run_id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|e| err("LEDGER_QUERY", e.to_string()))?;
            Ok(v.unwrap_or(0) != 0)
        }

        /// The recovery summary parked with the run (`None` = never
        /// recovered): "recovered, N calls re-run / M unknown", where N is
        /// the unfinished read-only calls (safe to re-run on resume) and M
        /// is the unfinished mutating calls (outcome unconfirmed, re-running
        /// them may repeat a side effect).
        pub fn recovery_summary(&self, run_id: &str) -> Result<Option<String>, PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
            conn.query_row(
                "SELECT recovery_summary FROM runs WHERE run_id=?1",
                params![run_id],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()
            .map(|o| o.flatten())
            .map_err(|e| err("LEDGER_QUERY", e.to_string()))
        }

        /// Park one crash-orphaned run `awaiting_input` instead of failing
        /// it: the run is interrupted mid-turn, not finished, and failing it
        /// would both hide the interruption and let the next turn reopen it
        /// and silently re-run the unfinished tools. Refuses while a live
        /// lease exists, and refuses a run that is not `running` (already
        /// parked, terminal, or never existed).
        ///
        /// The park records, on the run row and in the event trail, a
        /// "recovered, N calls re-run / M unknown" summary (see
        /// [`Self::recovery_summary`]), bumps `restart_count`, pauses the
        /// FIFO, and retires the unfinished calls as interrupted, so a later
        /// resume sees the interruption instead of re-driving the calls.
        /// Three restarts inside the window auto-suspend the run: the FIFO
        /// stays paused and the summary says so until the operator resolves
        /// it. Queued messages are kept, never dropped by the park.
        /// Returns the summary. Idempotent in effect: a second call finds
        /// the run no longer `running` and refuses, so a repeated sweep
        /// never double-counts the restart.
        pub fn park_recovered_run(&self, run_id: &str) -> Result<String, PantheonError> {
            if self.has_active_lease(run_id)? {
                return Err(err(
                    "REPAIR_LEASE_ACTIVE",
                    format!("run {run_id} still holds a live lease; stop the session first"),
                ));
            }
            let status = self
                .status(run_id)?
                .ok_or_else(|| err("REPAIR_NO_RUN", format!("no run {run_id} in ledger")))?;
            if status != "running" {
                return Err(err(
                    "REPAIR_NOT_STUCK",
                    format!("run {run_id} is {status}, which is not a crash orphan"),
                ));
            }
            let unfinished = self.unfinished_calls(run_id)?;
            let rerun = unfinished
                .iter()
                .filter(|c| !pantheon_api::mode::is_mutating_tool(&c.tool))
                .count();
            let unknown = unfinished.len() - rerun;
            let now = now_ms();
            let (count, last): (i64, Option<i64>) = {
                let conn = self
                    .conn
                    .lock()
                    .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
                conn.query_row(
                    "SELECT restart_count, last_restart_ms FROM runs WHERE run_id=?1",
                    params![run_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
                .map_err(|e| err("LEDGER_QUERY", e.to_string()))?
                .unwrap_or((0, None))
            };
            let count = if last.is_some_and(|t| now - t <= RESTART_SUSPEND_WINDOW_MS) {
                count + 1
            } else {
                1
            };
            let suspended = count >= i64::from(MAX_RESTARTS_BEFORE_SUSPEND);
            let mut summary = format!("recovered, {rerun} calls re-run / {unknown} unknown");
            if suspended {
                summary.push_str(&format!(
                    "; auto-suspended after {MAX_RESTARTS_BEFORE_SUSPEND} restarts within 1h"
                ));
            }
            // Park the row first: a crash after this still leaves the run
            // parked with its summary, never silently runnable again.
            {
                let conn = self
                    .conn
                    .lock()
                    .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
                conn.execute(
                    "UPDATE runs SET status='awaiting_input', restart_count=?2, \
                     last_restart_ms=?3, fifo_paused=1, auto_suspended=?4, \
                     recovery_summary=?5 WHERE run_id=?1",
                    params![run_id, count, now, i64::from(suspended), summary],
                )
                .map_err(|e| err("LEDGER_UPDATE", e.to_string()))?;
            }
            // Retire in-flight calls: their outcome is unconfirmed, so they
            // are settled as interrupted, never re-run on resume.
            self.retire_unfinished_calls(run_id)?;
            self.append(&Event::RunProgress {
                run_id: run_id.into(),
                detail: summary.clone(),
            })?;
            self.append(&Event::RunRecovered {
                run_id: run_id.into(),
            })?;
            Ok(summary)
        }

        /// Explicit operator resume of a recovered run: the only path back
        /// to `running` from `awaiting_input`. Refuses any other status, so
        /// a turn can never auto-resume a recovered run by reopening it.
        /// Any unfinished calls the park left behind (a crash between the
        /// park row and the retire) are retired here first, so resume never
        /// re-runs a call whose outcome is unconfirmed; the model sees the
        /// interruption and decides fresh. Clears the FIFO pause and the
        /// auto-suspend flag. Returns the parked recovery summary.
        pub fn resume_recovered_run(&self, run_id: &str) -> Result<String, PantheonError> {
            let status = self
                .status(run_id)?
                .ok_or_else(|| err("REPAIR_NO_RUN", format!("no run {run_id} in ledger")))?;
            if status != "awaiting_input" {
                return Err(err(
                    "RECOVERY_NOT_PARKED",
                    format!("run {run_id} is {status}, not parked after recovery"),
                ));
            }
            self.retire_unfinished_calls(run_id)?;
            let summary = self
                .recovery_summary(run_id)?
                .unwrap_or_else(|| "recovered after restart".to_string());
            {
                let conn = self
                    .conn
                    .lock()
                    .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
                conn.execute(
                    "UPDATE runs SET status='running', cancel_intent=0, fifo_paused=0, \
                     auto_suspended=0 WHERE run_id=?1",
                    params![run_id],
                )
                .map_err(|e| err("LEDGER_UPDATE", e.to_string()))?;
            }
            self.append(&Event::RunProgress {
                run_id: run_id.into(),
                detail: format!(
                    "operator resumed recovered run ({summary}); interrupted calls stay settled, they are not re-run"
                ),
            })?;
            Ok(summary)
        }

        /// Explicit operator discard of a recovered run: the run ends
        /// canceled, the FIFO pause and auto-suspend clear, and the queued
        /// messages go with it - but counted in the event trail, so the
        /// discard is an operator decision with a visible cost, not a silent
        /// drop. Refuses any status other than `awaiting_input`. Returns
        /// how many queued messages were dropped.
        pub fn discard_recovered_run(&self, run_id: &str) -> Result<usize, PantheonError> {
            let status = self
                .status(run_id)?
                .ok_or_else(|| err("REPAIR_NO_RUN", format!("no run {run_id} in ledger")))?;
            if status != "awaiting_input" {
                return Err(err(
                    "RECOVERY_NOT_PARKED",
                    format!("run {run_id} is {status}, not parked after recovery"),
                ));
            }
            let queued = self.queued_messages(run_id)?.len();
            self.retire_unfinished_calls(run_id)?;
            {
                let conn = self
                    .conn
                    .lock()
                    .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
                conn.execute(
                    "UPDATE runs SET status='canceled', fifo_paused=0, auto_suspended=0, \
                     queued_message=NULL WHERE run_id=?1",
                    params![run_id],
                )
                .map_err(|e| err("LEDGER_UPDATE", e.to_string()))?;
            }
            self.append(&Event::RunProgress {
                run_id: run_id.into(),
                detail: format!(
                    "operator discarded recovered run; {queued} queued message(s) dropped with it"
                ),
            })?;
            self.append(&Event::RunCanceled {
                run_id: run_id.into(),
                reason: "recovered run discarded by operator".into(),
            })?;
            Ok(queued)
        }

        /// Per-run counters folded from the event log.
        ///
        /// The ledger is the source of truth, so a counter that cannot disagree with it
        /// needs no second source of truth.
        ///
        /// `RunFailed` counts separately from `RunCompleted` rather than folding into a
        /// single "finished" number: a failed run is what an operator scanning these
        /// wants to see, and hiding it inside a success count is how failure rates get
        /// misread.
        pub fn metrics(&self, run_id: &str) -> Result<RunMetrics, PantheonError> {
            // An unknown run has no events at all; folding that into all-zero metrics
            // with exit 0 would pass a typo'd id off as a run that did nothing.
            let entries = self.replay(run_id)?;
            if entries.is_empty() {
                return Err(err("LEDGER_NO_RUN", format!("no such run {run_id:?}")));
            }
            let mut m = RunMetrics::default();
            for e in entries {
                match e.event {
                    Event::RunStarted { .. } => m.runs_started += 1,
                    Event::RunCompleted { .. } => m.runs_completed += 1,
                    Event::RunFailed { .. } => m.runs_failed += 1,
                    Event::RunCanceled { .. } => m.runs_canceled += 1,
                    Event::ToolStarted { .. } => m.tool_calls += 1,
                    Event::ModelCompleted { .. } => m.model_turns += 1,
                    Event::ApprovalRequested { .. } => m.approvals_requested += 1,
                    Event::ApprovalGranted { .. } => m.approvals_granted += 1,
                    Event::ApprovalDenied { .. } => m.approvals_denied += 1,
                    Event::AgentSpawned { .. } => m.agents_spawned += 1,
                    Event::ContextTrimmed { .. } => m.context_trims += 1,
                    Event::ContextCompressed { .. } => m.context_compressions += 1,
                    _ => {}
                }
            }
            Ok(m)
        }

        /// Global fold over every run in the ledger. This is the metrics
        /// endpoint the health surface reads. It reuses the per run fold by
        /// replaying each run id once.
        pub fn global_metrics(&self) -> Result<RunMetrics, PantheonError> {
            let ids: Vec<String> = {
                let conn = self
                    .conn
                    .lock()
                    .map_err(|e| err("LEDGER_LOCK", e.to_string()))?;
                let mut stmt = conn
                    .prepare("SELECT DISTINCT run_id FROM events")
                    .map_err(|e| err("LEDGER_QUERY", e.to_string()))?;
                let rows = stmt
                    .query_map([], |r| r.get::<_, String>(0))
                    .map_err(|e| err("LEDGER_QUERY", e.to_string()))?;
                let mut out = Vec::new();
                for r in rows {
                    out.push(r.map_err(|e| err("LEDGER_QUERY", e.to_string()))?);
                }
                out
            };
            let mut total = RunMetrics::default();
            for id in ids {
                if let Ok(m) = self.metrics(&id) {
                    total.runs_started += m.runs_started;
                    total.runs_completed += m.runs_completed;
                    total.runs_failed += m.runs_failed;
                    total.runs_canceled += m.runs_canceled;
                    total.tool_calls += m.tool_calls;
                    total.model_turns += m.model_turns;
                    total.approvals_requested += m.approvals_requested;
                    total.approvals_granted += m.approvals_granted;
                    total.approvals_denied += m.approvals_denied;
                    total.agents_spawned += m.agents_spawned;
                    total.context_trims += m.context_trims;
                    total.context_compressions += m.context_compressions;
                }
            }
            Ok(total)
        }

        pub fn render_run_log(&self, run_id: &str) -> Result<String, PantheonError> {
            let entries = self.replay(run_id)?;
            if entries.is_empty() {
                return Ok(format!("run {run_id}: no events recorded"));
            }
            let mut lines = vec![format!("run {run_id}: {} events", entries.len())];
            for e in &entries {
                lines.push(format!("  #{} {}", e.seq, describe(&e.event)));
            }
            Ok(lines.join("\n"))
        }
    }

    fn describe(ev: &Event) -> String {
        match ev {
            Event::RunStarted { .. } => String::from("started"),
            Event::RunProgress { detail, .. } => format!("progress: {detail}"),
            Event::RunCompleted { .. } => String::from("completed"),
            Event::RunFailed { code, .. } => format!("FAILED ({code})"),
            Event::RunCanceled { reason, .. } => format!("canceled ({reason})"),
            Event::RunRecovered { .. } => String::from("recovered after restart"),
            Event::AgentBound {
                agent_id, profile, ..
            } => {
                format!("bound to agent {agent_id} (profile {profile})")
            }
            Event::TurnStarted { turn_id, .. } => format!("turn started: {turn_id}"),
            Event::UserMessage { text, .. } => {
                format!("user: {}", text.chars().take(80).collect::<String>())
            }
            Event::TurnParked {
                turn_id, reason, ..
            } => format!("turn parked: {turn_id} ({reason})"),
            Event::TurnCompleted {
                turn_id, outcome, ..
            } => format!("turn completed: {turn_id} ({outcome})"),
            Event::TurnFailed { turn_id, code, .. } => format!("turn failed: {turn_id} ({code})"),
            Event::TurnRewound { turn_id, .. } => format!("turn rewound: {turn_id}"),
            Event::UsageRecorded {
                model,
                total_tokens,
                cost_usd,
                ..
            } => match cost_usd {
                Some(c) => format!("usage: {model} {total_tokens} tokens ${c:.4}"),
                None => format!("usage: {model} {total_tokens} tokens"),
            },
            Event::CheckpointCreated { name, turn_id, .. } => {
                format!("checkpoint \"{name}\" at turn {turn_id}")
            }
            Event::ModelRequested { model, .. } => format!("model requested: {model}"),
            Event::ModelDelta { .. } => String::from("model streamed output"),
            Event::ModelCompleted { .. } => String::from("model turn done"),
            Event::ToolRequested { tool, .. } => format!("tool requested: {tool}"),
            Event::ToolStarted { tool, .. } => format!("tool started: {tool}"),
            Event::ToolOutput {
                tool, truncated, ..
            } => format!(
                "tool output: {tool}{}",
                if *truncated { " (compacted)" } else { "" }
            ),
            Event::ToolCompleted { tool, .. } => format!("tool done: {tool}"),
            Event::ToolInterrupted {
                tool,
                call_id,
                output_seen,
                result_seen,
                ..
            } => format!(
                "tool interrupted: {tool} ({call_id}; outcome unconfirmed; output_seen={output_seen}, result_seen={result_seen})"
            ),
            Event::AgentSpawned { agent, .. } => format!("spawned sub-agent: {agent}"),
            Event::AgentMessage { agent, .. } => format!("sub-agent message: {agent}"),
            Event::AgentCompleted { agent, .. } => format!("sub-agent done: {agent}"),
            Event::MemoryProposed { .. } => String::from("memory write proposed"),
            Event::ApprovalRequested { scope, .. } => format!("approval requested: {scope}"),
            Event::UserInputRequested { question, .. } => format!("user input requested: {question}"),
            Event::UserInputProvided { answer, .. } => format!("user input provided: {answer}"),
            Event::TodosUpdated { items, .. } => {
                let done = items
                    .iter()
                    .filter(|i| i.status == pantheon_api::todo::TodoStatus::Completed)
                    .count();
                format!("todos updated: {done}/{} done", items.len())
            }
            Event::UiContent { ui_id, .. } => {
                format!("UI content published: {ui_id}")
            }
            Event::UiUpdated {
                ui_id, revision, ..
            } => {
                format!("UI content revised: {ui_id} (rev {revision})")
            }
            Event::UiActionRequested { ui_id, .. } => {
                format!("UI action requested: {ui_id}")
            }
            Event::UiActionSubmitted {
                ui_id, action_id, ..
            } => {
                format!("UI action submitted: {ui_id}#{action_id}")
            }
            Event::ApprovalGranted { scope, .. } => format!("approval granted: {scope}"),
            Event::ApprovalDenied { scope, .. } => format!("approval denied: {scope}"),
            Event::ApprovalEdited { new_scope, .. } => {
                format!("approval edited: {new_scope}")
            }
            Event::RunPaused { .. } => "paused by operator".to_string(),
            Event::RunResumed { .. } => "resumed by operator".to_string(),
            Event::PreStateRecorded { path, sha256, .. } => {
                format!("pre-state recorded: {path} ({sha256})")
            }
            Event::DecisionRequested { point, .. } => {
                format!("decision requested: {:?}", point)
            }
            Event::DecisionMade { point, .. } => {
                format!("decision made: {:?}", point)
            }
            Event::DecisionRecorded { point, action, .. } => {
                format!("decision recorded: {:?} {:?}", point, action)
            }
            Event::ContextTrimmed {
                estimated,
                window,
                dropped_rows,
                compacted_rows,
                ..
            } => format!(
                "context trimmed: ~{estimated} tokens for a {window} window \
                 ({dropped_rows} rows dropped, {compacted_rows} compacted)"
            ),
            Event::ContextCompressed {
                model,
                exchanges,
                chars_before,
                chars_after,
                ..
            } => format!(
                "context compressed by {model}: {exchanges} exchanges \
                 ({chars_before} -> {chars_after} chars)"
            ),
            Event::SessionTitled {
                title,
                model,
                source,
                ..
            } => format!("session titled \"{title}\" ({source} by {model})"),
            Event::AssistantMessage { message, .. } => {
                format!(
                    "assistant: {}",
                    message.content.chars().take(120).collect::<String>()
                )
            }
            Event::ToolMessage { message, .. } => {
                format!(
                    "tool result: {}",
                    message.content.chars().take(120).collect::<String>()
                )
            }
            Event::SteeringProvided { text, .. } => {
                format!("steered: {}", text.chars().take(120).collect::<String>())
            }
            Event::AgentMessageDelivered {
                sender,
                kind,
                correlation_id,
                ..
            } => {
                let corr = correlation_id.as_deref().unwrap_or("none");
                format!("agent message delivered from {sender} ({kind}, correlation: {corr})")
            }
            Event::ImportedReasoning { turn_id, text, .. } => {
                format!(
                    "imported reasoning ({}): {}",
                    turn_id,
                    text.chars().take(120).collect::<String>()
                )
            }
            Event::BrowserActivity {
                session,
                action,
                detail,
                ..
            } => {
                if detail.is_empty() {
                    format!("browser [{session}]: {action}")
                } else {
                    format!("browser [{session}]: {action} ({detail})")
                }
            }
            Event::ScheduledTaskFailed { job_id, error, .. } => {
                format!("scheduled task {job_id} FAILED ({error})")
            }
            Event::ScheduledTaskRecovered { job_id, .. } => {
                format!("scheduled task {job_id} recovered after self-heal")
            }
        }
    }

    /// Whether `run_id` holds a lease that a live process is renewing.
    ///
    /// Takes `&Connection` rather than `&Ledger` so it can be called from a method
    /// that already holds the connection lock; going back through `&self` would
    /// deadlock on the same non-re-entrant `Mutex`.
    fn lease_is_live(conn: &rusqlite::Connection, run_id: &str) -> Result<bool, PantheonError> {
        let now = now_ms();
        // Fail CLOSED on storage errors: a missing row is `Ok(false)` (no live
        // lease), but a genuine DB error must propagate - treating it as
        // "lease dead" would let `settle_stuck_run` repair a possibly-live run.
        //
        // One exception: a missing `run_leases` table. The table is created by
        // `RunLeaseStore` before any lease can be acquired, so no table means
        // no lease ever existed on this database - provably "no live lease",
        // not corruption. Without this, `has_active_lease` / `stuck_runs` /
        // `settle_expired_runs` fail on any ledger whose supervisor never
        // opened the lease store, instead of reporting the true fact.
        let row: Option<(i64, i64)> = match conn.query_row(
            "SELECT lease_until_ms, heartbeat_ms FROM run_leases WHERE run_id = ?1",
            params![run_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        ) {
            Err(e) if e.to_string().contains("no such table: run_leases") => None,
            other => other
                .optional()
                .map_err(|e| err("LEDGER_LEASE_CHECK", e.to_string()))?,
        };
        let Some((until, beat)) = row else {
            return Ok(false);
        };
        if until <= now {
            return Ok(false);
        }
        // A heartbeat older than a fifth of the TTL, with a 2s floor, means the
        // holder is not renewing. Well inside the TTL, so a busy-but-alive run is
        // never mistaken for a corpse.
        let window = (until - beat).max(2_000) / 5;
        Ok(now - beat <= window)
    }

    /// A fresh in-memory ledger for the test modules below.
    #[cfg(test)]
    fn mem() -> Ledger {
        Ledger::open_in_memory().expect("in-memory ledger")
    }

    #[cfg(test)]
    mod project_tests {
        use super::*;

        fn start(ledger: &Ledger, run_id: &str) {
            ledger
                .append(&Event::RunStarted {
                    run_id: run_id.to_string(),
                })
                .expect("append RunStarted");
        }

        #[test]
        fn project_assign_roundtrip() {
            let l = mem();
            start(&l, "r1");
            assert_eq!(l.run_project("r1").unwrap(), None);
            l.set_run_project("r1", Some("alpha")).unwrap();
            assert_eq!(l.run_project("r1").unwrap(), Some("alpha".to_string()));
            l.set_run_project("r1", None).unwrap();
            assert_eq!(l.run_project("r1").unwrap(), None);
        }

        #[test]
        fn list_runs_visible_survives_archive_heavy_window() {
            let l = mem();
            // Newest window of 12 runs: the 9 newest are archived (75%), so a
            // post-LIMIT Rust filter over a small window would return nothing
            // visible at all. SQL-side exclusion must still fill the page.
            for i in 0..12 {
                start(&l, &format!("r{i}"));
            }
            for i in 3..12 {
                l.set_run_archived(&format!("r{i}"), true).unwrap();
            }
            let visible = l.list_runs_visible(3, false).unwrap();
            let ids: Vec<&str> = visible.iter().map(|r| r.0.as_str()).collect();
            assert_eq!(ids, vec!["r2", "r1", "r0"]);
            assert!(
                visible.iter().all(|r| !r.6),
                "no archived rows leak through"
            );
            // include_archived brings the archived rows back, newest first.
            let all = l.list_runs_visible(3, true).unwrap();
            let ids: Vec<&str> = all.iter().map(|r| r.0.as_str()).collect();
            assert_eq!(ids, vec!["r11", "r10", "r9"]);
            // The unfiltered listing is unchanged by the new entry point.
            assert_eq!(l.list_runs(20).unwrap().len(), 12);
        }

        #[test]
        fn list_projects_ignores_archived_runs() {
            let l = mem();
            start(&l, "r1");
            l.set_run_project("r1", Some("alpha")).unwrap();
            l.set_run_archived("r1", true).unwrap();
            assert!(
                l.list_projects().unwrap().is_empty(),
                "a project whose only run is archived must not be listed"
            );
            l.set_run_archived("r1", false).unwrap();
            assert_eq!(l.list_projects().unwrap(), vec!["alpha".to_string()]);
        }

        #[test]
        fn project_unknown_run_is_none() {
            let l = mem();
            assert_eq!(l.run_project("nope").unwrap(), None);
        }

        #[test]
        fn list_projects_distinct_most_recent_first() {
            let l = mem();
            start(&l, "r1");
            start(&l, "r2");
            start(&l, "r3");
            l.set_run_project("r1", Some("alpha")).unwrap();
            l.set_run_project("r2", Some("beta")).unwrap();
            l.set_run_project("r3", Some("alpha")).unwrap();
            let ps = l.list_projects().unwrap();
            // r3 (alpha) is the most recently started run carrying a project.
            assert_eq!(ps, vec!["alpha".to_string(), "beta".to_string()]);
            // Unassigning the only beta run drops it from the list entirely.
            l.set_run_project("r2", None).unwrap();
            assert_eq!(l.list_projects().unwrap(), vec!["alpha".to_string()]);
        }

        #[test]
        fn list_runs_carries_project() {
            let l = mem();
            start(&l, "r1");
            l.set_run_project("r1", Some("alpha")).unwrap();
            let runs = l.list_runs(10).unwrap();
            assert_eq!(runs.len(), 1);
            let (id, _status, _ts, _title, project, pinned, archived) = &runs[0];
            assert_eq!(id, "r1");
            assert_eq!(project.as_deref(), Some("alpha"));
            assert!(!pinned, "new runs are not pinned");
            assert!(!archived, "new runs are not archived");
        }

        #[test]
        fn pinned_archived_roundtrip() {
            let l = mem();
            start(&l, "r1");
            assert!(!l.run_pinned("r1").unwrap());
            assert!(!l.run_archived("r1").unwrap());
            l.set_run_pinned("r1", true).unwrap();
            l.set_run_archived("r1", true).unwrap();
            assert!(l.run_pinned("r1").unwrap());
            assert!(l.run_archived("r1").unwrap());
            let (id, _status, _ts, _title, _project, pinned, archived) =
                &l.list_runs(10).unwrap()[0];
            assert_eq!(id, "r1");
            assert!(*pinned);
            assert!(*archived);
            l.set_run_pinned("r1", false).unwrap();
            l.set_run_archived("r1", false).unwrap();
            assert!(!l.run_pinned("r1").unwrap());
            assert!(!l.run_archived("r1").unwrap());
        }

        #[test]
        fn pinned_archived_unknown_run_is_false() {
            let l = mem();
            assert!(!l.run_pinned("nope").unwrap());
            assert!(!l.run_archived("nope").unwrap());
        }

        #[test]
        fn list_runs_visible_filtered_filters_before_limit() {
            let l = mem();
            // Newest first: the three newest do not match, the two older do.
            // A post-LIMIT Rust filter over a window of 2 would return
            // nothing; SQL-side filtering must return both matches.
            start(&l, "alpha-1");
            start(&l, "alpha-2");
            start(&l, "beta-3");
            start(&l, "beta-4");
            start(&l, "beta-5");
            let matched = l
                .list_runs_visible_filtered(2, false, None, Some("alpha"))
                .unwrap();
            let ids: Vec<&str> = matched.iter().map(|r| r.0.as_str()).collect();
            assert_eq!(ids, vec!["alpha-2", "alpha-1"]);
            // Case-insensitive substring over run id.
            let matched = l
                .list_runs_visible_filtered(10, false, None, Some("ALPHA"))
                .unwrap();
            assert_eq!(matched.len(), 2);
            // Status filter: started runs are 'running'.
            let running = l
                .list_runs_visible_filtered(10, false, Some("running"), None)
                .unwrap();
            assert_eq!(running.len(), 5);
            let done = l
                .list_runs_visible_filtered(10, false, Some("completed"), None)
                .unwrap();
            assert!(done.is_empty());
            // LIKE wildcards in the query are literal, not patterns.
            start(&l, "a%b");
            start(&l, "axb");
            let literal = l
                .list_runs_visible_filtered(10, false, None, Some("a%b"))
                .unwrap();
            let ids: Vec<&str> = literal.iter().map(|r| r.0.as_str()).collect();
            assert_eq!(ids, vec!["a%b"]);
        }
    }

    #[cfg(test)]
    mod delete_run_tests {
        use super::*;
        use crate::search::{SessionChunk, SessionSearch};

        fn stores() -> (Ledger, SessionSearch, tempfile::TempDir) {
            let dir = tempfile::TempDir::new().expect("temp dir");
            let db = dir.path().join("ledger.db");
            let ledger = Ledger::open(&db).expect("ledger");
            // Same file, like Supervisor::open: the FTS sidecar lives in the
            // ledger's own DB.
            let search = SessionSearch::open(&db).expect("search");
            (ledger, search, dir)
        }

        fn chunk(run_id: &str, seq: i64, text: &str) -> SessionChunk {
            SessionChunk {
                chunk_id: format!("{run_id}:{seq}:title"),
                run_id: run_id.to_string(),
                seq,
                kind: "title".to_string(),
                text: text.to_string(),
                ts_ms: 0,
            }
        }

        /// P1 regression: deleting a run must also remove its FTS rows. The
        /// old `delete_run` left `session_chunks`/`session_fts` rows behind,
        /// so `session_search` kept returning hits for a run that no longer
        /// existed. Other runs' rows must be untouched.
        #[test]
        fn delete_run_removes_fts_rows_but_keeps_other_runs() {
            let (ledger, search, _dir) = stores();
            ledger
                .append(&Event::RunStarted {
                    run_id: "run-a".into(),
                })
                .unwrap();
            ledger
                .append(&Event::RunStarted {
                    run_id: "run-b".into(),
                })
                .unwrap();
            search
                .index(&chunk("run-a", 1, "alpha zzzq unique text"))
                .unwrap();
            search
                .index(&chunk("run-b", 1, "beta zzzq other text"))
                .unwrap();
            assert_eq!(search.search("zzzq", 10).unwrap().len(), 2);

            let (events, _rows) = ledger.delete_run("run-a").unwrap();
            assert_eq!(events, 1);

            let hits = search.search("zzzq", 10).unwrap();
            assert_eq!(hits.len(), 1, "deleted run's FTS rows must be gone");
            assert_eq!(hits[0].chunk.run_id, "run-b");
            assert!(ledger.replay("run-a").unwrap().is_empty());
        }

        /// Cancel wins the grant race atomically, and a live run (writer
        /// claim held by a live pid) refuses deletion.
        #[test]
        fn grant_after_cancel_refused_and_live_run_not_deletable() {
            let (ledger, _search, _dir) = stores();
            ledger
                .append(&Event::RunStarted {
                    run_id: "run-a".into(),
                })
                .unwrap();
            ledger
                .append(&Event::ApprovalRequested {
                    run_id: "run-a".into(),
                    scope: "c1:shell:{}".into(),
                })
                .unwrap();
            ledger
                .append(&Event::RunCanceled {
                    run_id: "run-a".into(),
                    reason: "operator".into(),
                })
                .unwrap();
            let err = ledger
                .append(&Event::ApprovalGranted {
                    run_id: "run-a".into(),
                    scope: "c1:shell:{}".into(),
                })
                .unwrap_err();
            assert_eq!(err.code, "LEDGER_APPROVAL_CANCELED");
            assert_eq!(ledger.status("run-a").unwrap().as_deref(), Some("canceled"));
            // Live writer claim (this process) blocks deletion.
            ledger
                .claim_writer("run-a", "tok", std::process::id() as i64, 60_000, 0)
                .unwrap();
            let err = ledger.delete_run("run-a").unwrap_err();
            assert_eq!(err.code, "LEDGER_RUN_LIVE");
            ledger.release_writer("run-a", "tok").unwrap();
            assert!(ledger.delete_run("run-a").is_ok());
        }

        /// `delete_run` also removes the run-scoped side tables (`todos`,
        /// `run_process_groups`) in the same transaction, while the
        /// documented leftovers (claims, artifacts - neither carries a run
        /// id to delete by) survive, as `delete_run`'s doc promises.
        #[test]
        fn delete_run_removes_todos_and_process_groups_but_keeps_unlinked_rows() {
            let (ledger, _search, _dir) = stores();
            ledger
                .append(&Event::RunStarted {
                    run_id: "run-a".into(),
                })
                .unwrap();
            ledger
                .set_todos(
                    "run-a",
                    &[pantheon_api::todo::TodoItem {
                        content: "do the thing".into(),
                        status: pantheon_api::todo::TodoStatus::Pending,
                        active_form: None,
                    }],
                )
                .unwrap();
            ledger
                .register_process_group("run-a", 4242, "lease-1")
                .unwrap();
            ledger
                .put_artifact("task-1", "text/plain", b"blob")
                .unwrap();
            assert!(ledger.claim("claim-1").unwrap());

            let (events, _rows) = ledger.delete_run("run-a").unwrap();
            assert_eq!(events, 1);
            assert!(
                ledger.todos("run-a").unwrap().is_empty(),
                "todo snapshot must go"
            );
            assert!(
                ledger
                    .process_groups("run-a", "lease-1")
                    .unwrap()
                    .is_empty(),
                "process-group rows must go"
            );
            // Documented leftovers: no run link exists to delete these by.
            assert!(
                ledger.artifact("task-1").unwrap().is_some(),
                "artifacts are task-keyed, not run-keyed"
            );
            assert!(
                !ledger.claim("claim-1").unwrap(),
                "claims are global, not run-scoped"
            );
        }

        /// A ledger opened without the search sidecar has no FTS tables; the
        /// FTS cleanup must be skipped, not fail the delete.
        #[test]
        fn delete_run_without_search_tables_succeeds() {
            let dir = tempfile::TempDir::new().expect("temp dir");
            let ledger = Ledger::open(&dir.path().join("ledger.db")).expect("ledger");
            ledger
                .append(&Event::RunStarted {
                    run_id: "r1".into(),
                })
                .unwrap();
            let (events, _) = ledger.delete_run("r1").unwrap();
            assert_eq!(events, 1);
        }
    }

    #[cfg(test)]
    mod queue_atomicity_tests {
        use super::*;
        use std::sync::{Arc, Mutex};

        /// Item 5: a migration that reports `Ok` really migrated. Against a
        /// connection with no `runs` table the ALTER fails with "no such
        /// table" - that must propagate as LEDGER_MIGRATE, not be swallowed
        /// by `let _ =`.
        #[test]
        fn migrate_propagates_real_errors() {
            let conn = Connection::open_in_memory().expect("in-memory conn");
            let err = migrate(&conn).expect_err("missing runs table must fail loudly");
            assert!(
                err.code.starts_with("LEDGER_MIGRATE"),
                "unexpected error: {err:?}"
            );
        }

        /// Item 5: idempotency is preserved - on a fresh SCHEMA database
        /// every ALTER hits "duplicate column name", which stays ignored.
        #[test]
        fn migrate_stays_idempotent_on_fresh_schema() {
            let conn = Connection::open_in_memory().expect("in-memory conn");
            conn.execute_batch(SCHEMA).expect("fresh schema");
            migrate(&conn).expect("first migrate on fresh schema");
            migrate(&conn).expect("second migrate still ok");
        }

        /// A ledger created before the pinned/archived columns existed
        /// gains them on open; existing rows default to
        /// unpinned/unarchived and the new flags round-trip.
        #[test]
        fn migrate_adds_pinned_archived_to_legacy_schema() {
            let dir = std::env::temp_dir().join(format!(
                "pantheon-ledger-legacy-test-{}",
                std::process::id()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            let db = dir.join("legacy.db");
            let _ = std::fs::remove_file(&db);
            {
                let conn = Connection::open(&db).expect("create legacy db");
                conn.execute_batch(
                    "CREATE TABLE runs (
                       run_id TEXT PRIMARY KEY,
                       created_ms INTEGER NOT NULL,
                       status TEXT NOT NULL DEFAULT 'running'
                     );
                     INSERT INTO runs (run_id, created_ms, status)
                     VALUES ('legacy-1', 1000, 'completed');",
                )
                .expect("seed legacy schema");
            }
            let ledger = Ledger::open(&db).expect("open migrated ledger");
            assert!(
                !ledger.run_pinned("legacy-1").unwrap(),
                "legacy rows default unpinned"
            );
            assert!(
                !ledger.run_archived("legacy-1").unwrap(),
                "legacy rows default unarchived"
            );
            ledger.set_run_pinned("legacy-1", true).unwrap();
            ledger.set_run_archived("legacy-1", true).unwrap();
            assert!(ledger.run_pinned("legacy-1").unwrap());
            assert!(ledger.run_archived("legacy-1").unwrap());
            let _ = std::fs::remove_dir_all(&dir);
        }

        /// Item 5: two handles on the same DB file, N queued messages,
        /// concurrent takes from threads on both handles - each message is
        /// delivered exactly once, none lost, none duplicated. The
        /// IMMEDIATE transaction holds the write lock across the
        /// read-modify-write so a second handle cannot interleave.
        #[test]
        fn concurrent_takes_deliver_each_message_exactly_once() {
            const N: usize = 40;
            let dir = std::env::temp_dir()
                .join(format!("pantheon-ledger-queue-test-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let db = dir.join("queue.db");
            let _ = std::fs::remove_file(&db);
            let seed = Ledger::open(&db).expect("open ledger");
            seed.append(&Event::RunStarted {
                run_id: "rq".to_string(),
            })
            .expect("RunStarted");
            for i in 0..N {
                seed.set_queued_message("rq", Some(&format!("msg-{i}")))
                    .expect("queue message");
            }
            drop(seed);

            let a = Arc::new(Ledger::open(&db).expect("handle a"));
            let b = Arc::new(Ledger::open(&db).expect("handle b"));
            let taken: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
            let mut threads = Vec::new();
            for t in 0..8 {
                let (ledger, taken) = if t % 2 == 0 {
                    (Arc::clone(&a), Arc::clone(&taken))
                } else {
                    (Arc::clone(&b), Arc::clone(&taken))
                };
                threads.push(std::thread::spawn(move || {
                    while let Some(msg) = ledger.take_queued_message("rq").expect("take works") {
                        taken.lock().unwrap().push(msg);
                    }
                }));
            }
            for th in threads {
                th.join().expect("worker thread");
            }
            // Both handles agree the queue is drained.
            assert_eq!(a.take_queued_message("rq").unwrap(), None);
            assert_eq!(b.take_queued_message("rq").unwrap(), None);

            let mut got = taken.lock().unwrap().clone();
            got.sort();
            let mut want: Vec<String> = (0..N).map(|i| format!("msg-{i}")).collect();
            want.sort();
            assert_eq!(got, want, "each message delivered exactly once");
            std::fs::remove_dir_all(&dir).ok();
        }

        /// Item 2: two handles on the same DB file, 8 threads hammering
        /// append - every message survives. The read-modify-write in
        /// `set_queued_message` runs inside an IMMEDIATE transaction (via
        /// `with_queue`), so a second handle cannot interleave its SELECT
        /// between our read and write and silently drop the first append.
        #[test]
        fn move_queued_at_reorders_and_rejects_bad_indices() {
            let dir = std::env::temp_dir()
                .join(format!("pantheon-ledger-move-test-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let db = dir.join("move.db");
            let _ = std::fs::remove_file(&db);
            let ledger = Ledger::open(&db).expect("open ledger");
            ledger
                .append(&Event::RunStarted {
                    run_id: "mv".to_string(),
                })
                .expect("RunStarted");
            for msg in ["first", "second", "third"] {
                ledger
                    .set_queued_message("mv", Some(msg))
                    .expect("append works");
            }
            assert!(ledger.move_queued_at("mv", 0, 2).expect("move works"));
            assert_eq!(
                ledger.queued_messages("mv").expect("read back"),
                vec![
                    "second".to_string(),
                    "third".to_string(),
                    "first".to_string()
                ]
            );
            assert!(!ledger.move_queued_at("mv", 5, 0).expect("bad from"));
            assert!(!ledger.move_queued_at("mv", 0, 5).expect("bad to"));
            assert_eq!(
                ledger
                    .queued_messages("mv")
                    .expect("unchanged after bad move"),
                vec![
                    "second".to_string(),
                    "third".to_string(),
                    "first".to_string()
                ]
            );
            std::fs::remove_dir_all(&dir).ok();
        }

        #[test]
        fn run_goal_budget_and_background_tasks_round_trip() {
            let l = Ledger::open_in_memory().expect("in-memory ledger");
            // No goal: nothing to spend, nothing to retune.
            assert_eq!(l.consume_run_goal_iteration("r").unwrap(), None);
            assert_eq!(l.set_run_goal_max("r", 3).unwrap(), None);

            let goal = l.set_run_goal("r", "ship it", 2).unwrap();
            assert_eq!(goal.iterations_used, 0);
            assert_eq!(l.consume_run_goal_iteration("r").unwrap(), Some(true));
            assert_eq!(l.consume_run_goal_iteration("r").unwrap(), Some(true));
            // Cap spent: the third turn is refused and spends nothing.
            assert_eq!(l.consume_run_goal_iteration("r").unwrap(), Some(false));
            assert_eq!(l.run_goal("r").unwrap().unwrap().iterations_used, 2);
            // Raising the cap keeps the count; replacing the goal resets it.
            let goal = l.set_run_goal_max("r", 5).unwrap().unwrap();
            assert_eq!((goal.iterations_used, goal.max_iterations), (2, 5));
            let goal = l.set_run_goal("r", "ship the other thing", 5).unwrap();
            assert_eq!(goal.iterations_used, 0);
            assert!(l.clear_run_goal("r").unwrap());
            assert_eq!(l.run_goal("r").unwrap(), None);

            let a = l.create_background_task("r", "child-a", "check a").unwrap();
            let b = l.create_background_task("r", "child-b", "check b").unwrap();
            assert!(b.id > a.id, "task ids are global and increasing");
            assert_eq!(l.background_tasks("r").unwrap(), vec![a.clone(), b]);
            assert_eq!(l.background_task(a.id).unwrap(), Some(a));
            assert_eq!(l.background_task(999_999).unwrap(), None);
        }

        #[test]
        fn concurrent_appends_lose_nothing() {
            const N: usize = 40;
            const T: usize = 8;
            let dir = std::env::temp_dir().join(format!(
                "pantheon-ledger-append-test-{}",
                std::process::id()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            let db = dir.join("append.db");
            let _ = std::fs::remove_file(&db);
            let seed = Ledger::open(&db).expect("open ledger");
            seed.append(&Event::RunStarted {
                run_id: "ra".to_string(),
            })
            .expect("RunStarted");
            drop(seed);

            let a = Arc::new(Ledger::open(&db).expect("handle a"));
            let b = Arc::new(Ledger::open(&db).expect("handle b"));
            let mut threads = Vec::new();
            for t in 0..T {
                let ledger = if t % 2 == 0 {
                    Arc::clone(&a)
                } else {
                    Arc::clone(&b)
                };
                threads.push(std::thread::spawn(move || {
                    for i in 0..N {
                        ledger
                            .set_queued_message("ra", Some(&format!("t{t}-msg-{i}")))
                            .expect("append works");
                    }
                }));
            }
            for th in threads {
                th.join().expect("worker thread");
            }

            // Drain from one handle: all T*N messages must be present.
            let mut got = Vec::new();
            while let Some(msg) = a.take_queued_message("ra").expect("take works") {
                got.push(msg);
            }
            let mut want: Vec<String> = (0..T)
                .flat_map(|t| (0..N).map(move |i| format!("t{t}-msg-{i}")))
                .collect();
            got.sort();
            want.sort();
            assert_eq!(got, want, "no append lost under concurrency");
            std::fs::remove_dir_all(&dir).ok();
        }
    }

    #[cfg(test)]
    mod cancel_and_recovery_tests {
        use super::*;
        use crate::leases::RunLeaseStore;

        fn tmp_db(name: &str) -> (std::path::PathBuf, std::path::PathBuf) {
            let dir =
                std::env::temp_dir().join(format!("pantheon-ledger-{name}-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let db = dir.join("ledger.db");
            let _ = std::fs::remove_file(&db);
            (dir, db)
        }

        fn start(ledger: &Ledger, run_id: &str) {
            ledger
                .append(&Event::RunStarted {
                    run_id: run_id.to_string(),
                })
                .expect("append RunStarted");
        }

        /// #7: cancel_intent round-trips, defaults to false, and is cleared by
        /// reopen_run so a continued run never inherits a stale wind-down order.
        #[test]
        fn cancel_intent_roundtrip_and_reopen_clears() {
            let l = Ledger::open_in_memory().expect("in-memory ledger");
            start(&l, "r1");
            assert!(!l.cancel_intent("r1").expect("read flag"));
            // Missing row reads as no intent (fail closed on the read path).
            assert!(!l.cancel_intent("nope").expect("missing row"));

            l.set_cancel_intent("r1", true).expect("set flag");
            assert!(l.cancel_intent("r1").expect("read flag"));

            // Terminal -> reopen clears the flag along with the status flip.
            l.append(&Event::RunCanceled {
                run_id: "r1".into(),
                reason: "test".into(),
            })
            .expect("cancel");
            assert_eq!(l.status("r1").unwrap().as_deref(), Some("canceled"));
            assert!(l.reopen_run("r1").expect("reopen"));
            assert_eq!(l.status("r1").unwrap().as_deref(), Some("running"));
            assert!(!l.cancel_intent("r1").expect("flag cleared on reopen"));
        }

        /// #10: run_has_active_lease is the same predicate as has_active_lease.
        #[test]
        fn run_has_active_lease_matches_has_active_lease() {
            let (_dir, db) = tmp_db("lease-alias");
            let l = Ledger::open(&db).expect("open ledger");
            start(&l, "r1");
            start(&l, "r2");
            assert!(!l.run_has_active_lease("r1").unwrap());
            assert_eq!(
                l.run_has_active_lease("r1").unwrap(),
                l.has_active_lease("r1").unwrap()
            );
            let leases = RunLeaseStore::open(&db).expect("open lease store");
            leases
                .acquire("r2", "lease-1", 30_000)
                .expect("acquire lease");
            assert!(l.run_has_active_lease("r2").unwrap());
            assert_eq!(
                l.run_has_active_lease("r2").unwrap(),
                l.has_active_lease("r2").unwrap()
            );
            std::fs::remove_dir_all(&_dir).ok();
        }

        /// #8: settle_expired_runs parks crash-orphaned `running` runs
        /// (no live lease) `awaiting_input`, leaves live-lease runs alone,
        /// and never touches `awaiting_approval` parks (those are operator
        /// decisions, still grantable after a restart).
        #[test]
        fn settle_expired_runs_only_settles_running_without_live_lease() {
            let (_dir, db) = tmp_db("settle-expired");
            let l = Ledger::open(&db).expect("open ledger");
            // Crash orphan: running, no lease.
            start(&l, "orphan");
            // Live run: running, live lease.
            start(&l, "live");
            // Parked run: awaiting approval, no lease (lease dropped at park).
            start(&l, "parked");
            l.append(&Event::ApprovalRequested {
                run_id: "parked".into(),
                scope: "shell:rm -rf /".into(),
            })
            .expect("park");
            assert_eq!(
                l.status("parked").unwrap().as_deref(),
                Some("awaiting_approval")
            );
            // Already terminal: must not be touched.
            start(&l, "done");
            l.append(&Event::RunCompleted {
                run_id: "done".into(),
            })
            .expect("complete");

            let leases = RunLeaseStore::open(&db).expect("open lease store");
            leases.acquire("live", "lease-1", 30_000).expect("acquire");

            let settled = l.settle_expired_runs().expect("settle");
            assert_eq!(settled, vec!["orphan".to_string()]);

            assert_eq!(
                l.status("orphan").unwrap().as_deref(),
                Some("awaiting_input")
            );
            assert_eq!(l.status("live").unwrap().as_deref(), Some("running"));
            assert_eq!(
                l.status("parked").unwrap().as_deref(),
                Some("awaiting_approval")
            );
            assert_eq!(l.status("done").unwrap().as_deref(), Some("completed"));

            // The event trail explains itself: a progress note carrying the
            // recovery summary, then the RunRecovered marker. No terminal
            // failure: the run is parked for an operator decision, not ended.
            let events: Vec<String> = l
                .replay("orphan")
                .expect("replay")
                .iter()
                .map(|e| format!("{:?}", e.event))
                .collect();
            assert!(
                events
                    .iter()
                    .any(|e| e.contains("recovered, 0 calls re-run")),
                "expected a recovery summary, got: {events:?}"
            );
            assert!(
                events.iter().any(|e| e.contains("RunRecovered")),
                "expected RunRecovered, got: {events:?}"
            );
            assert!(
                !events.iter().any(|e| e.contains("REPAIRED")),
                "a parked run must not be failed as repaired: {events:?}"
            );
            std::fs::remove_dir_all(&_dir).ok();
        }

        /// A turn child's startup sweep spares the admitted run it was
        /// spawned to drive; other orphans still park.
        #[test]
        fn settle_expired_runs_except_spares_own_run() {
            let l = Ledger::open_in_memory().expect("in-memory ledger");
            start(&l, "admitted");
            start(&l, "orphan");
            let settled = l.settle_expired_runs_except(Some("admitted")).unwrap();
            assert_eq!(settled, vec!["orphan".to_string()]);
            assert_eq!(l.status("admitted").unwrap().as_deref(), Some("running"));
        }

        /// #8: nothing to settle -> empty vec, no writes.
        #[test]
        fn settle_expired_runs_empty_when_nothing_stuck() {
            let l = Ledger::open_in_memory().expect("in-memory ledger");
            assert_eq!(l.settle_expired_runs().unwrap(), Vec::<String>::new());
        }

        fn started_call(ledger: &Ledger, run_id: &str, call_id: &str, tool: &str, args: &str) {
            ledger
                .append(&Event::ToolStarted {
                    run_id: run_id.to_string(),
                    call_id: call_id.to_string(),
                    tool: tool.to_string(),
                    args: args.to_string(),
                    provenance: pantheon_api::provenance::Provenance::system("test"),
                })
                .expect("append ToolStarted");
        }

        /// Recovery provenance: an interrupted call is recorded with its
        /// identity, tool, issued args, and what the ledger had already
        /// confirmed about it, never as a bare "run interrupted".
        #[test]
        fn retire_unfinished_calls_records_provenance() {
            let l = Ledger::open_in_memory().expect("in-memory ledger");
            start(&l, "r1");
            started_call(&l, "r1", "call-1", "shell", "{\"command\":\"ls\"}");
            started_call(&l, "r1", "call-2", "read", "{\"path\":\"a.txt\"}");
            // call-1 emitted output but never completed; call-2 emitted
            // nothing at all; call-3 completed and must never be retired.
            l.append(&Event::ToolOutput {
                run_id: "r1".into(),
                call_id: "call-1".into(),
                tool: "shell".into(),
                truncated: false,
                provenance: pantheon_api::provenance::Provenance::system("test"),
            })
            .expect("output");
            started_call(&l, "r1", "call-3", "read", "{\"path\":\"b.txt\"}");
            l.append(&Event::ToolCompleted {
                run_id: "r1".into(),
                call_id: "call-3".into(),
                tool: "read".into(),
                provenance: pantheon_api::provenance::Provenance::system("test"),
            })
            .expect("complete");

            let unfinished = l.unfinished_calls("r1").expect("unfinished");
            assert_eq!(
                unfinished
                    .iter()
                    .map(|c| c.call_id.as_str())
                    .collect::<Vec<_>>(),
                vec!["call-1", "call-2"],
                "completed calls are not unfinished"
            );
            let call_1 = &unfinished[0];
            assert_eq!(call_1.tool, "shell");
            assert_eq!(call_1.args, "{\"command\":\"ls\"}");
            assert!(call_1.output_seen, "ToolOutput row must be recorded");
            assert!(!call_1.result_seen, "no ToolMessage row exists for call-1");
            assert!(!unfinished[1].output_seen);

            let retired = l.retire_unfinished_calls("r1").expect("retire");
            assert_eq!(retired, vec!["call-1".to_string(), "call-2".to_string()]);
            assert!(
                l.unfinished_calls("r1").expect("re-scan").is_empty(),
                "retired calls are settled, not pending"
            );

            let interrupted: Vec<_> = l
                .replay("r1")
                .expect("replay")
                .into_iter()
                .filter_map(|e| match e.event {
                    Event::ToolInterrupted {
                        call_id,
                        tool,
                        args,
                        output_seen,
                        result_seen,
                        detail,
                        ..
                    } => Some((call_id, tool, args, output_seen, result_seen, detail)),
                    _ => None,
                })
                .collect();
            assert_eq!(interrupted.len(), 2, "one row per retired call");
            assert_eq!(interrupted[0].1, "shell");
            assert_eq!(interrupted[0].2, "{\"command\":\"ls\"}");
            assert!(interrupted[0].3);
            assert!(!interrupted[0].4);
            assert!(
                interrupted[0].5.contains("unconfirmed"),
                "interrupted detail must not claim an outcome: {}",
                interrupted[0].5
            );
            assert!(
                !interrupted.iter().any(|(c, ..)| c == "call-3"),
                "completed call must never get an interrupted row"
            );
        }

        /// Recovery is idempotent: a second pass settles nothing new and
        /// writes no duplicate interrupted rows.
        #[test]
        fn retire_unfinished_calls_is_idempotent() {
            let l = Ledger::open_in_memory().expect("in-memory ledger");
            start(&l, "r1");
            started_call(&l, "r1", "call-1", "shell", "{\"command\":\"ls\"}");
            assert_eq!(
                l.retire_unfinished_calls("r1").expect("first retire"),
                vec!["call-1".to_string()]
            );
            let before = l.replay("r1").expect("replay").len();
            assert_eq!(
                l.retire_unfinished_calls("r1").expect("second retire"),
                Vec::<String>::new(),
                "second pass must settle nothing new"
            );
            assert_eq!(
                l.replay("r1").expect("replay").len(),
                before,
                "second pass must write nothing"
            );
        }

        /// The startup sweep retires unfinished calls before it parks the
        /// run, so a parked run leaves no pending-call residue behind,
        /// while a completed call and an awaiting-approval park are untouched.
        #[test]
        fn settle_expired_runs_retires_unfinished_calls() {
            let (_dir, db) = tmp_db("settle-retires-calls");
            let l = Ledger::open(&db).expect("open ledger");
            start(&l, "orphan");
            started_call(
                &l,
                "orphan",
                "call-1",
                "shell",
                "{\"command\":\"sleep 60\"}",
            );
            started_call(&l, "orphan", "call-done", "read", "{\"path\":\"x\"}");
            l.append(&Event::ToolCompleted {
                run_id: "orphan".into(),
                call_id: "call-done".into(),
                tool: "read".into(),
                provenance: pantheon_api::provenance::Provenance::system("test"),
            })
            .expect("complete");
            start(&l, "parked");
            l.append(&Event::ApprovalRequested {
                run_id: "parked".into(),
                scope: "shell:rm -rf /".into(),
            })
            .expect("park");

            let settled = l.settle_expired_runs().expect("settle");
            assert_eq!(settled, vec!["orphan".to_string()]);
            assert_eq!(
                l.status("orphan").unwrap().as_deref(),
                Some("awaiting_input")
            );
            assert!(
                l.unfinished_calls("orphan").expect("re-scan").is_empty(),
                "settled run must have no pending calls"
            );
            let interrupted: Vec<String> = l
                .replay("orphan")
                .expect("replay")
                .into_iter()
                .filter_map(|e| match e.event {
                    Event::ToolInterrupted { call_id, .. } => Some(call_id),
                    _ => None,
                })
                .collect();
            assert_eq!(interrupted, vec!["call-1".to_string()]);
            assert_eq!(
                l.status("parked").unwrap().as_deref(),
                Some("awaiting_approval"),
                "approval parks are still untouched by the sweep"
            );
            assert!(
                l.unfinished_calls("parked")
                    .expect("parked scan")
                    .is_empty(),
                "a parked run has no started calls to retire"
            );
            std::fs::remove_dir_all(&_dir).ok();
        }

        /// A recovered run parks `awaiting_input` with a "recovered, N calls
        /// re-run / M unknown" summary: read-only unfinished calls count as
        /// re-runnable, mutating ones as unknown. The FIFO pauses and the
        /// queued message is held, not dropped or drained.
        #[test]
        fn recovered_run_parks_awaiting_input_with_summary_and_paused_fifo() {
            let l = Ledger::open_in_memory().expect("in-memory ledger");
            start(&l, "orphan");
            // Mutating call: outcome unconfirmed, re-running may repeat it.
            started_call(&l, "orphan", "call-1", "shell", "{\"command\":\"rm x\"}");
            // Read-only call: safe to re-run on resume.
            started_call(&l, "orphan", "call-2", "read_file", "{\"path\":\"x\"}");
            l.set_queued_message("orphan", Some("follow-up while busy"))
                .expect("queue");

            let summary = l.park_recovered_run("orphan").expect("park");
            assert_eq!(summary, "recovered, 1 calls re-run / 1 unknown");
            assert_eq!(
                l.status("orphan").unwrap().as_deref(),
                Some("awaiting_input")
            );
            assert_eq!(
                l.recovery_summary("orphan").unwrap().as_deref(),
                Some("recovered, 1 calls re-run / 1 unknown")
            );
            assert_eq!(l.restart_count("orphan").unwrap(), 1);
            assert!(l.fifo_paused("orphan").unwrap());
            assert!(!l.auto_suspended("orphan").unwrap());
            assert!(
                l.unfinished_calls("orphan").expect("re-scan").is_empty(),
                "unfinished calls are retired as interrupted, not left pending"
            );
            // Held, not dropped: still peekable, but the drain refuses.
            assert_eq!(
                l.queued_messages("orphan").unwrap(),
                vec!["follow-up while busy".to_string()]
            );
            let err = l.take_queued_message("orphan").unwrap_err();
            assert_eq!(err.code, "LEDGER_FIFO_PAUSED");
            // A parked run is not re-parked by a second sweep.
            assert_eq!(l.settle_expired_runs().unwrap(), Vec::<String>::new());
            assert_eq!(l.restart_count("orphan").unwrap(), 1);
        }

        /// No auto-resume: a parked run stays parked until the operator
        /// resumes it explicitly, and only then does the FIFO drain again.
        /// Resuming a run that was never parked is refused.
        #[test]
        fn recovered_run_needs_explicit_resume_no_auto_resume() {
            let l = Ledger::open_in_memory().expect("in-memory ledger");
            start(&l, "orphan");
            l.set_queued_message("orphan", Some("held follow-up"))
                .expect("queue");
            assert_eq!(
                l.resume_recovered_run("orphan").unwrap_err().code,
                "RECOVERY_NOT_PARKED",
                "a running run has nothing to resume"
            );
            l.park_recovered_run("orphan").expect("park");
            assert_eq!(
                l.status("orphan").unwrap().as_deref(),
                Some("awaiting_input"),
                "the sweep must not auto-resume the run it parked"
            );
            let summary = l.resume_recovered_run("orphan").expect("resume");
            assert_eq!(summary, "recovered, 0 calls re-run / 0 unknown");
            assert_eq!(l.status("orphan").unwrap().as_deref(), Some("running"));
            assert!(!l.fifo_paused("orphan").unwrap());
            assert_eq!(
                l.take_queued_message("orphan").unwrap().as_deref(),
                Some("held follow-up"),
                "the held message drains only after explicit resume"
            );
            assert_eq!(
                l.resume_recovered_run("orphan").unwrap_err().code,
                "RECOVERY_NOT_PARKED",
                "a resumed run cannot be resumed again"
            );
        }

        /// Three restarts inside the window auto-suspend the run: the FIFO
        /// stays paused, the summary says so, and the count keeps the
        /// streak. Discard resolves it and drops the queue with the count
        /// on the record.
        #[test]
        fn restart_count_increments_and_auto_suspends_at_three() {
            let l = Ledger::open_in_memory().expect("in-memory ledger");
            start(&l, "loopy");
            l.set_queued_message("loopy", Some("do not lose this"))
                .expect("queue");
            for n in 1..=3 {
                l.park_recovered_run("loopy").expect("park");
                assert_eq!(l.restart_count("loopy").unwrap(), n);
                if n < 3 {
                    assert!(!l.auto_suspended("loopy").unwrap());
                    l.resume_recovered_run("loopy").expect("resume");
                }
            }
            assert!(l.auto_suspended("loopy").unwrap());
            assert!(l.fifo_paused("loopy").unwrap());
            assert!(
                l.recovery_summary("loopy")
                    .unwrap()
                    .expect("summary")
                    .contains("auto-suspended after 3 restarts"),
                "the suspend must be surfaced in the summary"
            );
            assert_eq!(
                l.queued_messages("loopy").unwrap(),
                vec!["do not lose this".to_string()],
                "suspension holds queued work, it never drops it"
            );
            let dropped = l.discard_recovered_run("loopy").expect("discard");
            assert_eq!(dropped, 1);
            assert_eq!(l.status("loopy").unwrap().as_deref(), Some("canceled"));
            assert!(!l.fifo_paused("loopy").unwrap());
            assert!(!l.auto_suspended("loopy").unwrap());
            assert!(
                l.queued_messages("loopy").unwrap().is_empty(),
                "discard drops the queue, and the progress note records the count"
            );
            assert!(
                l.replay("loopy")
                    .expect("replay")
                    .iter()
                    .any(|e| matches!(&e.event, Event::RunProgress { detail, .. } if detail.contains("1 queued message(s) dropped"))),
                "the discard must leave the dropped count on the record"
            );
        }
    }

    #[cfg(test)]
    mod metrics_tests {
        use super::*;

        #[test]
        fn metrics_unknown_run_errors_instead_of_zeroes() {
            let l = Ledger::open_in_memory().expect("in-memory ledger");
            let err = l
                .metrics("no-such-run")
                .expect_err("unknown run must error");
            assert_eq!(err.code, "LEDGER_NO_RUN");
        }

        #[test]
        fn metrics_known_run_counts() {
            let l = Ledger::open_in_memory().expect("in-memory ledger");
            l.append(&Event::RunStarted {
                run_id: "r1".to_string(),
            })
            .expect("append");
            let m = l.metrics("r1").expect("known run folds");
            assert_eq!(m.runs_started, 1);
            assert_eq!(m.runs_completed, 0);
        }

        #[test]
        fn delegate_budgets_upsert_and_read_back() {
            let l = Ledger::open_in_memory().expect("in-memory ledger");
            assert!(l.delegation_budgets().expect("read").is_empty());
            l.record_delegation_budget("root-a", 2, 5).expect("record");
            l.record_delegation_budget("root-b", 1, 3).expect("record");
            // Upsert: a later commit for the same root overwrites `used`,
            // never adds a second row.
            l.record_delegation_budget("root-a", 4, 5)
                .expect("re-record");
            let mut rows = l.delegation_budgets().expect("read back");
            rows.sort();
            assert_eq!(
                rows,
                vec![("root-a".to_string(), 4, 5), ("root-b".to_string(), 1, 3),]
            );
        }

        #[test]
        fn child_restrictions_round_trip_and_parentage_derives() {
            let l = Ledger::open_in_memory().expect("in-memory ledger");
            assert!(l.child_restriction("kid").expect("read").is_none());
            l.record_child_restriction("kid", "parent", "root", "{\"depth\":1}")
                .expect("record");
            assert_eq!(
                l.child_restriction("kid").expect("read back"),
                Some((
                    "parent".to_string(),
                    "root".to_string(),
                    "{\"depth\":1}".to_string()
                ))
            );
            assert_eq!(l.child_restrictions().expect("all").len(), 1);
            // Legacy child with no envelope: parentage derives from
            // the parent's AgentSpawned row.
            l.append(&Event::AgentSpawned {
                run_id: "legacy-parent".to_string(),
                agent: "subagent".to_string(),
                child_run_id: Some("legacy-kid".to_string()),
                call_id: None,
                task: "work".to_string(),
            })
            .expect("spawn row");
            assert_eq!(
                l.delegation_parent_of("legacy-kid").expect("derive"),
                Some("legacy-parent".to_string())
            );
            assert_eq!(l.delegation_parent_of("nobody").expect("derive"), None);
        }
    }
}

pub mod operations {
    //! Durable operations.
    //!
    //! An operation is a small, versioned state machine persisted in the same
    //! SQLite database as the event ledger.  Tool work is stored as an
    //! operation before execution so a process can be replaced without losing
    //! the operation or accidentally repeating a completed side effect.

    use pantheon_api::error::{Layer, PantheonError};
    use pantheon_api::logging::now_ms;
    use rusqlite::{params, Connection, OptionalExtension};
    use serde::{Deserialize, Serialize};
    use serde_json::Value;
    use std::path::Path;
    use std::sync::Mutex;

    /// The only states a durable operation may occupy.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum OperationStatus {
        Ready,
        Awaiting,
        Canceling,
        Completed,
        Failed,
        Canceled,
    }

    impl OperationStatus {
        pub fn as_str(self) -> &'static str {
            match self {
                Self::Ready => "ready",
                Self::Awaiting => "awaiting",
                Self::Canceling => "canceling",
                Self::Completed => "completed",
                Self::Failed => "failed",
                Self::Canceled => "canceled",
            }
        }

        fn from_str(value: &str) -> Result<Self, PantheonError> {
            match value {
                "ready" => Ok(Self::Ready),
                "awaiting" => Ok(Self::Awaiting),
                "canceling" => Ok(Self::Canceling),
                "completed" => Ok(Self::Completed),
                "failed" => Ok(Self::Failed),
                "canceled" => Ok(Self::Canceled),
                other => Err(operation_err(
                    "OPERATION_STATUS",
                    format!("unknown operation status {other:?}"),
                )),
            }
        }

        pub fn is_terminal(self) -> bool {
            matches!(self, Self::Completed | Self::Failed | Self::Canceled)
        }

        /// Check a state transition before it reaches SQLite.  The SQL CAS below
        /// remains authoritative; this is useful for callers that want a local
        /// error instead of a compare-and-swap failure.
        pub fn can_transition_to(self, next: Self) -> bool {
            matches!(
                (self, next),
                (Self::Ready, Self::Ready)
                    | (Self::Awaiting, Self::Awaiting)
                    | (Self::Canceling, Self::Canceling)
                    | (Self::Ready, Self::Awaiting)
                    | (Self::Ready, Self::Canceling)
                    | (Self::Ready, Self::Completed)
                    | (Self::Ready, Self::Failed)
                    | (Self::Awaiting, Self::Completed)
                    | (Self::Awaiting, Self::Failed)
                    | (Self::Awaiting, Self::Canceling)
                    | (Self::Canceling, Self::Canceled)
                    | (Self::Canceling, Self::Failed)
            )
        }
    }

    /// A persisted durable operation.
    ///
    /// `operation_type` is serialized as `type` on the wire.  Rust cannot use
    /// `type` as a field name, but the public JSON and database schema retain
    /// the spelling used by the protocol.
    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub struct Operation {
        pub id: String,
        #[serde(rename = "type")]
        pub operation_type: String,
        pub version: u64,
        pub status: OperationStatus,
        pub state: Value,
    }

    /// A compare-and-swap failure.  The operation row was changed by another
    /// worker between the caller's read and write.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct OperationConflict {
        pub id: String,
        pub expected_version: u64,
        pub actual_version: Option<u64>,
        pub actual_status: Option<OperationStatus>,
    }

    impl std::fmt::Display for OperationConflict {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(
                f,
                "operation {} version conflict (expected {})",
                self.id, self.expected_version
            )
        }
    }
    impl std::error::Error for OperationConflict {}

    /// Durable operation repository.  It deliberately owns a small mutex-guarded
    /// SQLite connection so compare-and-swap updates are atomic even when called
    /// by multiple supervisors in one process.
    pub struct OperationStore {
        conn: Mutex<Connection>,
    }

    fn operation_err(code: &str, cause: String) -> PantheonError {
        PantheonError::new(
            code,
            Layer::Storage,
            false,
            cause,
            "check the operation database and retry",
            "",
        )
    }

    impl OperationStore {
        pub fn open(path: &Path) -> Result<Self, PantheonError> {
            if let Some(parent) = path.parent() {
                if !parent.as_os_str().is_empty() {
                    std::fs::create_dir_all(parent)
                        .map_err(|e| operation_err("OPERATION_MKDIR", e.to_string()))?;
                }
            }
            let conn = Connection::open(path)
                .map_err(|e| operation_err("OPERATION_OPEN", e.to_string()))?;
            Self::from_connection(conn)
        }

        pub fn open_in_memory() -> Result<Self, PantheonError> {
            Self::from_connection(
                Connection::open_in_memory()
                    .map_err(|e| operation_err("OPERATION_OPEN", e.to_string()))?,
            )
        }

        fn from_connection(conn: Connection) -> Result<Self, PantheonError> {
            crate::configure_durability(&conn, "OPERATION")?;
            conn.execute_batch(
                "CREATE TABLE IF NOT EXISTS operations (
                   id TEXT PRIMARY KEY,
                   operation_type TEXT NOT NULL,
                   version INTEGER NOT NULL,
                   status TEXT NOT NULL,
                   state_json TEXT NOT NULL,
                   created_ms INTEGER NOT NULL,
                   updated_ms INTEGER NOT NULL
                 );
                 CREATE INDEX IF NOT EXISTS idx_operations_status ON operations(status, updated_ms);",
            )
            .map_err(|e| operation_err("OPERATION_SCHEMA", e.to_string()))?;
            Ok(Self {
                conn: Mutex::new(conn),
            })
        }

        /// Create an operation in `ready` state.  IDs are caller supplied so an
        /// upstream task can use an idempotency key as the operation ID.
        pub fn create(
            &self,
            id: impl Into<String>,
            operation_type: impl Into<String>,
            state: Value,
        ) -> Result<Operation, PantheonError> {
            let id = id.into();
            if id.is_empty() {
                return Err(operation_err(
                    "OPERATION_ID",
                    "operation id cannot be empty".into(),
                ));
            }
            let operation_type = operation_type.into();
            if operation_type.is_empty() {
                return Err(operation_err(
                    "OPERATION_TYPE",
                    "operation type cannot be empty".into(),
                ));
            }
            let state_json = serde_json::to_string(&state)
                .map_err(|e| operation_err("OPERATION_SER", e.to_string()))?;
            let ts = now_ms();
            let conn = self
                .conn
                .lock()
                .map_err(|e| operation_err("OPERATION_LOCK", e.to_string()))?;
            conn.execute(
                "INSERT INTO operations (id, operation_type, version, status, state_json, created_ms, updated_ms)
                 VALUES (?1, ?2, 0, 'ready', ?3, ?4, ?4)",
                params![id, operation_type, state_json, ts],
            )
            .map_err(|e| operation_err("OPERATION_CREATE", e.to_string()))?;
            drop(conn);
            self.get(&id)?.ok_or_else(|| {
                operation_err("OPERATION_CREATE", "created operation disappeared".into())
            })
        }

        pub fn get(&self, id: &str) -> Result<Option<Operation>, PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| operation_err("OPERATION_LOCK", e.to_string()))?;
            let row = conn
                .query_row(
                    "SELECT id, operation_type, version, status, state_json FROM operations WHERE id=?1",
                    params![id],
                    |r| {
                        let status: String = r.get(3)?;
                        let state: String = r.get(4)?;
                        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?, status, state))
                    },
                )
                .optional()
                .map_err(|e| operation_err("OPERATION_GET", e.to_string()))?;
            row.map(decode_row).transpose()
        }

        pub fn list(
            &self,
            status: Option<OperationStatus>,
        ) -> Result<Vec<Operation>, PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| operation_err("OPERATION_LOCK", e.to_string()))?;
            let mut out = Vec::new();
            if let Some(status) = status {
                let mut stmt = conn
                    .prepare("SELECT id, operation_type, version, status, state_json FROM operations WHERE status=?1 ORDER BY updated_ms, id")
                    .map_err(|e| operation_err("OPERATION_LIST", e.to_string()))?;
                let rows = stmt
                    .query_map(params![status.as_str()], |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, i64>(2)?,
                            r.get::<_, String>(3)?,
                            r.get::<_, String>(4)?,
                        ))
                    })
                    .map_err(|e| operation_err("OPERATION_LIST", e.to_string()))?;
                for row in rows {
                    out.push(
                        decode_row(
                            row.map_err(|e| operation_err("OPERATION_LIST", e.to_string()))?,
                        )
                        .map_err(|e| operation_err("OPERATION_LIST", e.to_string()))?,
                    );
                }
            } else {
                let mut stmt = conn
                    .prepare("SELECT id, operation_type, version, status, state_json FROM operations ORDER BY updated_ms, id")
                    .map_err(|e| operation_err("OPERATION_LIST", e.to_string()))?;
                let rows = stmt
                    .query_map([], |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, i64>(2)?,
                            r.get::<_, String>(3)?,
                            r.get::<_, String>(4)?,
                        ))
                    })
                    .map_err(|e| operation_err("OPERATION_LIST", e.to_string()))?;
                for row in rows {
                    out.push(
                        decode_row(
                            row.map_err(|e| operation_err("OPERATION_LIST", e.to_string()))?,
                        )
                        .map_err(|e| operation_err("OPERATION_LIST", e.to_string()))?,
                    );
                }
            }
            Ok(out)
        }

        /// Atomically transition an operation using its version as a CAS token.
        pub fn transition(
            &self,
            id: &str,
            expected_version: u64,
            next: OperationStatus,
            state: Value,
        ) -> Result<Operation, PantheonError> {
            let state_json = serde_json::to_string(&state)
                .map_err(|e| operation_err("OPERATION_SER", e.to_string()))?;
            let conn = self
                .conn
                .lock()
                .map_err(|e| operation_err("OPERATION_LOCK", e.to_string()))?;
            let current: Option<(i64, String)> = conn
                .query_row(
                    "SELECT version, status FROM operations WHERE id=?1",
                    params![id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
                .map_err(|e| operation_err("OPERATION_CAS", e.to_string()))?;
            let Some((actual, status)) = current else {
                return Err(operation_err(
                    "OPERATION_NOT_FOUND",
                    format!("operation {id} not found"),
                ));
            };
            let current = OperationStatus::from_str(&status)?;
            if actual as u64 != expected_version || !current.can_transition_to(next) {
                return Err(operation_err(
                    "OPERATION_CONFLICT",
                    format!("operation {id} is version {actual} / {status}; expected version {expected_version} and transition to {}", next.as_str()),
                ));
            }
            let changed = conn
                .execute(
                    "UPDATE operations SET version=version+1, status=?2, state_json=?3, updated_ms=?4
                     WHERE id=?1 AND version=?5",
                    params![
                        id,
                        next.as_str(),
                        state_json,
                        now_ms(),
                        expected_version as i64
                    ],
                )
                .map_err(|e| operation_err("OPERATION_CAS", e.to_string()))?;
            if changed != 1 {
                return Err(operation_err(
                    "OPERATION_CONFLICT",
                    format!("operation {id} changed concurrently"),
                ));
            }
            drop(conn);
            self.get(id)?.ok_or_else(|| {
                operation_err("OPERATION_GET", "updated operation disappeared".into())
            })
        }

        pub fn complete(
            &self,
            id: &str,
            expected_version: u64,
            state: Value,
        ) -> Result<Operation, PantheonError> {
            self.transition(id, expected_version, OperationStatus::Completed, state)
        }

        pub fn fail(
            &self,
            id: &str,
            expected_version: u64,
            state: Value,
        ) -> Result<Operation, PantheonError> {
            self.transition(id, expected_version, OperationStatus::Failed, state)
        }

        /// Request cancellation.  The two-step canceling → canceled transition is
        /// intentional: the caller can persist cancellation intent, terminate the
        /// process group, and only then settle the operation.
        pub fn request_cancel(
            &self,
            id: &str,
            expected_version: u64,
            state: Value,
        ) -> Result<Operation, PantheonError> {
            self.transition(id, expected_version, OperationStatus::Canceling, state)
        }

        pub fn cancel(
            &self,
            id: &str,
            expected_version: u64,
            state: Value,
        ) -> Result<Operation, PantheonError> {
            self.transition(id, expected_version, OperationStatus::Canceled, state)
        }
    }

    fn decode_row(row: (String, String, i64, String, String)) -> Result<Operation, PantheonError> {
        let state = serde_json::from_str(&row.4)
            .map_err(|e| operation_err("OPERATION_JSON", e.to_string()))?;
        Ok(Operation {
            id: row.0,
            operation_type: row.1,
            version: row.2 as u64,
            status: OperationStatus::from_str(&row.3)?,
            state,
        })
    }
}

pub mod claims {
    //! Durable occurrence claims (scheduler idempotency, §21).
    //!
    //! A fired job must not run twice even after a crash, so occurrence keys
    //! claimed by the scheduler live in storage, not just in process memory.
    //! First claim wins: `claim` is an INSERT OR IGNORE, so a recovered process
    //! replaying the same occurrence gets `false` and does not start a second
    //! run.
    //!
    //! Claim unification: this store and [`Ledger::claim`] share ONE table - the
    //! ledger's `claims` table - when opened on the same database file. A key
    //! claimed through either API is visible to the other, so exactly-once
    //! semantics no longer depend on which call site claimed first. Older
    //! `ClaimStore` databases used a separate `occurrence_claims` table; its rows
    //! are migrated into `claims` on open and the legacy table is dropped.

    use pantheon_api::error::{Layer, PantheonError};
    use pantheon_api::logging::now_ms;
    use rusqlite::{params, Connection, OptionalExtension};
    use std::path::Path;
    use std::sync::Mutex;

    /// The canonical idempotency-claims table. Column names match the ledger's
    /// `claims` table exactly so a `ClaimStore` and a `Ledger` opened on the same
    /// file read and write the same rows.
    const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS claims (
      key TEXT PRIMARY KEY,
      ts_ms INTEGER NOT NULL
    );";

    /// Durable twin of the tick driver's in-memory queue: one row per job id
    /// that owes a queued fire. Set semantics (PRIMARY KEY on job_id) mirror
    /// the driver's `HashSet` - re-queueing while a fire is already owed just
    /// refreshes the timestamp. Rows are deleted when the drain is taken, on
    /// abandon, and on claim failure; a row left behind by a crash is
    /// re-driven by the next process at `tick_job` entry.
    const DRAIN_QUEUE_SCHEMA: &str = "CREATE TABLE IF NOT EXISTS drain_queue (
      job_id TEXT PRIMARY KEY,
      queued_ms INTEGER NOT NULL
    );";

    /// SQLite-persisted occurrence claims.
    ///
    /// One row per claimed occurrence key. `claim` is idempotent and atomic:
    /// concurrent replicas racing on the same key agree on exactly one winner.
    #[derive(Debug)]
    pub struct ClaimStore {
        conn: Mutex<Connection>,
    }

    fn err(code: &str, cause: String) -> PantheonError {
        PantheonError::new(
            code,
            Layer::Storage,
            false,
            cause,
            "check the storage path permissions and disk space",
            "",
        )
    }

    /// One-time migration for databases created before claim unification, when
    /// `ClaimStore` kept its own `occurrence_claims` table. Rows move into the
    /// shared `claims` table (INSERT OR IGNORE keeps pre-existing canonical rows)
    /// and the legacy table is dropped. Databases without the legacy table take
    /// the early exit.
    fn migrate_occurrence_claims(conn: &Connection) -> Result<(), PantheonError> {
        let legacy: Option<String> = conn
            .query_row(
                "SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'occurrence_claims'",
                [],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| err("CLAIM_MIGRATE", e.to_string()))?;
        if legacy.is_none() {
            return Ok(());
        }
        conn.execute(
            "INSERT OR IGNORE INTO claims (key, ts_ms) SELECT key, claimed_ms FROM occurrence_claims",
            [],
        )
        .map_err(|e| err("CLAIM_MIGRATE", e.to_string()))?;
        conn.execute("DROP TABLE occurrence_claims", [])
            .map_err(|e| err("CLAIM_MIGRATE", e.to_string()))?;
        Ok(())
    }

    impl ClaimStore {
        pub fn open(path: &Path) -> Result<Self, PantheonError> {
            if let Some(parent) = path.parent() {
                if !parent.as_os_str().is_empty() {
                    std::fs::create_dir_all(parent)
                        .map_err(|e| err("CLAIM_MKDIR", e.to_string()))?;
                }
            }
            let conn = Connection::open(path).map_err(|e| err("CLAIM_OPEN", e.to_string()))?;
            crate::configure_durability(&conn, "CLAIM")?;
            // Schema + migration under the state-dir init lock, like the
            // ledger: two processes opening claims.db together must not race
            // the occurrence-claims migration.
            let _init = path
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .map(crate::InitLock::acquire)
                .transpose()?;
            conn.execute_batch(SCHEMA)
                .map_err(|e| err("CLAIM_SCHEMA", e.to_string()))?;
            conn.execute_batch(DRAIN_QUEUE_SCHEMA)
                .map_err(|e| err("CLAIM_SCHEMA", e.to_string()))?;
            migrate_occurrence_claims(&conn)?;
            drop(_init);
            Ok(Self {
                conn: Mutex::new(conn),
            })
        }

        pub fn open_in_memory() -> Result<Self, PantheonError> {
            let conn =
                Connection::open_in_memory().map_err(|e| err("CLAIM_OPEN", e.to_string()))?;
            crate::configure_durability(&conn, "CLAIM")?;
            conn.execute_batch(SCHEMA)
                .map_err(|e| err("CLAIM_SCHEMA", e.to_string()))?;
            conn.execute_batch(DRAIN_QUEUE_SCHEMA)
                .map_err(|e| err("CLAIM_SCHEMA", e.to_string()))?;
            migrate_occurrence_claims(&conn)?;
            Ok(Self {
                conn: Mutex::new(conn),
            })
        }

        /// Claim an occurrence. `true` means this call won the claim and the run
        /// should start; `false` means the key was already claimed (a replay)
        /// and no second run may start.
        ///
        /// Shares the ledger's `claims` table: a key claimed here is also claimed
        /// as far as `Ledger::claim` is concerned, and vice versa, whenever
        /// both stores are opened on the same database file.
        pub fn claim(&self, key: &str) -> Result<bool, PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("CLAIM_LOCK", e.to_string()))?;
            let inserted = conn
                .execute(
                    "INSERT OR IGNORE INTO claims (key, ts_ms) VALUES (?1, ?2)",
                    params![key, now_ms()],
                )
                .map_err(|e| err("CLAIM_INSERT", e.to_string()))?;
            Ok(inserted == 1)
        }

        /// Release a claim after its run ends. `true` means a claim existed and
        /// was removed; `false` means there was nothing to release.
        pub fn release(&self, key: &str) -> Result<bool, PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("CLAIM_LOCK", e.to_string()))?;
            let removed = conn
                .execute("DELETE FROM claims WHERE key = ?1", params![key])
                .map_err(|e| err("CLAIM_DELETE", e.to_string()))?;
            Ok(removed == 1)
        }

        pub fn is_claimed(&self, key: &str) -> Result<bool, PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("CLAIM_LOCK", e.to_string()))?;
            conn.query_row("SELECT 1 FROM claims WHERE key = ?1", params![key], |_| {
                Ok(())
            })
            .optional()
            .map(|row| row.is_some())
            .map_err(|e| err("CLAIM_QUERY", e.to_string()))
        }

        pub fn len(&self) -> Result<usize, PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("CLAIM_LOCK", e.to_string()))?;
            conn.query_row("SELECT COUNT(*) FROM claims", [], |r| {
                let n: i64 = r.get(0)?;
                Ok(n as usize)
            })
            .map_err(|e| err("CLAIM_QUERY", e.to_string()))
        }

        pub fn is_empty(&self) -> Result<bool, PantheonError> {
            Ok(self.len()? == 0)
        }

        /// Forget claims older than `cutoff_ms` (retention policy).
        ///
        /// Occurrence keys are never released when a run finishes - a late
        /// redelivery must still collapse onto the run it already fired - so the
        /// table only grows. Retention prunes keys nobody can fire again: an
        /// occurrence older than the window is indistinguishable from a new one
        /// for replay purposes, exactly the bounded trade-off the gateway dedup
        /// window makes. Set the window comfortably above the longest redelivery
        /// backlog a sender can replay.
        pub fn prune_before(&self, cutoff_ms: i64) -> Result<usize, PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("CLAIM_LOCK", e.to_string()))?;
            let pruned = conn
                .execute("DELETE FROM claims WHERE ts_ms < ?1", params![cutoff_ms])
                .map_err(|e| err("CLAIM_DELETE", e.to_string()))?;
            Ok(pruned)
        }

        /// All currently claimed keys, sorted. Used to rebuild the in-memory
        /// ledger of a recovered process.
        pub fn names(&self) -> Result<Vec<String>, PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("CLAIM_LOCK", e.to_string()))?;
            let mut stmt = conn
                .prepare("SELECT key FROM claims ORDER BY key")
                .map_err(|e| err("CLAIM_QUERY", e.to_string()))?;
            let rows = stmt
                .query_map([], |r| r.get::<_, String>(0))
                .map_err(|e| err("CLAIM_QUERY", e.to_string()))?;
            let mut keys = Vec::new();
            for row in rows {
                keys.push(row.map_err(|e| err("CLAIM_QUERY", e.to_string()))?);
            }
            Ok(keys)
        }

        /// Record that `job_id` owes one queued fire. Idempotent: re-queueing
        /// while a fire is already owed just refreshes the timestamp.
        pub fn enqueue_drain(&self, job_id: &str) -> Result<(), PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("CLAIM_LOCK", e.to_string()))?;
            conn.execute(
                "INSERT OR REPLACE INTO drain_queue (job_id, queued_ms) VALUES (?1, ?2)",
                params![job_id, now_ms()],
            )
            .map_err(|e| err("CLAIM_DRAIN_INSERT", e.to_string()))?;
            Ok(())
        }

        /// Drop the owed fire for `job_id`, if any. Returns true when a row
        /// was removed.
        pub fn dequeue_drain(&self, job_id: &str) -> Result<bool, PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("CLAIM_LOCK", e.to_string()))?;
            let removed = conn
                .execute("DELETE FROM drain_queue WHERE job_id = ?1", params![job_id])
                .map_err(|e| err("CLAIM_DRAIN_DELETE", e.to_string()))?;
            Ok(removed == 1)
        }

        /// Atomically take `job_id`'s owed fire, if any: the SELECT and the
        /// DELETE run in one IMMEDIATE transaction, so two recovering
        /// processes (or a racing tick) agree on exactly one owner.
        ///
        /// Take-before-complete trade-off: the row is gone once taken, so a
        /// crash between the take and the drain firing loses the owed run.
        /// The alternative - deleting only after the drain completes - would
        /// re-fire a drain whose pre-crash run may already have executed the
        /// job, risking a duplicate run. Under-fire is the safer failure.
        pub fn take_pending_drain(&self, job_id: &str) -> Result<bool, PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("CLAIM_LOCK", e.to_string()))?;
            conn.execute_batch("BEGIN IMMEDIATE")
                .map_err(|e| err("CLAIM_DRAIN_TXN", e.to_string()))?;
            let taken: Result<bool, PantheonError> = (|| {
                let owed: bool = conn
                    .query_row(
                        "SELECT 1 FROM drain_queue WHERE job_id = ?1",
                        params![job_id],
                        |_| Ok(()),
                    )
                    .optional()
                    .map_err(|e| err("CLAIM_DRAIN_QUERY", e.to_string()))?
                    .is_some();
                if owed {
                    conn.execute("DELETE FROM drain_queue WHERE job_id = ?1", params![job_id])
                        .map_err(|e| err("CLAIM_DRAIN_DELETE", e.to_string()))?;
                }
                Ok(owed)
            })();
            match taken {
                Ok(owed) => {
                    conn.execute_batch("COMMIT")
                        .map_err(|e| err("CLAIM_DRAIN_TXN", e.to_string()))?;
                    Ok(owed)
                }
                Err(e) => {
                    let _ = conn.execute_batch("ROLLBACK");
                    Err(e)
                }
            }
        }
    }

    #[cfg(test)]
    mod drain_queue_tests {
        use super::*;

        #[test]
        fn enqueue_dequeue_round_trip() {
            let store = ClaimStore::open_in_memory().unwrap();
            assert!(!store.dequeue_drain("job-a").unwrap());
            store.enqueue_drain("job-a").unwrap();
            assert!(store.dequeue_drain("job-a").unwrap());
            assert!(!store.dequeue_drain("job-a").unwrap());
        }

        #[test]
        fn enqueue_is_idempotent() {
            let store = ClaimStore::open_in_memory().unwrap();
            store.enqueue_drain("job-a").unwrap();
            store.enqueue_drain("job-a").unwrap();
            // Still exactly one owed fire: one take consumes it.
            assert!(store.take_pending_drain("job-a").unwrap());
            assert!(!store.take_pending_drain("job-a").unwrap());
        }

        #[test]
        fn take_is_atomic_first_taker_wins() {
            let store = ClaimStore::open_in_memory().unwrap();
            store.enqueue_drain("job-a").unwrap();
            assert!(store.take_pending_drain("job-a").unwrap());
            // Second take (a racing recovery) finds nothing.
            assert!(!store.take_pending_drain("job-a").unwrap());
        }

        #[test]
        fn take_on_empty_is_false() {
            let store = ClaimStore::open_in_memory().unwrap();
            assert!(!store.take_pending_drain("nope").unwrap());
        }

        #[test]
        fn drain_rows_are_per_job() {
            let store = ClaimStore::open_in_memory().unwrap();
            store.enqueue_drain("job-a").unwrap();
            store.enqueue_drain("job-b").unwrap();
            assert!(store.take_pending_drain("job-a").unwrap());
            assert!(store.take_pending_drain("job-b").unwrap());
        }
    }
}

pub mod leases {
    //! CAS run leases.
    //!
    //! Leases are deliberately separate from process liveness.  A supervisor
    //! owns a lease while it is doing work, renews it from its activity loop, and
    //! must stop mutating the run as soon as the lease can no longer be renewed.
    //! This makes recovery safe even when a process is paused, partitioned, or
    //! has lost its network connection.

    use pantheon_api::error::{Layer, PantheonError};
    use pantheon_api::logging::now_ms;
    use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
    use serde::{Deserialize, Serialize};
    use std::path::Path;
    use std::sync::Mutex;

    /// A lease as observed by a worker.
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct RunLease {
        pub run_id: String,
        #[serde(rename = "leaseId")]
        pub lease_id: String,
        #[serde(rename = "leaseUntil")]
        pub lease_until_ms: i64,
        #[serde(rename = "heartbeatMs")]
        pub heartbeat_ms: i64,
        /// Monotonic owner epoch: bumped on every acquisition/takeover
        /// in the same transaction as the lease write, so a holder from
        /// before the bump can be recognised as stale. 0 = never leased.
        #[serde(rename = "ownerEpoch")]
        pub owner_epoch: i64,
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct LostLeaseError {
        pub run_id: String,
        pub lease_id: String,
        pub lease_until_ms: Option<i64>,
    }

    impl LostLeaseError {
        pub fn new(run_id: impl Into<String>, lease_id: impl Into<String>) -> Self {
            Self {
                run_id: run_id.into(),
                lease_id: lease_id.into(),
                lease_until_ms: None,
            }
        }
    }

    impl std::fmt::Display for LostLeaseError {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "lost lease {} for run {}", self.lease_id, self.run_id)
        }
    }
    impl std::error::Error for LostLeaseError {}

    fn err(code: &str, cause: String) -> PantheonError {
        PantheonError::new(
            code,
            Layer::Storage,
            false,
            cause,
            "check the run lease database and retry",
            "",
        )
    }

    /// SQLite-backed lease store.  The conditional UPDATE is the CAS primitive:
    /// renewal only succeeds for the exact lease owner and only before expiry.
    pub struct RunLeaseStore {
        conn: Mutex<Connection>,
    }

    impl RunLeaseStore {
        pub fn open(path: &Path) -> Result<Self, PantheonError> {
            if let Some(parent) = path.parent() {
                if !parent.as_os_str().is_empty() {
                    std::fs::create_dir_all(parent)
                        .map_err(|e| err("LEASE_MKDIR", e.to_string()))?;
                }
            }
            let conn = Connection::open(path).map_err(|e| err("LEASE_OPEN", e.to_string()))?;
            Self::from_connection(conn)
        }

        pub fn open_in_memory() -> Result<Self, PantheonError> {
            Self::from_connection(
                Connection::open_in_memory().map_err(|e| err("LEASE_OPEN", e.to_string()))?,
            )
        }

        fn from_connection(conn: Connection) -> Result<Self, PantheonError> {
            crate::configure_durability(&conn, "LEASE")?;
            conn.execute_batch(
                "CREATE TABLE IF NOT EXISTS run_leases (
                   run_id TEXT PRIMARY KEY,
                   lease_id TEXT NOT NULL,
                   lease_until_ms INTEGER NOT NULL,
                   heartbeat_ms INTEGER NOT NULL,
                   owner_epoch INTEGER NOT NULL DEFAULT 0
                 );",
            )
            .map_err(|e| err("LEASE_SCHEMA", e.to_string()))?;
            crate::add_column_once(
                &conn,
                "ALTER TABLE run_leases ADD COLUMN owner_epoch INTEGER NOT NULL DEFAULT 0",
            )
            .map_err(|e| err("LEASE_SCHEMA", e.to_string()))?;
            Ok(Self {
                conn: Mutex::new(conn),
            })
        }

        /// Acquire a lease, or take over an expired lease.  Returns the lease
        /// only when this caller won the CAS. Every win bumps `owner_epoch`
        /// in the same transaction as the lease write: a first acquisition
        /// is epoch 1, a takeover (or a re-acquire by the same owner) is
        /// the previous epoch + 1, so any holder of the old epoch is stale.
        pub fn acquire(
            &self,
            run_id: &str,
            lease_id: &str,
            lease_ttl_ms: i64,
        ) -> Result<Option<RunLease>, PantheonError> {
            if run_id.is_empty() || lease_id.is_empty() || lease_ttl_ms <= 0 {
                return Err(err(
                    "LEASE_INVALID",
                    "run, lease, and positive TTL are required".into(),
                ));
            }
            let now = now_ms();
            let until = now.saturating_add(lease_ttl_ms);
            let mut conn = self
                .conn
                .lock()
                .map_err(|e| err("LEASE_LOCK", e.to_string()))?;
            // BEGIN IMMEDIATE is the cross-connection CAS boundary. A plain
            // SELECT followed by an upsert lets two supervisors both observe an
            // absent/expired row and both believe they won.
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|e| err("LEASE_ACQUIRE", e.to_string()))?;
            let current: Option<(String, i64, i64)> = tx
                .query_row(
                    "SELECT lease_id, lease_until_ms, owner_epoch FROM run_leases WHERE run_id=?1",
                    params![run_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()
                .map_err(|e| err("LEASE_READ", e.to_string()))?;
            let won = match &current {
                None => true,
                Some((owner, expiry, _)) => owner == lease_id || *expiry <= now,
            };
            if !won {
                tx.rollback()
                    .map_err(|e| err("LEASE_ACQUIRE", e.to_string()))?;
                return Ok(None);
            }
            let owner_epoch = current.map(|(_, _, epoch)| epoch + 1).unwrap_or(1);
            tx.execute(
                "INSERT INTO run_leases (run_id, lease_id, lease_until_ms, heartbeat_ms, owner_epoch)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(run_id) DO UPDATE SET lease_id=excluded.lease_id,
                   lease_until_ms=excluded.lease_until_ms, heartbeat_ms=excluded.heartbeat_ms,
                   owner_epoch=excluded.owner_epoch",
                params![run_id, lease_id, until, now, owner_epoch],
            )
            .map_err(|e| err("LEASE_ACQUIRE", e.to_string()))?;
            tx.commit()
                .map_err(|e| err("LEASE_ACQUIRE", e.to_string()))?;
            Ok(Some(RunLease {
                run_id: run_id.to_string(),
                lease_id: lease_id.to_string(),
                lease_until_ms: until,
                heartbeat_ms: now,
                owner_epoch,
            }))
        }

        /// Heartbeat / renew. A failed renewal means the caller must abandon the
        /// run; it must not continue executing tools under a stale ownership
        /// assumption. Renewal never bumps the epoch: only an acquisition
        /// or takeover does, so a healthy holder keeps its epoch.
        pub fn renew(
            &self,
            run_id: &str,
            lease_id: &str,
            lease_ttl_ms: i64,
        ) -> Result<RunLease, PantheonError> {
            if lease_ttl_ms <= 0 {
                return Err(err("LEASE_INVALID", "positive TTL is required".into()));
            }
            let now = now_ms();
            let until = now.saturating_add(lease_ttl_ms);
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("LEASE_LOCK", e.to_string()))?;
            let changed = conn
                .execute(
                    "UPDATE run_leases SET lease_until_ms=?3, heartbeat_ms=?4
                     WHERE run_id=?1 AND lease_id=?2 AND lease_until_ms > ?4",
                    params![run_id, lease_id, until, now],
                )
                .map_err(|e| err("LEASE_RENEW", e.to_string()))?;
            if changed != 1 {
                let current: Option<i64> = conn
                    .query_row(
                        "SELECT lease_until_ms FROM run_leases WHERE run_id=?1",
                        params![run_id],
                        |r| r.get(0),
                    )
                    .optional()
                    .map_err(|e| err("LEASE_READ", e.to_string()))?;
                let cause = match current {
                    Some(until) => format!(
                        "run {run_id} lease {lease_id} is no longer owned; current expiry is {until}"
                    ),
                    None => format!("run {run_id} lease {lease_id} is no longer present"),
                };
                return Err(PantheonError::new(
                    "LOST_LEASE",
                    Layer::Runtime,
                    true,
                    cause,
                    "stop work and reacquire the run lease",
                    "",
                ));
            }
            let owner_epoch: i64 = conn
                .query_row(
                    "SELECT owner_epoch FROM run_leases WHERE run_id=?1",
                    params![run_id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|e| err("LEASE_READ", e.to_string()))?
                .unwrap_or(0);
            Ok(RunLease {
                run_id: run_id.into(),
                lease_id: lease_id.into(),
                lease_until_ms: until,
                heartbeat_ms: now,
                owner_epoch,
            })
        }

        /// Release only the caller's lease. Releasing someone else's lease is a
        /// no-op, which makes cleanup safe after a lease handoff. The row is
        /// expired in place rather than deleted, so its owner epoch survives
        /// the release: a later epoch check can still tell a holder of the
        /// old epoch it is stale. `list_active` and liveness checks only
        /// look at unexpired rows, so the retained row frees the run.
        pub fn release(&self, run_id: &str, lease_id: &str) -> Result<bool, PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("LEASE_LOCK", e.to_string()))?;
            let n = conn
                .execute(
                    "UPDATE run_leases SET lease_until_ms=0 WHERE run_id=?1 AND lease_id=?2 AND lease_until_ms > 0",
                    params![run_id, lease_id],
                )
                .map_err(|e| err("LEASE_RELEASE", e.to_string()))?;
            Ok(n == 1)
        }

        /// The owner epoch recorded for `run_id`, or `None` when the run
        /// was never leased. Survives release: see [`RunLeaseStore::release`].
        pub fn owner_epoch(&self, run_id: &str) -> Result<Option<i64>, PantheonError> {
            Ok(self.get(run_id)?.map(|lease| lease.owner_epoch))
        }

        pub fn get(&self, run_id: &str) -> Result<Option<RunLease>, PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("LEASE_LOCK", e.to_string()))?;
            conn.query_row(
                "SELECT run_id, lease_id, lease_until_ms, heartbeat_ms, owner_epoch FROM run_leases WHERE run_id=?1",
                params![run_id],
                |r| {
                    Ok(RunLease {
                        run_id: r.get(0)?,
                        lease_id: r.get(1)?,
                        lease_until_ms: r.get(2)?,
                        heartbeat_ms: r.get(3)?,
                        owner_epoch: r.get(4)?,
                    })
                },
            )
            .optional()
            .map_err(|e| err("LEASE_READ", e.to_string()))
        }

        /// Check ownership without mutating the lease.
        pub fn assert_owned(
            &self,
            run_id: &str,
            lease_id: &str,
        ) -> Result<RunLease, LostLeaseError> {
            let lease = self
                .get(run_id)
                .ok()
                .flatten()
                .ok_or_else(|| LostLeaseError::new(run_id, lease_id))?;
            if lease.lease_id != lease_id || lease.lease_until_ms <= now_ms() {
                return Err(LostLeaseError {
                    lease_until_ms: Some(lease.lease_until_ms),
                    ..LostLeaseError::new(run_id, lease_id)
                });
            }
            Ok(lease)
        }

        /// Every unexpired lease. Used by destructive maintenance (reset) to
        /// refuse deleting state under a live session.
        pub fn list_active(&self) -> Result<Vec<RunLease>, PantheonError> {
            let conn = self
                .conn
                .lock()
                .map_err(|e| err("LEASE_LOCK", e.to_string()))?;
            let mut stmt = conn
                .prepare(
                    "SELECT run_id, lease_id, lease_until_ms, heartbeat_ms, owner_epoch
                     FROM run_leases WHERE lease_until_ms > ?1",
                )
                .map_err(|e| err("LEASE_LIST", e.to_string()))?;
            let rows = stmt
                .query_map(params![now_ms()], |r| {
                    Ok(RunLease {
                        run_id: r.get(0)?,
                        lease_id: r.get(1)?,
                        lease_until_ms: r.get(2)?,
                        heartbeat_ms: r.get(3)?,
                        owner_epoch: r.get(4)?,
                    })
                })
                .map_err(|e| err("LEASE_LIST", e.to_string()))?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r.map_err(|e| err("LEASE_LIST", e.to_string()))?);
            }
            Ok(out)
        }
    }
}

#[cfg(test)]
mod writer_tests {
    use super::ledger::{run_id_of, Ledger};
    use pantheon_api::events::Event;

    fn started(run: &str) -> Event {
        Event::RunStarted {
            run_id: run.to_string(),
        }
    }

    #[test]
    fn a_claimed_run_rejects_a_foreign_token() {
        let l = Ledger::open_in_memory().unwrap();
        l.append(&started("r1")).unwrap();
        l.claim_writer("r1", "mine", std::process::id() as i64, 60_000, 1)
            .unwrap();
        // the holder can append
        l.append_fenced(&started("r1"), "mine", 1).unwrap();
        // a superseded attempt cannot
        let err = l.append_fenced(&started("r1"), "stale", 1).unwrap_err();
        assert_eq!(err.code, "LEDGER_STALE_WRITER");
        // an unfenced writer (cancel/maintenance path) is still allowed
        l.append(&started("r1")).unwrap();
    }

    #[test]
    fn a_fenced_append_rejects_a_stale_owner_epoch() {
        let l = Ledger::open_in_memory().unwrap();
        l.append(&started("r1")).unwrap();
        l.claim_writer("r1", "mine", std::process::id() as i64, 60_000, 1)
            .unwrap();
        // the epoch the claim was taken under appends fine
        l.append_fenced(&started("r1"), "mine", 1).unwrap();
        // a takeover bumps the epoch; the old epoch is refused loudly
        // even though the token still matches
        l.claim_writer("r1", "mine", std::process::id() as i64, 60_000, 2)
            .unwrap();
        let err = l.append_fenced(&started("r1"), "mine", 1).unwrap_err();
        assert_eq!(err.code, "LEDGER_STALE_EPOCH", "{}", err.cause);
        assert!(err.cause.contains('2'), "{}", err.cause);
        l.append_fenced(&started("r1"), "mine", 2).unwrap();
        assert_eq!(l.owner_epoch("r1").unwrap(), Some(2));
    }

    #[test]
    fn a_live_foreign_claim_is_refused_and_names_the_holder() {
        let l = Ledger::open_in_memory().unwrap();
        let pid = std::process::id() as i64;
        l.claim_writer("r2", "first", pid, 60_000, 1).unwrap();
        let err = l.claim_writer("r2", "second", pid, 60_000, 1).unwrap_err();
        assert_eq!(err.code, "LEDGER_WRITER_BUSY");
        assert!(err.cause.contains(&pid.to_string()), "{}", err.cause);
    }

    #[test]
    fn a_stale_or_dead_claim_is_taken_over() {
        let l = Ledger::open_in_memory().unwrap();
        // dead pid: takeover immediately
        l.claim_writer("r3", "dead", 999_999, 60_000, 1).unwrap();
        l.claim_writer("r3", "next", std::process::id() as i64, 60_000, 2)
            .unwrap();
        assert_eq!(l.writer_claim("r3").unwrap().token, "next");
        assert_eq!(l.writer_claim("r3").unwrap().owner_epoch, 2);
        // a fresh claim older than the stale window: takeover too
        l.claim_writer("r4", "old", std::process::id() as i64, 60_000, 1)
            .unwrap();
        l.claim_writer("r4", "new", std::process::id() as i64, 0, 2)
            .unwrap();
        assert_eq!(l.writer_claim("r4").unwrap().token, "new");
    }

    #[test]
    fn release_is_owner_only() {
        let l = Ledger::open_in_memory().unwrap();
        let pid = std::process::id() as i64;
        l.claim_writer("r5", "owner", pid, 60_000, 1).unwrap();
        l.release_writer("r5", "someone-else").unwrap();
        assert_eq!(l.writer_claim("r5").unwrap().token, "owner");
        l.release_writer("r5", "owner").unwrap();
        assert!(l.writer_claim("r5").is_none());
    }

    #[test]
    fn run_id_extraction_still_matches_the_claim_key() {
        let ev = started("run_1");
        assert_eq!(run_id_of(&ev), "run_1");
    }
}

#[cfg(test)]
mod lease_epoch_tests {
    use super::leases::RunLeaseStore;

    #[test]
    fn acquire_bumps_the_epoch_and_takeover_bumps_it_again() {
        let store = RunLeaseStore::open_in_memory().unwrap();
        let first = store.acquire("r1", "lease-a", 60_000).unwrap().unwrap();
        assert_eq!(first.owner_epoch, 1);
        // same owner re-acquiring also bumps: the old epoch is stale
        let again = store.acquire("r1", "lease-a", 60_000).unwrap().unwrap();
        assert_eq!(again.owner_epoch, 2);
        // renew keeps the epoch: a healthy holder is not fenced out
        let renewed = store.renew("r1", "lease-a", 60_000).unwrap();
        assert_eq!(renewed.owner_epoch, 2);
        // a different owner cannot take a live lease
        assert!(store.acquire("r1", "lease-b", 60_000).unwrap().is_none());
        assert_eq!(store.owner_epoch("r1").unwrap(), Some(2));
        // release keeps the epoch row so a later check still sees it,
        // and the next acquisition bumps from it
        assert!(store.release("r1", "lease-a").unwrap());
        assert_eq!(store.owner_epoch("r1").unwrap(), Some(2));
        let taken = store.acquire("r1", "lease-b", 60_000).unwrap().unwrap();
        assert_eq!(taken.owner_epoch, 3);
        assert_eq!(store.owner_epoch("r1").unwrap(), Some(3));
        assert_eq!(store.owner_epoch("never-leased").unwrap(), None);
    }

    #[test]
    fn an_expired_lease_is_taken_over_with_a_bumped_epoch() {
        let store = RunLeaseStore::open_in_memory().unwrap();
        let first = store.acquire("r2", "lease-a", 1).unwrap().unwrap();
        assert_eq!(first.owner_epoch, 1);
        std::thread::sleep(std::time::Duration::from_millis(5));
        let taken = store.acquire("r2", "lease-b", 60_000).unwrap().unwrap();
        assert_eq!(taken.owner_epoch, 2);
    }
}

#[cfg(test)]
mod attempt_tests {
    use super::ledger::{ImageGeneration, Ledger, ModelAttempt};

    #[test]
    fn image_generations_round_trip_with_cost_and_frames() {
        let ledger = Ledger::open_in_memory().expect("ledger");
        ledger
            .record_image_generation(&ImageGeneration {
                run_id: "run-img".into(),
                provider: "fal".into(),
                backend: "fal".into(),
                model: "fal-ai/flux/schnell".into(),
                images: 2,
                ok: true,
                cost_usd: Some(0.012),
                duration_ms: 4200,
                code: None,
            })
            .unwrap();
        ledger
            .record_image_generation(&ImageGeneration {
                run_id: "run-img".into(),
                provider: "fal".into(),
                backend: "fal".into(),
                model: "fal-ai/flux/schnell".into(),
                images: 0,
                ok: false,
                cost_usd: None,
                duration_ms: 900,
                code: Some("IMAGE_HTTP_500".into()),
            })
            .unwrap();
        let rows = ledger.image_generations("run-img").unwrap();
        assert_eq!(rows.len(), 2);
        assert!(rows[0].ok);
        assert_eq!(rows[0].images, 2);
        assert_eq!(rows[0].cost_usd, Some(0.012));
        assert_eq!(rows[1].code.as_deref(), Some("IMAGE_HTTP_500"));
        let (images, cost) = ledger.image_spend("run-img").unwrap();
        assert_eq!(images, 2, "only successful frames count");
        assert!((cost - 0.012).abs() < 1e-9);
        assert!(ledger.image_generations("nope").unwrap().is_empty());
    }

    #[test]
    fn attempts_round_trip_in_order_with_outcomes() {
        let l = Ledger::open_in_memory().unwrap();
        for (ok, code, ms) in [
            (false, Some("PROVIDER_TIMEOUT".to_string()), 180_000u64),
            (true, None, 900),
        ] {
            l.record_model_attempt(&ModelAttempt {
                run_id: "r1".into(),
                chain_index: 0,
                provider: "local".into(),
                model: "chat".into(),
                ok,
                duration_ms: ms,
                code,
            })
            .unwrap();
        }
        let rows = l.model_attempts("r1").unwrap();
        assert_eq!(rows.len(), 2);
        assert!(!rows[0].ok);
        assert_eq!(rows[0].code.as_deref(), Some("PROVIDER_TIMEOUT"));
        assert_eq!(rows[0].duration_ms, 180_000);
        assert!(rows[1].ok);
        assert!(l.model_attempts("nope").unwrap().is_empty());
    }
}
