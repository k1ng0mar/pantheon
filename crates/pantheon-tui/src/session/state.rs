//! Session, execution and interaction state: the TUI's activity model.
//!
//! Before this module the terminal app answered "what is happening" from a
//! dozen unrelated fields (`pending_approval`, `pending_ui_approval`,
//! `pending_clarify`, `pending_confirm`, `active_run`, `thinking_started_at`,
//! `subagents`, `bg_tasks`, ...) and every renderer decided for itself what to
//! show and which keys answered it. This is the one place that turns those
//! facts into activities, and the one place that names the keys an activity
//! accepts, so the prompt on screen and the handler in the loop cannot drift.
//!
//! Three concerns stay separate on purpose. They are not one enum because they
//! are true at the same time, not instead of each other:
//!
//! - [`SessionPhase`]: where the session is. Exactly one value.
//! - [`ExecutionPhase`]: what the foreground work is doing. Exactly one value.
//! - [`Interaction`]: what needs the operator, possibly none, possibly several
//!   (an approval for the foreground turn while two subagents execute).
//!
//! Nothing here is persisted. The runtime ledger already holds a parked
//! approval and an open question, and [`ActivityCenter::sync`] rebuilds the
//! pending set from it on every frame, including the first frame after a
//! resume. A second copy on disk could only drift from the ledger; a derived
//! one cannot.

/// How long a settled interaction keeps its outcome on screen. Long enough to
/// read "✓ Approved", short enough that it never becomes stale chrome.
pub const SETTLED_LINGER_MS: u64 = 4_000;

/// Subject prefix for the "trust this tool" selection. The prefix keeps the
/// trust prompt distinguishable from a value picker inside the same
/// [`InteractionKind::Selection`] kind.
pub const TRUST_SUBJECT_PREFIX: &str = "trust:";

/// Scopes a tool can be trusted for, narrowest first. Every scope is
/// capability-wide: it covers the tool's whole capability, not the one
/// invocation on the approval card. That is what separates trust from
/// the approval list's Always allow, which is one exact invocation,
/// workspace-bound, expiring after 90 days and revocable. The durable
/// scopes share that 90-day bar and are revocable in `/permissions`,
/// so a wider grant never outlives a narrower one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrustScope {
    /// This call only. The parked call runs, no rule is kept, and the
    /// next call asks again.
    Once,
    /// Live session only; forgotten when pantheon exits, never saved.
    Session,
    /// Capability-wide rule bound to this workspace only, saved in
    /// `policy.toml`, expires after 90 days.
    Project,
    /// Capability-wide rule in global `policy.toml`; every workspace,
    /// future sessions, expires after 90 days.
    Global,
}

/// Where the session is. Independent of what its agent is doing: a paused
/// session can have a running subagent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SessionPhase {
    /// A turn is in flight.
    Active,
    /// Waiting for the operator.
    #[default]
    Idle,
    /// A turn is parked on an approval, a question or a confirmation.
    Paused,
    /// The operator interrupted the turn.
    Interrupted,
    /// Starting up, or reloading a session from the ledger.
    Recovering,
    /// Shutting down; no new input is accepted.
    Closed,
}

impl SessionPhase {
    /// Lowercase word for chrome and tests.
    pub fn word(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Idle => "idle",
            Self::Paused => "paused",
            Self::Interrupted => "interrupted",
            Self::Recovering => "recovering",
            Self::Closed => "closed",
        }
    }
}

/// What the foreground work is doing right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ExecutionPhase {
    /// Nothing is running.
    #[default]
    Idle,
    /// The model is streaming a response.
    Generating,
    /// The model is reasoning before it answers.
    Reasoning,
    /// A tool call is running in this process.
    Executing,
    /// A call that leaves the process is in flight (MCP, remote tool).
    WaitingForTool,
    /// Context reduction is running.
    Compressing,
    /// A failed attempt is being retried.
    Retrying,
    /// The last operation finished.
    Completed,
    /// The last operation failed.
    Failed,
}

impl ExecutionPhase {
    /// Lowercase word for the status line.
    pub fn word(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Generating => "generating",
            Self::Reasoning => "thinking",
            Self::Executing => "executing",
            Self::WaitingForTool => "waiting for tool",
            Self::Compressing => "compressing",
            Self::Retrying => "retrying",
            Self::Completed => "completed",
            Self::Failed => "failed",
        }
    }

    /// True while the phase is live and worth a spinner.
    pub fn busy(self) -> bool {
        matches!(
            self,
            Self::Generating
                | Self::Reasoning
                | Self::Executing
                | Self::WaitingForTool
                | Self::Compressing
                | Self::Retrying
        )
    }
}

/// Which stream of work an activity belongs to. Display order is this order:
/// foreground first, because it is what the operator is looking at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Lane {
    /// The visible session's own turn.
    Foreground,
    /// A delegated agent (`AgentSpawned`).
    Subagent,
    /// A `/btw` task running beside the turn.
    Background,
}

impl Lane {
    /// Lowercase word for lane chips.
    pub fn word(self) -> &'static str {
        match self {
            Self::Foreground => "turn",
            Self::Subagent => "agent",
            Self::Background => "background",
        }
    }
}

/// How loudly an activity asks for attention. Ordering is the point: it is what
/// keeps an approval from being buried under a generated paragraph.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Priority {
    /// Informational; shown in the strip but never steals the keys.
    Ambient,
    /// A value pick or a diff review: answer when convenient.
    Normal,
    /// A question, a plan, a sign-in: the turn is parked.
    High,
    /// An approval or a destructive confirmation: nothing moves until it is
    /// answered.
    Urgent,
}

/// The kinds of interaction the terminal app can present. Each kind carries its
/// own priority and its own key contract (see [`Interaction::hints`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InteractionKind {
    /// A capability gate parked a tool call.
    Approval,
    /// A destructive action wants a yes/no.
    Confirmation,
    /// `ask_user` asked a question.
    Clarification,
    /// A short value pick (a trust scope, a model, a reasoning level).
    Selection,
    /// Structured input is required (a published form).
    Input,
    /// A plan is ready to be accepted or revised.
    PlanReview,
    /// A provider or service needs a sign-in.
    Authentication,
    /// Proposed file changes want a review.
    DiffReview,
}

impl InteractionKind {
    /// Priority this kind always has.
    pub fn priority(self) -> Priority {
        match self {
            Self::Approval | Self::Confirmation => Priority::Urgent,
            Self::Clarification | Self::PlanReview | Self::Authentication => Priority::High,
            Self::Selection | Self::Input | Self::DiffReview => Priority::Normal,
        }
    }

    /// True when the session cannot take a new turn until this is answered.
    /// A value pick does not block: the turn it belongs to is already parked
    /// on the activity that opened it.
    pub fn blocks_new_turn(self) -> bool {
        matches!(
            self,
            Self::Approval
                | Self::Confirmation
                | Self::Clarification
                | Self::PlanReview
                | Self::Authentication
        )
    }
}

/// Whether an interaction is still waiting for the operator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InteractionStatus {
    /// Waiting.
    Pending,
    /// Answered, cancelled or failed.
    Settled,
}

/// How an interaction ended. Kept apart from the status so "settled" never has
/// to be decoded from text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Allowed to proceed.
    Granted,
    /// Refused.
    Denied,
    /// The operator answered a question.
    Answered,
    /// The operator picked a value.
    Chosen,
    /// The operator confirmed.
    Confirmed,
    /// Dismissed without a decision.
    Dismissed,
    /// The runtime dropped the request (it is gone from the ledger).
    Cancelled,
    /// The decision could not be recorded.
    Failed,
}

impl Outcome {
    /// Lowercase word for the settled line.
    pub fn word(self) -> &'static str {
        match self {
            Self::Granted => "approved",
            Self::Denied => "denied",
            Self::Answered => "answered",
            Self::Chosen => "chosen",
            Self::Confirmed => "confirmed",
            Self::Dismissed => "dismissed",
            Self::Cancelled => "withdrawn",
            Self::Failed => "failed",
        }
    }

    /// Glyph for the settled line.
    pub fn glyph(self) -> &'static str {
        match self {
            Self::Granted | Self::Answered | Self::Chosen | Self::Confirmed => "✓",
            Self::Denied | Self::Dismissed | Self::Cancelled => "✕",
            Self::Failed => "×",
        }
    }
}

/// One key an interaction accepts, and what it does. `key` is the literal
/// character shown in the hint row; the handler in the event loop matches the
/// same letters, and a test pins the pair.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hint {
    /// The key, as printed.
    pub key: &'static str,
    /// What pressing it does, as printed.
    pub action: &'static str,
}

impl Hint {
    const fn new(key: &'static str, action: &'static str) -> Self {
        Self { key, action }
    }
}

/// One thing that needs the operator, or one thing the operator just answered.
#[derive(Debug, Clone)]
pub struct Interaction {
    /// Stable while the interaction is pending; a re-render or a second
    /// `ApprovalRequested` for the same call keeps it.
    pub id: u64,
    /// What is being asked.
    pub kind: InteractionKind,
    /// Which stream of work asked.
    pub lane: Lane,
    /// Identity for reconciliation: `tool:<name>`, `ui:<id>`, `clarify:<call>`,
    /// `confirm:<action>`, `trust:<tool>`. Never displayed.
    pub subject: String,
    /// Headline, already composed: "Awaiting approval · shell".
    pub title: String,
    /// At most a couple of lines of context; the view clips, never wraps.
    pub detail: Vec<String>,
    /// Choices for a clarification or a selection, in order.
    pub options: Vec<String>,
    /// When it appeared.
    pub raised_ms: u64,
    /// When it last changed (raised or settled).
    pub updated_ms: u64,
    /// Pending or settled.
    pub status: InteractionStatus,
    /// How it ended, once settled.
    pub outcome: Option<Outcome>,
}

impl Interaction {
    /// Priority of this interaction, from its kind.
    pub fn priority(&self) -> Priority {
        self.kind.priority()
    }

    /// True while the operator still owes an answer.
    pub fn pending(&self) -> bool {
        self.status == InteractionStatus::Pending
    }

    /// The title to show once it has settled.
    ///
    /// A settled prompt is an answer, not a question: `Awaiting approval ·
    /// shell` would claim the gate is still open, so the settled line names
    /// only what the prompt was about.
    pub fn settled_title(&self) -> &str {
        self.title
            .strip_prefix("Awaiting approval · ")
            .unwrap_or(self.title.as_str())
    }

    /// True when this is the "trust this tool" value pick rather than a plain
    /// selection.
    pub fn is_trust(&self) -> bool {
        self.kind == InteractionKind::Selection && self.subject.starts_with(TRUST_SUBJECT_PREFIX)
    }

    /// The tool a trust prompt is about, when this is one.
    pub fn trust_tool(&self) -> Option<&str> {
        if !self.is_trust() {
            return None;
        }
        self.subject.strip_prefix(TRUST_SUBJECT_PREFIX)
    }

    /// The key contract for this interaction. The hint row, the help table and
    /// the handler all read one of these; adding a key means adding it here.
    pub fn hints(&self) -> Vec<Hint> {
        match self.kind {
            // The approval list owns the decision: arrows move, Enter
            // confirms, Esc denies. No key letters any more.
            InteractionKind::Approval => vec![
                Hint::new("↑↓", "move"),
                Hint::new("enter", "confirm"),
                Hint::new("esc", "deny"),
            ],
            InteractionKind::Confirmation => vec![
                Hint::new("a", "yes"),
                Hint::new("d", "no"),
                Hint::new("esc", "cancel"),
            ],
            InteractionKind::Clarification => vec![
                Hint::new("1-9", "pick an option"),
                Hint::new("enter", "send an answer"),
                Hint::new("esc", "later"),
            ],
            InteractionKind::Selection if self.is_trust() => vec![
                Hint::new("o", "one time"),
                Hint::new("s", "session"),
                Hint::new("p", "project"),
                Hint::new("g", "global"),
                Hint::new("esc", "cancel"),
            ],
            InteractionKind::Selection => vec![
                Hint::new("1-9", "pick"),
                Hint::new("enter", "apply"),
                Hint::new("esc", "cancel"),
            ],
            InteractionKind::Input => vec![Hint::new("enter", "send"), Hint::new("esc", "cancel")],
            InteractionKind::PlanReview => vec![
                Hint::new("a", "approve the plan"),
                Hint::new("d", "ask for changes"),
                Hint::new("esc", "later"),
            ],
            InteractionKind::Authentication => {
                vec![Hint::new("enter", "sign in"), Hint::new("esc", "later")]
            }
            InteractionKind::DiffReview => vec![
                Hint::new("a", "accept"),
                Hint::new("d", "reject"),
                Hint::new("esc", "later"),
            ],
        }
    }
}

/// A notice that needs attention but not an answer: capacity, queued work, a
/// finished background turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoticeKind {
    /// Messages typed while a turn ran, waiting for the next one.
    Queued,
    /// Context is at or past `[tui] context_warn_pct`.
    ContextWarning,
    /// A background turn finished while another tab was in front.
    BackgroundFinished,
    /// A warning from the process itself: an extension that was
    /// quarantined, a config entry that was ignored. Shown once and
    /// dropped, because it is news, not a state to keep on screen.
    Warning,
    /// A gesture waiting for its second key: the first Esc of a double-Esc
    /// interrupt. It expires with the arm window, so it is news too.
    Armed,
}

/// A gesture that is armed and waiting for its second key.
///
/// `interrupt_armed_at` holds the moment the first Esc landed; this is what
/// the event loop reads out of it, so the hint on screen and the keys the loop
/// accepts come from the same fact.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Armed {
    /// The first Esc during a turn: a second one inside the window cancels it.
    Interrupt,
}

impl Armed {
    /// The strip's line for this arm: what the second press does, and the
    /// direct way out while the run is still going.
    pub fn text(self) -> &'static str {
        match self {
            Armed::Interrupt => "press esc again to interrupt  ·  ctrl+c stops now",
        }
    }
}

impl NoticeKind {
    /// Priority of a notice. Notices never outrank an interaction.
    pub fn priority(self) -> Priority {
        Priority::Ambient
    }
}

/// One notice, with its already-composed text.
#[derive(Debug, Clone)]
pub struct Notice {
    /// What kind of notice.
    pub kind: NoticeKind,
    /// One line of text.
    pub detail: String,
    /// Bar fill for notices that carry a ratio (context pressure), so the
    /// view can draw a meter instead of a sentence.
    pub ratio: Option<f64>,
}

/// A lane that is running, for the strip's chip row.
#[derive(Debug, Clone)]
pub struct LaneActivity {
    /// Which lane.
    pub lane: Lane,
    /// Agent name, or `bg-<id>`.
    pub name: String,
    /// The subagent's note, or the background task's label.
    pub detail: String,
    /// Start time, for the elapsed counter.
    pub started_ms: u64,
}

impl LaneActivity {
    /// How long it has been running.
    pub fn elapsed_ms(&self, now_ms: u64) -> u64 {
        now_ms.saturating_sub(self.started_ms)
    }

    /// Chip text: `background "run the tests"` or `agent researcher · reading`.
    pub fn label(&self) -> String {
        match self.lane {
            Lane::Background => format!("background \"{}\"", self.detail),
            Lane::Subagent => {
                if self.detail.is_empty() {
                    format!("agent {}", self.name)
                } else {
                    format!("agent {} · {}", self.name, self.detail)
                }
            }
            Lane::Foreground => self.name.clone(),
        }
    }
}

/// A fact the event loop already holds about one parked approval.
#[derive(Debug, Clone, Default)]
pub struct ApprovalFacts {
    /// Tool name (also the display name).
    pub tool: String,
    /// Plain-language sentence: "wants to run cargo test".
    pub sentence: String,
    /// The path or command it acts on.
    pub target: String,
}

/// A fact about one parked `ask_user` question.
#[derive(Debug, Clone, Default)]
pub struct ClarifyFacts {
    /// Opaque call id; identity only.
    pub subject: String,
    /// The question as the agent asked it.
    pub question: String,
    /// The options it offered, in order.
    pub options: Vec<String>,
}

/// Everything [`ActivityCenter::sync`] needs for one frame. Owned strings on
/// purpose: the centre is reconciled against them while the state is mutably
/// borrowed, and a borrowed view would tie the two together.
#[derive(Debug, Clone, Default)]
pub struct Facts {
    /// Clock, milliseconds since the epoch.
    pub now_ms: u64,
    /// Where the session is.
    pub phase: SessionPhase,
    /// What the foreground work is doing.
    pub execution: ExecutionPhase,
    /// What the execution is acting on: a command, a path, a tool.
    pub execution_subject: Option<String>,
    /// A parked capability gate.
    pub approval: Option<ApprovalFacts>,
    /// A parked UI approval card.
    pub ui_approval: Option<ApprovalFacts>,
    /// A parked `ask_user` question.
    pub clarify: Option<ClarifyFacts>,
    /// A destructive slash awaiting a yes/no.
    pub confirm: Option<String>,
    /// A tool the operator is choosing a trust scope for.
    pub trust_tool: Option<String>,
    /// The workspace a project trust would bind to, named in the pick
    /// so the scope is a place the operator can check, not a word.
    pub trust_workspace: Option<String>,
    /// Messages waiting for the next turn.
    pub queued: usize,
    /// Live context use, percent of the window.
    pub context_pct: f64,
    /// The warn threshold, percent.
    pub context_warn_pct: f64,
    /// A background turn that finished out of view.
    pub background_finished: Option<String>,
    /// A warning to show once and forget: a plugin directory that does not
    /// parse, a config entry that was ignored. Not a transcript block, so it
    /// never has to be scrolled past or cleaned up.
    pub warning: Option<String>,
    /// A gesture whose second key press is still being waited for.
    pub armed: Option<Armed>,
}

/// A running lane, from the session's own records.
#[derive(Debug, Clone)]
pub struct LaneFact {
    /// Which lane.
    pub lane: Lane,
    /// Agent name or `bg-<id>`.
    pub name: String,
    /// Note or label.
    pub detail: String,
    /// Start time.
    pub started_ms: u64,
}

/// What the strip should show this frame, before it is dressed up.
struct Wanted {
    kind: InteractionKind,
    lane: Lane,
    subject: String,
    title: String,
    detail: Vec<String>,
    options: Vec<String>,
}

/// The activity registry: one session phase, one execution phase, and a stack of
/// interactions ordered by priority.
#[derive(Debug, Default)]
pub struct ActivityCenter {
    phase: SessionPhase,
    execution: ExecutionPhase,
    execution_subject: Option<String>,
    execution_since_ms: u64,
    interactions: Vec<Interaction>,
    lanes: Vec<LaneActivity>,
    notices: Vec<Notice>,
    next_id: u64,
}

impl ActivityCenter {
    /// Where the session is.
    pub fn session(&self) -> SessionPhase {
        self.phase
    }

    /// What the foreground work is doing.
    pub fn execution(&self) -> ExecutionPhase {
        self.execution
    }

    /// What the execution is acting on, when it knows.
    pub fn execution_subject(&self) -> Option<&str> {
        self.execution_subject.as_deref()
    }

    /// How long the current execution has been running, if it is.
    pub fn execution_elapsed_ms(&self, now_ms: u64) -> Option<u64> {
        if self.execution.busy() {
            Some(now_ms.saturating_sub(self.execution_since_ms))
        } else {
            None
        }
    }

    /// The interaction the operator owes an answer to.
    ///
    /// A modal sub-prompt wins over its parent (the trust pick belongs to the
    /// approval that opened it), then priority decides, then the earliest
    /// raised wins so a queue of questions is answered in the order it was
    /// asked.
    pub fn focused(&self) -> Option<&Interaction> {
        if let Some(trust) = self
            .interactions
            .iter()
            .find(|i| i.pending() && i.is_trust())
        {
            return Some(trust);
        }
        self.interactions
            .iter()
            .filter(|i| i.pending())
            .max_by(|a, b| {
                a.priority()
                    .cmp(&b.priority())
                    .then(b.raised_ms.cmp(&a.raised_ms))
            })
    }

    /// The interaction that settled most recently, while its outcome is still
    /// worth showing.
    pub fn settled_recent(&self) -> Option<&Interaction> {
        self.interactions
            .iter()
            .filter(|i| !i.pending())
            .max_by_key(|i| i.updated_ms)
    }

    /// Every pending interaction, oldest first.
    pub fn pending(&self) -> Vec<&Interaction> {
        let mut out: Vec<&Interaction> = self.interactions.iter().filter(|i| i.pending()).collect();
        out.sort_by_key(|i| i.raised_ms);
        out
    }

    /// How many interactions are waiting.
    pub fn pending_count(&self) -> usize {
        self.interactions.iter().filter(|i| i.pending()).count()
    }

    /// The interaction that stops the session taking a new turn, if any. The
    /// event loop asks this instead of testing four separate flags.
    pub fn blocking(&self) -> Option<&Interaction> {
        self.pending()
            .into_iter()
            .find(|i| i.kind.blocks_new_turn())
    }

    /// Running lanes, foreground first.
    pub fn lanes(&self) -> &[LaneActivity] {
        &self.lanes
    }

    /// Notices for this frame, most important first.
    pub fn notices(&self) -> &[Notice] {
        &self.notices
    }

    /// True when something is waiting on the operator.
    pub fn has_attention(&self) -> bool {
        self.pending_count() > 0
    }

    /// Resolve one interaction by identity. Returns it once settled so the
    /// caller can log or render the outcome. A no-op when it is not pending,
    /// which makes a double keypress harmless.
    pub fn settle(
        &mut self,
        kind: InteractionKind,
        subject: &str,
        outcome: Outcome,
        now_ms: u64,
    ) -> Option<Interaction> {
        let hit = self.interactions.iter_mut().find(|i| {
            i.kind == kind && i.subject == subject && i.status == InteractionStatus::Pending
        })?;
        hit.status = InteractionStatus::Settled;
        hit.outcome = Some(outcome);
        hit.updated_ms = now_ms;
        Some(hit.clone())
    }

    /// Settle whatever the operator is looking at.
    pub fn settle_focused(&mut self, outcome: Outcome, now_ms: u64) -> Option<Interaction> {
        let (kind, subject) = {
            let focused = self.focused()?;
            (focused.kind, focused.subject.clone())
        };
        self.settle(kind, &subject, outcome, now_ms)
    }

    /// Reconcile against one frame of facts.
    ///
    /// Idempotent by construction: a fact that is still true updates the
    /// interaction it already has (same id, same raised time), a fact that is
    /// new adds one, and a fact that disappeared settles its interaction as
    /// withdrawn. That is what lets recovery rebuild the pending set from the
    /// ledger without a second persisted copy.
    pub fn sync(&mut self, facts: &Facts, lanes: &[LaneFact]) {
        self.phase = facts.phase;
        self.sync_execution(facts);

        let wanted = wanted_from(facts);
        for want in &wanted {
            let position = self.interactions.iter().position(|i| {
                i.pending()
                    && i.kind == want.kind
                    && i.lane == want.lane
                    && i.subject == want.subject
            });
            match position {
                Some(index) => {
                    let hit = &mut self.interactions[index];
                    hit.title.clone_from(&want.title);
                    hit.detail.clone_from(&want.detail);
                    hit.options.clone_from(&want.options);
                    hit.updated_ms = facts.now_ms;
                }
                None => {
                    let id = self.next_id;
                    self.next_id += 1;
                    self.interactions.push(Interaction {
                        id,
                        kind: want.kind,
                        lane: want.lane,
                        subject: want.subject.clone(),
                        title: want.title.clone(),
                        detail: want.detail.clone(),
                        options: want.options.clone(),
                        raised_ms: facts.now_ms,
                        updated_ms: facts.now_ms,
                        status: InteractionStatus::Pending,
                        outcome: None,
                    });
                }
            }
        }

        // A request the runtime no longer reports is withdrawn, not dropped
        // silently: the operator sees it leave rather than blink out.
        for hit in self.interactions.iter_mut() {
            if !hit.pending() {
                continue;
            }
            let still_wanted = wanted
                .iter()
                .any(|w| w.kind == hit.kind && w.lane == hit.lane && w.subject == hit.subject);
            if !still_wanted {
                hit.status = InteractionStatus::Settled;
                hit.outcome = Some(Outcome::Cancelled);
                hit.updated_ms = facts.now_ms;
            }
        }
        self.interactions.retain(|i| {
            i.pending() || facts.now_ms.saturating_sub(i.updated_ms) < SETTLED_LINGER_MS
        });

        self.lanes = lanes
            .iter()
            .map(|l| LaneActivity {
                lane: l.lane,
                name: l.name.clone(),
                detail: l.detail.clone(),
                started_ms: l.started_ms,
            })
            .collect();
        self.lanes.sort_by_key(|l| l.lane);
        self.notices = notices_from(facts);
    }

    /// Track the execution phase, restarting its clock only when the phase
    /// actually changes so the elapsed counter does not reset every frame.
    fn sync_execution(&mut self, facts: &Facts) {
        if facts.execution.busy() && self.execution != facts.execution {
            self.execution_since_ms = facts.now_ms;
        }
        self.execution = facts.execution;
        self.execution_subject.clone_from(&facts.execution_subject);
    }
}

/// Build the interaction set one frame of facts implies.
fn wanted_from(facts: &Facts) -> Vec<Wanted> {
    let mut out = Vec::new();

    if let Some(approval) = &facts.approval {
        let mut detail = vec![approval.sentence.clone()];
        if !approval.target.trim().is_empty() {
            detail.push(approval.target.clone());
        }
        out.push(Wanted {
            kind: InteractionKind::Approval,
            lane: Lane::Foreground,
            subject: format!("tool:{}", approval.tool),
            title: format!("Awaiting approval · {}", approval.tool),
            detail,
            options: Vec::new(),
        });
    }

    if let Some(ui) = &facts.ui_approval {
        out.push(Wanted {
            kind: InteractionKind::Approval,
            lane: Lane::Foreground,
            subject: format!("ui:{}", ui.tool),
            title: "Awaiting approval · UI action".to_string(),
            detail: vec![ui.sentence.clone()],
            options: Vec::new(),
        });
    }

    if let Some(clarify) = &facts.clarify {
        let mut detail = vec![clarify.question.clone()];
        if !clarify.options.is_empty() {
            let listed = clarify
                .options
                .iter()
                .enumerate()
                .map(|(i, o)| format!("{}) {o}", i + 1))
                .collect::<Vec<_>>()
                .join("   ");
            detail.push(listed);
        }
        out.push(Wanted {
            kind: InteractionKind::Clarification,
            lane: Lane::Foreground,
            subject: format!("clarify:{}", clarify.subject),
            title: "Question".to_string(),
            detail,
            options: clarify.options.clone(),
        });
    }

    if let Some(confirm) = &facts.confirm {
        out.push(Wanted {
            kind: InteractionKind::Confirmation,
            lane: Lane::Foreground,
            subject: format!("confirm:{confirm}"),
            title: format!("Confirm · {confirm}"),
            detail: Vec::new(),
            options: Vec::new(),
        });
    }

    if let Some(tool) = &facts.trust_tool {
        let workspace = facts.trust_workspace.as_deref().unwrap_or("this workspace");
        out.push(Wanted {
            kind: InteractionKind::Selection,
            lane: Lane::Foreground,
            subject: format!("{TRUST_SUBJECT_PREFIX}{tool}"),
            title: format!("Trust {tool}?"),
            detail: vec![
                "[o] one time — this call only, no rule kept, next call asks again".to_string(),
                "[s] session — capability-wide until pantheon exits, not saved".to_string(),
                format!(
                    "[p] project — capability-wide in {workspace} only, saved in policy.toml, expires in 90 days, revoke in /permissions"
                ),
                "[g] global — capability-wide in every workspace, saved in global policy.toml, expires in 90 days, revoke in /permissions".to_string(),
                "capability-wide is wider than Always allow, which remembers one exact invocation in this workspace".to_string(),
            ],
            options: vec![
                "one time".to_string(),
                "session".to_string(),
                "project".to_string(),
                "global".to_string(),
            ],
        });
    }

    out
}

/// Notices implied by one frame of facts.
fn notices_from(facts: &Facts) -> Vec<Notice> {
    let mut out = Vec::new();
    // An armed gesture leads: it is the only notice with a key press waiting
    // on it, and it expires on its own.
    if let Some(armed) = facts.armed {
        out.push(Notice {
            kind: NoticeKind::Armed,
            detail: armed.text().to_string(),
            ratio: None,
        });
    }
    // A warning next: the strip draws only the first notice, and this one
    // has no other surface (it is deliberately not a transcript block).
    if let Some(warning) = &facts.warning {
        out.push(Notice {
            kind: NoticeKind::Warning,
            detail: warning.clone(),
            ratio: None,
        });
    }
    if let Some(note) = &facts.background_finished {
        out.push(Notice {
            kind: NoticeKind::BackgroundFinished,
            detail: note.clone(),
            ratio: None,
        });
    }
    if facts.queued > 0 {
        out.push(Notice {
            kind: NoticeKind::Queued,
            detail: format!(
                "{} message{} queued for the next turn",
                facts.queued,
                if facts.queued == 1 { "" } else { "s" }
            ),
            ratio: None,
        });
    }
    if facts.context_warn_pct > 0.0 && facts.context_pct >= facts.context_warn_pct {
        out.push(Notice {
            kind: NoticeKind::ContextWarning,
            detail: format!(
                "context {:.0}% of the window · /compress frees room",
                facts.context_pct
            ),
            ratio: Some(facts.context_pct / 100.0),
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn approval_facts() -> Facts {
        Facts {
            now_ms: 1_000,
            phase: SessionPhase::Paused,
            execution: ExecutionPhase::WaitingForTool,
            approval: Some(ApprovalFacts {
                tool: "shell".to_string(),
                sentence: "wants to run the tests".to_string(),
                target: "cargo test".to_string(),
            }),
            ..Facts::default()
        }
    }

    fn lane(name: &str) -> LaneFact {
        LaneFact {
            lane: Lane::Subagent,
            name: name.to_string(),
            detail: "reading".to_string(),
            started_ms: 500,
        }
    }

    #[test]
    fn an_approval_outranks_a_question_whatever_the_order() {
        let mut center = ActivityCenter::default();
        let mut facts = approval_facts();
        center.sync(&facts, &[]);
        // A question arrives second and must not take the keys from the gate.
        facts.now_ms = 2_000;
        facts.clarify = Some(ClarifyFacts {
            subject: "call-9".to_string(),
            question: "Which database?".to_string(),
            options: vec!["SQLite".to_string()],
        });
        center.sync(&facts, &[]);
        let focused = center.focused().expect("something is pending");
        assert_eq!(focused.kind, InteractionKind::Approval);
        assert_eq!(center.pending_count(), 2);
    }

    #[test]
    fn re_syncing_the_same_fact_keeps_one_interaction() {
        let mut center = ActivityCenter::default();
        let facts = approval_facts();
        center.sync(&facts, &[]);
        let id = center.focused().expect("pending").id;
        center.sync(&facts, &[]);
        center.sync(&facts, &[]);
        assert_eq!(center.pending_count(), 1, "one prompt, not three");
        assert_eq!(center.focused().expect("pending").id, id);
        assert_eq!(center.session(), SessionPhase::Paused);
    }

    #[test]
    fn a_fact_that_disappears_settles_the_prompt_as_withdrawn() {
        let mut center = ActivityCenter::default();
        center.sync(&approval_facts(), &[]);
        let mut cleared = approval_facts();
        cleared.now_ms = 2_000;
        cleared.approval = None;
        cleared.execution = ExecutionPhase::Idle;
        center.sync(&cleared, &[]);
        assert_eq!(center.pending_count(), 0);
        let settled = center.settled_recent().expect("outcome lingers");
        assert_eq!(settled.outcome, Some(Outcome::Cancelled));
        assert!(center.focused().is_none(), "settled prompts take no keys");
    }

    #[test]
    fn settled_entries_expire_after_the_linger() {
        let mut center = ActivityCenter::default();
        center.sync(&approval_facts(), &[]);
        let mut cleared = approval_facts();
        cleared.now_ms = 2_000;
        cleared.approval = None;
        center.sync(&cleared, &[]);
        assert!(center.settled_recent().is_some());
        let mut later = cleared;
        later.now_ms = 2_000 + SETTLED_LINGER_MS + 1;
        center.sync(&later, &[]);
        assert!(center.settled_recent().is_none(), "no stale chrome");
    }

    #[test]
    fn a_foreground_prompt_and_two_lanes_coexist() {
        let mut center = ActivityCenter::default();
        center.sync(&approval_facts(), &[lane("researcher"), lane("coder")]);
        assert_eq!(center.lanes().len(), 2, "delegated work is not hidden");
        assert_eq!(center.lanes()[0].lane, Lane::Subagent);
        let focused = center.focused().expect("pending");
        assert_eq!(focused.kind, InteractionKind::Approval);
        assert_eq!(focused.lane, Lane::Foreground);
    }

    /// A confirmation is the second urgent prompt: both stay wanted, so the
    /// tie between them is broken by the one raised first.
    #[test]
    fn the_earliest_interaction_wins_a_priority_tie() {
        let mut center = ActivityCenter::default();
        let mut facts = approval_facts();
        facts.now_ms = 100;
        center.sync(&facts, &[]);
        facts.now_ms = 200;
        facts.confirm = Some("force push?".to_string());
        center.sync(&facts, &[]);
        assert_eq!(center.pending_count(), 2);
        let focused = center.focused().expect("pending");
        assert_eq!(focused.subject, "tool:shell");
        assert_eq!(focused.kind, InteractionKind::Approval);
    }

    #[test]
    fn settling_is_idempotent_and_records_the_outcome() {
        let mut center = ActivityCenter::default();
        center.sync(&approval_facts(), &[]);
        assert!(center.blocking().is_some(), "an approval parks the turn");
        let settled = center
            .settle(
                InteractionKind::Approval,
                "tool:shell",
                Outcome::Granted,
                1_500,
            )
            .expect("settles");
        assert_eq!(settled.outcome, Some(Outcome::Granted));
        assert!(center
            .settle(
                InteractionKind::Approval,
                "tool:shell",
                Outcome::Denied,
                1_600
            )
            .is_none());
        assert!(center.blocking().is_none());
    }

    #[test]
    fn the_trust_pick_names_the_tool_and_all_four_scopes() {
        let mut center = ActivityCenter::default();
        let facts = Facts {
            now_ms: 10,
            approval: approval_facts().approval,
            trust_tool: Some("shell".to_string()),
            trust_workspace: Some("/work/project-a".to_string()),
            ..Facts::default()
        };
        center.sync(&facts, &[]);
        let prompts = center.pending();
        let trust = prompts.iter().find(|i| i.is_trust()).expect("trust prompt");
        assert_eq!(trust.trust_tool(), Some("shell"));
        assert_eq!(
            trust.options,
            vec!["one time", "session", "project", "global"]
        );
        let detail = trust.detail.join("\n");
        for needle in [
            "this call only",
            "no rule kept",
            "until pantheon exits",
            "not saved",
            "/work/project-a only",
            "every workspace",
            "expires in 90 days",
            "/permissions",
            "wider than Always allow",
            "one exact invocation",
        ] {
            assert!(
                detail.contains(needle),
                "trust pick must state {needle:?}: {detail}"
            );
        }
        let keys: Vec<&str> = trust.hints().iter().map(|h| h.key).collect();
        assert_eq!(keys, vec!["o", "s", "p", "g", "esc"]);
    }

    #[test]
    fn an_execution_clock_restarts_only_when_the_phase_changes() {
        let mut center = ActivityCenter::default();
        let mut facts = Facts {
            now_ms: 1_000,
            execution: ExecutionPhase::Generating,
            ..Facts::default()
        };
        center.sync(&facts, &[]);
        facts.now_ms = 3_000;
        center.sync(&facts, &[]);
        assert_eq!(center.execution_elapsed_ms(3_000), Some(2_000));
        facts.execution = ExecutionPhase::Executing;
        facts.execution_subject = Some("cargo test".to_string());
        center.sync(&facts, &[]);
        assert_eq!(center.execution_elapsed_ms(3_000), Some(0));
        assert_eq!(center.execution_subject(), Some("cargo test"));
        facts.execution = ExecutionPhase::Idle;
        center.sync(&facts, &[]);
        assert_eq!(center.execution_elapsed_ms(3_000), None);
    }

    #[test]
    fn capacity_and_queued_work_are_notices_not_prompts() {
        let mut center = ActivityCenter::default();
        let facts = Facts {
            now_ms: 1,
            queued: 2,
            context_pct: 92.0,
            context_warn_pct: 80.0,
            background_finished: Some("turn 3 finished".to_string()),
            ..Facts::default()
        };
        center.sync(&facts, &[]);
        assert_eq!(center.pending_count(), 0, "nothing to answer");
        assert!(!center.has_attention());
        let kinds: Vec<NoticeKind> = center.notices().iter().map(|n| n.kind).collect();
        assert_eq!(
            kinds,
            vec![
                NoticeKind::BackgroundFinished,
                NoticeKind::Queued,
                NoticeKind::ContextWarning
            ]
        );
    }

    #[test]
    fn every_kind_carries_a_key_contract() {
        for kind in [
            InteractionKind::Approval,
            InteractionKind::Confirmation,
            InteractionKind::Clarification,
            InteractionKind::Selection,
            InteractionKind::Input,
            InteractionKind::PlanReview,
            InteractionKind::Authentication,
            InteractionKind::DiffReview,
        ] {
            let interaction = Interaction {
                id: 0,
                kind,
                lane: Lane::Foreground,
                subject: String::new(),
                title: format!("{kind:?}"),
                detail: Vec::new(),
                options: Vec::new(),
                raised_ms: 0,
                updated_ms: 0,
                status: InteractionStatus::Pending,
                outcome: None,
            };
            let hints = interaction.hints();
            assert!(!hints.is_empty(), "{kind:?} must say how to answer it");
            assert!(
                hints.iter().any(|h| h.key == "esc"),
                "{kind:?} must always be dismissable"
            );
        }
    }
}
