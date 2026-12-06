//! Terminal session and event-driven layout.
//!
//! Uses the alternate screen and won't start if it's unavailable.
//! Turns incoming events into timeline blocks, status updates, and prompts.

use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{DateTime, Local};

use crossterm::{
    event::{
        self, DisableMouseCapture, EnableMouseCapture, Event as CtEvent, KeyCode, KeyEventKind,
        KeyModifiers, MouseButton, MouseEventKind,
    },
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span, Text},
    widgets::{Block, BorderType, Borders, Clear, Paragraph},
    DefaultTerminal, Frame,
};

use pantheon_api::capability::{Capability, Decision, Policy};
use pantheon_api::events::Event as RuntimeErrorEvent;
use pantheon_api::mode::AgentMode;
use pantheon_api::permission_mode::PermissionMode;
use pantheon_providers::error_kind::{
    classify_provider_error, display_message, retry_after_secs_from_cause, ProviderErrorKind,
};
use pantheon_providers::model_event::ModelEvent;
use pantheon_runtime::session::Session;
use std::path::PathBuf;

/// How a command presents itself. Commands are one of three interaction
/// types:
/// - `Direct`: runs immediately (`/clear`, `/compress`, `/undo`, `/exit`).
/// - `Inline`: a small popover that picks a value (`/reasoning`, `/theme`,
///   `/model`, `/import`). The transcript stays visible behind it.
/// - `Panel`: a structured full-screen view with per-row actions
///   (`/plugins`, `/tools`, `/permissions`, `/sessions`).
///
/// `Direct` is the default; the lists below are the only opt-ins.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CommandInteraction {
    Direct,
    Inline,
    Panel,
}

fn command_interaction(name: &str) -> CommandInteraction {
    let bare = name.split_whitespace().next().unwrap_or(name);
    match bare {
        "/reasoning" | "/theme" | "/model" | "/import" => CommandInteraction::Inline,
        "/plugins" | "/tools" | "/permissions" | "/sessions" => CommandInteraction::Panel,
        _ => CommandInteraction::Direct,
    }
}

/// feature modules. Declared here, not lib.rs, so a sibling worker editing
/// lib.rs doesn't conflict with this branch.
pub mod activity;
pub mod bg;
mod editor;
pub mod files;
pub mod git;
pub mod import;
pub mod live;
pub mod recurrence;
pub mod search;
pub mod state;
pub mod state_view;
pub mod statusbar;
pub mod theme;
mod timeline;
pub mod verify_gate;

/// (command, short description).
/// Used by `/help`, the `/` palette, and completion so they all stay in sync.
/// `/<skill>` is docs-only and doesn't show in the palette.
/// Entries with `<...>` in the display name are still shown; the suffix
/// is stripped when selected.
const COMMANDS: &[(&str, &str)] = &[
    ("/help", "Show this list"),
    ("/model", "Pick a provider, then one of its models"),
    ("/reasoning [LVL]", "Set how much the model thinks"),
    (
        "/reasoning budget <tokens|off>",
        "Set an exact thinking budget",
    ),
    (
        "/reasoning directives on|off",
        "Let phrases in a prompt change how hard it thinks",
    ),
    ("/remember KEY TEXT", "Save a fact for later"),
    ("/goal [TEXT]", "Show or set the session goal"),
    ("/goal clear", "Clear the session goal"),
    ("/goal iterations N", "Set how many attempts the goal gets"),
    ("/goal criteria", "List the goal's success criteria"),
    (
        "/goal criteria add C | P",
        "Add a criterion and how to check it",
    ),
    (
        "/goal criteria met N EVIDENCE",
        "Mark a criterion met with evidence",
    ),
    ("/goal criteria reopen N", "Reopen a criterion"),
    ("/goal criteria clear", "Clear every criterion"),
    ("/recurrences", "Show problems that keep coming back"),
    ("/recurrences fixed CLASS", "Mark a recurring problem fixed"),
    ("/tokens [N|off]", "Show or set the reply length limit"),
    ("/set [KEY VAL]", "Show or set turn limits"),
    ("/learn LESSON", "Save guidance for future sessions"),
    ("/skills [FILTER]", "Show installed skills"),
    (
        "/skills lint",
        "Find skills without a clear goal or anti-goal",
    ),
    ("/<skill> [input]", "Run an installed skill by name"),
    ("/tools [reload]", "Reload the tool list"),
    ("/settings", "Show or change settings"),
    ("/gateway", "Show connected chats and queued messages"),
    (
        "/send <target> <message>",
        "Send a message to a connected chat",
    ),
    ("/doctor", "Check this installation"),
    ("/import", "Pick a harness, then a session to continue from"),
    (
        "/import <harness>",
        "Pick one of that harness's sessions here",
    ),
    ("/sessions", "Browse and reopen conversations"),
    ("/new", "Start a new conversation"),
    ("/temp", "Restart without saving this conversation"),
    ("/rewind", "Roll back the last turn"),
    ("/undo", "Undo the last reply"),
    ("/checkpoint [NAME]", "Save a checkpoint of this turn"),
    ("/checkpoints", "Show saved checkpoints"),
    ("/restore NAME", "Return to a saved checkpoint"),
    (
        "/swarm",
        "Show swarms, or start one with /swarm <task> or /swarm new <task>",
    ),
    ("/swarm <task>", "Start a swarm on a task"),
    ("/swarm <id>", "Show a swarm's agents and verdict"),
    ("/swarm retry <id>", "Restart a swarm"),
    ("/swarm tree", "Show this session's delegation tree"),
    ("/team [<id> [<task>]]", "Show teams or start one on a task"),
    ("/plugins", "Show installed plugins"),
    ("/plugins search <query>", "Find plugins in the registry"),
    (
        "/plugin import URL|slug",
        "Install a plugin from a URL or clawhub slug",
    ),
    (
        "/btw PROMPT",
        "run a task in the background (result lands here)",
    ),
    (
        "/bg [ID]",
        "list background tasks, show one, or /bg cancel ID",
    ),
    ("/fork [TURN]", "Branch this conversation into a new run"),
    ("/theme [name]", "Change the color theme"),
    (
        "/queue [steer|followup|collect|interrupt]",
        "Choose what a mid-turn message does",
    ),
    (
        "/nightly [on|off|status]",
        "Run maintenance now or change the schedule",
    ),
    (
        "/reflect [on|off|status]",
        "Run a reflection pass now or change the schedule",
    ),
    (
        "/consolidate [status|--dry-run]",
        "Review what memory would change",
    ),
    (
        "/design [read|write|gate|critic|knobs|versions|system|export]",
        "The Design Studio: artboards, the gate, the critic, versions, sliders and export",
    ),
    ("/todos", "Show this session's to-dos"),
    ("/compress", "Shorten this conversation now"),
    ("/clear-context", "Drop the context and keep the run"),
    ("/export [md|json]", "Save this conversation to a file"),
    ("/yank [N]", "Copy the last answer to the clipboard"),
    ("/steer <text>", "Redirect the running turn"),
    ("/runs [N]", "Show recent runs"),
    ("/resume [ID]", "Reopen a run by id"),
    ("/title [TITLE]", "Show or change this conversation's title"),
    (
        "/project [new|set|clear|list|move]",
        "Manage project folders",
    ),
    (
        "/worktree [move NAME|list|path NAME]",
        "Manage git worktrees",
    ),
    ("/status [run_id]", "Show this run's status"),
    ("/stats", "Show today's usage"),
    ("/agent [name]", "Show the current agent or switch to one"),
    ("/agent new <name>", "Create an agent profile"),
    (
        "/agent soul [set TEXT]",
        "Show or change the agent's soul notes",
    ),
    (
        "/agent user [set TEXT]",
        "Show or change the agent's user notes",
    ),
    (
        "/agent agents [set TEXT]",
        "Show or change the agent's instructions",
    ),
    ("/agents", "Show agent profiles"),
    ("/tasks <agent>", "Show an agent's open tasks"),
    ("/inbox", "Show messages sent to this agent"),
    ("/approvals", "Show pending approvals"),
    ("/permissions", "Show or change what the agent may do"),
    ("/approve <index>", "Approve a pending request"),
    ("/deny <index>", "Deny a pending request"),
    ("/schedule", "Show scheduled jobs"),
    ("/mcp [reload]", "Show MCP servers or reload them"),
    ("/migrate", "Import settings from another tool"),
    (
        "/oauth [status|logout|login]",
        "Connect or disconnect an app",
    ),
    (
        "/secrets",
        "Masked entry for a key or token, plus list, rotate and delete",
    ),
    ("/voice", "Show speech backends"),
    ("/clear", "Clear the visible transcript"),
    (
        "/reset",
        "Clear the transcript, stop the turn, and drop the queue",
    ),
    ("/exit", "Leave Pantheon"),
];

/// key hints for the end of `/help`. not commands - the palette mustn't offer them.
const KEY_HINTS: &[(&str, &str)] = &[
    ("Enter", "send the message"),
    (
        "/",
        "command palette (type to filter, Enter completes, Enter again runs)",
    ),
    ("Esc", "stop typing; a second Esc interrupts"),
    ("?", "shortcuts: every key the app binds"),
    ("Ctrl+P", "plan mode: think first, change nothing"),
    (
        "Shift+Tab",
        "permission mode: ask first, smart, full access",
    ),
    ("PgUp/PgDn", "scroll the transcript"),
    ("Ctrl+B", "toggle sidebar"),
    ("Ctrl+G", "sidebar: activity / todo view"),
    ("Ctrl+O / F2", "turn timeline: arrows move, Enter jumps"),
    ("Ctrl+E", "fullscreen draft editor (Ctrl+Enter sends)"),
    ("Ctrl+F", "search the transcript (n/N walk the hits)"),
    ("Ctrl+T / Ctrl+W", "new tab / close tab (the run parks)"),
    ("Ctrl+Shift+Tab", "previous conversation"),
    ("Esc Esc (idle)", "offer to rewind the last turn"),
    ("Ctrl+C / Ctrl+D", "quit pantheon (so does q)"),
];

/// which list `/help` shows.
///
/// The default is a short one. Ninety commands in one column is a reference
/// manual, not an answer to "what can I do here"; the full list is one word
/// away and nothing is hidden from the palette.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HelpTier {
    /// Ten commands a first-time user can act on, plus the keys.
    Start,
    /// Every command, grouped.
    All,
    /// Keys only.
    Keys,
}

impl HelpTier {
    /// `"/help"` → Start, `"/help keys"` → Keys, anything else → All.
    pub fn parse(rest: &str) -> Self {
        match rest.trim() {
            "" | "start" => Self::Start,
            "keys" => Self::Keys,
            _ => Self::All,
        }
    }
}

/// Commands in the "start here" list: one per thing a new user does in the
/// first ten minutes. Everything else is `/help all` away.
const HELP_START: &[&str] = &[
    "/help",
    "/model",
    "/permissions",
    "/sessions",
    "/new",
    "/remember",
    "/export",
    "/undo",
    "/settings",
    "/exit",
];

/// Groups of the full list, in reading order.
const HELP_GROUPS: &[&str] = &[
    "Conversation",
    "Model and reasoning",
    "Access and safety",
    "Extensions",
    "Maintenance",
];

/// Which group a command belongs to.
///
/// One table for all of it: `/help all`, the palette header and the tests read
/// this, so a new command lands in exactly one place - or in `Other`, which
/// the full list still prints rather than dropping it.
fn command_group(name: &str) -> &'static str {
    let bare = name.split_whitespace().next().unwrap_or(name);
    match bare {
        // Session edits: the turn's history.
        "/clear-context" => "Conversation",
        "/secrets" => "Access and safety",
        "/help" | "/exit" | "/new" | "/temp" | "/sessions" | "/resume" | "/runs" | "/title"
        | "/fork" | "/todos" | "/goal" | "/btw" | "/bg" | "/clear" | "/reset" | "/compress"
        | "/export" | "/yank" | "/queue" | "/steer" | "/undo" | "/rewind" | "/checkpoint"
        | "/checkpoints" | "/restore" | "/import" | "/project" | "/worktree" | "/status"
        | "/stats" => "Conversation",
        "/model" | "/reasoning" | "/tokens" | "/set" | "/theme" => "Model and reasoning",
        "/permissions" | "/approvals" | "/approve" | "/deny" | "/oauth" | "/mcp" | "/agent"
        | "/agents" | "/tasks" | "/inbox" | "/team" | "/swarm" => "Access and safety",
        "/skills" | "/plugins" | "/plugin" | "/tools" | "/design" | "/voice" | "/gateway"
        | "/send" | "/schedule" | "/<skill>" => "Extensions",
        "/doctor" | "/settings" | "/learn" | "/remember" | "/recurrences" | "/nightly"
        | "/reflect" | "/consolidate" | "/migrate" => "Maintenance",
        _ => "Other",
    }
}

/// Description for one catalogue entry, by its exact name.
fn command_description(name: &str) -> &'static str {
    COMMANDS
        .iter()
        .find(|(entry, _)| *entry == name)
        .map(|(_, desc)| *desc)
        .unwrap_or("")
}

/// Marker that makes a captured line an announcement rather than report text.
///
/// `TuiState::announce` writes it, and `render_command_result` draws that line
/// as the `└` branch under the command's echo.
pub const ANNOUNCE_MARK: &str = "↳";

/// One palette row per command, keyed the way `/help` keys its table.
///
/// `COMMANDS` lists every usage form (`/goal`, `/goal clear`, `/goal criteria
/// add C | P`), which is ninety rows for forty-five commands; the palette
/// shows each command once and offers the arguments on Tab. A bare name that
/// only exists as a usage form (`/plugin`) takes that form's description.
fn palette_rows() -> Vec<(String, String)> {
    let mut rows: Vec<(String, String)> = Vec::new();
    for (name, desc) in COMMANDS {
        if name.starts_with("/<") {
            continue;
        }
        let bare = name.split_whitespace().next().unwrap_or(*name);
        match rows.iter().position(|(n, _)| n.as_str() == bare) {
            // The bare entry is the command's own description; a usage form
            // only names it when the command has no bare entry.
            Some(i) => {
                if *name == bare {
                    rows[i].1 = (*desc).to_string();
                }
            }
            None => rows.push((bare.to_string(), (*desc).to_string())),
        }
    }
    rows
}

/// Rank bucket of one palette row for `q`: 0 when the name starts the query,
/// 1 when a word in any usage form does, 2 when a usage form contains it, 3
/// when the description does, and `None` when nothing matches.
///
/// The usage forms that share the name are what makes `/goal clear` suggest
/// `/goal` without a second row for every argument.
fn palette_bucket(name: &str, desc: &str, q: &str) -> Option<usize> {
    let mut forms: Vec<&str> = vec![name];
    for (form, _) in COMMANDS {
        if form.split_whitespace().next().unwrap_or(*form) == name {
            forms.push(*form);
        }
    }
    if squash(name).trim_start_matches('/').starts_with(q) {
        return Some(0);
    }
    if forms.iter().any(|form| {
        form.split_whitespace()
            .any(|w| squash(w).trim_start_matches('/').starts_with(q))
    }) {
        return Some(1);
    }
    if forms.iter().any(|form| squash(form).contains(q)) {
        return Some(2);
    }
    if squash(desc).contains(q) {
        return Some(3);
    }
    None
}

/// Whether a command takes an argument, so Tab leaves a space after it.
///
/// True for a command with any usage form in `COMMANDS`, optional or not, and
/// for every verb command: that trailing space is what
/// `arg_completion_query` needs on its way to the verb list.
fn takes_args(name: &str) -> bool {
    let bare = name.split_whitespace().next().unwrap_or(name);
    COMMANDS.iter().any(|(form, _)| {
        let head = form.split_whitespace().next().unwrap_or(*form);
        head == bare && form.len() > bare.len()
    }) || VERB_COMMANDS.iter().any(|(cmd, _)| *cmd == bare)
        // Tab's trailing space is what the argument popup needs, so a command
        // `arg_completion_query` completes has one even without a usage form
        // in `COMMANDS` (`/model` opens a picker and also takes the pair).
        || COMPLETION_COMMANDS.contains(&bare)
}

/// Whether the typed text is exactly a usage form from `COMMANDS`.
///
/// Enter runs such a form rather than the row it matches: the `/goal` row
/// matches `/goal clear`, and clearing the goal is what the operator typed.
fn is_usage_form(typed: &str) -> bool {
    let typed = squash(typed);
    COMMANDS.iter().any(|(form, _)| squash(form) == typed)
}

/// `(picker)` / `(panel)` marker for a bare command that opens one.
///
/// Only the entry that *is* the bare command (or takes optional arguments)
/// carries it, never a subcommand form such as `/plugins search <query>`,
/// which runs directly.
fn help_tag(name: &str) -> &'static str {
    let base = name.split_whitespace().next().unwrap_or(name);
    let rest = name[base.len()..].trim_start();
    if !rest.is_empty() && !rest.starts_with('[') {
        return "";
    }
    match command_interaction(name) {
        CommandInteraction::Inline => " (picker)",
        CommandInteraction::Panel => " (panel)",
        CommandInteraction::Direct => "",
    }
}

/// One `/help` line per entry, in the two-space format `render_help_table`
/// parses. A line ending in `:` is a section header.
fn help_lines(tier: HelpTier) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    match tier {
        HelpTier::Start => {
            out.push("start here:".to_string());
            for name in HELP_START {
                out.push(format!("  {name:<22} {}", command_description(name)));
            }
            out.push("everything else:".to_string());
            out.push("  /help all              every command, grouped".to_string());
            out.push("  /help keys             keyboard shortcuts".to_string());
        }
        HelpTier::All => {
            out.push("all commands:".to_string());
            for group in HELP_GROUPS {
                let mut header = false;
                for (name, desc) in COMMANDS {
                    if command_group(name) != *group {
                        continue;
                    }
                    if !header {
                        out.push(format!("{group}:"));
                        header = true;
                    }
                    out.push(format!("  {name:<22} {desc}{}", help_tag(name)));
                }
            }
            let ungrouped: Vec<(&str, &str)> = COMMANDS
                .iter()
                .filter(|(name, _)| command_group(name) == "Other")
                .map(|(name, desc)| (*name, *desc))
                .collect();
            if !ungrouped.is_empty() {
                out.push("Other:".to_string());
                for (name, desc) in ungrouped {
                    out.push(format!("  {name:<22} {desc}{}", help_tag(name)));
                }
            }
            let custom = crate::custom_commands::discover(
                &crate::terminal::data_dir(),
                &crate::skills::project_root(),
            );
            if !custom.is_empty() {
                out.push("custom commands:".to_string());
                for command in custom {
                    out.push(format!(
                        "  {:<22} {}",
                        format!("/{}", command.name),
                        command.description
                    ));
                }
            }
        }
        HelpTier::Keys => {}
    }
    // Keys close every tier: a command list without the keys that answer it
    // explains half the interface.
    out.push("keys:".to_string());
    for (keys, desc) in KEY_HINTS {
        out.push(format!("  {keys:<22} {desc}"));
    }
    out
}

/// Separator-insensitive form of a command name or query: lowercase with
/// `-` `_` `:` dropped, so `/adddir` finds `/add-dir` and `/mcp reload`
/// finds `/mcp`. Matching is on this form, never on the raw string.
fn squash(s: &str) -> String {
    s.chars()
        .filter(|c| !matches!(c, '-' | '_' | ':'))
        .flat_map(char::to_lowercase)
        .collect()
}

/// What one Enter does in the palette: complete the selected
/// command into the composer (palette stays open), run it, or
/// nothing (a path). See `PaletteState::enter_action`.
#[derive(Debug, PartialEq, Eq)]
pub enum PaletteEnter {
    Run(String),
    Complete(String),
    None,
}

/// `/` palette: filter by name/description, Up/Down, Enter, Esc, Tab to
/// insert. Enter is two-stage: the first press completes the selected
/// command into the composer, the second runs it. A suggestion list,
/// not a mode: while its filter still names a command it takes the
/// keys, and otherwise the typed text goes back to the composer so
/// ordinary typing never gets stuck behind it.
#[derive(Debug, Default)]
pub struct PaletteState {
    /// filter text, no leading `/`
    pub input: String,
    /// into the *filtered* list
    pub sel: usize,
    /// installed skills as `/<name>` plus a one-line description, read once
    /// when the palette opens so typing never touches the disk.
    pub skills: Vec<(String, String)>,
}

impl PaletteState {
    /// A palette with the installed skills already read, so the first
    /// keystroke does not wait on the filesystem.
    pub fn open() -> Self {
        Self {
            input: String::new(),
            sel: 0,
            skills: skill_entries(),
        }
    }

    /// One row per command, ranked, plus every installed skill as `/<name>`.
    ///
    /// A row matches on every usage form that shares its name, so typing
    /// `clear` reaches `/goal` instead of a second row for `/goal clear`.
    ///
    /// Rank order: name starts the query, then any word in any usage form
    /// starts it, then a usage form contains it, then the description
    /// contains it. So `agents` offers `/agents` before `/settings` (whose
    /// desc happens to mention agents), and `/` separators never decide a
    /// match.
    pub fn filtered(&self) -> Vec<(String, String)> {
        let mut offered = palette_rows();
        for (name, desc) in &self.skills {
            let bare = name.split_whitespace().next().unwrap_or(name.as_str());
            // A built-in command of the same name keeps its meaning: the
            // skill stays runnable by typing it, but the palette never
            // offers two rows that mean different things.
            if offered.iter().any(|(n, _)| n.as_str() == bare) {
                continue;
            }
            offered.push((name.clone(), desc.clone()));
        }
        let typed = squash(&self.input);
        if typed.is_empty() {
            return offered;
        }
        // The filter is what follows `/`, so a leading slash in the query
        // never decides the rank: typing `agents` must reach `/agents`.
        let q = typed.trim_start_matches('/');
        let mut buckets: [Vec<(String, String)>; 4] = Default::default();
        // `palette_bucket` decides the rank from the row alone, so the row is
        // moved into its bucket afterwards without a borrow to unwind.
        for entry in offered {
            let bucket = palette_bucket(&entry.0, &entry.1, q);
            if let Some(b) = bucket {
                buckets[b].push(entry);
            }
        }
        buckets.into_iter().flatten().collect()
    }

    /// What Enter runs in the palette. An exact typed command name wins over
    /// the highlighted row: typing `/model` and pressing Enter must run
    /// `/model`, not another row that happens to sort first. Otherwise the
    /// selection wins; with no match at all the typed text runs as a slash
    /// command so arguments (`/goal fix the tests`) still reach a handler, and
    /// a typed path runs nothing at all: it is a message, not a command.
    pub fn enter_choice(input: &str, matches: &[(String, String)], sel: usize) -> Option<String> {
        let typed = format!("/{}", input.trim());
        // A typed usage form runs as typed: `/goal clear` clears the goal, so
        // the `/goal` row it matches must not swallow the verb.
        if is_usage_form(&typed) {
            return Some(typed);
        }
        if let Some((name, _)) = matches.iter().find(|(name, _)| {
            name.split_whitespace()
                .next()
                .unwrap_or(name.as_str())
                .eq_ignore_ascii_case(&typed)
        }) {
            return Some(
                name.split_whitespace()
                    .next()
                    .unwrap_or(name.as_str())
                    .to_string(),
            );
        }
        matches
            .get(sel)
            .map(|(name, _)| {
                name.split_whitespace()
                    .next()
                    .unwrap_or(name.as_str())
                    .to_string()
            })
            // A typed name that matches nothing still runs, so a typo reaches
            // the unknown-command path. A typed path never does: `/tmp/x.jpg`
            // is a message, not a command whose name happens to miss.
            .or_else(|| is_slash_command(&typed).then_some(typed))
    }

    /// What one Enter does in the palette: two stages, not one.
    ///
    /// First Enter completes the selected row's bare name into the
    /// composer and keeps the palette open, so `/mo` becomes
    /// `/model` in the box with the list still showing. A second
    /// Enter, with the completed name already typed, runs it. A
    /// usage form, an exact command name, or a typo with no match
    /// is already complete, so its first Enter runs. A path runs
    /// nothing, as before.
    pub fn enter_action(input: &str, matches: &[(String, String)], sel: usize) -> PaletteEnter {
        let typed = format!("/{}", input.trim());
        match Self::enter_choice(input, matches, sel) {
            None => PaletteEnter::None,
            Some(cmd) if cmd == typed => PaletteEnter::Run(cmd),
            Some(cmd) => match matches.get(sel) {
                Some((name, _)) => PaletteEnter::Complete(
                    name.split_whitespace()
                        .next()
                        .unwrap_or(name.as_str())
                        .to_string(),
                ),
                None => PaletteEnter::Run(cmd),
            },
        }
    }

    pub fn move_sel(&mut self, n: isize) {
        let len = self.filtered().len();
        if len == 0 {
            self.sel = 0;
            return;
        }
        let sel = self.sel as isize + n;
        self.sel = sel.clamp(0, len as isize - 1) as usize;
    }

    /// The text the palette must hand back to the composer once its filter
    /// stops being able to name a command.
    ///
    /// The popup is a suggestion list, not a mode: an empty filter browses
    /// every command and a filter that still names one keeps the keys. A
    /// path, a word with a space in it, or a name nothing matches returns to
    /// the composer as typed, so the next keystroke is ordinary text.
    pub fn hand_back(&self) -> Option<String> {
        if self.input.is_empty() {
            return None;
        }
        if !filter_is_path(&self.input) && !self.filtered().is_empty() {
            return None;
        }
        Some(format!("/{}", self.input))
    }
}

/// Whether the palette's filter has become a path rather than a command name.
///
/// A separator settles it. So does a name that exists on disk: no command is
/// a file, and `/tmp` or `/Users` typed alone is a path the user is about to
/// finish, not a typo of a command.
fn filter_is_path(input: &str) -> bool {
    if input.is_empty() {
        return false;
    }
    if input.contains('/') || input.contains('\\') {
        return true;
    }
    std::path::Path::new(&format!("/{input}")).exists() || std::path::Path::new(input).exists()
}

/// Whether `text` is a slash command rather than a message that begins with a
/// path.
///
/// A command's first token is a name: no path separator, no file on disk. That
/// is what tells `/tmp/1ED92789-….jpg` (a dragged or pasted absolute path) from
/// `/import`, `/model gpt` or `/<skill>`. Everything that dispatches commands
/// asks this first, so a path can never reach a handler.
pub fn is_slash_command(text: &str) -> bool {
    let Some(rest) = text.trim_start().strip_prefix('/') else {
        return false;
    };
    let token = rest.split_whitespace().next().unwrap_or("");
    if token.is_empty() || token == "." || token == ".." {
        return false;
    }
    if !token
        .chars()
        .all(|c| c.is_alphanumeric() || matches!(c, ':' | '_' | '-'))
    {
        return false;
    }
    !std::path::Path::new(&format!("/{token}")).exists()
}

/// Installed skills as palette rows: `/<name>` and a one-line description,
/// discovered exactly as `/skills` lists them. Read once when the palette
/// opens, never per keystroke.
pub fn skill_entries() -> Vec<(String, String)> {
    let dd = crate::terminal::data_dir();
    let roots = crate::skills::extra_roots();
    let skills =
        pantheon_exec::skills::discover_skills_ext(&dd, &crate::skills::project_root(), &roots);
    skills
        .into_iter()
        .map(|s| {
            let desc: String = if s.meta.description.trim().is_empty() {
                s.meta.origin.to_string()
            } else {
                s.meta.description.chars().take(60).collect()
            };
            (format!("/{}", s.meta.name), desc)
        })
        .collect()
}

/// Tab completion for commands that take a name from a known set:
/// `/model <id>`, `/theme <name>`, `/skills <filter>`.
#[derive(Debug, Clone)]
pub struct ArgComplete {
    /// command being completed, bare (`/model`)
    pub command: &'static str,
    /// provider argument, only for `/model`, and only when the operator
    /// typed it; preserved on insert
    pub provider: Option<String>,
    /// unfiltered candidates
    pub candidates: Vec<String>,
    /// one-line hint per candidate (context window, run title, ...); empty
    /// string = none. Same length as `candidates`.
    pub hints: Vec<String>,
    /// into the filtered list
    pub sel: usize,
}

impl ArgComplete {
    /// Indices into `candidates` that match `prefix`, in candidate order, so
    /// hints stay aligned.
    fn filtered(&self, prefix: &str) -> Vec<usize> {
        let p = prefix.trim().to_ascii_lowercase();
        self.candidates
            .iter()
            .enumerate()
            .filter(|(_, m)| m.to_ascii_lowercase().starts_with(&p))
            .map(|(i, _)| i)
            .collect()
    }

    fn hint_for(&self, index: usize) -> &str {
        self.hints.get(index).map(String::as_str).unwrap_or("")
    }

    /// Selection clamped to the filtered list: typing more narrows it, and a
    /// stale index must not point past the end.
    fn effective_sel(&self, prefix: &str) -> usize {
        let n = self.filtered(prefix).len();
        if n == 0 {
            0
        } else {
            self.sel.min(n - 1)
        }
    }

    /// The composer text after accepting the selected row, preserving a
    /// provider the operator already typed on `/model`.
    fn insert_text(&self, prefix: &str) -> Option<String> {
        let hits = self.filtered(prefix);
        let idx = *hits.get(self.effective_sel(prefix))?;
        let hit = self.candidates.get(idx)?;
        Some(match (self.command, &self.provider) {
            ("/model", Some(p)) => format!("/model {p} {hit}"),
            (cmd, _) => format!("{cmd} {hit}"),
        })
    }
}

/// Inline selectors are small popovers for short value picks. Unlike the
/// full-screen `/model` browser and `/sessions` views, they keep the
/// transcript in place and apply the highlighted choice on Enter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InlineSelectKind {
    Reasoning,
    Theme,
}

/// What a structured panel lists. Panels are full-screen navigable views
/// with an action per row; inline selectors only pick a value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanelKind {
    Plugins,
    Tools,
    /// `/import`: a pickable list, either the harnesses that have readable
    /// sessions here (bare `/import`) or one harness's sessions
    /// (`/import <harness>`). Distinct from the other two because its rows
    /// act on the transcript (a handoff turn), not on a registry.
    Import,
    /// `/skills`: a read-only list of installed skills. Enter puts
    /// `/<name> ` in the composer, so running one is the same as typing it.
    Skills,
}

/// One row of a panel. `action` is `None` for read-only rows.
#[derive(Debug, Clone)]
pub struct PanelRow {
    pub label: String,
    pub detail: String,
    pub note: String,
    pub action: Option<String>,
}

#[derive(Debug, Clone)]
pub struct PanelState {
    pub kind: PanelKind,
    pub title: String,
    pub rows: Vec<PanelRow>,
    pub sel: usize,
    pub status: String,
}

impl PanelState {
    fn move_sel(&mut self, n: isize) {
        if self.rows.is_empty() {
            self.sel = 0;
            return;
        }
        let next = self.sel as isize + n;
        self.sel = next.clamp(0, self.rows.len() as isize - 1) as usize;
    }
}

/// One row of an inline selector. `value` is the canonical spelling passed to
/// the handler; `hint` is the one-line explanation shown beside it.
#[derive(Debug, Clone)]
pub struct InlineOption {
    pub value: String,
    pub hint: String,
}

#[derive(Debug, Clone)]
pub struct InlineSelect {
    pub kind: InlineSelectKind,
    pub title: &'static str,
    pub options: Vec<InlineOption>,
    pub sel: usize,
}

impl InlineSelect {
    fn move_sel(&mut self, n: isize) {
        if self.options.is_empty() {
            self.sel = 0;
            return;
        }
        let next = self.sel as isize + n;
        self.sel = next.clamp(0, self.options.len() as isize - 1) as usize;
    }
}

/// Commands whose arguments `Tab` completes, so the composer keeps the space
/// that opens their popup. `takes_args` and `arg_completion_query` read the
/// same list: a command Tab offers arguments for is a command that takes
/// them, whichever table it came from.
const COMPLETION_COMMANDS: [&str; 6] = [
    "/model", "/theme", "/skills", "/agent", "/resume", "/restore",
];

/// Commands whose first argument is one of a fixed set of verbs. Completion
/// covers that first token only: later arguments are names, ids or free text
/// (`/project set work`, `/design bind brand`), which no table here can guess.
const VERB_COMMANDS: &[(&str, &[&str])] = &[
    (
        "/reasoning",
        &[
            "off",
            "minimal",
            "low",
            "medium",
            "high",
            "xhigh",
            "max",
            "budget",
            "directives",
        ],
    ),
    (
        "/set",
        &[
            "max_turns",
            "max_tool_calls",
            "max_delegate_depth",
            "max_tokens",
        ],
    ),
    ("/nightly", &["on", "off", "status"]),
    ("/reflect", &["on", "off", "status"]),
    ("/consolidate", &["status", "--dry-run"]),
    ("/export", &["md", "json"]),
    (
        "/design",
        &[
            "list", "types", "read", "write", "gate", "critic", "knobs", "versions", "restore",
            "system", "export",
        ],
    ),
    // The harnesses `/import` can read. Kept as the completion table the
    // two-stage picker and `/import <harness>` both accept; a source the
    // picker lists but this line misses would be unreachable by typing.
    (
        "/import",
        &[
            "claude", "codex", "opencode", "openclaw", "hermes", "omp", "codebuff", "aider",
        ],
    ),
    ("/plugins", &["search", "import"]),
    ("/plugin", &["import", "search"]),
    ("/project", &["new", "set", "clear", "list", "move"]),
    // The criteria and iteration forms left the palette, so the verbs are
    // reachable by typing the command and pressing Tab.
    ("/goal", &["clear", "iterations", "criteria"]),
    // `/swarm tree` is a report; `new` and `retry` are the forms that act.
    ("/swarm", &["new", "retry", "tree"]),
    ("/worktree", &["move", "list", "path"]),
    ("/oauth", &["status", "logout", "login"]),
    ("/mcp", &["reload"]),
    ("/tools", &["reload"]),
];

/// Parse the composer text as an argument-completion context: the command,
/// the provider argument already typed (only `/model`), and the prefix being
/// completed. A bare command (no trailing space) is not a context - Tab then
/// keeps its existing meaning.
pub fn arg_completion_query(text: &str) -> Option<(&'static str, Option<String>, String)> {
    if text.contains('\n') {
        return None;
    }
    for cmd in COMPLETION_COMMANDS {
        let rest = match text.strip_prefix(cmd).and_then(|r| r.strip_prefix(' ')) {
            Some(r) => r,
            None => continue,
        };
        let rest = rest.trim_start();
        if cmd != "/model" {
            return Some((cmd, None, rest.trim().to_string()));
        }
        if rest.is_empty() {
            return Some((cmd, None, String::new()));
        }
        return Some(match rest.split_once(char::is_whitespace) {
            Some((p, m)) if !p.trim().is_empty() => {
                (cmd, Some(p.trim().to_string()), m.trim().to_string())
            }
            _ => (cmd, None, rest.trim().to_string()),
        });
    }
    for (cmd, _verbs) in VERB_COMMANDS {
        if let Some(rest) = text.strip_prefix(cmd).and_then(|r| r.strip_prefix(' ')) {
            // Only the verb token is completable; once the operator is past
            // it (a space follows the token) the next argument is a name or
            // free text, and guessing would be worse than silence.
            if rest.contains(char::is_whitespace) {
                return None;
            }
            return Some((cmd, None, rest.trim().to_string()));
        }
    }
    None
}

/// One-line hint for a `/resume` row: the run's title when it has one,
/// otherwise its status and age - a wall of bare run ids (or a wall of
/// "failed") tells the operator nothing about which run to pick.
pub fn run_completion_hint(title: Option<String>, status: &str, created_ms: i64) -> String {
    if let Some(t) = title.filter(|t| !t.trim().is_empty()) {
        return t;
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    let secs = ((now - created_ms) / 1000).max(0);
    let age = if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        format!("{}m", secs / 60)
    } else if secs < 86_400 {
        format!("{}h", secs / 3600)
    } else {
        format!("{}d", secs / 86_400)
    };
    format!("{status} · {age} ago")
}

/// Theme names, from the same registry `/theme` validates against.
pub fn theme_completion_candidates() -> Vec<String> {
    crate::session::theme::Theme::all_names()
        .iter()
        .map(|n| n.to_string())
        .collect()
}

/// Reasoning levels offered by the active model, not a universal list.
///
/// The catalog is the source of truth: a known model that cannot reason only
/// offers `off`; a provider's `reasoning_map` names the exact levels it
/// accepts; otherwise the wire format sets a conservative set. Unknown models
/// get the common levels because their capabilities genuinely are not known.
pub fn reasoning_options(provider: &str, model: &str) -> Vec<InlineOption> {
    let option = |value: &str, hint: &str| InlineOption {
        value: value.to_string(),
        hint: hint.to_string(),
    };
    let meta = pantheon_providers::catalog::model_meta(provider, model);
    if pantheon_providers::catalog::model_known(provider, model) && !meta.reasoning {
        return vec![option("off", "this model does not support reasoning")];
    }
    let provider_meta = pantheon_providers::catalog::provider(provider);
    let api_mode = provider_meta.as_ref().map(|p| p.api_mode);
    let mapped = provider_meta
        .as_ref()
        .filter(|p| !p.reasoning_map.is_empty())
        .map(|p| &p.reasoning_map);
    let levels: Vec<(&str, String)> = match mapped {
        Some(map) => ["minimal", "low", "medium", "high", "xhigh", "max"]
            .into_iter()
            .filter(|level| map.contains_key(*level))
            .map(|level| {
                let hint = map
                    .get(level)
                    .map(|wire| format!("sent as {wire}"))
                    .unwrap_or_default();
                (level, hint)
            })
            .collect(),
        None => match api_mode {
            Some(pantheon_providers::catalog::ApiMode::OpenAi) => ["low", "medium", "high"]
                .into_iter()
                .map(|level| (level, String::new()))
                .collect(),
            Some(pantheon_providers::catalog::ApiMode::Anthropic) => {
                ["minimal", "low", "medium", "high", "xhigh", "max"]
                    .into_iter()
                    .map(|level| (level, String::new()))
                    .collect()
            }
            _ => ["low", "medium", "high", "max"]
                .into_iter()
                .map(|level| (level, String::new()))
                .collect(),
        },
    };
    let hints = [
        ("minimal", "lightest (budget wires use the minimum)"),
        ("low", "a little more thought"),
        ("medium", "balanced"),
        ("high", "more thought, slower and costlier"),
        ("xhigh", "Codex-style extra high"),
        ("max", "as much as the window allows"),
    ];
    let mut out = vec![option("off", "provider default (no effort sent)")];
    for (level, mapped_hint) in levels {
        let hint = if mapped_hint.is_empty() {
            hints
                .iter()
                .find(|(name, _)| *name == level)
                .map(|(_, h)| *h)
                .unwrap_or("")
        } else {
            mapped_hint.as_str()
        };
        out.push(option(level, hint));
    }
    out
}

/// Open the one model picker: first the providers that have a key on file,
/// then (on Enter) that provider's own live model list.
///
/// This is `/model`, and there is no second spelling: one picker cannot
/// drift into two different lists.
fn open_model_picker(state: &mut TuiState) {
    let data_dir = crate::terminal::data_dir();
    let mut keyed = live::keyed(&data_dir);
    if keyed.is_empty() {
        // The fix belongs here, not in another command: the provider and key
        // screens run in place, and the picker continues once a key landed.
        if !crate::setup_wizard::pick_provider_key(&data_dir) {
            state.add_status("no provider has a key on file; nothing changed".into());
            return;
        }
        keyed = live::keyed(&data_dir);
        if keyed.is_empty() {
            state.add_status("the key was saved; reopen /model to pick a model".into());
            return;
        }
    }
    let rows: Vec<ModelRow> = keyed
        .iter()
        .map(|p| ModelRow {
            provider_id: p.id.clone(),
            provider_label: p.label.clone(),
            model_id: String::new(),
            ctx: None,
        })
        .collect();
    state.providers = Some(provider_rows(&rows));
    state.providers_input.clear();
    state.providers_sel = 0;
    state.models_close();
}

fn theme_options(state: &TuiState) -> Vec<InlineOption> {
    crate::session::theme::Theme::all_names()
        .iter()
        .map(|name| InlineOption {
            value: (*name).to_string(),
            hint: if *name == state.theme.name {
                "current".into()
            } else {
                String::new()
            },
        })
        .collect()
}

/// `/theme [name]`: pick a theme, or set one and save it for new sessions.
///
/// `arg` is what follows `/theme`. The inline picker, a typed name and the
/// tests all reach the same code, and a change is announced once
/// ([`TuiState::announce`]) instead of printed as two rows.
pub fn do_theme(state: &mut TuiState, arg: &str, data_dir: &std::path::Path) {
    let arg = arg.trim();
    if arg.is_empty() {
        let options = theme_options(state);
        let sel = options
            .iter()
            .position(|o| o.value == state.theme.name)
            .unwrap_or(0);
        state.inline_select = Some(InlineSelect {
            kind: InlineSelectKind::Theme,
            title: "Theme",
            options,
            sel,
        });
        return;
    }
    if !state.set_theme(arg) {
        state.add_status(format!(
            "unknown theme '{arg}'; try: {}",
            theme::Theme::all_names().join(", ")
        ));
        return;
    }
    let applied = state.theme.name;
    match theme::save_theme(data_dir, applied) {
        Ok(()) => state.announce_command(
            "/theme",
            format!("Set the theme to {applied} and saved it for new sessions"),
        ),
        Err(e) => state.add_status(format!(
            "Set the theme to {applied} for this session; saving it failed: {}",
            e.cause
        )),
    }
}

/// `/queue [mode]`: say or set what a message sent mid-turn does.
///
/// `arg` is what follows `/queue`. Bare is a report and announces nothing; a
/// mode is a change, and says what it now is.
pub fn do_queue(state: &mut TuiState, arg: &str) {
    let arg = arg.trim();
    if arg.is_empty() {
        state.add_status(format!("queue mode: {}", state.queue_mode.as_str()));
        state.add_status(
            "steer folds text into the running turn; followup queues the newest (replacing); collect merges a burst into one turn; interrupt cancels and runs this next"
                .to_string(),
        );
        return;
    }
    match pantheon_api::config::QueueMode::parse(arg) {
        Some(mode) => {
            state.queue_mode = mode;
            state.announce(format!(
                "Set the queue mode to {} (this session)",
                mode.as_str()
            ));
        }
        None => state.add_status("usage: /queue steer|followup|collect|interrupt".to_string()),
    }
}

/// Installed skill names, discovered exactly as `/skills` lists them.
pub fn skill_completion_candidates() -> Vec<String> {
    let dd = crate::terminal::data_dir();
    let roots = crate::skills::extra_roots();
    let mut names: Vec<String> =
        pantheon_exec::skills::discover_skills_ext(&dd, &crate::skills::project_root(), &roots)
            .into_iter()
            .map(|s| s.meta.name)
            .collect();
    names.sort();
    names.dedup();
    names
}

/// Candidates for one completion context that do not need live session
/// state. `/agent` and `/resume` are resolved in `tui_loop`, where the
/// session and its ledger are at hand.
pub fn arg_completion_candidates(command: &str, provider: Option<&str>) -> Vec<String> {
    if let Some((_, verbs)) = VERB_COMMANDS.iter().find(|(c, _)| *c == command) {
        return verbs.iter().map(|v| v.to_string()).collect();
    }
    match command {
        // Providers, not models: the model ids are fetched when the picker
        // opens, so completion cannot offer an id nobody listed.
        "/model" => {
            let _ = provider;
            live::keyed(&crate::terminal::data_dir())
                .into_iter()
                .map(|p| p.id)
                .collect()
        }
        "/theme" => theme_completion_candidates(),
        "/skills" => skill_completion_candidates(),
        _ => Vec::new(),
    }
}

/// One row of the `/permissions` panel: a capability plus the decision it
/// currently resolves to, and whether that decision differs from the policy
/// the panel opened on (a rule the user owns, not the `[tools]` selection's).
#[derive(Debug, Clone)]
pub struct PermissionRow {
    pub capability: Capability,
    /// `None` = no rule anywhere for this capability, so it falls to the
    /// policy default (deny). The `[tools]` selection writes a rule for
    /// every fixed capability, so a fixed row normally carries one.
    pub decision: Option<Decision>,
    /// true = the decision differs from the one this capability had when the
    /// panel opened
    pub overridden: bool,
}

/// `/permissions` panel: the capability rule list plus a read-only summary
/// of the deny-only hard blocks.
///
/// The panel edits the *live session* policy as you go (space cycles a
/// decision) and writes `policy.toml` on save, so the change survives the
/// session; nothing is written until `s` is pressed.
#[derive(Debug)]
pub struct PermissionsPanel {
    /// filter text over capability tokens/labels
    pub input: String,
    /// into the *filtered* rule list
    pub sel: usize,
    /// edits made this open, as they will be written. `None` = no changes.
    pub draft: Option<Policy>,
    /// the policy the panel opened on, for the "N changed" count and for
    /// reverting a single row to its inherited decision
    pub baseline: Policy,
}

impl PermissionsPanel {
    pub fn new(policy: Policy) -> Self {
        Self {
            input: String::new(),
            sel: 0,
            draft: None,
            baseline: policy,
        }
    }

    /// The policy the panel is currently showing: the draft while it has
    /// edits, else the baseline.
    pub fn working(&self) -> &Policy {
        self.draft.as_ref().unwrap_or(&self.baseline)
    }

    /// Mutable draft, created from the baseline on first edit so an
    /// unmodified panel can never write a file that differs from what was
    /// already there.
    fn edit(&mut self) -> &mut Policy {
        self.draft.get_or_insert_with(|| self.baseline.clone())
    }

    /// Cycle the selected row's decision (space): allow -> approval -> deny
    /// -> allow. Always records an explicit rule, even when the new decision
    /// equals the inherited one, because the intent of the keypress is "pin
    /// this capability here", not "maybe unset it".
    pub fn cycle_selected(&mut self) -> Option<(Capability, Decision)> {
        let rows = self.rows();
        let row = rows.get(self.sel)?;
        let current = row
            .decision
            .unwrap_or_else(|| self.working().check(&row.capability));
        // Locked harness boundaries cannot be cycled into another decision.
        if current == Decision::Forbidden {
            return None;
        }
        let next = current.next();
        let cap = row.capability.clone();
        self.edit().rules_insert(cap.clone(), next);
        Some((cap, next))
    }

    /// Reset the selected row to the decision the panel opened on. The
    /// `[tools]` selection already writes a rule per fixed capability, so
    /// dropping the rule would fall back to the policy's own default (deny)
    /// rather than to what the selection gave: the reset pins the opening
    /// decision instead.
    pub fn clear_selected(&mut self) -> Option<(Capability, Decision)> {
        let rows = self.rows();
        let row = rows.get(self.sel)?;
        let cap = row.capability.clone();
        let decision = self.baseline.decision_for(&cap).unwrap_or(Decision::Deny);
        self.edit().rules_insert(cap.clone(), decision);
        Some((cap, decision))
    }

    /// Every capability the panel lists: the union of the fixed set and
    /// whatever the working policy has rules for (so an `Other(..)` rule
    /// someone added by hand is editable too), sorted by token.
    pub fn rows(&self) -> Vec<PermissionRow> {
        let working = self.working();
        let mut caps: Vec<Capability> = Capability::all_fixed();
        for (cap, _) in working.entries() {
            if !caps.contains(&cap) {
                caps.push(cap);
            }
        }
        caps.sort_by_key(|c| c.token());
        let f = self.input.to_lowercase();
        caps.into_iter()
            .filter(|c| {
                f.is_empty()
                    || c.token().to_lowercase().contains(&f)
                    || c.label().to_lowercase().contains(&f)
            })
            .map(|cap| {
                let decision = working.decision_for(&cap);
                // A rule the user owns is one that differs from the policy
                // the panel opened on; the `[tools]` selection's own rules
                // are the baseline, not an override.
                let overridden = decision.is_some() && decision != self.baseline.decision_for(&cap);
                PermissionRow {
                    capability: cap,
                    decision,
                    overridden,
                }
            })
            .collect()
    }

    /// how many capabilities differ from the policy the panel opened on
    pub fn change_count(&self) -> usize {
        match &self.draft {
            None => 0,
            Some(draft) => {
                let mut caps: Vec<Capability> = Capability::all_fixed();
                for (cap, _) in draft.entries() {
                    caps.push(cap);
                }
                caps.sort_by_key(|c| c.token());
                caps.dedup();
                caps.iter()
                    .filter(|cap| draft.check(cap) != self.baseline.check(cap))
                    .count()
            }
        }
    }

    pub fn move_sel(&mut self, n: isize) {
        let len = self.rows().len();
        if len == 0 {
            self.sel = 0;
            return;
        }
        let sel = self.sel as isize + n;
        self.sel = sel.clamp(0, len as isize - 1) as usize;
    }
}

/// A single block in the conversation transcript.
#[derive(Debug, Clone)]
// ToolCall is bigger than the other variants on purpose - it holds the whole
// tool card inline. boxing it means touching every construction/match site for
// a marginal layout win. not worth it.
#[allow(clippy::large_enum_variant)]
pub enum BlockKind {
    UserMessage(String),
    AssistantMessage(String),
    /// reasoning trace, rendered as a collapsible `◇ Thought` row via
    /// [`crate::transcript::ThoughtView`]; live block stays expanded, settled
    /// ones collapse until clicked. `duration` runs from first delta to the
    /// first non-reasoning event (`settle_thinking`); `None` while streaming
    /// and for imported traces, never a made-up number.
    Thinking {
        text: String,
        expanded: bool,
        /// renderer expands the live block even with `expanded = false`, so
        /// without this flag clicking to shut the live block did nothing until
        /// the next block landed.
        user_collapsed: bool,
        duration: Option<std::time::Duration>,
    },
    /// tool card, running until the matching completion sets `ok`. `name` is
    /// the registry id (`shell`), UI shows the display name. `tokens` freezes
    /// the session count at completion; `expanded` toggles detail; `output`
    /// holds shell stdout as a collapsible `$ cmd` card.
    ///
    /// no stall label on purpose: elapsed time doesn't prove a tool is stuck.
    /// the watchdog only advances at turn boundaries and kills on a failed
    /// ledger probe, so there's nothing renderable; ToolOutput events get
    /// dropped, so there's no per-tool last-output timestamp either. need a
    /// runtime event before we can show one.
    ToolCall {
        name: String,
        args: String,
        ok: Option<bool>,
        call_id: String,
        started: Option<std::time::Instant>,
        duration: Option<std::time::Duration>,
        error: Option<String>,
        tokens: Option<u32>,
        expanded: bool,
        output: Vec<String>,
    },
    /// one delegation group: all agents from the same parent tool call
    /// (`call_id`) share a block, and `agents` is the only place its rows
    /// render from - the renderer never reads the global `SubAgentRecord`
    /// registry under a Swarm block, so no dupes. no call id -> one block
    /// per agent.
    Swarm {
        call_id: Option<String>,
        agents: Vec<SwarmAgent>,
    },
    /// one message a subagent or peer agent delivered (`AgentMessageDelivered`).
    /// Its own block, labelled with the sender, so agent-to-agent traffic never
    /// reads as the main agent speaking and never hides inside a count.
    AgentNote {
        sender: String,
        /// free-form kind from the runtime (`result`, `progress`, ...)
        kind: String,
        text: String,
    },
    Status(String),
    /// live todo card, inline in the transcript (`todo_card_lines`). only while
    /// the sidebar is hidden - wide mode lets the sidebar own this. one block,
    /// updated in place; gone when the list empties or the sidebar comes back.
    Todos(Vec<crate::todo_card::TodoCardItem>),
    /// finished `/btw` task, labeled with its prompt. its own card so a result
    /// landing mid-turn doesn't read as the main agent speaking.
    BgResult {
        task_id: u64,
        label: String,
        output: String,
        ok: bool,
    },
    /// inline diff from pre-tool snapshots at ToolCompleted. red/green, no
    /// ledger effect. long diffs hide behind an `(N more lines)` expander -
    /// click the header to toggle.
    Diff {
        lines: Vec<crate::diffview::DiffLine>,
        expanded: bool,
    },
    /// amber decision point; the intent text above stays calm. `decision`
    /// collapses it to a dim one-line marker once resolved.
    Approval {
        tool: String,
        sentence: String,
        target: String,
        decision: Option<bool>,
    },
    /// completion claims the finished turn could not back with a probe
    /// (see [`verify_gate`]): a test/build/deploy claim with no such command
    /// in the turn, a "should work" guess, or a done claim after an edit with
    /// nothing run. Amber, collapsed to nothing once the next turn starts?
    /// No - it stays, because the claim stays in the transcript above it.
    VerifyGate(Vec<verify_gate::Finding>),
    /// clarify question (`ask_user`). cyan `?`, never amber; `answered`
    /// collapses it.
    Clarify {
        question: String,
        options: Vec<String>,
        answered: Option<String>,
    },
    /// echo + titled result block; `/help` is a two-column table.
    Command {
        cmd: String,
        lines: Vec<String>,
        failed: bool,
    },
    /// destructive slash awaiting confirmation (`/clear`), amber like
    /// Approval; `decided` collapses it.
    Confirm {
        label: String,
        sentence: String,
        decided: Option<bool>,
    },
    /// which provider/model failed, classified error kind + message, and
    /// what the chain did next. rate limits use the warning tone so quota
    /// trouble doesn't look like a dead provider.
    ProviderError {
        provider: String,
        model: String,
        kind: ProviderErrorKind,
        message: String,
        fallback: FallbackOutcome,
    },
    /// agent-published structured UI (`render_ui`, `pantheon_api::ui`),
    /// drawn by `ui_render`. `revision` guards against out-of-order
    /// `UiUpdated` replays regressing the view.
    Ui {
        ui_id: String,
        revision: u64,
        document: pantheon_api::ui::UiDocument,
    },
}

/// what the fallback chain did after a provider failure
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FallbackOutcome {
    /// fallback engaged; this provider/model is active now
    Engaged { provider: String, model: String },
    /// retryable, but nothing left to try
    Exhausted,
    /// not retryable, so no fallback was attempted
    NotRetryable,
    /// retrying the same provider/model: retry `attempt`/`max_attempts` after
    /// `wait_secs`. card stays live - each `RetryAttempt` updates its line
    /// in place ("retrying 2/3"), no frozen screen.
    Retrying {
        attempt: u32,
        max_attempts: u32,
        wait_secs: u64,
    },
    /// retry `attempt`/`max_attempts` succeeded. keep the trail instead of
    /// going silent or stuck on "retrying n/3".
    Recovered { attempt: u32, max_attempts: u32 },
}

/// retryable failure waiting on the chain's verdict. next event resolves it:
/// `RetryAttempt`, `Fallback`, `Exhausted`, or `Attempt` on the same model
/// (stacked key rotating, not a chain move). non-retryable failures render
/// right away too - a TUI attached mid-chain may never see the verdict, and
/// failures shouldn't be silent.
struct PendingProviderFailure {
    provider: String,
    model: String,
    kind: ProviderErrorKind,
    message: String,
    code: String,
    /// live card index, if on screen. verdicts update in place; rewind can
    /// truncate, so verify before each update.
    card_index: Option<usize>,
    /// set by `RetryAttempt`: the next `Attempt` here is a retry, not a
    /// stacked-key rotation.
    retrying: bool,
    /// last `(attempt, max_attempts)` for the recovered line
    last_retry: Option<(u32, u32)>,
}

#[derive(Debug, Clone)]
pub struct TranscriptBlock {
    pub kind: BlockKind,
}

/// one agent in a [`BlockKind::Swarm`] block, owned by the block. status
/// reuses [`activity::SubAgentStatus`] so transcript and sidebar don't end
/// up with two status vocabularies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwarmAgent {
    pub name: String,
    pub status: activity::SubAgentStatus,
    /// when the spawn was seen (local clock), for the row's elapsed time
    pub spawned_ms: u64,
    pub finished_ms: Option<u64>,
    /// the child run this delegation created, when the runtime knew it
    pub child_run_id: Option<String>,
}

impl SwarmAgent {
    pub fn elapsed_ms(&self) -> u64 {
        self.finished_ms
            .unwrap_or_else(bg::now_ms)
            .saturating_sub(self.spawned_ms)
    }
}

/// feed an `AgentSpawned` into the Swarm blocks. pure over the block list so
/// tests can pin grouping without a live feed. call id -> join (or create) the
/// matching block and append the agent once, which collapses the engine +
/// runtime double-announce; no call id -> its own single-agent block.
pub fn swarm_spawn(
    blocks: &mut Vec<TranscriptBlock>,
    call_id: Option<String>,
    child_run_id: Option<String>,
    agent: &str,
) {
    let name = agent.trim();
    if name.is_empty() {
        return;
    }
    let spawned_ms = bg::now_ms();
    if let Some(cid) = &call_id {
        if let Some(block) = blocks.iter_mut().rev().find(|b| {
            matches!(&b.kind, BlockKind::Swarm { call_id: c, .. } if c.as_deref() == Some(cid.as_str()))
        }) {
            if let BlockKind::Swarm { agents, .. } = &mut block.kind {
                if !agents.iter().any(|a| a.name == name) {
                    agents.push(SwarmAgent {
                        name: name.to_string(),
                        status: activity::SubAgentStatus::Running,
                        spawned_ms,
                        finished_ms: None,
                        child_run_id,
                    });
                }
            }
            return;
        }
    }
    blocks.push(TranscriptBlock {
        kind: BlockKind::Swarm {
            call_id,
            agents: vec![SwarmAgent {
                name: name.to_string(),
                status: activity::SubAgentStatus::Running,
                spawned_ms,
                finished_ms: None,
                child_run_id,
            }],
        },
    });
}

/// feed an `AgentCompleted` into the Swarm blocks: flip to Done. with a call
/// id, only that call's block; without one, the newest running row of that
/// name. unknown agents are a no-op, never a new row.
pub fn swarm_complete(blocks: &mut [TranscriptBlock], call_id: Option<&str>, agent: &str) {
    let name = agent.trim();
    if name.is_empty() {
        return;
    }
    let target = blocks.iter_mut().rev().find(|b| match &b.kind {
        BlockKind::Swarm { call_id: c, agents } => {
            call_id.is_some() && c.as_deref() == call_id
                || call_id.is_none()
                    && agents
                        .iter()
                        .any(|a| a.name == name && a.status == activity::SubAgentStatus::Running)
        }
        _ => false,
    });
    if let Some(block) = target {
        if let BlockKind::Swarm { agents, .. } = &mut block.kind {
            let now = bg::now_ms();
            if let Some(a) = agents
                .iter_mut()
                .rev()
                .find(|a| a.name == name && a.status == activity::SubAgentStatus::Running)
            {
                a.status = activity::SubAgentStatus::Done;
                a.finished_ms = Some(now);
            }
        }
    }
}

/// Model row: provider/model pair + catalog context window (`None` = ?,
/// unknown). empty `model_id` means a provider with no curated models;
/// Enter on it explains how to switch with an explicit id.
#[derive(Debug, Clone)]
pub struct ModelRow {
    pub provider_id: String,
    pub provider_label: String,
    pub model_id: String,
    pub ctx: Option<u32>,
}

/// Provider picker row: label, id to drill into its models, and
/// curated model count (0 = nothing in the catalog yet).
#[derive(Debug, Clone)]
pub struct ProviderRow {
    pub provider_id: String,
    pub provider_label: String,
    pub model_count: usize,
}

/// A pending rewind confirmation: the last turn the operator could roll
/// back to, captured while the session is idle. Confirming appends a
/// `TurnRewound` marker to the ledger (history is never rewritten) and
/// truncates the live transcript view back to the pre-turn state. Replay
/// honors the marker, so a resumed session never sees the rewound turns.
#[derive(Debug, Clone)]
pub struct RewindOffer {
    /// 1-based turn number being rewound.
    pub turn_no: usize,
    /// Block index of the turn's user message in `TuiState::blocks`.
    pub block_index: usize,
    /// First line of the discarded user message, for the confirm prompt.
    pub preview: String,
}

/// A `/goal` objective with its iteration budget. Each agent turn
/// started while a goal is active consumes one iteration; at the cap
/// the TUI refuses new turns until the user raises or clears the goal.
#[derive(Debug, Clone, Default)]
pub struct ActiveGoal {
    pub text: String,
    pub iterations_used: u32,
    pub max_iterations: u32,
    /// ideal-state criteria mirrored from the runtime goal; each carries its
    /// probe and (once met) the evidence that met it
    pub criteria: Vec<pantheon_api::goal::GoalCriterion>,
}

/// parked `ask_user` question: what the clarify card shows and what
/// the answer keys resolve.
#[derive(Debug, Clone)]
pub struct ClarifyRequest {
    pub call_id: String,
    pub question: String,
    pub options: Vec<String>,
}

/// form fill in progress: operator answers the fields one at a time in the
/// composer. `values` holds validated entries; `index` is the current field.
pub struct FormFill {
    pub ui_id: String,
    pub revision: u64,
    pub node_id: String,
    pub action_id: String,
    pub title: String,
    pub fields: Vec<pantheon_api::ui::FormField>,
    pub index: usize,
    pub values: serde_json::Map<String, serde_json::Value>,
}

impl FormFill {
    fn current(&self) -> Option<&pantheon_api::ui::FormField> {
        self.fields.get(self.index)
    }

    /// prompt above the composer for the current field
    fn prompt(&self) -> String {
        match self.current() {
            None => "form complete".to_string(),
            Some(f) => {
                let total = self.fields.len();
                let n = self.index + 1;
                let type_hint = match &f.field_type {
                    pantheon_api::ui::FieldType::Text => "text",
                    pantheon_api::ui::FieldType::LongText => "long text",
                    pantheon_api::ui::FieldType::Number => "number",
                    pantheon_api::ui::FieldType::Boolean => "true/false",
                    pantheon_api::ui::FieldType::Secret => "secret (masked)",
                    pantheon_api::ui::FieldType::Select { options } => {
                        return format!(
                            "form [{n}/{total}] {}: pick 1-{} ({}){}",
                            f.label,
                            options.len(),
                            options.join(", "),
                            if f.required { " *" } else { "" }
                        )
                    }
                };
                let req = if f.required { " *" } else { "" };
                let def = f
                    .default
                    .as_deref()
                    .map(|d| format!(" [default: {d}]"))
                    .unwrap_or_default();
                format!("form [{n}/{total}] {} ({type_hint}){req}{def}", f.label)
            }
        }
    }
}

/// parked approval: (scope, tool name, tool args). scope is
/// `call_id:tool:args`; name/args are parsed out so a re-entered session
/// can render the card without the live `last_tool`.
pub type ApprovalInfo = (String, String, String);

/// destructive slash awaiting confirmation (`/clear`), same amber
/// decision card as approvals with `[a]`/`[d]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfirmAction {
    ClearTranscript,
}

/// sidebar bottom card. auto-switches by context (Plan / new todos open
/// the todo view, Build the agent view); `^g` flips it manually.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SidebarView {
    #[default]
    Agent,
    Todo,
}

/// TUI session runtime state
pub struct TuiState {
    pub session_id: String,
    pub model: String,
    pub elapsed: Duration,
    pub start_time: Instant,
    /// cumulative tokens for the session, summed on each Usage event. This is
    /// the live number shown in the composer; unlike `tokens_used` it does not
    /// reset on each turn.
    pub session_tokens: u64,
    /// authoritative cumulative tokens (snapped on each Usage event)
    pub tokens_used: u32,
    /// live estimate of this turn's streamed tokens (chars / 4), added to
    /// session_tokens for the counter; snapped away when Usage lands
    pub turn_estimate: u32,
    pub tokens_max: u32,
    /// context warning threshold %, from `[tui] context_warn_pct` (80).
    /// composer `ctx NN%` and the sidebar meter share this one threshold.
    pub context_warn_pct: f64,
    pub cost_cents: u32,
    pub blocks: Vec<TranscriptBlock>,
    pub input: String,
    /// composer cursor as a char index into `input` (never bytes, so
    /// multi-byte text can't split). the composer used to be append-only,
    /// which made Left/Right/Home/End dead keys. always clamped on use, so
    /// a bare `input = …` only parks it at the end.
    pub input_cursor: usize,
    /// saved column for vertical moves: Up onto a short line then Down must
    /// return to the original column, not the short line's length. set on
    /// the first vertical move, cleared by any horizontal move/edit.
    pub composer_goal_col: Option<usize>,
    /// submitted messages, oldest first, for Up/Down recall. capped
    /// (`INPUT_HISTORY_CAP`); consecutive dupes stored once.
    pub input_history: Vec<String>,
    /// index into `input_history` while recalling; `None` = fresh draft.
    /// `input_history_draft` is what was in the composer when recall started,
    /// restored when recall walks past the newest entry.
    pub input_history_idx: Option<usize>,
    pub input_history_draft: String,
    pub scroll_offset: usize,
    pub ready: bool,
    pub shutting_down: bool,
    /// `/temp` asks the TUI to exit cleanly and relaunch itself with
    /// `--temporary`. Set only on an idle session.
    pub restart_temporary: bool,
    /// true when this session's ledger and memory are process-local.
    /// The exit summary uses it so temporary chats are never described
    /// as saved or resumable.
    pub temporary: bool,
    pub status_line: String,
    pub is_inputting: bool,
    /// set when a run parks on approval: (run_id, scope/call_id). drives the
    /// permission card; cleared by grant/deny.
    pub pending_approval: Option<(String, String)>,
    /// set when a run parks on a UI approval card: (run_id, ui_id, call_id).
    /// cleared by `Session::submit_ui_action`.
    pub pending_ui_approval: Option<(String, String, String)>,
    /// open secret entry form (`/secrets`): masked, never in the transcript
    /// or ledger. owns the keyboard while open.
    pub secrets_form: Option<crate::secrets_form::SecretsForm>,
    /// filling a published form field-by-field in the composer. owns all keys
    /// until submit (Enter on last) or cancel (Esc).
    pub form_fill: Option<FormFill>,
    /// retryable failure whose chain verdict hasn't arrived. resolved by the
    /// next Fallback/Exhausted/Attempt event; never rendered on its own, so
    /// the card can say whether a fallback engaged.
    pending_provider_failure: Option<PendingProviderFailure>,
    /// nightly pass finished with proposals pending. drives the reflection
    /// card; y approves all, n denies all.
    pub pending_reflect: Option<Vec<pantheon_nightly::Proposal>>,
    /// a nightly pass is running on its worker thread. stops overlapping
    /// passes from clobbering the pending-proposals file.
    pub reflect_running: bool,
    /// last tool that started (name, args) - the permission card needs it
    /// because ApprovalRequested only carries the opaque call id.
    pub last_tool: Option<(String, String)>,
    /// double-Esc: None = not interrupting, Some(t) = armed at t. the second
    /// Esc inside the window cancels the run.
    pub interrupt_armed_at: Option<Instant>,
    /// user confirmed; shows the canceled card
    pub interrupted: bool,
    /// /sessions overlay: Some(runs) while open. (run_id, status, created_ms,
    /// title, project), newest first.
    pub history: Option<Vec<pantheon_storage::RunListing>>,
    /// `/permissions` panel: Some(panel) while open. Owns the keyboard;
    /// edits land in the live session policy on save (`s`).
    pub permissions: Option<PermissionsPanel>,
    /// cached ledger runs for the session picker: open tabs first, parked
    /// (closed but resumable) after. refreshed with the tab bar so the
    /// sidebar never hits the DB per frame. newest first.
    pub parked_runs: Vec<pantheon_storage::RunListing>,
    /// live filter typed into the history overlay
    pub history_input: String,
    /// selected index into the filtered history list
    pub history_sel: usize,
    /// project of the session that opened the picker (`None` = unassigned).
    /// defaults to only this project; ctrl+a toggles all-projects.
    pub history_own_project: Option<String>,
    /// true = list every project, false = only `history_own_project`
    pub history_all_projects: bool,
    /// inline rename: Some((run_id, buffer)) while ctrl+r edits a title.
    /// Enter commits, Esc cancels.
    pub history_rename: Option<(String, String)>,
    /// model overlay: Some(rows) while open
    pub models: Option<Vec<ModelRow>>,
    /// live filter typed into the models overlay
    pub models_input: String,
    /// selected index into the filtered models list
    pub models_sel: usize,
    /// provider picker: Some(rows) while the /model provider list is open.
    /// picking one drills into `models` scoped to it; Esc in models returns
    /// here, Esc here closes both.
    pub providers: Option<Vec<ProviderRow>>,
    /// live filter typed into the provider picker
    pub providers_input: String,
    /// selected index into the filtered provider list
    pub providers_sel: usize,
    /// `@` file-mention picker: while set, keystrokes filter the file list
    /// instead of reaching the composer.
    pub mention: Option<crate::mentions::MentionPicker>,
    /// `/` palette: same keyboard ownership as the mention picker
    pub palette: Option<PaletteState>,
    /// Files named in the draft: a pasted path becomes a chip above the box
    /// and, when it is an image, an upload on send. Rescanned only when the
    /// draft changes, because measuring an image reads the file.
    pub composer_files: Vec<files::ComposerFile>,
    /// The draft `composer_files` was read from, so the rescan happens once
    /// per change instead of once per frame.
    pub composer_files_key: String,
    /// `/model ` Tab completion popup
    pub arg_complete: Option<ArgComplete>,
    /// Inline selector for `/reasoning`, `/model`, and `/theme`. Keeps the
    /// transcript visible while the user picks a short value.
    pub inline_select: Option<InlineSelect>,
    /// Structured panel for `/plugins` and `/tools`: a navigable list with an
    /// action per row.
    pub panel: Option<PanelState>,
    /// The activity model: session phase, execution phase and every pending
    /// interaction, reconciled once per frame by `sync_activity` and drawn by
    /// `state_view` above the composer. The flags below it stay the runtime
    /// facts it is derived from; this is what the screen and the keys read.
    pub activity: state::ActivityCenter,
    /// Set while the operator is choosing a trust scope for a parked
    /// approval's tool (`t` on the approval surface). The activity centre
    /// presents it as a selection; clearing it withdraws the pick.
    pub trust_choice: Option<String>,
    /// pre-tool file snapshots by tool call id, for inline diffs. taken at
    /// ToolStarted, consumed at ToolCompleted.
    pub pending_snaps: std::collections::HashMap<String, Vec<crate::diffview::FileSnapshot>>,
    /// current title: set by the title auxiliary (SessionTitled), by /name,
    /// and on resume.
    pub title: Option<String>,
    /// messages typed while a turn ran, keyed by run id. Enter queues instead
    /// of spawning a second loop; each fires when its run's turn ends. keying
    /// by run keeps a busy tab's text out of another tab's ledger.
    pub queued_messages: std::collections::HashMap<String, String>,
    /// What a message that arrives mid-turn does (`[runtime] queue_mode`,
    /// overridable per session with `/queue`).
    pub queue_mode: pantheon_api::config::QueueMode,
    /// run id of the turn in flight, if any. Esc interrupts this run (not the
    /// selected session) so a mid-turn resume can't retarget the interrupt.
    pub active_run: Option<String>,
    /// this turn's input tokens, latest Usage event. `None` until the provider
    /// reports - feeds the live status bar.
    pub turn_in: Option<u64>,
    /// this turn's output tokens, latest Usage event
    pub turn_out: Option<u64>,
    /// when the current turn started; drives tokens/sec. `None` while idle.
    pub turn_started_at: Option<Instant>,
    /// when the current thinking block started streaming; `settle_thinking`
    /// turns it into the block's `duration`. `None` while not reasoning.
    pub thinking_started_at: Option<Instant>,
    /// completed turns; status bar shows this + 1 while a turn runs
    pub turns_completed: u32,
    /// active `/goal`: objective + iteration budget. each `start_turn` uses
    /// one iteration; at the cap the TUI refuses new turns until the user
    /// raises (`/goal iterations N`) or clears (`/goal clear`) it. mirrored
    /// into the runtime session so the model keeps pursuing it across turns.
    pub goal: Option<ActiveGoal>,
    /// background-turn badge: set when a turn finishes while this tab isn't
    /// focused, cleared by `attention_clear` on refocus. completion never
    /// touches `input`/`is_inputting`, so a background finish can't steal
    /// input focus.
    pub attention: bool,
    /// badge text, e.g. "turn 3 finished"
    pub attention_note: Option<String>,
    /// Startup warnings from `pantheon_api::logging::notice`, as one line
    /// and the moment it arrived: a plugin directory that does not parse, a
    /// config entry that was ignored. Drawn by the activity strip and
    /// dropped when it expires, because a warning is news rather than a
    /// state, and the transcript is not a bulletin board.
    pub startup_warning: Option<(String, Instant)>,
    /// turn-timeline rail: `Some(nav)` while Ctrl+O/F2 is open
    pub timeline: Option<timeline::TimelineNav>,
    /// transcript search panel: `Some(panel)` while Ctrl+F is open. Typing
    /// filters `blocks` and Enter jumps the viewport to the selected hit.
    pub search: Option<search::SearchState>,
    /// last search, kept after the panel closes so `n`/`N` can walk the hits
    /// from the transcript without reopening it.
    pub last_search: Option<search::SearchState>,
    /// block to pin to the viewport top on the next render (set by timeline
    /// Enter); consumed by `render_transcript`.
    pub jump_to_block: Option<usize>,
    /// fullscreen draft editor: `Some(ed)` while Ctrl+E is open
    pub editor: Option<editor::DraftEditor>,
    /// pending double-Esc rewind confirmation. `y` confirms, `n`/Esc dismisses.
    pub rewind_offer: Option<RewindOffer>,
    /// session tabs, rebuilt from `ledger_list_runs`; refreshed on /new,
    /// resume, tab switch and turn completion so titles/badges stay current.
    pub tabs: crate::tabs::TabList,
    /// per-tab unsent drafts by run id. stashed on tab switch, restored on
    /// return - switching tabs never eats a draft.
    pub drafts: std::collections::HashMap<String, String>,
    /// explicit open-tab list (run ids in display order). opening a tab =
    /// opening a session; the ledger gives titles only, never membership.
    /// closing a tab parks the run - reopenable via /sessions.
    pub open_tabs: Vec<String>,
    /// sidebar visibility (`^b`): >=160 cols toggles the split sidebar; below
    /// it's hidden by default and `^b` opens a floating overlay instead.
    pub show_sidebar: bool,
    /// last observed terminal width, refreshed every frame before draw.
    /// layout decisions (split vs single column, inline todo card) read this
    /// instead of a stale/partial area.
    pub term_width: u16,
    /// narrow-terminal sidebar overlay (`^b` below 100 cols). always false
    /// unless toggled on - single-column never opens it by itself.
    pub sidebar_overlay: bool,
    /// sidebar bottom card. manual toggle (`^g`) - the operator picks.
    pub sidebar_view: SidebarView,
    /// last activity string ("Thinking...", "Reading <path>", ...). state,
    /// NOT a status line: live state belongs in the transcript, never in a
    /// second status line under the composer.
    pub activity_status: String,
    /// plan mode (Tab). sidebar tag flips Build/Plan; live turn shows
    /// "Planning...". mirrored into the runtime session via
    /// [`apply_plan_mode_to_session`], which actually gates write tools.
    pub plan_mode: bool,
    /// permission mode (Ask/Smart/AllowAll), separate axis from `plan_mode`:
    /// that one refuses mutating tools in Plan, this one decides whether an
    /// allowed call parks, is judged, or runs. mirrored alongside the plan
    /// toggle so they can't drift; cycled with the permission-mode key.
    pub permission_mode: PermissionMode,
    /// every run parked on an approval, by run id. active session renders the
    /// card; others get the amber tab dot.
    pub approvals: std::collections::HashMap<String, ApprovalInfo>,
    /// every run parked on a clarify question, by run id
    pub clarifies: std::collections::HashMap<String, ClarifyRequest>,
    /// the clarify question the keyboard is answering. digits pick an option,
    /// Enter sends free text.
    pub pending_clarify: Option<ClarifyRequest>,
    /// while `Some`, `add_status` lines buffer here instead of the
    /// transcript; `handle_slash` flushes them as one `Command` block.
    pub cmd_capture: Option<(String, Vec<String>)>,
    /// destructive slash awaiting confirmation. `a` runs, `d`/Esc dismisses.
    pub pending_confirm: Option<ConfirmAction>,
    /// tool calls completed this session; feeds the status bar + activity
    pub tools_used: u32,
    /// frame counter for the working spinner, bumped by `tick()`
    pub spinner_tick: u64,
    /// shortcuts overlay (`?`); fullscreen, owns the keyboard while open
    pub show_shortcuts: bool,
    /// per-block first content line, refreshed every render; backs
    /// click-to-toggle on collapsible headers
    pub block_line_starts: Vec<usize>,
    /// tab bar geometry + clickable ranges from the last render
    pub tab_bar_area: Option<Rect>,
    pub tab_hits: Vec<(u16, u16, crate::tabs::TabHit)>,
    /// active theme; every renderer reads its palette from here, `/theme`
    /// swaps it live
    pub theme: theme::Theme,
    /// cached `⎇ branch[*]` label, refreshed at most every [`GIT_REFRESH`];
    /// `None` outside a git checkout
    pub git_label: Option<String>,
    /// last time `git_label` was recomputed
    pub git_checked_at: Instant,
    /// `/btw` background tasks; each owns its run id and cancel token,
    /// independent of the main turn
    pub bg_tasks: Vec<bg::BgTask>,
    /// monotonic id source for background tasks
    pub bg_seq: u64,
    /// subagent records fed by `AgentSpawned`/`AgentMessage`/`AgentCompleted`.
    /// the sidebar timeline renders the ones whose parent run is the visible
    /// session, so background tabs keep their own.
    pub subagents: Vec<activity::SubAgentRecord>,
    /// checkpoint names from `CheckpointCreated` for the visible session.
    /// the live-feed view, not authoritative - `/checkpoints` reads the
    /// ledger. deduped; rewound-over ones aren't removed here because the
    /// feed carries no retraction.
    pub checkpoint_names: Vec<String>,
    /// inline image state: thumbnail placements, terminal graphics
    /// capability, fullscreen preview
    pub img: crate::richtext::ImagePaintState,
    /// open todo count, owned by the parallel todo track - the only
    /// todo-related change here. the other track fills and renders the todo
    /// UI; the status bar reads the count.
    pub todo_count: usize,
    /// live todo items for the transcript card, synced each frame by
    /// `refresh_todos`; rendered at the transcript tail while non-empty
    pub todo_items: Vec<crate::todo_card::TodoCardItem>,
    /// running shells for the `{n} shells` segment. plain counter, default 0 -
    /// never derived from background tasks (different thing).
    pub shell_count: usize,
    /// agent display name for the status line's agent variant segment
    pub variant: String,
    /// reasoning effort (`/reasoning`), e.g. "xhigh". `None` = unknown;
    /// status line renders ` - ` for it, never a guess.
    pub effort: Option<String>,
    /// cached MCP servers for the sidebar: (name, status word). refreshed at
    /// startup and by `/mcp`.
    pub mcp_servers: Vec<(String, String)>,
    /// loaded capability plugins, for the splash's bottom line
    pub plugin_count: usize,
    /// newer release found by the background update check; splash shows
    /// `pantheon update to install {tag}` when set
    pub update_hint: Option<String>,
    /// swarm ids spawned via the remote backend (`/swarm new`). the API has
    /// no list-all endpoint yet, so the TUI remembers what it created to
    /// answer bare `/swarm`.
    pub remote_swarms: Vec<String>,
}

/// how often the status bar re-reads git metadata. coarse on purpose - `git
/// status` is a subprocess and must never run per frame.
const GIT_REFRESH: Duration = Duration::from_secs(5);

/// how long a startup warning stays on screen. Long enough to read one
/// line, short enough that it is gone before the first answer lands.
const STARTUP_WARNING_TTL: Duration = Duration::from_secs(12);

/// cap on submitted-message history for Up/Down recall
const INPUT_HISTORY_CAP: usize = 200;

impl Default for TuiState {
    fn default() -> Self {
        Self {
            session_id: String::new(),
            model: String::new(),
            elapsed: Duration::ZERO,
            start_time: Instant::now(),
            session_tokens: 0,
            tokens_used: 0,
            turn_estimate: 0,
            tokens_max: 0,
            context_warn_pct: DEFAULT_CONTEXT_WARN_PCT,
            cost_cents: 0,
            blocks: Vec::new(),
            input: String::new(),
            input_cursor: 0,
            composer_goal_col: None,
            composer_files: Vec::new(),
            composer_files_key: String::new(),
            input_history: Vec::new(),
            input_history_idx: None,
            input_history_draft: String::new(),
            scroll_offset: 0,
            ready: false,
            shutting_down: false,
            restart_temporary: false,
            temporary: false,
            status_line: String::from("ready"),
            is_inputting: false,
            pending_approval: None,
            pending_ui_approval: None,
            secrets_form: None,
            form_fill: None,
            pending_provider_failure: None,
            pending_reflect: None,
            reflect_running: false,
            last_tool: None,
            interrupt_armed_at: None,
            interrupted: false,
            history: None,
            permissions: None,
            history_input: String::new(),
            history_sel: 0,
            history_own_project: None,
            history_all_projects: false,
            history_rename: None,
            parked_runs: Vec::new(),
            models: None,
            models_input: String::new(),
            models_sel: 0,
            providers: None,
            providers_input: String::new(),
            providers_sel: 0,
            mention: None,
            palette: None,
            arg_complete: None,
            inline_select: None,
            panel: None,
            activity: state::ActivityCenter::default(),
            trust_choice: None,
            pending_snaps: std::collections::HashMap::new(),
            title: None,
            queued_messages: std::collections::HashMap::new(),
            queue_mode: pantheon_api::config::QueueMode::default(),
            active_run: None,
            turn_in: None,
            turn_out: None,
            turn_started_at: None,
            thinking_started_at: None,
            turns_completed: 0,
            goal: None,
            attention: false,
            attention_note: None,
            startup_warning: None,
            timeline: None,
            search: None,
            last_search: None,
            jump_to_block: None,
            editor: None,
            rewind_offer: None,
            tabs: crate::tabs::TabList::default(),
            drafts: std::collections::HashMap::new(),
            open_tabs: Vec::new(),
            // single-column base; sidebar is opt-in via ^b, never default-on
            show_sidebar: false,
            term_width: 80,
            sidebar_overlay: false,
            sidebar_view: SidebarView::Agent,
            activity_status: String::new(),
            plan_mode: false,
            permission_mode: PermissionMode::default(),
            approvals: std::collections::HashMap::new(),
            clarifies: std::collections::HashMap::new(),
            pending_clarify: None,
            cmd_capture: None,
            pending_confirm: None,
            tools_used: 0,
            spinner_tick: 0,
            theme: theme::Theme::pantheon(),
            show_shortcuts: false,
            block_line_starts: Vec::new(),
            tab_bar_area: None,
            tab_hits: Vec::new(),
            git_label: None,
            git_checked_at: Instant::now(),
            bg_tasks: Vec::new(),
            bg_seq: 0,
            subagents: Vec::new(),
            checkpoint_names: Vec::new(),
            img: crate::richtext::ImagePaintState::new(),
            todo_count: 0,
            todo_items: Vec::new(),
            shell_count: 0,
            variant: String::new(),
            effort: None,
            mcp_servers: Vec::new(),
            plugin_count: 0,
            update_hint: None,
            remote_swarms: Vec::new(),
        }
    }
}

/// The activity model's inputs: turn the state the event loop already keeps
/// into one frame of facts for [`state::ActivityCenter`].
///
/// This is the only place that knows which field means which activity. The
/// centre, the strip and the key contract read the result, so adding an
/// activity means teaching this function one fact, not every renderer.
impl TuiState {
    /// Reconcile the activity centre. Called once per frame before anything is
    /// drawn: `sync` is idempotent, so a redraw, a resize or a tab switch can
    /// add, update or withdraw a prompt but never duplicate one.
    fn sync_activity(&mut self) {
        let facts = self.activity_facts();
        let lanes = self.activity_lanes();
        self.activity.sync(&facts, &lanes);
    }

    /// One frame of facts, as the centre wants them.
    fn activity_facts(&self) -> state::Facts {
        let live = self.tokens_used + self.turn_estimate;
        let context_pct = if self.tokens_max > 0 {
            100.0 * live as f64 / self.tokens_max as f64
        } else {
            0.0
        };
        let (execution, subject) = self.activity_execution();
        state::Facts {
            now_ms: bg::now_ms(),
            phase: self.activity_session_phase(),
            execution,
            execution_subject: subject,
            approval: self
                .pending_approval
                .as_ref()
                .map(|(_, scope)| approval_facts(scope)),
            ui_approval: self.pending_ui_approval.as_ref().map(|(_, ui_id, _)| {
                state::ApprovalFacts {
                    tool: ui_id.clone(),
                    sentence: "the agent asked you to approve a UI action".to_string(),
                    target: String::new(),
                }
            }),
            clarify: self
                .pending_clarify
                .as_ref()
                .map(|req| state::ClarifyFacts {
                    subject: req.call_id.clone(),
                    question: req.question.clone(),
                    options: req.options.clone(),
                }),
            confirm: self
                .pending_confirm
                .map(|action| confirm_label(action).to_string()),
            trust_tool: self.trust_choice.clone(),
            queued: self.queued_messages.len(),
            context_pct,
            context_warn_pct: self.context_warn_pct,
            background_finished: self.attention_note.clone(),
            warning: self.startup_warning.as_ref().map(|(text, _)| text.clone()),
            armed: self.armed_kind(),
        }
    }

    /// A gesture waiting for its second key.
    ///
    /// The first Esc mid-turn arms `interrupt_armed_at`, and the idle rewind
    /// arm uses the same field, so the turn state decides which arm this is:
    /// only a running turn's arm is an interrupt. It ages out with the same
    /// window `press_esc` checks, so the hint never outlives the gesture.
    fn armed_kind(&self) -> Option<state::Armed> {
        let armed = self.interrupt_armed_at?;
        if self.ready || self.interrupted {
            return None;
        }
        if armed.elapsed() >= Self::ARM_WINDOW {
            return None;
        }
        Some(state::Armed::Interrupt)
    }

    /// Where the session is, from the flags the loop maintains.
    fn activity_session_phase(&self) -> state::SessionPhase {
        if self.shutting_down {
            return state::SessionPhase::Closed;
        }
        if self.interrupted {
            return state::SessionPhase::Interrupted;
        }
        if self.pending_approval.is_some()
            || self.pending_ui_approval.is_some()
            || self.pending_clarify.is_some()
            || self.pending_confirm.is_some()
        {
            return state::SessionPhase::Paused;
        }
        if self.active_run.is_some() {
            return state::SessionPhase::Active;
        }
        if !self.ready {
            return state::SessionPhase::Recovering;
        }
        state::SessionPhase::Idle
    }

    /// What the foreground work is doing, and what it is acting on.
    fn activity_execution(&self) -> (state::ExecutionPhase, Option<String>) {
        if let Some((_, scope)) = &self.pending_approval {
            let tool = parse_scope(scope).map(|(_, tool, _)| tool.to_string());
            return (state::ExecutionPhase::WaitingForTool, tool);
        }
        if self.active_run.is_none() {
            return (state::ExecutionPhase::Idle, None);
        }
        if let Some((name, args)) = self.running_tool() {
            // A call that leaves this process is waiting, not executing: the
            // difference is what tells the operator whether the delay is ours.
            let external = name.starts_with("mcp_") || name.starts_with("mcp.");
            let phase = if external {
                state::ExecutionPhase::WaitingForTool
            } else {
                state::ExecutionPhase::Executing
            };
            let (_, target) = describe_tool_action(&name, &args);
            let subject = if target.trim().is_empty() {
                activity::tool_display_name(&name)
            } else {
                target
            };
            return (phase, Some(subject));
        }
        if self.thinking_started_at.is_some() {
            return (state::ExecutionPhase::Reasoning, None);
        }
        (state::ExecutionPhase::Generating, None)
    }

    /// The tool call that started and has no result yet.
    fn running_tool(&self) -> Option<(String, String)> {
        self.blocks
            .iter()
            .rev()
            .find_map(|block| match &block.kind {
                BlockKind::ToolCall {
                    name,
                    args,
                    ok: None,
                    ..
                } => Some((name.clone(), args.clone())),
                _ => None,
            })
    }

    /// Every lane running beside the foreground turn: delegated agents and
    /// `/btw` tasks. Both keep running while the foreground waits.
    fn activity_lanes(&self) -> Vec<state::LaneFact> {
        let mut lanes = Vec::new();
        for sub in self
            .subagents
            .iter()
            .filter(|s| s.status == activity::SubAgentStatus::Running)
        {
            let note = activity::latest_note_for(&self.blocks, &sub.name)
                .and_then(|note| note.lines().next())
                .unwrap_or("")
                .trim()
                .chars()
                .take(40)
                .collect::<String>();
            lanes.push(state::LaneFact {
                lane: state::Lane::Subagent,
                name: sub.name.clone(),
                detail: note,
                started_ms: sub.spawned_ms,
            });
        }
        for task in self.bg_tasks.iter().filter(|t| t.status.is_active()) {
            lanes.push(state::LaneFact {
                lane: state::Lane::Background,
                name: format!("bg-{}", task.id),
                detail: task.label.clone(),
                started_ms: task.started_ms,
            });
        }
        lanes
    }
}

/// One label for a destructive confirmation, shared by the activity fact and
/// the outcome it records, so the prompt and the acknowledgement can never
/// disagree.
fn confirm_label(action: ConfirmAction) -> &'static str {
    match action {
        ConfirmAction::ClearTranscript => "clear the transcript",
    }
}

/// Plain-language facts for a parked approval scope.
fn approval_facts(scope: &str) -> state::ApprovalFacts {
    let (tool, args) = match parse_scope(scope) {
        Some((_, tool, args)) => (tool.to_string(), args.to_string()),
        None => (scope.to_string(), String::new()),
    };
    let (sentence, target) = describe_tool_action(&tool, &args);
    state::ApprovalFacts {
        tool,
        sentence,
        target,
    }
}

/// Apply a trust decision from the approval surface: allow the tool's declared
/// capability on the live session, and for the "always" scope write the same
/// `policy.toml` that `/permissions` saves, so the two can never disagree.
fn apply_tool_trust(
    state: &mut TuiState,
    session: &Arc<Session>,
    tool: &str,
    scope: state::TrustScope,
) {
    let (registry, _counts) = session.build_tool_registry();
    let Some(capability) = registry.capability_of(tool) else {
        state.trust_choice = None;
        state.add_status(format!(
            "cannot trust {tool}: no capability is registered for it"
        ));
        return;
    };
    let _ = session.set_policy_decision(capability.clone(), Decision::Allow);
    state.trust_choice = None;
    match scope {
        state::TrustScope::Session => {
            state.add_status(format!("trusted {} for this session", capability.token()))
        }
        state::TrustScope::Always => {
            save_policy_file(state, session);
            state.add_status(format!(
                "trusted {} (saved to policy.toml)",
                capability.token()
            ));
        }
    }
}

/// split an approval scope `call_id:tool:args`; `None` if it doesn't carry
/// all three
fn parse_scope(scope: &str) -> Option<(&str, &str, &str)> {
    let mut parts = scope.splitn(3, ':');
    let call_id = parts.next()?;
    let tool = parts.next()?;
    let args = parts.next()?;
    Some((call_id, tool, args))
}

/// settle one approval card through the supervisor. on error the card stays
/// pending with the failure on the status line so the operator can retry
/// instead of staring at a still-parked run.
fn settle_approval_card(
    state: &mut TuiState,
    supervisor: &pantheon_runtime::Supervisor,
    run: &str,
    scope: &str,
    granted: bool,
) -> Result<(), pantheon_api::error::PantheonError> {
    let result = if granted {
        supervisor.grant(run, scope)
    } else {
        supervisor.deny(run, scope)
    };
    match result {
        Ok(()) => {
            state.approvals.remove(run);
            state.tabs.set_approval(run, false);
            state.pending_approval = None;
            Ok(())
        }
        Err(e) => {
            state.pending_approval = Some((run.to_string(), scope.to_string()));
            // The card stays up for a retry; the reason has to be on screen,
            // not on a status line nothing renders.
            state.add_error(format!(
                "that decision could not be recorded: {} [{}]",
                e.cause, e.code
            ));
            Err(e)
        }
    }
}

#[cfg(test)]
mod approval_card_tests {
    use super::*;
    use pantheon_api::events::Event;
    use pantheon_runtime::Supervisor;

    fn scratch(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "pantheon-tui-approval-card-{tag}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn parked_supervisor(dir: &std::path::Path, run: &str, scope: &str) -> Supervisor {
        let sup = Supervisor::open(dir.to_path_buf()).expect("supervisor");
        sup.start_run(run).expect("start");
        sup.emit(Event::ApprovalRequested {
            run_id: run.to_string(),
            scope: scope.to_string(),
        })
        .expect("park");
        sup
    }

    #[test]
    fn grant_success_clears_the_card() {
        let dir = scratch("grant-ok");
        let run = "run-card-ok";
        let scope = "call_1:shell:{\"command\":\"echo hi\"}";
        let sup = parked_supervisor(&dir, run, scope);
        let mut state = TuiState::new("test-session".to_string(), "test-model".to_string(), 0);
        state.pending_approval = Some((run.to_string(), scope.to_string()));
        assert!(settle_approval_card(&mut state, &sup, run, scope, true).is_ok());
        assert_eq!(state.pending_approval, None);
        assert!(sup.pending_approvals(run).expect("pending").is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn failed_decision_keeps_the_card_and_names_the_error() {
        // no park: grant fails, card survives with the error on the status line
        // - no phantom "granted".
        let dir = scratch("grant-fail");
        let sup = Supervisor::open(dir.clone()).expect("supervisor");
        let run = "run-card-fail";
        sup.start_run(run).expect("start");
        let scope = "call_1:shell:{\"command\":\"echo hi\"}";
        let mut state = TuiState::new("test-session".to_string(), "test-model".to_string(), 0);
        state.pending_approval = Some((run.to_string(), scope.to_string()));
        let err = settle_approval_card(&mut state, &sup, run, scope, true).unwrap_err();
        assert_eq!(
            state.pending_approval,
            Some((run.to_string(), scope.to_string())),
            "a failed grant must leave the card pending for retry"
        );
        let shown = state
            .blocks
            .iter()
            .rev()
            .find_map(|b| match &b.kind {
                BlockKind::Status(text) => Some(text.as_str()),
                _ => None,
            })
            .unwrap_or_default();
        assert!(
            shown.contains("could not be recorded"),
            "the failure must be visible in the transcript: {shown}"
        );
        assert!(
            shown.contains(&err.code),
            "the failure must carry the error code: {shown}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// plain-language rendering of a pending tool call for the approval card:
/// returns `(action sentence, concrete target)` - "shell wants to delete:" /
/// "~/notes/old.md". tool details stay calm; the amber card carries the
/// urgency. best-effort JSON string-field extraction, no serde dependency -
/// args arrive as JSON-encoded strings.
fn json_string_field(args: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    let start = args.find(&needle)?;
    let rest = &args[start + needle.len()..];
    let rest = rest.trim_start_matches(|c: char| c == ':' || c.is_whitespace());
    let rest = rest.strip_prefix('"')?;
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

fn describe_tool_action(tool: &str, args: &str) -> (String, String) {
    // best-effort JSON field extraction, no serde here; args is JSON-encoded
    fn field(args: &str, key: &str) -> Option<String> {
        json_string_field(args, key)
    }
    match tool {
        "shell" => {
            let cmd = field(args, "command").unwrap_or_else(|| args.to_string());
            let short: String = cmd.chars().take(72).collect();
            let verb = cmd.trim_start();
            if verb.starts_with("rm ") {
                (
                    "shell wants to delete:".to_string(),
                    verb.trim_start_matches("rm ").trim().to_string(),
                )
            } else if verb.starts_with("mkdir") {
                (
                    "shell wants to create a directory:".to_string(),
                    short
                        .trim_start_matches("mkdir")
                        .trim_start_matches(" -p")
                        .trim()
                        .to_string(),
                )
            } else {
                ("shell wants to run:".to_string(), short)
            }
        }
        "write_file" => (
            "write_file wants to write:".to_string(),
            field(args, "path").unwrap_or_else(|| args.to_string()),
        ),
        "read_file" => (
            "read_file wants to read:".to_string(),
            field(args, "path").unwrap_or_else(|| args.to_string()),
        ),
        _ => {
            let detail: String = args.chars().take(96).collect();
            (format!("{tool} wants to run:"), detail)
        }
    }
}

impl TuiState {
    /// fresh session view-state. public so embedders (and the screenshot
    /// harness) can drive the renderer directly.
    pub fn new(session_id: String, model: String, tokens_max: u32) -> Self {
        Self {
            session_id,
            model,
            elapsed: Duration::ZERO,
            start_time: Instant::now(),
            session_tokens: 0,
            tokens_used: 0,
            turn_estimate: 0,
            tokens_max,
            context_warn_pct: DEFAULT_CONTEXT_WARN_PCT,
            cost_cents: 0,
            blocks: Vec::new(),
            input: String::new(),
            input_cursor: 0,
            composer_goal_col: None,
            composer_files: Vec::new(),
            composer_files_key: String::new(),
            input_history: Vec::new(),
            input_history_idx: None,
            input_history_draft: String::new(),
            scroll_offset: 0,
            ready: true,
            shutting_down: false,
            restart_temporary: false,
            temporary: false,
            status_line: String::from("ready"),
            is_inputting: false,
            pending_approval: None,
            pending_ui_approval: None,
            secrets_form: None,
            form_fill: None,
            pending_provider_failure: None,
            pending_reflect: None,
            reflect_running: false,
            last_tool: None,
            interrupt_armed_at: None,
            interrupted: false,
            history: None,
            permissions: None,
            history_input: String::new(),
            history_sel: 0,
            history_own_project: None,
            history_all_projects: false,
            history_rename: None,
            parked_runs: Vec::new(),
            models: None,
            models_input: String::new(),
            models_sel: 0,
            providers: None,
            providers_input: String::new(),
            providers_sel: 0,
            mention: None,
            palette: None,
            arg_complete: None,
            inline_select: None,
            panel: None,
            activity: state::ActivityCenter::default(),
            trust_choice: None,
            pending_snaps: std::collections::HashMap::new(),
            title: None,
            queued_messages: std::collections::HashMap::new(),
            queue_mode: pantheon_api::config::QueueMode::default(),
            active_run: None,
            turn_in: None,
            turn_out: None,
            turn_started_at: None,
            thinking_started_at: None,
            turns_completed: 0,
            goal: None,
            attention: false,
            attention_note: None,
            startup_warning: None,
            timeline: None,
            search: None,
            last_search: None,
            jump_to_block: None,
            editor: None,
            rewind_offer: None,
            tabs: crate::tabs::TabList::default(),
            drafts: std::collections::HashMap::new(),
            open_tabs: Vec::new(),
            // single-column base; sidebar is opt-in via ^b, never default-on
            show_sidebar: false,
            term_width: 80,
            sidebar_overlay: false,
            sidebar_view: SidebarView::Agent,
            activity_status: String::new(),
            plan_mode: false,
            permission_mode: PermissionMode::default(),
            approvals: std::collections::HashMap::new(),
            clarifies: std::collections::HashMap::new(),
            pending_clarify: None,
            cmd_capture: None,
            pending_confirm: None,
            tools_used: 0,
            spinner_tick: 0,
            theme: theme::Theme::pantheon(),
            show_shortcuts: false,
            block_line_starts: Vec::new(),
            tab_bar_area: None,
            tab_hits: Vec::new(),
            git_label: None,
            git_checked_at: Instant::now(),
            bg_tasks: Vec::new(),
            bg_seq: 0,
            subagents: Vec::new(),
            checkpoint_names: Vec::new(),
            img: crate::richtext::ImagePaintState::new(),
            todo_count: 0,
            todo_items: Vec::new(),
            shell_count: 0,
            variant: String::new(),
            effort: None,
            mcp_servers: Vec::new(),
            plugin_count: 0,
            update_hint: None,
            remote_swarms: Vec::new(),
        }
    }

    /// matching runs, list order. without ctrl+a only the opener's project
    /// shows - `None` matches `None`, so a project-less setup still sees
    /// everything as before.
    pub fn filtered_history(&self) -> Vec<pantheon_storage::RunListing> {
        match &self.history {
            None => Vec::new(),
            Some(runs) => {
                let f = self.history_input.to_lowercase();
                runs.iter()
                    .filter(|(_, _, _, _, project, ..)| {
                        self.history_all_projects || project == &self.history_own_project
                    })
                    .filter(|(id, status, _, title, project, ..)| {
                        f.is_empty()
                            || id.to_lowercase().contains(&f)
                            || status.to_lowercase().contains(&f)
                            || title
                                .as_deref()
                                .map(|t| t.to_lowercase().contains(&f))
                                .unwrap_or(false)
                            || project
                                .as_deref()
                                .map(|p| p.to_lowercase().contains(&f))
                                .unwrap_or(false)
                    })
                    .cloned()
                    .collect()
            }
        }
    }

    /// move the overlay selection by n, clamped to the filtered list
    pub fn history_move(&mut self, n: isize) {
        let len = self.filtered_history().len();
        if len == 0 {
            self.history_sel = 0;
            return;
        }
        let sel = self.history_sel as isize + n;
        self.history_sel = sel.clamp(0, len as isize - 1) as usize;
    }

    /// close the overlay and reset its state
    pub fn history_close(&mut self) {
        self.history = None;
        self.history_input.clear();
        self.history_sel = 0;
        self.history_own_project = None;
        self.history_all_projects = false;
        self.history_rename = None;
    }

    /// matching rows, catalog order. matches model id only: this list is
    /// already scoped to the one provider drilled into from the provider
    /// picker, so a provider match would pass every row (e.g. `route`
    /// matches `llm-router` on all five of its models) and the filter
    /// would do nothing. provider search lives in `filtered_providers`.
    pub fn filtered_models(&self) -> Vec<ModelRow> {
        match &self.models {
            None => Vec::new(),
            Some(rows) => {
                let f = self.models_input.to_lowercase();
                if f.is_empty() {
                    rows.clone()
                } else {
                    rows.iter()
                        .filter(|r| r.model_id.to_lowercase().contains(&f))
                        .cloned()
                        .collect()
                }
            }
        }
    }

    /// move the overlay selection by n, clamped to the filtered list
    pub fn models_move(&mut self, n: isize) {
        let len = self.filtered_models().len();
        if len == 0 {
            self.models_sel = 0;
            return;
        }
        let sel = self.models_sel as isize + n;
        self.models_sel = sel.clamp(0, len as isize - 1) as usize;
    }

    /// close the overlay and reset its state
    pub fn models_close(&mut self) {
        self.models = None;
        self.models_input.clear();
        self.models_sel = 0;
    }

    /// matching providers, alphabetical by label
    pub fn filtered_providers(&self) -> Vec<ProviderRow> {
        match &self.providers {
            None => Vec::new(),
            Some(rows) => {
                let f = self.providers_input.to_lowercase();
                if f.is_empty() {
                    rows.clone()
                } else {
                    rows.iter()
                        .filter(|r| {
                            r.provider_id.to_lowercase().contains(&f)
                                || r.provider_label.to_lowercase().contains(&f)
                        })
                        .cloned()
                        .collect()
                }
            }
        }
    }

    /// move the provider-picker selection by n, clamped
    pub fn providers_move(&mut self, n: isize) {
        let len = self.filtered_providers().len();
        if len == 0 {
            self.providers_sel = 0;
            return;
        }
        let sel = self.providers_sel as isize + n;
        self.providers_sel = sel.clamp(0, len as isize - 1) as usize;
    }

    /// close the provider picker and any drilled-in models view
    pub fn providers_close(&mut self) {
        self.providers = None;
        self.providers_input.clear();
        self.providers_sel = 0;
        self.models_close();
    }

    /// selected row on Enter, closing both pickers. `None` on an empty
    /// filtered list - pickers stay open, so Enter on "no matches" doesn't
    /// silently close the browser. (used to close unconditionally.)
    pub fn take_model_selection(&mut self) -> Option<ModelRow> {
        let target = self.filtered_models().get(self.models_sel).cloned();
        if target.is_some() {
            self.providers_close();
        }
        target
    }

    /// selected run id on Enter, closing the picker. empty list -> `None`
    /// and the picker stays open.
    pub fn take_history_selection(&mut self) -> Option<String> {
        let target = self
            .filtered_history()
            .get(self.history_sel)
            .map(|r| r.0.clone());
        if target.is_some() {
            self.history_close();
        }
        target
    }

    /// live token estimate: ~4 chars/token, updated per delta so the counter
    /// ticks smoothly; snapped to the authoritative number on Usage. chars,
    /// not bytes - bytes inflate CJK/emoji ~3x.
    fn bump_estimate(&mut self, text: &str) {
        self.turn_estimate += (text.chars().count() as u32).div_ceil(4);
    }

    /// stamp the trailing thinking block's duration when reasoning ends. no-op
    /// if not reasoning. stamps the most recent still-unstamped Thinking block
    /// wherever it sits, so a Status line / provider-error card landing in
    /// between doesn't lose the duration.
    fn settle_thinking(&mut self) {
        let Some(start) = self.thinking_started_at else {
            return;
        };
        let stamped = self
            .blocks
            .iter_mut()
            .rev()
            .find_map(|b| match &mut b.kind {
                BlockKind::Thinking { duration, .. } if duration.is_none() => {
                    *duration = Some(start.elapsed());
                    Some(())
                }
                _ => None,
            });
        if stamped.is_some() {
            self.thinking_started_at = None;
        }
    }

    /// process a model event into a transcript block or state update
    pub fn handle_model_event(&mut self, ev: ModelEvent) {
        match ev {
            ModelEvent::Attempt {
                provider, model, ..
            } => {
                // retry's Attempt comes right after RetryAttempt (`retrying`
                // set): same model but a retry, not a stacked key rotating.
                // only a pending failure with no RetryAttempt in between is a
                // rotation. dim status line, not an error card; stash stays
                // for the chain's verdict.
                let is_retry = self
                    .pending_provider_failure
                    .as_ref()
                    .is_some_and(|p| p.retrying);
                if let Some(p) = self.pending_provider_failure.as_mut() {
                    p.retrying = false;
                }
                if !is_retry {
                    if let Some(p) = self.pending_provider_failure.as_ref() {
                        let key_no: String = p
                            .code
                            .rsplit(":key")
                            .next()
                            .unwrap_or("")
                            .chars()
                            .take_while(|c| c.is_ascii_digit())
                            .collect();
                        let key_bit = if key_no.is_empty() {
                            "a stacked key".to_string()
                        } else {
                            format!("stacked key {key_no}")
                        };
                        self.blocks.push(TranscriptBlock {
                            kind: BlockKind::Status(format!(
                                "{}/{}: {} on {key_bit}, trying next key",
                                p.provider, p.model, p.kind
                            )),
                        });
                    }
                }
                // `state.model` is always `provider/model`, so compare the full
                // pair. comparing bare ids made every Attempt look like a switch,
                // overwrote the provider with the model id, and the composer
                // rendered "Provider: auto" after any fallback.
                let switched = format!("{provider}/{model}");
                if self.model != switched {
                    self.blocks.push(TranscriptBlock {
                        kind: BlockKind::Status(format!(
                            "routing: {} unavailable, falling back to {provider}/{model}",
                            self.model
                        )),
                    });
                    self.model = switched;
                }
            }
            ModelEvent::TextDelta { text } => {
                self.settle_thinking();
                self.bump_estimate(&text);
                if let Some(TranscriptBlock {
                    kind: BlockKind::AssistantMessage(ref mut buf),
                    ..
                }) = self.blocks.last_mut()
                {
                    buf.push_str(&text);
                } else {
                    self.blocks.push(TranscriptBlock {
                        kind: BlockKind::AssistantMessage(text),
                    });
                }
            }
            ModelEvent::ReasoningDelta { text } => {
                self.bump_estimate(&text);
                if let Some(TranscriptBlock {
                    kind:
                        BlockKind::Thinking {
                            text: ref mut t, ..
                        },
                    ..
                }) = self.blocks.last_mut()
                {
                    t.push_str(&text);
                } else {
                    self.thinking_started_at = Some(Instant::now());
                    self.blocks.push(TranscriptBlock {
                        kind: BlockKind::Thinking {
                            text,
                            expanded: false,
                            user_collapsed: false,
                            duration: None,
                        },
                    });
                }
            }
            ModelEvent::ToolCall {
                id,
                name,
                arguments,
                ..
            } => {
                self.settle_thinking();
                self.blocks.push(TranscriptBlock {
                    kind: BlockKind::ToolCall {
                        name,
                        args: arguments,
                        ok: None,
                        call_id: id,
                        // runtime emits the canonical ToolStarted event after
                        // finalizing the call id; it fills in start time and
                        // adopts this card, avoiding a second live card.
                        started: None,
                        duration: None,
                        error: None,
                        tokens: None,
                        expanded: false,
                        output: Vec::new(),
                    },
                });
            }
            ModelEvent::Usage { usage } => {
                // a zero row is persisted for successful providers that omit
                // token metadata, so stats can count the call. keep the live
                // estimate then instead of a misleading authoritative zero.
                if usage.input_tokens > 0 || usage.output_tokens > 0 || usage.total_tokens > 0 {
                    self.tokens_used = usage.total_tokens as u32;
                    self.session_tokens = self.session_tokens.saturating_add(usage.total_tokens);
                    self.turn_estimate = 0;
                    // per-turn in/out for the live status bar; providers that
                    // only report totals leave these at their given split.
                    self.turn_in = Some(usage.input_tokens);
                    self.turn_out = Some(usage.output_tokens);
                }
                if let Some(cost) = usage.cost_usd {
                    self.cost_cents = (cost * 100.0) as u32;
                }
                // retry that recovered: flip the live card to "recovered"
                // instead of a stale "retrying n/3".
                self.flip_recovered_card();
                self.pending_provider_failure = None;
            }
            ModelEvent::Completed { .. } => {
                self.settle_thinking();
                self.flip_recovered_card();
                self.pending_provider_failure = None;
            }
            ModelEvent::AttemptFailed {
                provider,
                model,
                code,
                cause,
                retryable,
                ..
            } => {
                let kind = classify_provider_error(&code, &cause);
                let message = display_message(&cause);
                // carry the live card across the failure: stacked-key rotation
                // re-stashes per key, and the retry card from RetryAttempt must
                // not be orphaned by the next AttemptFailed - refresh
                // kind/message, keep the index.
                let (card_index, last_retry) = match &self.pending_provider_failure {
                    Some(p) if p.provider == provider && p.model == model => {
                        (p.card_index, p.last_retry)
                    }
                    _ => (None, None),
                };
                let mut card_index = card_index;
                if let Some(i) = card_index {
                    self.refresh_live_card(i, &provider, &model, kind, &message);
                } else if !retryable {
                    // non-retryable failures render immediately: a TUI
                    // attached mid-chain may never see the verdict, and a
                    // failure shouldn't be silent. a later Fallback/Exhausted
                    // updates this card in place.
                    card_index = Some(self.push_provider_error_card(
                        provider.clone(),
                        model.clone(),
                        kind,
                        message.clone(),
                        FallbackOutcome::NotRetryable,
                    ));
                }
                // chain verdict still coming (RetryAttempt, Fallback,
                // Exhausted, stacked-key Attempt). hold the failure so the
                // card can say what happened next.
                self.pending_provider_failure = Some(PendingProviderFailure {
                    provider,
                    model,
                    kind,
                    message,
                    code,
                    card_index,
                    retrying: false,
                    last_retry,
                });
            }
            ModelEvent::RetryAttempt {
                provider,
                model,
                attempt,
                max_attempts,
                wait_secs,
                ..
            } => {
                // chain is waiting `wait_secs` before retry `attempt`/
                // `max_attempts` on the same provider/model. first retry
                // pushes the live card; later ones update its line in place -
                // "retrying 2/3", never a frozen screen.
                if self.pending_provider_failure.is_none() {
                    // defensive: TUI attached mid-chain, after the AttemptFailed.
                    // the retry is all we know.
                    self.pending_provider_failure = Some(PendingProviderFailure {
                        provider: provider.clone(),
                        model: model.clone(),
                        kind: ProviderErrorKind::Unknown,
                        message: String::new(),
                        code: String::new(),
                        card_index: None,
                        retrying: false,
                        last_retry: None,
                    });
                }
                if let Some(p) = self.pending_provider_failure.as_mut() {
                    p.retrying = true;
                    p.last_retry = Some((attempt, max_attempts));
                }
                self.render_live_card(FallbackOutcome::Retrying {
                    attempt,
                    max_attempts,
                    wait_secs,
                });
            }
            ModelEvent::Fallback {
                from_provider,
                from_model,
                from_code,
                from_cause,
                to_provider,
                to_model,
                ..
            } => {
                // finalize the live card in place, or push it if the TUI
                // attached mid-chain after AttemptFailed.
                if self.pending_provider_failure.is_none() {
                    self.pending_provider_failure = Some(PendingProviderFailure {
                        provider: from_provider.clone(),
                        model: from_model.clone(),
                        kind: classify_provider_error(&from_code, &from_cause),
                        message: display_message(&from_cause),
                        code: from_code.clone(),
                        card_index: None,
                        retrying: false,
                        last_retry: None,
                    });
                }
                // fallback model is active now; the Attempt that follows must
                // not print the old "routing:" line on top of the card. keep
                // `provider/model` form - a bare model id lost the provider.
                self.model = format!("{to_provider}/{to_model}");
                self.render_live_card(FallbackOutcome::Engaged {
                    provider: to_provider,
                    model: to_model,
                });
                self.pending_provider_failure = None;
            }
            ModelEvent::Exhausted { code } => {
                if self.pending_provider_failure.is_none() {
                    // defensive: attached after the failure. chain's code is
                    // all we have; never invent the model.
                    self.pending_provider_failure = Some(PendingProviderFailure {
                        provider: String::new(),
                        model: String::new(),
                        kind: classify_provider_error(&code, ""),
                        message: code.clone(),
                        code: code.clone(),
                        card_index: None,
                        retrying: false,
                        last_retry: None,
                    });
                }
                self.render_live_card(FallbackOutcome::Exhausted);
                self.pending_provider_failure = None;
            }
        }
    }

    /// append a provider error card (which failed, kind + message, what the
    /// chain did next); returns the block index so verdicts can update in
    /// place.
    fn push_provider_error_card(
        &mut self,
        provider: String,
        model: String,
        kind: ProviderErrorKind,
        message: String,
        fallback: FallbackOutcome,
    ) -> usize {
        self.blocks.push(TranscriptBlock {
            kind: BlockKind::ProviderError {
                provider,
                model,
                kind,
                message,
                fallback,
            },
        });
        self.blocks.len() - 1
    }

    /// refresh the live card's kind/message lines (`index` points at a newer
    /// AttemptFailed for the same failure); the outcome line is left alone.
    fn refresh_live_card(
        &mut self,
        index: usize,
        provider: &str,
        model: &str,
        kind: ProviderErrorKind,
        message: &str,
    ) {
        if let Some(TranscriptBlock {
            kind:
                BlockKind::ProviderError {
                    provider: p,
                    model: m,
                    kind: k,
                    message: msg,
                    ..
                },
            ..
        }) = self.blocks.get_mut(index)
        {
            if p == provider && m == model {
                *k = kind;
                *msg = message.to_string();
            }
        }
    }

    /// push the card for the stashed failure if it isn't on screen, then set
    /// its outcome line. the stashed index is verified first: rewind can
    /// truncate blocks, so re-push rather than write into the wrong place.
    fn render_live_card(&mut self, fallback: FallbackOutcome) {
        let (provider, model, kind, message) = match &self.pending_provider_failure {
            Some(p) => (
                p.provider.clone(),
                p.model.clone(),
                p.kind,
                p.message.clone(),
            ),
            None => return,
        };
        let live = self
            .pending_provider_failure
            .as_ref()
            .and_then(|p| p.card_index)
            .filter(|&i| {
                matches!(
                    self.blocks.get(i),
                    Some(TranscriptBlock {
                        kind: BlockKind::ProviderError {
                            provider: p,
                            model: m,
                            ..
                        },
                        ..
                    }) if p == &provider && m == &model
                )
            });
        let idx = match live {
            Some(i) => i,
            None => {
                let i =
                    self.push_provider_error_card(provider, model, kind, message, fallback.clone());
                if let Some(p) = self.pending_provider_failure.as_mut() {
                    p.card_index = Some(i);
                }
                return;
            }
        };
        if let Some(TranscriptBlock {
            kind: BlockKind::ProviderError { fallback: fb, .. },
            ..
        }) = self.blocks.get_mut(idx)
        {
            *fb = fallback;
        }
    }

    /// flip the live card to "recovered on retry n/3" instead of a stale
    /// "retrying". no-op unless a retry card is on screen.
    fn flip_recovered_card(&mut self) {
        let last_retry = self
            .pending_provider_failure
            .as_ref()
            .filter(|p| p.card_index.is_some())
            .and_then(|p| p.last_retry);
        if let Some((attempt, max_attempts)) = last_retry {
            self.render_live_card(FallbackOutcome::Recovered {
                attempt,
                max_attempts,
            });
        }
    }
}

/// the run an event belongs to. every ledger event carries one; `None` is
/// defensive only (no such variant exists today).
fn event_run_id(ev: &RuntimeErrorEvent) -> Option<&str> {
    use RuntimeErrorEvent as E;
    match ev {
        E::RunStarted { run_id }
        | E::RunProgress { run_id, .. }
        | E::RunCompleted { run_id }
        | E::RunFailed { run_id, .. }
        | E::RunCanceled { run_id, .. }
        | E::RunRecovered { run_id }
        | E::AgentBound { run_id, .. }
        | E::TurnStarted { run_id, .. }
        | E::UserMessage { run_id, .. }
        | E::TurnParked { run_id, .. }
        | E::TurnCompleted { run_id, .. }
        | E::TurnFailed { run_id, .. }
        | E::TurnRewound { run_id, .. }
        | E::CheckpointCreated { run_id, .. }
        | E::SteeringProvided { run_id, .. }
        | E::ModelRequested { run_id, .. }
        | E::ModelDelta { run_id, .. }
        | E::ModelCompleted { run_id }
        | E::ToolRequested { run_id, .. }
        | E::ToolStarted { run_id, .. }
        | E::ToolOutput { run_id, .. }
        | E::ToolCompleted { run_id, .. }
        | E::ToolInterrupted { run_id, .. }
        | E::AssistantMessage { run_id, .. }
        | E::ToolMessage { run_id, .. }
        | E::ImportedReasoning { run_id, .. }
        | E::AgentSpawned { run_id, .. }
        | E::AgentMessage { run_id, .. }
        | E::AgentCompleted { run_id, .. }
        | E::MemoryProposed { run_id, .. }
        | E::ApprovalRequested { run_id, .. }
        | E::ApprovalGranted { run_id, .. }
        | E::ApprovalDenied { run_id, .. }
        | E::PreStateRecorded { run_id, .. }
        | E::UserInputRequested { run_id, .. }
        | E::UserInputProvided { run_id, .. }
        | E::DecisionRequested { run_id, .. }
        | E::DecisionMade { run_id, .. }
        | E::DecisionRecorded { run_id, .. }
        | E::ContextTrimmed { run_id, .. }
        | E::ContextCompressed { run_id, .. }
        | E::SessionTitled { run_id, .. }
        | E::TodosUpdated { run_id, .. }
        | E::UiContent { run_id, .. }
        | E::UiUpdated { run_id, .. }
        | E::UiActionRequested { run_id, .. }
        | E::UiActionSubmitted { run_id, .. }
        | E::BrowserActivity { run_id, .. }
        | E::ScheduledTaskFailed { run_id, .. }
        | E::ScheduledTaskRecovered { run_id, .. }
        | E::UsageRecorded { run_id, .. }
        | E::AgentMessageDelivered { run_id, .. } => Some(run_id),
    }
}

/// find the pending (unstarted) tool card for a `ToolStarted` event, newest
/// first. two identical concurrent calls announce two pending cards; the
/// start that arrives next belongs to the most recently announced one. an
/// oldest-first search adopted the wrong card (and the second start then
/// rendered a duplicate).
fn adopt_pending_card<'a>(
    blocks: &'a mut [TranscriptBlock],
    tool: &str,
    args: &str,
) -> Option<&'a mut TranscriptBlock> {
    blocks.iter_mut().rev().find(|block| {
        matches!(
            &block.kind,
            BlockKind::ToolCall {
                name: pending_name,
                args: pending_args,
                started: None,
                ..
            } if pending_name == tool && pending_args == args
        )
    })
}

#[cfg(test)]
mod pending_adoption_tests {
    use super::*;

    fn pending_card(call_id: &str) -> TranscriptBlock {
        TranscriptBlock {
            kind: BlockKind::ToolCall {
                name: "shell".to_string(),
                args: "ls".to_string(),
                ok: None,
                call_id: call_id.to_string(),
                started: None,
                duration: None,
                error: None,
                tokens: None,
                expanded: false,
                output: Vec::new(),
            },
        }
    }

    #[test]
    fn identical_concurrent_calls_adopt_newest_first() {
        let mut blocks = vec![pending_card("first"), pending_card("second")];
        let adopted = adopt_pending_card(&mut blocks, "shell", "ls").expect("pending card");
        let BlockKind::ToolCall { call_id, .. } = &adopted.kind else {
            panic!("adopted block is not a tool call");
        };
        assert_eq!(call_id, "second");
        // a started card isn't pending and never gets re-adopted; the next
        // start falls through to the older identical card.
        if let BlockKind::ToolCall { started, .. } = &mut adopted.kind {
            *started = Some(std::time::Instant::now());
        }
        let adopted = adopt_pending_card(&mut blocks, "shell", "ls").expect("first card");
        let BlockKind::ToolCall { call_id, .. } = &adopted.kind else {
            panic!("adopted block is not a tool call");
        };
        assert_eq!(call_id, "first");
        if let BlockKind::ToolCall { started, .. } = &mut adopted.kind {
            *started = Some(std::time::Instant::now());
        }
        // nothing left pending, and other tools never match
        assert!(adopt_pending_card(&mut blocks, "shell", "ls").is_none());
        assert!(adopt_pending_card(&mut blocks, "read", "ls").is_none());
    }
}

impl TuiState {
    /// whether a submitted UI action was an approval-card decision, by its
    /// kind in the displayed document. clears the pending-approval modal only
    /// for real decisions.
    fn ui_action_is_approval(
        &self,
        ui_id: &str,
        revision: u64,
        node_id: &str,
        action_id: &str,
    ) -> bool {
        self.blocks
            .iter()
            .rev()
            .find_map(|b| match &b.kind {
                BlockKind::Ui {
                    ui_id: id,
                    revision: rev,
                    document,
                } if id == ui_id && *rev == revision => Some(document),
                _ => None,
            })
            .and_then(|doc| doc.find_action(node_id, action_id))
            .is_some_and(|a| matches!(a.kind, pantheon_api::ui::ActionKind::Approval { .. }))
    }

    /// toggle the sidebar (`^b`): >=160 cols flips the split sidebar; below
    /// it flips the floating overlay. overlay only arms when toggled on below
    /// 160, so narrowing a wide terminal doesn't pop it open unprompted.
    pub fn toggle_sidebar(&mut self) {
        self.show_sidebar = !self.show_sidebar;
        self.sidebar_overlay = self.show_sidebar && self.term_width < 160;
    }

    /// whether the floating overlay is open this frame: overlay flag AND
    /// sub-160-col terminal. one predicate for rendering and Esc dismissal so
    /// they can't drift.
    pub fn sidebar_overlay_open(&self) -> bool {
        self.sidebar_overlay && self.term_width < 160
    }

    /// whether the sidebar is drawn this frame: >=160 cols and not toggled
    /// off. below 160 the layout is single-column; a toggled-on sidebar
    /// renders only as the floating overlay. mirrors the split decision in
    /// `render_body` - every layout branch must use this, never a partial
    /// area width.
    pub fn sidebar_visible(&self) -> bool {
        self.term_width >= 160 && self.show_sidebar
    }

    /// flip the sidebar's bottom card (activity | todo), `^g`. manual by
    /// design - the operator picks.
    pub fn toggle_sidebar_view(&mut self) {
        self.sidebar_view = match self.sidebar_view {
            SidebarView::Agent => SidebarView::Todo,
            SidebarView::Todo => SidebarView::Agent,
        };
    }

    /// flip Build/Plan (Ctrl+P; bare Tab stays an alias). sidebar tag flips,
    /// live turn shows "Planning...", and the sidebar auto-switches (Plan ->
    /// todo, Build -> agent). callers must also mirror into the runtime via
    /// [`apply_plan_mode_to_session`] - that's what actually gates writes.
    pub fn toggle_plan_mode(&mut self) {
        self.plan_mode = !self.plan_mode;
        // No status-line write: `status_line` is the form prompt, and the
        // composer row already carries Build or Plan. The old write was
        // invisible state pretending to be feedback.
        // sidebar auto-switch by mode; ^g still toggles manually
        self.sidebar_view = if self.plan_mode {
            SidebarView::Todo
        } else {
            SidebarView::Agent
        };
        if !self.ready {
            self.set_activity_status(if self.plan_mode {
                "Planning...".to_string()
            } else {
                "Thinking...".to_string()
            });
        }
    }

    /// mirror the Build/Plan toggle into the runtime session so Tab actually
    /// gates tools, not just labels. the runtime reads the mode at every
    /// tool gate; a mid-turn flip applies from the next call, never kills a
    /// running one.
    fn apply_plan_mode_to_session(&self, session: &Session) {
        session.set_mode(if self.plan_mode {
            AgentMode::Plan
        } else {
            AgentMode::Build
        });
        // permission mode rides the same push as the plan toggle, so any
        // path syncing one syncs both and they can't drift in the runtime.
        session.set_permission_mode(self.permission_mode);
    }

    /// cycle permission mode (Ask -> Smart -> AllowAll -> Ask) and mirror it
    /// into the runtime. decides whether an approval-gated call parks, is
    /// judged, or runs; the gate reads it fresh per batch, so a flip applies
    /// from the next call and never retroactively kills a running one.
    pub fn cycle_permission_mode(&mut self) {
        self.permission_mode = match self.permission_mode {
            PermissionMode::Ask => PermissionMode::Smart,
            PermissionMode::Smart => PermissionMode::AllowAll,
            PermissionMode::AllowAll => PermissionMode::Ask,
        };
        // A safety toggle has to say what it now does, in words: the composer
        // row shows the label, this line says what that label means, once,
        // where the operator is already looking.
        let copy = pantheon_api::ui_copy::permission(self.permission_mode);
        self.add_status(format!("Permission mode: {} - {}", copy.label, copy.hint));
    }

    /// set the last activity string. state, not chrome: nothing renders it as
    /// a status line; live state lives in the transcript.
    pub fn set_activity_status(&mut self, status: String) {
        if status != self.activity_status {
            self.activity_status = status;
        }
    }

    /// park an approval for `run_id`: parse the tool identity from the scope,
    /// record it, raise the amber tab dot. shared by the visible path (also
    /// renders the card) and background runs (dot only). returns (tool,
    /// sentence, target).
    fn park_approval(&mut self, run_id: &str, scope: &str) -> (String, String, String) {
        // parse tool identity out of the scope so the card renders even when
        // the live `last_tool` belongs to another run.
        let (tool, args) = parse_scope(scope)
            .map(|(_, t, a)| (t.to_string(), a.to_string()))
            .unwrap_or_else(|| {
                self.last_tool
                    .clone()
                    .unwrap_or_else(|| ("tool".to_string(), String::new()))
            });
        let (sentence, target) = describe_tool_action(&tool, &args);
        self.approvals.insert(
            run_id.to_string(),
            (scope.to_string(), tool.clone(), args.clone()),
        );
        self.tabs.set_approval(run_id, true);
        (tool, sentence, target)
    }

    /// park a clarify question for `run_id`, same pattern as
    /// [`TuiState::park_approval`]: the map holds the truth, the tab dot is
    /// the background signal.
    fn park_clarify(&mut self, run_id: &str, req: ClarifyRequest) {
        self.clarifies.insert(run_id.to_string(), req);
        self.tabs.set_approval(run_id, true);
    }

    /// background-run events: the run isn't the visible session, so the
    /// visible transcript/input/status stay untouched. only the run's tab
    /// dot and parked decision state may change.
    fn handle_background_event(&mut self, ev: &RuntimeErrorEvent, run_id: &str) {
        match ev {
            // liveness: the tab dot tracks work the user can't see
            RuntimeErrorEvent::TurnStarted { .. } | RuntimeErrorEvent::RunStarted { .. } => {
                self.tabs.set_busy(run_id, true);
            }
            RuntimeErrorEvent::ToolStarted { tool, call_id, .. } => {
                self.tabs.set_busy(run_id, true);
                // capture the step for the activity timeline when this run
                // belongs to a `/btw` background task.
                if let Some(t) = self.bg_tasks.iter_mut().find(|t| t.run_id == run_id) {
                    t.steps.push(activity::BgStep::started(tool, call_id));
                    if t.steps.len() > bg::MAX_BG_STEPS {
                        t.steps.remove(0);
                    }
                }
            }
            RuntimeErrorEvent::ToolCompleted { call_id, .. } => {
                if let Some(t) = self.bg_tasks.iter_mut().find(|t| t.run_id == run_id) {
                    // exact call id only. falling back to the newest live step
                    // for this tool could finish the wrong parallel call's
                    // step; unmatched completion leaves it running instead of
                    // misattributing it.
                    if let Some(s) = t.steps.iter_mut().rev().find(|s| {
                        s.call_id == *call_id && s.status == activity::StepStatus::Running
                    }) {
                        s.finish(true);
                    }
                }
            }
            RuntimeErrorEvent::RunCompleted { .. }
            | RuntimeErrorEvent::RunFailed { .. }
            | RuntimeErrorEvent::RunCanceled { .. }
            | RuntimeErrorEvent::TurnCompleted { .. }
            | RuntimeErrorEvent::TurnFailed { .. } => {
                self.tabs.set_busy(run_id, false);
            }
            // subagent lifecycle on a background tab: recorded against the
            // parent run so the timeline shows it when that tab is visible.
            // the visible-session arm dedupes the same events.
            RuntimeErrorEvent::AgentSpawned { agent, .. }
            | RuntimeErrorEvent::AgentMessage { agent, .. } => {
                activity::record_spawned(&mut self.subagents, run_id, agent);
            }
            RuntimeErrorEvent::AgentCompleted { agent, .. } => {
                activity::record_completed(&mut self.subagents, run_id, agent);
            }
            // decisions park durably; the card renders on tab switch
            RuntimeErrorEvent::ApprovalRequested { scope, .. } => {
                self.park_approval(run_id, scope);
            }
            RuntimeErrorEvent::ApprovalGranted { .. }
            | RuntimeErrorEvent::ApprovalDenied { .. } => {
                self.approvals.remove(run_id);
                self.tabs.set_approval(run_id, false);
            }
            RuntimeErrorEvent::UserInputRequested {
                call_id,
                question,
                options,
                ..
            } => {
                self.park_clarify(
                    run_id,
                    ClarifyRequest {
                        call_id: call_id.clone(),
                        question: question.clone(),
                        options: options.clone(),
                    },
                );
            }
            RuntimeErrorEvent::UserInputProvided { .. } => {
                self.clarifies.remove(run_id);
                self.tabs.set_approval(run_id, false);
            }
            // everything else is visible-session UI; a background run has no
            // business touching it
            _ => {}
        }
    }

    /// process a runtime event into a transcript block.
    ///
    /// background-run safety: events for a run that isn't the visible session
    /// only touch that run's tab dot / parked decision; the visible
    /// transcript/input/status belong to the active session alone.
    pub fn handle_runtime_event(&mut self, ev: &RuntimeErrorEvent) {
        if let Some(rid) = event_run_id(ev) {
            if rid != self.session_id {
                self.handle_background_event(ev, rid);
                return;
            }
        }
        match ev {
            RuntimeErrorEvent::ToolStarted {
                tool,
                args,
                call_id,
                ..
            } => {
                self.last_tool = Some((tool.clone(), args.clone()));
                // drive activity from the real tool identity: search ->
                // Searching, edit -> Editing, plan/todo -> Planning, else
                // Thinking. in plan mode the phase stays Planning the whole turn.
                self.set_activity_status(if self.plan_mode {
                    "Planning...".to_string()
                } else {
                    activity::status_for_tool(tool, args)
                });
                // snapshot edit targets for the inline diff at completion: the
                // tool is about to rewrite these files, so capture "before" now.
                let targets = crate::diffview::edit_targets(tool, args);
                if !targets.is_empty() {
                    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
                    let snaps: Vec<_> = targets
                        .iter()
                        .take(crate::diffview::MAX_DIFF_FILES)
                        .filter_map(|p| crate::diffview::snapshot_file(&cwd.join(p)))
                        .collect();
                    if !snaps.is_empty() {
                        self.pending_snaps.insert(call_id.clone(), snaps);
                    }
                }
                // provider streaming already announced the call before the
                // runtime had a stable id. adopt the pending card by
                // name+args instead of rendering a duplicate. newest-first:
                // with two identical concurrent calls, oldest-first adopted
                // the wrong card.
                let pending = adopt_pending_card(&mut self.blocks, tool, args);
                if let Some(block) = pending {
                    if let BlockKind::ToolCall {
                        args: saved_args,
                        call_id: saved_id,
                        started,
                        ..
                    } = &mut block.kind
                    {
                        *saved_args = args.clone();
                        *saved_id = call_id.clone();
                        *started = Some(std::time::Instant::now());
                    }
                } else {
                    self.blocks.push(TranscriptBlock {
                        kind: BlockKind::ToolCall {
                            name: tool.clone(),
                            args: args.clone(),
                            ok: None,
                            call_id: call_id.clone(),
                            started: Some(std::time::Instant::now()),
                            duration: None,
                            error: None,
                            tokens: None,
                            expanded: false,
                            output: Vec::new(),
                        },
                    });
                }
            }
            RuntimeErrorEvent::ToolCompleted { call_id, .. } => {
                // flip the matching still-running card, exact call id only.
                // falling back to the newest still-running card for this tool
                // flipped the wrong parallel call's duration/tokens; unmatched
                // completion leaves cards running rather than misattributing.
                self.tools_used = self.tools_used.saturating_add(1);
                let target = self.blocks.iter_mut().rev().find(|b| {
                    matches!(&b.kind, BlockKind::ToolCall { call_id: c, ok: None, .. } if c == call_id)
                });
                if let Some(block) = target {
                    if let BlockKind::ToolCall {
                        ok,
                        started,
                        duration,
                        tokens,
                        expanded,
                        ..
                    } = &mut block.kind
                    {
                        *ok = Some(true);
                        if let Some(s) = started.take() {
                            *duration = Some(s.elapsed());
                        }
                        // done cards auto-collapse to their summary; failed
                        // ones expand (see the failure arm)
                        *expanded = false;
                        // freeze the live token count on the card
                        *tokens = Some(self.tokens_used + self.turn_estimate);
                    }
                }
                // inline diff: compare the pre-tool snapshots with the files
                // as they are now. missing/unchanged -> no diff, no block.
                if let Some(snaps) = self.pending_snaps.remove(call_id) {
                    let mut lines = Vec::new();
                    for snap in snaps.iter().take(crate::diffview::MAX_DIFF_FILES) {
                        if let Some(mut d) = crate::diffview::diff_snapshot(snap) {
                            lines.append(&mut d);
                        }
                    }
                    if !lines.is_empty() {
                        self.blocks.push(TranscriptBlock {
                            kind: BlockKind::Diff {
                                lines,
                                expanded: false,
                            },
                        });
                    }
                }
            }
            RuntimeErrorEvent::ToolOutput { .. } => {
                // output content rides the ToolMessage into the transcript;
                // the card itself flips on ToolCompleted
            }
            RuntimeErrorEvent::ToolMessage { message, .. } => {
                // tool result feeds the shell card: `$ cmd` with collapsible
                // output, opencode-style. other tools' results stay
                // model-side; their cards keep the one-line shape.
                if !matches!(message.role, pantheon_api::message::Role::Tool) {
                    return;
                }
                let Some(call_id) = message.tool_call_id.clone() else {
                    return;
                };
                let target = self.blocks.iter_mut().rev().find(|b| {
                    matches!(&b.kind, BlockKind::ToolCall { call_id: c, name, .. } if c == &call_id && name == "shell")
                });
                if let Some(block) = target {
                    if let BlockKind::ToolCall { output, .. } = &mut block.kind {
                        output.extend(message.content.lines().map(str::to_string));
                        self.scroll_to_bottom();
                    }
                }
            }
            RuntimeErrorEvent::ApprovalRequested { run_id, scope } => {
                // park first (map + tab dot), then render the visible card.
                // background runs were filtered above, so this is always
                // the visible session.
                let (tool, sentence, target) = self.park_approval(run_id, scope);
                self.blocks.push(TranscriptBlock {
                    kind: BlockKind::Approval {
                        tool,
                        sentence,
                        target,
                        decision: None,
                    },
                });
                self.scroll_to_bottom();
                self.pending_approval = Some((run_id.clone(), scope.clone()));
                self.status_line = "permission required".into();
            }
            // sibling decision, resolved elsewhere (another client, a
            // re-entered session): collapse the card instead of leaving it
            // pending.
            RuntimeErrorEvent::ApprovalGranted { run_id, .. } => {
                self.approvals.remove(run_id);
                self.tabs.set_approval(run_id, false);
                self.resolve_approval_block(Some(true));
                self.pending_approval = None;
            }
            RuntimeErrorEvent::ApprovalDenied { run_id, .. } => {
                self.approvals.remove(run_id);
                self.tabs.set_approval(run_id, false);
                self.resolve_approval_block(Some(false));
                self.pending_approval = None;
            }
            // ask_user parked the run: same decision pattern as approval,
            // but cyan with numbered options plus free text.
            RuntimeErrorEvent::UserInputRequested {
                run_id,
                call_id,
                question,
                options,
            } => {
                let req = ClarifyRequest {
                    call_id: call_id.clone(),
                    question: question.clone(),
                    options: options.clone(),
                };
                self.park_clarify(run_id, req.clone());
                self.blocks.push(TranscriptBlock {
                    kind: BlockKind::Clarify {
                        question: question.clone(),
                        options: options.clone(),
                        answered: None,
                    },
                });
                self.scroll_to_bottom();
                self.pending_clarify = Some(req);
                self.status_line = "input requested".into();
            }
            RuntimeErrorEvent::UserInputProvided {
                run_id, call_id, ..
            } => {
                let _ = call_id;
                self.clarifies.remove(run_id);
                self.tabs.set_approval(run_id, false);
                self.pending_clarify = None;
            }
            RuntimeErrorEvent::RunProgress { detail, .. } => {
                self.status_line = detail.clone();
            }
            RuntimeErrorEvent::AgentSpawned {
                agent,
                run_id,
                call_id,
                child_run_id,
            } => {
                // feed the activity timeline (dedupe collapses the engine +
                // runtime double-announce), then the transcript's Swarm
                // block: same call id joins one block, so agent rows render
                // once (see swarm_spawn).
                activity::record_spawned(&mut self.subagents, run_id, agent);
                swarm_spawn(
                    &mut self.blocks,
                    call_id.clone(),
                    child_run_id.clone(),
                    agent,
                );
            }
            // parent engine announces the delegation before the runtime
            // records it; the timeline dedupes against the AgentSpawned
            // that follows.
            RuntimeErrorEvent::AgentMessage { agent, run_id } => {
                activity::record_spawned(&mut self.subagents, run_id, agent);
            }
            RuntimeErrorEvent::AgentCompleted {
                agent,
                run_id,
                call_id,
                ..
            } => {
                activity::record_completed(&mut self.subagents, run_id, agent);
                swarm_complete(&mut self.blocks, call_id.as_deref(), agent);
            }
            // A delivered agent message is transcript content, not a counter:
            // it renders as its own sender-labelled block so the operator can
            // read what the subagent actually reported.
            RuntimeErrorEvent::AgentMessageDelivered {
                sender,
                kind,
                content,
                ..
            } => {
                if !content.trim().is_empty() {
                    self.blocks.push(TranscriptBlock {
                        kind: BlockKind::AgentNote {
                            sender: sender.clone(),
                            kind: kind.clone(),
                            text: content.clone(),
                        },
                    });
                }
            }
            RuntimeErrorEvent::CheckpointCreated { name, .. } => {
                // inspector sidebar data: deduped, visible session only
                // (handle_runtime_event already filtered other runs).
                if !self.checkpoint_names.iter().any(|n| n == name) {
                    self.checkpoint_names.push(name.clone());
                }
            }
            // title generation (aux or /name) lands as a durable event; the
            // header follows it with no polling.
            RuntimeErrorEvent::SessionTitled { run_id, title, .. } => {
                self.title = Some(title.clone());
                // the tab bar showed the id stem until now; sync it so the
                // fresh title appears without waiting for a refresh.
                self.tabs.set_title(run_id, title);
            }
            // mid-turn steering delivered: mark it visibly so the redirect is
            // obvious, distinct from an ordinary user message.
            RuntimeErrorEvent::SteeringProvided { text, .. } => {
                self.blocks.push(TranscriptBlock {
                    kind: BlockKind::Status(format!("steered: {text}")),
                });
            }
            // agent-published structured UI (`render_ui`). stored raw;
            // `render_block` degrades it to this client's capabilities at
            // draw time.
            RuntimeErrorEvent::UiContent {
                ui_id, document, ..
            } => {
                if document.validate().is_ok() {
                    self.blocks.push(TranscriptBlock {
                        kind: BlockKind::Ui {
                            ui_id: ui_id.clone(),
                            revision: 0,
                            document: document.clone(),
                        },
                    });
                    self.scroll_to_bottom();
                }
            }
            // live revision: replace only when newer, so out-of-order replays
            // can't regress the view.
            RuntimeErrorEvent::UiUpdated {
                ui_id,
                revision,
                document,
                ..
            } => {
                if document.validate().is_err() {
                    return;
                }
                if let Some(block) = self
                    .blocks
                    .iter_mut()
                    .rev()
                    .find(|b| matches!(&b.kind, BlockKind::Ui { ui_id: id, .. } if id == ui_id))
                {
                    if let BlockKind::Ui {
                        revision: cur,
                        document: cur_doc,
                        ..
                    } = &mut block.kind
                    {
                        if *revision > *cur {
                            *cur = *revision;
                            *cur_doc = document.clone();
                        }
                    }
                }
            }
            // turn parked on a UI approval card: modal decision like the
            // approval card (a approve, d deny, Esc deny).
            RuntimeErrorEvent::UiActionRequested {
                run_id,
                ui_id,
                call_id,
            } => {
                self.pending_ui_approval = Some((run_id.clone(), ui_id.clone(), call_id.clone()));
                self.status_line = "UI decision required".into();
                self.scroll_to_bottom();
            }
            // UI action resolved elsewhere (another client): clear the modal
            // only for an approval DECISION. form/tool submissions on the
            // same document mustn't clear it (the runtime classifies park
            // resolution the same way).
            RuntimeErrorEvent::UiActionSubmitted {
                ui_id,
                revision,
                node_id,
                action_id,
                ..
            } => {
                if let Some((_, pending_ui, _)) = &self.pending_ui_approval {
                    if pending_ui == ui_id
                        && self.ui_action_is_approval(ui_id, *revision, node_id, action_id)
                    {
                        self.pending_ui_approval = None;
                    }
                }
            }
            RuntimeErrorEvent::ContextTrimmed { run_id, .. }
            | RuntimeErrorEvent::ContextCompressed { run_id, .. } => {
                self.blocks.push(TranscriptBlock {
                    kind: BlockKind::Status(format!("context trimmed for run {run_id}")),
                });
            }
            RuntimeErrorEvent::ToolInterrupted { call_id, .. } => {
                // mark the card interrupted so it doesn't leave a live spinner
                if let Some(pos) = self.blocks.iter().rposition(|b| {
                    matches!(&b.kind, BlockKind::ToolCall { call_id: cid, .. } if cid == call_id)
                }) {
                    self.blocks[pos].kind = BlockKind::Status("tool interrupted".to_string());
                }
            }
            _ => {}
        }
    }

    /// collapse the newest still-pending approval card to its resolved marker
    /// (`● approved` / `● denied`)
    fn resolve_approval_block(&mut self, decision: Option<bool>) {
        self.resolve_approval_block_for(None, decision);
    }

    /// collapse a still-pending approval card to its decided marker. with a
    /// tool name, the newest pending card FOR THAT TOOL collapses - resolving
    /// purely by recency collapsed the wrong card when two runs (parallel/
    /// background) had pending cards. no tool name -> newest pending, as before.
    fn resolve_approval_block_for(&mut self, tool: Option<&str>, decision: Option<bool>) {
        if let Some(block) = self.blocks.iter_mut().rev().find(|b| match &b.kind {
            BlockKind::Approval {
                tool: t,
                decision: None,
                ..
            } => tool.is_none_or(|want| t == want),
            _ => false,
        }) {
            if let BlockKind::Approval { decision: d, .. } = &mut block.kind {
                *d = decision;
            }
        }
    }

    /// collapse the newest still-pending clarify card to its answered marker
    /// (`● answered: ...`)
    fn resolve_clarify_block(&mut self, answer: &str) {
        if let Some(block) = self
            .blocks
            .iter_mut()
            .rev()
            .find(|b| matches!(&b.kind, BlockKind::Clarify { answered: None, .. }))
        {
            if let BlockKind::Clarify { answered, .. } = &mut block.kind {
                *answered = Some(answer.to_string());
            }
        }
    }

    /// collapse the newest still-pending confirm card
    fn resolve_confirm_block(&mut self, decided: bool) {
        if let Some(block) = self
            .blocks
            .iter_mut()
            .rev()
            .find(|b| matches!(&b.kind, BlockKind::Confirm { decided: None, .. }))
        {
            if let BlockKind::Confirm { decided: d, .. } = &mut block.kind {
                *d = Some(decided);
            }
        }
    }

    /// how long the first Esc stays armed; the second Esc inside this window
    /// is what actually cancels the run.
    pub const ARM_WINDOW: Duration = Duration::from_millis(1500);

    /// handle Esc. returns true when the caller must cancel the run, which
    /// only happens on a confirmed second Esc.
    ///
    /// running: second Esc interrupts. idle: first arms, second inside the
    /// window offers to rewind the last turn (explicit `y`/`n`, so a stray
    /// keypress does nothing). idle Esc never interrupts.
    ///
    /// extracted from the event loop so the arm/confirm/stale rules are
    /// testable against the shipped code rather than a copy.
    pub fn press_esc(&mut self) -> bool {
        // Idle with a draft: Esc discards the draft (the muscle memory from
        // Claude Code and every other REPL). It must not also arm the
        // interrupt/rewind path, or the second Esc would rewind after a
        // gesture the user meant as "clear this line".
        if self.ready && !self.interrupted && !self.input.trim().is_empty() {
            self.clear_composer();
            self.interrupt_armed_at = None;
            self.rewind_offer = None;
            return false;
        }
        if !self.ready && !self.interrupted {
            match self.interrupt_armed_at {
                Some(t) if t.elapsed() < Self::ARM_WINDOW => {
                    self.interrupt_armed_at = None;
                    self.interrupted = true;
                    self.status_line = "interrupting...".into();
                    return true;
                }
                _ => {
                    self.interrupt_armed_at = Some(Instant::now());
                    self.status_line = "press esc again to interrupt".into();
                }
            }
        } else if let Some(t) = self.interrupt_armed_at {
            // second Esc while idle: inside the window, offer rewind when
            // there's a turn to roll back to, otherwise disarm as before.
            // a stale arm re-arms instead of firing.
            self.interrupt_armed_at = None;
            if t.elapsed() < Self::ARM_WINDOW {
                match self.rewind_candidate() {
                    Some(offer) => {
                        self.rewind_offer = Some(offer);
                        self.status_line = "rewind last turn? [y]es [n]o".into();
                    }
                    None => {
                        self.status_line = "ready".into();
                    }
                }
            } else {
                self.interrupt_armed_at = Some(Instant::now());
            }
        } else if !self.interrupted {
            // first Esc while idle: arm the rewind offer path. never
            // interrupts; begin_turn clears the arm.
            self.interrupt_armed_at = Some(Instant::now());
        }
        false
    }

    /// `/goal` iteration gate. returns the refusal message when the active
    /// goal's budget is exhausted, else `None`. extracted so the rule is
    /// testable.
    pub fn goal_refusal(&self) -> Option<String> {
        let g = self.goal.as_ref()?;
        if g.iterations_used >= g.max_iterations {
            Some(format!(
                "goal iteration budget exhausted ({}/{}). /goal iterations N to raise it, /goal clear to drop the goal.",
                g.iterations_used, g.max_iterations
            ))
        } else {
            None
        }
    }

    /// consume one goal iteration. call when a turn starts under a goal
    pub fn consume_goal_iteration(&mut self) {
        if let Some(g) = self.goal.as_mut() {
            g.iterations_used = g.iterations_used.saturating_add(1);
        }
    }

    /// begin a turn for `msg`. returns true when the caller should start the
    /// loop; false queues the message because a turn is already running, so
    /// Enter never spawns a second loop. a newer queued message replaces the
    /// older one - one slot, latest intent, drained on TurnComplete.
    ///
    /// extracted from the event loop so the guard rules are testable against
    /// the shipped code rather than a copy.
    pub fn begin_turn(&mut self, msg: String) -> bool {
        if !self.ready {
            if self.queue_mode == pantheon_api::config::QueueMode::Collect {
                // Collect: a burst becomes one turn, so append instead of
                // replacing. Blank lines keep the messages distinguishable.
                let entry = self
                    .queued_messages
                    .entry(self.session_id.clone())
                    .or_default();
                if !entry.is_empty() {
                    entry.push_str("\n\n");
                }
                entry.push_str(&msg);
            } else {
                self.queued_messages.insert(self.session_id.clone(), msg);
            }
            return false;
        }
        self.ready = false;
        self.status_line = "working".to_string();
        self.interrupt_armed_at = None;
        self.interrupted = false;
        // fresh working status: Thinking..., or Planning... in plan mode.
        // state only; the live indicator is the transcript's thought block /
        // tool card, not a status line.
        self.set_activity_status(if self.plan_mode {
            "Planning...".to_string()
        } else {
            "Thinking...".to_string()
        });
        // fresh per-turn telemetry: last turn's in/out must not leak here.
        // reset the estimate too, so a provider that never reports Usage
        // doesn't accumulate a previous total forever. `tokens_used` comes
        // from Usage (the provider's session total, not per-turn).
        self.turn_in = None;
        self.turn_out = None;
        self.turn_estimate = 0;
        self.turn_started_at = Some(Instant::now());
        true
    }

    /// clear transient modal/overlay state: UI that acts on the visible
    /// session and mustn't survive a tab switch, a new tab, or a reset.
    /// durable parked decisions (`approvals`/`clarifies` maps, tab dots) are
    /// NOT touched - `switch_to_run` rehydrates the target run's cards from
    /// them. reset clears the maps separately.
    pub fn clear_transient_modals(&mut self) {
        self.rewind_offer = None;
        self.pending_confirm = None;
        self.pending_reflect = None;
        self.pending_approval = None;
        self.pending_clarify = None;
        self.pending_ui_approval = None;
        self.form_fill = None;
        self.secrets_form = None;
        self.editor = None;
        self.timeline = None;
        self.mention = None;
        self.palette = None;
        self.arg_complete = None;
        self.models = None;
        self.providers = None;
        self.history = None;
        self.history_rename = None;
        self.permissions = None;
        self.show_shortcuts = false;
        self.sidebar_overlay = false;
        self.img.preview = None;
        self.checkpoint_names.clear();
    }

    /// take the message queued for the visible run, if any
    pub fn take_queued(&mut self) -> Option<String> {
        let run_id = self.session_id.clone();
        self.queued_messages.remove(&run_id)
    }

    /// take the message queued for one run. used on turn completion so other
    /// tabs' queued follow-ups stay parked.
    pub fn take_queued_for(&mut self, run_id: &str) -> Option<String> {
        self.queued_messages.remove(run_id)
    }

    /// queue or replace a follow-up message for one run
    pub fn queue_message(&mut self, run_id: &str, msg: String) {
        if msg.is_empty() {
            self.queued_messages.remove(run_id);
        } else {
            self.queued_messages.insert(run_id.to_string(), msg);
        }
    }

    /// queued follow-up for the visible run, if any. read-only, for renderers/tests
    pub fn queued_message(&self) -> Option<&str> {
        self.queued_messages
            .get(&self.session_id)
            .map(String::as_str)
    }

    /// reset ephemeral turn state, keep session identity/title/ledger.
    /// clears the transcript like `/clear`, drops any queued message,
    /// releases per-turn state.
    ///
    /// returns true when a turn was in flight; the caller cancels it
    /// cooperatively, same path as double-Esc. pure, so reset rules are
    /// testable.
    pub fn reset_ephemeral(&mut self) -> bool {
        let was_running = !self.ready;
        self.blocks.clear();
        self.queued_messages.remove(&self.session_id.clone());
        self.ready = true;
        self.status_line = "ready".to_string();
        self.interrupted = false;
        self.interrupt_armed_at = None;
        self.active_run = None;
        self.turn_started_at = None;
        self.turn_in = None;
        self.turn_out = None;
        self.turn_estimate = 0;
        // clear all transient modal state: a reset mustn't leave approval
        // keys with no card on screen. drop this session's parked decisions
        // and tab dot too - card's gone, so the decision point is gone. the
        // token meter resets with the transcript.
        self.clear_transient_modals();
        let id = self.session_id.clone();
        self.approvals.remove(&id);
        self.clarifies.remove(&id);
        self.tabs.set_approval(&id, false);
        self.tokens_used = 0;
        self.session_tokens = 0;
        self.cost_cents = 0;
        was_running
    }

    /// which run an interrupt should cancel: the in-flight turn's run when
    /// there is one, else the selected session. pure, tested below.
    pub fn interrupt_target(&self) -> &str {
        self.active_run.as_deref().unwrap_or(&self.session_id)
    }

    /// recompute the visible turn gate from the ledger lease. the only place
    /// tab switching repairs `ready`/`active_run`: durable leases, not the
    /// previous tab's in-memory flags, decide whether the visible run is busy.
    pub fn sync_turn_state_from_lease(&mut self, busy: bool) {
        self.ready = !busy;
        self.active_run = if busy {
            Some(self.session_id.clone())
        } else {
            None
        };
        self.status_line = if busy {
            "working".to_string()
        } else {
            "ready".to_string()
        };
        self.interrupted = false;
        self.interrupt_armed_at = None;
    }

    /// mark a turn finished. `focused` says whether the tab is visible: a
    /// background finish raises the badge instead of touching what the user
    /// is doing.
    ///
    /// never touches `input`/`is_inputting` - a background completion mustn't
    /// steal focus. the queued message still drains, since it belongs to this
    /// session's turn machinery, not the tab.
    /// Append the verification-gate card when the finished turn made claims
    /// its tool calls cannot back. Idempotent per turn: a gate already under
    /// the answer is not duplicated (a replayed/resumed turn re-runs this).
    /// Feed this turn's failures into the recurrence ledger (data dir,
    /// `recurrence.jsonl`). Silent on I/O failure: bookkeeping never breaks a
    /// turn. Runs after `apply_verify_gate`, so gate findings are counted in
    /// the same pass that shows them.
    pub fn record_recurrences(&mut self) {
        // Temporary chats write no durable state, including this failure
        // ledger. The in-memory transcript still shows the gate card.
        if self.temporary {
            return;
        }
        let path = crate::terminal::data_dir().join(recurrence::FILE);
        let occurrences = recurrence::turn_occurrences(&self.session_id, &self.blocks);
        recurrence::append(&path, &occurrences);
    }

    pub fn apply_verify_gate(&mut self) {
        if matches!(
            self.blocks.last().map(|b| &b.kind),
            Some(BlockKind::VerifyGate(_))
        ) {
            return;
        }
        let findings = verify_gate::check(&self.blocks);
        if !findings.is_empty() {
            self.blocks.push(TranscriptBlock {
                kind: BlockKind::VerifyGate(findings),
            });
        }
    }

    pub fn on_turn_complete(&mut self, focused: bool) {
        self.ready = true;
        self.status_line = "ready".to_string();
        self.interrupt_armed_at = None;
        self.interrupted = false;
        self.active_run = None;
        self.turn_started_at = None;
        self.turns_completed += 1;
        if focused {
            self.attention = false;
            self.attention_note = None;
            let run_id = self.session_id.clone();
            self.tabs.set_attention(&run_id, false);
        } else {
            self.attention = true;
            self.attention_note = Some(format!("turn {} finished", self.turns_completed));
            let run_id = self.session_id.clone();
            self.tabs.set_attention(&run_id, true);
        }
    }

    /// a background run finished: only its tab dot and badge may change. the
    /// visible session's ready/status/active run/timing/turn count belong to
    /// the active tab and are never touched here.
    pub fn on_background_turn_complete(&mut self, run_id: &str) {
        self.tabs.set_busy(run_id, false);
        self.tabs.set_attention(run_id, true);
        if run_id == self.session_id {
            self.attention = true;
            self.attention_note = Some("a background turn finished".to_string());
        }
    }

    /// clear the background-completion badge: the tab is focused again
    pub fn attention_clear(&mut self) {
        self.attention = false;
        self.attention_note = None;
        let run_id = self.session_id.clone();
        self.tabs.set_attention(&run_id, false);
    }

    /// whether the visible tab has an unread background-completion badge
    pub fn tab_attention(&self) -> bool {
        self.tabs
            .tabs()
            .iter()
            .find(|t| t.run_id == self.session_id)
            .map(|t| t.attention)
            .unwrap_or(self.attention)
    }

    /// open the transcript search panel. A previous query comes back with
    /// it, so Ctrl+F after a jump is a refinement, not a restart.
    pub fn open_search(&mut self) {
        let mut panel = self
            .last_search
            .clone()
            .unwrap_or_else(search::SearchState::open);
        panel.set_query(&self.blocks, &panel.query.clone());
        self.search = Some(panel);
    }

    /// walk the last search's hits by `n` and jump the viewport there.
    /// No last search, no hits, or a running turn -> no-op.
    pub fn search_step(&mut self, n: isize) {
        let Some(panel) = self.last_search.as_mut() else {
            return;
        };
        if panel.hits.is_empty() {
            return;
        }
        let len = panel.hits.len() as isize;
        let next = (panel.sel as isize + n).rem_euclid(len) as usize;
        panel.sel = next;
        self.jump_to_block = panel.current();
        let (pos, total) = (panel.sel + 1, panel.hits.len());
        self.status_line = format!("search: {pos}/{total} \"{}\"", panel.query);
    }

    /// toggle the turn-timeline rail; opening selects the latest turn
    pub fn toggle_timeline(&mut self) {
        match self.timeline.take() {
            Some(_) => {}
            None => {
                let n = timeline::build_turns(&self.blocks).len();
                self.timeline = Some(timeline::TimelineNav::open(n));
            }
        }
    }

    /// open the fullscreen draft editor, carrying the current input draft
    pub fn open_editor(&mut self) {
        let draft = std::mem::take(&mut self.input);
        self.is_inputting = false;
        self.editor = Some(editor::DraftEditor::from_text(&draft));
    }

    /// the turn a rewind would roll back to, `None` when unavailable: no turn
    /// completed, a turn is running, an approval is pending, or a confirm is
    /// already open.
    pub fn rewind_candidate(&self) -> Option<RewindOffer> {
        if !self.ready
            || self.pending_approval.is_some()
            || self.active_run.is_some()
            || self.rewind_offer.is_some()
        {
            return None;
        }
        let mut last_user: Option<(usize, usize, String)> = None;
        for (i, block) in self.blocks.iter().enumerate() {
            if let BlockKind::UserMessage(text) = &block.kind {
                let turn_no = last_user.map(|(_, n, _)| n + 1).unwrap_or(1);
                let preview: String = text.lines().next().unwrap_or("").chars().take(60).collect();
                last_user = Some((i, turn_no, preview));
            }
        }
        last_user.map(|(block_index, turn_no, preview)| RewindOffer {
            turn_no,
            block_index,
            preview,
        })
    }

    /// this turn's tokens/sec. prefers authoritative Usage numbers; falls
    /// back to the live estimate while the turn runs; `None` when there's
    /// nothing honest to divide.
    pub fn turn_rate(&self) -> Option<f64> {
        let elapsed = self.turn_started_at?.elapsed().as_secs_f64();
        if elapsed < 0.5 {
            return None;
        }
        match (self.turn_in, self.turn_out) {
            (Some(i), Some(o)) => Some((i + o) as f64 / elapsed),
            _ if self.turn_estimate > 0 => Some(self.turn_estimate as f64 / elapsed),
            _ => None,
        }
    }

    /// turn number the status bar shows: completed turns + 1 while a turn
    /// runs; `None` before the first turn so the bar shows ` - `
    pub fn display_turn_no(&self) -> Option<u32> {
        let n = self.turns_completed + if self.ready { 0 } else { 1 };
        if n == 0 {
            None
        } else {
            Some(n)
        }
    }

    pub fn add_user_message(&mut self, text: String) {
        self.blocks.push(TranscriptBlock {
            kind: BlockKind::UserMessage(text),
        });
        self.scroll_to_bottom();
    }

    pub fn add_status(&mut self, text: String) {
        // while a slash command runs, its output lines capture into the
        // command buffer instead; `handle_slash` flushes them as one
        // `Command` block when it finishes.
        if let Some((_, buf)) = self.cmd_capture.as_mut() {
            buf.push(text);
            return;
        }
        self.blocks.push(TranscriptBlock {
            kind: BlockKind::Status(text),
        });
        self.scroll_to_bottom();
    }

    /// Say what a command changed, one line under its echo.
    ///
    /// A command that changes a setting says which value it now has and whether
    /// it was saved, before any report or warning it prints;
    /// `render_command_result` draws the line as `└ …` in the success colour
    /// (failure when the command failed). Report-only commands (`/status`,
    /// `/settings`, `/help`) never call this: they changed nothing to announce.
    pub fn announce(&mut self, text: String) {
        if self.cmd_capture.is_some() {
            self.add_status(format!("{ANNOUNCE_MARK} {text}"));
            return;
        }
        // Outside a slash command (the inline picker, the permissions panel)
        // there is no echo to sit under, so the sentence is the whole line.
        self.add_status(text);
    }

    /// Announce a setting change as its own command result: `❯ /cmd` echo,
    /// then `└ …` in the success colour, the Claude shape. Used where a
    /// picker or overlay applies the change outside `handle_slash`'s
    /// capture, so there is no echo to sit under yet. Inside a capture it
    /// is just `announce`: the captured line renders the same way under
    /// the typed command's echo.
    pub fn announce_command(&mut self, cmd: &str, text: String) {
        if self.cmd_capture.is_some() {
            self.announce(text);
            return;
        }
        self.blocks.push(TranscriptBlock {
            kind: BlockKind::Command {
                cmd: cmd.to_string(),
                lines: vec![format!("{ANNOUNCE_MARK} {text}")],
                failed: false,
            },
        });
        self.scroll_to_bottom();
    }

    /// Report a failure the operator has to see.
    ///
    /// Failures used to go to `status_line`, which only the form-fill prompt
    /// renders: a decision that could not be recorded left its card up with no
    /// explanation anywhere on screen. This is the one path a failed decision
    /// or submission takes; the leading `× ` is what `render_block` styles in
    /// the failure colour.
    pub fn add_error(&mut self, text: String) {
        self.add_status(format!("× {text}"));
    }

    pub fn scroll_to_bottom(&mut self) {
        self.scroll_offset = 0;
    }

    /// scroll up into history by `lines`. new blocks reset via
    /// `scroll_to_bottom`; streaming follows the tail while offset is 0.
    /// uncapped on purpose - the renderer clamps against the transcript's
    /// real length, so a hard cap just stranded the top of long transcripts.
    pub fn scroll_up(&mut self, lines: usize) {
        self.scroll_offset = self.scroll_offset.saturating_add(lines);
    }

    /// scroll back down toward the live tail
    pub fn scroll_down(&mut self, lines: usize) {
        self.scroll_offset = self.scroll_offset.saturating_sub(lines);
    }

    // --- Composer cursor + history (arrow keys) -----------------
    // The whole cursor model: char indices, never bytes. Any direct `input = ...` elsewhere leaves the
    // cursor clamped by `composer_cursor`, parked at the end.

    /// Submitted-message history cap: enough for a session's recall,
    /// bounded so a long session cannot grow it without limit.
    pub fn composer_cursor(&self) -> usize {
        self.input_cursor.min(self.input.chars().count())
    }

    fn composer_byte_at(&self, char_idx: usize) -> usize {
        self.input
            .char_indices()
            .nth(char_idx)
            .map(|(b, _)| b)
            .unwrap_or(self.input.len())
    }

    /// Replace the composer text and park the cursor at the end. Use
    /// this (not a bare `input = …`) wherever a new draft is installed:
    /// editor take, rewind draft, tab-switch restore, form-fill start.
    pub fn set_composer_text(&mut self, text: String) {
        self.input = text;
        self.composer_goal_col = None;
        self.input_cursor = self.input.chars().count();
        self.input_history_idx = None;
        self.input_history_draft.clear();
    }

    /// Clear the composer and its recall state.
    pub fn clear_composer(&mut self) {
        self.input.clear();
        self.composer_goal_col = None;
        self.input_cursor = 0;
        self.input_history_idx = None;
        self.input_history_draft.clear();
    }

    /// Insert one char at the cursor. Typing while
    /// recalling ends recall: the recalled text plus the typed char
    /// becomes the new draft.
    pub fn composer_insert_char(&mut self, c: char) {
        self.composer_insert_str(&c.to_string());
    }

    /// Recompute the files named in the draft when the draft changed since the
    /// last frame, so a pasted path shows its chip at once and costs nothing
    /// per frame. Measuring an image reads the file, which is why this is
    /// cached by the draft text rather than recomputed while drawing.
    pub fn refresh_composer_files(&mut self) {
        if self.composer_files_key == self.input {
            return;
        }
        self.composer_files = files::scan(&self.input);
        self.composer_files_key = self.input.clone();
    }

    /// Insert text at the cursor (typing and bracketed paste share it,
    /// so a pasted multi-line block lands at the cursor, not the end).
    pub fn composer_insert_str(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        let at = self.composer_byte_at(self.composer_cursor());
        self.input.insert_str(at, text);
        self.composer_goal_col = None;
        self.input_cursor = self.composer_cursor() + text.chars().count();
        self.input_history_idx = None;
        self.input_history_draft.clear();
    }

    /// Delete the char before the cursor; at the start, a no-op.
    pub fn composer_backspace(&mut self) {
        let cur = self.composer_cursor();
        if cur == 0 {
            return;
        }
        let start = self.composer_byte_at(cur - 1);
        let end = self.composer_byte_at(cur);
        self.input.drain(start..end);
        self.composer_goal_col = None;
        self.input_cursor = cur - 1;
        self.input_history_idx = None;
        self.input_history_draft.clear();
    }

    /// Delete the char under the cursor (Delete key); at the end, a no-op.
    pub fn composer_delete(&mut self) {
        let cur = self.composer_cursor();
        let len = self.input.chars().count();
        if cur >= len {
            return;
        }
        let start = self.composer_byte_at(cur);
        let end = self.composer_byte_at(cur + 1);
        self.input.drain(start..end);
        self.composer_goal_col = None;
        self.input_history_idx = None;
        self.input_history_draft.clear();
    }

    pub fn composer_move_left(&mut self) {
        self.composer_goal_col = None;
        self.input_cursor = self.composer_cursor().saturating_sub(1);
    }

    pub fn composer_move_right(&mut self) {
        self.composer_goal_col = None;
        self.input_cursor = (self.composer_cursor() + 1).min(self.input.chars().count());
    }

    pub fn composer_move_home(&mut self) {
        self.composer_goal_col = None;
        self.input_cursor = 0;
    }

    pub fn composer_move_end(&mut self) {
        self.composer_goal_col = None;
        self.input_cursor = self.input.chars().count();
    }

    /// Move the cursor one line up/down in a multi-line draft, keeping the column
    /// where the target line allows. The column is the stored goal column, so Up onto
    /// a short line then Down returns to where you were. Returns true when the draft
    /// is multi-line; single-line drafts return false so Up/Down can do history.
    pub fn composer_move_vertical(&mut self, dy: isize) -> bool {
        let text = self.input.clone();
        let lines: Vec<&str> = text.split('\n').collect();
        if lines.len() < 2 {
            return false;
        }
        let cur = self.composer_cursor();
        let mut row = 0usize;
        let mut col = cur;
        let mut seen = 0usize;
        for (i, line) in lines.iter().enumerate() {
            let len = line.chars().count();
            if cur <= seen + len {
                row = i;
                col = cur - seen;
                break;
            }
            seen += len + 1;
            if i == lines.len() - 1 {
                row = i;
                col = len;
            }
        }
        let new_row = (row as isize + dy).clamp(0, lines.len() as isize - 1) as usize;
        if new_row == row {
            return true;
        }
        // First vertical move stores the column; later moves reuse it
        // even after crossing a shorter line.
        let goal = self.composer_goal_col.get_or_insert(col);
        let new_len = lines[new_row].chars().count();
        let new_col = (*goal).min(new_len);
        let mut pos = 0usize;
        for line in lines.iter().take(new_row) {
            pos += line.chars().count() + 1;
        }
        self.input_cursor = pos + new_col;
        true
    }

    /// Record a submitted message for Up/Down recall. Called from
    /// `submit_text` only; empty messages and consecutive duplicates
    /// are not stored.
    pub fn composer_push_history(&mut self, msg: &str) {
        if msg.is_empty() {
            return;
        }
        if self.input_history.last().is_some_and(|l| l == msg) {
            return;
        }
        self.input_history.push(msg.to_string());
        if self.input_history.len() > INPUT_HISTORY_CAP {
            let excess = self.input_history.len() - INPUT_HISTORY_CAP;
            self.input_history.drain(..excess);
        }
    }

    /// Walk recall one step older. First step saves the current draft;
    /// the caller restores it via `composer_history_down` past the end.
    /// Returns true when the composer now shows a recalled entry.
    pub fn composer_history_up(&mut self) -> bool {
        if self.input_history.is_empty() {
            return false;
        }
        let idx = match self.input_history_idx {
            None => {
                self.input_history_draft = self.input.clone();
                self.input_history.len() - 1
            }
            Some(i) => i.saturating_sub(1),
        };
        self.input_history_idx = Some(idx);
        self.input = self.input_history[idx].clone();
        self.input_cursor = self.input.chars().count();
        true
    }

    /// Walk recall one step newer; past the newest entry, restore the
    /// draft saved by `composer_history_up` and end recall. Returns
    /// true when recall is still active afterwards, false when it ended
    /// (caller may still have restored the draft).
    pub fn composer_history_down(&mut self) -> bool {
        let Some(idx) = self.input_history_idx else {
            return false;
        };
        if idx + 1 >= self.input_history.len() {
            self.input = std::mem::take(&mut self.input_history_draft);
            self.input_history_idx = None;
            self.input_cursor = self.input.chars().count();
            return false;
        }
        self.input_history_idx = Some(idx + 1);
        self.input = self.input_history[idx + 1].clone();
        self.input_cursor = self.input.chars().count();
        true
    }

    pub fn tick(&mut self) {
        self.elapsed = self.start_time.elapsed();
        self.spinner_tick = self.spinner_tick.wrapping_add(1);
        // Startup warnings: drained here instead of printed, so nothing
        // writes to a terminal the TUI owns, and shown for a few seconds.
        let expired = self
            .startup_warning
            .as_ref()
            .map(|(_, since)| since.elapsed() >= STARTUP_WARNING_TTL)
            .unwrap_or(false);
        if expired {
            self.startup_warning = None;
        }
        let warnings = pantheon_api::logging::take_notices();
        if !warnings.is_empty() {
            self.startup_warning = Some((warnings.join(" · "), Instant::now()));
        }
        // Coarse git refresh: `git status` never runs per frame.
        if self.git_checked_at.elapsed() >= GIT_REFRESH {
            self.refresh_git();
        }
    }

    /// Re-read git metadata for the status bar now. Cheap enough to call
    /// on turn boundaries; silent outside a checkout.
    pub fn refresh_git(&mut self) {
        self.git_label = git::git_label(&std::env::current_dir().unwrap_or_default());
        self.git_checked_at = Instant::now();
    }

    /// Switch the live theme by name. Returns false (and keeps the current
    /// theme) for an unknown name.
    pub fn set_theme(&mut self, name: &str) -> bool {
        match theme::Theme::from_name(name) {
            Some(t) => {
                self.theme = t;
                true
            }
            None => false,
        }
    }
}

/// Icons for transcript cards. Every entry is used
/// by `render_block` below - no speculative glyphs.
mod icon {
    pub const FAILURE: &str = "×";
    pub const AGENT: &str = "→";
    pub const WARN: &str = "⚠";
}

/// Render the full TUI frame: tabs, transcript, composer box.
///
/// Takes `&mut` because a timeline jump pins the viewport to a turn's first block
/// during this render (consuming `jump_to_block`); nothing else mutates.
/// Rebuilds the session tab bar from the run ledger - cheap local query, called on
/// loop start, /new, resume, tab switch and turn completion so titles and busy
/// badges stay current.
/// Rebuilds from the explicit open-tab list. The ledger supplies titles only, never
/// membership: opening a tab opens a session, closing parks it. Parked runs reopen
/// via /sessions or the picker.
fn refresh_tabs(state: &mut TuiState, session: &Arc<Session>) {
    let active = state.session_id.clone();
    // A visible run is an open tab by definition: pin it even if the
    // seed hasn't caught up yet (fresh /new has no ledger row).
    if !state.open_tabs.contains(&active) {
        state.open_tabs.push(active.clone());
    }
    let mut titles: Vec<(String, Option<String>)> = Vec::with_capacity(state.open_tabs.len());
    for id in &state.open_tabs {
        let title = session.supervisor.ledger_title(id).ok().flatten();
        titles.push((id.clone(), title));
    }
    let bg_busy = state.bg_tasks.iter().any(|t| t.status.is_active())
        || state
            .subagents
            .iter()
            .any(|s| s.status == self::activity::SubAgentStatus::Running);
    state.tabs.refresh_from_explicit(
        &titles,
        |id| {
            session.supervisor.has_active_lease(id).unwrap_or(false)
                || (bg_busy && id == active.as_str())
        },
        &active,
    );
    // Re-apply the parked-decision dots: a refresh rebuilds the list
    // and would otherwise drop them.
    for run in state.approvals.keys().chain(state.clarifies.keys()) {
        state.tabs.set_approval(run, true);
    }
    // Cache the full ledger list for the session picker:
    // open tabs come from the tab bar, parked runs from here.
    state.parked_runs = session.supervisor.ledger_list_runs(50).unwrap_or_default();
    // Remember the bar for the next launch. A turn that is still running
    // when the terminal closes keeps its tab because this ran on the turn's
    // last visible event; the ledger is what makes the tab meaningful again.
    persist_open_tabs(state);
}

/// Sync the transcript todo card from the runtime session's todo list.
/// Cheap (one mutex): called every frame before draw. Maps the canonical
/// `pantheon_api::todo` items onto the card's view types; `todo_count`
/// is the not-yet-done count, matching the card header.
fn refresh_todos(state: &mut TuiState, session: &Arc<Session>) {
    use crate::todo_card::{TodoCardItem, TodoStatus as CardStatus};
    use pantheon_api::todo::TodoStatus as ApiStatus;
    let items: Vec<TodoCardItem> = session
        .todo_list()
        .into_iter()
        .map(|i| TodoCardItem {
            content: i.content,
            status: match i.status {
                ApiStatus::Pending => CardStatus::Pending,
                ApiStatus::InProgress => CardStatus::InProgress,
                ApiStatus::Completed => CardStatus::Completed,
            },
        })
        .collect();
    state.apply_todo_items(items);
    sync_inline_todo_card(state);
}

/// Keep the inline transcript todo card in sync. When the sidebar is
/// gone (narrow terminal, or toggled off) the inline card
/// lives in the transcript instead, so the plan stays visible without
/// any keybind: one live block, updated in place as todos progress.
/// Wide mode removes it again - the sidebar owns it there. Idempotent
/// by design: `refresh_todos` calls this every frame, so it only
/// touches `blocks` when the desired state actually changed.
fn sync_inline_todo_card(state: &mut TuiState) {
    let want_card = !state.sidebar_visible() && !state.todo_items.is_empty();
    let pos = state
        .blocks
        .iter()
        .position(|b| matches!(b.kind, BlockKind::Todos(_)));
    match (want_card, pos) {
        (true, Some(i)) => {
            // Refresh in place; a no-op when nothing changed so the
            // transcript never churns.
            if let BlockKind::Todos(items) = &mut state.blocks[i].kind {
                if *items != state.todo_items {
                    *items = state.todo_items.clone();
                }
            }
        }
        (true, None) => {
            state.blocks.push(TranscriptBlock {
                kind: BlockKind::Todos(state.todo_items.clone()),
            });
            state.scroll_to_bottom();
        }
        (false, Some(i)) => {
            state.blocks.remove(i);
        }
        (false, None) => {}
    }
}

impl TuiState {
    /// Apply a fresh todo snapshot: refreshes the count and, only on
    /// first plan creation (empty -> non-empty), auto-switches the
    /// sidebar's bottom card to the todo view. Later updates must not
    /// undo a manual ^g toggle: the previous "switch on every change"
    /// behaviour flipped the operator back to Todo on each progress
    /// update, contradicting the "manual wins" comment.
    pub fn apply_todo_items(&mut self, items: Vec<crate::todo_card::TodoCardItem>) {
        use crate::todo_card::TodoStatus as CardStatus;
        self.todo_count = items
            .iter()
            .filter(|i| i.status != CardStatus::Completed)
            .count();
        let first_plan = self.todo_items.is_empty() && !items.is_empty();
        if self.todo_items != items {
            self.todo_items = items;
            if first_plan {
                self.sidebar_view = SidebarView::Todo;
            }
        }
    }
}

/// File holding the tab bar across restarts: run ids in display order.
const TABS_FILE: &str = "tabs.json";

fn tabs_path() -> PathBuf {
    crate::terminal::data_dir().join(TABS_FILE)
}

/// Remember which conversations were open, in order. Called from
/// `refresh_tabs`, so opening, closing, switching and finishing a turn all
/// update it - including a tab whose turn is still running when the terminal
/// goes away.
fn persist_open_tabs(state: &TuiState) {
    // A temporary chat leaves nothing behind, tabs included.
    if state.temporary {
        return;
    }
    let ids: Vec<&str> = state
        .open_tabs
        .iter()
        .map(String::as_str)
        .take(24)
        .collect();
    if let Ok(json) = serde_json::to_string(&ids) {
        let _ = std::fs::write(tabs_path(), json);
    }
}

/// Seed the open-tab list at startup: the conversations that were open when
/// the app last exited, then the run this launch opens on. Only runs the
/// ledger still knows are restored, so a tab that never had a turn cannot
/// come back as an empty shell.
fn seed_open_tabs(state: &mut TuiState, session: &Arc<Session>) {
    state.open_tabs.clear();
    // A temporary chat starts with its own single tab and restores nothing:
    // it must not pull durable conversations into a process that keeps none.
    if state.temporary {
        state.open_tabs.push(state.session_id.clone());
        return;
    }
    if let Ok(text) = std::fs::read_to_string(tabs_path()) {
        if let Ok(ids) = serde_json::from_str::<Vec<String>>(&text) {
            for id in ids {
                if state.open_tabs.len() >= 12 || state.open_tabs.contains(&id) {
                    continue;
                }
                if session
                    .supervisor
                    .ledger_title(&id)
                    .ok()
                    .flatten()
                    .is_some()
                {
                    state.open_tabs.push(id);
                }
            }
        }
    }
    if !state.open_tabs.contains(&state.session_id) {
        state.open_tabs.push(state.session_id.clone());
    }
}

/// Hydrate a run's pending decisions from the ledger-backed supervisor
/// into the TUI's in-memory maps. Called at startup for the opening
/// session and on every tab switch, so a re-entered session re-renders
/// its approval/clarify cards from durable state rather than from
/// whatever happened to be in memory.
fn hydrate_decisions(state: &mut TuiState, session: &Arc<Session>, run_id: &str) {
    // Approvals: the newest unresolved scope wins (the card shows one
    // decision point; older scopes are superseded by design).
    if let Ok(scopes) = session.supervisor.pending_approvals(run_id) {
        if let Some(scope) = scopes.into_iter().last() {
            let (tool, args) = parse_scope(&scope)
                .map(|(_, t, a)| (t.to_string(), a.to_string()))
                .unwrap_or_else(|| ("tool".to_string(), String::new()));
            state
                .approvals
                .insert(run_id.to_string(), (scope, tool, args));
            state.tabs.set_approval(run_id, true);
        } else {
            state.approvals.remove(run_id);
        }
    }
    // Clarify questions: the newest unresolved one wins.
    if let Ok(pending) = session.supervisor.pending_input(run_id) {
        if let Some((call_id, question, options)) = pending.into_iter().last() {
            state.clarifies.insert(
                run_id.to_string(),
                ClarifyRequest {
                    call_id,
                    question,
                    options,
                },
            );
            state.tabs.set_approval(run_id, true);
        } else {
            state.clarifies.remove(run_id);
        }
    }
}

/// Start a new conversation **in the current tab**: the run the tab was
/// showing is parked (its ledger row stays, `/sessions` reopens it), the tab
/// keeps its position, and the view resets. `Ctrl+T` is what opens a new tab.
fn new_conversation_in_place(state: &mut TuiState, session: &Arc<Session>, status: &str) {
    let old = state.session_id.clone();
    if !state.input.is_empty() {
        state
            .drafts
            .insert(old.clone(), std::mem::take(&mut state.input));
    }
    let fresh = pantheon_runtime::new_run_id();
    // Same tab slot, new run id: the bar keeps its length and order, so
    // "/new" cannot look like it opened another conversation.
    match state.open_tabs.iter_mut().find(|id| **id == old) {
        Some(slot) => *slot = fresh.clone(),
        None => state.open_tabs.push(fresh.clone()),
    }
    state.session_id = fresh;
    // A fresh run has no durable lease yet, so the visible turn gate is idle
    // by definition; queued messages stay keyed to their own run ids.
    state.sync_turn_state_from_lease(false);
    state.blocks.clear();
    state.title = None;
    state.scroll_offset = 0;
    state.clear_transient_modals();
    state.tokens_used = 0;
    state.session_tokens = 0;
    state.turn_estimate = 0;
    state.turn_in = None;
    state.turn_out = None;
    state.cost_cents = 0;
    // A new conversation is a new objective: the old /goal iteration gate
    // must not block it.
    state.goal = None;
    session.set_goal(None);
    state.add_status(status.into());
}

/// Open a fresh session tab: a new run id with an empty transcript.
/// No ledger row until the first turn, so abandoned tabs leave nothing
/// behind. Stashes the current tab's draft first - switching never eats
/// one. Never forces `ready`: a turn may still run for the previous run.
fn new_tab(state: &mut TuiState, session: &Arc<Session>, status: &str) {
    let old = state.session_id.clone();
    if !state.input.is_empty() {
        state.drafts.insert(old, std::mem::take(&mut state.input));
    }
    state.session_id = pantheon_runtime::new_run_id();
    // A fresh run has no durable lease yet, so the visible turn gate is
    // idle by definition. Do not inherit the old tab's busy/interrupted
    // state; queued messages remain keyed to their own run ids.
    state.sync_turn_state_from_lease(false);
    // Opening a tab is explicit membership: the new run joins the
    // open-tab list immediately, ledger row or not.
    if !state.open_tabs.contains(&state.session_id) {
        state.open_tabs.push(state.session_id.clone());
    }
    state.blocks.clear();
    state.title = None;
    state.scroll_offset = 0;
    // Fresh tab, fresh meter and no inherited modals/checkpoints:
    // the old tab's transient state must not leak into the new one.
    state.clear_transient_modals();
    state.tokens_used = 0;
    state.session_tokens = 0;
    state.turn_estimate = 0;
    state.turn_in = None;
    state.turn_out = None;
    state.cost_cents = 0;
    // A new conversation is a new objective: the /goal iteration gate
    // belongs to the old work and must not block the new session.
    state.goal = None;
    session.set_goal(None);
    state.add_status(status.into());
}

/// Close the active tab. Parks the run - never kills it: the draft is
/// stashed, the tab leaves the bar, and the run stays reopenable via
/// /sessions or the session picker. Never strands the session: with no
/// tabs left, a fresh one opens.
fn close_active_tab(state: &mut TuiState, session: &Arc<Session>) {
    let run = state.session_id.clone();
    if !state.input.is_empty() {
        state
            .drafts
            .insert(run.clone(), std::mem::take(&mut state.input));
    }
    // Park: leave the open-tab list, keep the run. It reopens via
    // /sessions or the session picker.
    state.open_tabs.retain(|id| id != &run);
    state.tabs.remove(&run);
    match state.tabs.active_run_id().map(str::to_string) {
        Some(next) => {
            state.add_status(format!(
                "closed tab {run} (run parked, reopen via /sessions)"
            ));
            switch_to_run(state, session, &next, "resumed");
        }
        None => new_tab(
            state,
            session,
            "closed last tab; new tab (unsaved until the first turn)",
        ),
    }
}

/// Switch the visible session to run `id`: reopen the run and rebuild the
/// transcript from the ledger. Shared by /sessions resume and tab keys.
/// Never forces `ready`: a turn may still run for another session and the
/// Enter guard must keep applying to it. `verb` labels the transition
/// block ("resumed", "forked").
fn switch_to_run(state: &mut TuiState, session: &Arc<Session>, id: &str, verb: &str) {
    if id == state.session_id {
        // Same tab re-selected: no transcript rebuild, but transient
        // modal state still must not linger across the switch.
        state.clear_transient_modals();
        state.attention_clear();
        let busy = session
            .supervisor
            .has_active_lease(id)
            .unwrap_or(!state.ready);
        state.sync_turn_state_from_lease(busy);
        return;
    }
    // Transient modals act on the visible session, so clear them first: a click that
    // switches tabs must not leave them armed over the new tab's transcript (and
    // acting on the wrong session). The hydrate below re-arms only the target run's
    // own decisions.
    state.clear_transient_modals();
    // The context meter belongs to the visible tab, so it resets on switch rather
    // than showing the previous tab's tokens. Tabs carry no stored model/profile
    // (model is global session config), so there's nothing per-tab to reload; it
    // re-fills from the new tab's Usage events and its context limit below.
    state.tokens_used = 0;
    state.session_tokens = 0;
    state.turn_estimate = 0;
    state.turn_in = None;
    state.turn_out = None;
    state.cost_cents = 0;
    // Stash the draft of the tab we're leaving; the target's restores
    // below. Switching tabs never eats a draft.
    let old = state.session_id.clone();
    if !state.input.is_empty() {
        state.drafts.insert(old, std::mem::take(&mut state.input));
    } else {
        state.input.clear();
    }
    state.input_cursor = 0;
    // A visible run is an open tab by definition: reopening a parked
    // run re-adds it. Decisions hydrate from the ledger first so the
    // card renders from durable state, not stale memory.
    if !state.open_tabs.contains(&id.to_string()) {
        state.open_tabs.push(id.to_string());
    }
    let _ = session.supervisor.ledger_reopen_run(id);
    hydrate_decisions(state, session, id);
    if let Ok(entries) = session.supervisor.replay(id) {
        state.blocks.clear();
        state.session_id = id.to_string();
        state.title = session.supervisor.ledger_title(id).ok().flatten();
        for item in pantheon_runtime::session::rebuild_transcript(entries) {
            let kind = match item {
                pantheon_runtime::session::TranscriptItem::Message(m) => match m.role {
                    pantheon_api::message::Role::User => BlockKind::UserMessage(m.content.clone()),
                    _ => BlockKind::AssistantMessage(m.content.clone()),
                },
                pantheon_runtime::session::TranscriptItem::ToolCall {
                    call_id,
                    name,
                    args,
                    output,
                    ok,
                } => BlockKind::ToolCall {
                    name,
                    args,
                    ok,
                    call_id,
                    started: None,
                    duration: None,
                    error: if ok == Some(false) {
                        Some(output.join("\n"))
                    } else {
                        None
                    },
                    tokens: None,
                    expanded: false,
                    output,
                },
                // Imported reasoning traces render as thinking blocks.
                pantheon_runtime::session::TranscriptItem::Reasoning(text) => BlockKind::Thinking {
                    text,
                    expanded: false,
                    user_collapsed: false,
                    duration: None,
                },
                // Agent-delivered messages replay as their own blocks.
                pantheon_runtime::session::TranscriptItem::AgentNote { sender, text } => {
                    BlockKind::AgentNote {
                        sender,
                        kind: "message".to_string(),
                        text,
                    }
                }
                // Structured UI: rebuilt at its latest revision.
                pantheon_runtime::session::TranscriptItem::Ui {
                    ui_id,
                    revision,
                    document,
                } => BlockKind::Ui {
                    ui_id,
                    revision,
                    document,
                },
                pantheon_runtime::session::TranscriptItem::Status(text) => BlockKind::Status(text),
            };
            state.blocks.push(TranscriptBlock { kind });
        }
        // Durable decisions: a re-entered session re-renders any still
        // pending approval or clarify card, so the decision point is
        // visible instead of a dead transcript. The keyboard follows the
        // visible session.
        match state.approvals.get(id) {
            Some((scope, tool, args)) => {
                let (sentence, target) = describe_tool_action(tool, args);
                state.blocks.push(TranscriptBlock {
                    kind: BlockKind::Approval {
                        tool: tool.clone(),
                        sentence,
                        target,
                        decision: None,
                    },
                });
                state.pending_approval = Some((id.to_string(), scope.clone()));
            }
            None => state.pending_approval = None,
        }
        match state.clarifies.get(id).cloned() {
            Some(req) => {
                state.blocks.push(TranscriptBlock {
                    kind: BlockKind::Clarify {
                        question: req.question.clone(),
                        options: req.options.clone(),
                        answered: None,
                    },
                });
                state.pending_clarify = Some(req);
            }
            None => state.pending_clarify = None,
        }
        let busy = session.supervisor.has_active_lease(id).unwrap_or(false);
        state.sync_turn_state_from_lease(busy);
        state.scroll_to_bottom();
    }
    let draft = state.drafts.remove(id).unwrap_or_default();
    state.set_composer_text(draft);
    state.attention_clear();
    state.blocks.push(TranscriptBlock {
        kind: BlockKind::Status(format!("{verb} {id}")),
    });
}

/// Render one full frame, then place terminal graphics.
///
/// Inline thumbnails and the image preview are Kitty/Sixel graphics, not
/// ratatui cells, so they are emitted after the widget tree is built (but
/// still inside the draw closure - placement is absolute, order with the
/// cell flush does not matter). `render_transcript` records the viewport
/// each frame; when an overlay covers the transcript the view stays `None`
/// and [`crate::richtext::ImagePaintState::paint`] deletes stale images so
/// they never ghost over fullscreen UI.
pub fn render(state: &mut TuiState, f: &mut Frame) {
    // Reset per frame; render_transcript / render_image_preview set these when they
    // actually draw. Tab geometry resets here too: the fullscreen-overlay branches of
    // `render_main` return before drawing a tab bar, so geometry left from the previous
    // frame would let tab-bar clicks switch sessions behind /sessions. Normal frames
    // re-set both below.
    state.img.view = None;
    state.img.preview_area = None;
    state.tab_bar_area = None;
    state.tab_hits.clear();
    // One reconciliation per frame: the strip and anything reading the centre
    // this frame see the activities the runtime currently reports.
    state.sync_activity();
    render_main(state, f);
    if let Some(form) = &state.secrets_form {
        // Centered secure-form overlay, drawn last so it covers the
        // transcript and composer. The modal renderer owns the layout:
        // wrapped description, focus markers, scope pills, keybind
        // footer. Lines never contain the value, only its bullets.
        crate::secrets_form::render_secret_modal(f, f.area(), form);
    }
    let _ = state.img.paint();
    if let Some(area) = state.img.preview_area {
        let _ = state.img.paint_preview(area);
    }
}

fn render_main(state: &mut TuiState, f: &mut Frame) {
    if state.img.preview.is_some() {
        render_image_preview(f, f.area(), state);
        return;
    }
    if state.history.is_some() {
        render_history(f, f.area(), state);
        return;
    }
    if state.permissions.is_some() {
        render_permissions(f, f.area(), state);
        return;
    }
    if state.panel.is_some() {
        render_panel(f, f.area(), state);
        return;
    }
    if state.models.is_some() {
        render_models(f, f.area(), state);
        return;
    }
    if state.providers.is_some() {
        render_providers(f, f.area(), state);
        return;
    }
    if state.editor.is_some() {
        render_editor(f, f.area(), state);
        return;
    }
    if state.show_shortcuts {
        render_shortcuts(f, f.area(), state);
        return;
    }

    // Near-black base wash: every widget below paints on it.
    let bg = state.theme.bg;
    f.render_widget(Paragraph::new("").style(Style::default().bg(bg)), f.area());

    // Fresh (or /clear'ed) session: the splash owns the chat area and
    // carries its own centered composer, so the bottom input row is
    // folded away until the first block lands.
    if state.blocks.is_empty() {
        let [tab_area, splash_area, bottom_area] = Layout::vertical([
            Constraint::Length(1), // session tabs
            Constraint::Min(1),    // splash
            Constraint::Length(1), // plugin / version line
        ])
        .areas(f.area());
        let tab_hits =
            crate::tabs::render_tab_bar(f, tab_area, &state.tabs, &state.theme, state.spinner_tick);
        state.tab_bar_area = Some(tab_area);
        state.tab_hits = tab_hits;
        render_splash(f, splash_area, state);
        render_splash_bottom(f, bottom_area, state);
    } else {
        // ONE unified session view, baseline shape: tabs → body, and
        // nothing else. The body owns the transcript and the unified
        // composer box (which carries the provider row inside it).
        // There is no separate footer row, no travelling sweep, and no
        // health-alert strip: live state lives in the transcript, and
        // health/diagnostic information lives in `/status`, never in
        // the main view unprompted.
        let outer = Layout::vertical([
            Constraint::Length(1), // session tabs
            Constraint::Min(1),    // body: transcript+composer | sidebar
        ]);
        let [tab_area, body_area] = outer.areas(f.area());
        let tab_hits =
            crate::tabs::render_tab_bar(f, tab_area, &state.tabs, &state.theme, state.spinner_tick);
        state.tab_bar_area = Some(tab_area);
        state.tab_hits = tab_hits;
        render_body(state, f, body_area);
    }
    if state.search.is_some() {
        render_search(f, f.area(), state);
    }
    if state.timeline.is_some() {
        render_timeline(f, f.area(), state);
    }
    if state.mention.is_some() {
        render_mention_picker(f, f.area(), state);
    }
    if state.inline_select.is_some() {
        render_inline_select(f, f.area(), state);
    }
    if state.arg_complete.is_some() {
        render_arg_complete(f, f.area(), state);
    }
    // The palette is not an overlay any more: it docks into the
    // composer, drawn by render_input_block (main view) and
    // render_splash (fresh session) into the height render_left /
    // render_splash reserved for it. Nothing floats over the
    // transcript.
}

/// `/plugins` with no arguments: a navigable panel over the merged installed
/// plugin view, with space/Enter toggling the selected row.
fn plugin_panel() -> PanelState {
    let rows = crate::plugins_verb::collect_rows(&crate::terminal::data_dir())
        .into_iter()
        .map(|row| PanelRow {
            label: row.name.clone(),
            detail: format!("{} · {}", row.kind, row.version),
            note: format!(
                "{}{}",
                if row.enabled { "enabled" } else { "disabled" },
                if row.bundled { " · bundled" } else { "" }
            ),
            action: Some(if row.enabled {
                "disable".to_string()
            } else {
                "enable".to_string()
            }),
        })
        .collect();
    PanelState {
        kind: PanelKind::Plugins,
        title: "Plugins".to_string(),
        rows,
        sel: 0,
        status: "space/enter toggles · Esc closes".into(),
    }
}

/// `/tools`: the registry the next turn will actually use, one row per tool,
/// grouped by origin so a crowded list still reads.
fn tool_panel(session: &Arc<Session>) -> PanelState {
    let (reg, _counts) = session.build_tool_registry();
    let mut names = reg.names();
    names.sort();
    let rows = names
        .into_iter()
        .map(|name| {
            let origin = if name.starts_with("mcp_") {
                "MCP"
            } else if name.contains("search_sessions") {
                "session search"
            } else {
                "built-in"
            };
            PanelRow {
                label: name,
                detail: origin.to_string(),
                note: String::new(),
                action: None,
            }
        })
        .collect();
    PanelState {
        kind: PanelKind::Tools,
        title: "Tools".to_string(),
        rows,
        sel: 0,
        status: "read-only · Esc closes".into(),
    }
}

/// Bare `/import`: the harnesses that have readable sessions here, with
/// counts. Selecting one opens that harness's session list, so the flow is
/// "which tool" then "which session", never ten mixed rows.
fn import_sources_panel(session: &Arc<Session>) -> PanelState {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default();
    let cwd = session.workspace_root();
    let sources = import::available_sources(&home, &cwd);
    let rows: Vec<PanelRow> = sources
        .iter()
        .map(|(source, count)| PanelRow {
            label: format!(
                "{:<14} {} session{}",
                source.label(),
                count,
                if *count == 1 { "" } else { "s" }
            ),
            detail: if source.exact() {
                "exact format".to_string()
            } else {
                "best-effort format".to_string()
            },
            note: String::new(),
            action: Some(format!("source:{}", source.name())),
        })
        .collect();
    let status = if rows.is_empty() {
        "no readable session here · Esc closes".to_string()
    } else {
        "enter picks a harness · Esc closes".to_string()
    };
    PanelState {
        kind: PanelKind::Import,
        title: "Import from a harness".to_string(),
        rows,
        sel: 0,
        status,
    }
}

/// `/import <harness>`: that harness's sessions, newest first. `/import`
/// reaches the same list after the harness is picked.
fn import_sessions_panel(source: import::SourceKind, session: &Arc<Session>) -> PanelState {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default();
    let cwd = session.workspace_root();
    let sessions = import::find_for_source(source, &home, &cwd, import::LIST_LIMIT);
    let rows: Vec<PanelRow> = sessions
        .iter()
        .enumerate()
        .map(|(i, s)| PanelRow {
            label: format!(
                "{}  {}",
                import::stamp(s.modified_ms),
                pantheon_api::ids::short(&s.id)
            ),
            detail: s.cwd.clone(),
            note: String::new(),
            action: Some(format!("import:{}:{}", source.name(), i + 1)),
        })
        .collect();
    let status = if rows.is_empty() {
        format!("no {} session found · Esc goes back", source.label())
    } else {
        "enter imports · Esc goes back".to_string()
    };
    PanelState {
        kind: PanelKind::Import,
        title: format!(
            "Import from {}{}",
            source.label(),
            if source.exact() { "" } else { " (best-effort)" }
        ),
        rows,
        sel: 0,
        status,
    }
}

/// `/skills`: installed skills as a navigable read-only panel. Enter puts
/// `/<name> ` in the composer, so running one is exactly typing it.
///
/// `filter` is already lowercased by the caller; `lint` narrows the list to
/// the skills missing `## Ideal State` or `## Anti-criteria`, with the
/// issues in the note column. Missing anatomy never stops a skill from
/// running, so this is a marker and a lint view, never a refusal.
fn skills_panel(filter: &str) -> PanelState {
    let dd = crate::terminal::data_dir();
    let roots = crate::skills::extra_roots();
    let skills =
        pantheon_exec::skills::discover_skills_ext(&dd, &crate::skills::project_root(), &roots);
    let lint = filter == "lint";
    let mut rows: Vec<PanelRow> = Vec::new();
    let mut flagged = 0usize;
    for s in &skills {
        let issues = pantheon_exec::skills::anatomy_issues(s);
        if !issues.is_empty() {
            flagged += 1;
        }
        if lint && issues.is_empty() {
            continue;
        }
        if !lint
            && !filter.is_empty()
            && !s.meta.name.to_lowercase().contains(filter)
            && !s.meta.description.to_lowercase().contains(filter)
        {
            continue;
        }
        let desc: String = s.meta.description.chars().take(70).collect();
        let note = if !issues.is_empty() {
            issues
                .iter()
                .map(|i| format!("{} - {}", i.section, i.problem))
                .collect::<Vec<_>>()
                .join("; ")
        } else {
            String::new()
        };
        rows.push(PanelRow {
            label: s.meta.name.clone(),
            detail: format!("[{}] {desc}", s.meta.origin),
            note,
            action: Some(format!("skill:{}", s.meta.name)),
        });
    }
    let status = if rows.is_empty() {
        if lint {
            format!(
                "all {} skill(s) carry intent anatomy · Esc closes",
                skills.len()
            )
        } else if skills.is_empty() {
            "no skills installed · Esc closes".to_string()
        } else {
            format!("no skill matches '{filter}' · Esc closes")
        }
    } else if lint {
        format!(
            "{flagged} of {} skill(s) need intent anatomy · Esc closes",
            skills.len()
        )
    } else if flagged > 0 {
        format!(
            "{} skill(s); {flagged} need intent anatomy (/skills lint) · Esc closes",
            rows.len()
        )
    } else {
        format!("enter fills /<name> · {} skill(s) · Esc closes", rows.len())
    };
    PanelState {
        kind: PanelKind::Skills,
        title: if lint {
            "Skill anatomy".to_string()
        } else {
            format!("Skills ({})", skills.len())
        },
        rows,
        sel: 0,
        status,
    }
}

/// Full-screen panel: a titled, scrollable list with the selected row marked.
fn render_panel(f: &mut Frame, area: Rect, state: &TuiState) {
    let Some(panel) = state.panel.as_ref() else {
        return;
    };
    let th = &state.theme;
    f.render_widget(
        Paragraph::new("").style(Style::default().bg(th.bg)),
        f.area(),
    );
    let visible = area.height.saturating_sub(4) as usize;
    let start = panel.sel.saturating_sub(visible.saturating_sub(1));
    let lines: Vec<Line> = panel
        .rows
        .iter()
        .enumerate()
        .skip(start)
        .take(visible)
        .map(|(i, row)| {
            let marker = if i == panel.sel { "›" } else { " " };
            let style = if i == panel.sel {
                Style::default().fg(th.primary).add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(th.body)
            };
            let suffix = if row.note.is_empty() {
                row.detail.clone()
            } else {
                format!("{} · {}", row.detail, row.note)
            };
            Line::from(Span::styled(
                format!("{marker} {:<30} {}", row.label, suffix),
                style,
            ))
        })
        .collect();
    let empty = if panel.rows.is_empty() {
        vec![Line::from(Span::styled(
            "nothing here yet",
            Style::default().fg(th.dim),
        ))]
    } else {
        Vec::new()
    };
    let footer = Line::from(Span::styled(
        panel.status.clone(),
        Style::default().fg(th.dim),
    ));
    let mut body = lines;
    body.extend(empty);
    body.push(footer);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(th.primary))
        .title(format!(" {} ", panel.title));
    f.render_widget(Paragraph::new(body).block(block), area);
}

/// Apply a panel row's action. Plugins toggle through the same machinery as
/// `pantheon plugins enable|disable`, so the panel and the verbs cannot
/// disagree.
fn apply_panel_action(state: &mut TuiState, row: &PanelRow) {
    let Some(action) = row.action.as_ref() else {
        return;
    };
    match action.as_str() {
        "enable" | "disable" => {
            let enable = action == "enable";
            let data_dir = crate::terminal::data_dir();
            let found = crate::plugins_verb::collect_rows(&data_dir)
                .into_iter()
                .find(|r| r.name == row.label);
            match found {
                Some(plugin) => match crate::plugins_verb::apply_toggle(&data_dir, &plugin, enable)
                {
                    Ok(note) => {
                        state.add_status(note.clone());
                        state.panel = Some(plugin_panel());
                        if let Some(panel) = state.panel.as_mut() {
                            panel.status = note;
                        }
                    }
                    Err(e) => {
                        if let Some(panel) = state.panel.as_mut() {
                            panel.status = format!("✗ {e}");
                        }
                    }
                },
                None => {
                    if let Some(panel) = state.panel.as_mut() {
                        panel.status = format!("✗ '{}' is no longer installed", row.label);
                    }
                }
            }
        }
        other if other.starts_with("skill:") => {
            let name = other.trim_start_matches("skill:");
            state.panel = None;
            state.set_composer_text(format!("/{name} "));
            state.is_inputting = true;
        }
        other => {
            if let Some(panel) = state.panel.as_mut() {
                panel.status = format!("no action for '{other}'");
            }
        }
    }
}

/// Inline picker for `/reasoning`, `/model`, and `/theme`: a small popup
/// above the composer, with the current value preselected when known.
fn render_inline_select(f: &mut Frame, area: Rect, state: &TuiState) {
    let Some(select) = state.inline_select.as_ref() else {
        return;
    };
    let visible = select.options.len().min(8);
    if visible == 0 {
        return;
    }
    let width = area.width.min(62);
    // u16 throughout: the popup is a `Rect`, and `visible` is a count.
    let visible = visible as u16;
    let height = (visible + 2).min(area.height.saturating_sub(2).max(3));
    let popup = Rect {
        x: area.x + (area.width - width) / 2,
        y: area.bottom().saturating_sub(height + 2),
        width,
        height,
    };
    f.render_widget(Clear, popup);
    let th = &state.theme;
    let lines: Vec<Line> = select
        .options
        .iter()
        .take(usize::from(height.saturating_sub(2)))
        .enumerate()
        .map(|(i, option)| {
            let marker = if i == select.sel { "›" } else { " " };
            let style = if i == select.sel {
                Style::default().fg(th.primary).add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(th.body)
            };
            let text = if option.hint.is_empty() {
                format!("{marker} {}", option.value)
            } else {
                format!("{marker} {:<12} {}", option.value, option.hint)
            };
            // A long hint used to run off the popup's right edge with
            // no marker; clip it with an ellipsis instead.
            let text = clip_to_width(&text, width.saturating_sub(2) as usize);
            Line::from(Span::styled(text, style))
        })
        .collect();
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(th.primary))
        .title(format!(" {} ", select.title));
    f.render_widget(Paragraph::new(lines).block(block), popup);
}

/// Apply the highlighted option and close the picker. Every mutation uses the
/// same persistence path as the direct-argument form of the command.
fn apply_inline_selection(
    state: &mut TuiState,
    session: &Arc<Session>,
    select: &InlineSelect,
    option: &InlineOption,
) {
    match select.kind {
        InlineSelectKind::Reasoning => {
            let Some(level) = pantheon_api::model::ReasoningLevel::parse(&option.value) else {
                state.add_status(format!("/reasoning: unknown level {}", option.value));
                return;
            };
            if let Err(e) = session.set_reasoning(level) {
                state.add_status(format!("/reasoning: {e}"));
                return;
            }
            state.effort = Some(level.as_str().to_string());
            match persist_reasoning(
                &crate::terminal::data_dir(),
                level,
                session.reasoning_budget(),
            ) {
                Ok(()) => state.announce_command(
                    "/reasoning",
                    format!(
                        "Set reasoning to {} and saved it for new sessions",
                        level.as_str()
                    ),
                ),
                Err(e) => state.add_status(format!(
                    "Set reasoning to {} for this session; saving it failed: {e}",
                    level.as_str()
                )),
            }
        }
        InlineSelectKind::Theme => do_theme(state, &option.value, &crate::terminal::data_dir()),
    }
}

/// Tab-completion popup for `/model `, `/theme ` and `/skills `: the
/// candidates, filtered by what has been typed, current pick highlighted.
fn render_arg_complete(f: &mut Frame, area: Rect, state: &TuiState) {
    let Some(mc) = state.arg_complete.as_ref() else {
        return;
    };
    let th = &state.theme;
    let (cmd, _, prefix) =
        arg_completion_query(&state.input).unwrap_or((mc.command, None, String::new()));
    let hits = mc.filtered(&prefix);
    let rows = hits.len().min(8);
    let more = hits.len().saturating_sub(rows);
    let body_rows = rows + usize::from(hits.is_empty()) + usize::from(more > 0);
    let inner_w = hits
        .iter()
        .take(8)
        .map(|i| {
            let hint = mc.hint_for(*i);
            let row = if hint.is_empty() {
                mc.candidates.get(*i).map(String::len).unwrap_or(0)
            } else {
                mc.candidates.get(*i).map(String::len).unwrap_or(0) + hint.len() + 3
            };
            row + 6
        })
        .chain(std::iter::once(28))
        .chain(std::iter::once(format!("  … +{more} more").len()))
        .max()
        .unwrap_or(28) as u16;
    let inner_w = inner_w.clamp(20, area.width.saturating_sub(4).max(20));
    let height = (body_rows as u16 + 4).min(area.height.saturating_sub(4).max(6));
    let x = area.x + (area.width.saturating_sub(inner_w)) / 2;
    let y = area.y + (area.height.saturating_sub(height)) / 2;
    let popup = Rect::new(x, y, inner_w, height);
    f.render_widget(Clear, popup);
    let mut lines: Vec<Line> = Vec::with_capacity(rows + 2);
    lines.push(Line::from(vec![
        Span::styled(format!("{cmd} "), Style::default().fg(th.dim)),
        Span::styled(prefix.clone(), Style::default().fg(th.primary)),
        Span::styled("▌", Style::default().fg(th.primary)),
    ]));
    lines.push(Line::from(""));
    if hits.is_empty() {
        lines.push(Line::from(Span::styled(
            "  no matching model",
            Style::default().fg(th.dim),
        )));
    }
    for (i, idx) in hits.iter().take(rows).enumerate() {
        let Some(value) = mc.candidates.get(*idx) else {
            continue;
        };
        let hint = mc.hint_for(*idx);
        let selected = i == mc.effective_sel(&prefix);
        let mark = if selected { "> " } else { "  " };
        let style = if selected {
            Style::default().fg(th.primary).add_modifier(Modifier::BOLD)
        } else {
            Style::default()
        };
        let mut spans = vec![Span::styled(format!("{mark}{value}"), style)];
        if !hint.is_empty() {
            spans.push(Span::styled(
                format!("  {hint}"),
                Style::default().fg(th.dim),
            ));
        }
        lines.push(Line::from(spans));
    }
    if more > 0 {
        lines.push(Line::from(Span::styled(
            format!("  … +{more} more"),
            Style::default().fg(th.dim),
        )));
    }
    // The full title is 40 cells; a narrow popup clipped it.
    let title = if inner_w >= 42 {
        " tab: next · enter: insert · esc: close "
    } else {
        " tab · enter · esc "
    };
    let para = Paragraph::new(lines).block(
        Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(th.primary))
            .title(title),
    );
    f.render_widget(para, popup);
}

/// Split `text` into lines no wider than `width` display cells.
///
/// Words are never cut, so a word wider than the line takes a line of its own
/// and the caller clips that line. Measured with `markdown::char_width`, so CJK
/// and emoji count the cells they occupy instead of as chars.
/// Word-wrap `text` to `width` cells, keeping every word whole; a word
/// wider than the line takes a line of its own, never cut. Shared by the
/// palette and the secrets modal, which both wrap instead of clipping.
pub(crate) fn wrap_words(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut out: Vec<String> = Vec::new();
    let mut line = String::new();
    let mut used = 0;
    for word in text.split_whitespace() {
        let w: usize = word.chars().map(crate::markdown::char_width).sum();
        if used > 0 && used + 1 + w > width {
            out.push(std::mem::take(&mut line));
            used = 0;
        }
        if used > 0 {
            line.push(' ');
            used += 1;
        }
        line.push_str(word);
        used += w;
    }
    if !line.is_empty() {
        out.push(line);
    }
    if out.is_empty() {
        out.push(String::new());
    }
    out
}

/// One palette row as `(name column, description column)` lines.
///
/// The first line carries the name, later lines repeat only the padding, so a
/// wrapped description reads as one paragraph under the shared name column.
/// The first two cells are the selection gutter: `› ` on the selected row,
/// two spaces otherwise, so the description column never moves when the
/// selection does.
fn palette_lines(
    name: &str,
    desc: &str,
    name_w: usize,
    desc_w: usize,
    selected: bool,
) -> Vec<(String, String)> {
    let cells: usize = name.chars().map(crate::markdown::char_width).sum();
    let pad = " ".repeat(name_w.saturating_sub(cells));
    let indent = " ".repeat(name_w + 2);
    let gutter = if selected { "› " } else { "  " };
    wrap_words(desc, desc_w)
        .into_iter()
        .enumerate()
        .map(|(i, chunk)| {
            if i == 0 {
                (format!("{gutter}{name}{pad}  "), chunk)
            } else {
                (format!("  {indent}"), chunk)
            }
        })
        .collect()
}

/// At most six commands are drawn at once. A command with a wrapped
/// description is several rows, so six is a screenful without covering the
/// transcript behind it.
const PALETTE_MAX_COMMANDS: usize = 6;

/// First block of a window `rows` tall that still contains `sel`.
///
/// A block can be several lines tall, so the window starts as early as the
/// selection allows and stops at `rows`: the selected command is never drawn
/// outside the popup.
fn window_start(sizes: &[usize], sel: usize, rows: usize) -> usize {
    if sizes.is_empty() {
        return 0;
    }
    let sel = sel.min(sizes.len() - 1);
    let mut start = sel;
    let mut used = sizes[sel];
    while start > 0 {
        let prev = sizes[start - 1];
        if used + prev > rows {
            break;
        }
        used += prev;
        start -= 1;
    }
    start
}

/// At most twelve docked list lines at once: six commands at one line
/// each, fewer when descriptions wrap. The transcript keeps the rest
/// of the screen; the window packs complete blocks, so a short
/// terminal shows fewer commands rather than a half-cut one.
const PALETTE_MAX_LIST_LINES: usize = 12;

/// One docked palette window: the filtered rows, the blocks actually
/// drawn, and how many lines they take. Computed from the palette
/// state and a line budget, so the layout that reserves the height
/// and the renderer that draws into it always agree: the same
/// inputs give the same window, and drawing into an area exactly
/// `used` lines tall reproduces it.
struct PaletteDock {
    shown: Vec<usize>,
    blocks: Vec<Vec<(String, String)>>,
    used: usize,
}

fn palette_dock(state: &TuiState, width: u16, max_list_lines: usize) -> Option<PaletteDock> {
    let p = state.palette.as_ref()?;
    let items = p.filtered();
    if items.is_empty() || max_list_lines == 0 {
        return None;
    }
    // One name column for the whole list, capped so a long name cannot push
    // every description off the row. The description column starts after
    // the two-cell selection gutter, the name, and a two-cell gap.
    let name_w = items
        .iter()
        .map(|(name, _)| name.chars().map(crate::markdown::char_width).sum::<usize>())
        .max()
        .unwrap_or(0)
        .min(14);
    let desc_x = 2 + name_w + 2;
    let desc_w = (width as usize).saturating_sub(desc_x).max(12);
    let blocks: Vec<Vec<(String, String)>> = items
        .iter()
        .enumerate()
        .map(|(i, (name, desc))| palette_lines(name, desc, name_w, desc_w, i == p.sel))
        .collect();
    let sizes: Vec<usize> = blocks.iter().map(Vec::len).collect();
    // window_start fills upward from the selection to use the row budget;
    // the command cap means it must start no earlier than five blocks back.
    let start = window_start(&sizes, p.sel, max_list_lines)
        .max(p.sel.saturating_sub(PALETTE_MAX_COMMANDS - 1));
    let mut shown: Vec<usize> = Vec::new();
    let mut used = 0usize;
    let end = blocks.len().min(start + PALETTE_MAX_COMMANDS);
    for (i, size) in sizes.iter().enumerate().take(end).skip(start) {
        let size = *size;
        // Keep the first block even when it alone fills the window: the
        // selection must never disappear from the palette.
        if !shown.is_empty() && used + size > max_list_lines {
            break;
        }
        used += size;
        shown.push(i);
    }
    if shown.is_empty() {
        return None;
    }
    Some(PaletteDock {
        shown,
        blocks,
        used,
    })
}

/// Extra rows the docked palette needs above the closed composer:
/// one divider hairline plus the list rows. Zero when the palette
/// is closed or empty. The budget caps the list at twelve lines
/// and at half the body, so the transcript never vanishes under it.
fn docked_palette_extra(
    state: &TuiState,
    width: u16,
    body_h: u16,
    activity_h: u16,
    base_h: u16,
) -> u16 {
    if state.palette.is_none() {
        return 0;
    }
    let available = body_h.saturating_sub(base_h + activity_h + 1) as usize;
    let budget = available
        .min(PALETTE_MAX_LIST_LINES)
        .min((body_h / 2) as usize);
    match palette_dock(state, width, budget) {
        Some(dock) => 1 + dock.used as u16,
        None => 0,
    }
}

/// The `/` command palette, docked: plain list rows drawn into the
/// area the composer reserved for them, directly under the prompt
/// line. No popup, no border, no title, no duplicate input line —
/// the composer's own prompt line is the filter, so typing `/`
/// straight into the prompt is what opens it. Unselected rows sit
/// in dim with a two-space indent; the selected row is the theme
/// primary with a `›` in the left gutter, no background fill — the
/// old REVERSED wash is gone. Descriptions wrap inside the
/// description column, continuation lines aligned under the first
/// word. A list that cannot fit draws complete blocks only, the
/// selected block always in view.
fn render_palette(f: &mut Frame, area: Rect, state: &TuiState) {
    let Some(dock) = palette_dock(state, area.width, area.height as usize) else {
        return;
    };
    let Some(p) = state.palette.as_ref() else {
        return;
    };
    let th = &state.theme;
    let mut lines: Vec<Line> = Vec::with_capacity(dock.used);
    for i in &dock.shown {
        let block = &dock.blocks[*i];
        let selected = *i == p.sel;
        let head_style = if selected {
            Style::default().fg(th.primary).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(th.dim)
        };
        let tail_style = if selected {
            Style::default().fg(th.primary)
        } else {
            Style::default().fg(th.dim)
        };
        for (head, tail) in block {
            lines.push(Line::from(vec![
                Span::styled(head.clone(), head_style),
                Span::styled(tail.clone(), tail_style),
            ]));
        }
    }
    f.render_widget(Paragraph::new(lines), area);
}

/// Subtle column divider: a 1-cell column with a slightly lighter
/// background tint than the surrounding #121212/#1E1E1E. No glyphs
/// the box-drawing ban still stands. The tint itself lives in the
/// theme module ([`theme::DIVIDER_BG`]).
/// Session body: single-column base, transcript + input block. At
/// ≥160 cols with the sidebar toggled on, a 25% sidebar appears on
/// the right (wide inspector); below 160 cols the body is a single
/// column and the sidebar (while toggled on) floats as a right-side
/// overlay. Column separation is the 1-cell divider's bg tint.
fn render_body(state: &mut TuiState, f: &mut Frame, area: Rect) {
    let w = area.width;
    if state.sidebar_visible() {
        // Split only at >=160 cols (sidebar_visible); the split is
        // 25% there, so no 100/120-col branch remains.
        let _ = w;
        let pct = 25u32;
        let side_w = (area.width as u32 * pct / 100) as u16;
        let left_w = area.width.saturating_sub(side_w).saturating_sub(1);
        let left = Rect::new(area.x, area.y, left_w, area.height);
        let divider = Rect::new(area.x + left_w, area.y, 1, area.height);
        let right = Rect::new(area.x + left_w + 1, area.y, side_w, area.height);
        render_left(state, f, left);
        f.render_widget(
            Paragraph::new("").style(Style::default().bg(theme::DIVIDER_BG)),
            divider,
        );
        render_sidebar(f, right, state);
    } else {
        render_left(state, f, area);
        if state.sidebar_overlay_open() {
            // Narrow terminal: the sidebar floats over the body's right
            // edge (~36 cols) once explicitly toggled on with ^b - it
            // never opens by itself. At phone widths a fixed 36 cols
            // covered 90% of the screen, so it caps at two-thirds of
            // the width there, leaving the transcript visible.
            let ow = ((area.width as u32 * 2 / 3) as u16)
                .clamp(20, 36)
                .min(area.width);
            let overlay = Rect::new(
                area.x + area.width.saturating_sub(ow),
                area.y,
                ow,
                area.height,
            );
            f.render_widget(Clear, overlay);
            render_sidebar(f, overlay, state);
        }
    }
}

/// Left column: transcript above, the unified 4-row composer box below (top
/// border, prompt row, provider row, bottom border). The reflect card owns the
/// input row while open. A pending rewind confirmation takes a row of its own
/// directly above the composer, so the question is impossible to miss without
/// adding chrome.
fn render_left(state: &mut TuiState, f: &mut Frame, area: Rect) {
    // Files named in the draft take one row of chips above the box, so a
    // pasted path is visible before it is sent.
    state.refresh_composer_files();
    let chips: u16 = if state.composer_files.is_empty() {
        0
    } else {
        1
    };
    // A form fill takes one extra row above the composer for its prompt
    // (`form [n/total] ... pick 1-N ... [default]`).
    let base_h = (if state.form_fill.is_some() { 6 } else { 5 }) + chips;
    // The activity strip reserves exactly the rows `state_view` draws, directly
    // above the composer: an approval, a question or a running step is always
    // in view, and generated text can never push it away.
    let activity_h = state_view::height(state).min(area.height.saturating_sub(base_h + 1));
    // The docked palette grows the composer from the bottom edge: one
    // divider hairline plus the list rows, so the transcript above
    // shrinks by exactly that much instead of being covered by a popup.
    let input_h = base_h + docked_palette_extra(state, area.width, area.height, activity_h, base_h);
    if state.rewind_offer.is_some() {
        let [transcript_area, rewind_area, activity_area, input_area] = Layout::vertical([
            Constraint::Min(1),
            Constraint::Length(1),
            Constraint::Length(activity_h),
            Constraint::Length(input_h),
        ])
        .areas(area);
        render_transcript(f, transcript_area, state);
        render_rewind_line(f, rewind_area, state);
        if activity_h > 0 {
            state_view::render(f, activity_area, state);
        }
        if state.pending_reflect.is_some() {
            render_reflect_card(f, input_area, state);
        } else {
            render_input_block(f, input_area, state);
        }
        return;
    }
    let [transcript_area, activity_area, input_area] = Layout::vertical([
        Constraint::Min(1),
        Constraint::Length(activity_h),
        Constraint::Length(input_h),
    ])
    .areas(area);
    render_transcript(f, transcript_area, state);
    if activity_h > 0 {
        state_view::render(f, activity_area, state);
    }
    if state.pending_reflect.is_some() {
        render_reflect_card(f, input_area, state);
    } else {
        render_input_block(f, input_area, state);
    }
}

/// The pending rewind confirmation, one row above the composer:
/// `↩ rewind turn N (preview...)?  [y] yes   [n] no`.
fn render_rewind_line(f: &mut Frame, area: Rect, state: &TuiState) {
    let Some(offer) = &state.rewind_offer else {
        return;
    };
    if area.height == 0 || area.width == 0 {
        return;
    }
    let th = &state.theme;
    let text = format!(
        "↩ rewind turn {} ({}...)?  [y] yes   [n] no",
        offer.turn_no,
        offer.preview.chars().take(40).collect::<String>(),
    );
    f.render_widget(
        Paragraph::new(Line::from(Span::styled(
            text,
            Style::default().fg(th.primary).add_modifier(Modifier::BOLD),
        ))),
        area,
    );
}

/// `@` file-mention picker popup: type to filter, Up/Down to move,
/// Enter/Tab to insert, Esc to cancel. Drawn over the normal frame so
/// the composer stays visible behind it.
fn render_mention_picker(f: &mut Frame, area: Rect, state: &TuiState) {
    let Some(picker) = state.mention.as_ref() else {
        return;
    };
    let th = &state.theme;
    let w = area.width.clamp(40, 76).min(area.width);
    let h = (picker.files.len().min(10) as u16 + 4).clamp(6, 16);
    let x = area.x + (area.width - w) / 2;
    let y = area.height.saturating_sub(h + 5) + area.y;
    let area = Rect {
        x,
        y,
        width: w,
        height: h,
    };
    // The full header clips below 56 cols, so it shortens and the
    // typed filter is capped to what fits.
    let header = if w >= 56 {
        format!(
            "  @{} - type to filter, Enter to insert, Esc to cancel",
            picker.input
        )
    } else {
        let shown: String = picker
            .input
            .chars()
            .take(w.saturating_sub(26) as usize)
            .collect();
        format!("  @{shown} - Enter insert · Esc")
    };
    let mut lines = vec![Line::from(Span::styled(
        clip_to_width(&header, w.saturating_sub(2) as usize),
        Style::default().fg(th.primary),
    ))];
    if picker.files.is_empty() {
        lines.push(Line::from(Span::styled(
            "  (no matching files)",
            Style::default().fg(th.failure),
        )));
    }
    for (i, path) in picker.files.iter().enumerate().take(10) {
        let style = if i == picker.sel {
            Style::default()
                .fg(th.primary)
                .add_modifier(Modifier::BOLD | Modifier::REVERSED)
        } else {
            Style::default()
        };
        let shown: String = path.chars().take((w as usize).saturating_sub(6)).collect();
        lines.push(Line::from(Span::styled(format!("  {shown}"), style)));
    }
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(th.primary))
        .title(" attach file ");
    let para = Paragraph::new(lines).block(block);
    f.render_widget(Clear, area);
    f.render_widget(para, area);
}

/// Searchable scrollable history overlay: /sessions. Type-to-filter,
/// Up/Down to move, Enter to resume, Esc to close. Mirrors the REPL's
/// /sessions picker: searchable, date-grouped, project-aware. Layout
/// follows the reference: Search header, group headers per calendar day,
/// a full-bleed selection wash in the theme's tab highlight color, and a
/// key-hint footer (delete ctrl+d, rename ctrl+r, all projects ctrl+a).
fn render_history(f: &mut Frame, area: Rect, state: &TuiState) {
    let th = &state.theme;
    let w = area.width.clamp(44, 84).min(area.width);
    let h = area.height.clamp(9, 24);
    let x = area.x + (area.width - w) / 2;
    let y = area.y + (area.height - h) / 2;
    let area = Rect {
        x,
        y,
        width: w,
        height: h,
    };
    // Inner width (inside the borders): rows are padded to it so the
    // selection wash bleeds edge to edge like the reference.
    let inner = w.saturating_sub(2) as usize;

    let runs = state.filtered_history();
    let renaming = state.history_rename.clone();
    let mut lines = vec![
        Line::from(Span::styled("  Search", Style::default().fg(th.dim))),
        Line::from(vec![
            Span::styled("  ", Style::default()),
            Span::styled(state.history_input.clone(), Style::default().fg(th.body)),
            Span::styled("\u{258f}", Style::default().fg(th.primary)),
        ]),
        Line::from(""),
    ];
    if runs.is_empty() {
        lines.push(Line::from(Span::styled(
            "  (no matches)",
            Style::default().fg(th.failure),
        )));
    }
    let mut last_day = String::new();
    for (i, (id, status, ts, title, project, ..)) in runs.iter().enumerate() {
        // Date group header on day change; purely visual, never selected.
        let day = fmt_day(*ts);
        if day != last_day {
            last_day = day.clone();
            lines.push(Line::from(Span::styled(
                format!("  {day}"),
                Style::default().fg(th.heading).add_modifier(Modifier::BOLD),
            )));
        }
        let glyph = match status.as_str() {
            "completed" => "\u{2713}",
            "failed" => "\u{d7}",
            "running" => "\u{25cf}",
            _ => "\u{25d0}",
        };
        let short = pantheon_api::ids::short(id.as_str());
        // In the all-projects view the project tag disambiguates rows;
        // in the single-project view it would just repeat the header.
        let proj_tag = if state.history_all_projects {
            match project.as_deref().filter(|p| !p.is_empty()) {
                Some(p) => format!(" \u{b7} {p}"),
                None => String::new(),
            }
        } else {
            String::new()
        };
        let age = fmt_age(*ts);
        // The title takes whatever is left after the fixed cells
        // ("  " + pin + glyph + spaces + age + project tag), never a
        // fixed 34: at phone widths a fixed title pushed the age and
        // the project tag off the right edge.
        let label_w = inner
            .saturating_sub(7 + age.chars().count() + proj_tag.chars().count())
            .max(8);
        // The generated session title leads; untitled runs fall back to
        // the run id stem so the row still reads as an identity.
        let label: String = match title.as_deref().filter(|t| !t.is_empty()) {
            Some(t) => t.chars().take(label_w).collect(),
            None => short.chars().take(label_w).collect(),
        };
        // The pinned home session leads the list; mark it so it reads as
        // permanent rather than just another recent run.
        let pin = if id == pantheon_storage::HOME_SESSION_ID {
            "\u{2302} "
        } else {
            "  "
        };
        let selected = i == state.history_sel;
        let is_renaming = renaming.as_ref().is_some_and(|(rid, _)| rid == id);
        let row_text = if is_renaming {
            // Inline rename: the row becomes an editor.
            let buf = renaming.as_ref().map(|(_, b)| b.as_str()).unwrap_or("");
            let shown: String = buf.chars().take(inner.saturating_sub(5).max(1)).collect();
            format!("  > {shown}\u{258f}")
        } else {
            format!(
                "  {pin}{glyph} {label:<label_w$} {age}{proj_tag}",
                label_w = label_w
            )
        };
        let padded = format!("{row_text:<inner$}");
        let style = if selected {
            Style::default()
                .fg(th.body)
                .bg(th.tab_active_bg)
                .add_modifier(Modifier::BOLD)
        } else if is_renaming {
            Style::default().fg(th.warning)
        } else {
            Style::default().fg(th.body)
        };
        lines.push(Line::from(Span::styled(padded, style)));
    }
    lines.push(Line::from(""));
    if renaming.is_some() {
        lines.push(Line::from(Span::styled(
            "  Enter saves   Esc cancels",
            Style::default().fg(th.dim),
        )));
    } else {
        // The full hint is 54 cells; below that it clipped off the
        // right edge, so it shortens instead of losing keys. The
        // longest hint that actually fits wins, so no tier can
        // itself clip.
        let hint = if inner >= 54 {
            "  delete ctrl+d    rename ctrl+r    all projects ctrl+a"
        } else if inner >= 44 {
            "  ctrl+d delete · ctrl+r rename · ctrl+a all"
        } else {
            "  ctrl+d del · ctrl+r rename"
        };
        lines.push(Line::from(Span::styled(
            clip_to_width(hint, inner),
            Style::default().fg(th.dim),
        )));
    }
    let scope: String = if state.history_all_projects {
        "all projects".to_string()
    } else {
        state
            .history_own_project
            .as_deref()
            .unwrap_or("sessions")
            .to_string()
    };
    let scope: String = scope.chars().take(w.saturating_sub(4) as usize).collect();
    let card = Paragraph::new(lines).block(
        Block::bordered()
            .border_type(BorderType::Double)
            .border_style(Style::default().fg(th.primary))
            .title(Span::styled(
                format!(" {scope} "),
                Style::default().fg(th.primary).add_modifier(Modifier::BOLD),
            )),
    );
    f.render_widget(card, area);
}

/// Draw the reflection approval card: eval-gated skill/persona proposals
/// from the last reflection pass, awaiting a decision. Steals the input
/// row like the permission card until resolved.
fn render_reflect_card(f: &mut Frame, area: Rect, state: &TuiState) {
    let th = &state.theme;
    let mut text = vec![
        Line::from(""),
        Line::from(Span::styled(
            "  Reflection produced proposals (eval-gated).",
            Style::default().fg(th.warning).add_modifier(Modifier::BOLD),
        )),
    ];
    if let Some(pending) = &state.pending_reflect {
        for p in pending.iter().take(5) {
            let first_line = p.body.lines().next().unwrap_or("");
            text.push(Line::from(format!(
                "  [{}] {} ({})",
                p.id,
                p.title,
                p.kind_name()
            )));
            if !first_line.is_empty() {
                let preview: String = first_line.chars().take(60).collect();
                text.push(Line::from(format!("      {preview}")));
            }
        }
        if pending.len() > 5 {
            text.push(Line::from(format!("  ...and {} more", pending.len() - 5)));
        }
    }
    text.extend([
        Line::from(""),
        Line::from(Span::styled(
            "  [y] Approve all    [n] Deny all",
            Style::default().fg(th.success),
        )),
    ]);
    let card = Paragraph::new(text).block(
        Block::bordered()
            .border_type(BorderType::Double)
            .border_style(Style::default().fg(th.warning))
            .title(Span::styled(
                " \u{1f4a1} Reflection proposals ",
                Style::default().fg(th.warning).add_modifier(Modifier::BOLD),
            )),
    );
    f.render_widget(card, area);
}

/// Provider picker: the first level of `/model`. Search header,
/// alphabetical provider rows, full-bleed selection wash in the theme's
/// tab highlight color. Enter drills into the provider's models.
fn render_providers(f: &mut Frame, area: Rect, state: &TuiState) {
    let th = &state.theme;
    let w = area.width.clamp(44, 72).min(area.width);
    let h = area.height.clamp(9, 22);
    let x = area.x + (area.width - w) / 2;
    let y = area.y + (area.height - h) / 2;
    let area = Rect {
        x,
        y,
        width: w,
        height: h,
    };
    let inner = w.saturating_sub(2) as usize;

    let rows = state.filtered_providers();
    let mut lines = vec![
        Line::from(Span::styled("  Search", Style::default().fg(th.dim))),
        Line::from(vec![
            Span::styled("  ", Style::default()),
            Span::styled(state.providers_input.clone(), Style::default().fg(th.body)),
            Span::styled("\u{258f}", Style::default().fg(th.primary)),
        ]),
        Line::from(""),
    ];
    if rows.is_empty() {
        lines.push(Line::from(Span::styled(
            "  (no matches)",
            Style::default().fg(th.failure),
        )));
    }
    for (i, row) in rows.iter().enumerate() {
        let selected = i == state.providers_sel;
        let count = if row.model_count == 0 {
            String::new()
        } else {
            format!("  {} models", row.model_count)
        };
        // The label takes what is left after the count, never the
        // whole row: a long provider name used to push the count
        // off the right edge at phone widths.
        let label_w = inner.saturating_sub(2 + count.chars().count()).max(4);
        let label: String = row.provider_label.chars().take(label_w).collect();
        let text = format!("  {label}{count}");
        let padded = format!("{text:<inner$}");
        let style = if selected {
            Style::default()
                .fg(th.body)
                .bg(th.tab_active_bg)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(th.body)
        };
        lines.push(Line::from(Span::styled(padded, style)));
    }
    lines.push(Line::from(""));
    let footer = if inner >= 35 {
        "  Enter opens models   Esc closes"
    } else {
        "  Enter opens · Esc closes"
    };
    lines.push(Line::from(Span::styled(
        clip_to_width(footer, inner),
        Style::default().fg(th.dim),
    )));
    let card = Paragraph::new(lines).block(
        Block::bordered()
            .border_type(BorderType::Double)
            .border_style(Style::default().fg(th.primary))
            .title(Span::styled(
                " providers ",
                Style::default().fg(th.primary).add_modifier(Modifier::BOLD),
            )),
    );
    f.render_widget(card, area);
}

/// Searchable model browser overlay: /model. Type-to-filter across
/// provider and model names, Up/Down to move, Enter to switch the live
/// session's default model, Esc to close. Same overlay contract as
/// /sessions, rendered as a centered list.
/// Model list: the second level of `/model`, scoped to the provider
/// picked in the provider list. Layout follows the reference: Search
/// header, one row per model with the current model marked `●`, the ctx
/// limit right-aligned as the badge column, a full-bleed selection wash
/// in the theme's tab highlight color. Esc steps back to providers.
fn render_models(f: &mut Frame, area: Rect, state: &TuiState) {
    let th = &state.theme;
    let w = area.width.clamp(48, 88).min(area.width);
    let h = area.height.clamp(9, 22);
    let x = area.x + (area.width - w) / 2;
    let y = area.y + (area.height - h) / 2;
    let area = Rect {
        x,
        y,
        width: w,
        height: h,
    };
    let inner = w.saturating_sub(2) as usize;

    let rows = state.filtered_models();
    let mut lines = vec![
        Line::from(Span::styled("  Search", Style::default().fg(th.dim))),
        Line::from(vec![
            Span::styled("  ", Style::default()),
            Span::styled(state.models_input.clone(), Style::default().fg(th.body)),
            Span::styled("\u{258f}", Style::default().fg(th.primary)),
        ]),
        Line::from(""),
    ];
    if rows.is_empty() {
        lines.push(Line::from(Span::styled(
            "  (no matches)",
            Style::default().fg(th.failure),
        )));
    }
    for (i, row) in rows.iter().enumerate() {
        let current = format!("{}/{}", row.provider_id, row.model_id) == state.model;
        let selected = i == state.models_sel;
        // Badge column: the ctx limit, right-aligned like the
        // reference's "Free" column.
        let badge = match row.ctx {
            Some(c) if c >= 1_000_000 => format!("{}M ctx", c / 1_000_000),
            Some(c) if c >= 1000 => format!("{}k ctx", c / 1000),
            Some(c) => format!("{c} ctx"),
            None => "ctx ?".to_string(),
        };
        // The model name takes what is left after the badge and the
        // marker, never a fixed 40: at 48 cols a 40-char name plus
        // the badge was ~52 wide and the badge clipped off.
        let model_w = inner.saturating_sub(badge.chars().count() + 5).max(6);
        let model: String = row.model_id.chars().take(model_w).collect();
        let marker = if current { "\u{25cf}" } else { " " };
        // Left part width, then a gap so the badge hugs the right edge
        // and the row fills the card exactly.
        let left_len = 2 + 1 + 1 + model.chars().count();
        let gap = inner.saturating_sub(left_len + badge.chars().count() + 1);
        let base = if selected {
            Style::default()
                .fg(th.body)
                .bg(th.tab_active_bg)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(th.body)
        };
        let marker_style = if current {
            // The current model glows amber; on a selected row it keeps
            // the selection wash behind it.
            let mut s = Style::default()
                .fg(th.emphasis)
                .add_modifier(Modifier::BOLD);
            if selected {
                s = s.bg(th.tab_active_bg);
            }
            s
        } else {
            base
        };
        let badge_style = if selected {
            Style::default().fg(th.dim).bg(th.tab_active_bg)
        } else {
            Style::default().fg(th.dim)
        };
        lines.push(Line::from(vec![
            Span::styled("  ", base),
            Span::styled(marker, marker_style),
            Span::styled(format!(" {model}"), base),
            Span::styled(format!("{:gap$}", "", gap = gap), base),
            Span::styled(format!(" {badge}"), badge_style),
        ]));
    }
    lines.push(Line::from(""));
    let footer = if inner >= 43 {
        "  Enter switches   Esc back to providers"
    } else {
        "  Enter switches · Esc back"
    };
    lines.push(Line::from(Span::styled(
        clip_to_width(footer, inner),
        Style::default().fg(th.dim),
    )));
    let scope: String = state
        .filtered_models()
        .first()
        .map(|r| r.provider_label.clone())
        .unwrap_or_default();
    let scope: String = scope.chars().take(w.saturating_sub(13) as usize).collect();
    let title = if scope.is_empty() {
        " models ".to_string()
    } else {
        format!(" models · {scope} ")
    };
    let card = Paragraph::new(lines).block(
        Block::bordered()
            .border_type(BorderType::Double)
            .border_style(Style::default().fg(th.primary))
            .title(Span::styled(
                title,
                Style::default().fg(th.primary).add_modifier(Modifier::BOLD),
            )),
    );
    f.render_widget(card, area);
}

/// `/permissions`: capability-rule editor. Everything is keyboard-driven and
/// the whole panel is one double-bordered card, matching `/model`.
fn render_permissions(f: &mut Frame, area: Rect, state: &TuiState) {
    let th = &state.theme;
    let w = area.width.clamp(52, 96).min(area.width);
    let h = area.height.clamp(12, 26).min(area.height);
    let area = Rect {
        x: area.x + (area.width - w) / 2,
        y: area.y + (area.height - h) / 2,
        width: w,
        height: h,
    };
    let inner = w.saturating_sub(2) as usize;
    let Some(panel) = state.permissions.as_ref() else {
        return;
    };

    let mut lines = vec![Line::from("")];

    lines.push(Line::from(vec![
        Span::styled("  Filter  ", Style::default().fg(th.dim)),
        Span::styled(panel.input.clone(), Style::default().fg(th.body)),
        Span::styled("\u{258f}", Style::default().fg(th.primary)),
    ]));
    lines.push(Line::from(""));

    let rows = panel.rows();
    if rows.is_empty() {
        lines.push(Line::from(Span::styled(
            "  (no capability matches that filter)",
            Style::default().fg(th.failure),
        )));
    }
    // Window around the selection: a filter can shrink the list
    // under the card height, and the tail must stay reachable.
    // Interior = h - 2 borders; the fixed lines still to come after
    // the rows are blank + hint + blank + footer.
    let interior = h.saturating_sub(2) as usize;
    let list_h = interior.saturating_sub(lines.len() + 4).max(1);
    let start = if rows.len() <= list_h || list_h == 0 {
        0
    } else {
        panel
            .sel
            .saturating_sub(list_h / 2)
            .min(rows.len() - list_h)
    };
    for (i, row) in rows.iter().enumerate().skip(start).take(list_h) {
        let selected = i == panel.sel;
        let (label, style) = match row.decision {
            Some(Decision::Allow) => ("allow", Style::default().fg(th.success)),
            Some(Decision::Approval) => ("ask", Style::default().fg(th.warning)),
            Some(Decision::Deny) => ("deny", Style::default().fg(th.failure)),
            Some(Decision::Forbidden) => ("locked", Style::default().fg(th.failure)),
            None => ("-", Style::default().fg(th.dim)),
        };
        let base = if selected {
            Style::default()
                .fg(th.body)
                .bg(th.tab_active_bg)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(th.body)
        };
        let cursor = if selected { "\u{25b8}" } else { " " };
        // A rule the user set reads brighter than an inherited one,
        // so "what did I change" is answerable at a glance.
        let name_style = if selected {
            base
        } else if row.overridden {
            Style::default().fg(th.body)
        } else {
            Style::default().fg(th.dim)
        };
        let name: String = row
            .capability
            .token()
            .chars()
            .take(inner.saturating_sub(24))
            .collect();
        let gap = inner.saturating_sub(4 + 2 + name.chars().count() + 6);
        lines.push(Line::from(vec![
            Span::styled(format!("  {cursor} "), base),
            Span::styled(format!("{name}{}", " ".repeat(gap)), name_style),
            Span::styled(
                format!("{label:>6}"),
                if selected {
                    style.bg(th.tab_active_bg)
                } else {
                    style
                },
            ),
            Span::styled(" ", base),
        ]));
    }
    lines.push(Line::from(""));
    // One line explaining the row under the cursor: "ask" and "deny"
    // should not need a manual.
    let hint = match rows.get(panel.sel) {
        Some(row) => {
            let d = row
                .decision
                .unwrap_or_else(|| panel.working().check(&row.capability));
            format!("{}: {}", row.capability.token(), d.describe())
        }
        None => "no row selected".to_string(),
    };
    lines.push(Line::from(Span::styled(
        clip_to_width(&format!("  {hint}"), inner),
        Style::default().fg(th.dim),
    )));

    let changed = panel.change_count();
    // The full footer is 51 cells (longer with a change count);
    // below that it clipped off the right edge, so it shortens
    // instead of losing keys. The longest footer that actually
    // fits wins, so no tier can itself clip.
    let full = if changed == 0 {
        "  space cycles   r clears rule   s save   Esc close".to_string()
    } else {
        format!("  space cycles   r clears rule   s save ({changed} changed)   Esc close")
    };
    let medium = if changed == 0 {
        "  space cycles · r clear · s save · Esc close".to_string()
    } else {
        format!("  space cycles · r clear · s save ({changed}) · Esc close")
    };
    let footer = if full.chars().count() <= inner {
        full
    } else if medium.chars().count() <= inner {
        medium
    } else {
        "  space · r · s · Esc".to_string()
    };
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        clip_to_width(&footer, inner),
        Style::default().fg(th.dim),
    )));

    let card = Paragraph::new(lines).block(
        Block::bordered()
            .border_type(BorderType::Double)
            .border_style(Style::default().fg(th.primary))
            .title(Span::styled(
                " permissions ",
                Style::default().fg(th.primary).add_modifier(Modifier::BOLD),
            )),
    );
    f.render_widget(card, area);
}

/// Turn-timeline rail: a right-side panel listing one row per user turn
/// (conversation order). Arrow keys move the selection, Enter jumps the
/// transcript viewport to that turn, Esc/F2 closes. Strictly read-only:
/// navigating never mutates the transcript.
fn render_timeline(f: &mut Frame, area: Rect, state: &TuiState) {
    let th = &state.theme;
    let turns = timeline::build_turns(&state.blocks);
    let sel = state.timeline.as_ref().map(|n| n.sel()).unwrap_or(0);
    let w = 46.min(area.width.max(20));
    let panel = Rect {
        x: area.x + area.width.saturating_sub(w),
        y: area.y,
        width: w,
        height: area.height,
    };
    f.render_widget(ratatui::widgets::Clear, panel);

    // The full header is 42 cells; the panel is 46 wide at most,
    // so below that it clipped. It shortens instead.
    let header = if w >= 46 {
        "  turns  ↑/↓ move · Enter jump · Esc close"
    } else {
        "  turns ↑/↓ · Enter · Esc"
    };
    let mut lines = vec![
        Line::from(Span::styled(
            clip_to_width(header, w.saturating_sub(2) as usize),
            Style::default().fg(th.primary),
        )),
        Line::from(""),
    ];
    if turns.is_empty() {
        lines.push(Line::from(Span::styled(
            "  (no turns yet)",
            Style::default().fg(th.dim),
        )));
    }
    // Window around the selection, not the tail: a tail-only window leaves a
    // selection moved above it selected but invisible.
    let inner = w.saturating_sub(4) as usize;
    let rows = panel.height.saturating_sub(5) as usize;
    let start = timeline::window_start(sel, turns.len(), rows);
    for (i, turn) in turns.iter().enumerate().skip(start) {
        let row = format!(
            "  {:>3}  {}",
            turn.turn_no,
            turn.preview
                .chars()
                .take(inner.saturating_sub(8))
                .collect::<String>(),
        );
        let style = if i == sel {
            Style::default()
                .fg(th.primary)
                .add_modifier(Modifier::BOLD | Modifier::REVERSED)
        } else {
            Style::default()
        };
        lines.push(Line::from(Span::styled(row, style)));
    }
    let card = Paragraph::new(lines).block(
        Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(th.primary))
            .title(Span::styled(
                " timeline ",
                Style::default().fg(th.primary).add_modifier(Modifier::BOLD),
            )),
    );
    f.render_widget(card, panel);
}

/// Transcript search (Ctrl+F): a centred card with the query on top and one
/// row per matching block. `n`/`N` in the footer because the same keys keep
/// working after Enter closes the card.
fn render_search(f: &mut Frame, area: Rect, state: &TuiState) {
    let th = &state.theme;
    let Some(panel) = state.search.as_ref() else {
        return;
    };
    let width = ((area.width as f32) * 0.6) as u16;
    let width = width.clamp(40, 96).min(area.width.saturating_sub(2));
    let rows = panel.hits.len().min(8) as u16;
    let height = (rows + 5).min(area.height.saturating_sub(2));
    let card_area = Rect {
        x: area.x + (area.width.saturating_sub(width)) / 2,
        y: area.y + (area.height.saturating_sub(height)) / 2,
        width,
        height,
    };
    f.render_widget(Clear, card_area);

    let mut lines: Vec<Line> = Vec::new();
    lines.push(Line::from(vec![
        Span::styled("  find ", Style::default().fg(th.dim)),
        Span::styled(
            if panel.query.is_empty() {
                "_".to_string()
            } else {
                format!("{}_", panel.query)
            },
            Style::default().fg(th.body).add_modifier(Modifier::BOLD),
        ),
    ]));
    let count = match (panel.query.trim().is_empty(), panel.hits.len()) {
        (true, _) => "  type to search the transcript".to_string(),
        (false, 0) => "  no matches".to_string(),
        (false, n) => format!("  {} of {n} matches", panel.sel + 1),
    };
    lines.push(Line::from(Span::styled(count, Style::default().fg(th.dim))));
    lines.push(Line::from(""));

    if panel.hits.is_empty() {
        lines.push(Line::from(Span::styled("  ", Style::default().fg(th.dim))));
    } else {
        let inner = card_area.width.saturating_sub(6) as usize;
        // Window follows the selection so walking past the last visible row
        // keeps the selected hit on screen.
        let start = timeline::window_start(panel.sel, panel.hits.len(), rows as usize);
        for (i, hit) in panel
            .hits
            .iter()
            .enumerate()
            .skip(start)
            .take(rows as usize)
        {
            let selected = i == panel.sel;
            let style = if selected {
                Style::default()
                    .fg(th.primary)
                    .add_modifier(Modifier::BOLD | Modifier::REVERSED)
            } else {
                Style::default()
            };
            let label = format!("  {:<8} ", hit.label);
            let room = inner.saturating_sub(label.chars().count());
            let snippet: String = hit.snippet.chars().take(room).collect();
            lines.push(Line::from(vec![
                Span::styled(label, style),
                Span::styled(snippet, style),
            ]));
        }
        if panel.hits.len() > rows as usize {
            lines.push(Line::from(Span::styled(
                format!(
                    "  [{start}..{}/{}]",
                    (start + rows as usize).min(panel.hits.len()),
                    panel.hits.len()
                ),
                Style::default().fg(th.dim),
            )));
        }
    }

    // The full footer is 52 cells; the card can be 40 wide, so
    // below 54 it clipped. It shortens instead.
    let footer = if width >= 54 {
        "  ↑/↓ pick · Enter jump · n/N next/prev · Esc close"
    } else {
        "  ↑/↓ pick · Enter · n/N · Esc"
    };
    lines.push(Line::from(Span::styled(
        clip_to_width(footer, width.saturating_sub(2) as usize),
        Style::default().fg(th.dim),
    )));

    let card = Paragraph::new(lines).block(
        Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(th.primary))
            .title(Span::styled(
                " search transcript ",
                Style::default().fg(th.primary).add_modifier(Modifier::BOLD),
            )),
    );
    f.render_widget(card, card_area);
}

/// Fullscreen draft editor. Line numbers, current-line highlight, live
/// line/char stats. `Ctrl+Enter`/`Ctrl+S` sends, `Esc` cancels and keeps
/// the draft in the input box.
fn render_editor(f: &mut Frame, area: Rect, state: &TuiState) {
    let th = &state.theme;
    let Some(ed) = state.editor.as_ref() else {
        return;
    };
    f.render_widget(ratatui::widgets::Clear, area);
    let (crow, ccol) = ed.cursor();
    let mut lines: Vec<Line> = Vec::new();
    let num_w = ed.line_count().to_string().len().max(2);
    // Keep the cursor row visible: scroll the editor viewport to it.
    let view_h = area.height.saturating_sub(5) as usize;
    let top = crow.saturating_sub(view_h.saturating_sub(1));
    for (i, line) in ed.lines().iter().enumerate().skip(top).take(view_h.max(1)) {
        let mut spans = vec![Span::styled(
            format!("{:>num_w$} │ ", i + 1),
            Style::default().fg(th.dim),
        )];
        if i == crow {
            // Draw the block cursor inside the current line.
            let chars: Vec<char> = line.chars().collect();
            let c = ccol.min(chars.len());
            let (head, tail) = (
                chars[..c].iter().collect::<String>(),
                chars[c..].iter().collect::<String>(),
            );
            spans.push(Span::raw(head));
            spans.push(Span::styled(
                "▌",
                Style::default().fg(th.primary).add_modifier(Modifier::BOLD),
            ));
            spans.push(Span::raw(tail));
            lines.push(Line::from(spans).style(Style::default().add_modifier(Modifier::REVERSED)));
        } else {
            spans.push(Span::raw(line.clone()));
            lines.push(Line::from(spans));
        }
    }
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        format!(
            "  {} lines · {} chars    Ctrl+Enter send · Esc cancel (keeps draft)",
            ed.line_count(),
            ed.char_count(),
        ),
        Style::default().fg(th.primary),
    )));
    let card = Paragraph::new(lines).block(
        Block::bordered()
            .border_type(BorderType::Double)
            .border_style(Style::default().fg(th.primary))
            .title(Span::styled(
                " draft editor ",
                Style::default().fg(th.primary).add_modifier(Modifier::BOLD),
            )),
    );
    f.render_widget(card, area);
}

/// Local-relative age for the history overlay.
fn fmt_age(ms: i64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    let s = (now - ms).max(0) / 1000;
    if s < 60 {
        format!("{s}s")
    } else if s < 3600 {
        format!("{}m", s / 60)
    } else if s < 86400 {
        format!("{}h", s / 3600)
    } else {
        format!("{}d", s / 86400)
    }
}

/// Calendar-day label for session-picker group headers: `Sun Sep 27 2026`.
/// Local timezone, like the rest of the TUI's timestamps.
fn fmt_day(ms: i64) -> String {
    DateTime::from_timestamp(ms / 1000, 0)
        .map(|dt| {
            dt.with_timezone(&Local)
                .format("%a %b %e %Y")
                .to_string()
                .replace("  ", " ")
        })
        .unwrap_or_default()
}

/// Permission-required card. Shown when a run parked on approval.
/// Fullscreen shortcuts overlay, opened with `?` when the prompt is empty
/// and not editing. Lists only bindings the event loop implements;
/// Esc/?/q dismiss and the overlay swallows everything else.
fn render_shortcuts(f: &mut Frame, area: Rect, state: &TuiState) {
    let th = &state.theme;
    f.render_widget(Clear, area);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(th.primary))
        .title(Span::styled(
            " Shortcuts ",
            Style::default().fg(th.primary).add_modifier(Modifier::BOLD),
        ));
    let inner = block.inner(area);
    f.render_widget(block, area);
    if inner.height < 3 || inner.width < 20 {
        return;
    }

    let key_style = Style::default().fg(th.primary).add_modifier(Modifier::BOLD);
    // Note: plain `[`/`]` are absent here. The main-view key
    // handler gates them out of tab_key_action, so they always type into
    // the composer; tab switching is Ctrl+Tab / Ctrl+Shift+Tab / Alt+1..9.
    let rows: &[(&str, &str)] = &[
        ("?", "this help"),
        ("q / Ctrl+D", "quit pantheon"),
        ("Enter", "send message"),
        ("Esc", "stop typing"),
        ("Esc x2", "interrupt run / offer rewind"),
        ("PgUp PgDn", "scroll transcript"),
        ("Left / Right", "move composer cursor"),
        ("Up / Down", "recall submitted messages (single-line draft)"),
        ("Home / End", "start / end of composer draft"),
        (
            "click block header",
            "expand / collapse thinking, output, diffs",
        ),
        ("F2 / Ctrl+O", "turn timeline"),
        ("Ctrl+F", "search transcript (n/N walk hits)"),
        ("Ctrl+B", "toggle sidebar"),
        ("Ctrl+G", "sidebar activity / todo view"),
        ("Ctrl+P", "toggle build / plan mode (Tab also works)"),
        (
            "Shift+Tab",
            "permission mode: ask first, smart, full access",
        ),
        ("Ctrl+T / Ctrl+W", "new tab / close tab (parked)"),
        ("Ctrl+Tab", "next session"),
        ("Ctrl+Shift+Tab", "previous session"),
        ("Alt+1..9", "jump to session"),
        ("Up / Down", "move in lists / pickers"),
        ("a / d / t", "approve / deny / trust an approval"),
        ("y / n", "allow / deny (alias)"),
        ("digit (clarify)", "answer pending question"),
        ("Ctrl+Enter", "send from editor"),
        ("Ctrl+S", "send from editor"),
        ("/steer <text>", "steer the running turn mid-flight"),
    ];
    let footer = Line::from(Span::styled(
        "Esc / ? / q to close",
        Style::default().fg(th.dim),
    ));
    let mut lines: Vec<Line> = Vec::new();
    for (i, (key, desc)) in rows.iter().enumerate() {
        if i as u16 >= inner.height.saturating_sub(2) {
            break;
        }
        lines.push(Line::from(vec![
            Span::styled(format!("  {key:<14}"), key_style),
            Span::raw(*desc),
        ]));
    }
    lines.push(Line::from(""));
    lines.push(footer);
    f.render_widget(Paragraph::new(lines), inner);
}

/// Empty-draft placeholder, shared by the composer box and the tiny-terminal
/// fallback row so the two can't drift.
const COMPOSER_PLACEHOLDER: &str = "Ask anything, 'Fix broken tests'";

/// Draw the input box at the bottom.
/// The composer text with its cursor marker, no chrome. Shared by the
/// bottom input row and the splash's centered input so both always show
/// the same draft.
fn composer_text(state: &TuiState) -> String {
    // Secret form fields never echo: the composer shows dots while the
    // real value sits in `state.input` until submit.
    if let Some(fill) = &state.form_fill {
        if let Some(f) = fill.current() {
            if matches!(f.field_type, pantheon_api::ui::FieldType::Secret) {
                return "•".repeat(state.input.chars().count().min(64));
            }
        }
    }
    if state.is_inputting {
        // The `_` sits at the cursor char index, not at the end.
        // When idle there is no cursor to show, so the trailing space is kept.
        let at = state.composer_cursor();
        let mut chars: Vec<char> = state.input.chars().collect();
        chars.insert(at.min(chars.len()), '_');
        chars.into_iter().collect()
    } else {
        format!("{} ", state.input)
    }
}

/// Spans for one composer row: blue left accent border, then the draft
/// (or the dim placeholder when the draft is empty). `first` selects the
/// accent bar vs. the continuation indent for wrapped rows.
fn composer_line_spans(
    state: &TuiState,
    th: &theme::Theme,
    text: &str,
    first: bool,
) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    if first {
        spans.push(Span::styled(
            "▌",
            Style::default()
                .fg(th.input_accent)
                .add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::raw(" "));
    } else {
        spans.push(Span::raw("  "));
    }
    // Placeholder when the draft is empty: `composer_text` always
    // appends a cursor marker, so it can never be empty itself - check
    // the raw draft instead.
    if state.input.is_empty() && first {
        spans.push(Span::styled(
            COMPOSER_PLACEHOLDER,
            Style::default().fg(th.dim).add_modifier(Modifier::ITALIC),
        ));
        if state.is_inputting {
            spans.push(Span::styled("_", Style::default().fg(th.dim)));
        }
    } else {
        spans.push(Span::styled(text.to_string(), Style::default().fg(th.body)));
    }
    spans
}

/// One row of chips above the box for the files named in the draft.
///
/// Read-only: the draft owns the attachment, so deleting the path removes the
/// chip. The row is clipped by display width, so a long name or a CJK file name
/// cannot break the frame.
fn composer_chip_line(state: &TuiState, th: &theme::Theme, width: usize) -> Line<'static> {
    Line::from(Span::styled(
        files::chip_line(&state.composer_files, width),
        Style::default().fg(th.dim),
    ))
}

/// Composer: a rounded box with a dim border and a blue
/// left accent, a prompt row, and the provider row inside the box
/// (`Provider: … · <mode>`, `? Commands` right). Exactly 4 rows tall;
/// too-small areas fall back to a single bare prompt row.
fn render_composer_box(f: &mut Frame, area: Rect, state: &TuiState) {
    let th = &state.theme;
    let dim = Style::default().fg(th.dim);
    let accent = Style::default().fg(th.input_accent);
    let w = area.width as usize;
    if w < 16 || area.height < 4 {
        let text = composer_text(state);
        let first = text.lines().next().unwrap_or("");
        f.render_widget(
            Paragraph::new(Line::from(composer_line_spans(state, th, first, true))),
            Rect::new(area.x, area.y, area.width, area.height.min(1)),
        );
        return;
    }
    let inner = w - 2; // columns between the border glyphs
    let mut rows: Vec<Line> = Vec::with_capacity(4);
    rows.extend([Line::from(vec![
        Span::styled("╭", dim),
        Span::styled("─".repeat(inner), dim),
        Span::styled("╮", dim),
    ])]);
    rows.push(bordered_row(
        Span::styled("│", accent),
        composer_prompt_spans(state, th, inner - 1),
        inner,
        Span::styled("│", dim),
    ));
    rows.push(bordered_row(
        Span::styled("│", accent),
        composer_provider_row(state, th, inner),
        inner,
        Span::styled("│", dim),
    ));
    rows.push(Line::from(vec![
        Span::styled("╰", dim),
        Span::styled("─".repeat(inner), dim),
        Span::styled("╯", dim),
    ]));
    f.render_widget(
        Paragraph::new(rows),
        Rect::new(area.x, area.y, area.width, 4),
    );
}

/// One content row inside the composer box: `left | inner...pad | right`.
/// The inner spans are measured (display width) and padded so the right
/// border always lands on the box edge. Over-wide content clips - the
/// Paragraph never wraps, so the box keeps its shape.
fn bordered_row(
    left: Span<'static>,
    inner: Vec<Span<'static>>,
    inner_w: usize,
    right: Span<'static>,
) -> Line<'static> {
    let used = Line::from(inner.clone()).width();
    let mut spans = Vec::with_capacity(inner.len() + 3);
    spans.push(left);
    spans.extend(inner);
    if used < inner_w {
        spans.push(Span::raw(" ".repeat(inner_w - used)));
    }
    spans.push(right);
    Line::from(spans)
}

/// Prompt row spans: the draft's cursor line (with cursor marker), or the dim
/// placeholder when the draft is empty. The row follows the cursor - its line,
/// horizontally scrolled so the cursor column stays in view, plus a dim
/// `L{row}/{n}` marker on multi-line drafts.
fn composer_prompt_spans(state: &TuiState, th: &theme::Theme, max_w: usize) -> Vec<Span<'static>> {
    if state.input.is_empty() {
        let mut spans = vec![Span::styled(
            COMPOSER_PLACEHOLDER,
            Style::default().fg(th.dim).add_modifier(Modifier::ITALIC),
        )];
        if state.is_inputting {
            spans.push(Span::styled("_", Style::default().fg(th.dim)));
        }
        return spans;
    }
    let text = composer_text(state);
    let lines: Vec<&str> = text.split('\n').collect();
    // Cursor line: cursor char index.
    let (row, col) = {
        let cur = state.composer_cursor();
        let mut seen = 0usize;
        let mut found = (0usize, cur);
        for (i, line) in lines.iter().enumerate() {
            let len = line.chars().count();
            if cur <= seen + len {
                found = (i, cur - seen);
                break;
            }
            seen += len + 1;
            found = (i, len);
        }
        found
    };
    let line = lines.get(row).copied().unwrap_or("");
    let line_len = line.chars().count();
    // Horizontal window ending at the cursor when it runs past the
    // right edge; the marker appended by callers sits at the cursor.
    let start = if line_len < max_w {
        0
    } else {
        col.saturating_sub(max_w.saturating_sub(1)).min(line_len)
    };
    let shown: String = line.chars().skip(start).take(max_w).collect();
    let mut spans = vec![Span::styled(shown, Style::default().fg(th.body))];
    if lines.len() > 1 {
        spans.push(Span::styled(
            format!("  L{}/{}", row + 1, lines.len()),
            Style::default().fg(th.dim),
        ));
    }
    spans
}

/// Display-only capitalisation: first letter uppercased, the rest
/// untouched. Routing ids are never changed by display code.
fn capitalise_first(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        None => String::new(),
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
    }
}

/// Display-name overrides for provider ids whose brand casing the
/// first-letter rule cannot produce: a custom provider's registry
/// label is its id, so "exoseed" would otherwise display as
/// "Exoseed", not the brand's "ExoSeed". This map is the one place
/// that knows brand spellings: the composer row (and every other
/// `provider_display` caller) just asks for the label, never
/// special-cases an id. Display only: routing ids are never changed.
const PROVIDER_DISPLAY_OVERRIDES: &[(&str, &str)] = &[("exoseed", "ExoSeed")];

/// Display label for a provider id: an override above when one
/// exists, else the catalog/registry label when one exists and
/// differs from the id (e.g. a cataloged "OpenAI" for id "openai"),
/// otherwise the id with its first letter capitalised. Display
/// only; the id used for routing is never changed.
fn provider_display(provider_id: &str) -> String {
    if provider_id.is_empty() {
        return String::new();
    }
    if let Some((_, display)) = PROVIDER_DISPLAY_OVERRIDES
        .iter()
        .find(|(id, _)| *id == provider_id)
    {
        return display.to_string();
    }
    if let Some(meta) = pantheon_providers::catalog::provider(provider_id) {
        if !meta.label.is_empty() && meta.label != provider_id {
            return meta.label;
        }
    }
    capitalise_first(provider_id)
}

/// The composer's `profile · provider: model · effort` row: profile
/// in body bold (when a profile is active), provider in blue bold,
/// model in body, effort in orange. The model string is
/// `provider/model`; the provider segment is the provider, never the
/// model: `state.model` stays in `provider/model` form through
/// fallbacks and `/model` switches (see `handle_model_event`). The
/// profile segment is the active `[agents.<name>]` table name
/// (`state.variant`, set at startup and by `/agent <name>`); with
/// no profiles declared it is empty and the row renders just
/// `provider: model · effort`.
fn composer_variant_spans(state: &TuiState, th: &theme::Theme, max_w: usize) -> Vec<Span<'static>> {
    let (provider, model) = match state.model.split_once('/') {
        // Provider is the first segment, model is everything after the
        // first '/': rsplit dropped middle segments, so "a/b/c"
        // rendered as provider a, model c, silently losing b.
        Some((p, rest)) => (p, rest),
        None => ("", state.model.as_str()),
    };
    // Design format: `Provider: <Provider>: <Model> • Build`: a
    // colon, not a dot, between provider and model. Display names
    // only: `auto` shows as `Auto`, the routing id stays `auto`.
    let provider_shown = provider_display(provider);
    let model_display = capitalise_first(model);
    // Base design: effort is omitted entirely when off, never shown
    // as " - " or as a bare "off" next to the model.
    let effort = state
        .effort
        .clone()
        .filter(|level| !level.eq_ignore_ascii_case("off"));
    let effort_len = effort.as_ref().map(|e| e.chars().count()).unwrap_or(0);
    let profile: String = state.variant.trim().to_string();
    // Fixed cells around the (possibly truncated) model: each present
    // leading segment costs its text plus one ` · ` separator, and the
    // effort costs one more separator.
    let leading = |text: &str| {
        if text.is_empty() {
            0
        } else {
            text.chars().count() + 3
        }
    };
    // Provider segment costs its text plus ": " (2 cells), not the
    // " · " (3 cells) the profile and effort segments use.
    let fixed = leading(&profile)
        + if provider_shown.is_empty() {
            0
        } else {
            provider_shown.chars().count() + 2
        }
        + if effort.is_some() { 3 + effort_len } else { 0 };
    // Over-wide: keep profile + provider + effort, middle-ellipsis the
    // model. `fixed + 1` reserves the ellipsis itself.
    let model_shown: String = if fixed + model_display.chars().count() <= max_w {
        model_display
    } else {
        let keep = max_w.saturating_sub(fixed + 1);
        if keep > 1 {
            let m: String = model_display.chars().take(keep.saturating_sub(1)).collect();
            format!("{m}...")
        } else {
            "...".to_string()
        }
    };
    let mut spans: Vec<Span<'static>> = Vec::new();
    if !profile.is_empty() {
        spans.push(Span::styled(
            profile,
            Style::default().fg(th.body).add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::styled(" · ", Style::default().fg(th.dim)));
    }
    if !provider_shown.is_empty() {
        spans.push(Span::styled(
            provider_shown,
            Style::default().fg(th.primary).add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::styled(": ", Style::default().fg(th.dim)));
    }
    spans.push(Span::styled(model_shown, Style::default().fg(th.body)));
    if let Some(effort) = effort {
        spans.push(Span::styled(" · ", Style::default().fg(th.dim)));
        spans.push(Span::styled(effort, Style::default().fg(th.emphasis)));
    }
    spans
}

/// Provider row inside the splash composer box: `Provider: <provider>:
/// <model> • <effort> • <Build|Plan>`, with the effort element omitted
/// when off. Reuses `composer_variant_spans` (profile · provider:
/// model · effort) and appends the mode word. This row lives INSIDE
/// the composer box, below the input line. There is no footer row in the main
/// view at all.
fn composer_provider_spans(
    state: &TuiState,
    th: &theme::Theme,
    max_w: usize,
) -> Vec<Span<'static>> {
    let mut spans = vec![Span::styled("Provider: ", Style::default().fg(th.dim))];
    spans.extend(composer_variant_spans(state, th, max_w.saturating_sub(10)));
    spans.push(Span::styled(" • ", Style::default().fg(th.dim)));
    spans.push(Span::styled(
        if state.plan_mode { "Plan" } else { "Build" },
        Style::default().fg(th.body),
    ));
    spans
}

/// Default context-warning threshold (percent) when `[tui]
/// context_warn_pct` is absent or out of range.
const DEFAULT_CONTEXT_WARN_PCT: f64 = 80.0;

/// Resolve `[tui] context_warn_pct` to the threshold `TuiState`
/// carries: the configured value when it lies in (0, 100],
/// otherwise the default. Out-of-range values fall back rather than
/// warning always (0) or never (>100).
fn resolve_context_warn_pct(cfg: Option<&crate::config::Config>) -> f64 {
    cfg.and_then(|c| c.tui.as_ref())
        .and_then(|t| t.context_warn_pct)
        .filter(|v| *v > 0.0 && *v <= 100.0)
        .unwrap_or(DEFAULT_CONTEXT_WARN_PCT)
}

/// Full provider row for the unified composer box, padded to exactly
/// `budget` cells: the provider line left, `? Commands` right.
/// Layered elements ride on the provider line in its own language and
/// only when active: the active subagent count (only when >0), the
/// live token count (see below), and the `ctx` element (amber, only
/// at or above the configured context-warning threshold, default
/// 80% of the context window). When the left side does not fit, the right hint is
/// shed first and the left side clips; the row never wraps and never grows the
/// box.
///
/// Live token count: `tokens_used + turn_estimate`, where
/// `turn_estimate` is bumped on every streamed delta (~4 chars per
/// token) and snapped away when the provider's authoritative `Usage`
/// event lands. While a turn streams the count is therefore an
/// ESTIMATE, marked with `~` (`~107 tok`); once `Usage` lands,
/// `turn_estimate` is 0 and the same element shows the FINAL number
/// with no `~`. The estimate is never presented as a final number.
/// Style for one permission mode on a composer row. The words come
/// from `pantheon_api::ui_copy` - the one vocabulary every surface
/// reads - and amber marks the mode that stops asking.
fn permission_style(mode: PermissionMode, th: &theme::Theme) -> Style {
    match mode {
        PermissionMode::Ask => Style::default().fg(th.dim),
        PermissionMode::Smart => Style::default().fg(th.emphasis),
        PermissionMode::AllowAll => Style::default().fg(th.warning),
    }
}

/// Live state that rides on a composer row: what the agent is doing,
/// the active goal, running subagents, the context warning. Shared
/// by the splash box's provider row and the docked footer's left
/// side, so the two composers never drift apart.
fn composer_live_extras(state: &TuiState, th: &theme::Theme) -> Vec<Span<'static>> {
    let mut extras: Vec<Span<'static>> = Vec::new();
    // What the agent is doing right now, in the words the tool supplies
    // ("Reading src/main.rs"), so a live turn says more than "In progress".
    // Only while a turn runs; idle rows stay quiet.
    if !state.ready && !state.activity_status.is_empty() {
        extras.push(Span::styled(
            format!(" · {}", state.activity_status),
            Style::default().fg(th.body),
        ));
    }
    // An active /goal is a standing objective, not a one-shot command: it
    // belongs in the row while it exists, with its remaining budget, so its
    // iteration cap is never a surprise when it refuses a turn.
    if let Some(g) = state.goal.as_ref() {
        let left_n = g.max_iterations.saturating_sub(g.iterations_used);
        let exhausted = left_n == 0;
        extras.push(Span::styled(
            format!(" · goal {}/{}", g.iterations_used, g.max_iterations),
            Style::default().fg(if exhausted { th.failure } else { th.emphasis }),
        ));
        if !g.criteria.is_empty() {
            let met = g.criteria.iter().filter(|c| c.met()).count();
            let total = g.criteria.len();
            extras.push(Span::styled(
                format!(" criteria {met}/{total}"),
                Style::default().fg(if met == total { th.primary } else { th.body }),
            ));
        }
    }
    let agents = activity::active_subagent_count(&state.subagents);
    if agents > 0 {
        // Name the running agents (max two, then +N) so the row says *who* is
        // working, not just how many.
        let names = activity::active_subagent_names(&state.subagents);
        let shown = names.iter().take(2).cloned().collect::<Vec<_>>().join(", ");
        let more = names.len().saturating_sub(2);
        let tail = if more > 0 {
            format!("{shown} +{more}")
        } else {
            shown
        };
        extras.push(Span::styled(
            format!(
                " • {agents} agent{} · {tail}",
                if agents == 1 { "" } else { "s" }
            ),
            Style::default().fg(th.primary),
        ));
    }
    // NOTE: the live token count does NOT live here any more. It
    // moved to the line directly below the composer
    // (`composer_token_line`, rendered by `render_input_block`), so
    // a provider row never duplicates it.
    if state.tokens_max > 0 {
        let live = state.tokens_used + state.turn_estimate;
        let pct = 100.0 * live as f64 / state.tokens_max as f64;
        if pct >= state.context_warn_pct {
            extras.push(Span::styled(
                if pct > 100.0 {
                    format!(" • ctx {pct:.0}% over limit")
                } else {
                    format!(" • ctx {pct:.0}%")
                },
                Style::default().fg(th.warning),
            ));
        }
    }
    extras
}

fn composer_provider_row(state: &TuiState, th: &theme::Theme, budget: usize) -> Vec<Span<'static>> {
    // ONE threshold, shared with the sidebar meter (`build_agent_view_lines`):
    // `[tui] context_warn_pct`, 80 by default.
    let mut left: Vec<Span<'static>> = Vec::new();
    left.extend(composer_provider_spans(state, th, budget));
    // Permission posture rides next to Build/Plan: Shift+Tab cycles it, so
    // leaving it invisible made a safety toggle silent.
    let perm = pantheon_api::ui_copy::permission(state.permission_mode).label;
    left.push(Span::styled(
        format!(" · {perm}"),
        permission_style(state.permission_mode, th),
    ));
    left.extend(composer_live_extras(state, th));
    let left_w = Line::from(left.clone()).width();
    let right = "? Commands";
    if left_w + 3 + right.chars().count() > budget {
        // Shed the hint; clip the left side to the budget.
        let mut out: Vec<Span<'static>> = Vec::new();
        let mut used = 0usize;
        for sp in left {
            if used >= budget {
                break;
            }
            let take = budget - used;
            let text: String = sp.content.chars().take(take).collect();
            used += text.chars().count();
            out.push(Span::styled(text, sp.style));
        }
        if used < budget {
            out.push(Span::raw(" ".repeat(budget - used)));
        }
        out
    } else {
        let gap = budget.saturating_sub(left_w + right.chars().count());
        left.push(Span::raw(" ".repeat(gap)));
        left.push(Span::styled(right, Style::default().fg(th.dim)));
        left
    }
}

/// Footer line of the docked composer: identity left, mode and
/// palette counter right. The left side is the same
/// `composer_variant_spans` the box used (profile · provider:
/// model · effort, with no `Provider:` prefix) plus the live
/// extras; the right side carries the palette counter while
/// filtering (`2/45`, selection over the filtered matches, the way
/// the old palette title counted it), then Build/Plan and the
/// permission label grouped with it. The right side never sheds:
/// a long left side clips instead, so the mode and the counter
/// stay visible. `budget` is the full footer width in cells.
fn composer_footer_spans(
    state: &TuiState,
    th: &theme::Theme,
    budget: usize,
    palette: Option<(usize, usize)>,
) -> Vec<Span<'static>> {
    let mut left: Vec<Span<'static>> = Vec::new();
    left.extend(composer_variant_spans(state, th, budget));
    left.extend(composer_live_extras(state, th));
    let mut right: Vec<Span<'static>> = Vec::new();
    if let Some((sel, total)) = palette {
        right.push(Span::styled(
            format!("{}/{} · ", sel + 1, total),
            Style::default().fg(th.dim),
        ));
    }
    right.push(Span::styled(
        if state.plan_mode { "Plan" } else { "Build" },
        Style::default().fg(th.body),
    ));
    let perm = pantheon_api::ui_copy::permission(state.permission_mode).label;
    right.push(Span::styled(
        format!(" · {perm}"),
        permission_style(state.permission_mode, th),
    ));
    let right_w = Line::from(right.clone()).width();
    if right_w >= budget {
        // Cramped terminal: the mode and counter are the footer, the
        // identity is what gives way.
        let mut out: Vec<Span<'static>> = Vec::new();
        let mut used = 0usize;
        for sp in right {
            if used >= budget {
                break;
            }
            let take = budget - used;
            let text: String = sp.content.chars().take(take).collect();
            used += text.chars().count();
            out.push(Span::styled(text, sp.style));
        }
        return out;
    }
    let left_w = Line::from(left.clone()).width();
    if left_w + right_w > budget {
        // Clip the identity to the space the right side leaves; the
        // mode and counter never disappear under a long model name.
        let keep = budget - right_w;
        let mut out: Vec<Span<'static>> = Vec::new();
        let mut used = 0usize;
        for sp in left {
            if used >= keep {
                break;
            }
            let take = keep - used;
            let text: String = sp.content.chars().take(take).collect();
            used += text.chars().count();
            out.push(Span::styled(text, sp.style));
        }
        if used < keep {
            out.push(Span::raw(" ".repeat(keep - used)));
        }
        out.extend(right);
        return out;
    }
    let gap = budget.saturating_sub(left_w + right_w);
    left.push(Span::raw(" ".repeat(gap)));
    left.extend(right);
    left
}

/// Token line directly below the composer box, part of the composer
/// area (not a footer, alert strip, or sweep): `N toks • N / N ctx`,
/// live tokens (`tokens_used + turn_estimate`, estimate marked `~`
/// while `turn_estimate` is nonzero, settling to the final number
/// once the provider's `Usage` event lands), then context used /
/// context limit. With no known limit (`tokens_max == 0`) only the
/// toks part is shown, never an invented limit. Hidden when nothing
/// has been measured, matching the previous idle behaviour (an idle
/// composer shows no token line at all).
///
/// The band's extra segments follow the same rule: the session's spend
/// when a provider priced a call, and the claims in the last
/// verify-gate card that no tool call backed. Both are facts the
/// runtime already holds - `/usage` totals the first, the gate finds the
/// second - and this line is where they are visible while the work is
/// happening, instead of only in a report afterwards.
fn composer_token_line(state: &TuiState, th: &theme::Theme) -> Option<Line<'static>> {
    let live = state.session_tokens + state.turn_estimate as u64;
    let mut parts: Vec<String> = Vec::new();
    // A confirmed cancel is in flight: the run stops at its next boundary, so
    // say so here rather than leaving the counter as the only sign of life.
    if state.interrupted {
        parts.push("interrupting…".to_string());
    }
    if live > 0 {
        let toks = if state.turn_estimate > 0 {
            format!("~{} toks", statusbar::fmt_count(live))
        } else {
            format!("{} toks", statusbar::fmt_count(live))
        };
        parts.push(toks);
    }
    parts.extend(statusbar::band_segments(
        state.cost_cents,
        last_unverified(state),
    ));
    if parts.is_empty() {
        return None;
    }
    let text = parts.join(" • ");
    Some(Line::from(Span::styled(text, Style::default().fg(th.dim))))
}

/// Findings in the most recent verify-gate card: a done/test/deploy claim
/// the turn did not back with a tool call. The card stays in the transcript
/// above the composer, so the band reports the last one until a later card
/// replaces it - the claim it is about is still on screen.
fn last_unverified(state: &TuiState) -> usize {
    state
        .blocks
        .iter()
        .rev()
        .find_map(|b| match &b.kind {
            BlockKind::VerifyGate(findings) => Some(findings.len()),
            _ => None,
        })
        .unwrap_or(0)
}

/// Input block at the foot of the left column, docked design:
/// edge-to-edge hairlines, no box, no side borders. Top hairline,
/// prompt row, divider hairline plus the docked palette list while
/// it is open, bottom hairline, then the footer row (identity left,
/// Build/Plan and the palette counter right). The palette list is
/// drawn from the same `palette_dock` the layout used to reserve
/// the height, so the rows on screen are exactly the rows the
/// layout counted. The token line rides directly below the footer
/// when tokens are nonzero. The form-fill prompt row and the
/// file chips still sit above the hairlines, as before. Below 4
/// rows (cramped terminal) it falls back to the prompt line alone
/// so the draft is never clipped away.
fn render_input_block(f: &mut Frame, area: Rect, state: &TuiState) {
    let th = &state.theme;
    if area.height == 0 || area.width == 0 {
        return;
    }
    let w = area.width as usize;
    let mut prompt = composer_prompt_spans(state, th, w.saturating_sub(4));
    if !state.input.is_empty() && state.is_inputting {
        prompt.push(Span::styled("█", Style::default().fg(th.primary)));
    }
    // Form-fill prompt row: `status_line` holds the current field's
    // prompt (or the last validation error) while filling, and it
    // was never rendered anywhere, so the prompt was invisible.
    // Rendered above the composer when the layout reserved the row
    // (see `render_left`); in cramped areas the old layout wins and
    // the row is dropped rather than shrinking the composer. Other
    // `status_line` writes (working/ready/denied) stay internal
    // state: their user-visible surface is the transcript's Status
    // blocks and decision cards.
    let form_row: u16 = if state.form_fill.is_some() && area.height >= 6 {
        let shown: String = state.status_line.chars().take(w).collect();
        f.render_widget(
            Paragraph::new(Line::from(Span::styled(
                shown,
                Style::default().fg(th.emphasis),
            ))),
            Rect::new(area.x, area.y, area.width, 1),
        );
        1
    } else {
        0
    };
    // Chips for the files named in the draft, one row directly above the
    // composer. Drawn only when the area can spare the row: a cramped
    // terminal keeps the composer and drops the chips, exactly as it
    // drops the form row.
    let mut chip_row: u16 = 0;
    if !state.composer_files.is_empty() && area.height > form_row + 4 {
        f.render_widget(
            Paragraph::new(composer_chip_line(state, th, w)),
            Rect::new(area.x, area.y + form_row, area.width, 1),
        );
        chip_row = 1;
    }
    let comp_y = area.y + form_row + chip_row;
    let comp_h = area.height - form_row - chip_row;
    if comp_h < 4 || w < 8 {
        f.render_widget(
            Paragraph::new(Line::from(prompt)),
            Rect::new(area.x, comp_y, area.width, 1),
        );
        return;
    }
    // The palette window the layout reserved: `render_left` set
    // `input_h = base_h + extra` with `extra = 1 + used`, and
    // `comp_h` here is `base_h - form_row - chip_row + extra = 6 +
    // used`, so the list budget is exactly `comp_h - 6`. The layout
    // already capped it at twelve lines and half the body; drawing
    // the same window again reproduces the same rows, so the list
    // never overflows the reserved area or leaves a gap under it.
    let budget = comp_h.saturating_sub(6) as usize;
    let dock = palette_dock(state, area.width, budget);
    let list_h = dock.as_ref().map(|d| d.used as u16).unwrap_or(0);
    let palette_count = state.palette.as_ref().and_then(|p| {
        let items = p.filtered();
        if items.is_empty() {
            None
        } else {
            Some((p.sel.min(items.len() - 1), items.len()))
        }
    });
    let dim = Style::default().fg(th.dim);
    let hairline = Line::from(Span::styled("─".repeat(w), dim));
    // Rows: top hairline, prompt, divider hairline, the list rows,
    // bottom hairline, footer. The list rows are blank placeholders
    // here and painted over by `render_palette` below, so the
    // bottom hairline and footer land at the right offsets.
    let mut rows: Vec<Line> = Vec::with_capacity(5 + list_h as usize);
    rows.push(hairline.clone());
    rows.push(Line::from(prompt));
    if dock.is_some() {
        rows.push(hairline.clone());
        for _ in 0..list_h {
            rows.push(Line::from(""));
        }
    }
    rows.push(hairline.clone());
    rows.push(Line::from(composer_footer_spans(
        state,
        th,
        w,
        palette_count,
    )));
    let list_row: u16 = if dock.is_some() { 3 } else { 0 };
    let composer_rows = rows.len() as u16;
    f.render_widget(
        Paragraph::new(rows),
        Rect::new(area.x, comp_y, area.width, composer_rows),
    );
    if dock.is_some() {
        render_palette(
            f,
            Rect::new(area.x, comp_y + list_row, area.width, list_h),
            state,
        );
    }
    // Token line directly below the footer, when nonzero. It needs
    // a 5th row, which `render_left` reserves; in a cramped area
    // (<5 rows) it is simply not shown rather than shrinking the
    // composer. With the palette open it sits one row below the
    // bottom hairline, after the list.
    if comp_h >= 5 + list_h {
        if let Some(line) = composer_token_line(state, th) {
            f.render_widget(
                Paragraph::new(line),
                Rect::new(area.x, comp_y + composer_rows, area.width, 1),
            );
        }
    }
}

/// Right sidebar (inspector, >=160 cols): the switchable card (agent view |
/// todo view, `^g`) filling the whole rect. Painted with the panel wash;
/// separation is the divider column's bg tint, no borders. No title or mode
/// header - those live in the tab bar and composer's provider row. The agent
/// view is top-anchored (header stays, middle lines drop) so the latest activity
/// wins; it does not pin to the bottom.
fn render_sidebar(f: &mut Frame, area: Rect, state: &TuiState) {
    let th = &state.theme;
    // Panel wash over the whole rect: this fill IS the column separation.
    f.render_widget(
        Paragraph::new("").style(Style::default().bg(th.panel)),
        area,
    );
    if area.width < 12 || area.height < 6 {
        return;
    }
    // No title/mode top card: the title already lives in the tab bar
    // and the mode word already lives in the composer's provider row, so repeating
    // them here would make the inspector a duplicate chrome column.
    // The switchable card below fills the whole sidebar area.
    // (The Todo view is not a duplicate either: the inline transcript
    // todo card is suppressed while the sidebar is visible, so the
    // sidebar owns the todo list in wide mode.)
    let h = area.height as usize;
    if h >= 4 {
        match state.sidebar_view {
            SidebarView::Agent => activity::render_agent_card(f, area, state),
            SidebarView::Todo => render_sidebar_todos(f, area, state),
        }
    }
}

/// Sidebar bottom card, Todo view: the same ☒/⊞/☐ card as the
/// transcript, repainted on the panel wash. Top-anchored like the
/// activity card so the list sits high in the column.
fn render_sidebar_todos(f: &mut Frame, area: Rect, state: &TuiState) {
    if area.width < 12 || area.height == 0 {
        return;
    }
    let th = &state.theme;
    let width = area.width as usize;
    let dim = Style::default().fg(th.dim);
    let mut lines: Vec<Line<'static>> = vec![
        Line::from(Span::styled(
            "Todos",
            Style::default().fg(th.dim).add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
    ];
    if state.todo_items.is_empty() {
        lines.push(Line::from(Span::styled("No to-dos - /todos to plan", dim)));
    } else {
        for line in crate::todo_card::todo_card_lines(&state.todo_items) {
            lines.push(clip_line_spans(line, width));
        }
    }
    let avail = area.height as usize;
    let shown: Vec<Line> = if lines.len() <= avail {
        lines
    } else {
        let mut it = lines.into_iter();
        let h0 = it.next();
        let h1 = it.next();
        let rest: Vec<Line> = it.collect();
        let keep = avail.saturating_sub(2);
        let skip = rest.len().saturating_sub(keep);
        h0.into_iter()
            .chain(h1)
            .chain(rest.into_iter().skip(skip))
            .collect()
    };
    let h = shown.len().min(avail);
    if h == 0 {
        return;
    }
    // Top-anchored like the activity card: the checklist sits high.
    f.render_widget(
        Paragraph::new(shown.into_iter().take(h).collect::<Vec<_>>())
            .style(Style::default().bg(th.panel)),
        Rect::new(area.x, area.y, area.width, h as u16),
    );
}

/// Rebuild a [`Line`] as `'static`, clipping its spans to `max` chars.
fn clip_line_spans(line: Line, max: usize) -> Line<'static> {
    let mut out: Vec<Span<'static>> = Vec::new();
    let mut used = 0usize;
    for sp in line.spans {
        if used >= max {
            break;
        }
        let text: String = sp.content.chars().take(max - used).collect();
        used += text.chars().count();
        out.push(Span::styled(text, sp.style));
        if used >= max {
            break;
        }
    }
    Line::from(out)
}

/// `12.3s`, `850ms` - compact duration for the Activity card.
fn fmt_dur(d: Duration) -> String {
    if d.as_secs() >= 1 {
        format!("{:.1}s", d.as_secs_f64())
    } else {
        format!("{}ms", d.as_millis())
    }
}

/// Center `line` in `width` columns (pads left; over-wide lines pass
/// through unpadded and clip as usual).
fn centered_line(line: Line<'static>, width: usize) -> Line<'static> {
    let w = line.width();
    if w >= width {
        return line;
    }
    let mut spans = vec![Span::raw(" ".repeat((width - w) / 2))];
    spans.extend(line.spans);
    Line::from(spans)
}

/// Refresh the splash/sidebar MCP segment from the live manager:
/// server names with their current status.
fn refresh_mcp_segment(state: &mut TuiState, session: &Session) {
    state.mcp_servers = session
        .mcp_manager
        .health()
        .iter()
        .map(|h| {
            let status = match h.status {
                pantheon_mcp::manager::ServerStatus::Ready => "ready",
                pantheon_mcp::manager::ServerStatus::Connecting => "connecting",
                pantheon_mcp::manager::ServerStatus::Failed => "failed",
                pantheon_mcp::manager::ServerStatus::Backoff => "backoff",
                pantheon_mcp::manager::ServerStatus::Unapproved => "unapproved",
                pantheon_mcp::manager::ServerStatus::Disabled => "disabled",
            };
            (h.name.clone(), status.to_string())
        })
        .collect();
}

/// Pure health-alert builder: failing MCP servers, a dead gateway
/// service, a stuck gateway outbox, and overdue/missed scheduled jobs.
/// Kept pure so tests pin the alert rules without touching the system.
/// Its only reader is `/status`: health information never appears in
/// the main view unprompted, so this is computed on demand there,
/// never cached on the frame.
fn health_alerts(
    mcp_servers: &[(String, String)],
    gw_installed: bool,
    gw_active: bool,
    outbox_pending: usize,
    jobs: &[pantheon_scheduler::ScheduledJob],
    now_ms: i64,
) -> Vec<String> {
    let mut alerts = Vec::new();
    for (name, status) in mcp_servers {
        match status.as_str() {
            "failed" => alerts.push(format!("MCP \"{name}\" failed")),
            "backoff" => alerts.push(format!("MCP \"{name}\" backing off")),
            "unapproved" => alerts.push(format!("MCP \"{name}\" needs approval")),
            _ => {}
        }
    }
    if gw_installed && !gw_active {
        alerts.push("gateway installed but not running".to_string());
    }
    if outbox_pending > 0 {
        alerts.push(format!("gateway outbox: {outbox_pending} queued"));
    }
    for sj in jobs {
        let job = &sj.job;
        if job.paused {
            continue;
        }
        let short: String = job.id.chars().take(24).collect();
        match &job.kind {
            pantheon_scheduler::ScheduleKind::Interval { every_ms } => {
                if let Some(last) = sj.last_run {
                    if now_ms - last > (*every_ms as i64) * 2 {
                        alerts.push(format!("schedule \"{short}\" overdue"));
                    }
                }
            }
            pantheon_scheduler::ScheduleKind::OneShot { at_ms } => {
                if sj.last_run.is_none() && *at_ms < now_ms {
                    alerts.push(format!("schedule \"{short}\" missed"));
                }
            }
            pantheon_scheduler::ScheduleKind::Cron { .. } => {}
        }
    }
    alerts
}

/// The splash's bottom line: the active model's context limit only. MCP, plugin and
/// version metadata live in the sidebar (see
/// `activity::build_agent_view_lines`). With no known limit (`tokens_max` is 0) the
/// line renders nothing rather than an invented number.
fn render_splash_bottom(f: &mut Frame, area: Rect, state: &TuiState) {
    if area.height == 0 || area.width == 0 || state.tokens_max == 0 {
        return;
    }
    let th = &state.theme;
    let text = format!(
        "Context limit: {}",
        statusbar::fmt_count(state.tokens_max as u64)
    );
    let brow = Rect::new(area.x, area.y + area.height - 1, area.width, 1);
    f.render_widget(
        Paragraph::new(Line::from(Span::styled(text, Style::default().fg(th.dim)))),
        brow,
    );
}

/// New-session splash: the lockup dot-matrix (mark over wordmark, revealed on a
/// loop), update hint, centered composer input, and a bottom line with the
/// context limit only (MCP/plugin/version metadata lives in the sidebar).
/// Rendered while the transcript is empty (fresh or /clear'ed session). The
/// centered input mirrors `state.input` - the same draft the composer edits - so
/// typing works before the first block exists.
fn render_splash(f: &mut Frame, area: Rect, state: &TuiState) {
    let th = &state.theme;
    let w = area.width as usize;
    let h = area.height as usize;

    if w < 30 || h < 10 {
        // Tiny terminal: wordmark text only.
        let mut lines = vec![Line::from(""), Line::from("")];
        lines.push(centered_line(
            Line::from(Span::styled(
                "PANTHEON",
                Style::default().fg(th.heading).add_modifier(Modifier::BOLD),
            )),
            w,
        ));
        f.render_widget(Paragraph::new(lines), area);
        return;
    }

    // The input zone's height decides how much room the artwork has: the lockup
    // is sized from what is left after the composer, so a short terminal shrinks
    // it instead of pushing the composer off screen. While the palette is
    // open the zone grows by the docked list rows, so the list sits
    // directly under the composer box and the artwork shrinks by
    // exactly that much instead of being covered by a popup. The
    // reflect card owns the keyboard while proposals are pending,
    // so no palette rows are reserved then.
    let box_w = 64.min(w.saturating_sub(8)).max(20) as u16;
    let splash_dock = if state.pending_reflect.is_none() {
        palette_dock(state, box_w, PALETTE_MAX_LIST_LINES.min(h / 2))
    } else {
        None
    };
    let palette_rows = splash_dock.as_ref().map(|d| d.used as u16).unwrap_or(0);
    let zone_rows: usize = if state.pending_reflect.is_some() {
        9
    } else {
        5 + palette_rows as usize
    };
    let artwork = crate::logo::splash(w, h, zone_rows, state.elapsed.as_secs_f64(), th.heading);
    let mut head: Vec<Line> = Vec::new();
    if let Some(rows) = artwork.rows() {
        for row in rows.iter() {
            let spans: Vec<Span> = row
                .iter()
                .map(|(text, colour)| Span::styled(text.clone(), Style::default().fg(*colour)))
                .collect();
            head.push(centered_line(Line::from(spans), w));
        }
    }
    if !artwork.has_wordmark() {
        // The lockup carries its own wordmark; the mark-only and text-only
        // fallbacks still need the plain heading beneath them.
        head.push(centered_line(
            Line::from(Span::styled(
                "PANTHEON",
                Style::default().fg(th.heading).add_modifier(Modifier::BOLD),
            )),
            w,
        ));
    }
    head.push(Line::from(""));
    // Update hint; blank when up to date.
    if let Some(tag) = &state.update_hint {
        head.push(centered_line(
            Line::from(Span::styled(
                format!("pantheon update to install {tag}"),
                Style::default().fg(th.emphasis),
            )),
            w,
        ));
    } else {
        head.push(Line::from(""));
    }
    head.push(Line::from(""));

    // Input zone: centered composer box (or the reflect card while
    // proposals are pending - it owns the keyboard then, like the
    // bottom row does), plus the dim key hint under it.
    let top_pad = h.saturating_sub(head.len() + zone_rows + 1) / 2;

    let mut lines: Vec<Line> = vec![Line::from(""); top_pad];
    let head_len = head.len();
    lines.extend(head);
    f.render_widget(Paragraph::new(lines), area);

    // The input zone sits right below the head block.
    let zone_y = area.y + top_pad as u16 + head_len as u16;
    if state.pending_reflect.is_some() {
        let cw = (72usize).min(w.saturating_sub(4)) as u16;
        let ch = (zone_rows as u16).min(area.y + area.height.saturating_sub(zone_y + 1));
        if cw >= 20 && ch >= 5 {
            let card = Rect::new(area.x + area.width.saturating_sub(cw) / 2, zone_y, cw, ch);
            f.render_widget(Clear, card);
            render_reflect_card(f, card, state);
        }
    } else {
        let box_x = area.x + area.width.saturating_sub(box_w) / 2;
        render_composer_box(
            f,
            Rect::new(box_x, zone_y, box_w, 4.min(area.height)),
            state,
        );
        // The docked palette list directly under the box, drawn from
        // the same window the zone reserved above, so the rows on
        // screen are the rows counted there. The box's bottom border
        // is the divider here, so no extra hairline is drawn.
        if splash_dock.is_some() {
            render_palette(f, Rect::new(box_x, zone_y + 4, box_w, palette_rows), state);
        }
        // Dim key hint under the box (and under the palette list
        // while it is open), right-aligned to its edge. It names the
        // keys that actually do what it says: Shift+Tab cycles the permission
        // mode, and plan mode is Ctrl+P (a bare Tab belongs to the composer).
        // The full hint is 48 cells; a narrow splash box clipped it.
        let hint = if box_w >= 48 {
            "Ctrl+P plan · Shift+Tab permissions · / commands"
        } else {
            "Ctrl+P plan · Shift+Tab"
        };
        let hint_w = (hint.chars().count() as u16).min(box_w);
        let hint_x = box_x + box_w.saturating_sub(hint_w);
        if zone_y + 4 + palette_rows < area.y + area.height {
            f.render_widget(
                Paragraph::new(Line::from(Span::styled(hint, Style::default().fg(th.dim)))),
                Rect::new(hint_x, zone_y + 4 + palette_rows, hint_w, 1),
            );
        }
    }
}

/// Draw the transcript with visual blocks per event type.
///
/// No border, no title - the transcript is the screen. Consumes `jump_to_block`
/// (set by the timeline's Enter) so the viewport pins the target turn's first
/// block to the top; read-only otherwise. When the user scrolled up, a dim
/// `Jump to latest ↓` marker anchors bottom-right.
/// Resolve a content line to its block index via the per-frame first-line map.
fn block_at_line(starts: &[usize], line: usize) -> Option<usize> {
    match starts.binary_search(&line) {
        Ok(i) => Some(i),
        Err(0) => None,
        Err(i) => Some(i - 1),
    }
}

/// Wrap one transcript line at `width` display cells, splitting spans
/// at char boundaries and preserving each span's style. Lines that
/// already fit pass through untouched (including empty lines, so
/// blank separators survive). Pure, so tests cover it directly.
fn wrap_line(line: Line<'static>, width: usize) -> Vec<Line<'static>> {
    if width == 0 {
        return vec![line];
    }
    let total: usize = line
        .spans
        .iter()
        .flat_map(|s| s.content.chars())
        .map(crate::markdown::char_width)
        .sum();
    if total <= width {
        return vec![line];
    }
    let mut out: Vec<Line<'static>> = Vec::new();
    let mut cur: Vec<Span<'static>> = Vec::new();
    let mut cur_w = 0usize;
    for span in line.spans {
        let style = span.style;
        let mut buf = String::new();
        let mut buf_w = 0usize;
        for c in span.content.chars() {
            let w = crate::markdown::char_width(c);
            if cur_w + buf_w + w > width && (cur_w + buf_w) > 0 {
                if !buf.is_empty() {
                    cur.push(Span::styled(std::mem::take(&mut buf), style));
                    buf_w = 0;
                }
                out.push(Line::from(std::mem::take(&mut cur)));
                cur_w = 0;
            }
            buf.push(c);
            buf_w += w;
        }
        if !buf.is_empty() {
            cur.push(Span::styled(buf, style));
            cur_w += buf_w;
        }
    }
    out.push(Line::from(cur));
    out
}

/// Click-to-toggle for collapsible block headers (thinking, tool output,
/// diffs). Only the header line toggles; clicks elsewhere pass through.
/// Returns true when a block flipped.
fn toggle_block_at_click(state: &mut TuiState, col: u16, row: u16) -> bool {
    let view = match &state.img.view {
        Some(v) => v,
        None => return false,
    };
    if row < view.y || col < view.x || col >= view.x.saturating_add(view.width) {
        return false;
    }
    let line = view.scroll_off.saturating_add((row - view.y) as usize);
    let idx = match block_at_line(&state.block_line_starts, line) {
        Some(i) => i,
        None => return false,
    };
    // Header-only: the click must land on the block's first line.
    if state.block_line_starts.get(idx) != Some(&line) {
        return false;
    }
    // Last-block check before the mutable borrow below: the toggle
    // for the live block flips `user_collapsed`, not `expanded`.
    let is_last_block = idx + 1 == state.blocks.len();
    let block = match state.blocks.get_mut(idx) {
        Some(b) => b,
        None => return false,
    };
    match &mut block.kind {
        BlockKind::Thinking {
            expanded,
            user_collapsed,
            ..
        } => {
            // The live (last) block renders expanded regardless of
            // `expanded`, so toggling `expanded` alone could never shut
            // it. For the last block, toggle the explicit-collapse flag;
            // settled blocks toggle `expanded` as before.
            if is_last_block {
                *user_collapsed = !*user_collapsed;
            } else {
                *expanded = !*expanded;
            }
            true
        }
        BlockKind::ToolCall { expanded, .. } => {
            *expanded = !*expanded;
            true
        }
        BlockKind::Diff { expanded, .. } => {
            *expanded = !*expanded;
            true
        }
        _ => false,
    }
}

/// Click handling for the "Jump to latest ↓" hint: the hint is drawn
/// with Clear over the transcript's last row while scrolled up, but no
/// handler ever checked that rect, so clicking it did nothing (and the
/// click fell through to block toggling underneath). Recompute the
/// hint rect from the same geometry the renderer uses; a hit scrolls
/// to the live tail.
fn jump_to_latest_at_click(state: &mut TuiState, col: u16, row: u16) -> bool {
    if state.scroll_offset == 0 {
        return false;
    }
    let Some(view) = &state.img.view else {
        return false;
    };
    if view.height == 0 || view.width <= 20 {
        return false;
    }
    let label = "Jump to latest ↓";
    let w = (label.chars().count() as u16 + 2).min(view.width);
    let hx = view.x + view.width.saturating_sub(w);
    let hy = view.y + view.height - 1;
    if row == hy && col >= hx && col < hx + w {
        state.scroll_to_bottom();
        return true;
    }
    false
}

/// Click handling for the tab bar: a tab switches to it, the
/// trailing `+` opens a new session tab. Returns true when the click
/// landed on a tab-bar target.
fn click_tab_bar(state: &mut TuiState, session: &Arc<Session>, col: u16, row: u16) -> bool {
    let area = match state.tab_bar_area {
        Some(a) => a,
        None => return false,
    };
    if row != area.y || col < area.x || col >= area.x.saturating_add(area.width) {
        return false;
    }
    let x = col - area.x;
    let hit = state
        .tab_hits
        .iter()
        .find(|(x0, x1, _)| x >= *x0 && x < *x1)
        .map(|(_, _, h)| *h);
    match hit {
        Some(crate::tabs::TabHit::NewTab) => {
            new_tab(state, session, "new tab (unsaved until the first turn)");
            refresh_tabs(state, session);
            true
        }
        Some(crate::tabs::TabHit::Switch(i)) => {
            let id = state.tabs.tabs().get(i).map(|t| t.run_id.clone());
            match id {
                Some(id) if id != state.session_id => {
                    switch_to_run(state, session, &id, "resumed");
                    refresh_tabs(state, session);
                    true
                }
                // Clicking the active tab: swallow, don't toggle blocks.
                Some(_) => true,
                None => false,
            }
        }
        Some(crate::tabs::TabHit::Close(i)) => {
            let id = state.tabs.tabs().get(i).map(|t| t.run_id.clone());
            match id {
                Some(id) if id == state.session_id => {
                    close_active_tab(state, session);
                    refresh_tabs(state, session);
                    true
                }
                // Parking an inactive tab must not switch to it first:
                // its draft is not the composer's draft.
                Some(id) => {
                    state.open_tabs.retain(|t| t != &id);
                    state.tabs.remove(&id);
                    state.add_status(format!(
                        "closed tab {id} (run parked, reopen via /sessions)"
                    ));
                    refresh_tabs(state, session);
                    true
                }
                None => false,
            }
        }
        None => false,
    }
}

fn render_transcript(f: &mut Frame, area: Rect, state: &mut TuiState) {
    // Placements are rebuilt every frame: blocks only ever append, but a
    // rewind can drop them, and scroll changes every row.
    state.img.placements.clear();
    let th = &state.theme;
    // The new-session splash owns the empty state (see render_main); the
    // transcript never renders an empty welcome of its own.
    if state.blocks.is_empty() {
        return;
    }

    let mut lines: Vec<Line> = Vec::new();
    // Line index where each block starts: the timeline jump target.
    let mut block_starts: Vec<usize> = Vec::new();

    // Every block, oldest first. The viewport pins to the bottom (the live tail)
    // minus how far the user scrolled up, so every turn stays reachable.
    let block_count = state.blocks.len();
    {
        // Disjoint field borrows: theme (shared) + image state (mut) +
        // blocks (shared) coexist; the mutable borrows below are dead by
        // the time the scroll math runs.
        let img = &mut state.img;
        let interrupted = state.interrupted;
        // Live session token count for the tool-card tickers; copied
        // up front so the blocks borrow below stays shared.
        let live_tokens = state.tokens_used + state.turn_estimate;
        let agent_label = agent_label(&state.variant);
        for (i, block) in state.blocks.iter().enumerate() {
            block_starts.push(lines.len());
            let is_last = i + 1 == block_count;
            let seg_start = lines.len();
            render_block(
                &mut lines,
                block,
                is_last,
                interrupted,
                &mut BlockRenderCtx {
                    th,
                    img,
                    term_width: area.width,
                    live_tokens,
                    agent_label,
                },
            );
            // Wrap the line types that would otherwise clip at the viewport edge:
            // ThoughtView expanded text, tool-card args/output, shell output, and
            // Status / ProviderError / Approval / Clarify / Confirm lines. Prose
            // already wraps in the markdown renderer, and rich-text/image blocks,
            // diffs and todos keep their own clipping. Wrapping per block keeps
            // `block_starts` (timeline jumps, click-to-toggle) exact.
            if matches!(
                block.kind,
                BlockKind::Thinking { .. }
                    | BlockKind::ToolCall { .. }
                    | BlockKind::VerifyGate(_)
                    | BlockKind::Status(_)
                    | BlockKind::ProviderError { .. }
                    | BlockKind::Approval { .. }
                    | BlockKind::Clarify { .. }
                    | BlockKind::Confirm { .. }
            ) {
                let width = area.width as usize;
                let seg: Vec<Line> = lines.drain(seg_start..).collect();
                for line in seg {
                    lines.extend(wrap_line(line, width));
                }
            }
            // Airy: messages breathe with two blank
            // lines after them; compact cards keep one.
            lines.push(Line::from(""));
            if matches!(
                block.kind,
                BlockKind::UserMessage(_) | BlockKind::AssistantMessage(_)
            ) {
                lines.push(Line::from(""));
            }
        }
    }

    // Todo tail status: a single dim line, not the full checklist - the
    // checklist's primary home is the sidebar's todo view (`^g`), and in
    // narrow mode the live card renders inline in the transcript instead.
    // Synced every frame by `refresh_todos`.
    if !state.todo_items.is_empty() && state.sidebar_visible() {
        use crate::todo_card::TodoStatus as CardStatus;
        let done = state
            .todo_items
            .iter()
            .filter(|i| i.status == CardStatus::Completed)
            .count();
        let total = state.todo_items.len();
        lines.push(Line::from(Span::styled(
            format!("Todos {done}/{total} done · see sidebar (^g)"),
            Style::default().fg(state.theme.dim),
        )));
        lines.push(Line::from(""));
    }

    // Pin to the bottom: offset 0 shows the tail, and scrolling up reveals
    // history. ratatui clips the viewport, so this is exact, not an estimate.
    let visible = area.height as usize;
    let max_scroll = lines.len().saturating_sub(visible);
    if let Some(target_block) = state.jump_to_block.take() {
        // Pin the target block's first line to the viewport top: the
        // paragraph scrolls `off` lines from the top, and
        // off = max_scroll - scroll_offset.
        let target_line = block_starts.get(target_block).copied().unwrap_or(0);
        state.scroll_offset = max_scroll.saturating_sub(target_line);
    }
    let off = max_scroll.saturating_sub(state.scroll_offset) as u16;
    // Click-to-toggle map: block index -> first content line. Refreshed
    // every frame; the mouse handler resolves a click to a block header
    // through this plus the viewport geometry below.
    state.block_line_starts = block_starts;
    // Viewport geometry for the post-draw image painter: `off` lines are
    // scrolled off the top, content starts at the area's first row (no
    // border since the transcript went borderless).
    state.img.view = Some(crate::richtext::TranscriptView {
        x: area.x,
        y: area.y,
        width: area.width,
        height: area.height,
        scroll_off: off as usize,
    });
    let text = Text::from(lines);
    let para = Paragraph::new(text).scroll((off, 0));
    f.render_widget(para, area);
    // Scrolled up: offer the way back. Bottom-right, dim, one row.
    if state.scroll_offset > 0 && area.height > 0 && area.width > 20 {
        let label = "Jump to latest ↓";
        let w = (label.chars().count() as u16 + 2).min(area.width);
        let hint_area = Rect::new(
            area.x + area.width.saturating_sub(w),
            area.y + area.height - 1,
            w,
            1,
        );
        f.render_widget(Clear, hint_area);
        f.render_widget(
            Paragraph::new(Line::from(Span::styled(
                format!(" {label} "),
                Style::default().fg(th.dim),
            ))),
            hint_area,
        );
    }
}

/// Render message text with rich features: text segments go through
/// [`crate::markdown`] (headings, lists, tables, fences, inline styles),
/// and image references become a placeholder line plus reserved rows the
/// post-draw painter fills with a thumbnail.
fn render_rich_text(
    lines: &mut Vec<Line>,
    text: &str,
    th: &theme::Theme,
    img: &mut crate::richtext::ImagePaintState,
    term_width: u16,
) {
    let dim = Style::default().fg(th.dim);
    for seg in crate::richtext::segment_message(text) {
        match seg {
            crate::richtext::RichSegment::Text(t) => {
                // Markdown rendering (headings, lists, tables, fences,
                // inline styles) lives in `crate::markdown`; this only
                // routes each text segment there. Wrapped at the
                // transcript's current width (`term_width`, which is
                // the transcript area width, so it shrinks when the
                // sidebar opens); see `render_markdown_wrapped` for
                // why wrapping happens here and not in the Paragraph.
                lines.extend(crate::markdown::render_markdown_wrapped(
                    &t,
                    th,
                    term_width as usize,
                ));
            }
            crate::richtext::RichSegment::Image(image) => {
                let line_idx = lines.len();
                img.reserve(&image, line_idx, term_width);
                let index = img.placements.len() - 1;
                let rows = img.placements[index].rows;
                let dims = match (image.width, image.height) {
                    (Some(w), Some(h)) => Some((w, h)),
                    _ => None,
                };
                let label = crate::richtext::ImagePaintState::placeholder_text(
                    &img.placements[index],
                    dims,
                    index,
                );
                lines.push(Line::from(Span::styled(label, dim)));
                // Spacer rows the thumbnail paints over (label stays visible
                // above it).
                for _ in 1..rows {
                    lines.push(Line::from(""));
                }
            }
        }
    }
}

/// Fullscreen image preview overlay. Draws the frame and records its area;
/// the pixels are placed post-draw by `ImagePaintState::paint_preview`.
/// Owns the keyboard while open (see the key handler): arrows pan,
/// `+`/`-` zoom, `[`/`]` cycle, `q`/Esc closes.
fn render_image_preview(f: &mut Frame, area: Rect, state: &mut TuiState) {
    f.render_widget(Clear, area);
    let w = (area.width * 80 / 100).clamp(24, area.width.max(24));
    let h = (area.height * 80 / 100).clamp(10, area.height.max(10));
    let box_area = Rect::new(
        area.x + area.width.saturating_sub(w) / 2,
        area.y + area.height.saturating_sub(h) / 2,
        w,
        h,
    );
    let (sel, len, path) = match state.img.preview.as_ref() {
        Some(p) => (p.sel, p.images.len(), p.images.get(p.sel).cloned()),
        None => return,
    };
    let (title, info) = match path {
        Some(path) => {
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "?".to_string());
            let dims = crate::richtext::image_dimensions(&path)
                .and_then(|(w, h)| match (w, h) {
                    (Some(w), Some(h)) => Some(format!("{w}×{h}")),
                    _ => None,
                })
                .unwrap_or_else(|| "unknown size".to_string());
            (
                format!(" 🖼 {name} [{}/{}] ", sel + 1, len.max(1)),
                format!("{} · {dims}", path.display()),
            )
        }
        None => (" image ".to_string(), "no image".to_string()),
    };
    let graphics_note = match state.img.graphics {
        crate::richtext::GraphicsSupport::None => {
            "this terminal has no inline graphics: showing info only"
        }
        _ => "+/- zoom · arrows pan · [ ] cycle · q/Esc close",
    };
    let th = &state.theme;
    let body = Paragraph::new(vec![
        Line::from(Span::styled(info, Style::default().fg(th.dim))),
        Line::from(""),
        Line::from(Span::styled(graphics_note, Style::default().fg(th.dim))),
    ])
    .block(
        Block::bordered()
            .title(title)
            .border_style(Style::default().fg(th.primary)),
    );
    f.render_widget(body, box_area);
    state.img.preview_area = Some(box_area);
}

/// Cycle the preview to the next/previous transcript image (`dir` ±1).
fn cycle_preview_image(state: &mut TuiState, dir: i32) {
    if let Some(p) = state.img.preview.as_mut() {
        let n = p.images.len() as i32;
        if n > 0 {
            p.sel = (p.sel as i32 + dir).rem_euclid(n) as usize;
            p.pan_x = 0;
            p.pan_y = 0;
        }
    }
}

/// Zoom the preview, clamped to a sane range.
fn zoom_preview(state: &mut TuiState, factor: f32) {
    if let Some(p) = state.img.preview.as_mut() {
        p.zoom = (p.zoom * factor).clamp(0.25, 8.0);
    }
}

/// The ambient render context a transcript block draws into: the theme,
/// the shared image paint state, the terminal width, and the live token
/// count for tool-card tickers. Bundled so `render_block` keeps a
/// readable signature.
struct BlockRenderCtx<'a> {
    th: &'a theme::Theme,
    img: &'a mut crate::richtext::ImagePaintState,
    term_width: u16,
    live_tokens: u32,
    /// Second-speaker label: the active agent profile's name
    /// (`state.variant`, i.e. `profile().name`), or "Pantheon" when
    /// no profile is active: the pre-redesign fallback.
    agent_label: &'a str,
}

/// Active agent profile name for the transcript's second-speaker
/// label. Empty/blank variant means no named profile is active, so
/// the pre-redesign label "Pantheon" is kept, never a guess.
fn agent_label(variant: &str) -> &str {
    let v = variant.trim();
    if v.is_empty() {
        "Pantheon"
    } else {
        v
    }
}

/// Render a single transcript block as Lines. `is_last` marks the streaming
/// head: thinking blocks stay expanded while they are the live block and
/// collapse to a summary line once anything else lands after them.
/// compact elapsed for a running/finished agent row: `7s`, `1m05s`, `2h03m`
fn fmt_elapsed(ms: u64) -> String {
    let s = ms / 1000;
    if s < 60 {
        format!("{s}s")
    } else if s < 3600 {
        format!("{}m{:02}s", s / 60, s % 60)
    } else {
        format!("{}h{:02}m", s / 3600, (s % 3600) / 60)
    }
}

/// One slash command's result, rendered as a small report.
///
/// Commands print three shapes, so the renderer recognises exactly those and
/// leaves anything else as it is:
/// - a `↳` line announced by [`TuiState::announce`] is drawn first, as the
///   `└` branch under the echo, in the success colour (failure when the
///   command failed): that is what the command changed;
/// - `label: value` rows are aligned in one column with a dim label, which
///   turns `/status`, `/settings` and `/env` into something readable;
/// - a short `heading:` line becomes a bold section header;
/// - prose and indented detail rows are clipped to the width instead of
///   spilling into the next block.
///
/// Errors keep the failure colour and lose their own marker, which the
/// renderer draws once.
fn render_command_result(
    lines: &mut Vec<Line>,
    body: &[String],
    failed: bool,
    th: &theme::Theme,
    term_width: u16,
) {
    const MAX_LINES: usize = 60;
    let width = (term_width as usize).saturating_sub(4).max(20);
    // One label column for the whole block, capped so a long label cannot
    // push every value off the row.
    let label_w = body
        .iter()
        .take(MAX_LINES)
        .filter_map(|l| split_label_value(l).map(|(label, _)| label.chars().count()))
        .max()
        .unwrap_or(0)
        .min(16);
    // Announcements first: a command that changed something says what it
    // changed before it prints a report or a warning. `TuiState::announce`
    // marks the captured line, and the marker becomes the `└` branch under the
    // echo in the success colour (failure when the command failed).
    let announce_color = if failed { th.failure } else { th.success };
    for raw in body.iter().take(MAX_LINES) {
        if let Some(text) = raw.trim_start().strip_prefix(ANNOUNCE_MARK) {
            // An announce is a sentence, not a label:value row, so it wraps
            // instead of clipping: at phone widths clip_to_width cut it
            // mid-word ("saved as your defa…"). Continuation lines indent
            // to align under the text after "└ ".
            let avail = width.saturating_sub(4);
            for (i, chunk) in wrap_announce_text(text.trim(), avail)
                .into_iter()
                .enumerate()
            {
                let prefix = if i == 0 { "  └ " } else { "    " };
                lines.push(Line::from(vec![
                    Span::styled(prefix, Style::default().fg(announce_color)),
                    Span::styled(chunk, Style::default().fg(announce_color)),
                ]));
            }
        }
    }
    let mut last_blank = true; // no blank line right under the echo
    for raw in body.iter().take(MAX_LINES) {
        let text = raw.trim_end();
        // Drawn above as the announcement, not as part of the report.
        if text.trim_start().starts_with(ANNOUNCE_MARK) {
            continue;
        }
        if text.trim().is_empty() {
            if !last_blank {
                lines.push(Line::from(""));
                last_blank = true;
            }
            continue;
        }
        last_blank = false;
        let indented = raw.starts_with(' ') || raw.starts_with('\t');
        let trimmed = text.trim_start();
        if command_line_is_error(trimmed) {
            let detail = trimmed.trim_start_matches('✗').trim();
            lines.push(Line::from(vec![
                Span::styled("  ✗ ", Style::default().fg(th.failure)),
                Span::styled(
                    clip_to_width(detail, width.saturating_sub(4)),
                    Style::default().fg(th.failure),
                ),
            ]));
            continue;
        }
        if !indented {
            if let Some((label, value)) = split_label_value(text) {
                let pad = " ".repeat(label_w.saturating_sub(label.chars().count()));
                lines.push(Line::from(vec![
                    Span::styled(format!("  {label}{pad}  "), Style::default().fg(th.dim)),
                    Span::styled(
                        clip_to_width(value, width.saturating_sub(label_w + 6)),
                        Style::default().fg(th.body),
                    ),
                ]));
                continue;
            }
            if is_section_header(trimmed) {
                lines.push(Line::from(Span::styled(
                    format!("  {}", trimmed.trim_end_matches(':')),
                    Style::default().fg(th.body).add_modifier(Modifier::BOLD),
                )));
                continue;
            }
        }
        let style = if indented {
            Style::default().fg(th.dim)
        } else if failed {
            Style::default().fg(th.failure)
        } else {
            Style::default().fg(th.body)
        };
        lines.push(Line::from(Span::styled(
            format!("  {}", clip_to_width(text, width)),
            style,
        )));
    }
    if body.len() > MAX_LINES {
        lines.push(Line::from(Span::styled(
            format!("  … {} more lines", body.len() - MAX_LINES),
            Style::default().fg(th.dim),
        )));
    }
}

/// A `label: value` row a slash command printed. Only a whole-line label
/// that is short, has few words and no trailing colon counts: that keeps
/// prose such as `usage: /model <id>` out of the value column.
fn split_label_value(line: &str) -> Option<(&str, &str)> {
    if line.starts_with(' ') || line.starts_with('\t') {
        return None;
    }
    let (label, value) = line.split_once(": ")?;
    let label = label.trim();
    if label.is_empty()
        || label.ends_with(':')
        || label.chars().count() > 16
        || label.split_whitespace().count() > 3
    {
        return None;
    }
    Some((label, value.trim()))
}

/// A short line that ends in a colon is a section header (`profiles:`).
fn is_section_header(line: &str) -> bool {
    line.ends_with(':') && line.chars().count() <= 32 && line.split_whitespace().count() <= 3
}

fn command_line_is_error(line: &str) -> bool {
    line.starts_with('✗')
        || line.starts_with("error:")
        || line.starts_with("Error:")
        || line.starts_with("failed")
}

/// Word-wrap an announce sentence to `avail` columns. Unlike
/// `clip_to_width`, nothing is lost: a single word longer than the width
/// is split into width-sized pieces first, so no emitted line is over-wide.
fn wrap_announce_text(text: &str, avail: usize) -> Vec<String> {
    let avail = avail.max(1);
    let mut words: Vec<String> = Vec::new();
    for word in text.split_whitespace() {
        let mut rest = word;
        while rest.chars().map(crate::markdown::char_width).sum::<usize>() > avail {
            let mut head = String::new();
            let mut head_w = 0usize;
            let mut cut = 0usize;
            for c in rest.chars() {
                let w = crate::markdown::char_width(c);
                if head_w + w > avail {
                    break;
                }
                head.push(c);
                head_w += w;
                cut += c.len_utf8();
            }
            if cut == 0 {
                break;
            }
            words.push(head);
            rest = &rest[cut..];
        }
        if !rest.is_empty() {
            words.push(rest.to_string());
        }
    }
    let mut out: Vec<String> = Vec::new();
    let mut line = String::new();
    let mut used = 0usize;
    for word in &words {
        let w: usize = word.chars().map(crate::markdown::char_width).sum();
        if used > 0 && used + 1 + w > avail {
            out.push(std::mem::take(&mut line));
            used = 0;
        }
        if used > 0 {
            line.push(' ');
            used += 1;
        }
        line.push_str(word);
        used += w;
    }
    if !line.is_empty() || out.is_empty() {
        out.push(line);
    }
    out
}

/// Clip a line to the width with an ellipsis. Values are cut, never wrapped:
/// a wrapped value would lose its label column.
fn clip_to_width(s: &str, max: usize) -> String {
    if max == 0 || s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn render_block(
    lines: &mut Vec<Line>,
    block: &TranscriptBlock,
    is_last: bool,
    interrupted: bool,
    ctx: &mut BlockRenderCtx<'_>,
) {
    let BlockRenderCtx {
        th,
        img,
        term_width,
        live_tokens,
        agent_label,
    } = ctx;
    let (th, term_width, live_tokens, agent_label) = (*th, *term_width, *live_tokens, *agent_label);
    let img = &mut **img;
    match &block.kind {
        BlockKind::UserMessage(text) => {
            // Colored sender label, no chrome: whitespace + color are
            // the only separators.
            lines.push(Line::from(Span::styled(
                "User",
                Style::default().fg(th.primary).add_modifier(Modifier::BOLD),
            )));
            render_rich_text(lines, text, th, img, term_width);
        }
        BlockKind::AssistantMessage(text) => {
            // Label is the active agent profile's name, never a
            // hardcoded "Agent": `agent_label` is `state.variant`
            // (profile().name) at the render call site, or "Pantheon"
            // when no named profile is active.
            lines.push(Line::from(Span::styled(
                agent_label.to_owned(),
                Style::default().fg(th.primary).add_modifier(Modifier::BOLD),
            )));
            render_rich_text(lines, text, th, img, term_width);
        }
        BlockKind::BgResult {
            task_id,
            label,
            output,
            ok,
        } => {
            // Own card, never mistaken for the main agent: success is the
            // ◈ glyph in the success color, failure the × glyph in failure
            // color, both labeled with the originating /btw prompt.
            let (glyph, color, verb) = if *ok {
                ("◈", th.success, "background result")
            } else {
                (icon::FAILURE, th.failure, "background task failed")
            };
            lines.push(Line::from(Span::styled(
                format!("{glyph} {verb} · \"{label}\" · bg-{task_id}"),
                Style::default().fg(color).add_modifier(Modifier::BOLD),
            )));
            render_rich_text(lines, output, th, img, term_width);
        }
        BlockKind::Thinking {
            text,
            expanded,
            user_collapsed,
            duration,
        } => {
            // Reasoning as a collapsible `◇ Thought` row: the live
            // (streaming) block stays expanded unless the user explicitly
            // collapsed it; settled ones collapse until clicked, so old
            // reasoning never crowds out answers.
            let view = crate::transcript::ThoughtView {
                text: text.clone(),
                duration: *duration,
                expanded: *expanded || (is_last && !user_collapsed),
            };
            lines.extend(view.lines(th));
        }
        BlockKind::ToolCall {
            name,
            args,
            ok,
            call_id: _,
            started,
            duration,
            error,
            tokens,
            expanded,
            output,
        } => {
            // One renderer for shell and non-shell tools, header first so
            // click-to-toggle on the block's first line keeps working. Shell shows
            // `$ command` + output; others show args + error. The token count ticks
            // while the call runs and freezes at completion; cards completed before
            // tracking omit it. Queued reads differently from running, and a running
            // card shows live elapsed time while duration stays frozen.
            let status = match ok {
                None if interrupted => crate::transcript::ToolStatus::Interrupted,
                None if started.is_none() => crate::transcript::ToolStatus::Queued,
                None => crate::transcript::ToolStatus::Running,
                Some(true) => crate::transcript::ToolStatus::Succeeded,
                Some(false) => crate::transcript::ToolStatus::Failed,
            };
            let effective_duration = (*duration).or_else(|| started.map(|s| s.elapsed()));
            let count = match (tokens, ok) {
                (Some(t), _) => Some(statusbar::fmt_count(*t as u64)),
                (None, None) => Some(statusbar::fmt_count(live_tokens as u64)),
                (None, Some(_)) => None,
            };
            let (command, args_lines) = if name == "shell" && !output.is_empty() {
                (
                    Some(json_string_field(args, "command").unwrap_or_else(|| args.clone())),
                    Vec::new(),
                )
            } else {
                (None, args.lines().map(str::to_string).collect())
            };
            let card = crate::transcript::ToolCard {
                display_name: activity::tool_display_name(name),
                status,
                duration: effective_duration,
                tokens: count,
                expanded: *expanded,
                command,
                args: args_lines,
                output: output.clone(),
                error: error
                    .as_ref()
                    .map(|e| e.lines().map(str::to_string).collect())
                    .unwrap_or_default(),
            };
            lines.extend(card.lines(th));
        }
        BlockKind::Swarm { agents, .. } => {
            // Per-agent rows render ONLY from this block's own agent
            // list (see swarm_spawn): never from the global registry,
            // so a row cannot repeat across blocks. Header carries the
            // count; each row carries name + lifecycle.
            let n = agents.len();
            lines.push(Line::from(Span::styled(
                format!(
                    "{} Swarm · {n} agent{}",
                    icon::AGENT,
                    if n == 1 { "" } else { "s" }
                ),
                Style::default().fg(th.primary),
            )));
            for agent in agents {
                let (glyph, gstyle, word) = match agent.status {
                    activity::SubAgentStatus::Running => {
                        ("●", Style::default().fg(th.emphasis), "running")
                    }
                    activity::SubAgentStatus::Done => {
                        ("✓", Style::default().fg(th.success), "done")
                    }
                };
                let running = agent.status == activity::SubAgentStatus::Running;
                let elapsed = if running || agent.finished_ms.is_some() {
                    format!(" · {}", fmt_elapsed(agent.elapsed_ms()))
                } else {
                    String::new()
                };
                lines.push(Line::from(vec![
                    Span::raw("  "),
                    Span::styled(glyph, gstyle),
                    Span::raw(" "),
                    Span::styled(
                        format!("{}{elapsed} · {word}", agent.name),
                        Style::default().fg(if running { th.body } else { th.dim }),
                    ),
                ]));
            }
        }
        BlockKind::AgentNote { sender, kind, text } => {
            // Sender first: an agent note must never be mistaken for the main
            // agent's answer. Accent color, quieter label, then the payload.
            let label = if kind.trim().is_empty() || kind == "message" {
                format!("{} {}", icon::AGENT, sender)
            } else {
                format!("{} {} \u{00b7} {kind}", icon::AGENT, sender)
            };
            lines.push(Line::from(Span::styled(
                label,
                Style::default().fg(th.primary).add_modifier(Modifier::BOLD),
            )));
            render_rich_text(lines, text, th, img, term_width);
        }
        BlockKind::Status(text) => {
            // `× ` marks a failure the operator must act on: `add_error`
            // writes it, and it renders loud instead of as a dim aside.
            let (shown, style) = match text.strip_prefix("× ") {
                Some(rest) => (
                    format!("× {rest}"),
                    Style::default().fg(th.failure).add_modifier(Modifier::BOLD),
                ),
                None => (format!("... {text}"), Style::default().fg(th.dim)),
            };
            lines.push(Line::from(Span::styled(shown, style)));
        }
        BlockKind::Todos(items) => {
            // The inline card: same lines the sidebar's
            // todo view renders, clipped to the transcript width.
            for line in crate::todo_card::todo_card_lines(items) {
                lines.push(clip_line_spans(line, term_width as usize));
            }
        }
        BlockKind::Ui {
            ui_id,
            revision,
            document,
        } => {
            // Structured agent output: degrade to this client's
            // capabilities first, then render natively. The header names
            // the document so actions can address it.
            let caps = crate::ui_render::tui_caps();
            let degraded = pantheon_api::ui::degrade_for(document, &caps);
            lines.push(Line::from(Span::styled(
                format!("⬢ ui {ui_id}"),
                Style::default().fg(th.dim),
            )));
            for line in crate::ui_render::render_ui_node(&degraded.root, th, term_width) {
                lines.push(clip_line_spans(line, term_width as usize));
            }
            let _ = revision;
        }
        BlockKind::ProviderError {
            provider,
            model,
            kind,
            message,
            fallback,
        } => {
            // Rate limits get their own amber state: quota trouble must
            // never read as a dead provider. Everything else is red.
            let (glyph, color, head) = if kind.is_rate_limited() {
                (icon::WARN, th.warning, "rate limited")
            } else {
                (icon::FAILURE, th.failure, "provider error")
            };
            let mut head_line = format!("{glyph} {head}");
            if !provider.is_empty() || !model.is_empty() {
                head_line.push_str(&format!(" · {provider}/{model}"));
            }
            if kind.is_rate_limited() {
                if let Some(secs) = retry_after_secs_from_cause(message) {
                    head_line.push_str(&format!(" · retry in {secs}s"));
                }
            }
            lines.push(Line::from(Span::styled(
                head_line,
                Style::default().fg(color).add_modifier(Modifier::BOLD),
            )));
            if !message.is_empty() {
                lines.push(Line::from(Span::styled(
                    format!("  {kind} · {message}"),
                    Style::default().fg(th.dim),
                )));
            }
            let outcome = match fallback {
                FallbackOutcome::Engaged {
                    provider: p,
                    model: m,
                } => {
                    format!("fallback engaged → {p}/{m} (now active)")
                }
                FallbackOutcome::Exhausted => "no fallback available - chain exhausted".into(),
                FallbackOutcome::NotRetryable => "not retryable - no fallback attempted".into(),
                FallbackOutcome::Retrying {
                    attempt,
                    max_attempts,
                    wait_secs,
                } => format!("retrying {attempt}/{max_attempts} - waiting {wait_secs}s"),
                FallbackOutcome::Recovered {
                    attempt,
                    max_attempts,
                } => format!("recovered on retry {attempt}/{max_attempts}"),
            };
            lines.push(Line::from(Span::styled(
                format!("  {outcome}"),
                Style::default().fg(th.dim),
            )));
        }
        BlockKind::Diff {
            lines: diff_lines,
            expanded,
        } => {
            // Long diffs collapse behind an `(N more lines)` expander,
            // opencode-style; click the diff to toggle. Short diffs
            // render fully - nothing to collapse.
            // Diff content wraps at the transcript width instead of
            // being silently cut at the right edge: at phone widths
            // most code lines are longer than the screen. The card
            // borders (╭/╰) are clipped to the width, never wrapped,
            // so the card keeps its shape.
            const DIFF_VISIBLE_LINES: usize = 12;
            let rendered = crate::diffview::render_diff_lines(diff_lines, th);
            let hidden = rendered
                .len()
                .checked_sub(DIFF_VISIBLE_LINES)
                .filter(|&n| n > 0 && !expanded);
            // Borders clip, content wraps: a closure cannot take
            // `lines` here (its `Line` lifetime is not `'static`),
            // so the two branches share this shape inline.
            match hidden {
                Some(n) => {
                    for line in rendered.into_iter().take(DIFF_VISIBLE_LINES) {
                        if line.spans.first().is_some_and(|s| {
                            s.content.starts_with('╭') || s.content.starts_with('╰')
                        }) {
                            lines.push(clip_line_spans(line, term_width as usize));
                        } else {
                            lines.extend(wrap_line(line, term_width as usize));
                        }
                    }
                    lines.push(Line::from(Span::styled(
                        format!("  ({n} more lines)"),
                        Style::default().fg(th.dim),
                    )));
                }
                None => {
                    for line in rendered {
                        if line.spans.first().is_some_and(|s| {
                            s.content.starts_with('╭') || s.content.starts_with('╰')
                        }) {
                            lines.push(clip_line_spans(line, term_width as usize));
                        } else {
                            lines.extend(wrap_line(line, term_width as usize));
                        }
                    }
                }
            }
        }
        BlockKind::Approval {
            tool,
            sentence,
            target,
            decision,
        } => {
            // Prose-first rule: agent-proposed destructive actions are asked in
            // prose in the transcript and answered in prose in the composer. This
            // gate card is only for capability-gated tools, and it renders inline in
            // transcript flow - never as a modal over it.
            // Resolved cards collapse to a dim one-line marker; the pending card is
            // the amber surface, and the tool intent above stays calm.
            match decision {
                Some(true) => lines.push(Line::from(vec![
                    Span::styled(
                        "✓ Granted",
                        Style::default().fg(th.success).add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(format!(" · {tool}"), Style::default().fg(th.dim)),
                ])),
                Some(false) => lines.push(Line::from(vec![
                    Span::styled(
                        "✕ Denied",
                        Style::default().fg(th.failure).add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(format!(" · {tool}"), Style::default().fg(th.dim)),
                ])),
                None => {
                    // The decision itself lives in the activity strip above the
                    // composer: one surface, always visible, with its key
                    // contract drawn from the interaction. The transcript keeps
                    // a calm reference where the call happened instead of a
                    // second copy of the same prompt.
                    lines.push(Line::from(vec![Span::styled(
                        format!("⚠ Permission required · {tool}"),
                        Style::default().fg(th.warning).add_modifier(Modifier::BOLD),
                    )]));
                    for sline in sentence.lines().take(2) {
                        lines.push(Line::from(vec![
                            Span::raw("  "),
                            Span::styled(sline.to_string(), Style::default().fg(th.body)),
                        ]));
                    }
                    let target = target.trim();
                    if !target.is_empty() {
                        let room = (term_width as usize).saturating_sub(6).max(8);
                        let shown: String = target.chars().take(room).collect();
                        lines.push(Line::from(vec![
                            Span::raw("  "),
                            Span::styled(shown, Style::default().fg(th.dim)),
                        ]));
                    }
                }
            }
        }
        BlockKind::VerifyGate(findings) => {
            // Amber, inline, no box: this is a note on the answer above it,
            // not a gate the operator has to answer. The wording names the
            // missing probe so the fix is obvious.
            lines.push(Line::from(Span::styled(
                "⚠ unverified claim",
                Style::default().fg(th.warning).add_modifier(Modifier::BOLD),
            )));
            for f in findings {
                lines.push(Line::from(vec![
                    Span::styled("  “", Style::default().fg(th.warning)),
                    Span::styled(f.sentence.clone(), Style::default().fg(th.body)),
                    Span::styled("” — ", Style::default().fg(th.warning)),
                    Span::styled(f.reason.clone(), Style::default().fg(th.dim)),
                ]));
            }
            lines.push(Line::from(Span::styled(
                "  run the probe, or say plainly that it is unverified",
                Style::default().fg(th.dim),
            )));
        }
        BlockKind::Clarify {
            question,
            options,
            answered,
        } => {
            // Cyan `?`, never amber. Answered cards collapse; pending
            // ones list numbered options plus free text.
            match answered {
                Some(answer) => {
                    let short: String = answer.chars().take(72).collect();
                    lines.push(Line::from(Span::styled(
                        format!("● answered: {short}"),
                        Style::default().fg(th.dim),
                    )))
                }
                None => {
                    lines.push(Line::from(Span::styled(
                        "? Clarify",
                        Style::default().fg(th.primary).add_modifier(Modifier::BOLD),
                    )));
                    for qline in question.lines().take(6) {
                        lines.push(Line::from(Span::styled(
                            qline.to_string(),
                            Style::default().fg(th.body),
                        )));
                    }
                    for (i, opt) in options.iter().enumerate().take(9) {
                        let short: String = opt.chars().take(64).collect();
                        lines.push(Line::from(vec![
                            Span::styled("  ", Style::default().fg(th.dim)),
                            Span::styled(
                                format!("{}", i + 1),
                                Style::default().fg(th.primary).add_modifier(Modifier::BOLD),
                            ),
                            Span::styled(format!("  {short}"), Style::default().fg(th.body)),
                        ]));
                    }
                    lines.push(Line::from(""));
                    lines.push(Line::from(Span::styled(
                        "  1-9 answer · type + enter for free text · esc cancel",
                        Style::default().fg(th.dim),
                    )));
                }
            }
        }
        BlockKind::Command {
            cmd,
            lines: cmd_lines,
            failed,
        } => {
            // Every slash command echoes once, then its result renders as a
            // small report: labels in one column, section headers, prose
            // clipped to the width. `/help` keeps its two-column table.
            let echo_color = if *failed { th.failure } else { th.primary };
            lines.push(Line::from(vec![
                Span::styled("❯ ", Style::default().fg(th.dim)),
                Span::styled(
                    cmd.clone(),
                    Style::default().fg(echo_color).add_modifier(Modifier::BOLD),
                ),
            ]));
            if cmd.starts_with("/help") {
                render_help_table(lines, cmd_lines, th);
            } else {
                render_command_result(lines, cmd_lines, *failed, th, term_width);
            }
            lines.push(Line::from(""));
        }
        BlockKind::Confirm {
            label,
            sentence,
            decided,
        } => {
            // Same decision pattern as the approval card, for
            // destructive slash commands.
            match decided {
                Some(true) => lines.push(Line::from(Span::styled(
                    "● confirmed",
                    Style::default().fg(th.dim),
                ))),
                Some(false) => lines.push(Line::from(Span::styled(
                    "● dismissed",
                    Style::default().fg(th.dim),
                ))),
                None => {
                    lines.push(Line::from(Span::styled(
                        format!("⚠ {label}"),
                        Style::default().fg(th.warning).add_modifier(Modifier::BOLD),
                    )));
                    lines.push(Line::from(Span::styled(
                        sentence.clone(),
                        Style::default().fg(th.body),
                    )));
                    lines.push(Line::from(""));
                    lines.push(Line::from(vec![
                        Span::styled(
                            "[a]",
                            Style::default().fg(th.warning).add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(" Confirm   ", Style::default().fg(th.dim)),
                        Span::styled(
                            "[d]",
                            Style::default().fg(th.warning).add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(" Dismiss   ", Style::default().fg(th.dim)),
                        Span::styled("[esc]", Style::default().fg(th.dim)),
                        Span::styled(" dismiss", Style::default().fg(th.dim)),
                    ]));
                }
            }
        }
    }
}

/// Two-column rendering of `/help` output: `  /cmd args   description`
/// rows become `cmd` (cyan) + `description` (dim). Non-command lines
/// render dim as-is.
fn render_help_table(lines: &mut Vec<Line>, cmd_lines: &[String], th: &theme::Theme) {
    let dim = Style::default().fg(th.dim);
    for raw in cmd_lines {
        let t = raw.trim_start();
        if !t.starts_with('/') {
            if !t.is_empty() {
                // A line ending in `:` is a section header ("start here:",
                // "Access and safety:"); without the weight it reads as one
                // more dim line and the grouping is invisible.
                let style = if t.ends_with(':') {
                    Style::default().fg(th.primary).add_modifier(Modifier::BOLD)
                } else {
                    dim
                };
                lines.push(Line::from(Span::styled(format!("  {t}"), style)));
            }
            continue;
        }
        // Split command from description at the first run of 2+ spaces.
        let bytes = t.as_bytes();
        let mut split = t.len();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b' ' {
                let mut j = i;
                while j < bytes.len() && bytes[j] == b' ' {
                    j += 1;
                }
                if j - i >= 2 {
                    split = i;
                    break;
                }
                i = j;
            } else {
                i += 1;
            }
        }
        let (cmd_part, desc_part) = t.split_at(split);
        lines.push(Line::from(vec![
            Span::styled(format!("  {cmd_part:<22}"), Style::default().fg(th.primary)),
            Span::styled(desc_part.trim_start().to_string(), dim),
        ]));
    }
}

// The run id owning the model stream on the current worker thread.
// `spawn_turn` sets it when the thread starts; the `on_event` closure
// stamps every streaming event with it so the loop can route background
// streams away from the visible transcript.
std::thread_local! {
    static STREAM_RUN: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// Record the run id owning this worker thread's model stream. Called
/// once at the top of `spawn_turn`'s thread body.
fn set_stream_run(run_id: &str) {
    STREAM_RUN.with(|c| *c.borrow_mut() = Some(run_id.to_string()));
}

/// The run id owning this thread's model stream, if one was recorded.
fn stream_run() -> Option<String> {
    STREAM_RUN.with(|c| c.borrow().clone())
}

/// Internal event types that flow from the worker thread to the TUI loop.
// Model carries a full ModelEvent inline; boxing it would add indirection
// on a hot path (every streamed delta) for a marginal layout win.
#[allow(clippy::large_enum_variant)]
enum TuiEvent {
    /// A model streaming event. `run_id` is the stream's owner, tagged by
    /// the worker thread at send time (via `set_stream_run`), so a model
    /// event from a background tab can never land in the visible session's
    /// transcript. `None` means "no stream owner recorded" - the loop
    /// treats it as visible only when it also started on the visible run.
    Model {
        run_id: Option<String>,
        ev: pantheon_providers::model_event::ModelEvent,
    },
    Runtime(pantheon_api::events::Event),
    /// A turn finished for `run_id`. The id lets the loop tell a
    /// background-tab completion apart from the visible session's, so only
    /// the former raises a notification.
    TurnComplete {
        run_id: String,
    },
    /// A turn failed. Tagged with the owning run so a background failure
    /// badges its tab instead of clobbering the visible session.
    Error {
        run_id: String,
        msg: String,
    },
    /// The run stopped because the user interrupted it (not a failure).
    /// Tagged so an interrupt racing a tab switch lands on the right tab.
    Canceled {
        run_id: String,
    },
    /// A `/btw` background task finished on its worker thread. Carries the
    /// task id (not the run id) so the loop can update the right task even
    /// if the visible session changed since it was fired. `Ok` is the
    /// task's final answer text; `Err` is a failure or parked-on-approval
    /// note. Never touches the main turn's state.
    BgDone {
        task_id: u64,
        result: Result<String, String>,
    },
    /// A reflection pass finished on its worker thread (manual `/reflect`,
    /// automatic after N turns, or scheduled). Carries the summary and any
    /// proposals awaiting approval; the loop sets `pending_reflect` when the latter
    /// is non-empty so the card appears. `from_command` routes the summary into the
    /// originating command's result block instead of bare status lines.
    ReflectDone {
        summary: String,
        pending: Vec<pantheon_nightly::Proposal>,
        from_command: bool,
    },
    /// The background update probe found a newer release. Sets
    /// `state.update_hint` so the splash offers `pantheon update`.
    UpdateAvailable {
        tag: String,
    },
}

/// Run the session view on a real terminal.
///
/// The data dir and the resume id arrive from the caller rather than being
/// read from the process environment here, so this function has one way to be
/// called and a test can drive it with a temp dir.
pub fn run_tui_session_with(
    data_dir: std::path::PathBuf,
    resume: Option<String>,
    initial_prompt: Option<String>,
    temporary: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    use crate::config;
    use crate::config::build_model_policy;
    use std::sync::mpsc;

    let file_cfg = config::Config::load_or_report(&data_dir);
    let queue_mode = file_cfg
        .as_ref()
        .and_then(|c| c.runtime.as_ref())
        .map(|rt| rt.queue_mode)
        .unwrap_or_default();
    let model_policy = build_model_policy(file_cfg.as_ref(), None, None);

    // The header states the model this session is actually running, read before the
    // policy moves into the Session below. A hardcoded name would show a frontier model
    // a local llama session never called.
    let header_model = if model_policy.default.model.trim().is_empty() {
        "no model configured".to_string()
    } else {
        format!(
            "{}/{}",
            model_policy.default.provider, model_policy.default.model
        )
    };
    // An uncataloged model declares no window. Zero is not the same as
    // unknown, and the status line says "unknown" rather than inventing one.
    let tokens_max = pantheon_providers::catalog::model_meta(
        &model_policy.default.provider,
        &model_policy.default.model,
    )
    .context_limit
    .unwrap_or(0);
    let policy = crate::config_schema::policy_for_config(&file_cfg);
    let secrets = config::chat_secrets(file_cfg.as_ref());

    // `[memory]` in config.toml is authoritative: sync it into
    // memory-backend.toml BEFORE the session reads the selection,
    // or the sync takes effect one session late. A temporary session
    // opens no memory backend, so it must not write this file either.
    if !temporary {
        config::sync_memory_selection(&data_dir, file_cfg.as_ref());
    }
    let mut session = match if temporary {
        Session::new_temporary(data_dir.clone(), policy, model_policy, secrets)
    } else {
        Session::new(data_dir.clone(), policy, model_policy, secrets)
    } {
        Ok(s) => s,
        Err(e) => {
            eprintln!("open session: {e}");
            std::process::exit(1);
        }
    };
    // Tools screen (`[tools]` in config.toml). Absent section = every
    // group enabled, the pre-Tools-screen default.
    crate::config::apply_tool_enablement(&session, file_cfg.as_ref());

    // Run budgets from `[budget]` in config.toml (max turns, tool calls,
    // delegate depth, token cap, delegation knobs). Absent = the runtime
    // defaults; `/set` and `/tokens` retune them live for this session.
    // Shared helper with the /agui, gateway, and scheduled-run paths so
    // the tiers cannot drift apart.
    config::apply_budget_tiers(&session, file_cfg.as_ref());
    config::apply_delegation_section(&session, file_cfg.as_ref());

    // Tacit temporal awareness (`[temporal]` in config.toml). Absent
    // section = the runtime defaults (enabled, 2h gap, system timezone).
    if let Some(t) = file_cfg.as_ref().and_then(|c| c.temporal.clone()) {
        session.set_temporal_config(pantheon_api::temporal::TemporalConfig::from(&t));
    }

    // Web access (`[browser]` / `[websearch]` in config.toml). Absent
    // sections = the runtime defaults (both enabled; web_search only
    // registers when an API key resolves via the secrets broker).
    session.set_browser_config(
        file_cfg
            .as_ref()
            .and_then(|c| c.browser.clone())
            .map(|s| config::resolve_browser_section(&s))
            .unwrap_or_default(),
    );
    session.set_websearch_config(
        file_cfg
            .as_ref()
            .and_then(|c| c.websearch.clone())
            .map(|s| config::resolve_websearch_section(&s))
            .unwrap_or_default(),
    );

    // Speech-to-text (`[stt]` in config.toml) for the video fallback's
    // audio leg. Absent = frames only, noted honestly in the summary.
    session.set_stt_section(file_cfg.as_ref().and_then(|c| c.stt.clone()));

    // MCP servers (`[mcp]` in config.toml + imported declarations under
    // `<data_dir>/mcp/`). The config section is primary; declarations
    // fill in names it does not define. The launcher stays off until
    // either exists, and nothing runs before an explicit `mcp approve`.
    {
        let declarations = pantheon_migration::read_mcp_declarations(&data_dir);
        session.set_mcp_config(config::resolve_mcp_section(
            file_cfg.as_ref().and_then(|c| c.mcp.as_ref()),
            &declarations,
        ));
    }

    // Attach the configured agent profile, if the config declares any. A
    // config with no `[agents]` table is not an error: those runs stay
    // anonymous, exactly as before profiles existed. A *named* agent that
    // does not resolve is a hard error, because silently running as the
    // default agent would attribute the conversation to the wrong identity.
    match file_cfg
        .as_ref()
        .and_then(|c| c.resolve_profile(None).ok().flatten().map(|eff| (c, eff)))
    {
        Some((cfg, effective)) => {
            match cfg
                .profile_registry()
                .map_err(pantheon_runtime::profile_err)
                .and_then(|reg| {
                    let caps = swarm_caps_for(cfg, &effective);
                    pantheon_runtime::AgentRuntime::with_caps(
                        session.supervisor.clone(),
                        reg,
                        effective,
                        data_dir,
                        caps,
                    )
                }) {
                Ok(agent) => {
                    if let Err(e) = session.with_agent(agent) {
                        eprintln!("attach agent: {e}");
                        std::process::exit(1);
                    }
                }
                Err(e) => {
                    eprintln!("pantheon: agent profile: {}", e.cause);
                    eprintln!("pantheon: fix: {}", e.remediation);
                    std::process::exit(2);
                }
            }
        }
        None => {
            if let Some(cfg) = file_cfg.as_ref() {
                if let Some(named) = cfg.agent.as_deref() {
                    eprintln!("pantheon: agent {named:?} is not declared in config");
                    eprintln!("pantheon: fix: add [agents.{named}] to config.toml");
                    std::process::exit(2);
                }
            }
        }
    }

    let (tx, rx) = mpsc::channel::<TuiEvent>();
    let running = Arc::new(AtomicBool::new(true));

    {
        let r = running.clone();
        ctrlc::set_handler(move || {
            r.store(false, Ordering::SeqCst);
        })
        .ok();
    }

    session.on_event = Some(Box::new({
        let tx = tx.clone();
        move |ev| {
            // Stamp the owning run at send time: model events can only
            // belong to the visible session when the stream does.
            let _ = tx.send(TuiEvent::Model {
                run_id: stream_run(),
                ev,
            });
        }
    }));

    // Runtime events (tool lifecycle, approvals, progress) flow through the
    // supervisor observer into the same channel. The guard is kept alive
    // until the TUI exits by leaking it - the process is shutting down anyway.
    let obs_tx = tx.clone();
    let _observer_guard = session.supervisor.register_observer(Arc::new(move |ev| {
        let _ = obs_tx.send(TuiEvent::Runtime(ev.clone()));
    }));

    let session = Arc::new(session);

    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen, EnableMouseCapture)?;
    let mut terminal = ratatui::Terminal::new(ratatui::backend::CrosstermBackend::new(stdout))?;

    let mut state = TuiState::new(pantheon_runtime::new_run_id(), header_model, tokens_max);
    state.temporary = temporary;
    if temporary {
        state.add_status("temporary chat: nothing will be saved".into());
    }
    state.queue_mode = queue_mode;

    // Initialise the permission mode from config, not the Ask default:
    // TuiState::new starts at Ask, and the first Tab/BackTab push into
    // the runtime session overwrote any configured mode - so a
    // configured AllowAll silently became Smart after one BackTab, and
    // the TUI never honoured the config at all before that. Invalid
    // values fall back to Ask (the conservative default).
    if let Some(mode) = file_cfg
        .as_ref()
        .and_then(|c| c.permission_mode.as_deref())
        .and_then(PermissionMode::parse)
    {
        state.permission_mode = mode;
        session.set_permission_mode(mode);
    }

    // Restore the saved theme before the first frame: load_theme_name
    // falls back to the default on missing config or unknown names.
    let saved_theme = theme::load_theme_name(&crate::terminal::data_dir());
    state.set_theme(&saved_theme);
    // The single context-warning threshold, from `[tui]
    // context_warn_pct` (80 by default): the composer row and the
    // sidebar meter both read it off the state.
    state.context_warn_pct = resolve_context_warn_pct(file_cfg.as_ref());
    // Prime the git segment so the first frame already shows it.
    state.refresh_git();

    // Status line / splash metadata: agent variant, reasoning effort, MCP
    // servers, and installed-skill ("plugin") count. Read once here;
    // `/mcp` and `/reasoning` refresh their own slices live.
    state.variant = file_cfg
        .as_ref()
        .and_then(|c| c.resolve_profile(None).ok().flatten())
        .map(|eff| eff.name)
        .unwrap_or_default();
    state.effort = Some(session.reasoning().as_str().to_string());
    refresh_mcp_segment(&mut state, &session);
    {
        let extra_roots: Vec<std::path::PathBuf> = std::env::var("PANTHEON_SKILLS_DIR")
            .map(|v| {
                v.split(':')
                    .filter(|s| !s.is_empty())
                    .map(std::path::PathBuf::from)
                    .collect()
            })
            .unwrap_or_default();
        let project_root =
            std::env::current_dir().unwrap_or_else(|_| session.supervisor.data_dir().to_path_buf());
        state.plugin_count = pantheon_exec::skills::discover_skills_enabled(
            session.supervisor.data_dir(),
            &project_root,
            &extra_roots,
        )
        .len();
    }
    // Background update probe: sets `update_hint` when a newer release
    // exists, so the splash can offer `/update`. Silent on failure.
    {
        let txu = tx.clone();
        std::thread::spawn(move || {
            if let Some(tag) = crate::update::check_for_update() {
                let _ = txu.send(TuiEvent::UpdateAvailable { tag });
            }
        });
    }

    // A resume id means the caller already validated the run exists, so the
    // session opens onto it. Otherwise this is a new run.
    let is_resume = resume.is_some();
    let run_id = resume.unwrap_or_else(pantheon_runtime::new_run_id);
    if let Err(e) = session.supervisor.start_run(&run_id) {
        // The TUI is not up yet, so this goes straight to stderr and the
        // process exits: running on a supervisor that cannot open the run
        // would take turns against a broken session.
        eprintln!("pantheon: cannot start run: {e}");
        std::process::exit(1);
    }
    // The send path resolves state.session_id at send time, so it must
    // start as the run the loop opens on - not the throwaway id new() made.
    if is_resume {
        // Reuse the reconstruction path as /sessions and tab switching so a
        // CLI resume immediately shows the saved conversation.
        switch_to_run(&mut state, &session, &run_id, "resumed");
    } else {
        state.session_id = run_id.clone();
        // The opening run is the last tab; the conversations that were open
        // when the app last exited are restored ahead of it.
        seed_open_tabs(&mut state, &session);
        hydrate_decisions(&mut state, &session, &run_id);
    }
    refresh_tabs(&mut state, &session);

    // `pantheon -r <id> "message"` submits a continuation as soon as the
    // resumed transcript is ready. The normal TUI path remains unchanged.
    if let Some(prompt) = initial_prompt.filter(|s| !s.trim().is_empty()) {
        if state.pending_approval.is_some() || state.pending_clarify.is_some() {
            // A parked run needs its approval/answer before another turn can
            // start. Keep the requested message ready in the composer.
            state.set_composer_text(prompt);
            state.add_status(
                "resolve the pending request, then press Enter to send your message".into(),
            );
        } else {
            start_turn(&mut state, &session, &tx, prompt);
        }
    }

    let result = tui_loop(
        &mut terminal,
        &mut state,
        session.clone(),
        &tx,
        &rx,
        &running,
    );

    disable_raw_mode()?;
    let mut stdout = io::stdout();
    // Remove any painted thumbnails/preview before leaving the alternate
    // screen; some terminals persist Kitty images otherwise.
    let _ = state.img.clear_painted();
    execute!(stdout, LeaveAlternateScreen, DisableMouseCapture)?;
    if state.restart_temporary {
        // Exec skips `Drop for Session`, so the queued `on_session_end` hook
        // would never fire. Drain the queue with a short budget; the full
        // drop path still uses 30s.
        let _ = session
            .hook_dispatcher
            .drain(std::time::Duration::from_millis(500));
        let exe = std::env::current_exe()?;
        let mut cmd = std::process::Command::new(exe);
        cmd.arg("--temporary");
        // `--profile` is a process-lifetime override. Without this, `/temp`
        // silently switches to the config-default agent.
        if let Some(name) = pantheon_api::config::profile_override() {
            cmd.arg("--profile").arg(name);
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            return Err(cmd.exec().into());
        }
        #[cfg(not(unix))]
        {
            let status = cmd.spawn()?.wait()?;
            if !status.success() {
                return Err(std::io::Error::other(format!(
                    "temporary relaunch exited with {status}"
                ))
                .into());
            }
            return Ok(());
        }
    }
    if result.is_ok() {
        let summary = match session.supervisor.replay(&state.session_id) {
            Ok(entries) => {
                crate::session_summary::SessionSummary::from_state_with_entries(&state, &entries)
            }
            Err(_) => crate::session_summary::SessionSummary::from_state(&state),
        };
        print!("{}", summary.to_plain_text());
    }
    result
}

/// The run id the next turn sends to: the currently selected session.
/// Kept as a helper (not inlined) so tests pin the resolution point:
/// history-resume, /resume and /new all write `state.session_id`, and the
/// send path must follow the selection, never the run the loop opened on.
fn resolve_send_run_id(state: &TuiState) -> &str {
    &state.session_id
}

/// Spawn the worker thread for one agent turn. The run id arrives resolved
/// at send time from the caller; it is never captured from loop state, so
/// a mid-turn /resume, /new, or history-resume cannot address the turn at a
/// stale run.
fn spawn_turn(
    tx: &std::sync::mpsc::Sender<TuiEvent>,
    session: &Arc<Session>,
    run_id: &str,
    msg: &str,
) {
    let tx2 = tx.clone();
    let run_id_owned = run_id.to_string();
    let msg_owned = msg.to_string();
    let session_owned = session.clone();
    std::thread::spawn(move || {
        // Tag this thread's model stream with the owning run before any
        // event can flow: the `on_event` closure stamps every streaming
        // event with it so the loop can route background streams away
        // from the visible transcript.
        set_stream_run(&run_id_owned);
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            session_owned.chat(&run_id_owned, &msg_owned)
        }));
        match outcome {
            Err(_) => {
                let _ = tx2.send(TuiEvent::Error {
                    run_id: run_id_owned.clone(),
                    msg: "turn worker panicked (see process logs); state reset to ready"
                        .to_string(),
                });
            }
            Ok(Err(e)) => {
                let _ = tx2.send(TuiEvent::Error {
                    run_id: run_id_owned.clone(),
                    msg: e.to_string(),
                });
            }
            Ok(Ok(outcome)) => match outcome {
                pantheon_agent::LoopOutcome::AwaitingApproval { .. } => {
                    // The ApprovalRequested runtime event (via the observer)
                    // carries scope; the worker just marks the turn parked.
                    let _ = tx2.send(TuiEvent::TurnComplete {
                        run_id: run_id_owned.clone(),
                    });
                }
                pantheon_agent::LoopOutcome::Canceled { .. } => {
                    let _ = tx2.send(TuiEvent::Canceled {
                        run_id: run_id_owned.clone(),
                    });
                }
                _ => {
                    let _ = tx2.send(TuiEvent::TurnComplete {
                        run_id: run_id_owned.clone(),
                    });
                }
            },
        }
    });
}

/// Start an agent turn for `msg`, or queue it when one is already running.
/// Returns true when a turn was started. The run id resolves from the
/// currently selected session at send time.
fn start_turn(
    state: &mut TuiState,
    session: &Arc<Session>,
    tx: &std::sync::mpsc::Sender<TuiEvent>,
    msg: String,
) -> bool {
    // An active /goal caps how many turns may pursue it. Background
    // tasks (/btw) and resumes bypass start_turn, so they never consume
    // the goal's iterations.
    let refusal = state.goal_refusal();
    if let Some(refusal) = refusal {
        state.add_status(refusal);
        return false;
    }
    // Depth directives (opt-in): say so when this turn runs hotter than the
    // session's level, so extra effort is never a silent spend. Mirrors the
    // runtime's rule - never downgrade, and never escalate an `Off` session.
    if session.depth_directives() && session.reasoning() != pantheon_api::model::ReasoningLevel::Off
    {
        if let Some(want) = pantheon_api::depth::directive(&msg) {
            if want.rank() > session.reasoning().rank() {
                state.add_status(format!(
                    "depth directive: reasoning {} for this turn",
                    want.as_str()
                ));
            }
        }
    }
    if !state.begin_turn(msg.clone()) {
        return false;
    }
    state.consume_goal_iteration();
    session.reset_cancel();
    let run_id = resolve_send_run_id(state).to_string();
    // Clear the durable cancel flag, not just the in-process token:
    // double-Esc sets both (cancel_run_intent writes the ledger flag),
    // and reopen_run only fires for terminal runs, so a running run
    // would otherwise stay canceled for every later turn.
    let _ = session.supervisor.clear_cancel_intent(&run_id);
    state.active_run = Some(run_id.clone());
    spawn_turn(tx, session, &run_id, &msg);
    true
}

/// Worker thread for one `/btw` background task. Mirrors `spawn_turn`
/// but drives the turn with the task's own cancel token, so neither the
/// main turn's Esc nor the task can cancel the other. Completion (or
/// failure) returns as `TuiEvent::BgDone` keyed by task id.
fn spawn_bg_task(
    tx: &std::sync::mpsc::Sender<TuiEvent>,
    session: &Arc<Session>,
    task: &bg::BgTask,
    prompt: &str,
) {
    let tx2 = tx.clone();
    let session_owned = session.clone();
    let run_id = task.run_id.clone();
    let task_id = task.id;
    let prompt_owned = prompt.to_string();
    let cancel = task.cancel.clone();
    let turn_id = pantheon_runtime::new_turn_id();
    std::thread::spawn(move || {
        // Tag the stream: bg-task model events belong to the task's run,
        // never to the visible transcript.
        set_stream_run(&run_id);
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            session_owned.chat_turn_with_cancel(&run_id, &turn_id, &prompt_owned, &cancel)
        }));
        let outcome = match outcome {
            Err(_) => {
                let _ = tx2.send(TuiEvent::BgDone {
                    task_id,
                    result: Err("background task worker panicked (see process logs)".to_string()),
                });
                return;
            }
            Ok(outcome) => outcome,
        };
        let result = match outcome {
            Ok(pantheon_agent::LoopOutcome::Answered { text, .. }) => Ok(text),
            Ok(pantheon_agent::LoopOutcome::Delegated { agent }) => Ok(format!(
                "sub-agent {agent} completed; full transcript in run {run_id}"
            )),
            Ok(pantheon_agent::LoopOutcome::AwaitingApproval { scope, .. }) => Err(format!(
                "parked on approval '{scope}'; grant with \
                 `pantheon run --taskID {run_id} --grant '{scope}'`"
            )),
            Ok(pantheon_agent::LoopOutcome::AwaitingInput { question, .. }) => Err(format!(
                "parked on user input: '{question}'; answer with \
                 `pantheon run --taskID {run_id} --input '<answer>'`"
            )),
            Ok(pantheon_agent::LoopOutcome::AwaitingUiAction { ui_id, .. }) => Err(format!(
                "parked on a UI decision for '{ui_id}' on run {run_id}; decide it from the session UI"
            )),
            Ok(pantheon_agent::LoopOutcome::Canceled { .. }) => Err("canceled".to_string()),
            Ok(pantheon_agent::LoopOutcome::Denied { capability }) => {
                Err(format!("capability denied: {capability:?}"))
            }
            Ok(pantheon_agent::LoopOutcome::BudgetExhausted { cap }) => {
                Err(format!("budget exhausted: {cap}"))
            }
            Err(e) => Err(e.to_string()),
        };
        let _ = tx2.send(TuiEvent::BgDone { task_id, result });
    });
}

/// Fire a background task (`/btw <prompt>`) without touching the running
/// turn: the task gets its own run id, its own cancel token, and a worker
/// thread. The main turn's `active_run`, cancel token, queued message, and
/// transcript are never disturbed - only a labeled result block lands when
/// the task finishes.
fn do_btw(
    state: &mut TuiState,
    session: &Arc<Session>,
    tx: &std::sync::mpsc::Sender<TuiEvent>,
    prompt: &str,
) {
    if prompt.is_empty() {
        state.add_status("usage: /btw <prompt> - run a task in the background".into());
        return;
    }
    if !bg::can_spawn(&state.bg_tasks) {
        state.add_status(format!(
            "background task cap reached ({} active) - wait for one to finish; see /bg",
            bg::active_count(&state.bg_tasks)
        ));
        return;
    }
    let run_id = pantheon_runtime::new_run_id();
    if let Err(e) = session.supervisor.start_run(&run_id) {
        state.add_status(format!("background task: cannot start run: {e}"));
        return;
    }
    // Provenance: the ledger records which run spawned this one, mirroring
    // the fork marker convention (`forked from <src> at turn <n>`).
    if let Err(e) = session
        .supervisor
        .emit(pantheon_api::events::Event::RunProgress {
            run_id: run_id.clone(),
            detail: format!("spawned via /btw from {}", state.session_id),
        })
    {
        state.add_status(format!("background task: cannot record provenance: {e}"));
        return;
    }
    state.bg_seq += 1;
    let mut task = bg::BgTask::new(
        state.bg_seq,
        prompt,
        run_id.clone(),
        state.session_id.clone(),
    );
    task.mark_running();
    state.add_status(format!(
        "background task bg-{} started: {}",
        task.id, task.label
    ));
    spawn_bg_task(tx, session, &task, prompt);
    state.bg_tasks.push(task);
}

/// `/goal [text]` - set or show the session's objective. Each agent turn
/// started while a goal is active consumes one iteration; at the cap the
/// TUI refuses new turns until `/goal iterations N` raises it or
/// `/goal clear` drops it. The text is mirrored into the runtime session
/// so the model keeps pursuing it across turns.
/// met-count for status lines, 0 when there is no goal
fn goal_met_count(state: &TuiState) -> usize {
    state
        .goal
        .as_ref()
        .map(|g| g.criteria.iter().filter(|c| c.met()).count())
        .unwrap_or(0)
}

/// one readable line per criterion, with its probe and evidence
fn goal_criteria_summary(criteria: &[pantheon_api::goal::GoalCriterion]) -> String {
    let met = criteria.iter().filter(|c| c.met()).count();
    let mut out = format!("goal criteria ({met}/{} met):", criteria.len());
    for (i, c) in criteria.iter().enumerate() {
        let mark = if c.met() { "x" } else { " " };
        out.push_str(&format!(
            "\n  {}. [{mark}] {}  (probe: {})",
            i + 1,
            c.claim,
            c.probe
        ));
        if let Some(ev) = &c.evidence {
            out.push_str(&format!("  -> {ev}"));
        }
    }
    out
}

/// `/goal criteria ...`: add / met / reopen / clear, or list. Every mutation
/// goes through the runtime session first, then mirrors back into the TUI, so
/// the prompt the next turn sees and the panel the operator reads can't drift.
fn do_goal_criteria(state: &mut TuiState, session: &Arc<Session>, rest: &str) {
    let (verb, arg) = match rest.split_once(char::is_whitespace) {
        Some((v, a)) => (v, a.trim()),
        None => (rest, ""),
    };
    if state.goal.is_none() {
        state.add_status("no active goal - /goal <text> first".into());
        return;
    }
    match verb {
        "" => match session.goal() {
            Some(g) if !g.criteria.is_empty() => state.add_status(goal_criteria_summary(&g.criteria)),
            _ => state.add_status(
                "criteria: none - /goal criteria add <claim> | <probe>".into(),
            ),
        },
        "add" => match pantheon_api::goal::parse_criterion(arg) {
            Ok(c) => match session.add_goal_criterion(&c.claim, &c.probe) {
                Ok(n) => {
                    sync_goal_criteria(state, session);
                    state.add_status(format!("criterion {n} added: {} (probe: {})", c.claim, c.probe));
                }
                Err(e) => state.add_status(format!("/goal criteria add: {}", e.cause)),
            },
            Err(usage) => state.add_status(usage),
        },
        "met" => {
            let (idx, evidence) = match arg.split_once(char::is_whitespace) {
                Some((i, e)) => (i, e.trim()),
                None => (arg, ""),
            };
            let Ok(idx) = idx.parse::<usize>() else {
                state.add_status(
                    "usage: /goal criteria met <n> <evidence - what the probe returned>".into(),
                );
                return;
            };
            if evidence.is_empty() {
                state.add_status(
                    "a criterion is met only with evidence: /goal criteria met <n> <what the probe returned>"
                        .into(),
                );
                return;
            }
            match session.mark_goal_criterion(idx, evidence) {
                Ok(()) => {
                    sync_goal_criteria(state, session);
                    let met = goal_met_count(state);
                    state.add_status(format!(
                        "criterion {idx} met with evidence; {met}/{} met",
                        state
                            .goal
                            .as_ref()
                            .map(|g| g.criteria.len())
                            .unwrap_or(0)
                    ));
                }
                Err(e) => state.add_status(format!("/goal criteria met: {}", e.cause)),
            }
        }
        "reopen" | "unset" => match arg.parse::<usize>() {
            Ok(idx) => match session.unmark_goal_criterion(idx) {
                Ok(()) => {
                    sync_goal_criteria(state, session);
                    state.add_status(format!("criterion {idx} reopened (evidence removed)"));
                }
                Err(e) => state.add_status(format!("/goal criteria reopen: {}", e.cause)),
            },
            Err(_) => state.add_status("usage: /goal criteria reopen <n>".into()),
        },
        "clear" => {
            session.clear_goal_criteria();
            sync_goal_criteria(state, session);
            state.add_status("goal criteria cleared".into());
        }
        other => state.add_status(format!(
            "usage: /goal criteria [add <claim> | <probe> | met <n> <evidence> | reopen <n> | clear] (got {other:?})"
        )),
    }
}

/// mirror the runtime goal's criteria into the TUI's active goal
fn sync_goal_criteria(state: &mut TuiState, session: &Arc<Session>) {
    let criteria = session.goal().map(|g| g.criteria).unwrap_or_default();
    if let Some(g) = state.goal.as_mut() {
        g.criteria = criteria;
    }
}

/// `/recurrences`: the failure classes the ledger has grouped, newest first,
/// with counts and whether a class came back after being called fixed.
fn do_recurrences(state: &mut TuiState, cmd: &str) {
    let path = crate::terminal::data_dir().join(recurrence::FILE);
    do_recurrences_at(state, &path, cmd);
}

/// `/recurrences` against an explicit ledger path, so tests never touch the
/// live data dir.
fn do_recurrences_at(state: &mut TuiState, path: &std::path::Path, cmd: &str) {
    let arg = cmd.strip_prefix("/recurrences").unwrap_or("").trim();
    if let Some(class) = arg.strip_prefix("fixed") {
        let class = class.trim();
        if class.is_empty() {
            state.add_status("usage: /recurrences fixed <class>  (class from /recurrences)".into());
            return;
        }
        if recurrence::mark_fixed(path, class) {
            state.add_status(format!(
                "marked {class} fixed; a later occurrence reopens it"
            ));
        } else {
            state.add_status(format!(
                "no recorded class {class} - run /recurrences to see the list"
            ));
        }
        return;
    }
    if !arg.is_empty() {
        state.add_status("usage: /recurrences [fixed <class>]".into());
        return;
    }
    let rows = recurrence::aggregate(&recurrence::load(path));
    if rows.is_empty() {
        state.add_status(
            "no failures recorded yet - gate findings and failed tool calls fill this ledger"
                .into(),
        );
        return;
    }
    let total: usize = rows.iter().map(|r| r.hits).sum();
    state.add_status(format!(
        "recurrence ledger: {total} occurrence{} across {} class{}",
        if total == 1 { "" } else { "s" },
        rows.len(),
        if rows.len() == 1 { "" } else { "es" }
    ));
    for r in &rows {
        let state_word = if r.reopened {
            "REOPENED"
        } else if r.fixed_ms.is_some() {
            "fixed"
        } else {
            "open"
        };
        state.add_status(format!(
            "  {:>2}x {:<30} {:<8} last {}",
            r.hits,
            r.class,
            state_word,
            fmt_age(r.last_ms)
        ));
        state.add_status(format!(
            "      {} - first seen {}",
            r.label,
            fmt_age(r.first_ms)
        ));
    }
}

fn do_goal(state: &mut TuiState, session: &Arc<Session>, cmd: &str) {
    let arg = cmd.strip_prefix("/goal").map(str::trim).unwrap_or("");
    if arg.is_empty() {
        match state.goal.clone() {
            Some(g) => {
                state.add_status(format!("goal: {}", g.text));
                state.add_status(format!(
                    "iterations: {}/{}",
                    g.iterations_used, g.max_iterations
                ));
                if g.criteria.is_empty() {
                    state
                        .add_status("criteria: none - /goal criteria add <claim> | <probe>".into());
                } else {
                    state.add_status(goal_criteria_summary(&g.criteria));
                }
            }
            None => state.add_status("no active goal - /goal <text> to set one".into()),
        }
        return;
    }
    if arg == "clear" {
        state.goal = None;
        session.set_goal(None);
        state.announce("Cleared the goal".into());
        return;
    }
    // `/goal criteria ...` edits the ideal-state criteria. Kept separate
    // from goal text so the criteria always belong to the objective above
    // them; `/goal criteria` alone lists them.
    if arg == "criteria" || arg.starts_with("criteria ") {
        do_goal_criteria(
            state,
            session,
            arg.strip_prefix("criteria").unwrap_or("").trim(),
        );
        return;
    }
    // `/goal iterations <n>` adjusts the cap; anything else - even text
    // starting with "iterations" - is goal text.
    if let Some(rest) = arg
        .strip_prefix("iterations")
        .map(str::trim)
        .filter(|r| !r.is_empty() && r.chars().all(|c| c.is_ascii_digit()))
    {
        match rest.parse::<u32>() {
            Ok(n) if n > 0 => match state.goal.as_mut() {
                Some(g) => {
                    g.max_iterations = n;
                    state.add_status(format!("goal iteration limit: {n}"));
                }
                None => state.add_status("no active goal - /goal <text> first".into()),
            },
            _ => state.add_status("usage: /goal iterations <n> (n >= 1)".into()),
        }
        return;
    }
    let max_iterations = crate::config::Config::load_or_report(&crate::terminal::data_dir())
        .map(|c| c.goal_iterations())
        .unwrap_or(10);
    let text = arg.to_string();
    session.set_goal(Some(text.clone()));
    state.goal = Some(ActiveGoal {
        text: text.clone(),
        iterations_used: 0,
        max_iterations,
        criteria: Vec::new(),
    });
    state.announce(format!(
        "Set the goal ({max_iterations} iterations): {text}"
    ));
}

/// `/todos` - inspect the session's todo list. Read-only: the agent
/// maintains the list through the `todo` tool (the runtime persists
/// each replacement to the run's ledger); this is the operator's
/// window into it, using the same glyphs as the transcript card.
fn show_todos(state: &mut TuiState, session: &Arc<Session>) {
    use pantheon_api::todo::TodoStatus;
    let items = session.todo_list();
    if items.is_empty() {
        state.add_status("no todos - the agent plans multi-step work with the `todo` tool".into());
        return;
    }
    let remaining = items
        .iter()
        .filter(|i| i.status != TodoStatus::Completed)
        .count();
    state.add_status(format!("working on {remaining} to-dos:"));
    for item in &items {
        let glyph = match item.status {
            TodoStatus::Completed => "☒",
            TodoStatus::InProgress => "⊞",
            TodoStatus::Pending => "☐",
        };
        state.add_status(format!("  {glyph} {}", item.content));
    }
}

/// Status line for a live output cap that exceeds a model's known
/// maximum, or `None` when the cap fits. The chain clamps either way,
/// so every site that can leave a too-large cap in place (`/tokens`
/// at set time, `/model` at switch time) must surface this instead of
/// silently sending the lower value on the next turn.
fn clamp_status(requested: u32, cap: u32) -> Option<String> {
    if requested > cap {
        Some(format!(
            "max tokens: {requested} (clamped to the model's {cap} maximum)"
        ))
    } else {
        None
    }
}

#[cfg(test)]
mod clamp_status_tests {
    use super::clamp_status;

    #[test]
    fn clamp_status_reports_only_an_over_cap_value() {
        assert_eq!(
            clamp_status(20_000, 8_192),
            Some("max tokens: 20000 (clamped to the model's 8192 maximum)".to_string())
        );
        assert_eq!(clamp_status(8_192, 8_192), None);
        assert_eq!(clamp_status(1_000, 8_192), None);
    }
}

/// `/tokens [n|off]` - show or set the per-request output cap: the most
/// tokens the model may emit in one response. Strictly optional: the
/// default is uncapped (`None`), Pantheon never requires it, and
/// `[budget] max_tokens` only sets the session default. The winner is
/// clamped to the session model's known maximum output.
fn do_tokens(state: &mut TuiState, session: &Arc<Session>, cmd: &str) {
    let arg = cmd.strip_prefix("/tokens").map(str::trim).unwrap_or("");
    let mut budget = session.budget_snapshot();
    if arg.is_empty() {
        match budget.max_tokens {
            Some(n) => state.add_status(format!("max tokens: {n}")),
            None => state.add_status("max tokens: uncapped".into()),
        }
        return;
    }
    if matches!(arg, "off" | "clear" | "none" | "uncapped") {
        budget.max_tokens = None;
        session.set_budget(budget);
        state.add_status("max tokens: uncapped".into());
        return;
    }
    match arg.parse::<u32>() {
        Ok(n) if n > 0 => {
            budget.max_tokens = Some(n);
            session.set_budget(budget);
            // The chain clamps the override to the model's known
            // maximum; say so here instead of letting `/tokens 20000`
            // on an 8192-cap model silently send 8192.
            let (p, m) = session.default_model();
            match pantheon_providers::catalog::model_meta(&p, &m).max_output_tokens {
                Some(cap) => {
                    state.add_status(
                        clamp_status(n, cap).unwrap_or_else(|| format!("max tokens: {n}")),
                    );
                }
                None => state.add_status(format!("max tokens: {n}")),
            }
        }
        _ => state.add_status("usage: /tokens [n | off]".into()),
    }
}

/// `/set [key value]` - show or retune the session's run budget live.
/// Session-scoped: config.toml `[budget]` holds the defaults, `/set`
/// changes this session only and the next turn picks it up.
fn do_set(state: &mut TuiState, session: &Arc<Session>, cmd: &str) {
    let arg = cmd.strip_prefix("/set").map(str::trim).unwrap_or("");
    let mut budget = session.budget_snapshot();
    if arg.is_empty() {
        state.add_status("session budget:".into());
        state.add_status(format!("  max_turns = {}", budget.max_turns));
        state.add_status(format!("  max_tool_calls = {}", budget.max_tool_calls));
        state.add_status(format!(
            "  max_delegate_depth = {}",
            budget.max_delegate_depth
        ));
        state.add_status(format!(
            "  max_tokens = {}",
            budget
                .max_tokens
                .map(|n| n.to_string())
                .unwrap_or_else(|| "uncapped".into())
        ));
        state.add_status(
            "usage: /set <key> <value> - this session only; [budget] in config.toml holds the defaults"
                .into(),
        );
        state.add_status(
            "channel tokens are not /set keys - use /secrets (masked entry) for PANTHEON_TELEGRAM_BOT_TOKEN or PANTHEON_DISCORD_TOKEN"
                .into(),
        );
        return;
    }
    let (key, val) = match arg.split_once(char::is_whitespace) {
        Some((k, v)) => (k.to_lowercase(), v.trim().to_string()),
        None => {
            // `/set max_turns` is a missing value, not an unknown key;
            // say which one it is.
            let known = matches!(
                arg.to_lowercase().as_str(),
                "max_turns"
                    | "turns"
                    | "max_tool_calls"
                    | "tool_calls"
                    | "max_delegate_depth"
                    | "delegate_depth"
                    | "depth"
                    | "max_tokens"
                    | "tokens"
                    | "pantheon_telegram_bot_token"
                    | "pantheon_discord_token"
                    | "pantheon_discord_bot_token"
            );
            if known {
                // A token key with no value is still a token, not a number:
                // point at /secrets rather than demanding a value here.
                if matches!(
                    arg.to_lowercase().as_str(),
                    "pantheon_telegram_bot_token"
                        | "pantheon_discord_token"
                        | "pantheon_discord_bot_token"
                ) {
                    let name = if arg.eq_ignore_ascii_case("pantheon_telegram_bot_token") {
                        pantheon_secrets::TELEGRAM_TOKEN_NAME
                    } else {
                        pantheon_secrets::DISCORD_TOKEN_NAME
                    };
                    state.add_status(format!(
                        "/set does not take channel tokens - use /secrets: name {name}, scope bot_token, then type the token (masked)."
                    ));
                } else {
                    state.add_status(format!("usage: /set {arg} <number> - value missing"));
                }
            } else {
                state.add_status(format!(
                    "unknown key: {arg} (max_turns, max_tool_calls, max_delegate_depth, max_tokens)"
                ));
            }
            return;
        }
    };
    // Channel tokens are not numbers and /set does not store secrets: a
    // Telegram token can never pass the <number> check below, and a second
    // secret store in /set would split the one /secrets already owns.
    // Point at the masked entry form instead, with the exact steps.
    if matches!(
        key.as_str(),
        "pantheon_telegram_bot_token" | "pantheon_discord_token" | "pantheon_discord_bot_token"
    ) {
        let name = if key == "pantheon_telegram_bot_token" {
            pantheon_secrets::TELEGRAM_TOKEN_NAME
        } else {
            pantheon_secrets::DISCORD_TOKEN_NAME
        };
        state.add_status(format!(
            "/set does not take channel tokens - use /secrets: name {name}, scope bot_token, then type the token (masked). /send picks it up once it is saved."
        ));
        return;
    }
    let n: u32 = match val.parse() {
        Ok(n) => n,
        Err(_) => {
            state.add_status(format!("usage: /set {key} <number>"));
            return;
        }
    };
    // max_tokens accepts 0 = uncapped; the loop bounds require >= 1.
    let label = match key.as_str() {
        "max_turns" | "turns" => {
            if n == 0 {
                state.add_status("max_turns must be >= 1".into());
                return;
            }
            budget.max_turns = n;
            "max_turns"
        }
        "max_tool_calls" | "tool_calls" => {
            if n == 0 {
                state.add_status("max_tool_calls must be >= 1".into());
                return;
            }
            budget.max_tool_calls = n;
            "max_tool_calls"
        }
        "max_delegate_depth" | "delegate_depth" | "depth" => {
            if n == 0 {
                state.add_status("max_delegate_depth must be >= 1".into());
                return;
            }
            budget.max_delegate_depth = n;
            "max_delegate_depth"
        }
        "max_tokens" | "tokens" => {
            budget.max_tokens = if n == 0 { None } else { Some(n) };
            "max_tokens"
        }
        _ => {
            state.add_status(format!(
                "unknown key: {key} (max_turns, max_tool_calls, max_delegate_depth, max_tokens)"
            ));
            return;
        }
    };
    session.set_budget(budget);
    let shown = if label == "max_tokens" && n == 0 {
        "uncapped".to_string()
    } else {
        n.to_string()
    };
    state.add_status(format!("{label} = {shown} (this session)"));
}

/// `/nightly [on|off|status]` - the unified self-improvement pass. Bare `/nightly`
/// runs a one-shot pass on a worker thread (eval-gating and replay take minutes,
/// the TUI never blocks). `on`/`off` persist `[nightly] enabled` to config.toml,
/// the same flag the dashboard toggle writes; `status` shows the resolved state,
/// reason, model pin and next run. `/reflect` and `/consolidate` are aliases for
/// the same pass.
fn do_nightly(state: &mut TuiState, tx: &std::sync::mpsc::Sender<TuiEvent>, cmd: &str) {
    let data_dir = crate::terminal::data_dir();
    let arg = cmd
        .strip_prefix("/nightly")
        .or_else(|| cmd.strip_prefix("/reflect"))
        .or_else(|| cmd.strip_prefix("/consolidate"))
        .map(str::trim)
        .unwrap_or("");
    match crate::nightly_cli::NightlySub::parse(arg) {
        crate::nightly_cli::NightlySub::On => {
            match crate::nightly_cli::persist_nightly_enabled(&data_dir, true) {
                Ok(()) => {
                    state.announce("Turned the nightly pass on and saved it to [nightly]".into());
                    // Explicit `true` enables the pass even with no model
                    // pin - say so, and show how to pin one, instead of
                    // pretending a pinned model is in play.
                    if !crate::nightly_cli::nightly_pin_present(&data_dir) {
                        for line in crate::nightly_cli::pin_guidance().lines() {
                            state.add_status(line.to_string());
                        }
                    }
                }
                Err(e) => state.add_status(format!("nightly: {e}")),
            }
        }
        crate::nightly_cli::NightlySub::Off => {
            match crate::nightly_cli::persist_nightly_enabled(&data_dir, false) {
                Ok(()) => {
                    state.announce("Turned the nightly pass off and saved it to [nightly]".into())
                }
                Err(e) => state.add_status(format!("nightly: {e}")),
            }
        }
        crate::nightly_cli::NightlySub::Status => {
            for line in crate::nightly_cli::status_line(&data_dir).lines() {
                state.add_status(line.to_string());
            }
        }
        crate::nightly_cli::NightlySub::Run { dry_run } => {
            if state.reflect_running {
                state.add_status("nightly pass already running".into());
                return;
            }
            state.reflect_running = true;
            state.add_status(if dry_run {
                "nightly dry run started (background)".into()
            } else {
                "nightly pass started (background)".into()
            });
            let tx2 = tx.clone();
            let dd = data_dir;
            std::thread::spawn(
                move || match crate::nightly_cli::run_one_pass(&dd, dry_run) {
                    Ok(out) => {
                        let summary = crate::nightly_cli::summarize_pass(&out);
                        let pending = pantheon_nightly::load_pending(&dd).unwrap_or_default();
                        let _ = tx2.send(TuiEvent::ReflectDone {
                            summary,
                            pending,
                            from_command: true,
                        });
                    }
                    Err(e) => {
                        // Route failures through ReflectDone, not the generic
                        // error event: the ReflectDone arm resets
                        // `reflect_running`, so a failed pass never wedges the
                        // trigger permanently on.
                        let _ = tx2.send(TuiEvent::ReflectDone {
                            summary: format!("nightly pass failed: {e}"),
                            pending: Vec::new(),
                            from_command: true,
                        });
                    }
                },
            );
        }
        crate::nightly_cli::NightlySub::Unknown(other) => state.add_status(format!(
            "usage: /nightly [on|off|status|--dry-run] - unknown: {other}"
        )),
    }
}

/// Trigger rule for an automatic nightly pass: fire on every
/// `auto_turns`-th completed turn, only when the loop is on and no pass
/// is already running. Pure over its inputs so the rule is unit-testable
/// without a TUI (`auto_turns = 0` disables the trigger entirely).
fn auto_reflect_due(turns_completed: u32, enabled: bool, auto_turns: u32, running: bool) -> bool {
    enabled
        && !running
        && auto_turns > 0
        && turns_completed > 0
        && turns_completed.is_multiple_of(auto_turns)
}

/// Maybe fire an automatic nightly pass after a completed turn. Reads
/// fresh config so a mid-session `/nightly on` takes effect without a
/// restart. The pass runs on a worker thread; results arrive as
/// `ReflectDone` and never touch the turn machinery.
fn maybe_auto_reflect(state: &mut TuiState, tx: &std::sync::mpsc::Sender<TuiEvent>) {
    let data_dir = crate::terminal::data_dir();
    let (enabled, auto_turns) = crate::nightly_cli::nightly_state(&data_dir);
    if !auto_reflect_due(
        state.turns_completed,
        enabled,
        auto_turns,
        state.reflect_running,
    ) {
        return;
    }
    state.reflect_running = true;
    state.add_status("automatic nightly pass started (background)".into());
    let tx2 = tx.clone();
    std::thread::spawn(
        move || match crate::nightly_cli::run_one_pass(&data_dir, false) {
            Ok(out) => {
                let summary = format!("automatic {}", crate::nightly_cli::summarize_pass(&out));
                let pending = pantheon_nightly::load_pending(&data_dir).unwrap_or_default();
                let _ = tx2.send(TuiEvent::ReflectDone {
                    summary,
                    pending,
                    from_command: false,
                });
            }
            Err(e) => {
                let _ = tx2.send(TuiEvent::ReflectDone {
                    summary: format!("automatic nightly pass failed: {e}"),
                    pending: Vec::new(),
                    from_command: false,
                });
            }
        },
    );
}

/// `/bg` lists background tasks; `/bg <id>` shows one task's output.
///
/// `/design` - the Design Studio from the terminal.
///
/// Every verb is one call into `pantheon_design::tools_group::dispatch`, the
/// same dispatcher the agent's `design_*` tools go through, so the terminal,
/// the agent and the desktop can never disagree about what an artboard, a
/// version or a gate verdict is. Rendering is wired only when the operator
/// granted the Browser group: without it the gate reports `render-unverified`,
/// which is a finding, and never a pass.
///
///   /design                     the artboards of this project
///   /design types               the artifact types and their build contracts
///   /design read <artboard>     the document as it is on disk
///   /design write <artboard> <file.html>   save a document you already have
///   /design gate <artboard>     the model-free checks and the repairs
///   /design critic <artboard>   the design director's review
///   /design knobs <artboard> [var=value ...]   the sliders and their values
///   /design versions <artboard> version history
///   /design restore <artboard> <v>   bring one version back
///   /design system [list|show|bind] [name]   the design system
///   /design export <format> [artboard]       html, zip, handoff, pdf, pptx
fn do_design(state: &mut TuiState, cmd: &str) {
    let arg = cmd.strip_prefix("/design").map(str::trim).unwrap_or("");
    let (verb, rest) = match arg.split_once(char::is_whitespace) {
        Some((verb, rest)) => (verb, rest.trim()),
        None => (arg, ""),
    };
    let (first, second) = match rest.split_once(char::is_whitespace) {
        Some((first, second)) => (first.trim(), second.trim()),
        None => (rest, ""),
    };
    let options = design_options();
    let lines = match verb {
        "" | "list" => design_call(&options, "design_list", serde_json::json!({})),
        "types" => design_call(&options, "design_types", serde_json::json!({})),
        "read" | "show" => design_named(&options, "design_read", first),
        "gate" | "verify" => design_named(&options, "design_gate", first),
        "critic" | "critique" => design_named(&options, "design_critique", first),
        "versions" => design_named(&options, "design_versions", first),
        "knobs" => design_knobs(&options, first, second),
        "write" => {
            if first.is_empty() || second.is_empty() {
                vec!["usage: /design write <artboard> <file.html>".to_string()]
            } else {
                match std::fs::read_to_string(second) {
                    Ok(html) => design_call(
                        &options,
                        "design_write",
                        serde_json::json!({"name": first, "html": html}),
                    ),
                    Err(e) => vec![format!("cannot read {second}: {e}")],
                }
            }
        }
        "restore" => match second.parse::<i64>() {
            Ok(v) => design_call(
                &options,
                "design_restore",
                serde_json::json!({"name": first, "v": v}),
            ),
            Err(_) => vec!["usage: /design restore <artboard> <version>".to_string()],
        },
        "system" => {
            let action = if first.is_empty() { "list" } else { first };
            let mut args = serde_json::json!({"action": action});
            if !second.is_empty() {
                args["name"] = serde_json::Value::String(second.to_string());
            }
            design_call(&options, "design_system", args)
        }
        "export" => {
            let format = if first.is_empty() { "html" } else { first };
            let mut args = serde_json::json!({"format": format});
            if !second.is_empty() {
                args["name"] = serde_json::Value::String(second.to_string());
            }
            design_call(&options, "design_export", args)
        }
        other => vec![format!(
            "unknown /design action '{other}'; try /design, read, write, gate, critic, knobs, versions, restore, system, export"
        )],
    };
    for line in lines {
        state.add_status(line);
    }
}

/// The options `/design` runs with: this project, this data dir, and a
/// renderer only when the operator granted the Browser group.
///
/// The critic is the `[verify]` auxiliary model, which the terminal does not
/// resolve on its own, so a `/design critic` here reports why no review ran
/// rather than inventing one.
fn design_options() -> pantheon_design::tools_group::DesignOptions {
    let project = crate::skills::project_root();
    let data_dir = crate::terminal::data_dir();
    let browser = pantheon_api::config::Config::load(&data_dir)
        .ok()
        .and_then(|config| config.tools)
        .map(|tools| tools.is_enabled(pantheon_api::config::ToolGroup::Browser))
        .unwrap_or(false);
    // No sourcing and no critic: the terminal resolves neither a browser
    // renderer's aux model nor a `[websearch]` provider on its own, so
    // `/design critic` and `/design asset search` report why nothing ran.
    pantheon_runtime::design_host::options(
        &project,
        &data_dir,
        browser.then_some(None),
        None,
        Err("the terminal resolves no [websearch] provider on its own".to_string()),
    )
}

/// One `design_*` call, summarised for the transcript.
fn design_call(
    options: &pantheon_design::tools_group::DesignOptions,
    tool: &str,
    args: serde_json::Value,
) -> Vec<String> {
    match pantheon_design::tools_group::dispatch(options, tool, &args.to_string()) {
        Ok(text) => match serde_json::from_str::<serde_json::Value>(&text) {
            Ok(value) => design_lines(tool, &value),
            Err(_) => vec![text],
        },
        Err(e) => vec![format!("{}: {} - {}", tool, e.code, e.cause)],
    }
}

/// A call that needs one artboard name.
fn design_named(
    options: &pantheon_design::tools_group::DesignOptions,
    tool: &str,
    name: &str,
) -> Vec<String> {
    if name.is_empty() {
        return vec![format!(
            "usage: /design {} <artboard>",
            tool.trim_start_matches("design_")
        )];
    }
    design_call(options, tool, serde_json::json!({"name": name}))
}

/// The sliders of one artboard, with any `var=value` pairs applied. A value
/// changes no document: it is saved and baked into every export.
fn design_knobs(
    options: &pantheon_design::tools_group::DesignOptions,
    name: &str,
    assignments: &str,
) -> Vec<String> {
    if name.is_empty() {
        return vec!["usage: /design knobs <artboard> [--var=value ...]".to_string()];
    }
    let mut args = serde_json::json!({"name": name});
    let mut values = serde_json::Map::new();
    for token in assignments.split_whitespace() {
        if let Some((key, value)) = token.split_once('=') {
            if key.starts_with("--") {
                values.insert(
                    key.to_string(),
                    serde_json::Value::String(value.to_string()),
                );
            }
        }
    }
    if !values.is_empty() {
        args["values"] = serde_json::Value::Object(values);
    }
    design_call(options, "design_knobs", args)
}

/// What one `design_*` result means on a terminal, in the order a designer
/// reads it: the verdict and the findings before the bookkeeping.
fn design_lines(tool: &str, value: &serde_json::Value) -> Vec<String> {
    let text = |v: &serde_json::Value| v.as_str().unwrap_or_default().to_string();
    let mut out = Vec::new();
    match tool {
        "design_types" => {
            for kind in value["types"].as_array().into_iter().flatten() {
                out.push(format!(
                    "{:<14} {} - {}",
                    text(&kind["id"]),
                    text(&kind["label"]),
                    text(&kind["blurb"])
                ));
            }
        }
        "design_list" => {
            out.push(format!("folder {}", text(&value["folder"])));
            let boards = value["artboards"].as_array().cloned().unwrap_or_default();
            for board in &boards {
                let studio = text(&board["studio"]);
                let name = text(&board["name"]);
                let shown = if studio.is_empty() {
                    name
                } else {
                    format!("{studio}/{name}")
                };
                out.push(format!(
                    "  {shown}  {} bytes",
                    board["size"].as_u64().unwrap_or(0)
                ));
            }
            if boards.is_empty() {
                out.push("  no artboards yet: ask the agent for a screen, or /design write".into());
            }
            let open = value["openComments"].as_u64().unwrap_or(0);
            if open > 0 {
                out.push(format!("{open} open comment(s)"));
            }
            let studios: Vec<String> = value["studios"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|studio| {
                    let name = text(&studio["name"]);
                    if name.is_empty() {
                        "default".to_string()
                    } else {
                        name
                    }
                })
                .collect();
            if !studios.is_empty() {
                out.push(format!("studios: {}", studios.join(", ")));
            }
        }
        "design_read" => {
            out.push(format!(
                "{} at {}px, {} slide(s)",
                text(&value["name"]),
                value["width"].as_u64().unwrap_or(0),
                value["slides"].as_u64().unwrap_or(0)
            ));
            for line in text(&value["html"]).lines().take(40) {
                out.push(line.to_string());
            }
        }
        "design_gate" => {
            out.push(format!(
                "{}: {} ({})",
                text(&value["name"]),
                text(&value["verdict"]).to_uppercase(),
                text(&value["profile"])
            ));
            let findings = value["findings"].as_array().cloned().unwrap_or_default();
            for finding in &findings {
                out.push(format!(
                    "  {:<6} {:<18} {}",
                    text(&finding["severity"]).to_uppercase(),
                    text(&finding["rule"]),
                    text(&finding["message"])
                ));
            }
            if findings.is_empty() {
                out.push("  no findings".into());
            }
            for repair in value["repairs"].as_array().into_iter().flatten() {
                out.push(format!(
                    "  repaired {}: {}",
                    text(&repair["rule"]),
                    text(&repair["message"])
                ));
            }
            if let Some(reason) = value["rendered"]["unavailable"].as_str() {
                out.push(format!("  rendered: not measured ({reason})"));
            }
            let waived: Vec<String> = value["waived"]
                .as_array()
                .into_iter()
                .flatten()
                .map(text)
                .collect();
            if !waived.is_empty() {
                out.push(format!("  waived: {}", waived.join(", ")));
            }
        }
        "design_critique" => {
            let critique = &value["critique"];
            out.push(format!(
                "{} - {}",
                text(&critique["verdict"]).to_uppercase(),
                text(&critique["summary"])
            ));
            for issue in critique["issues"].as_array().into_iter().flatten() {
                out.push(format!(
                    "  {} {} -> {}",
                    text(&issue["severity"]).to_uppercase(),
                    text(&issue["issue"]),
                    text(&issue["fix"])
                ));
            }
            out.push(format!("  by {}", text(&critique["model"])));
        }
        "design_versions" => {
            out.push(format!(
                "{} ({})",
                text(&value["name"]),
                if text(&value["studio"]).is_empty() {
                    "default studio".to_string()
                } else {
                    text(&value["studio"])
                }
            ));
            let rows = value["versions"].as_array().cloned().unwrap_or_default();
            for row in &rows {
                out.push(format!(
                    "  v{} {:<8} {}",
                    row["v"].as_i64().unwrap_or(0),
                    text(&row["kind"]),
                    text(&row["note"])
                ));
            }
            if rows.is_empty() {
                out.push("  no versions".into());
            }
        }
        "design_restore" | "design_write" => {
            out.push(format!(
                "saved {} (version {})",
                text(&value["saved"]["path"]),
                value["version"].as_i64().unwrap_or(0)
            ));
        }
        "design_knobs" => {
            out.push(format!(
                "{} knobs ({})",
                text(&value["name"]),
                text(&value["source"])
            ));
            let values = &value["values"];
            let knobs = value["knobs"].as_array().cloned().unwrap_or_default();
            for knob in &knobs {
                let name = text(&knob["var"]);
                let default = text(&knob["default"]);
                let now = values
                    .get(name.as_str())
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or(&default)
                    .to_string();
                out.push(format!("  {:<18} {:<26} {now}", text(&knob["label"]), name));
            }
            if knobs.is_empty() {
                out.push("  none: no dh-knobs, and no :root length anything reads".into());
            }
            for entry in value["audit"].as_array().into_iter().flatten() {
                if let Some(pair) = entry.as_array() {
                    let rule = pair
                        .first()
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("-");
                    let message = pair
                        .get(1)
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("");
                    out.push(format!("  {rule}: {message}"));
                }
            }
        }
        "design_system" => {
            if let Some(bound) = value["name"].as_str() {
                out.push(format!("bound: {bound}"));
                let roles = value["roles"].as_object().cloned().unwrap_or_default();
                for (role, value) in &roles {
                    out.push(format!("  {:<8} {}", role, text(value)));
                }
                for line in value["contrast"].as_array().into_iter().flatten() {
                    out.push(format!("  {}", text(line)));
                }
                for line in value["adjustments"].as_array().into_iter().flatten() {
                    out.push(format!("  adjusted: {}", text(line)));
                }
            } else {
                if let Some(bound) = value["bound"].as_str() {
                    out.push(format!("bound: {bound}"));
                } else {
                    out.push("no design system bound yet".into());
                }
                let names = |key: &str| -> Vec<String> {
                    value[key]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(text)
                        .collect()
                };
                let builtin = names("builtin");
                let library = names("library");
                if !builtin.is_empty() {
                    out.push(format!("built in: {}", builtin.join(", ")));
                }
                if !library.is_empty() {
                    out.push(format!("library: {}", library.join(", ")));
                }
            }
        }
        "design_export" => {
            let export = &value["export"];
            out.push(format!(
                "{} -> {} ({} bytes)",
                text(&export["format"]),
                text(&export["path"]),
                export["bytes"].as_u64().unwrap_or(0)
            ));
            for note in export["notes"].as_array().into_iter().flatten() {
                out.push(format!("  {}", text(note)));
            }
        }
        "design_comments" => {
            let comments = value["comments"].as_array().cloned().unwrap_or_default();
            for comment in &comments {
                out.push(format!(
                    "[{}] {} {} - {}",
                    text(&comment["id"]),
                    text(&comment["artboard"]),
                    text(&comment["selector"]),
                    text(&comment["text"])
                ));
            }
            if comments.is_empty() {
                out.push("no comments".into());
            }
        }
        _ => out.push(value.to_string()),
    }
    out
}

fn do_bg(state: &mut TuiState, cmd: &str) {
    let arg = cmd.strip_prefix("/bg").map(str::trim).unwrap_or("");
    if let Some(id) = arg.strip_prefix("cancel ") {
        let id = id.trim().trim_start_matches("bg-");
        let found = id.parse::<u64>().ok().and_then(|id| {
            state
                .bg_tasks
                .iter()
                .find(|t| t.id == id)
                .map(|t| (t.id, t.status.is_active(), Arc::clone(&t.cancel)))
        });
        match found {
            None => state.add_status(format!("unknown background task '{id}' (see /bg)")),
            Some((id, active, cancel)) => {
                if active {
                    cancel.store(true, Ordering::SeqCst);
                    state.add_status(format!("bg-{id}: cancel requested"));
                } else {
                    state.add_status(format!("bg-{id}: already finished"));
                }
            }
        }
        return;
    }
    if arg.is_empty() {
        if state.bg_tasks.is_empty() {
            state.add_status("no background tasks".into());
            return;
        }
        // Collect owned lines first: `add_status` needs `&mut state`
        // while the borrow of `bg_tasks` is still live otherwise.
        let lines: Vec<String> = std::iter::once("background tasks:".to_string())
            .chain(state.bg_tasks.iter().map(|t| {
                let mut line = format!("  bg-{}  {}  {}", t.id, t.status.word(), t.label);
                if t.status.is_active() {
                    line.push_str(&format!("  ({}s)", t.elapsed_ms() / 1000));
                }
                line
            }))
            .collect();
        for line in lines {
            state.add_status(line);
        }
        return;
    }
    let key = arg.strip_prefix("bg-").unwrap_or(arg);
    let found = key.parse::<u64>().ok().and_then(|id| {
        state.bg_tasks.iter().find(|t| t.id == id).map(|t| {
            (
                t.id,
                t.status.word().to_string(),
                t.label.clone(),
                t.run_id.clone(),
                t.parent_run_id.clone(),
                t.output.clone(),
            )
        })
    });
    match found {
        None => state.add_status(format!("unknown background task '{arg}' (see /bg)")),
        Some((id, word, label, run_id, parent, output)) => {
            state.add_status(format!("bg-{id} · {word} · \"{label}\""));
            state.add_status(format!("run {run_id} (spawned via /btw from {parent})"));
            match output {
                Some(o) => state.add_status(o),
                None => state.add_status("still running - no output yet".into()),
            }
        }
    }
}

/// Fire a message queued while a turn was running, now that the turn is
/// over. Skipped while an approval is pending: the parked run must be
/// resolved first, and the queue waits for the turn that follows it.
fn drain_queued_message(
    state: &mut TuiState,
    session: &Arc<Session>,
    tx: &std::sync::mpsc::Sender<TuiEvent>,
) {
    if state.pending_approval.is_some() {
        return;
    }
    // The ApprovalRequested event and the worker's TurnComplete race on the
    // channel; the supervisor's pending list is the ground truth for
    // whether the selected run is parked, so a queued message never starts
    // a turn on a run that is waiting for a decision.
    let parked = session
        .supervisor
        .pending_approvals(&state.session_id)
        .map(|p| !p.is_empty())
        .unwrap_or(false);
    if parked {
        return;
    }
    if let Some(msg) = state.take_queued() {
        let _ = start_turn(state, session, tx, msg);
    }
}

/// Resume a parked run after a decision (approval granted / clarify
/// answered): `chat_turn` with an empty message rebuilds from the ledger
/// and continues the loop on a worker thread. Shared by the approval and
/// clarify resolve paths so both resume identically.
fn resume_parked_turn(
    state: &mut TuiState,
    session: &Arc<Session>,
    tx: &std::sync::mpsc::Sender<TuiEvent>,
    run: &str,
) {
    state.ready = false;
    state.active_run = Some(run.to_string());
    let tx3 = tx.clone();
    let run3 = run.to_string();
    let sess3 = session.clone();
    std::thread::spawn(move || {
        set_stream_run(&run3);
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            sess3.chat_turn(&run3, "", "")
        }));
        match outcome {
            Err(_) => {
                let _ = tx3.send(TuiEvent::Error {
                    run_id: run3.clone(),
                    msg: "resume worker panicked (see process logs); state reset to ready"
                        .to_string(),
                });
            }
            Ok(Err(e)) => {
                let _ = tx3.send(TuiEvent::Error {
                    run_id: run3.clone(),
                    msg: e.to_string(),
                });
            }
            Ok(Ok(_)) => {
                let _ = tx3.send(TuiEvent::TurnComplete {
                    run_id: run3.clone(),
                });
            }
        }
    });
}

/// Answer the active session's clarify question and resume the parked
/// turn. The answer is recorded durably (supervisor.answer_input) and
/// rides a ToolMessage into the resumed loop.
fn answer_clarify(
    state: &mut TuiState,
    session: &Arc<Session>,
    tx: &std::sync::mpsc::Sender<TuiEvent>,
    answer: &str,
) {
    let Some(req) = state.pending_clarify.take() else {
        return;
    };
    let run = state.session_id.clone();
    let mcp_elicitation = req.call_id.starts_with("mcp_elicit_");
    match session.supervisor.answer_input(&run, &req.call_id, answer) {
        Ok(()) => {
            state.clarifies.remove(&run);
            state.tabs.set_approval(&run, false);
            state.resolve_clarify_block(answer);
            let _ = state.activity.settle(
                state::InteractionKind::Clarification,
                &format!("clarify:{}", req.call_id),
                state::Outcome::Answered,
                bg::now_ms(),
            );
            if mcp_elicitation {
                // The MCP tool call is still executing on its worker;
                // answering unblocks it. There is no parked turn to
                // resume, and starting one would race the live tool.
                state.status_line = "answered; MCP tool continuing".into();
            } else {
                state.status_line = "answered; resuming".into();
                resume_parked_turn(state, session, tx, &run);
            }
        }
        Err(e) => {
            state.pending_clarify = Some(req);
            state.add_error(format!("that answer could not be sent: {e}"));
        }
    }
}

/// Start filling the most recent published form, if any. Field values
/// are collected in the composer one at a time; Enter advances, Esc
/// cancels, and the final Enter validates + submits through
/// `Session::submit_ui_action`.
fn start_form_fill(state: &mut TuiState) -> bool {
    let found = state.blocks.iter().rev().find_map(|b| match &b.kind {
        BlockKind::Ui {
            ui_id,
            revision,
            document,
        } => document
            .actions()
            .into_iter()
            .find_map(|(node_id, action)| match &action.kind {
                pantheon_api::ui::ActionKind::Submit { .. } => {
                    if let Some(node) = document.root.find(node_id) {
                        if let pantheon_api::ui::Component::Form(f) = &node.component {
                            return Some((
                                ui_id.clone(),
                                *revision,
                                node_id.to_string(),
                                action.action_id.clone(),
                                f.title.clone().unwrap_or_else(|| "form".to_string()),
                                f.fields.clone(),
                            ));
                        }
                    }
                    None
                }
                _ => None,
            }),
        _ => None,
    });
    match found {
        Some((ui_id, revision, node_id, action_id, title, fields)) => {
            state.form_fill = Some(FormFill {
                ui_id,
                revision,
                node_id,
                action_id,
                title,
                fields,
                index: 0,
                values: serde_json::Map::new(),
            });
            state.clear_composer();
            state.is_inputting = true;
            let prompt = state
                .form_fill
                .as_ref()
                .map(|f| f.prompt())
                .unwrap_or_default();
            state.status_line = prompt;
            state.scroll_to_bottom();
            true
        }
        None => {
            state.status_line = "no fillable form in the transcript".into();
            false
        }
    }
}

/// Validate one field value the operator typed. Returns the JSON value
/// to store, or an error string for the status line.
fn validate_form_input(
    field: &pantheon_api::ui::FormField,
    raw: &str,
) -> Result<Option<serde_json::Value>, String> {
    use pantheon_api::ui::FieldType;
    let raw = raw.trim();
    if raw.is_empty() {
        if field.required {
            return Err(format!("{} is required", field.label));
        }
        if let Some(d) = &field.default {
            return Ok(Some(serde_json::Value::String(d.clone())));
        }
        return Ok(None);
    }
    match &field.field_type {
        FieldType::Text | FieldType::LongText | FieldType::Secret => {
            Ok(Some(serde_json::Value::String(raw.to_string())))
        }
        FieldType::Number => raw
            .parse::<f64>()
            .map(|n| {
                Some(
                    serde_json::Number::from_f64(n)
                        .map(serde_json::Value::Number)
                        .unwrap_or(serde_json::Value::String(raw.to_string())),
                )
            })
            .map_err(|_| format!("{}: not a number", field.label)),
        FieldType::Boolean => match raw.to_lowercase().as_str() {
            "true" | "yes" | "y" | "1" => Ok(Some(serde_json::Value::Bool(true))),
            "false" | "no" | "n" | "0" => Ok(Some(serde_json::Value::Bool(false))),
            _ => Err(format!("{}: enter true/false", field.label)),
        },
        FieldType::Select { options } => {
            // Accept a 1-based index or the option text.
            if let Ok(n) = raw.parse::<usize>() {
                if n >= 1 && n <= options.len() {
                    return Ok(Some(serde_json::Value::String(options[n - 1].clone())));
                }
            }
            if let Some(exact) = options.iter().find(|o| o.eq_ignore_ascii_case(raw)) {
                return Ok(Some(serde_json::Value::String(exact.clone())));
            }
            Err(format!(
                "{}: pick 1-{} or one of: {}",
                field.label,
                options.len(),
                options.join(", ")
            ))
        }
    }
}

/// Advance the form fill: validate the current field, store it, move to
/// the next field or submit when done.
fn advance_form_fill(state: &mut TuiState, session: &Arc<Session>) {
    let mut fill = match state.form_fill.take() {
        Some(f) => f,
        None => return,
    };
    let Some(field) = fill.current().cloned() else {
        state.status_line = "form has no fields".into();
        return;
    };
    let raw = std::mem::take(&mut state.input);
    state.input_cursor = 0;
    match validate_form_input(&field, &raw) {
        Err(e) => {
            state.form_fill = Some(fill);
            state.set_composer_text(raw);
            state.status_line = e;
        }
        Ok(None) => {
            // Skipped optional field.
            fill.index += 1;
            finish_or_continue_fill(state, session, fill);
        }
        Ok(Some(v)) => {
            fill.values.insert(field.name.clone(), v);
            fill.index += 1;
            finish_or_continue_fill(state, session, fill);
        }
    }
}

/// Submit a completed secure form: store via the broker, verify, and
/// report back into the form. The value travels only from the form to
/// the store; it is never put in the status line, the transcript, or a
/// log. The form is dropped on close, which drops the value with it.
/// Mirror a bot token saved through /secrets into gateway.env as well.
/// That file is the only store /send and `gateway run` read (process env,
/// then gateway.env); the broker vault /secrets writes to is invisible to
/// them, so without this a token saved in /secrets would still leave
/// `/send telegram` reporting the token is not set. Only the two
/// channel-token names, under the bot-token scope, mirror; every other
/// secret stays in the broker alone. The value is never logged.
fn mirror_channel_token(
    data_dir: &std::path::Path,
    name: &str,
    scope: pantheon_secrets::SecretScope,
    value: &pantheon_secrets::SecretValue,
) -> Result<(), pantheon_secrets::SecretsError> {
    if scope != pantheon_secrets::SecretScope::BotToken {
        return Ok(());
    }
    let canonical = match name {
        pantheon_secrets::TELEGRAM_TOKEN_NAME => pantheon_secrets::TELEGRAM_TOKEN_NAME,
        pantheon_secrets::DISCORD_TOKEN_NAME => pantheon_secrets::DISCORD_TOKEN_NAME,
        _ => return Ok(()),
    };
    pantheon_secrets::set_gateway_token(data_dir, canonical, value.clone())
}

fn submit_secrets_form(state: &mut TuiState, session: &Arc<Session>) {
    use pantheon_secrets::{
        BotTokenVerifier, ProviderModelsVerifier, SecretCaller, SecureFormStore,
    };
    let Some(mut form) = state.secrets_form.take() else {
        return;
    };
    let Some((name, scope, value)) = form.take_submission() else {
        state.secrets_form = Some(form);
        return;
    };
    let data_dir = crate::terminal::data_dir();
    let store = SecureFormStore::new(&session.secrets, &data_dir);
    // The mirror needs the value after the save moves it in.
    let mirror_value = value.clone();
    // Provider verification needs a base URL: a custom provider whose
    // key_env names this secret supplies one. Built-in providers have
    // per-provider models endpoints, so they save without a live check
    // rather than a wrong one.
    let mut provider_verifier: Option<ProviderModelsVerifier> = None;
    if scope == pantheon_secrets::SecretScope::Provider {
        if let Some(cfg) = crate::config::Config::load_or_report(&data_dir) {
            for sec in cfg.custom_providers.values() {
                if sec.key_env.as_deref() == Some(name.as_str()) {
                    provider_verifier = Some(ProviderModelsVerifier {
                        base_url: sec.base_url.clone(),
                    });
                    break;
                }
            }
        }
    }
    let outcome = match scope {
        pantheon_secrets::SecretScope::BotToken => {
            let v = BotTokenVerifier;
            store.save(SecretCaller::UserSession, &name, scope, value, Some(&v))
        }
        pantheon_secrets::SecretScope::Provider => match &provider_verifier {
            Some(v) => store.save(SecretCaller::UserSession, &name, scope, value, Some(v)),
            None => store.save(SecretCaller::UserSession, &name, scope, value, None),
        },
        _ => store.save(SecretCaller::UserSession, &name, scope, value, None),
    };
    // The broker save above is what /secrets list shows; the mirror is
    // what /send reads. It runs on any successful save, even when live
    // verification failed - a failed check leaves the entry saved, and
    // the mirror must not be the part that silently drops it.
    let mirror = match &outcome {
        Ok(_) => mirror_channel_token(&data_dir, &name, scope, &mirror_value),
        Err(_) => Ok(()),
    };
    match outcome {
        Ok(saved) => {
            if let Err(e) = mirror {
                form.set_outcome(crate::secrets_form::SubmitOutcome::Error(format!(
                    "saved to the broker, but /send cannot use it yet: gateway.env write failed: {e}"
                )));
                state.status_line =
                    format!("secret {name} saved to the broker, not to gateway.env");
                state.secrets_form = Some(form);
                return;
            }
            let outcome = match saved.verification {
                pantheon_secrets::VerifyOutcome::Verified => {
                    crate::secrets_form::SubmitOutcome::Verified
                }
                pantheon_secrets::VerifyOutcome::Failed(reason) => {
                    crate::secrets_form::SubmitOutcome::Failed(reason)
                }
                pantheon_secrets::VerifyOutcome::Unavailable(reason) => {
                    crate::secrets_form::SubmitOutcome::Unavailable(reason)
                }
            };
            form.set_outcome(outcome);
            state.status_line = format!("secret {name} saved");
        }
        Err(e) => {
            form.set_outcome(crate::secrets_form::SubmitOutcome::Error(e.to_string()));
            state.status_line = format!("secret {name} not saved");
        }
    }
    state.secrets_form = Some(form);
}

/// Map a crossterm key onto a form key. Ctrl-modified characters are
/// ignored: typing a secret must never be intercepted by a shortcut.
fn secrets_form_key(key: crossterm::event::KeyEvent) -> Option<crate::secrets_form::FormKey> {
    use crate::secrets_form::FormKey;
    use crossterm::event::{KeyCode, KeyModifiers};
    if key.modifiers.contains(KeyModifiers::CONTROL) {
        return None;
    }
    Some(match key.code {
        KeyCode::Char(c) => FormKey::Char(c),
        KeyCode::Backspace => FormKey::Backspace,
        KeyCode::Delete => FormKey::Delete,
        KeyCode::Enter => FormKey::Enter,
        KeyCode::Esc => FormKey::Esc,
        KeyCode::Tab => FormKey::Tab,
        KeyCode::Up => FormKey::Up,
        KeyCode::Down => FormKey::Down,
        _ => return None,
    })
}

fn finish_or_continue_fill(state: &mut TuiState, session: &Arc<Session>, fill: FormFill) {
    if fill.index < fill.fields.len() {
        let prompt = fill.prompt();
        state.form_fill = Some(fill);
        state.status_line = prompt;
        return;
    }
    // All fields answered: submit.
    let run = state.session_id.clone();
    let nonce = format!(
        "tui-{}-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0),
        fill.ui_id
    );
    let sub = pantheon_api::ui::UiActionSubmission {
        ui_id: fill.ui_id.clone(),
        revision: fill.revision,
        node_id: fill.node_id.clone(),
        action_id: fill.action_id.clone(),
        params: fill.values,
        nonce,
    };
    let title = fill.title.clone();
    match session.submit_ui_action(&run, &sub) {
        Ok(pantheon_runtime::session::UiActionOutcome::Executed { result }) => {
            let preview: String = result.chars().take(300).collect();
            state.add_status(format!("form '{title}' submitted: {preview}"));
            state.status_line = "form submitted".into();
        }
        Ok(pantheon_runtime::session::UiActionOutcome::Decided { .. }) => {
            state.status_line = "unexpected decision outcome".into();
        }
        Err(e) => {
            state.add_status(format!("form '{title}' failed: {e}"));
        }
    }
    state.is_inputting = false;
}

/// Decide a parked UI approval card: builds the submission for the
/// card's approve/deny action and submits it, then resumes the turn.
fn decide_ui_approval(
    state: &mut TuiState,
    session: &Arc<Session>,
    tx: &std::sync::mpsc::Sender<TuiEvent>,
    approve: bool,
) {
    let Some((run, ui_id, call_id)) = state.pending_ui_approval.take() else {
        return;
    };
    // Find the card's approve/deny action ids in the published document,
    // pinning the displayed revision: the decision must target what the
    // operator actually saw.
    let found = state.blocks.iter().rev().find_map(|b| match &b.kind {
        BlockKind::Ui {
            ui_id: id,
            revision,
            document,
        } if id == &ui_id => document
            .actions()
            .into_iter()
            .find_map(|(node_id, action)| {
                let want = if approve {
                    pantheon_api::ui::ApprovalDecision::Grant
                } else {
                    pantheon_api::ui::ApprovalDecision::Deny
                };
                match &action.kind {
                    pantheon_api::ui::ActionKind::Approval { decision } if *decision == want => {
                        Some((*revision, node_id.to_string(), action.action_id.clone()))
                    }
                    _ => None,
                }
            }),
        _ => None,
    });
    let Some((revision, node_id, action_id)) = found else {
        state.status_line = "UI approval card not found".into();
        state.pending_ui_approval = Some((run, ui_id, call_id));
        return;
    };
    let nonce = format!(
        "tui-{}-{ui_id}-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0),
        if approve { "approve" } else { "deny" }
    );
    let sub = pantheon_api::ui::UiActionSubmission {
        ui_id: ui_id.clone(),
        revision,
        node_id,
        action_id,
        params: serde_json::Map::new(),
        nonce,
    };
    match session.submit_ui_action(&run, &sub) {
        Ok(pantheon_runtime::session::UiActionOutcome::Decided { approved }) => {
            state.status_line = if approved {
                "approved; resuming".into()
            } else {
                "denied".into()
            };
            resume_parked_turn(state, session, tx, &run);
        }
        Ok(pantheon_runtime::session::UiActionOutcome::Executed { .. }) => {
            state.status_line = "unexpected execution outcome".into();
            state.pending_ui_approval = Some((run, ui_id, call_id));
        }
        Err(e) => {
            state.pending_ui_approval = Some((run, ui_id, call_id));
            state.status_line = format!("decision failed: {}", e.cause);
        }
    }
}

/// Run a destructive slash command the user confirmed on the amber card.
fn run_confirmed_action(state: &mut TuiState, action: ConfirmAction) {
    let _ = state.activity.settle(
        state::InteractionKind::Confirmation,
        &format!("confirm:{}", confirm_label(action)),
        state::Outcome::Confirmed,
        bg::now_ms(),
    );
    match action {
        ConfirmAction::ClearTranscript => {
            state.blocks.clear();
            state.scroll_offset = 0;
            // The meter belongs to the cleared transcript: without
            // this the previous view's tokens kept showing after a
            // clear. The context limit (`tokens_max`) stays: it is
            // the model's limit, not spent tokens.
            state.tokens_used = 0;
            state.turn_estimate = 0;
            state.turn_in = None;
            state.turn_out = None;
            state.cost_cents = 0;
            state.add_status("transcript cleared".into());
        }
    }
}

/// Send raw text as a message: slash commands dispatch, anything else
/// becomes a user turn. Shared by the Enter key and the fullscreen draft
/// editor's submit, so both paths obey the same Enter guard.
/// One-line attempt accounting for `/status`: counts plus the slowest failure,
/// so "that answer took four minutes" has a cause. An empty list is a fact
/// too - the turn never reached the provider, or the run predates the table.
fn attempts_line(attempts: &[pantheon_storage::ModelAttempt]) -> String {
    if attempts.is_empty() {
        return "attempts: none recorded".to_string();
    }
    let ok = attempts.iter().filter(|a| a.ok).count();
    let failed = attempts.len() - ok;
    let mut line = format!("attempts: {} ({ok} ok, {failed} failed)", attempts.len());
    if let Some(slow) = attempts
        .iter()
        .filter(|a| !a.ok)
        .max_by_key(|a| a.duration_ms)
    {
        line.push_str(&format!(
            " · slowest failure {}ms{}",
            slow.duration_ms,
            slow.code
                .as_deref()
                .map(|c| format!(" ({c})"))
                .unwrap_or_default()
        ));
    }
    line
}

fn submit_text(
    state: &mut TuiState,
    session: &Arc<Session>,
    tx: &std::sync::mpsc::Sender<TuiEvent>,
    raw: &str,
) {
    let msg = raw.trim().to_string();
    state.composer_push_history(&msg);
    state.clear_composer();
    state.is_inputting = false;
    if msg.is_empty() {
        return;
    }

    if is_slash_command(&msg) {
        handle_slash(state, session, &msg, tx);
        return;
    }

    // Pasted files first: an image becomes an upload the runtime hands to the
    // vision pass, and any other file stays the literal path the model opens
    // with its file tools.
    let uploads = session.supervisor.data_dir().join("uploads");
    let staged = files::stage(&msg, &files::scan(&msg), &uploads);
    // `@file` mentions: attach file contents for the model, and annotate
    // the transcript copy with sizes/skip reasons. Resolution failures are
    // per-file and never block the turn.
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let (display, model) = crate::mentions::resolve_mentions(&staged.display, &cwd);
    let model = format!("{model}{}", staged.attachments);
    state.add_user_message(display);

    // Mid-turn behaviour is a policy, not a default: `steer` folds the text
    // into the running turn, `interrupt` cancels it and queues this message,
    // and `followup` / `collect` queue (collect merges, see begin_turn).
    if !state.ready {
        match state.queue_mode {
            pantheon_api::config::QueueMode::Steer => {
                session.steer(&model);
                state.add_status("steered into the running turn".into());
                return;
            }
            pantheon_api::config::QueueMode::Interrupt => {
                session.cancel_current_run(&state.session_id, "superseded by a new message");
                state.add_status("cancelling this turn; your message runs next".into());
            }
            _ => {}
        }
    }
    // No second loop on a running turn: begin_turn queues the message
    // instead, and the queue drains when the turn ends. start_turn
    // resolves the run id at send time, so a resume that happened
    // mid-turn sends to the run that is selected now, not the one the
    // turn used.
    if !start_turn(state, session, tx, model) {
        let what = match state.queue_mode {
            pantheon_api::config::QueueMode::Collect => "queued and merged with the next turn",
            pantheon_api::config::QueueMode::Interrupt => "queued after the cancelled turn",
            _ => "queued for after this turn",
        };
        state.add_status(format!("already working - {what}"));
    }
}

/// Confirm the pending rewind: append the marker to the ledger, then
/// truncate the live view back to the pre-turn state.
///
/// The ledger is append-only - history is hidden from the view, never
/// rewritten - and the discarded user message returns as the input draft
/// so the turn can be redone. The marker write gates the truncation: if
/// it fails, the view keeps the turn and says why.
fn do_rewind(state: &mut TuiState, session: &Arc<Session>) {
    let Some(offer) = state.rewind_offer.take() else {
        return;
    };
    // Resolve the ledger turn id of the turn being rewound: the most
    // recent TurnStarted in the effective history is the turn the operator
    // sees as last (replay already honors earlier rewinds).
    let turn_id = session
        .supervisor
        .replay(&state.session_id)
        .ok()
        .and_then(|entries| {
            entries.iter().rev().find_map(|e| match &e.event {
                RuntimeErrorEvent::TurnStarted { turn_id, .. } => Some(turn_id.clone()),
                _ => None,
            })
        });
    let Some(turn_id) = turn_id else {
        state.add_status("rewind: no turn in ledger history, turn kept".to_string());
        return;
    };
    rewind_to_turn(
        state,
        session,
        &turn_id,
        offer.block_index,
        1,
        &format!("turn {}", offer.turn_no),
    );
}

/// Shared rewind core for double-Esc rewind and `/restore`.
///
/// Emits the `TurnRewound` marker, then truncates the live view at `drop_block`
/// (the first dropped user message) and restores that message as the input draft.
/// `turns_dropped` adjusts the completed-turn counter, `label` names the rewind in
/// the status line. The marker write gates the truncation: on failure the view is
/// untouched and the error reported.
pub(crate) fn rewind_to_turn(
    state: &mut TuiState,
    session: &Arc<Session>,
    turn_id: &str,
    drop_block: usize,
    turns_dropped: u32,
    label: &str,
) {
    if let Err(e) = session.supervisor.emit(RuntimeErrorEvent::TurnRewound {
        run_id: state.session_id.clone(),
        turn_id: turn_id.to_string(),
    }) {
        state.add_status(format!("rewind: ledger marker failed, turn kept: {e}"));
        return;
    }
    let draft = match state.blocks.get(drop_block) {
        Some(TranscriptBlock {
            kind: BlockKind::UserMessage(text),
        }) => text.clone(),
        _ => String::new(),
    };
    state.blocks.truncate(drop_block);
    state.set_composer_text(draft);
    state.is_inputting = false;
    state.turn_in = None;
    state.turn_out = None;
    state.turn_estimate = 0;
    state.turn_started_at = None;
    state.turns_completed = state.turns_completed.saturating_sub(turns_dropped);
    state.timeline = None;
    // A rewound checkpoint still showed as current in the sidebar
    // while /checkpoints correctly marked it unrestorable: the live
    // name list is per-session view state, not ledger truth.
    state.checkpoint_names.clear();
    state.jump_to_block = None;
    state.scroll_to_bottom();
    state.status_line = "ready".into();
    state.add_status(format!(
        "↩ rewound {label} - hidden from view; ledger keeps full history"
    ));
}

/// Keys while the fullscreen draft editor is open. Submit sends through
/// the same path as Enter; Esc cancels and keeps the draft in the input
/// box.
fn handle_editor_key(
    state: &mut TuiState,
    session: &Arc<Session>,
    tx: &std::sync::mpsc::Sender<TuiEvent>,
    key: crossterm::event::KeyEvent,
) {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    match key.code {
        KeyCode::Esc => {
            // Cancel: the draft survives in the input box.
            if let Some(ed) = state.editor.take() {
                state.set_composer_text(ed.text());
            }
            state.is_inputting = false;
            state.status_line = "ready".into();
        }
        KeyCode::Enter if ctrl => {
            if let Some(ed) = state.editor.take() {
                let text = ed.text();
                submit_text(state, session, tx, &text);
            }
        }
        KeyCode::Char('s') | KeyCode::Char('S') if ctrl => {
            if let Some(ed) = state.editor.take() {
                let text = ed.text();
                submit_text(state, session, tx, &text);
            }
        }
        _ => {
            let Some(ed) = state.editor.as_mut() else {
                return;
            };
            match key.code {
                KeyCode::Char(c) if !ctrl => ed.insert_char(c),
                KeyCode::Enter => ed.newline(),
                KeyCode::Backspace => ed.backspace(),
                KeyCode::Delete => ed.delete(),
                KeyCode::Left => ed.move_left(),
                KeyCode::Right => ed.move_right(),
                KeyCode::Up => ed.move_up(),
                KeyCode::Down => ed.move_down(),
                KeyCode::Home => ed.home(),
                KeyCode::End => ed.end(),
                KeyCode::Tab => {
                    ed.insert_char(' ');
                    ed.insert_char(' ');
                }
                _ => {}
            }
        }
    }
}

/// Key handling while the `@` file picker is open. Returns true when the
/// picker should close.
fn handle_mention_key(state: &mut TuiState, code: KeyCode) -> bool {
    match code {
        KeyCode::Enter | KeyCode::Tab => {
            if let Some(picker) = state.mention.take() {
                let applied = picker.apply_to(&state.input);
                state.set_composer_text(applied);
            }
            return true;
        }
        KeyCode::Esc => return true,
        _ => {}
    }
    let Some(picker) = state.mention.as_mut() else {
        return true;
    };
    match code {
        KeyCode::Up => picker.move_sel(-1),
        KeyCode::Down => picker.move_sel(1),
        KeyCode::Char(c) => {
            // Mentions complete at end-of-input: the filter text always
            // lands at the end, so keep the cursor parked there while
            // the picker is open. Direct field write (not
            // composer_move_end(), a &mut self method) so it compiles
            // while `picker` borrows state.mention; semantics are
            // identical.
            state.input.push(c);
            state.input_cursor = state.input.chars().count();
            picker.input.push(c);
            picker.requery();
        }
        KeyCode::Backspace => {
            state.input.pop();
            // Direct field write, as above (picker borrow in scope).
            state.input_cursor = state.input.chars().count();
            picker.input.pop();
            if state.input.len() <= picker.anchor {
                return true; // backspaced over the `@`: cancel the mention
            }
            picker.requery();
        }
        _ => {}
    }
    false
}

/// Arrow keys in the main composer (and Ctrl+arrows via the Ctrl block). Returns
/// true when an arrow was owned here, even at an edge - the caller must not let it
/// fall through. Overlays own the keyboard while open and handle their own arrows.
///
/// - Left/Right/Home/End/Delete move the cursor; Up/Down move vertically
///   in a multi-line draft, otherwise recall submitted messages (past the newest
///   entry restores the saved draft).
fn handle_composer_arrow(state: &mut TuiState, code: KeyCode) -> bool {
    match code {
        KeyCode::Left => state.composer_move_left(),
        KeyCode::Right => state.composer_move_right(),
        KeyCode::Home => state.composer_move_home(),
        KeyCode::End => state.composer_move_end(),
        KeyCode::Delete => state.composer_delete(),
        KeyCode::Up => {
            if !state.composer_move_vertical(-1) {
                state.composer_history_up();
            }
        }
        KeyCode::Down => {
            if !state.composer_move_vertical(1) {
                state.composer_history_down();
            }
        }
        _ => return false,
    }
    true
}

fn tui_loop(
    terminal: &mut DefaultTerminal,
    state: &mut TuiState,
    session: Arc<Session>,
    tx: &std::sync::mpsc::Sender<TuiEvent>,
    rx: &std::sync::mpsc::Receiver<TuiEvent>,
    running: &Arc<AtomicBool>,
) -> Result<(), Box<dyn std::error::Error>> {
    refresh_tabs(state, &session);
    loop {
        if !running.load(Ordering::SeqCst) || state.shutting_down {
            break;
        }
        // Drain only the visible run's follow-up. This covers the case
        // where a busy run finished while its tab was in the background:
        // its queue stayed keyed to that run, and switching back makes it
        // the visible run again. Other runs' queues stay parked.
        drain_queued_message(state, &session, tx);

        while let Ok(ev) = rx.try_recv() {
            match ev {
                TuiEvent::Model { run_id, ev: me } => {
                    // A model stream belongs to exactly one run. Events
                    // from a background tab never touch the visible
                    // transcript: the stream tag proves ownership, and an
                    // untagged event is only accepted when it arrived on
                    // the visible run's own thread.
                    let owned = match run_id {
                        Some(rid) => rid == state.session_id,
                        None => false,
                    };
                    if owned {
                        state.handle_model_event(me);
                    }
                }
                TuiEvent::Runtime(re) => state.handle_runtime_event(&re),
                TuiEvent::TurnComplete { run_id } => {
                    // Steering that arrived after the turn's last boundary
                    // was never delivered: fold it into the queued
                    // follow-up so it isn't silently lost. It goes out
                    // with the next turn instead of redirecting this one.
                    for s in session.drain_steers() {
                        let q = state.take_queued_for(&run_id).unwrap_or_default();
                        state.queue_message(
                            &run_id,
                            if q.is_empty() { s } else { format!("{q}\n{s}") },
                        );
                    }
                    // `session_id` follows the visible tab; a completion
                    // for any other run belongs to a background tab: badge
                    // it and notify instead of touching the visible input.
                    if crate::notify::should_notify(&run_id, &state.session_id) {
                        state.on_background_turn_complete(&run_id);
                        let summary = crate::notify::summarize_turn(
                            state.blocks.iter().rev().find_map(|b| match &b.kind {
                                BlockKind::AssistantMessage(t) => Some(t.as_str()),
                                _ => None,
                            }),
                            state.turns_completed,
                        );
                        let label = state
                            .title
                            .clone()
                            .unwrap_or_else(|| state.session_id.clone());
                        crate::notify::emit_turn_notification(&label, &summary);
                        refresh_tabs(state, &session);
                    } else {
                        state.on_turn_complete(true);
                        // Verification gate: a finished turn that claims a
                        // result no tool in this turn produced gets an amber
                        // note under its answer. Text-only, no extra model
                        // call, and it never edits what the agent said.
                        state.apply_verify_gate();
                        state.record_recurrences();
                        session.reset_cancel();
                        // A message typed while the turn ran goes out now,
                        // to the currently selected run.
                        drain_queued_message(state, &session, tx);
                        // Titles/busy badges may have changed.
                        refresh_tabs(state, &session);
                        // Automatic reflection: every `auto_turns`
                        // completed turns, when the loop is on. Reads
                        // fresh config so a mid-session `/reflect on`
                        // takes effect without a restart. The pass runs
                        // on a worker thread; results arrive as
                        // ReflectDone and never touch the turn machinery.
                        maybe_auto_reflect(state, tx);
                        // Repaint now: the completion gate just flipped
                        // (ready, activity word, tab badges). Without this the
                        // composer kept showing "Thinking..." until the next
                        // key, because this arm's last draw ran before the
                        // turn finished.
                        state.tick();
                        terminal.draw(|f| render(state, f))?;
                    }
                }
                TuiEvent::ReflectDone {
                    summary,
                    pending,
                    from_command,
                } => {
                    // A reflection pass finished on its worker thread. The
                    // main turn - if one is running - is untouched: this arm
                    // never writes active_run, ready, or the input line.
                    state.reflect_running = false;
                    // Command-originated passes report into the originating
                    // command's result block, so the late async output is
                    // preserved as the command's result instead of bare
                    // status lines. Automatic passes keep the old
                    // status-line behavior.
                    let mut cmd_lines: Vec<String> = Vec::new();
                    for line in summary.lines() {
                        cmd_lines.push(line.to_string());
                    }
                    if !pending.is_empty() {
                        state.pending_reflect = Some(pending);
                        cmd_lines.push(
                            "reflection proposals await approval: [y] approve all  [n] deny all"
                                .to_string(),
                        );
                    }
                    if from_command {
                        append_cmd_output(state, "/reflect", cmd_lines);
                    } else {
                        for line in cmd_lines {
                            state.add_status(line);
                        }
                    }
                }
                TuiEvent::UpdateAvailable { tag } => {
                    // Background update probe: only the splash reads it.
                    state.update_hint = Some(tag);
                }
                TuiEvent::BgDone { task_id, result } => {
                    // A background task finished: record the terminal state,
                    // hand the result back into the transcript as a labeled
                    // block, and ping the operator (bell + notify-send, the
                    // same mechanism as turn-complete notifications). The
                    // main turn - if one is running - is untouched: this arm
                    // never writes active_run, ready, or the input line.
                    let finished = state
                        .bg_tasks
                        .iter_mut()
                        .find(|t| t.id == task_id)
                        .map(|t| {
                            let (output, ok) = match result {
                                Ok(text) => (text, true),
                                Err(err) => (err, false),
                            };
                            if ok {
                                t.finish(output.clone());
                            } else {
                                t.fail(output.clone());
                            }
                            // Settle any steps still marked running: the
                            // task is over, so they are too.
                            for s in t.steps.iter_mut() {
                                if s.status == activity::StepStatus::Running {
                                    s.finish(ok);
                                }
                            }
                            (t.label.clone(), output, ok)
                        });
                    if let Some((label, output, ok)) = finished {
                        state.blocks.push(TranscriptBlock {
                            kind: BlockKind::BgResult {
                                task_id,
                                label: label.clone(),
                                output: output.clone(),
                                ok,
                            },
                        });
                        state.scroll_to_bottom();
                        let summary = if ok {
                            format!("bg-{task_id} done - {}", bg::summary_line(&output))
                        } else {
                            format!("bg-{task_id} failed - {}", bg::summary_line(&output))
                        };
                        crate::notify::emit_turn_notification(
                            &format!("background task bg-{task_id}"),
                            &summary,
                        );
                    }
                }
                TuiEvent::Error { run_id, msg } => {
                    if run_id != state.session_id {
                        // A background run failed: badge its tab and move
                        // on. The visible session's error state is its own.
                        state.on_background_turn_complete(&run_id);
                        state.tabs.set_attention(&run_id, true);
                        state.attention_note = Some(format!("background run failed: {msg}"));
                        continue;
                    }
                    state.blocks.push(TranscriptBlock {
                        kind: BlockKind::Status(format!("error: {msg}")),
                    });
                    // Mark the in-flight tool card failed with the error
                    // text so the failure detail lives on the card, not
                    // just in a status line.
                    if let Some(block) = state
                        .blocks
                        .iter_mut()
                        .rev()
                        .find(|b| matches!(&b.kind, BlockKind::ToolCall { ok: None, .. }))
                    {
                        if let BlockKind::ToolCall {
                            ok,
                            error,
                            tokens,
                            expanded,
                            ..
                        } = &mut block.kind
                        {
                            *ok = Some(false);
                            *error = Some(msg.clone());
                            // Failed cards expand by default so the
                            // failure detail is visible without a click.
                            *expanded = true;
                            *tokens = Some(state.tokens_used + state.turn_estimate);
                        }
                    }
                    state.ready = true;
                    state.active_run = None;
                    drain_queued_message(state, &session, tx);
                }
                TuiEvent::Canceled { run_id } => {
                    if run_id != state.session_id {
                        // An interrupt racing a tab switch: the cancel
                        // belongs to the background tab, not the visible
                        // one.
                        state.on_background_turn_complete(&run_id);
                        state.tabs.set_attention(&run_id, true);
                        state.attention_note = Some("background run interrupted".to_string());
                        continue;
                    }
                    // Honest report: the run was stopped by the user, and the
                    // ledger holds the partial transcript so it can be resumed.
                    state.ready = true;
                    state.interrupt_armed_at = None;
                    state.interrupted = false;
                    state.status_line = "interrupted".to_string();
                    state.blocks.push(TranscriptBlock {
                        kind: BlockKind::Status(
                            "interrupted \u{2014} run stopped, transcript saved".to_string(),
                        ),
                    });
                    state.active_run = None;
                    // The user stopped the work; do not surprise them by
                    // firing a queued message. Say it was dropped.
                    if state.take_queued().is_some() {
                        state.blocks.push(TranscriptBlock {
                            kind: BlockKind::Status("interrupted - dropped queued message".into()),
                        });
                    }
                    // Clear the token so the next turn starts clean.
                    session.reset_cancel();
                }
            }
        }

        state.tick();
        // Real terminal size before any layout decision: the sidebar
        // split, the inline todo card, and the transcript tail hint all
        // read `state.term_width`.
        state.term_width = terminal.size().map(|s| s.width).unwrap_or(80);
        refresh_todos(state, &session);
        terminal.draw(|f| render(state, f))?;

        if event::poll(Duration::from_millis(100))? {
            let event = event::read()?;
            // Bracketed paste (drag-drop, clipboard): insert the text
            // literally into the composer. Pasted text is never treated as
            // keystrokes, so a leading `/` from a dropped absolute path
            // can't open the command palette.
            if let CtEvent::Paste(text) = event {
                // A paste is the draft, not a command name: the suggestion
                // list would only cover what was just dropped in.
                state.palette = None;
                if !state.is_inputting {
                    state.is_inputting = true;
                }
                state.composer_insert_str(&text);
                state.tick();
                terminal.draw(|f| render(state, f))?;
                continue;
            }
            if let CtEvent::Mouse(me) = &event {
                // Fullscreen overlays own the screen: clicks must not
                // reach the tab bar or transcript behind them (their
                // tab geometry was cleared in `render`, so tab clicks
                // would already miss; swallow here so block toggles
                // behind them cannot fire either).
                if state.history.is_some()
                    || state.permissions.is_some()
                    || state.models.is_some()
                    || state.providers.is_some()
                    || state.panel.is_some()
                    || state.editor.is_some()
                    || state.inline_select.is_some()
                    || state.show_shortcuts
                    || state.img.preview.is_some()
                {
                    continue;
                }
                // Popups drawn over the transcript (timeline, mention picker,
                // palette) own the mouse while open, so a click on them must not
                // toggle the transcript block behind them - `img.view` still holds the
                // body geometry. They are keyboard-driven, so swallow.
                if state.timeline.is_some() || state.mention.is_some() || state.palette.is_some() {
                    continue;
                }
                // Mouse wheel scrolls the transcript; other event kinds fall through
                // to the blocks below.
                match me.kind {
                    MouseEventKind::ScrollUp => {
                        state.scroll_up(3);
                        state.tick();
                        terminal.draw(|f| render(state, f))?;
                        continue;
                    }
                    MouseEventKind::ScrollDown => {
                        state.scroll_down(3);
                        state.tick();
                        terminal.draw(|f| render(state, f))?;
                        continue;
                    }
                    _ => {}
                }
                // Left-click: tab bar first (switch tab / `+` for a new
                // one), then collapsible transcript block headers,
                // opencode-style. The sidebar overlay covers the
                // body's right edge, so clicks while it is open must
                // not toggle blocks behind it; tab-bar clicks (top
                // row, above the body) still work.
                if matches!(me.kind, MouseEventKind::Down(MouseButton::Left)) {
                    let handled = click_tab_bar(state, &session, me.column, me.row)
                        || (!state.sidebar_overlay_open()
                            && (jump_to_latest_at_click(state, me.column, me.row)
                                || toggle_block_at_click(state, me.column, me.row)));
                    if handled {
                        state.tick();
                        terminal.draw(|f| render(state, f))?;
                    }
                }
                continue;
            }
            if let CtEvent::Key(key) = event {
                if key.kind != KeyEventKind::Press {
                    continue;
                }
                if state.secrets_form.is_some() {
                    // Secure form owns the keyboard: keys go to the
                    // masked form, never to the composer or transcript.
                    // 'r' on the outcome step retries with a cleared
                    // value; Esc closes and drops the value.
                    let mut close = false;
                    if let Some(form) = state.secrets_form.as_mut() {
                        if form.step == crate::secrets_form::FormStep::Outcome
                            && matches!(key.code, KeyCode::Char('r'))
                            && !key
                                .modifiers
                                .contains(crossterm::event::KeyModifiers::CONTROL)
                        {
                            form.retry();
                        } else if let Some(fk) = secrets_form_key(key) {
                            close = form.on_key(fk);
                        }
                    }
                    if state
                        .secrets_form
                        .as_ref()
                        .map(|f| f.submit_ready)
                        .unwrap_or(false)
                    {
                        submit_secrets_form(state, &session);
                    }
                    if close {
                        state.secrets_form = None;
                    }
                    state.tick();
                    terminal.draw(|f| render(state, f))?;
                    continue;
                }
                if state.models.is_some() {
                    match key.code {
                        KeyCode::Char(c) => state.models_input.push(c),
                        KeyCode::Backspace => {
                            state.models_input.pop();
                        }
                        KeyCode::Up => state.models_move(-1),
                        KeyCode::Down => state.models_move(1),
                        // Esc steps back to the provider list (which is
                        // still open underneath); Esc there closes all.
                        KeyCode::Esc => {
                            state.models_close();
                        }
                        KeyCode::Enter => {
                            if let Some(row) = state.take_model_selection() {
                                // The row came from the provider's own
                                // live list, with the live context
                                // limit it reported, if any.
                                apply_model_switch(
                                    state,
                                    &session,
                                    &row.provider_id,
                                    &row.provider_label,
                                    &row.model_id,
                                    LiveModelCheck::Listed {
                                        context_limit: row.ctx.map(|c| c as u64),
                                    },
                                );
                            }
                        }
                        _ => {}
                    }
                    state.tick();
                    terminal.draw(|f| render(state, f))?;
                    continue;
                }
                if state.providers.is_some() {
                    match key.code {
                        KeyCode::Char(c) => state.providers_input.push(c),
                        KeyCode::Backspace => {
                            state.providers_input.pop();
                        }
                        KeyCode::Up => state.providers_move(-1),
                        KeyCode::Down => state.providers_move(1),
                        KeyCode::Esc => state.providers_close(),
                        KeyCode::Enter => {
                            let sel = state.providers_sel;
                            let target = state.filtered_providers().get(sel).cloned();
                            if let Some(p) = target {
                                // Drill in: the models view is scoped to
                                // this provider only, and the list is the
                                // provider's own answer fetched now, so
                                // Enter is the one place this command
                                // waits on the network.
                                let data_dir = crate::terminal::data_dir();
                                match live::find(&data_dir, &p.provider_id) {
                                    Some(live_provider) => match live_provider.models(&data_dir) {
                                        Ok(models) if !models.is_empty() => {
                                            let rows: Vec<ModelRow> = models
                                                .into_iter()
                                                .map(|m| ModelRow {
                                                    provider_id: p.provider_id.clone(),
                                                    provider_label: p.provider_label.clone(),
                                                    model_id: m.id,
                                                    ctx: m
                                                        .context_limit
                                                        .map(|c| c.min(u32::MAX as u64) as u32),
                                                })
                                                .collect();
                                            state.models = Some(rows);
                                            state.models_input.clear();
                                            state.models_sel = 0;
                                        }
                                        Ok(_) => state.add_status(format!(
                                            "{} listed no models",
                                            p.provider_label
                                        )),
                                        Err(e) => state.add_status(format!(
                                            "{}: could not list models ({})",
                                            p.provider_label,
                                            e.kind()
                                        )),
                                    },
                                    None => state.add_status(format!(
                                        "{} has no key on file any more",
                                        p.provider_label
                                    )),
                                }
                            }
                        }
                        _ => {}
                    }
                    state.tick();
                    terminal.draw(|f| render(state, f))?;
                    continue;
                }
                if state.permissions.is_some() {
                    let mut close = false;
                    let mut action = PermissionsKeyAction::None;
                    if let Some(panel) = state.permissions.as_mut() {
                        match key.code {
                            KeyCode::Esc => close = true,
                            KeyCode::Up => panel.move_sel(-1),
                            KeyCode::Down => panel.move_sel(1),
                            KeyCode::Char(' ')
                                if !key
                                    .modifiers
                                    .contains(crossterm::event::KeyModifiers::CONTROL) =>
                            {
                                action = PermissionsKeyAction::Cycle(panel.cycle_selected());
                            }
                            KeyCode::Char('r')
                                if !key
                                    .modifiers
                                    .contains(crossterm::event::KeyModifiers::CONTROL) =>
                            {
                                action = PermissionsKeyAction::Clear(panel.clear_selected());
                            }
                            KeyCode::Char('s')
                                if !key
                                    .modifiers
                                    .contains(crossterm::event::KeyModifiers::CONTROL) =>
                            {
                                action = PermissionsKeyAction::Save;
                            }
                            KeyCode::Char(c)
                                if !key
                                    .modifiers
                                    .contains(crossterm::event::KeyModifiers::CONTROL) =>
                            {
                                panel.input.push(c);
                            }
                            KeyCode::Backspace => {
                                panel.input.pop();
                                panel.move_sel(0);
                            }
                            _ => {}
                        }
                    }
                    match action {
                        PermissionsKeyAction::Cycle(Some((cap, decision))) => {
                            session.set_policy_decision(cap.clone(), decision);
                            state.add_status(format!(
                                "{} → {} (unsaved; s saves, Esc discards)",
                                cap.token(),
                                decision.as_str()
                            ));
                        }
                        PermissionsKeyAction::Clear(Some((cap, decision))) => {
                            session.set_policy_decision(cap.clone(), decision);
                            state.add_status(format!(
                                "{} reset to {} (the tool selection's decision)",
                                cap.token(),
                                decision.as_str()
                            ));
                        }
                        PermissionsKeyAction::Save => {
                            save_policy_file(state, &session);
                        }
                        _ => {}
                    }
                    if close {
                        // Closing without saving keeps whatever the panel
                        // already pushed into the live session: those edits
                        // are real decisions the user made, and silently
                        // undoing them would be worse than the unsaved
                        // warning already printed.
                        state.permissions = None;
                        state.add_status(
                            "permissions closed (unsaved rules stay active this session)".into(),
                        );
                    }
                    state.tick();
                    terminal.draw(|f| render(state, f))?;
                    continue;
                }
                if state.history.is_some() {
                    // Inline rename captures everything except Esc/Enter.
                    if state.history_rename.is_some() {
                        match key.code {
                            KeyCode::Esc => {
                                state.history_rename = None;
                            }
                            KeyCode::Enter => {
                                if let Some((id, buf)) = state.history_rename.take() {
                                    let title = buf.trim().to_string();
                                    if title.is_empty() {
                                        state.add_status(
                                            "rename: empty title, kept the old one".into(),
                                        );
                                    } else {
                                        let ev = pantheon_api::events::Event::SessionTitled {
                                            run_id: id.clone(),
                                            title: title.clone(),
                                            model: "user".into(),
                                            source: "manual".into(),
                                        };
                                        match session.supervisor.emit(ev) {
                                            Ok(()) => {
                                                if id == state.session_id {
                                                    state.title = Some(title.clone());
                                                }
                                                if let Ok(runs) =
                                                    session.supervisor.ledger_list_runs(50)
                                                {
                                                    state.history = Some(
                                                        pantheon_storage::Ledger::pin_home_first(
                                                            runs,
                                                        ),
                                                    );
                                                }
                                                state.add_status(format!(
                                                    "renamed \u{201c}{title}\u{201d}"
                                                ));
                                            }
                                            Err(e) => state.add_status(format!("rename: {e}")),
                                        }
                                    }
                                }
                            }
                            KeyCode::Char(c) => {
                                if let Some((_, buf)) = state.history_rename.as_mut() {
                                    buf.push(c);
                                }
                            }
                            KeyCode::Backspace => {
                                if let Some((_, buf)) = state.history_rename.as_mut() {
                                    buf.pop();
                                }
                            }
                            _ => {}
                        }
                        state.tick();
                        terminal.draw(|f| render(state, f))?;
                        continue;
                    }
                    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
                    match key.code {
                        // Delete the selected session (ctrl+d). The home
                        // session is ledger-protected; deleting the live
                        // session's row keeps the live state going.
                        KeyCode::Char('d') if ctrl => {
                            let sel = state.history_sel;
                            let target = state.filtered_history().get(sel).cloned();
                            if let Some((id, ..)) = target {
                                let live = id == state.session_id;
                                match session.supervisor.ledger_delete_run(&id) {
                                    Ok(_) => {
                                        if let Ok(runs) = session.supervisor.ledger_list_runs(50) {
                                            state.history = Some(
                                                pantheon_storage::Ledger::pin_home_first(runs),
                                            );
                                        }
                                        state.history_move(0);
                                        state.add_status(if live {
                                            format!("deleted {id} (live session continues)")
                                        } else {
                                            format!("deleted {id}")
                                        });
                                    }
                                    Err(e) => state.add_status(format!("delete: {e}")),
                                }
                            }
                        }
                        // Rename the selected session inline (ctrl+r).
                        KeyCode::Char('r') if ctrl => {
                            let sel = state.history_sel;
                            let target = state.filtered_history().get(sel).cloned();
                            if let Some((id, _, _, title, ..)) = target {
                                state.history_rename = Some((id, title.unwrap_or_default()));
                            }
                        }
                        // Toggle all-projects vs this-project-only (ctrl+a).
                        KeyCode::Char('a') if ctrl => {
                            state.history_all_projects = !state.history_all_projects;
                            state.history_sel = 0;
                        }
                        KeyCode::Char(c) => state.history_input.push(c),
                        KeyCode::Backspace => {
                            state.history_input.pop();
                        }
                        KeyCode::Up => state.history_move(-1),
                        KeyCode::Down => state.history_move(1),
                        KeyCode::Esc => state.history_close(),
                        KeyCode::Enter => {
                            if let Some(id) = state.take_history_selection() {
                                // Switch the run: reopen a terminal run and
                                // rebuild the transcript from the ledger.
                                // Compare against the selected session, not
                                // the run the loop opened on.
                                switch_to_run(state, &session, &id, "resumed");
                                refresh_tabs(state, &session);
                            }
                        }
                        _ => {}
                    }
                    state.tick();
                    terminal.draw(|f| render(state, f))?;
                    continue;
                }
                if state.editor.is_some() {
                    handle_editor_key(state, &session, tx, key);
                    state.tick();
                    terminal.draw(|f| render(state, f))?;
                    continue;
                }
                if state.form_fill.is_some() {
                    // Form fill modal: the composer collects one field at
                    // a time. Enter validates + advances (submits on the
                    // last field), Esc cancels, everything else types.
                    match key.code {
                        KeyCode::Esc => {
                            state.form_fill = None;
                            state.clear_composer();
                            state.is_inputting = false;
                            state.status_line = "form cancelled".into();
                        }
                        KeyCode::Enter => {
                            advance_form_fill(state, &session);
                        }
                        // Form fields are single-line composer text, so
                        // the composer cursor applies here too; Up/Down
                        // stay unbound (no field list to move through in
                        // this arm).
                        KeyCode::Left => state.composer_move_left(),
                        KeyCode::Right => state.composer_move_right(),
                        KeyCode::Home => state.composer_move_home(),
                        KeyCode::End => state.composer_move_end(),
                        KeyCode::Delete => state.composer_delete(),
                        KeyCode::Backspace => {
                            state.composer_backspace();
                        }
                        KeyCode::Char(c) => {
                            state.composer_insert_char(c);
                        }
                        _ => {}
                    }
                    state.tick();
                    terminal.draw(|f| render(state, f))?;
                    continue;
                }
                if state.rewind_offer.is_some() {
                    // Explicit confirm: y rewinds, n/Esc dismisses.
                    match key.code {
                        KeyCode::Char('y') | KeyCode::Char('Y') => do_rewind(state, &session),
                        KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                            state.rewind_offer = None;
                            state.status_line = "ready".into();
                        }
                        _ => {}
                    }
                    state.tick();
                    terminal.draw(|f| render(state, f))?;
                    continue;
                }
                if state.search.is_some() {
                    // The search panel owns the keyboard: every printable
                    // character refines the query (no modifier juggling to
                    // type again), Enter jumps and closes, n/N walk hits
                    // without reopening.
                    let mut recompute = false;
                    let mut jump = false;
                    let mut close = false;
                    match key.code {
                        KeyCode::Esc => close = true,
                        KeyCode::Enter => {
                            jump = true;
                            close = true;
                        }
                        KeyCode::Up => {
                            if let Some(p) = state.search.as_mut() {
                                p.move_sel(-1);
                            }
                        }
                        KeyCode::Down => {
                            if let Some(p) = state.search.as_mut() {
                                p.move_sel(1);
                            }
                        }
                        KeyCode::Char('n') | KeyCode::Char('N')
                            if key.modifiers.contains(KeyModifiers::CONTROL) =>
                        {
                            if let Some(p) = state.search.as_mut() {
                                p.move_sel(1);
                            }
                        }
                        KeyCode::Char('p') | KeyCode::Char('P')
                            if key.modifiers.contains(KeyModifiers::CONTROL) =>
                        {
                            if let Some(p) = state.search.as_mut() {
                                p.move_sel(-1);
                            }
                        }
                        KeyCode::Backspace => {
                            if let Some(p) = state.search.as_mut() {
                                p.query.pop();
                            }
                            recompute = true;
                        }
                        KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                            if let Some(p) = state.search.as_mut() {
                                p.query.push(c);
                            }
                            recompute = true;
                        }
                        _ => {}
                    }
                    if recompute {
                        let query = state
                            .search
                            .as_ref()
                            .map(|p| p.query.clone())
                            .unwrap_or_default();
                        if let Some(p) = state.search.as_mut() {
                            p.set_query(&state.blocks, &query);
                        }
                    }
                    if jump {
                        if let Some(p) = state.search.as_ref() {
                            state.jump_to_block = p.current();
                        }
                    }
                    if close {
                        if let Some(p) = state.search.take() {
                            state.last_search = Some(p);
                        }
                        state.status_line = "ready".into();
                    }
                    state.tick();
                    terminal.draw(|f| render(state, f))?;
                    continue;
                }
                if state.timeline.is_some() {
                    let n = timeline::build_turns(&state.blocks).len();
                    match key.code {
                        KeyCode::Up => {
                            if let Some(nav) = state.timeline.as_mut() {
                                nav.move_sel(-1, n);
                            }
                        }
                        KeyCode::Down => {
                            if let Some(nav) = state.timeline.as_mut() {
                                nav.move_sel(1, n);
                            }
                        }
                        KeyCode::Enter => {
                            let target = state.timeline.as_ref().and_then(|nav| {
                                timeline::build_turns(&state.blocks)
                                    .get(nav.sel())
                                    .map(|t| t.block_start)
                            });
                            state.timeline = None;
                            // Read-only jump: the viewport moves, the
                            // transcript does not.
                            state.jump_to_block = target;
                            state.status_line = "ready".into();
                        }
                        KeyCode::Esc | KeyCode::F(2) => {
                            state.timeline = None;
                        }
                        _ => {}
                    }
                    state.tick();
                    terminal.draw(|f| render(state, f))?;
                    continue;
                }
                if state.show_shortcuts {
                    // The overlay owns the keyboard while open: Esc/?/q
                    // dismiss, everything else is swallowed so stray
                    // keystrokes never reach the composer or scroll the
                    // transcript behind it.
                    match key.code {
                        KeyCode::Esc
                        | KeyCode::Char('?')
                        | KeyCode::Char('q')
                        | KeyCode::Char('Q') => {
                            state.show_shortcuts = false;
                        }
                        _ => {}
                    }
                    state.tick();
                    terminal.draw(|f| render(state, f))?;
                    continue;
                }
                if state.mention.is_some() {
                    // The `@` file picker owns the keyboard while open:
                    // type to filter, Up/Down or Tab to move, Enter to
                    // insert, Esc to cancel.
                    let done = handle_mention_key(state, key.code);
                    if done {
                        state.mention = None;
                    }
                    state.tick();
                    terminal.draw(|f| render(state, f))?;
                    continue;
                }
                if state.panel.is_some() {
                    // Structured panels own the keyboard: Up/Down move, space
                    // or Enter runs the row's action, Esc closes.
                    let mut close = false;
                    let mut activate = false;
                    if let Some(panel) = state.panel.as_mut() {
                        match key.code {
                            KeyCode::Esc => close = true,
                            KeyCode::Up => panel.move_sel(-1),
                            KeyCode::Down => panel.move_sel(1),
                            KeyCode::Home => panel.sel = 0,
                            KeyCode::End => panel.sel = panel.rows.len().saturating_sub(1),
                            KeyCode::Enter | KeyCode::Char(' ') => activate = true,
                            _ => {}
                        }
                    }
                    if close {
                        // Esc leaves one level: from a harness's sessions
                        // back to the harness list, and from that list to the
                        // transcript. A session row's action is what says
                        // which level this panel is.
                        let in_session_list = state.panel.as_ref().is_some_and(|p| {
                            p.rows.iter().any(|r| {
                                r.action
                                    .as_deref()
                                    .is_some_and(|a| a.starts_with("import:"))
                            })
                        });
                        state.panel = if in_session_list {
                            Some(import_sources_panel(&session))
                        } else {
                            None
                        };
                    } else if activate {
                        let row = state
                            .panel
                            .as_ref()
                            .and_then(|p| p.rows.get(p.sel))
                            .cloned();
                        if let Some(row) = row {
                            // `/import` rows carry a harness or a session
                            // index; both hand off to the same paths the
                            // typed form uses, so the panel and `/import`
                            // cannot diverge.
                            let action = row.action.clone().unwrap_or_default();
                            if let Some(name) = action.strip_prefix("source:") {
                                if let Some(source) = import::SourceKind::parse(name) {
                                    state.panel = Some(import_sessions_panel(source, &session));
                                }
                            } else if let Some(rest) = action.strip_prefix("import:") {
                                let picked = rest.rsplit_once(':').and_then(|(name, index)| {
                                    import::SourceKind::parse(name).map(|s| (s, index.to_string()))
                                });
                                match picked {
                                    Some((source, index)) => {
                                        state.panel = None;
                                        let home = std::env::var_os("HOME")
                                            .map(PathBuf::from)
                                            .unwrap_or_default();
                                        do_import_from(state, &session, tx, source, &index, &home);
                                    }
                                    None => apply_panel_action(state, &row),
                                }
                            } else {
                                apply_panel_action(state, &row);
                            }
                        }
                    }
                    state.tick();
                    terminal.draw(|f| render(state, f))?;
                    continue;
                }
                if state.inline_select.is_some() {
                    // Inline selectors own the keyboard: Up/Down move, number
                    // keys jump, Enter applies, Esc closes. The transcript and
                    // composer stay in place underneath.
                    let mut chosen: Option<usize> = None;
                    let mut close = false;
                    if let Some(select) = state.inline_select.as_mut() {
                        match key.code {
                            KeyCode::Up => select.move_sel(-1),
                            KeyCode::Down => select.move_sel(1),
                            KeyCode::Esc => close = true,
                            KeyCode::Enter => chosen = Some(select.sel),
                            KeyCode::Char(c)
                                if ('1'..='9').contains(&c)
                                    && (c as usize - '0' as usize) <= select.options.len() =>
                            {
                                chosen = Some(c as usize - '0' as usize - 1);
                            }
                            _ => {}
                        }
                    }
                    if close {
                        state.inline_select = None;
                    } else if let Some(index) = chosen {
                        let open = state.inline_select.take();
                        if let Some(select) = open.as_ref() {
                            if let Some(option) = select.options.get(index).cloned() {
                                apply_inline_selection(state, &session, select, &option);
                            }
                        }
                    }
                    state.tick();
                    terminal.draw(|f| render(state, f))?;
                    continue;
                }
                if state.arg_complete.is_some() {
                    // `/model ` completion owns the keyboard while open:
                    // Up/Down pick, Enter inserts into the composer, Tab moves
                    // to the next candidate, typing narrows, Esc closes.
                    // Nothing runs here - the operator still gets to edit.
                    let mut close = false;
                    let mut insert: Option<String> = None;
                    let mut edit: Option<String> = None;
                    if let Some(mc) = state.arg_complete.as_mut() {
                        let (_, _, prefix) = arg_completion_query(&state.input).unwrap_or((
                            mc.command,
                            None,
                            String::new(),
                        ));
                        match key.code {
                            KeyCode::Esc => close = true,
                            KeyCode::Up => mc.sel = mc.sel.saturating_sub(1),
                            KeyCode::Down | KeyCode::Tab => {
                                let n = mc.filtered(&prefix).len();
                                if n > 0 {
                                    mc.sel = (mc.effective_sel(&prefix) + 1) % n;
                                }
                            }
                            KeyCode::Enter => insert = mc.insert_text(&prefix),
                            KeyCode::Char(c) => {
                                let mut text = state.input.clone();
                                text.push(c);
                                edit = Some(text);
                                mc.sel = 0;
                            }
                            KeyCode::Backspace => {
                                let mut text = state.input.clone();
                                text.pop();
                                if arg_completion_query(&text).is_none() {
                                    close = true;
                                }
                                edit = Some(text);
                                mc.sel = 0;
                            }
                            _ => {}
                        }
                    }
                    if let Some(text) = edit {
                        state.set_composer_text(text);
                    } else if let Some(text) = insert {
                        state.set_composer_text(text);
                        state.arg_complete = None;
                    } else if close {
                        state.arg_complete = None;
                    }
                    state.tick();
                    terminal.draw(|f| render(state, f))?;
                    continue;
                }
                if state.palette.is_some() {
                    // The `/` command palette suggests over what was typed:
                    // Up/Down move, Enter completes the selected command
                    // and a second Enter runs it, Tab inserts it into the
                    // composer, Esc dismisses, and text that cannot name a
                    // command goes back to the composer below instead of
                    // being filtered on.
                    let mut run_cmd: Option<String> = None;
                    let mut insert_cmd: Option<String> = None;
                    let mut esc_typed: Option<String> = None;
                    let mut sync_text: Option<String> = None;
                    if let Some(p) = state.palette.as_mut() {
                        // Mirror the filter into the composer while the
                        // palette owns the keys, so the prompt line shows
                        // what was typed: the docked palette has no search
                        // box of its own. Only when the composer is empty
                        // or already holds the old filter, so a paste that
                        // landed in the composer mid-filter is never
                        // overwritten with it.
                        let mirror =
                            state.input.is_empty() || state.input == format!("/{}", p.input);
                        match key.code {
                            // Esc dismisses the list and keeps what was
                            // typed: the popup never owned the composer's
                            // text, so handing it back loses nothing.
                            KeyCode::Esc => {
                                esc_typed = Some(p.input.clone());
                                state.palette = None;
                            }
                            KeyCode::Enter => {
                                match PaletteState::enter_action(&p.input, &p.filtered(), p.sel) {
                                    PaletteEnter::Run(cmd) => {
                                        run_cmd = Some(cmd);
                                        state.palette = None;
                                    }
                                    PaletteEnter::Complete(bare) => {
                                        // First Enter: the completed name
                                        // lands in the filter and the
                                        // composer, and the palette stays
                                        // open on it. The selection
                                        // re-points at the completed row in
                                        // the re-filtered list, so the
                                        // second Enter runs exactly what
                                        // the box shows.
                                        p.input = bare.trim_start_matches('/').to_string();
                                        let again = p.filtered();
                                        p.sel = again
                                            .iter()
                                            .position(|(n, _)| {
                                                n.split_whitespace()
                                                    .next()
                                                    .unwrap_or(n.as_str())
                                                    .eq_ignore_ascii_case(&bare)
                                            })
                                            .unwrap_or(0);
                                        if mirror {
                                            sync_text = Some(format!("/{}", p.input));
                                        }
                                    }
                                    PaletteEnter::None => {
                                        state.palette = None;
                                    }
                                }
                            }
                            // Tab completes instead of executing: the pick lands
                            // in the composer so arguments can be typed, and a
                            // command that takes arguments gets a trailing space
                            // (`takes_args`) so a second Tab completes them.
                            KeyCode::Tab => {
                                let matches = p.filtered();
                                insert_cmd = matches.get(p.sel).map(|(name, _)| {
                                    let bare =
                                        name.split_whitespace().next().unwrap_or(name.as_str());
                                    if takes_args(bare) {
                                        format!("{bare} ")
                                    } else {
                                        bare.to_string()
                                    }
                                });
                                if insert_cmd.is_some() {
                                    state.palette = None;
                                }
                            }
                            KeyCode::Up => p.move_sel(-1),
                            KeyCode::Down => p.move_sel(1),
                            KeyCode::Backspace => {
                                if p.input.is_empty() {
                                    // The empty filter is the browse list;
                                    // backspacing out of it closes the popup
                                    // instead of trapping the keys behind it.
                                    state.palette = None;
                                } else {
                                    p.input.pop();
                                    p.sel = 0;
                                    if mirror {
                                        sync_text = Some(format!("/{}", p.input));
                                    }
                                }
                            }
                            KeyCode::Char(c) => {
                                p.input.push(c);
                                p.sel = 0;
                                if mirror {
                                    sync_text = Some(format!("/{}", p.input));
                                }
                            }
                            _ => {}
                        }
                    }
                    if let Some(text) = sync_text {
                        state.set_composer_text(text);
                        state.is_inputting = true;
                    }
                    if let Some(typed) = esc_typed {
                        if !typed.is_empty() && state.input.is_empty() {
                            state.set_composer_text(format!("/{typed}"));
                        }
                    }
                    // The popup is a suggestion list, not a mode: once the
                    // typed text cannot name a command - a path, a word with
                    // a space in it, a name nothing matches - it returns to
                    // the composer and the next keystroke is ordinary text.
                    // Nothing is lost and no key is trapped.
                    let hand_back = state.palette.as_ref().and_then(|p| p.hand_back());
                    if let Some(text) = hand_back {
                        state.palette = None;
                        // A paste can land in the composer while the popup
                        // is open: never overwrite a draft with the filter.
                        if state.input.is_empty() {
                            state.set_composer_text(text);
                        }
                        state.is_inputting = true;
                        state.tick();
                        terminal.draw(|f| render(state, f))?;
                        continue;
                    }
                    if let Some(cmd) = insert_cmd {
                        state.set_composer_text(cmd);
                        state.is_inputting = true;
                        state.tick();
                        terminal.draw(|f| render(state, f))?;
                        continue;
                    }
                    if let Some(cmd) = run_cmd {
                        // A palette pick runs exactly like a typed slash
                        // command: same capture, same result block.
                        handle_slash(state, &session, &cmd, tx);
                        refresh_tabs(state, &session);
                    }
                    state.tick();
                    terminal.draw(|f| render(state, f))?;
                    continue;
                }
                if state.img.preview.is_some() {
                    // The image preview owns the keyboard while open:
                    // arrows pan, +/- zoom, [/] cycle images, q/Esc closes.
                    // Everything else is swallowed.
                    match key.code {
                        KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('Q') => {
                            let _ = state.img.close_preview();
                        }
                        KeyCode::Char('[') => cycle_preview_image(state, -1),
                        KeyCode::Char(']') => cycle_preview_image(state, 1),
                        KeyCode::Char('+') | KeyCode::Char('=') => zoom_preview(state, 1.25),
                        KeyCode::Char('-') | KeyCode::Char('_') => zoom_preview(state, 0.8),
                        KeyCode::Char('0') => {
                            if let Some(p) = state.img.preview.as_mut() {
                                p.zoom = 1.0;
                                p.pan_x = 0;
                                p.pan_y = 0;
                            }
                        }
                        KeyCode::Up => {
                            if let Some(p) = state.img.preview.as_mut() {
                                p.pan_y -= 2;
                            }
                        }
                        KeyCode::Down => {
                            if let Some(p) = state.img.preview.as_mut() {
                                p.pan_y += 2;
                            }
                        }
                        KeyCode::Left => {
                            if let Some(p) = state.img.preview.as_mut() {
                                p.pan_x -= 4;
                            }
                        }
                        KeyCode::Right => {
                            if let Some(p) = state.img.preview.as_mut() {
                                p.pan_x += 4;
                            }
                        }
                        _ => {}
                    }
                    state.tick();
                    terminal.draw(|f| render(state, f))?;
                    continue;
                }
                if key.modifiers.contains(KeyModifiers::CONTROL) {
                    match key.code {
                        // Route Ctrl+arrows to the same composer-arrow handling as
                        // plain arrows. The unconditional `continue` below would swallow
                        // them before the main match (Ctrl+Left/Right do not word-jump;
                        // that would be a new binding).
                        KeyCode::Left
                        | KeyCode::Right
                        | KeyCode::Up
                        | KeyCode::Down
                        | KeyCode::Home
                        | KeyCode::End
                        | KeyCode::Delete => {
                            handle_composer_arrow(state, key.code);
                        }
                        // Ctrl+Tab / Ctrl+Shift+Tab: these never reach
                        // tab_key_action below (this block catches every
                        // Ctrl-modified key first), so cycle here.
                        KeyCode::Tab => {
                            if let Some(id) = state.tabs.cycle_next().map(str::to_string) {
                                switch_to_run(state, &session, &id, "resumed");
                            }
                            refresh_tabs(state, &session);
                        }
                        KeyCode::BackTab => {
                            if let Some(id) = state.tabs.cycle_prev().map(str::to_string) {
                                switch_to_run(state, &session, &id, "resumed");
                            }
                            refresh_tabs(state, &session);
                        }
                        // Plan mode: think before acting, change nothing.
                        // Ctrl+P rather than a bare Tab, because a composer
                        // wants Tab; Tab stays as an alias in the main view.
                        KeyCode::Char('p') | KeyCode::Char('P') => {
                            state.toggle_plan_mode();
                            state.apply_plan_mode_to_session(&session);
                        }
                        KeyCode::Char('o') | KeyCode::Char('O') => state.toggle_timeline(),
                        // Transcript search. Free at Ctrl level; `/` in an
                        // empty composer is the palette, so search needs
                        // its own key.
                        KeyCode::Char('f') | KeyCode::Char('F') => state.open_search(),
                        KeyCode::Char('b') | KeyCode::Char('B') => {
                            // Toggle the session sidebar: the split
                            // at ≥160 cols, a floating overlay below
                            // that (never open by default).
                            // One unified view - the session underneath
                            // never changes.
                            state.toggle_sidebar();
                        }
                        KeyCode::Char('g') | KeyCode::Char('G') => {
                            // Flip the sidebar's bottom card: activity
                            // timeline | todo list.
                            state.toggle_sidebar_view();
                        }
                        KeyCode::Char('t') | KeyCode::Char('T') => {
                            new_tab(state, &session, "new tab (unsaved until the first turn)");
                            refresh_tabs(state, &session);
                        }
                        KeyCode::Char('w') | KeyCode::Char('W') => {
                            close_active_tab(state, &session);
                            refresh_tabs(state, &session);
                        }
                        KeyCode::Char('e') | KeyCode::Char('E') => {
                            if state.pending_approval.is_none() {
                                state.open_editor();
                            }
                        }
                        // Yank the last assistant message to the clipboard.
                        // Only when the composer is empty so it never eats
                        // typed text; /yank covers the rest.
                        KeyCode::Char('y') | KeyCode::Char('Y')
                            if state.input.trim().is_empty() =>
                        {
                            do_yank(state, "");
                        }
                        _ => {}
                    }
                    state.tick();
                    terminal.draw(|f| render(state, f))?;
                    continue;
                }
                // `/` with an empty composer opens the command palette
                // instead of typing. With text present, `/` types
                // normally (paths, regex); the palette is one Backspace
                // away when the composer is empty.
                if key.code == KeyCode::Char('/')
                    && key.modifiers.is_empty()
                    && state.input.is_empty()
                    && !state.is_inputting
                {
                    state.palette = Some(PaletteState::open());
                    state.tick();
                    terminal.draw(|f| render(state, f))?;
                    continue;
                }
                // Session tabs: Ctrl+Tab cycle, Alt+1..9 jump. Checked before
                // the Char handler (Alt+1 arrives as Char('1')+ALT).
                // Plain `[`/`]` always type into the chat input; Ctrl+Tab
                // and Alt+digits stay global.
                let bracket_key = matches!(key.code, KeyCode::Char('[') | KeyCode::Char(']'))
                    && key.modifiers.is_empty();
                let tab_action = if bracket_key {
                    None
                } else {
                    crate::tabs::tab_key_action(key.code, key.modifiers)
                };
                if let Some(action) = tab_action {
                    match action {
                        crate::tabs::TabAction::Next => {
                            if let Some(id) = state.tabs.cycle_next().map(str::to_string) {
                                switch_to_run(state, &session, &id, "resumed");
                            }
                        }
                        crate::tabs::TabAction::Prev => {
                            if let Some(id) = state.tabs.cycle_prev().map(str::to_string) {
                                switch_to_run(state, &session, &id, "resumed");
                            }
                        }
                        crate::tabs::TabAction::Jump(n) => {
                            if state.tabs.jump(n) {
                                if let Some(id) = state.tabs.active_run_id().map(str::to_string) {
                                    switch_to_run(state, &session, &id, "resumed");
                                }
                            }
                        }
                        crate::tabs::TabAction::NewTab => {
                            new_tab(state, &session, "new tab (unsaved until the first turn)");
                        }
                        crate::tabs::TabAction::CloseTab => {
                            close_active_tab(state, &session);
                        }
                    }
                    refresh_tabs(state, &session);
                    state.tick();
                    terminal.draw(|f| render(state, f))?;
                    continue;
                }
                // Plain Tab toggles Build/Plan mode. The fullscreen
                // editor, @ mention picker, and palette own Tab while
                // open (handled above with `continue`), so reaching here
                // means Tab never lands in the composer as whitespace.
                if key.code == KeyCode::Tab && key.modifiers.is_empty() {
                    // `/model <partial>`, `/theme <partial>` and
                    // `/skills <partial>` complete their argument instead of
                    // toggling Build/Plan. The popup takes over from the next
                    // keystroke; a second Tab walks the candidates.
                    if let Some((cmd, typed_provider, _prefix)) = arg_completion_query(&state.input)
                    {
                        // Only a *typed* provider is preserved on insert; with
                        // none, completion uses the current provider and the
                        // inserted text stays the `/model <id>` shorthand.
                        let typed_provider = typed_provider
                            .map(|p| pantheon_providers::catalog::canonical_provider_id(&p));
                        let lookup = typed_provider
                            .clone()
                            .or_else(|| Some(session.default_model().0));
                        // (value, hint) per command. Hints are what makes
                        // the list scannable: a run id is unreadable alone,
                        // and a model id does not say how big its window is.
                        let pairs: Vec<(String, String)> = match cmd {
                            // Agent profile names come from the same registry
                            // `/agents` lists.
                            "/agent" => agent_profiles(&session)
                                .into_iter()
                                .map(|(n, current)| {
                                    let hint = if current {
                                        "current".to_string()
                                    } else {
                                        String::new()
                                    };
                                    (n, hint)
                                })
                                .collect(),
                            // Saved checkpoints of this session, newest last,
                            // exactly the names `/checkpoints` lists.
                            "/restore" => state
                                .checkpoint_names
                                .iter()
                                .map(|n| (n.clone(), String::new()))
                                .collect(),
                            // Recent run ids straight from the ledger, with the
                            // title (or status when untitled) beside them.
                            "/resume" => session
                                .supervisor
                                .ledger_list_runs(50)
                                .unwrap_or_default()
                                .into_iter()
                                .map(|r| (r.0, run_completion_hint(r.3, &r.1, r.2)))
                                .collect(),
                            // Providers with a key on file. Their models are
                            // fetched by the picker itself, so no model id
                            // and no catalog window is offered here.
                            "/model" => arg_completion_candidates("/model", lookup.as_deref())
                                .into_iter()
                                .map(|id| (id, String::new()))
                                .collect(),
                            other => arg_completion_candidates(other, lookup.as_deref())
                                .into_iter()
                                .map(|v| (v, String::new()))
                                .collect(),
                        };
                        let (candidates, hints): (Vec<String>, Vec<String>) =
                            pairs.into_iter().unzip();
                        if candidates.is_empty() {
                            state.add_status(format!("no completable values for {cmd}; type it"));
                        } else {
                            state.arg_complete = Some(ArgComplete {
                                command: cmd,
                                provider: typed_provider,
                                candidates,
                                hints,
                                sel: 0,
                            });
                        }
                        state.tick();
                        terminal.draw(|f| render(state, f))?;
                        continue;
                    }
                    state.toggle_plan_mode();
                    state.apply_plan_mode_to_session(&session);
                    state.tick();
                    terminal.draw(|f| render(state, f))?;
                    continue;
                }
                // Bare BackTab cycles the permission mode (Ask -> Smart ->
                // AllowAll). Shift+Tab arrives as BackTab+SHIFT on most
                // terminals and now reaches here too: `tab_key_action`
                // no longer claims it for previous-tab (that moved to
                // Ctrl+Shift+Tab). Kept off plain Tab so the existing
                // plan toggle is untouched.
                if key.code == KeyCode::BackTab
                    || (key.code == KeyCode::Tab && key.modifiers.contains(KeyModifiers::SHIFT))
                {
                    state.cycle_permission_mode();
                    state.apply_plan_mode_to_session(&session);
                    state.tick();
                    terminal.draw(|f| render(state, f))?;
                    continue;
                }
                // n/N walk the last search's hits from the transcript, but
                // only on an empty idle composer: with text present `n` is
                // just a letter, and an approval card uses it to deny.
                if key.modifiers.is_empty()
                    && matches!(key.code, KeyCode::Char('n') | KeyCode::Char('N'))
                    && state.input.is_empty()
                    && !state.is_inputting
                    && state.pending_approval.is_none()
                    && state.pending_ui_approval.is_none()
                    && state.pending_clarify.is_none()
                    && state.pending_confirm.is_none()
                    && state.last_search.is_some()
                {
                    let step = if key.code == KeyCode::Char('N') {
                        -1
                    } else {
                        1
                    };
                    state.search_step(step);
                    state.tick();
                    terminal.draw(|f| render(state, f))?;
                    continue;
                }
                match key.code {
                    KeyCode::Char(c) => {
                        // A lone digit answers the pending clarify question
                        // directly; anything else (or a non-empty input)
                        // types normally into the composer.
                        let clarify_digit: Option<String> = match (&state.pending_clarify, c) {
                            (Some(req), _) if state.input.is_empty() => c
                                .to_digit(10)
                                .filter(|d| *d >= 1 && (*d as usize) <= req.options.len())
                                .map(|d| req.options[d as usize - 1].clone()),
                            _ => None,
                        };
                        if let Some(tool) = state.trust_choice.clone() {
                            // The trust pick owns the decision keys while it is
                            // open: the approval it belongs to stays parked,
                            // so `a`/`d` must not fall through to it.
                            match c {
                                's' | 'S' | '1' => apply_tool_trust(
                                    state,
                                    &session,
                                    &tool,
                                    state::TrustScope::Session,
                                ),
                                'a' | 'A' | '2' => apply_tool_trust(
                                    state,
                                    &session,
                                    &tool,
                                    state::TrustScope::Always,
                                ),
                                _ => {}
                            }
                            state.tick();
                            terminal.draw(|f| render(state, f))?;
                            continue;
                        } else if state.pending_approval.is_some() {
                            // Approval card: a approve, d deny, t trust scope,
                            // Esc deny. (y/n kept as aliases.)
                            match c {
                                't' | 'T' => {
                                    let tool = state
                                        .pending_approval
                                        .as_ref()
                                        .and_then(|(_, scope)| parse_scope(scope))
                                        .map(|(_, tool, _)| tool.to_string());
                                    if let Some(tool) = tool {
                                        state.trust_choice = Some(tool);
                                        state.status_line =
                                            "trust this tool: [s] this session · [a] always".into();
                                    }
                                }
                                'y' | 'Y' | 's' | 'S' | 'a' | 'A' => {
                                    if let Some((run, scope)) = state.pending_approval.take() {
                                        // How far this answer reaches. Every
                                        // choice is bound to this exact
                                        // invocation: the tool and these
                                        // argument bytes.
                                        let choice = match c {
                                            'y' | 'Y' => {
                                                pantheon_api::approval::InvocationChoice::Once
                                            }
                                            's' | 'S' => {
                                                pantheon_api::approval::InvocationChoice::Session
                                            }
                                            _ => pantheon_api::approval::InvocationChoice::Always,
                                        };
                                        if settle_approval_card(
                                            state,
                                            &session.supervisor,
                                            &run,
                                            &scope,
                                            true,
                                        )
                                        .is_ok()
                                        {
                                            // The ledger grant settles this
                                            // parked call; this records what
                                            // the answer covers beyond it.
                                            session.remember_scope_choice(&scope, choice);

                                            let tool =
                                                parse_scope(&scope).map(|(_, t, _)| t.to_string());
                                            if let Some(tool) = tool.as_deref() {
                                                // Record the answer on the
                                                // activity surface: the prompt
                                                // clears, one calm line says
                                                // what was decided.
                                                let _ = state.activity.settle(
                                                    state::InteractionKind::Approval,
                                                    &format!("tool:{tool}"),
                                                    state::Outcome::Granted,
                                                    bg::now_ms(),
                                                );
                                            }
                                            state.resolve_approval_block_for(
                                                tool.as_deref(),
                                                Some(true),
                                            );
                                            state.status_line =
                                                format!("granted ({}); resuming", choice.as_str());
                                            // Resume: chat_turn with empty
                                            // message rebuilds from the ledger
                                            // and continues the loop.
                                            resume_parked_turn(state, &session, tx, &run);
                                        }
                                        // On error the card stays pending
                                        // with the failure on the status
                                        // line (see settle_approval_card):
                                        // never resume a still-parked run.
                                    }
                                }
                                'd' | 'D' | 'n' | 'N' => {
                                    if let Some((run, scope)) = state.pending_approval.take() {
                                        if settle_approval_card(
                                            state,
                                            &session.supervisor,
                                            &run,
                                            &scope,
                                            false,
                                        )
                                        .is_ok()
                                        {
                                            let tool =
                                                parse_scope(&scope).map(|(_, t, _)| t.to_string());
                                            if let Some(tool) = tool.as_deref() {
                                                let _ = state.activity.settle(
                                                    state::InteractionKind::Approval,
                                                    &format!("tool:{tool}"),
                                                    state::Outcome::Denied,
                                                    bg::now_ms(),
                                                );
                                            }
                                            state.resolve_approval_block_for(
                                                tool.as_deref(),
                                                Some(false),
                                            );
                                            state.status_line = "denied".into();
                                            state.ready = true;
                                            state.active_run = None;
                                            // Deny cancels the parked run, like
                                            // Esc deny: without this a d-deny
                                            // could start a new turn while the
                                            // parked worker was still cleaning up.
                                            session
                                                .cancel_current_run(&run, "user denied approval");
                                            // Deny ends the parked turn without a
                                            // TurnComplete event, so drain here.
                                            drain_queued_message(state, &session, tx);
                                        }
                                        // On error the card stays pending:
                                        // never cancel a run whose denial
                                        // never landed.
                                    }
                                }
                                _ => {}
                            }
                        } else if state.pending_ui_approval.is_some() {
                            // UI approval card: a approve, d deny.
                            // (y/n kept as aliases, mirroring the approval card.)
                            match c {
                                'a' | 'A' | 'y' | 'Y' => {
                                    decide_ui_approval(state, &session, tx, true);
                                }
                                'd' | 'D' | 'n' | 'N' => {
                                    decide_ui_approval(state, &session, tx, false);
                                }
                                _ => {}
                            }
                        } else if let Some(answer) = clarify_digit {
                            answer_clarify(state, &session, tx, &answer);
                        } else if state.pending_confirm.is_some() {
                            // Destructive-command confirm card: a runs it,
                            // d dismisses. Same decision pattern as the
                            // approval card.
                            match c {
                                'a' | 'A' | 'y' | 'Y' => {
                                    if let Some(action) = state.pending_confirm.take() {
                                        run_confirmed_action(state, action);
                                    }
                                }
                                'd' | 'D' | 'n' | 'N' => {
                                    state.pending_confirm = None;
                                    state.resolve_confirm_block(false);
                                    state.status_line = "dismissed".into();
                                }
                                _ => {}
                            }
                        } else if state.pending_reflect.is_some() {
                            // Reflection card: y approves every pending
                            // proposal (eval-gated already), n denies them
                            // all, Esc dismisses without deciding.
                            match c {
                                'y' | 'Y' => {
                                    if let Some(pending) = state.pending_reflect.take() {
                                        let dd = crate::terminal::data_dir();
                                        let mut approved = 0;
                                        for p in &pending {
                                            match crate::nightly_cli::decide(&dd, &p.id, true) {
                                                Ok(true) => {
                                                    approved += 1;
                                                    state.add_status(format!("approved {}", p.id));
                                                }
                                                Ok(false) => state.add_status(format!(
                                                    "approve {}: no longer pending",
                                                    p.id
                                                )),
                                                Err(e) => state.add_status(format!(
                                                    "approve {} failed: {e}",
                                                    p.id
                                                )),
                                            }
                                        }
                                        state.status_line = format!("nightly: {approved} approved");
                                    }
                                }
                                'n' | 'N' => {
                                    if let Some(pending) = state.pending_reflect.take() {
                                        let dd = crate::terminal::data_dir();
                                        let mut denied = 0;
                                        for p in &pending {
                                            if crate::nightly_cli::decide(&dd, &p.id, false)
                                                .unwrap_or(false)
                                            {
                                                denied += 1;
                                            }
                                        }
                                        state.status_line = format!("nightly: {denied} denied");
                                    }
                                }
                                _ => {}
                            }
                        } else if (c == 'F') && state.input.is_empty() && !state.is_inputting {
                            // Fill the most recent published form (uppercase
                            // only, empty composer: never steals typed text).
                            start_form_fill(state);
                        } else if state.is_inputting {
                            if c == '@' {
                                // Open the `@` file picker: the `@` stays in
                                // the composer and the picker filters on the
                                // text typed after it. Mentions complete
                                // at end-of-input (as before), so park
                                // the cursor there first; the anchor
                                // formula below still holds.
                                state.composer_move_end();
                                state.composer_insert_char('@');
                                let anchor = state.input.len() - 1;
                                let cwd =
                                    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
                                state.mention =
                                    Some(crate::mentions::MentionPicker::open(cwd, anchor));
                            } else {
                                state.composer_insert_char(c);
                            }
                        } else {
                            match c {
                                'q' | 'Q' => break,
                                // `?` opens the shortcuts overlay instead of
                                // landing in the composer; only when the
                                // prompt is empty and we are not editing.
                                '?' => state.show_shortcuts = true,
                                // `v` opens the image preview when the
                                // transcript has images; with none it types
                                // like any other char.
                                'v' | 'V' => {
                                    if state.img.placements.is_empty() {
                                        state.is_inputting = true;
                                        state.composer_insert_char(c);
                                    } else {
                                        state.img.open_preview();
                                    }
                                }
                                // Start typing into the input box on the first
                                // printable char. Without this the box never
                                // becomes active, so slash commands never
                                // reached the handler.
                                _ => {
                                    state.is_inputting = true;
                                    state.composer_insert_char(c);
                                }
                            }
                        }
                    }
                    KeyCode::Backspace => {
                        if state.is_inputting {
                            state.composer_backspace();
                        }
                    }
                    KeyCode::Enter => {
                        if state.is_inputting {
                            // Enter sends the draft.
                            let raw = state.input.clone();
                            if state.pending_clarify.is_some() && !raw.trim().is_empty() {
                                // Free-text answer to the clarify card.
                                state.clear_composer();
                                answer_clarify(state, &session, tx, raw.trim());
                            } else {
                                submit_text(state, &session, tx, &raw);
                            }
                        } else {
                            state.is_inputting = true;
                        }
                    }
                    KeyCode::Esc => {
                        // The narrow-terminal sidebar overlay owns Esc
                        // while open: one press dismisses it, nothing
                        // else happens. The predicate is shared with
                        // rendering (`sidebar_overlay_open`, <160):
                        // the old <100 check left 100-159 cols
                        // arming an interrupt instead of closing.
                        let overlay_open = state.sidebar_overlay_open();
                        if state.trust_choice.is_some() {
                            // The trust pick is the newest surface, so it
                            // answers Esc first: the approval stays parked.
                            state.trust_choice = None;
                            state.status_line = "trust cancelled".into();
                        } else if overlay_open {
                            state.sidebar_overlay = false;
                            state.show_sidebar = false;
                        } else if state.pending_reflect.is_some() {
                            // The reflection card claimed Esc in a
                            // comment but the chain had no branch for
                            // it, so Esc armed/cancelled instead.
                            state.pending_reflect = None;
                            state.status_line = "dismissed".into();
                        } else if state.pending_confirm.is_some() {
                            state.pending_confirm = None;
                            state.resolve_confirm_block(false);
                            state.status_line = "dismissed".into();
                        } else if state.pending_approval.is_some() {
                            if let Some((run, scope)) = state.pending_approval.take() {
                                if settle_approval_card(
                                    state,
                                    &session.supervisor,
                                    &run,
                                    &scope,
                                    false,
                                )
                                .is_ok()
                                {
                                    let tool = parse_scope(&scope).map(|(_, t, _)| t.to_string());
                                    state.resolve_approval_block_for(tool.as_deref(), Some(false));
                                    session.cancel_current_run(
                                        &run,
                                        "user pressed esc during approval",
                                    );
                                    state.status_line = "denied; turn cancelled".into();
                                    state.ready = true;
                                    state.active_run = None;
                                    drain_queued_message(state, &session, tx);
                                }
                                // On error the card stays pending with the
                                // failure on the status line: Esc must not
                                // cancel a run whose denial never landed.
                            }
                        } else if state.pending_ui_approval.is_some() {
                            // Esc denies the UI approval card, mirroring
                            // the approval card's Esc behavior.
                            decide_ui_approval(state, &session, tx, false);
                            state.status_line = "denied".into();
                        } else if state.pending_clarify.is_some() {
                            let run = state.session_id.clone();
                            state.pending_clarify.take();
                            state.clarifies.remove(&run);
                            state.tabs.set_approval(&run, false);
                            state.resolve_clarify_block("cancelled");
                            session.cancel_current_run(&run, "user pressed esc during clarify");
                            state.status_line = "cancelled".into();
                            state.ready = true;
                            state.active_run = None;
                            drain_queued_message(state, &session, tx);
                        } else {
                            state.is_inputting = false;
                            // Double-Esc interrupts the active run. The arm
                            // and confirm rules live in `press_esc` so they
                            // are testable without a terminal.
                            if state.press_esc() {
                                let target = state.interrupt_target().to_string();
                                session.cancel_current_run(&target, "user pressed esc twice");
                            }
                        }
                    }
                    // Arrow keys in the composer. Without these arms Up/Down/Left/
                    // Right/Home/End/Delete fall to `_` and do nothing in the most
                    // common state. PageUp/Down still scroll the transcript. Ctrl+End
                    // jumps to the live tail: plain End is the composer key, so
                    // scrolled-up users would otherwise have no key reaching
                    // scroll_to_bottom except the clickable hint.
                    KeyCode::End if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        state.scroll_to_bottom();
                    }
                    KeyCode::Left
                    | KeyCode::Right
                    | KeyCode::Up
                    | KeyCode::Down
                    | KeyCode::Home
                    | KeyCode::End
                    | KeyCode::Delete => {
                        handle_composer_arrow(state, key.code);
                    }
                    KeyCode::PageUp if state.pending_approval.is_none() => {
                        // The permission card owns the keyboard while it is
                        // up; anything else would type into a decision.
                        state.scroll_up(10);
                    }
                    KeyCode::PageDown if state.pending_approval.is_none() => {
                        state.scroll_down(10);
                    }
                    KeyCode::F(2) => state.toggle_timeline(),
                    _ => {}
                }
            }
        }
    }

    Ok(())
}

/// Switch the session to a named agent profile.
///
/// Reloads the config so `/agent` reflects an edit the user just made to
/// `config.toml` without needing a restart, which is what makes profile
/// setup feel like a live operation rather than a reinstall.
fn switch_agent(state: &mut TuiState, session: &Arc<Session>, name: &str) {
    let cfg = match crate::config::Config::load_or_report(&crate::terminal::data_dir()) {
        Some(c) => c,
        None => {
            state.add_status("/agent: no config; declare [agents.<name>] first".into());
            return;
        }
    };
    let registry = match cfg.profile_registry() {
        Ok(r) => r,
        Err(e) => {
            state.add_status(format!("/agent: {e}"));
            return;
        }
    };
    let agent = match agent_for(session, &cfg, registry, name) {
        Ok(a) => a,
        Err(msg) => {
            state.add_status(format!("/agent: {msg}"));
            return;
        }
    };
    match session.switch_agent(agent) {
        Ok(()) => {
            state.variant = name.to_string();
            state.add_status(format!("now talking to {name}"))
        }
        Err(e) => state.add_status(format!("/agent: {}", e.cause)),
    }
}

/// Build a runtime for `name` from a freshly loaded config. The swarm
/// caps come from the config's `[swarm]` section (absent = defaults).
fn agent_for(
    session: &Arc<Session>,
    cfg: &crate::config::Config,
    registry: pantheon_agent::agent_profile::ProfileRegistry,
    name: &str,
) -> Result<pantheon_runtime::AgentRuntime, String> {
    let effective = registry.resolve(name).map_err(|e| e.to_string())?;
    let caps = swarm_caps_for(cfg, &effective);
    pantheon_runtime::AgentRuntime::with_caps(
        session.supervisor.clone(),
        registry,
        effective,
        crate::terminal::data_dir(),
        caps,
    )
    .map_err(|e| e.cause)
}

/// Caps for a run: the `[swarm]` section, with the resolved profile's
/// `swarm_max_subagents` override winning when set. Absent section =
/// built-in defaults.
pub(crate) fn swarm_caps_for(
    cfg: &crate::config::Config,
    effective: &pantheon_agent::agent_profile::EffectiveProfile,
) -> pantheon_runtime::swarm::Caps {
    let section = cfg.swarm_section();
    pantheon_runtime::swarm::Caps::for_profile(&section, effective.swarm_max_subagents.value)
}

/// Declared profiles, flagged with the current one.
fn agent_profiles(session: &Arc<Session>) -> Vec<(String, bool)> {
    let Some(cfg) = crate::config::Config::load_or_report(&crate::terminal::data_dir()) else {
        return Vec::new();
    };
    let Ok(registry) = cfg.profile_registry() else {
        return Vec::new();
    };
    let current = session.agent().map(|a| a.profile().name.clone());
    registry
        .names()
        .into_iter()
        .map(|n| {
            let cur = Some(n.clone()) == current;
            (n, cur)
        })
        .collect()
}

/// One agent's open tasks.
fn show_tasks(state: &mut TuiState, agent: &str) {
    let store = match collaboration_store() {
        Ok(s) => s,
        Err(msg) => {
            state.add_status(format!("/tasks: {msg}"));
            return;
        }
    };
    let tasks = match store.tasks_for_agent(agent, None) {
        Ok(t) => t,
        Err(e) => {
            state.add_status(format!("/tasks: {}", e.cause));
            return;
        }
    };
    if tasks.is_empty() {
        state.add_status(format!("{agent} has no open tasks"));
        return;
    }
    for t in tasks {
        state.add_status(format!(
            "{} [{}] {}",
            t.task_id,
            t.status,
            t.objective.chars().take(70).collect::<String>()
        ));
    }
}

/// Unread messages addressed to the current agent.
fn show_inbox(state: &mut TuiState, session: &Arc<Session>) {
    let Some(agent) = session.agent() else {
        state.add_status("/inbox: no agent profile attached".into());
        return;
    };
    match agent.inbox() {
        Ok(messages) if messages.is_empty() => {
            state.add_status("inbox is empty".into());
        }
        Ok(messages) => {
            for m in messages {
                state.add_status(format!(
                    "from {} [{}] {}",
                    m.sender,
                    m.kind.as_str(),
                    m.content.chars().take(70).collect::<String>()
                ));
            }
        }
        Err(e) => state.add_status(format!("/inbox: {}", e.cause)),
    }
}

/// The durable collaboration store the TUI reads.
///
/// Opens by path rather than going through the attached agent: `/tasks
/// <other agent>` is an inspection command that must work when no agent
/// is attached, and it is strictly read-only. Stored collaboration data from
/// older versions is untouched.
fn collaboration_store() -> Result<pantheon_storage::CollaborationStore, String> {
    pantheon_storage::CollaborationStore::open(
        &crate::terminal::data_dir().join("collaboration.db"),
    )
    .map_err(|e| e.cause)
}

/// Distinct providers from model rows, alphabetical by label, with
/// model counts. Drives the `/model` provider picker, whose rows come from
/// the keyed-provider list rather than a catalog.
fn provider_rows(rows: &[ModelRow]) -> Vec<ProviderRow> {
    let mut seen = std::collections::HashSet::new();
    let mut providers: Vec<ProviderRow> = Vec::new();
    for r in rows {
        if seen.insert(r.provider_id.clone()) {
            providers.push(ProviderRow {
                provider_id: r.provider_id.clone(),
                provider_label: r.provider_label.clone(),
                model_count: 0,
            });
        }
    }
    for p in providers.iter_mut() {
        p.model_count = rows
            .iter()
            .filter(|r| r.provider_id == p.provider_id && !r.model_id.is_empty())
            .count();
    }
    providers.sort_by(|a, b| {
        a.provider_label
            .to_lowercase()
            .cmp(&b.provider_label.to_lowercase())
    });
    providers
}

/// Persist a model switch to `[model]` in config.toml. Only provider and
/// model are touched: fallbacks, auxiliaries, keys, and agents survive.
/// A missing `[model]` section is created rather than failing, so a
/// switch works on a config that predates the section.
/// what a keypress in the `/permissions` panel asks the event loop to do
/// once the panel's borrow ends.
enum PermissionsKeyAction {
    None,
    /// space on a rule row
    Cycle(Option<(Capability, Decision)>),
    /// `r` on a rule row
    Clear(Option<(Capability, Decision)>),
    /// `s`
    Save,
}

/// Write the live session policy to `policy.toml`. The panel's edits have
/// already been pushed into the session, so this persists exactly what the
/// gate is using - no second source of truth that could drift.
fn save_policy_file(state: &mut TuiState, session: &Arc<Session>) {
    let policy = session.policy_snapshot_caps();
    match pantheon_api::config_schema::PolicyFile::from_policy(&policy)
        .save(&crate::terminal::data_dir())
    {
        Ok(()) => {
            let n = policy.entries().len();
            // Re-seat the panel's baseline so the "N changed" count resets
            // and an immediate second `s` is a no-op, not a rewrite.
            if let Some(panel) = state.permissions.as_mut() {
                panel.baseline = policy;
                panel.draft = None;
            }
            state.add_status(format!("permissions saved to policy.toml ({n} rules)"));
        }
        Err(e) => state.add_status(format!("permissions not saved: {e}")),
    }
}

fn persist_model_choice(dd: &std::path::Path, provider: &str, model: &str) -> Result<(), String> {
    let mut cfg = crate::config::Config::load_for_save(dd).map_err(|e| e.cause.clone())?;
    match cfg.model.as_mut() {
        Some(m) => {
            m.provider = provider.to_string();
            m.model = model.to_string();
        }
        None => {
            cfg.model = Some(crate::config::ModelSection {
                reasoning_budget: None,
                provider: provider.to_string(),
                model: model.to_string(),
                api_key_env: None,
                fallbacks: Vec::new(),
                reasoning: None,
                timeout_ms: None,
                depth_directives: None,
            });
        }
    }
    cfg.save(dd).map_err(|e| e.cause.clone())
}

/// Switch the live session to a new default model and say exactly what
/// happened: session-only vs saved, plus a key warning when the catalog
/// names a key env var that is not set in this shell.
/// `/model` argument grammar: one token is a model id on the current
/// provider (`/model chat`); two are provider + model. Model ids keep any
/// slashes (`anthropic/claude-...`), which is why the provider is only the
/// first whitespace-delimited token.
fn parse_model_args(rest: &str, current_provider: &str) -> Option<(String, String)> {
    let rest = rest.trim();
    if rest.is_empty() {
        return None;
    }
    match rest.split_once(char::is_whitespace) {
        Some((p, m)) => {
            let (p, m) = (p.trim(), m.trim());
            (!p.is_empty() && !m.is_empty()).then(|| (p.to_string(), m.to_string()))
        }
        None => Some((current_provider.to_string(), rest.to_string())),
    }
}

/// What the provider's own live `/models` list said about one model.
/// Live first, the embedded catalog is fallback only. There is no
/// hosted manifest to fetch, so the provider's own live list is the
/// only live source; the no-remote-refresh reason in `catalog.rs` stands.
#[derive(Debug, Clone, Copy, PartialEq)]
enum LiveModelCheck {
    /// No live answer: no key on file, the fetch failed, or the caller
    /// never asked. The catalog is the only fallback.
    Unknown,
    /// The live list was fetched and contains the model, with the
    /// context limit the provider reported for it, if any.
    Listed { context_limit: Option<u64> },
    /// The live list was fetched and does not contain the model.
    NotListed,
}

/// Live check for one model: the provider's own `/models` answer, or
/// `Unknown` when there is no key on file or the fetch fails. One
/// bounded request, the same kind the picker already makes on Enter.
fn live_model_check(provider: &str, model: &str) -> LiveModelCheck {
    let data_dir = crate::terminal::data_dir();
    let Some(live_provider) = live::find(&data_dir, provider) else {
        return LiveModelCheck::Unknown;
    };
    let Ok(models) = live_provider.models(&data_dir) else {
        return LiveModelCheck::Unknown;
    };
    match models.into_iter().find(|m| m.id == model) {
        Some(m) => LiveModelCheck::Listed {
            context_limit: m.context_limit,
        },
        None => LiveModelCheck::NotListed,
    }
}

fn apply_model_switch(
    state: &mut TuiState,
    session: &Arc<Session>,
    provider: &str,
    provider_label: &str,
    model: &str,
    live_check: LiveModelCheck,
) {
    // `custom:<name>` is config sugar; the runtime and the key env want the
    // canonical id.
    let provider = &pantheon_providers::catalog::canonical_provider_id(provider);
    let model = model.trim();
    if let Err(e) = session.switch_model(provider, model) {
        state.add_status(format!("/model: {e}"));
        return;
    }
    state.model = format!("{provider}/{model}");
    let meta = pantheon_providers::catalog::model_meta(provider, model);
    // The catalog is metadata only, never a whitelist: it lists the
    // context limit, tools, vision and reasoning of the models it knows,
    // and new models ship constantly, so an id it never heard of is not
    // a typo and is never warned about here. A typo fails at the
    // provider with a real error, which is cheaper than warning on
    // every new model (complaint 27). Live first, the catalog as
    // fallback. The window comes from the live answer when it has one
    // — context comes from live provider APIs, not the catalog file —
    // else from the catalog;
    // only when neither reports a limit is the window unknown.
    let live_limit = match live_check {
        LiveModelCheck::Listed { context_limit } => context_limit,
        _ => None,
    };
    let context_limit = live_limit.or(meta.context_limit.map(|c| c as u64));
    match context_limit {
        Some(limit) => state.tokens_max = limit.min(u32::MAX as u64) as u32,
        None => {
            // tokens_max stays 0 ("unknown") and, unlike before, the
            // user is told what that means: no transcript fitting
            // happens for a model with no known window.
            state.tokens_max = 0;
            state.add_status(format!(
                "warning: no known context window for {provider}/{model}; transcript fitting is disabled until the provider reports one"
            ));
        }
    }
    // Soft accept: an undeclared model is never
    // a warning and never a block. When the model is in neither the
    // live list nor the catalog, say so plainly and that it may still
    // work — the provider is the judge, not Pantheon. A model the
    // catalog knows needs no note: the catalog is the fallback and it
    // answered. A model the live list contains needs no note either.
    if !pantheon_providers::catalog::model_known(provider, model) {
        match live_check {
            LiveModelCheck::Listed { .. } => {}
            LiveModelCheck::NotListed => state.add_status(format!(
                "note: {model} was not found in {provider}'s live model listing. The model may still work if the provider accepts it"
            )),
            LiveModelCheck::Unknown => state.add_status(format!(
                "note: {model} was not found in the {provider} catalog and the live model list was unreachable. The model may still work if it exists on the provider"
            )),
        }
    }
    // A live /tokens cap set for the previous model survives the
    // switch, and the chain clamps it to the new model's maximum on
    // the next turn. Say so here, the same way /tokens says so at
    // set time, instead of silently sending the lower value.
    if let Some(cap) = meta.max_output_tokens {
        if let Some(n) = session.budget_snapshot().max_tokens {
            if let Some(msg) = clamp_status(n, cap) {
                state.add_status(msg);
            }
        }
    }
    if !state.ready {
        // The running turn keeps its snapshot; say when the new model lands
        // instead of letting the operator wonder why the answer used the old
        // one.
        state.add_status("this switch applies to the next turn".into());
    }
    // `/model` is session-only: switching within a session does not save
    // it as the default model. The default is written only by
    // `pantheon model` (and `pantheon agent model`), which is the one place
    // config changes. `persist_model_choice` stays for an explicit save
    // command; nothing calls it from a picker or a typed /model any more.
    let _ = persist_model_choice;
    state.announce_command(
        "/model",
        format!(
            "Set model to {provider_label} · {model} for this session; the default model is unchanged"
        ),
    );
    // Key warning against the *resolved* key env var, not only a catalog row's
    // explicit `key_env`: the default `PANTHEON_KEY_<ID>` and custom-provider keys get
    // the same warning before the first 401. `<data_dir>/.env` counts as set - the
    // runtime loads it at startup, so a key living only there isn't missing just
    // because the process env lacks it.
    let key_env = pantheon_providers::catalog::provider(provider)
        .map(|p| {
            if p.key_env.trim().is_empty() {
                crate::config::provider_key_env(provider, None)
            } else {
                p.key_env.clone()
            }
        })
        .unwrap_or_else(|| crate::config::provider_key_env(provider, None));
    let in_env = std::env::var(&key_env)
        .ok()
        .filter(|v| !v.trim().is_empty())
        .is_some();
    let in_dotenv = crate::terminal::data_dir()
        .join(".env")
        .exists()
        .then(|| {
            std::fs::read_to_string(crate::terminal::data_dir().join(".env")).unwrap_or_default()
        })
        .map(|text| {
            text.lines().any(|line| {
                let line = line.trim().trim_start_matches("export ");
                match line.split_once('=') {
                    Some((name, value)) => {
                        name.trim() == key_env && !value.trim().trim_matches('"').is_empty()
                    }
                    None => false,
                }
            })
        })
        .unwrap_or(false);
    if !in_env && !in_dotenv {
        state.add_status(format!(
            "{key_env} is not set; export it before chatting on {provider}/{model}"
        ));
    }
    if pantheon_providers::catalog::provider(provider).is_none() && !provider.starts_with("http") {
        state.add_status(format!(
            "warning: '{provider}' is not a catalog provider; requests may fail"
        ));
    }
}

/// Render transcript blocks for /export. Markdown keeps readable
/// structure; json is one object per line for scripts. Pure, so tests
/// cover the mapping without touching the filesystem.
fn export_transcript(blocks: &[TranscriptBlock], session_id: &str, format: &str) -> String {
    fn row(b: &TranscriptBlock) -> (&'static str, String) {
        match &b.kind {
            BlockKind::UserMessage(t) => ("user", t.clone()),
            BlockKind::AssistantMessage(t) => ("agent", t.clone()),
            BlockKind::Thinking { text: t, .. } => {
                ("thinking", t.lines().next().unwrap_or("").to_string())
            }
            BlockKind::ToolCall {
                name,
                args,
                ok,
                call_id,
                duration,
                error,
                ..
            } => {
                let st = match ok {
                    None => "running",
                    Some(true) => "done",
                    Some(false) => "failed",
                };
                let mut s = format!("{name} [{st}] #{call_id} {args}");
                if let Some(d) = duration {
                    s.push_str(&format!(" ({:.1}s)", d.as_secs_f64()));
                }
                if let Some(e) = error {
                    if !e.is_empty() {
                        s.push_str(&format!(" - {e}"));
                    }
                }
                ("tool", s)
            }
            BlockKind::Swarm { agents, .. } => (
                "swarm",
                format!(
                    "×{} {}",
                    agents.len(),
                    agents
                        .iter()
                        .map(|a| a.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            ),
            BlockKind::BgResult {
                task_id,
                label,
                output,
                ok,
            } => (
                "background",
                format!(
                    "bg-{task_id} [{}] {label}\n{output}",
                    if *ok { "done" } else { "failed" }
                ),
            ),
            BlockKind::VerifyGate(findings) => (
                "unverified",
                findings
                    .iter()
                    .map(|f| format!("{} - {}", f.sentence, f.reason))
                    .collect::<Vec<_>>()
                    .join("\n"),
            ),
            BlockKind::AgentNote { sender, text, .. } => ("agent", format!("{sender}: {text}")),
            BlockKind::Status(t) => ("status", t.clone()),
            BlockKind::Todos(items) => {
                use crate::todo_card::TodoStatus as CardStatus;
                let remaining = items
                    .iter()
                    .filter(|i| i.status != CardStatus::Completed)
                    .count();
                let body = items
                    .iter()
                    .map(|i| {
                        let g = match i.status {
                            CardStatus::Completed => "x",
                            CardStatus::InProgress => ">",
                            CardStatus::Pending => " ",
                        };
                        format!("[{g}] {}", i.content)
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                ("todos", format!("working on {remaining} to-dos:\n{body}"))
            }
            BlockKind::Ui {
                ui_id, document, ..
            } => (
                "ui",
                format!(
                    "[{ui_id}] ({})\n{}",
                    document.root.component.tag(),
                    pantheon_api::ui::text_summary(&document.root)
                ),
            ),
            BlockKind::ProviderError {
                provider,
                model,
                kind,
                message,
                fallback,
            } => {
                let fb = match fallback {
                    FallbackOutcome::Engaged {
                        provider: p,
                        model: m,
                    } => {
                        format!("fallback engaged -> {p}/{m}")
                    }
                    FallbackOutcome::Exhausted => "no fallback available".to_string(),
                    FallbackOutcome::NotRetryable => "not retryable".to_string(),
                    FallbackOutcome::Retrying {
                        attempt,
                        max_attempts,
                        wait_secs,
                    } => {
                        format!("retrying {attempt}/{max_attempts} (waiting {wait_secs}s)")
                    }
                    FallbackOutcome::Recovered {
                        attempt,
                        max_attempts,
                    } => {
                        format!("recovered on retry {attempt}/{max_attempts}")
                    }
                };
                (
                    "provider-error",
                    format!("{provider}/{model}: {kind} - {message} [{fb}]"),
                )
            }
            BlockKind::Diff { lines, .. } => (
                "diff",
                lines
                    .iter()
                    .map(|l| match l {
                        crate::diffview::DiffLine::FileHeader(p) => format!("diff {p}"),
                        crate::diffview::DiffLine::Hunk(h) => h.clone(),
                        crate::diffview::DiffLine::Context(c) => format!(" {c}"),
                        crate::diffview::DiffLine::Add(a) => format!("+{a}"),
                        crate::diffview::DiffLine::Del(d) => format!("-{d}"),
                        crate::diffview::DiffLine::Truncated(n) => format!("... {n} more lines"),
                        crate::diffview::DiffLine::TooLarge {
                            old_lines,
                            new_lines,
                        } => {
                            format!("diff skipped: too many lines ({old_lines} → {new_lines})")
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("\n"),
            ),
            BlockKind::Approval {
                tool,
                sentence,
                decision,
                ..
            } => (
                "approval",
                format!(
                    "{tool}: {sentence} [{}]",
                    match decision {
                        None => "pending",
                        Some(true) => "approved",
                        Some(false) => "denied",
                    }
                ),
            ),
            BlockKind::Clarify {
                question, answered, ..
            } => (
                "clarify",
                match answered {
                    None => format!("{question} [unanswered]"),
                    Some(a) => format!("{question} → {a}"),
                },
            ),
            BlockKind::Command { cmd, lines, failed } => (
                "command",
                format!(
                    "/{cmd} [{}]\n{}",
                    if *failed { "failed" } else { "ok" },
                    lines.join("\n")
                ),
            ),
            BlockKind::Confirm {
                label,
                sentence,
                decided,
            } => (
                "confirm",
                format!(
                    "{label}: {sentence} [{}]",
                    match decided {
                        None => "pending",
                        Some(true) => "confirmed",
                        Some(false) => "dismissed",
                    }
                ),
            ),
        }
    }
    if format == "json" {
        return blocks
            .iter()
            .map(|b| {
                let (kind, text) = row(b);
                serde_json::json!({"session": session_id, "kind": kind, "text": text}).to_string()
            })
            .collect::<Vec<_>>()
            .join("\n");
    }
    let mut out = format!("# Pantheon session {session_id}\n");
    for b in blocks {
        out.push_str(&match row(b) {
            ("user", t) => format!("\n## you\n\n{t}\n"),
            ("agent", t) => format!("\n## agent\n\n{t}\n"),
            ("thinking", t) => format!("\n> thinking: {t}\n"),
            ("tool", t) => format!("\n`{t}`\n"),
            ("swarm", t) => format!("\n## swarm\n\n{t}\n"),
            (_, t) => format!("\n*{t}*\n"),
        });
    }
    out
}

/// Persist reasoning state to `[model]`. `Off` removes the level key so
/// the config stays clean; anything else writes the level name. The
/// budget is written alongside (or removed when `None`) so setting a
/// level never silently wipes a budget and vice versa.
/// `/reasoning directives [on|off]`: toggle the opt-in and persist it.
/// No argument flips the current value, which makes the switch two keystrokes
/// away without having to remember the direction.
fn do_reasoning_directives(
    state: &mut TuiState,
    session: &Arc<Session>,
    arg: &str,
    dd: &std::path::Path,
) {
    let on = match arg {
        "on" | "true" | "1" => true,
        "off" | "false" | "0" => false,
        "" => !session.depth_directives(),
        other => {
            state.add_status(format!(
                "usage: /reasoning directives on|off (got {other:?})"
            ));
            return;
        }
    };
    session.set_depth_directives(on);
    match persist_depth_directives(dd, on) {
        Ok(()) => state.announce_command(
            "/reasoning directives",
            format!(
                "Depth directives {} and saved to [model] depth_directives",
                if on { "on" } else { "off" }
            ),
        ),
        Err(e) => state.add_status(format!(
            "depth directives {} for this session; save failed: {e}",
            if on { "on" } else { "off" }
        )),
    }
    if on {
        state.add_status(
            "a prompt with \"think hard\", \"ultrathink\", \"thorough analysis\" raises effort for that turn only"
                .into(),
        );
    }
}

/// Persist the depth-directive opt-in to `[model]`. `Some(false)` is written
/// on purpose: an explicit off must beat a stale env default.
fn persist_depth_directives(dd: &std::path::Path, on: bool) -> Result<(), String> {
    let mut cfg = crate::config::Config::load_for_save(dd).map_err(|e| e.cause.clone())?;
    let Some(model) = cfg.model.as_mut() else {
        return Err("no [model] section yet; set a model first (/model P M)".into());
    };
    model.depth_directives = Some(on);
    cfg.save(dd).map_err(|e| e.cause.clone())
}

fn persist_reasoning(
    dd: &std::path::Path,
    level: pantheon_api::model::ReasoningLevel,
    budget: Option<u32>,
) -> Result<(), String> {
    use pantheon_api::model::ReasoningLevel;
    let mut cfg = crate::config::Config::load_for_save(dd).map_err(|e| e.cause.clone())?;
    let Some(model) = cfg.model.as_mut() else {
        return Err("no [model] section yet; set a model first (/model P M)".into());
    };
    model.reasoning = match level {
        ReasoningLevel::Off => None,
        _ => Some(level.as_str().to_string()),
    };
    model.reasoning_budget = budget;
    cfg.save(dd).map_err(|e| e.cause.clone())
}

/// Copy the last assistant message - or its nth fenced code block - to the
/// clipboard. `/yank` copies the whole message, `/yank 2` the second block.
/// Best-effort: reports which backend was used, or that none is installed.
/// `/steer <guidance>`: redirect the running turn without canceling it. The
/// guidance lands at the next boundary as a `SteeringProvided` event the model
/// reads on its next step.
///
/// With no turn running there's nothing to redirect, so it's sent as an ordinary
/// message. Steering never queues - a queued message waits for the turn to end.
fn do_steer(
    state: &mut TuiState,
    session: &Arc<Session>,
    tx: &std::sync::mpsc::Sender<TuiEvent>,
    arg: &str,
) {
    if arg.is_empty() {
        state.add_status("usage: /steer <guidance> - redirect the running turn mid-flight".into());
        return;
    }
    if state.ready {
        // Idle: steer degrades to a normal message.
        let msg = arg.to_string();
        state.add_user_message(msg.clone());
        state.add_status("no turn running - sent as a normal message".into());
        start_turn(state, session, tx, msg);
    } else {
        session.steer(arg);
        state.status_line = "steering the running turn...".into();
    }
}

/// `/pin <message-id>`: pin a message for quick access.
///
/// A silent alias, never in `/help`: the pin table is the dashboard's
/// (`POST /api/runs/:id/pin-message` lists and shows them), and the TUI never
/// shows a message id, so there is nothing here to type it from.
fn do_pin(state: &mut TuiState, session: &Arc<Session>, arg: &str) {
    let run_id = state
        .active_run
        .clone()
        .unwrap_or_else(|| state.session_id.clone());
    let message_id = arg.trim();
    if message_id.is_empty() {
        state.add_status("usage: /pin <message-id> - pin a message for quick access".into());
        return;
    }
    match session
        .supervisor
        .ledger_pin_message(&run_id, message_id, true)
    {
        Ok(()) => state.add_status(format!("pinned {message_id}")),
        Err(e) => state.add_status(format!("pin failed: {e}")),
    }
}

/// `/import`: hand a session another harness wrote in this folder to a fresh
/// turn.
///
/// Two steps on purpose. `/import` lists the harnesses that have sessions
/// here, and picking one lists that harness's sessions (cheap: names and
/// times only, no transcript reads); only then is a file parsed, redacted and
/// clipped, and one turn starts whose first reply is the seven-section
/// handoff. Parsing happens inside the command, never on a render path.
fn do_import(
    state: &mut TuiState,
    session: &Arc<Session>,
    tx: &std::sync::mpsc::Sender<TuiEvent>,
    arg: &str,
) {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default();
    do_import_in(state, session, tx, arg, &home);
}

/// `/import N` with an explicit home, so tests never mutate `HOME`. The
/// numbered form keeps its old meaning: the Nth Claude Code session here.
fn do_import_in(
    state: &mut TuiState,
    session: &Arc<Session>,
    tx: &std::sync::mpsc::Sender<TuiEvent>,
    arg: &str,
    home: &std::path::Path,
) {
    do_import_from(state, session, tx, import::SourceKind::Claude, arg, home);
}

/// One session by its 1-based index in `source`'s newest-first list: the
/// single place an import starts a turn, shared by `/import N` and both panel
/// stages, so a picked row and a typed index cannot diverge.
fn do_import_from(
    state: &mut TuiState,
    session: &Arc<Session>,
    tx: &std::sync::mpsc::Sender<TuiEvent>,
    source: import::SourceKind,
    arg: &str,
    home: &std::path::Path,
) {
    if !state.ready {
        state.add_status(format!(
            "/import {}: wait for the turn to finish",
            source.name()
        ));
        return;
    }
    let cwd = session.workspace_root();
    let sessions = import::find_for_source(source, home, &cwd, import::LIST_LIMIT);
    if sessions.is_empty() {
        // Claude Code's layout is exact; the others are a bounded scan of the
        // tool's own data root, so say which one was looked at.
        state.add_status(format!(
            "no {} session found for this folder{}",
            source.label(),
            if source.exact() {
                " (looked in ~/.claude/projects)"
            } else {
                ""
            }
        ));
        return;
    }
    let picked = match arg.trim().parse::<usize>() {
        Ok(n) if (1..=sessions.len()).contains(&n) => sessions.get(n - 1).cloned(),
        _ => {
            state.add_status(format!(
                "usage: /import [1-{}] or /import <harness>",
                sessions.len()
            ));
            return;
        }
    };
    let Some(picked) = picked else {
        state.add_status("/import: that session is gone; run /import again".into());
        return;
    };
    let stamp = import::stamp(picked.modified_ms);
    let parsed = if source.exact() {
        import::parse_session(picked)
    } else {
        import::parse_any(picked)
    };
    if parsed.message_count == 0 {
        state.add_status(
            "couldn't read that session (format changed?) - nothing was imported".into(),
        );
        return;
    }
    let message = import::handoff_message_for(source, &parsed, &stamp);
    let display = import::display_line_for(source, &parsed, &stamp);
    state.add_user_message(display);
    state.add_status(format!(
        "imported {} messages from {}; first reply is the handoff",
        parsed.message_count,
        source.label()
    ));
    if !start_turn(state, session, tx, message) {
        state.add_status("/import: turn did not start (not ready)".into());
    }
}

fn do_clear_context(state: &mut TuiState, session: &Arc<Session>) {
    if !state.ready {
        state.add_status("/clear-context: wait for the turn to finish".into());
        return;
    }
    let run_id = state
        .active_run
        .clone()
        .unwrap_or_else(|| state.session_id.clone());
    let entries = match session.supervisor.replay(&run_id) {
        Ok(e) => e,
        Err(e) => {
            state.add_status(format!("clear failed: {e}"));
            return;
        }
    };
    let first_turn = entries.iter().find_map(|e| match &e.event {
        pantheon_api::events::Event::TurnStarted { turn_id, .. } => Some(turn_id.clone()),
        _ => None,
    });
    let Some(turn_id) = first_turn else {
        state.add_status("/clear-context: no turns yet".into());
        return;
    };
    if let Err(e) = session
        .supervisor
        .ledger_append(&pantheon_api::events::Event::TurnRewound { run_id, turn_id })
    {
        state.add_status(format!("clear failed: {e}"));
    } else {
        state.add_status("context cleared, run kept".into());
    }
}

fn do_yank(state: &mut TuiState, arg: &str) {
    let Some(text) = state.blocks.iter().rev().find_map(|b| match &b.kind {
        BlockKind::AssistantMessage(t) => Some(t.clone()),
        _ => None,
    }) else {
        state.add_status("nothing to yank: no assistant message yet".into());
        return;
    };
    let payload = if arg.is_empty() {
        text
    } else {
        match arg.parse::<usize>() {
            Ok(n) if n >= 1 => {
                let blocks = crate::yank::extract_code_blocks(&text);
                match blocks.get(n - 1) {
                    Some(b) => b.code.clone(),
                    None => {
                        state.add_status(format!(
                            "no code block {n}: last answer has {}",
                            blocks.len()
                        ));
                        return;
                    }
                }
            }
            _ => {
                state.add_status("usage: /yank [N] - copies the Nth code block".into());
                return;
            }
        }
    };
    match crate::yank::copy_to_clipboard(&payload) {
        Some(backend) => state.add_status(format!(
            "yanked {} chars via {backend}",
            payload.chars().count()
        )),
        None => state.add_status("no clipboard tool found (wl-copy, xclip, xsel, pbcopy)".into()),
    }
}

/// Slash command entry: every command echoes, and its status output lands in one
/// `Command` block (titled result; `/help` as a two-column table). Commands that
/// open an overlay or push their own decision card skip the block.
/// Append late async output to a slash command's result block. Finds the most
/// recent `Command` block whose command starts with `cmd_prefix` (`/reflect`
/// covers `/reflect`, `/consolidate`, `/nightly`) and extends it; when the block is
/// gone (e.g. `/clear` ran), a fresh one is pushed so output isn't dropped.
fn append_cmd_output(state: &mut TuiState, cmd_prefix: &str, lines: Vec<String>) {
    if lines.is_empty() {
        return;
    }
    let failed = lines.iter().any(|l| {
        let t = l.trim_start();
        t.starts_with('✗') || t.starts_with("error:") || t.starts_with("failed")
    });
    let target =
        state.blocks.iter_mut().rev().find(
            |b| matches!(&b.kind, BlockKind::Command { cmd, .. } if cmd.starts_with(cmd_prefix)),
        );
    match target {
        Some(block) => {
            if let BlockKind::Command {
                lines: existing,
                failed: f,
                ..
            } = &mut block.kind
            {
                existing.extend(lines);
                *f = *f || failed;
            }
        }
        None => {
            state.blocks.push(TranscriptBlock {
                kind: BlockKind::Command {
                    cmd: cmd_prefix.to_string(),
                    lines,
                    failed,
                },
            });
        }
    }
    state.scroll_to_bottom();
}

fn handle_slash(
    state: &mut TuiState,
    session: &Arc<Session>,
    cmd: &str,
    tx: &std::sync::mpsc::Sender<TuiEvent>,
) {
    state.cmd_capture = Some((cmd.to_string(), Vec::new()));
    handle_slash_inner(state, session, cmd, tx);
    let Some((cmd, lines)) = state.cmd_capture.take() else {
        return;
    };
    // Overlays and decision cards own the UI: no transcript block.
    if state.history.is_some()
        || state.models.is_some()
        || state.providers.is_some()
        || state.permissions.is_some()
        || state.panel.is_some()
        || state.editor.is_some()
        || state.inline_select.is_some()
        || state.pending_confirm.is_some()
    {
        return;
    }
    if lines.is_empty() {
        return;
    }
    let failed = lines.iter().any(|l| {
        let t = l.trim_start();
        t.starts_with('✗')
            || t.starts_with("error:")
            || t.starts_with("Error:")
            || t.starts_with("failed")
    });
    // Nothing redacts here: no slash command takes a secret value any more.
    // `/secrets` types it into a masked form that never reaches the
    // transcript, and `/secrets rotate` takes a name only.
    state.blocks.push(TranscriptBlock {
        kind: BlockKind::Command { cmd, lines, failed },
    });
    state.scroll_to_bottom();
}

/// Presence of one secret, for `/secrets list`: the name and whether the
/// broker resolves it, never the value (nor its length).
fn secret_status(broker: &pantheon_secrets::SecretsBroker, name: &str) -> &'static str {
    match broker.resolve(name) {
        Ok(Some(_)) => "present",
        Ok(None) => "absent",
        Err(_) => "error resolving",
    }
}

/// `/voice`: `[stt]`/`[tts]` backend status. Reports backend, provider,
/// and whether the key resolves - never key values. Construction is
/// attempted so a misconfigured backend shows its real config error.
fn voice_status(state: &mut TuiState, session: &Arc<Session>) {
    let dd = crate::terminal::data_dir();
    let cfg = match crate::config::Config::load(&dd) {
        Ok(c) => c,
        Err(e) => {
            state.add_status(format!("/voice: {}", e.cause));
            return;
        }
    };
    // The Tools screen's Voice group gates the whole speech surface:
    // off means no backend is constructed and no key is resolved.
    if !crate::config::tool_group_enabled(Some(&cfg), pantheon_api::config::ToolGroup::Voice) {
        state.add_status("voice: disabled on the Tools screen ([tools] voice = false)".into());
        return;
    }
    state.add_status("voice:".into());
    for (name, section) in [("stt", &cfg.stt), ("tts", &cfg.tts)] {
        let Some(sec) = section else {
            state.add_status(format!("  {name}: unset ([{name}] not configured)"));
            continue;
        };
        let mut line = format!("  {name}: {} backend", sec.backend);
        if sec.backend == "openai" {
            if let Some(p) = sec.options.get("provider") {
                line.push_str(&format!(" via {p}"));
            }
            if let Some(m) = sec.options.get("model") {
                line.push_str(&format!(" ({m})"));
            }
        } else if let Some(c) = sec.options.get("cmd") {
            line.push_str(&format!(" ({c})"));
        }
        state.add_status(line);
        if sec.backend == "openai" {
            let provider = sec
                .options
                .get("provider")
                .map(String::as_str)
                .unwrap_or("");
            match pantheon_providers::voice_api_key(&session.secrets, provider, &sec.options) {
                Ok(Some(_)) => state.add_status(format!("  {name}: key set")),
                Ok(None) => {
                    state.add_status(format!("  {name}: no key found (ok for keyless endpoints)"))
                }
                Err(e) => state.add_status(format!("  {name}: key error: {}", e.cause)),
            }
        }
        let built = if name == "stt" {
            pantheon_providers::stt_from_config(Some(sec), &session.secrets).map(|r| r.map(|_| ()))
        } else {
            pantheon_providers::tts_from_config(Some(sec), &session.secrets).map(|r| r.map(|_| ()))
        };
        match built {
            Some(Ok(())) => state.add_status(format!("  {name}: backend constructs ok")),
            Some(Err(e)) => state.add_status(format!("  {name}: ✗ {}", e.cause)),
            None => {}
        }
    }
    state.add_status(
        "no mic capture or speaker playback in the TUI - backends serve callers that already have audio".into(),
    );
}

/// `/send <target> <message>`: push a message to a gateway surface - the
/// user's surfaces, not this agent's reply path. Runs synchronously so the
/// result lands in the command block: errors are prefixed with `✗`, which
/// marks the block failed. Nothing here fails silently - an unknown target
/// or a missing token shows exactly what is wrong.
fn do_send(state: &mut TuiState, arg: &str) {
    let mut parts = arg.splitn(2, char::is_whitespace);
    let target = parts.next().unwrap_or("").trim();
    let message = parts.next().unwrap_or("").trim();
    if target.is_empty() || message.is_empty() {
        state.add_status("usage: /send <telegram|discord|mobile|home> <message>".into());
        return;
    }
    let deliver = match pantheon_gateway::schedule_delivery::Deliver::parse(target) {
        Ok(d) => d,
        Err(e) => {
            state.add_status(format!("✗ /send: {e}"));
            return;
        }
    };
    match crate::send::send_to_target(&crate::terminal::data_dir(), &deliver, message) {
        Ok(confirmation) => state.add_status(format!("/send: {confirmation}")),
        Err(e) => state.add_status(format!("✗ /send: {e}")),
    }
}

/// Map a removed or consolidated spelling to the command the dispatcher
/// already understands. Kept out of `COMMANDS` so it never appears in help,
/// the palette, or Tab completion.
fn normalize_command_alias(cmd: &str) -> Option<String> {
    if let Some(rest) = cmd.strip_prefix("/plugin ") {
        let rest = rest.trim_start();
        // `install` is an alias for `import` (Claude Code's spelling), so
        // `/plugin install <url>` must not fall through to the install
        // shorthand below, which would treat `install` as the target.
        let rest = if rest == "install" {
            "import"
        } else if let Some(r) = rest.strip_prefix("install ") {
            return Some(format!("/plugins import {}", r.trim_start()));
        } else {
            rest
        };
        // Import/search keep their old spellings; any other argument is the
        // install shorthand (`/plugin clawhub:foo` or `/plugin <github-url>`).
        let normalized = if rest == "import"
            || rest.starts_with("import ")
            || rest == "search"
            || rest.starts_with("search ")
        {
            format!("/plugins {rest}")
        } else {
            format!("/plugins import {rest}")
        };
        return Some(normalized);
    }
    if cmd == "/quit" {
        return Some("/exit".into());
    }
    if cmd == "/history" {
        return Some("/sessions".into());
    }
    if cmd == "/agents create" {
        return Some("/agent new".into());
    }
    if let Some(rest) = cmd.strip_prefix("/agents create ") {
        return Some(format!("/agent new {}", rest.trim_start()));
    }
    for (parent, canonical) in [
        ("/agent soul", "/soul"),
        ("/agent user", "/userfile"),
        ("/agent agents", "/agentsfile"),
    ] {
        if cmd == parent {
            return Some(canonical.into());
        }
        if let Some(rest) = cmd.strip_prefix(parent) {
            if rest.starts_with(' ') {
                return Some(format!("{canonical} {}", rest.trim_start()));
            }
        }
    }
    None
}

fn handle_slash_inner(
    state: &mut TuiState,
    session: &Arc<Session>,
    cmd: &str,
    tx: &std::sync::mpsc::Sender<TuiEvent>,
) {
    // Removed and consolidated spellings stay runnable without appearing in
    // help, the palette, or completion. The handler below only sees canonical
    // names, so argument parsing needs no duplicate branches.
    let normalized = normalize_command_alias(cmd);
    let cmd = normalized.as_deref().unwrap_or(cmd);
    let supervisor = &session.supervisor;
    // /help shows the real command surface.
    // --- agent profiles and collaboration -------------------------------
    // One command per question, answering in the transcript. No panels:
    // collaboration state is occasional, and a permanent dashboard for it
    // would be noise in every other conversation.
    if cmd == "/agent" {
        match session.agent() {
            Some(a) => {
                let p = a.profile();
                state.add_status(format!(
                    "agent {} ({}) \u{2022} memory {}",
                    p.display_name.value, p.agent_id, p.memory_namespace.value
                ));
                if let Some(parent) = &p.parent {
                    state.add_status(format!("inherits {parent}"));
                }
                state.add_status("switch with: /agent <profile>".into());
            }
            None => {
                state.add_status("no agent profile attached (config has no [agents] table)".into())
            }
        }
        return;
    }
    if let Some(rest) = cmd.strip_prefix("/agent new ") {
        crate::swarm_remote::do_agent_new(state, rest.trim());
        return;
    }
    if cmd == "/agent new" {
        crate::swarm_remote::do_agent_new(state, "");
        return;
    }
    if let Some(name) = cmd.strip_prefix("/agent ") {
        let name = name.trim();
        switch_agent(state, session, name);
        return;
    }
    if let Some(rest) = cmd.strip_prefix("/agents create ") {
        crate::swarm_remote::do_agent_new(state, rest.trim());
        return;
    }
    if cmd == "/agents create" {
        crate::swarm_remote::do_agent_new(state, "");
        return;
    }
    if cmd == "/agents" {
        // List the declared profiles and mark the current one. Names come
        // from the registry, so an agent that exists at runtime is exactly
        // an agent declared in config.
        let profiles = agent_profiles(session);
        if profiles.is_empty() {
            state.add_status("no agent profiles declared (add [agents.<name>])".into());
        } else {
            state.add_status("agent profiles:".into());
            for (n, current) in profiles {
                state.add_status(format!("  {}{n}", if current { " (current)" } else { "" }));
            }
        }
        return;
    }
    // Profile files are grouped under `/agent`; the old standalone spellings
    // are still accepted through `normalize_command_alias`. Prints the file,
    // or writes it when called as `/agent <kind> set <text>`.
    if cmd == "/soul" || cmd.starts_with("/soul ") {
        crate::swarm_remote::do_persona(state, session, cmd, "soul", "soul");
        return;
    }
    if cmd == "/userfile" || cmd.starts_with("/userfile ") {
        crate::swarm_remote::do_persona(state, session, cmd, "user", "userfile");
        return;
    }
    if cmd == "/agentsfile" || cmd.starts_with("/agentsfile ") {
        crate::swarm_remote::do_persona(state, session, cmd, "agents", "agentsfile");
        return;
    }
    if cmd == "/tasks" {
        state.add_status("usage: /tasks <agent> - that agent's open tasks".into());
        return;
    }
    if let Some(agent) = cmd.strip_prefix("/tasks ") {
        show_tasks(state, agent.trim());
        return;
    }
    if cmd == "/inbox" {
        show_inbox(state, session);
        return;
    }
    if cmd == "/yank" || cmd.starts_with("/yank ") {
        let arg = cmd.strip_prefix("/yank").map(str::trim).unwrap_or("");
        do_yank(state, arg);
        return;
    }
    if cmd == "/steer" || cmd.starts_with("/steer ") {
        let arg = cmd.strip_prefix("/steer").map(str::trim).unwrap_or("");
        do_steer(state, session, tx, arg);
        return;
    }
    // Pinning is a dashboard operation; the id is not shown anywhere in the
    // TUI, so this stays a silent alias and never appears in /help.
    if cmd == "/pin" || cmd.starts_with("/pin ") {
        let arg = cmd.strip_prefix("/pin").map(str::trim).unwrap_or("");
        do_pin(state, session, arg);
        return;
    }
    if cmd == "/clear-context" {
        do_clear_context(state, session);
        return;
    }
    // Background tasks: /btw fires one without touching the running turn;
    // /bg inspects the task list.
    if cmd == "/btw" || cmd.starts_with("/btw ") {
        let prompt = cmd.strip_prefix("/btw").map(str::trim).unwrap_or("");
        do_btw(state, session, tx, prompt);
        return;
    }
    if cmd == "/bg" || cmd.starts_with("/bg ") {
        do_bg(state, cmd);
        return;
    }
    // Nightly: bare /nightly runs a manual pass; on/off/status manage
    // the loop (persisted to [nightly]). /reflect and /consolidate are
    // kept as aliases for the same unified pass.
    if cmd == "/nightly"
        || cmd.starts_with("/nightly ")
        || cmd == "/reflect"
        || cmd.starts_with("/reflect ")
        || cmd == "/consolidate"
        || cmd.starts_with("/consolidate ")
    {
        do_nightly(state, tx, cmd);
        return;
    }
    // Session objective with an iteration budget: /goal <text> sets it,
    // /goal shows it, /goal clear drops it, /goal iterations N retunes
    // the cap. Each turn started under a goal consumes one iteration.
    if cmd == "/goal" || cmd.starts_with("/goal ") {
        do_goal(state, session, cmd);
        return;
    }
    // Token cap: strictly optional, session-scoped. Bare /tokens shows it.
    if cmd == "/tokens" || cmd.starts_with("/tokens ") {
        do_tokens(state, session, cmd);
        return;
    }
    // Live budget tuning for this session ([budget] holds the defaults).
    // Placed before /help; "/settings" does not match "/set " so the
    // prefix check cannot swallow it.
    if cmd == "/set" || cmd.starts_with("/set ") {
        do_set(state, session, cmd);
        return;
    }
    // Agent todo list, maintained through the `todo` tool: bare /todos
    // inspects it.
    if cmd == "/todos" {
        show_todos(state, session);
        return;
    }
    if cmd == "/help" || cmd.starts_with("/help ") {
        // Generated from the COMMANDS registry: one entry per command,
        // never duplicated, never drifting out of sync with the palette.
        // Bare `/help` is the short list; `/help all` is the grouped one.
        let tier = HelpTier::parse(cmd.trim_start_matches("/help"));
        for line in help_lines(tier) {
            state.add_status(line);
        }
        return;
    }
    if cmd == "/temp" {
        if state.temporary {
            state.add_status("already in a temporary chat".into());
            return;
        }
        // Swapping the whole session mid-flight would leave tool calls,
        // approvals and observers pointing at the old ledger. Finish every
        // tab, not just the visible one: exec replaces this process, so a
        // background run's RunLeaseGuard never gets to release its lease or
        // stop its child processes.
        if !state.ready
            || state.tabs.tabs().iter().any(|tab| tab.busy)
            || state
                .open_tabs
                .iter()
                .any(|id| session.supervisor.has_active_lease(id).unwrap_or(false))
        {
            state.add_status("/temp: wait for the running turns to finish".into());
            return;
        }
        state.restart_temporary = true;
        state.shutting_down = true;
        state.add_status("switching to a temporary chat; nothing will be saved".into());
        return;
    }
    if cmd == "/exit" || cmd == "/quit" || cmd.starts_with("/exit ") || cmd.starts_with("/quit ") {
        state.shutting_down = true;
        return;
    }
    if cmd == "/clear" {
        // Refuse while a turn runs: a mid-turn confirm would wipe in-flight tool cards
        // while the turn kept streaming. /reset cancels a turn, /clear does not.
        if !state.ready {
            state.add_status(
                "clear refused: a turn is running - wait for it, or /reset to cancel it".into(),
            );
            return;
        }
        // Destructive: reuses the approval decision-card pattern. The
        // card renders in the transcript; `a` clears, `d`/Esc dismisses.
        state.blocks.push(TranscriptBlock {
            kind: BlockKind::Confirm {
                label: "/clear".to_string(),
                sentence: "wants to clear the visible transcript. The ledger keeps everything."
                    .to_string(),
                decided: None,
            },
        });
        state.scroll_to_bottom();
        state.pending_confirm = Some(ConfirmAction::ClearTranscript);
        return;
    }
    if cmd == "/reset" {
        // Capture the interrupt target before the reset clears it.
        let target = state.interrupt_target().to_string();
        let was_running = state.reset_ephemeral();
        if was_running {
            // Same cooperative cancel as double-Esc: the loop stops at its
            // next boundary, in-flight provider requests excepted.
            session.cancel_current_run(&target, "user ran /reset");
            state.add_status("reset: turn canceled, transcript and queue cleared".into());
        } else {
            state.add_status("reset: transcript and queue cleared".into());
        }
        state.add_status("session, title, and ledger history kept".into());
        return;
    }
    // /title is the canonical rename command; /name stays as a silent
    // backward-compatible alias (not shown in /help).
    if cmd == "/title" || cmd.starts_with("/title ") || cmd == "/name" || cmd.starts_with("/name ")
    {
        let rest = cmd
            .strip_prefix("/title")
            .or_else(|| cmd.strip_prefix("/name"))
            .unwrap_or("")
            .trim();
        if rest.is_empty() {
            match state.title.as_deref().filter(|t| !t.is_empty()) {
                Some(t) => state.add_status(format!("title: {t}")),
                None => state.add_status("(untitled)".into()),
            }
            state.add_status("rename with: /title <new title>".into());
            return;
        }
        // Same normalization contract as the aux: one bounded line.
        let title = pantheon_api::model::bound_title(rest, pantheon_api::model::TITLE_MAX_CHARS);
        if title.is_empty() {
            state.add_status("/title: nothing to title with".into());
            return;
        }
        // A never-chatted run has no row yet; create it so the rename
        // survives and shows up in /sessions.
        if supervisor
            .ledger_status(&state.session_id)
            .ok()
            .flatten()
            .is_none()
        {
            let _ = supervisor.start_run(&state.session_id);
        }
        let ev = pantheon_api::events::Event::SessionTitled {
            run_id: state.session_id.clone(),
            title: title.clone(),
            model: "user".into(),
            source: "manual".into(),
        };
        match supervisor.emit(ev) {
            Ok(()) => {
                state.title = Some(title.clone());
                state.add_status(format!("renamed \u{201c}{title}\u{201d}"));
            }
            Err(e) => state.add_status(format!("/title: {e}")),
        }
        return;
    }

    if cmd == "/project" || cmd.starts_with("/project ") {
        // Named projects: user-created buckets sessions are assigned to
        // by hand. A project exists when at least one run carries its
        // name; "new"/"set" just assigns the name, there is no registry.
        let rest = cmd.strip_prefix("/project").unwrap_or("").trim();
        let (sub, arg) = match rest.split_once(char::is_whitespace) {
            Some((s, a)) => (s, a.trim()),
            None => (rest, ""),
        };
        let bound_name = |raw: &str| -> Option<String> {
            let one_line: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
            let name = one_line.trim();
            if name.is_empty() || name.len() > 64 {
                return None;
            }
            Some(name.to_string())
        };
        match sub {
            "" => {
                let current = supervisor
                    .ledger_run_project(&state.session_id)
                    .ok()
                    .flatten();
                match current.as_deref() {
                    Some(p) => state.add_status(format!("project: {p}")),
                    None => state.add_status("project: (none)".into()),
                }
                match supervisor.ledger_list_projects() {
                    Ok(ps) if !ps.is_empty() => {
                        state.add_status(format!("projects: {}", ps.join(", ")));
                    }
                    Ok(_) => state.add_status("no projects yet - /project new <name>".into()),
                    Err(e) => state.add_status(format!("/project: {e}")),
                }
                return;
            }
            "new" | "set" => {
                let Some(name) = bound_name(arg) else {
                    state.add_status("usage: /project new <name>".into());
                    return;
                };
                // A never-chatted run has no row yet; create it so the
                // assignment survives (/title does the same).
                if supervisor
                    .ledger_status(&state.session_id)
                    .ok()
                    .flatten()
                    .is_none()
                {
                    let _ = supervisor.start_run(&state.session_id);
                }
                match supervisor.ledger_set_run_project(&state.session_id, Some(&name)) {
                    Ok(()) => state.announce(format!(
                        "Set this session's project to \u{201c}{name}\u{201d}"
                    )),
                    Err(e) => state.add_status(format!("/project: {e}")),
                }
                return;
            }
            "clear" => {
                match supervisor.ledger_set_run_project(&state.session_id, None) {
                    Ok(()) => state.announce("Removed this session from its project".into()),
                    Err(e) => state.add_status(format!("/project: {e}")),
                }
                return;
            }
            "list" => {
                match supervisor.ledger_list_projects() {
                    Ok(ps) if ps.is_empty() => {
                        state.add_status("no projects yet - /project new <name>".into())
                    }
                    Ok(ps) => {
                        for p in ps {
                            state.add_status(format!("  {p}"));
                        }
                    }
                    Err(e) => state.add_status(format!("/project: {e}")),
                }
                return;
            }
            "move" => {
                let Some((run, name_raw)) = arg.split_once(char::is_whitespace) else {
                    state.add_status("usage: /project move <run> <name>".into());
                    return;
                };
                let Some(name) = bound_name(name_raw) else {
                    state.add_status("/project move: bad project name".into());
                    return;
                };
                match supervisor.ledger_status(run) {
                    Ok(Some(_)) => match supervisor.ledger_set_run_project(run, Some(&name)) {
                        Ok(()) => {
                            state.add_status(format!("{run} → project \u{201c}{name}\u{201d}"))
                        }
                        Err(e) => state.add_status(format!("/project: {e}")),
                    },
                    _ => state.add_status(format!("/project move: no such run {run}")),
                }
                return;
            }
            _ => {
                state.add_status(
                    "usage: /project [new <name>|set <name>|clear|list|move <run> <name>]".into(),
                );
                return;
            }
        }
    }

    if cmd == "/worktree" || cmd.starts_with("/worktree ") {
        let rest = cmd.strip_prefix("/worktree").unwrap_or("").trim();
        let (sub, arg) = match rest.split_once(char::is_whitespace) {
            Some((s, a)) => (s, a.trim()),
            None => (rest, ""),
        };
        let cwd = session.workspace_root();
        let manager =
            match pantheon_exec::worktree::WorktreeManager::new(cwd, crate::terminal::data_dir()) {
                Ok(m) => m,
                Err(e) => {
                    state.add_status(format!("/worktree: {e}"));
                    return;
                }
            };
        match sub {
            "" | "list" => {
                match manager.list() {
                    Ok(items) if items.is_empty() => {
                        state.add_status(
                            "no worktrees; create one with `pantheon worktree create <name>`"
                                .into(),
                        );
                    }
                    Ok(items) => {
                        for w in items {
                            let branch = w.branch.as_deref().unwrap_or("(detached)");
                            state.add_status(format!("  {branch:<28} {}", w.path.display()));
                        }
                    }
                    Err(e) => state.add_status(format!("/worktree list: {e}")),
                }
                return;
            }
            "path" => {
                if arg.is_empty() {
                    state.add_status("usage: /worktree path <name>".into());
                    return;
                }
                match manager.find(arg) {
                    Ok(Some(w)) => state.add_status(w.path.display().to_string()),
                    Ok(None) => state.add_status(format!("no worktree named '{arg}'")),
                    Err(e) => state.add_status(format!("/worktree path: {e}")),
                }
                return;
            }
            "move" => {
                if arg.is_empty() {
                    state.add_status("usage: /worktree move <name>".into());
                    return;
                }
                let path = match manager.find(arg) {
                    Ok(Some(w)) => w.path,
                    Ok(None) => {
                        state.add_status(format!(
                            "no worktree named '{arg}'; create it with `pantheon worktree create {arg}`"
                        ));
                        return;
                    }
                    Err(e) => {
                        state.add_status(format!("/worktree move: {e}"));
                        return;
                    }
                };
                if !path.is_dir() {
                    state.add_status(format!(
                        "/worktree move: {} is missing; recreate the worktree",
                        path.display()
                    ));
                    return;
                }
                match session.set_workspace_root(&path) {
                    Ok(()) => {
                        state.refresh_git();
                        state.add_status(format!(
                            "moved session to {}; new tool calls use this workspace",
                            path.display()
                        ));
                    }
                    Err(e) => state.add_status(format!("/worktree move: {e}")),
                }
                return;
            }
            _ => {
                state.add_status("usage: /worktree [list|path <name>|move <name>]".into());
                return;
            }
        }
    }

    if let Some(id) = cmd.strip_prefix("/resume ") {
        let id = id.trim();
        // Prove the run exists before switching, then go through the shared
        // tab-switch hygiene (`switch_to_run`). Rebuilding blocks directly skips
        // decision hydration, checkpoint clearing, draft restore and transient-modal
        // clearing, so the previous run's pending approval survives into the resumed
        // run. `switch_to_run` also pushes the "resumed <id>" status line.
        match supervisor.ledger_status(id) {
            Ok(Some(_)) => {
                switch_to_run(state, session, id, "resumed");
            }
            Ok(None) => state.add_status(format!("no run {id}")),
            Err(e) => state.add_status(format!("status: {e}")),
        }
        return;
    }
    if cmd == "/resume" {
        state.add_status("resume which? give an id, or /sessions to pick".into());
        return;
    }
    if cmd == "/stats" {
        // Today's usage from the ledger, plus this session's share.
        // Same aggregation as `pantheon stats`; the ledger is the source
        // of truth for both, so the two never disagree.
        let data_dir = crate::terminal::data_dir();
        match pantheon_storage::Ledger::open(&data_dir.join("ledger.db")) {
            Ok(ledger) => {
                let now = crate::stats::now_ms();
                let from = crate::stats::day_start_ms(now);
                match crate::stats::collect(&ledger, from, from + crate::stats::DAY_MS) {
                    Ok(report) => state.add_status(crate::stats::render_session_summary(
                        &report,
                        state.interrupt_target(),
                    )),
                    Err(e) => state.add_status(format!("stats: {e}")),
                }
            }
            Err(e) => state.add_status(format!("stats: {e}")),
        }
        return;
    }
    if cmd == "/runs" || cmd.starts_with("/runs ") {
        let n = match cmd.strip_prefix("/runs ") {
            None => 10,
            Some(s) => match s.trim().parse::<usize>() {
                Ok(n) => n,
                Err(_) => {
                    state.add_status("usage: /runs [n] - n must be a number".into());
                    return;
                }
            },
        };
        match supervisor.ledger_list_runs(n) {
            Ok(runs) => {
                if runs.is_empty() {
                    state.add_status("no runs yet".into());
                }
                // The current run has no ledger rows until the first message
                // is sent, so on a fresh session /runs claimed there were no
                // runs while the user was plainly sitting in one. Show it,
                // flagged, rather than contradicting what they just saw.
                let listed: std::collections::HashSet<&str> =
                    runs.iter().map(|(id, ..)| id.as_str()).collect();
                if !state.session_id.is_empty() && !listed.contains(state.session_id.as_str()) {
                    state.add_status(format!(
                        "\u{25d0} {}  (this run, not yet saved)",
                        state.session_id
                    ));
                }
                for (run_id, status, _ts, title, ..) in runs {
                    let glyph = match status.as_str() {
                        "completed" => "\u{2713}",
                        "failed" => "\u{d7}",
                        "running" => "\u{25cf}",
                        _ => "\u{25d0}",
                    };
                    let short = pantheon_api::ids::short(run_id.as_str());
                    let label = title.filter(|t| !t.is_empty()).unwrap_or(short);
                    state.add_status(format!("{glyph} {label}  {status}"));
                }
            }
            Err(e) => state.add_status(format!("runs: {e}")),
        }
        return;
    }
    if let Some(id) = cmd.strip_prefix("/status ") {
        let id = id.trim();
        match supervisor.render_run_log(id) {
            Ok(s) => state.add_status(s),
            Err(e) => state.add_status(format!("status: {e}")),
        }
        if let Ok(attempts) = session.supervisor.model_attempts(id) {
            state.add_status(attempts_line(&attempts));
        }
        return;
    }
    if cmd == "/status" {
        // Bare `/status` reports the run you are sitting in. The `pantheon
        // status <run_id>` verb is gone, so this is the only way to ask
        // that from inside a session; `/status <id>` still takes any run.
        let id = state.session_id.clone();
        let status = supervisor
            .ledger_status(&id)
            .ok()
            .flatten()
            .unwrap_or_else(|| "new".into());
        match supervisor
            .ledger_title(&id)
            .ok()
            .flatten()
            .filter(|t| !t.is_empty())
        {
            Some(title) => state.add_status(format!("run {id} ({status}) - {title}")),
            None => state.add_status(format!("run {id} ({status})")),
        }
        if let Ok(attempts) = session.supervisor.model_attempts(&id) {
            state.add_status(attempts_line(&attempts));
        }
        // Diagnostics live here and only here: health alerts (failing MCP, dead
        // gateway, overdue jobs) and tool-registration diagnostics (unknown providers,
        // registration failures), computed fresh on demand. A missing optional
        // capability (web-search key, driver binary) is silent by policy and appears
        // here as nothing at all.
        refresh_mcp_segment(state, session);
        let gw = crate::gateway::gateway_status();
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        let jobs = crate::schedule::load_jobs_public(&crate::terminal::data_dir());
        let alerts = health_alerts(
            &state.mcp_servers,
            gw.installed,
            gw.active,
            gw.outbox_pending,
            &jobs,
            now_ms,
        );
        let diags = session.tool_diagnostics();
        if alerts.is_empty() && diags.is_empty() {
            state.add_status("diagnostics: ok".into());
        } else {
            state.add_status("diagnostics:".into());
            for a in alerts {
                state.add_status(format!("  {a}"));
            }
            for d in diags {
                state.add_status(format!("  {d}"));
            }
        }
        return;
    }
    if cmd == "/model" || cmd.starts_with("/model ") {
        let rest = cmd.strip_prefix("/model").unwrap_or("").trim();
        if rest.is_empty() {
            // The one model command: providers with a key on file, then that
            // provider's live models. No catalog list is ever offered.
            open_model_picker(state);
            return;
        }
        // Provider is the first token; the model id is the remainder, slashes
        // included: an exactly-2-parts check rejects OpenRouter-style ids like
        // `anthropic/claude-...`. This matches ACP `set_model`, which splits on
        // the first `/` only.
        let (current_provider, _) = session.default_model();
        let Some((provider, model)) = parse_model_args(rest, &current_provider) else {
            state.add_status("usage: /model | /model <id> | /model <provider> <id>".into());
            return;
        };
        let label = provider_display(&provider);
        // Live first, catalog as fallback: when the catalog already
        // knows the model it answers the switch (accept + metadata)
        // and no live fetch is needed, so a known-model switch stays
        // instant. When it does not know the model, ask the provider's
        // own `/models` list before saying anything about it — one
        // bounded request, only in the case where the answer changes
        // the outcome. No key on file or a failed fetch means the live
        // answer is unknown, and the catalog fallback decides.
        let live_check = if pantheon_providers::catalog::model_known(&provider, &model) {
            LiveModelCheck::Unknown
        } else {
            live_model_check(&provider, &model)
        };
        apply_model_switch(state, session, &provider, &label, &model, live_check);
        return;
    }
    if cmd == "/reasoning" {
        // Bare `/reasoning` opens a picker built from the active model's
        // catalog entry, not a hardcoded universal level list.
        let (provider, model) = session.default_model();
        let options = reasoning_options(&provider, &model);
        let current = session.reasoning().as_str();
        let sel = options.iter().position(|o| o.value == current).unwrap_or(0);
        state.inline_select = Some(InlineSelect {
            kind: InlineSelectKind::Reasoning,
            title: "Reasoning effort",
            options,
            sel,
        });
        return;
    }
    if let Some(rest) = cmd.strip_prefix("/reasoning budget") {
        let arg = rest.trim();
        let budget = if arg == "off" || arg == "clear" || arg == "none" {
            None
        } else if let Ok(n) = arg.parse::<u32>() {
            if n == 0 {
                None
            } else {
                Some(n)
            }
        } else {
            state.add_status("usage: /reasoning budget <tokens>|off".into());
            return;
        };
        if let Err(e) = session.set_reasoning_budget(budget) {
            state.add_status(format!("/reasoning: {e}"));
            return;
        }
        match persist_reasoning(&crate::terminal::data_dir(), session.reasoning(), budget) {
            Ok(()) => state.announce(match budget {
                Some(b) => format!("Set the reasoning budget to {b} tokens and saved it"),
                None => "Cleared the reasoning budget and saved it".to_string(),
            }),
            Err(e) => state.add_status(format!(
                "Set the budget for this session; saving it failed: {e}"
            )),
        }
        return;
    }
    if let Some(rest) = cmd.strip_prefix("/reasoning directives") {
        do_reasoning_directives(state, session, rest.trim(), &crate::terminal::data_dir());
        return;
    }
    if let Some(rest) = cmd.strip_prefix("/reasoning ") {
        let arg = rest.trim();
        match pantheon_api::model::ReasoningLevel::parse(arg) {
            Some(level) => {
                if let Err(e) = session.set_reasoning(level) {
                    state.add_status(format!("/reasoning: {e}"));
                    return;
                }
                state.effort = Some(level.as_str().to_string());
                // Carry the live budget through: setting a level must not
                // silently wipe an override set earlier (and vice versa).
                match persist_reasoning(
                    &crate::terminal::data_dir(),
                    level,
                    session.reasoning_budget(),
                ) {
                    Ok(()) => state.announce(format!(
                        "Set reasoning to {} and saved it for new sessions",
                        level.as_str()
                    )),
                    Err(e) => state.add_status(format!(
                        "Set reasoning to {} for this session; saving it failed: {e}",
                        level.as_str()
                    )),
                }
            }
            None => {
                state.add_status("usage: /reasoning off|minimal|low|medium|high|xhigh|max".into());
            }
        }
        return;
    }
    if cmd == "/new" {
        // A new conversation replaces the one this tab is showing, in place:
        // the old run is parked (it keeps its ledger row and reopens via
        // /sessions), and the tab keeps its slot. `Ctrl+T` is the action that
        // opens another tab, so "/new" never silently grows the tab bar.
        new_conversation_in_place(
            state,
            session,
            "new conversation (unsaved until the first turn)",
        );
        refresh_tabs(state, session);
        return;
    }
    if cmd == "/rewind" || cmd == "/undo" {
        // `/undo` is the friendly alias: undoing the last response is
        // exactly what rewind does. Same confirm flow as double-Esc on an
        // idle session: the ledger is append-only, so rewind hides the
        // last turn from the live view behind a rewind marker instead of
        // rewriting history.
        if !state.ready || state.active_run.is_some() || state.pending_approval.is_some() {
            // rewind_candidate() also returns None while a turn runs,
            // but "no finished turn to undo" then lies when finished
            // turns exist: say to wait instead.
            state.add_status("/undo: wait for the running turn to finish".into());
            return;
        }
        match state.rewind_candidate() {
            Some(offer) => {
                state.rewind_offer = Some(offer);
                state.status_line = "rewind last turn? [y]es [n]o".into();
            }
            None => state.add_status("/undo: no finished turn to undo".into()),
        }
        return;
    }
    if cmd == "/checkpoint" || cmd.starts_with("/checkpoint ") {
        crate::checkpoint::cmd_checkpoint(state, session, cmd);
        return;
    }
    if cmd == "/checkpoints" {
        crate::checkpoint::cmd_checkpoints(state, session);
        return;
    }
    if cmd == "/restore" || cmd.starts_with("/restore ") {
        crate::checkpoint::cmd_restore(state, session, cmd);
        return;
    }
    // `/collab` was retired in favour of `/swarm`; the deprecation note is
    // still the honest answer to someone typing it, and it is a silent alias
    // (never in /help or the palette).
    if cmd == "/collab" || cmd.starts_with("/collab ") {
        crate::swarm_remote::do_collab(state);
        return;
    }
    if cmd == "/swarm" || cmd.starts_with("/swarm ") {
        // Remote swarm controls (`/swarm new`, `/swarm <id>`, `/swarm
        // retry`); `/swarm tree` keeps the old read-only delegation
        // tree render.
        crate::swarm_remote::do_swarm(state, session, cmd);
        return;
    }
    if cmd == "/team" || cmd.starts_with("/team ") {
        // Team of experts: list teams, show a roster, or launch a team on
        // a task (via the dashboard's Teams API).
        crate::team_remote::do_team(state, cmd);
        return;
    }
    if cmd == "/plugins" {
        // Bare `/plugins` opens the navigable panel: list with enable/disable
        // per row. `/plugins import` and `/plugins search` stay as
        // compatibility forms handled below.
        state.panel = Some(plugin_panel());
        return;
    }
    if cmd.starts_with("/plugins ") {
        // Remote plugin import (`/plugins import <url|clawhub:slug>
        // [--ref <ref>]`) and registry search (`/plugins search
        // <query>`), against the dashboard's plugin API. The local
        // `pantheon plugins list|approve|disable` verbs stay in
        // terminal.rs; there were no TUI slash commands for them.
        crate::plugin_remote::do_plugins(state, cmd);
        return;
    }
    if cmd == "/plugin" {
        state.add_status(
            "usage: /plugin import <url|clawhub:slug> [--ref <ref>] (install is an alias for import; or /plugin <url|slug>)"
                .into(),
        );
        return;
    }
    if cmd == "/design" || cmd.starts_with("/design ") {
        do_design(state, cmd);
        return;
    }
    if cmd == "/theme" || cmd.starts_with("/theme ") {
        // Live theme switching with persistence: the name goes to `[tui]
        // theme` in config.toml so the next launch restores it.
        do_theme(
            state,
            cmd.strip_prefix("/theme").unwrap_or(""),
            &crate::terminal::data_dir(),
        );
        return;
    }
    if cmd == "/queue" || cmd.starts_with("/queue ") {
        do_queue(state, cmd.strip_prefix("/queue").unwrap_or(""));
        return;
    }
    if cmd == "/fork" || cmd.starts_with("/fork ") {
        // Branch the durable history into a new run at a chosen turn.
        // The source run is untouched; the fork is a first-class run that
        // resumes, replays, and titles on its own.
        let arg = cmd.strip_prefix("/fork").unwrap_or("").trim();
        let want = if arg.is_empty() {
            None
        } else {
            match arg.parse::<usize>() {
                Ok(n) => Some(n),
                Err(_) => {
                    state.add_status("usage: /fork [TURN]  (turns are 1-based)".into());
                    return;
                }
            }
        };
        if !state.ready {
            state.add_status("/fork: wait for the running turn to finish".into());
            return;
        }
        match supervisor.fork_run(&state.session_id, want) {
            Ok((new_id, n)) => {
                switch_to_run(state, session, &new_id, "forked");
                refresh_tabs(state, session);
                state.add_status(format!("forked at turn {n} → {new_id}"));
            }
            Err(e) => state.add_status(format!("/fork: {}", e.cause)),
        }
        return;
    }
    if let Some(rest) = cmd.strip_prefix("/remember ") {
        let rest = rest.trim();
        let Some(sp) = rest.find(char::is_whitespace) else {
            state.add_status("usage: /remember KEY TEXT...".into());
            return;
        };
        let (key, value) = (rest[..sp].trim(), rest[sp..].trim());
        if value.is_empty() {
            state.add_status("usage: /remember KEY TEXT...".into());
            return;
        }
        let Some(store) = session.memory.as_deref() else {
            state.add_status("/remember: no memory store in this session".into());
            return;
        };
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        let proposal = pantheon_memory::Proposal {
            layer: pantheon_memory::LayerKind::Agent,
            namespace: session.memory_namespace.clone(),
            key: key.to_string(),
            value: value.to_string(),
            provenance: pantheon_memory::Provenance {
                source: "tui".into(),
                origin: "user".into(),
                trust: pantheon_api::provenance::TrustTier::User,
                recorded_at_ms: now_ms,
            },
        };
        match pantheon_memory::write_via(store, &session.policy_snapshot_caps(), proposal, 4096) {
            Ok(rec) => state.add_status(format!("remembered {}", rec.key)),
            Err(e) => state.add_status(memory_write_status("/remember", &e)),
        }
        return;
    }
    if cmd == "/remember" {
        state.add_status("usage: /remember KEY TEXT...".into());
        return;
    }
    if cmd == "/learn" || cmd.starts_with("/learn ") {
        // /remember stores a fact under an explicit key; /learn stores a
        // behavioral lesson ("when editing Rust, run cargo fmt first") as
        // free text, auto-keyed under the `lesson:` marker so it reads as
        // guidance rather than trivia on recall.
        let lesson = cmd.strip_prefix("/learn").unwrap_or("").trim();
        if lesson.is_empty() {
            state.add_status("usage: /learn <lesson>".into());
            return;
        }
        match learn_lesson(session, lesson) {
            Ok(key) => state.add_status(format!("learned [{key}]: {lesson}")),
            Err(e) => state.add_status(memory_write_status("/learn", &e)),
        }
        return;
    }
    if cmd == "/skills" || cmd.starts_with("/skills ") {
        // `/skills` is a read-only list, so it gets a list: a panel whose
        // rows carry the origin, the description and the anatomy note.
        // Enter puts `/<name> ` in the composer; the skill itself runs
        // through the normal dispatch when the operator sends it.
        let filter = cmd
            .strip_prefix("/skills")
            .unwrap_or("")
            .trim()
            .to_lowercase();
        state.panel = Some(skills_panel(&filter));
        return;
    }
    if cmd == "/settings" {
        let dd = crate::terminal::data_dir();
        match crate::config::Config::load(&dd) {
            Ok(cfg) => {
                let (provider, model) = session.default_model();
                state.add_status(format!("data dir: {}", dd.display()));
                state.add_status(format!("model: {provider}/{model} (live)"));
                state.add_status(format!(
                    "tools: {} of {} groups on",
                    pantheon_api::config::ToolGroup::all()
                        .iter()
                        .filter(|g| cfg
                            .tools
                            .as_ref()
                            .map(|t| t.is_enabled(**g))
                            .unwrap_or(true))
                        .count(),
                    pantheon_api::config::ToolGroup::all().len()
                ));
                // `[memory]` in config.toml is authoritative: on load
                // it wins over memory-backend.toml and is synced back
                // to that file, so the display below always shows the
                // resolved backend. Sync here too, so a hand edit
                // since session start shows up immediately instead of
                // lingering as drift until the next session.
                if let Some(section) = cfg.memory.as_ref() {
                    if let Some(warning) = pantheon_memory::sync_selection_from_config(
                        &dd,
                        &section.backend,
                        &section.options,
                    ) {
                        state.add_status(warning);
                    }
                }
                let sel = pantheon_memory::load_selection(&dd);
                let cfg_backend = cfg
                    .memory
                    .as_ref()
                    .map(|m| m.backend.as_str())
                    .unwrap_or("");
                if sel.name == cfg_backend || cfg_backend.trim().is_empty() {
                    state.add_status(format!("memory: {} (memory-backend.toml)", sel.name));
                } else {
                    state.add_status(format!(
                        "memory: {} (memory-backend.toml; [memory] in config.toml says {cfg_backend})",
                        sel.name
                    ));
                }
                state.add_status(format!(
                    "server: {}",
                    cfg.server
                        .as_ref()
                        .map(|s| {
                            // Show the effective port: a configured 0
                            // serves on 18789 (see `server_port`), and
                            // /status must agree with serve + remotes.
                            format!("{}:{}", s.host, crate::config::server_port(Some(s)))
                        })
                        .unwrap_or_else(|| "unset".into())
                ));
                state.add_status(format!(
                    "agents: {}",
                    if cfg.agents.is_empty() {
                        "none declared (anonymous runs)".into()
                    } else {
                        let mut names: Vec<&String> = cfg.agents.keys().collect();
                        names.sort();
                        names
                            .iter()
                            .map(|n| n.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    }
                ));
            }
            Err(e) => state.add_status(format!("/settings: {}", e.cause)),
        }
        return;
    }
    if cmd == "/voice" {
        voice_status(state, session);
        return;
    }
    if cmd == "/gateway" {
        let st = crate::gateway::gateway_status();
        state.add_status(format!(
            "gateway service: {}",
            if st.active {
                "active"
            } else if st.installed {
                "installed, not active (pantheon gateway start)"
            } else {
                "not installed (pantheon gateway start)"
            }
        ));
        state.add_status(format!("outbox: {} queued", st.outbox_pending));
        return;
    }
    if cmd == "/send" || cmd.starts_with("/send ") {
        let arg = cmd.strip_prefix("/send").map(str::trim).unwrap_or("");
        do_send(state, arg);
        return;
    }
    if cmd == "/oauth" || cmd.starts_with("/oauth ") {
        // The registry lists /oauth and the CLI verb exists, but the TUI had no
        // dispatch branch, so it fell through to "unknown command" - and since it is
        // builtin, it shadowed any custom command named oauth. Status/logout run
        // in-TUI; login needs a browser loopback outside the alternate screen, so it
        // says so instead of hanging the loop or exiting.
        let rest = cmd.strip_prefix("/oauth").unwrap_or("").trim();
        let mut parts = rest.split_whitespace();
        match parts.next() {
            Some("status") => match crate::oauth::status_lines() {
                Ok(lines) => {
                    for line in lines {
                        state.add_status(line);
                    }
                }
                Err(e) => state.add_status(format!("oauth: {e}")),
            },
            Some("logout") => match crate::oauth::logout_line(parts.next()) {
                Ok(line) => state.add_status(line),
                Err(e) => state.add_status(format!("oauth: {e}")),
            },
            Some("login") => {
                state.add_status(
                    "oauth login needs a browser: run `pantheon oauth login <app>` outside the TUI"
                        .into(),
                );
            }
            _ => {
                state.add_status("usage: /oauth <status|logout|login> [app]".into());
                state.add_status("  apps: github, google, notion, spotify".into());
            }
        }
        return;
    }
    if cmd == "/doctor" {
        let (healthy, findings) =
            crate::doctor::actionable_findings(&crate::terminal::data_dir(), false);
        if findings.is_empty() {
            state.add_status("\u{2713} all checks passed".into());
        }
        for c in &findings {
            let glyph = match c.status {
                "warn" => "\u{26a0}",
                _ => "\u{2717}",
            };
            let mut line = format!("{glyph} {}: {}", c.section, c.detail);
            if !c.fix.is_empty() {
                line.push_str(&format!(" (fix: {})", c.fix));
            }
            state.add_status(line);
        }
        state.add_status(if healthy {
            "doctor: healthy".into()
        } else {
            "doctor: issues found (see fixes above)".into()
        });
        return;
    }
    if cmd == "/recurrences" || cmd.starts_with("/recurrences ") {
        do_recurrences(state, cmd);
        return;
    }
    if cmd == "/import" || cmd.starts_with("/import ") {
        let arg = cmd.strip_prefix("/import").unwrap_or("").trim().to_string();
        if arg.is_empty() {
            // Bare `/import` is the two-stage picker: first the harnesses
            // that have sessions here, then that harness's sessions. One
            // list, never ten rows from different tools.
            state.panel = Some(import_sources_panel(session));
        } else if let Some(source) = import::SourceKind::parse(&arg) {
            // `/import <harness>`: that harness's sessions, newest first.
            state.panel = Some(import_sessions_panel(source, session));
        } else if arg.chars().all(|c| c.is_ascii_digit()) {
            // `/import N` keeps its old meaning for scripts and habits: the
            // Nth Claude Code session in this folder.
            do_import(state, session, tx, &arg);
        } else {
            state.add_status(format!(
                "/import: unknown harness '{arg}' - claude, codex, opencode, openclaw, hermes, omp, codebuff, aider"
            ));
        }
        return;
    }
    if cmd == "/sessions" || cmd == "/history" {
        // Interactive searchable picker: Enter reopens the picked run as
        // a tab (parked sessions included). This is the one reopen UI;
        // /history remains a silent alias for compatibility. It routes
        // through switch_to_run, which maintains the open-tab list.
        // Listing creates nothing: the home mailbox appears here once
        // something has been delivered to it, not because a list was opened.
        match supervisor.ledger_list_runs(50) {
            Ok(runs) => {
                let runs = pantheon_storage::Ledger::pin_home_first(runs);
                if runs.is_empty() {
                    state.add_status("no runs yet".into());
                } else {
                    state.history = Some(runs);
                    state.history_input.clear();
                    state.history_sel = 0;
                    // The picker defaults to the opener's project
                    // (None = unassigned); ctrl+a toggles all projects.
                    state.history_own_project = supervisor
                        .ledger_run_project(&state.session_id)
                        .ok()
                        .flatten();
                    state.history_all_projects = false;
                    state.history_rename = None;
                }
            }
            Err(e) => state.add_status(format!("sessions: {e}")),
        }
        return;
    }
    if cmd == "/compress" {
        if state.session_id.is_empty() {
            state.add_status("/compress: no conversation yet".into());
            return;
        }
        // Model-assisted compression may spend one compression-model call,
        // exactly as a turn crossing the threshold would. The command is
        // the consent; the report below says what ran.
        state.add_status("compressing (may call the compression model)...".into());
        match session.compress_now(&state.session_id) {
            Ok(rep) if rep.unknown_window => {
                state.add_status("/compress: model has no cataloged window; nothing to fit".into())
            }
            Ok(rep) if !rep.changed => state.add_status(format!(
                "compress: already fits ({} est. tokens)",
                rep.after
            )),
            Ok(rep) => state.add_status(format!(
                "compress: {} → {} est. tokens",
                rep.before, rep.after
            )),
            Err(e) => state.add_status(format!("/compress: {e}")),
        }
        return;
    }
    if cmd == "/export" || cmd.starts_with("/export ") {
        let arg = cmd.strip_prefix("/export").unwrap_or("").trim();
        let format = if arg.is_empty() {
            "markdown"
        } else if arg == "markdown" || arg == "md" {
            // `md` is the spelling /help advertises; normalize it here so
            // the written filename keeps the canonical extension.
            "markdown"
        } else if arg == "json" {
            arg
        } else {
            state.add_status("usage: /export [md|json]".into());
            return;
        };
        if state.session_id.is_empty() {
            state.add_status("/export: no conversation yet".into());
            return;
        }
        let dir = crate::terminal::data_dir().join("exports");
        if let Err(e) = std::fs::create_dir_all(&dir) {
            state.add_status(format!("/export: cannot create {}: {e}", dir.display()));
            return;
        }
        let path = dir.join(format!("{}.{format}", state.session_id));
        let body = export_transcript(&state.blocks, &state.session_id, format);
        match std::fs::write(&path, body) {
            Ok(()) => state.add_status(format!("exported to {}", path.display())),
            Err(e) => state.add_status(format!("/export: write failed: {e}")),
        }
        return;
    }
    // --- approvals ------------------------------------------------------
    if cmd == "/approvals" {
        // A ledger failure must not read as "no pending approvals"
        // (unwrap_or_default): report it rather than claiming the list is empty when it
        // was never read.
        let pending = match supervisor.pending_approvals(&state.session_id) {
            Ok(p) => p,
            Err(e) => {
                state.add_status(format!("approvals: cannot list pending approvals: {e}"));
                return;
            }
        };
        if pending.is_empty() {
            state.add_status("no pending approvals".into());
        } else {
            state.add_status(format!("{} pending approval(s):", pending.len()));
            for (i, scope) in pending.iter().enumerate() {
                state.add_status(format!("  [{i}] {scope}"));
            }
            state.add_status("approve with: /approve <index>".into());
            state.add_status("deny with: /deny <index>".into());
        }
        return;
    }
    if cmd == "/approve" {
        state.add_status("usage: /approve <index> - see /approvals".into());
        return;
    }
    if let Some(idx) = cmd.strip_prefix("/approve ") {
        let idx = idx.trim();
        let Ok(i) = idx.parse::<usize>() else {
            state.add_status(format!("usage: /approve <index> (got {idx:?})"));
            return;
        };
        let pending = match supervisor.pending_approvals(&state.session_id) {
            Ok(p) => p,
            Err(e) => {
                state.add_status(format!("approve: cannot list pending approvals: {e}"));
                return;
            }
        };
        let Some(scope) = pending.get(i) else {
            state.add_status(format!(
                "no approval at index {i} ({} pending)",
                pending.len()
            ));
            return;
        };
        match supervisor.grant(&state.session_id, scope.as_str()) {
            Ok(()) => {
                state.add_status(format!("approved: {scope}"));
                state.pending_approval = None;
                state.ready = false;
                // Resume the turn: chat_turn with empty message rebuilds
                // from the ledger and continues the loop.
                let tx4 = tx.clone();
                let run4 = state.session_id.clone();
                let sess4 = session.clone();
                state.active_run = Some(run4.clone());
                std::thread::spawn(move || {
                    set_stream_run(&run4);
                    match sess4.chat_turn(&run4, "", "") {
                        Ok(_) => {
                            // The model-event callback already rendered
                            // this answer; only report turn completion here.
                            let _ = tx4.send(TuiEvent::TurnComplete {
                                run_id: run4.clone(),
                            });
                        }
                        Err(e) => {
                            let _ = tx4.send(TuiEvent::Error {
                                run_id: run4.clone(),
                                msg: e.to_string(),
                            });
                        }
                    }
                });
            }
            Err(e) => state.add_status(format!("approve: {e}")),
        }
        return;
    }
    if cmd == "/deny" {
        state.add_status("usage: /deny <index> - see /approvals".into());
        return;
    }
    if let Some(idx) = cmd.strip_prefix("/deny ") {
        let idx = idx.trim();
        let Ok(i) = idx.parse::<usize>() else {
            state.add_status(format!("usage: /deny <index> (got {idx:?})"));
            return;
        };
        let pending = match supervisor.pending_approvals(&state.session_id) {
            Ok(p) => p,
            Err(e) => {
                state.add_status(format!("deny: cannot list pending approvals: {e}"));
                return;
            }
        };
        let Some(scope) = pending.get(i) else {
            state.add_status(format!(
                "no approval at index {i} ({} pending)",
                pending.len()
            ));
            return;
        };
        match supervisor.deny(&state.session_id, scope) {
            Ok(()) => {
                state.add_status(format!("denied: {scope}"));
                state.pending_approval = None;
                state.ready = true;
            }
            Err(e) => state.add_status(format!("deny: {e}")),
        }
        return;
    }
    // --- schedule ---------------------------------------------------------
    if cmd == "/schedule" {
        let dd = crate::terminal::data_dir();
        let jobs = crate::schedule::load_jobs_public(&dd);
        if jobs.is_empty() {
            state.add_status("no scheduled jobs".into());
            state.add_status("create with: pantheon schedule <task> --every 30m".into());
        } else {
            state.add_status(format!("{} scheduled job(s):", jobs.len()));
            for j in &jobs {
                let job = &j.job;
                let status = if job.paused { "paused" } else { "active" };
                state.add_status(format!(
                    "  {} [{}] {}",
                    job.id,
                    status,
                    job.task.chars().take(60).collect::<String>()
                ));
            }
        }
        return;
    }
    // --- migrate ----------------------------------------------------------
    if cmd == "/migrate" {
        let home = std::env::var("HOME").unwrap_or_default();
        let sources = [
            ("hermes", format!("{home}/.hermes")),
            ("openclaw", format!("{home}/.openclaw")),
            ("omp", format!("{home}/.omp")),
            ("claude", format!("{home}/.claude")),
        ];
        let mut found = Vec::new();
        for (name, path) in &sources {
            if std::path::Path::new(path).is_dir() {
                found.push(*name);
            }
        }
        if found.is_empty() {
            state.add_status("no migration sources detected".into());
        } else {
            state.add_status(format!("detected sources: {}", found.join(", ")));
        }
        state.add_status("categories: sessions, skills, identity, memory, plugins, config, credentials, mcp, schedules, agents, rules, commands, prompts".into());
        state.add_status("plan:    pantheon migrate plan <source> [--categories <list>]".into());
        state.add_status(
            "apply:   pantheon migrate apply <source> [--categories <list>] [--yes]".into(),
        );
        state.add_status(
            "example: pantheon migrate apply claude --categories sessions,skills,memory --yes"
                .into(),
        );
        return;
    }
    // --- mcp -------------------------------------------------------------
    if cmd == "/mcp" {
        // Live view from the session's manager: configured servers with
        // their current status, tool counts, and approval state.
        let health = session.mcp_manager.health();
        refresh_mcp_segment(state, session);
        if health.is_empty() {
            state.add_status(
                "no MCP servers configured - add `[mcp.servers.<name>]` to config.toml or run `pantheon migrate apply`".into(),
            );
            return;
        }
        for h in &health {
            let status = match h.status {
                pantheon_mcp::manager::ServerStatus::Ready => {
                    format!("ready ({} tools)", h.tools)
                }
                pantheon_mcp::manager::ServerStatus::Connecting => "connecting".to_string(),
                pantheon_mcp::manager::ServerStatus::Failed => "failed".to_string(),
                pantheon_mcp::manager::ServerStatus::Backoff => "backoff".to_string(),
                pantheon_mcp::manager::ServerStatus::Unapproved => {
                    "needs `pantheon mcp approve`".to_string()
                }
                pantheon_mcp::manager::ServerStatus::Disabled => "disabled".to_string(),
            };
            let mut line = format!("  {} [{}] {status}", h.name, h.transport);
            if let Some(e) = &h.last_error {
                line.push_str(&format!(": {e}"));
            }
            state.add_status(line);
        }
        state.add_status(format!("{} server(s)", health.len()));
        return;
    }
    if cmd == "/mcp reload" {
        // Re-scan the declaration files on disk: picks up servers added
        // or edited since startup without restarting the TUI. The
        // manager drops live clients for changed specs and reconnects
        // lazily on the next registry build.
        let dd = crate::terminal::data_dir();
        for line in crate::mcp::reload_report(session, &dd) {
            state.add_status(line);
        }
        return;
    }
    // --- tools -----------------------------------------------------------
    if cmd == "/tools" {
        // Bare `/tools` opens the navigable panel; `/tools reload` rebuilds
        // the registry and reports the counts.
        state.panel = Some(tool_panel(session));
        return;
    }
    if cmd == "/tools reload" {
        // Rebuild through the shared constructor: this is the same
        // registry the next turn will actually use, so the report can
        // never describe a different tool set. Skill discovery re-reads
        // the skill directories, so newly installed skills appear without
        // a restart. MCP contributes its approved, connected servers'
        // tools (`mcp_<server>_<tool>`).
        let (reg, counts) = session.build_tool_registry();
        debug_assert_eq!(counts.total(), reg.names().len());
        let pending = session
            .mcp_manager
            .health()
            .iter()
            .filter(|h| h.status == pantheon_mcp::manager::ServerStatus::Unapproved)
            .count();
        let pending_note = if pending > 0 {
            format!(" ({pending} server(s) need `mcp approve`)")
        } else {
            String::new()
        };
        state.add_status(format!(
            "{} tools available ({} built-in, {} skill, {} vault, {} session-search, {} browser, {} web-search, {} MCP{})",
            counts.total(),
            counts.builtin,
            counts.skills,
            counts.vault,
            counts.session_search,
            counts.browser,
            counts.websearch,
            counts.mcp,
            pending_note
        ));
        return;
    }
    // --- secrets (secure forms) ---------------------------------------
    // Masked entry: /secrets opens the form overlay, where the value is
    // typed masked and never touches the transcript or ledger. List,
    // delete and rotate are name-only operations.
    if cmd == "/secrets" {
        state.secrets_form = Some(crate::secrets_form::SecretsForm::new());
        state.add_status("secure secret entry opened (masked; Esc cancels)".into());
        return;
    }
    if cmd == "/secrets list" {
        // Names and status only; a value is never printed, whichever vault
        // holds it. One report for both kinds: the names the broker resolves
        // (a key in `.env` or the platform vault) and the ones typed into
        // the masked form.
        let names = session.secrets.names();
        if names.is_empty() {
            state.add_status("no secrets configured".into());
        } else {
            state.add_status("secrets (names and status only, values never shown):".into());
            for n in &names {
                state.add_status(format!("  {n}: {}", secret_status(&session.secrets, n)));
            }
        }
        let data_dir = crate::terminal::data_dir();
        let store = pantheon_secrets::SecureFormStore::new(&session.secrets, &data_dir);
        let config_text = std::fs::read_to_string(data_dir.join("config.toml")).unwrap_or_default();
        let refs = pantheon_secrets::SecureFormStore::references(&config_text);
        let entries = store.list();
        if !entries.is_empty() {
            state.add_status("stored secure-form secrets (scope, update time):".into());
            for e in &entries {
                let used = refs.get(&e.name).cloned().unwrap_or_default().join(", ");
                let used = if used.is_empty() {
                    "not referenced by config".to_string()
                } else {
                    format!("used by {used}")
                };
                let when = if e.updated_at == 0 {
                    "updated unknown".to_string()
                } else {
                    format!("updated {}", e.updated_at)
                };
                state.add_status(format!(
                    "  {} [{}] {when} ({used})",
                    e.name,
                    e.scope.as_str()
                ));
            }
        }
        state.add_status(
            "set or rotate with: /secrets (masked entry) · remove with: /secrets delete <name>"
                .into(),
        );
        return;
    }
    if cmd == "/permissions" || cmd.starts_with("/permissions ") {
        // Bare `/permissions` opens the panel; a trailing token is accepted
        // and ignored so a half-typed argument doesn't silently do nothing.
        let policy = session.policy_snapshot_caps();
        state.permissions = Some(PermissionsPanel::new(policy));
        return;
    }
    if let Some(name) = cmd.strip_prefix("/secrets delete ") {
        let name = name.trim();
        if name.is_empty() {
            state.add_status("usage: /secrets delete <name>".into());
            return;
        }
        let data_dir = crate::terminal::data_dir();
        let store = pantheon_secrets::SecureFormStore::new(&session.secrets, &data_dir);
        match store.delete(pantheon_secrets::SecretCaller::UserSession, name) {
            Ok(()) => {
                // A channel token also lives in gateway.env, where /send
                // reads it; dropping only the broker copy would leave
                // /send working with a "deleted" token.
                let _ = pantheon_secrets::delete_gateway_token(&data_dir, name);
                state.add_status(format!("deleted secret {name}"))
            }
            Err(e) => state.add_status(format!("secrets delete: {e}")),
        }
        return;
    }
    if let Some(name) = cmd.strip_prefix("/secrets rotate ") {
        let name = name.trim();
        if name.is_empty() {
            state.add_status("usage: /secrets rotate <name>".into());
            return;
        }
        let data_dir = crate::terminal::data_dir();
        let store = pantheon_secrets::SecureFormStore::new(&session.secrets, &data_dir);
        let scope = store
            .list()
            .into_iter()
            .find(|e| e.name == name)
            .map(|e| e.scope)
            .unwrap_or(pantheon_secrets::SecretScope::Custom);
        state.secrets_form = Some(crate::secrets_form::SecretsForm::prefilled(name, scope));
        state.add_status(format!("rotating {name}: type the new value (masked)"));
        return;
    }
    // Bare-only built-ins with trailing words are usage errors, not "unknown command"
    // (e.g. `/mcp bogus`, `/sessions extra`): every word above is a
    // built-in, so no custom command or skill can claim it, and usage is the honest
    // answer rather than a did-you-mean.
    {
        let word = cmd.split_whitespace().next().unwrap_or(cmd);
        let usage: Option<String> = match word {
            "/mcp" => Some("usage: /mcp [reload]".into()),
            "/tools" => Some("usage: /tools [reload]".into()),
            "/approvals" | "/schedule" | "/checkpoints" | "/todos" | "/inbox" | "/voice"
            | "/doctor" | "/stats" | "/settings" | "/gateway" | "/sessions" | "/new"
            | "/compress" | "/clear" | "/reset" | "/temp" | "/migrate" | "/agents" => {
                Some(format!("{word} takes no arguments"))
            }
            "/secrets" => Some("usage: /secrets [list|rotate <name>|delete <name>]".into()),
            _ => None,
        };
        if let Some(usage) = usage {
            state.add_status(usage);
            return;
        }
    }
    // User-defined commands are checked before skills: an explicitly
    // configured `/review` should win over an installed skill with the
    // same name, while built-ins above still win over both.
    if try_invoke_custom_command(state, session, tx, cmd) {
        return;
    }
    // Dynamic skill invocation: /<skill-name> [input...]. Every built-in
    // above takes precedence by dispatch order; this only fires for words
    // the command registry doesn't know. Unknown names fall through to
    // the existing unknown-command error below.
    {
        let word = cmd.split_whitespace().next().unwrap_or(cmd);
        if let Some(name) = word.strip_prefix('/') {
            let name = name.trim();
            if !name.is_empty()
                && !crate::commands::is_builtin(name)
                && try_invoke_skill(state, session, tx, name, cmd)
            {
                return;
            }
        }
    }
    // A name /help advertises but the chain above never reached is a
    // dispatcher bug, not a typo: answering "unknown command (try /help)"
    // would point at the list that promises it.
    {
        let word = cmd.split_whitespace().next().unwrap_or(cmd);
        if COMMANDS
            .iter()
            .any(|(name, _)| name.split_whitespace().next() == Some(word))
        {
            state.add_status(format!(
                "{word}: listed in /help but not dispatched - this is a bug in the slash dispatcher"
            ));
            return;
        }
    }
    state.add_status(format!("unknown command: {cmd} (try /help)"));
    // The registry is the command catalog; consult it so a typo names the
    // real command instead of dead-ending at /help.
    let word = cmd.split_whitespace().next().unwrap_or(cmd);
    let suggestions = crate::commands::complete(word);
    if !suggestions.is_empty() {
        state.add_status(format!("did you mean {}?", suggestions.join(", ")));
    }
}

/// Invoke a project/global custom command. The template is expanded
/// locally; user arguments are data and never reach a shell. Returns true
/// when the name matched, even if the turn had to be queued.
fn try_invoke_custom_command(
    state: &mut TuiState,
    session: &Arc<Session>,
    tx: &std::sync::mpsc::Sender<TuiEvent>,
    full_cmd: &str,
) -> bool {
    let body = full_cmd.trim().trim_start_matches('/');
    let (name, arguments) = body
        .split_once(char::is_whitespace)
        .map(|(n, a)| (n, a.trim()))
        .unwrap_or((body, ""));
    if name.is_empty() || crate::commands::is_builtin(name) {
        return false;
    }
    let commands = crate::custom_commands::discover(
        &crate::terminal::data_dir(),
        &crate::skills::project_root(),
    );
    let Some(command) = crate::custom_commands::find(&commands, name) else {
        return false;
    };
    let prompt = crate::custom_commands::expand(&command.template, arguments);
    state.add_user_message(full_cmd.to_string());
    if !start_turn(state, session, tx, prompt) {
        state.add_status(format!(
            "command '{}' queued for after this turn",
            command.name
        ));
    } else {
        state.add_status(format!("invoking command '{}'", command.name));
    }
    true
}

/// Find an installed skill by name (case-insensitive). Pure lookup over
/// an already-discovered skill list, so the matching contract is testable
/// without touching the filesystem.
pub fn find_skill_by_name<'a>(
    skills: &'a [pantheon_exec::skills::Skill],
    name: &str,
) -> Option<&'a pantheon_exec::skills::Skill> {
    skills
        .iter()
        .find(|s| s.meta.name.eq_ignore_ascii_case(name))
}

/// Invoke an installed skill as `/name [input...]`: the skill body becomes
/// the turn's instructions and the remainder of the line its task input
/// exactly as if the agent had read the skill itself via `skill_read`.
///
/// Returns true when the word matched a skill (the command is consumed
/// even if reading the body failed); false when no installed skill has
/// that name, so the caller falls through to unknown-command handling.
fn try_invoke_skill(
    state: &mut TuiState,
    session: &Arc<Session>,
    tx: &std::sync::mpsc::Sender<TuiEvent>,
    name: &str,
    full_cmd: &str,
) -> bool {
    let dd = crate::terminal::data_dir();
    let found = crate::skills::extra_roots();
    let skills =
        pantheon_exec::skills::discover_skills_ext(&dd, &crate::skills::project_root(), &found);
    let Some(skill) = find_skill_by_name(&skills, name) else {
        return false;
    };
    let input = full_cmd
        .split_once(char::is_whitespace)
        .map(|x| x.1)
        .unwrap_or("")
        .trim();
    let body = match pantheon_exec::skills::skill_body(skill) {
        Ok(b) => b,
        Err(e) => {
            state.add_status(format!("/{name}: cannot read skill: {e}"));
            return true;
        }
    };
    // The transcript shows the command as typed (provenance); the model
    // gets the skill body plus the task input.
    state.add_user_message(full_cmd.to_string());
    let model_msg = if input.is_empty() {
        format!("# Skill: {}\n\n{}", skill.meta.name, body)
    } else {
        format!(
            "# Skill: {}\n\n{}\n\n## Task input\n{}",
            skill.meta.name, body, input
        )
    };
    if !start_turn(state, session, tx, model_msg) {
        state.add_status(format!(
            "skill '{}' queued for after this turn",
            skill.meta.name
        ));
    } else {
        state.add_status(format!("invoking skill '{}'", skill.meta.name));
    }
    true
}

/// Turn free-text lesson into a stable memory key: `lesson:<slug>`. The
/// `lesson:` prefix is the marker distinguishing behavioral lessons
/// (from /learn) from plain facts (from /remember KEY TEXT).
pub fn slugify_lesson_key(lesson: &str) -> String {
    let slug: String = lesson
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .take(6)
        .collect::<Vec<_>>()
        .join("-");
    let slug: String = slug.chars().take(48).collect();
    format!(
        "lesson:{}",
        if slug.is_empty() { "untitled" } else { &slug }
    )
}

/// Build the memory proposal for a `/learn` lesson. Separated from the
/// store write so the keying/provenance contract is testable without a
/// database.
pub fn lesson_proposal(namespace: &str, lesson: &str, now_ms: i64) -> pantheon_memory::Proposal {
    pantheon_memory::Proposal {
        layer: pantheon_memory::LayerKind::Agent,
        namespace: namespace.to_string(),
        key: slugify_lesson_key(lesson),
        value: lesson.to_string(),
        provenance: pantheon_memory::Provenance {
            source: "tui".into(),
            origin: "user".into(),
            trust: pantheon_api::provenance::TrustTier::User,
            recorded_at_ms: now_ms,
        },
    }
}

/// Persist a `/learn` lesson through the session's memory store, gated by
/// the same policy/validation path as `/remember`. Returns the key the
/// lesson was stored under.
pub fn learn_lesson(
    session: &Session,
    lesson: &str,
) -> Result<String, pantheon_api::error::PantheonError> {
    let Some(store) = session.memory.as_deref() else {
        return Err(pantheon_api::error::PantheonError::new(
            "LEARN_NO_STORE",
            pantheon_api::error::Layer::Memory,
            false,
            "no memory store in this session",
            "memory is unavailable here; the lesson was not saved",
            "",
        ));
    };
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    let proposal = lesson_proposal(&session.memory_namespace, lesson, now_ms);
    let key = proposal.key.clone();
    pantheon_memory::write_via(store, &session.policy_snapshot_caps(), proposal, 4096)?;
    Ok(key)
}

/// Status line for a failed memory write. Memory writes are policy-gated
/// by design (the Memory tool group has to be on, and `policy.toml` can deny
/// them), so a bare `MEM_NO_CAPABILITY` code tells the user nothing about
/// the fix - lead with the one-line remediation instead of burying it past the
/// visible width.
fn memory_write_status(prefix: &str, e: &pantheon_api::error::PantheonError) -> String {
    if e.to_string().contains("MEM_NO_CAPABILITY") {
        return format!(
            "{prefix}: memory writes are gated by the agent policy - turn the Memory tool group on"
        );
    }
    format!("{prefix}: {e}")
}

#[cfg(test)]
mod inline_todo_card_tests {
    use super::*;
    use crate::todo_card::{TodoCardItem, TodoStatus as CardStatus};

    fn test_state() -> TuiState {
        TuiState::new("test-session".to_string(), "test-model".to_string(), 0)
    }

    fn sample_items() -> Vec<TodoCardItem> {
        vec![
            TodoCardItem {
                content: "Made new things".to_string(),
                status: CardStatus::Completed,
            },
            TodoCardItem {
                content: "Read files".to_string(),
                status: CardStatus::InProgress,
            },
            TodoCardItem {
                content: "Edit files".to_string(),
                status: CardStatus::Pending,
            },
        ]
    }

    fn todo_blocks(state: &TuiState) -> Vec<&Vec<TodoCardItem>> {
        state
            .blocks
            .iter()
            .filter_map(|b| match &b.kind {
                BlockKind::Todos(items) => Some(items),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn sidebar_visible_matches_render_body_split() {
        let mut s = test_state();
        s.term_width = 160;
        s.show_sidebar = true;
        assert!(s.sidebar_visible());
        s.term_width = 159;
        assert!(!s.sidebar_visible());
        s.term_width = 140;
        s.show_sidebar = false;
        assert!(!s.sidebar_visible());
    }

    #[test]
    fn base_sidebar_is_opt_in_not_default() {
        let s = test_state();
        assert!(
            !s.show_sidebar,
            "sidebar must default off in the base design"
        );
        assert!(!s.sidebar_visible());
    }

    #[test]
    fn inline_card_appears_in_narrow_mode() {
        let mut s = test_state();
        s.term_width = 60;
        s.todo_items = sample_items();
        sync_inline_todo_card(&mut s);
        let cards = todo_blocks(&s);
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0], &sample_items());
    }

    #[test]
    fn inline_card_appears_when_sidebar_toggled_off_wide() {
        let mut s = test_state();
        s.term_width = 140;
        s.show_sidebar = false;
        s.todo_items = sample_items();
        sync_inline_todo_card(&mut s);
        assert_eq!(todo_blocks(&s).len(), 1);
    }

    #[test]
    fn no_inline_card_in_wide_mode() {
        let mut s = test_state();
        // 160 cols: the wide-inspector threshold, where the sidebar
        // is visible. Sidebar explicitly on: with the base opt-in
        // default this must be set, otherwise the sidebar is off and
        // the inline card is (correctly) the todo surface.
        s.term_width = 160;
        s.show_sidebar = true;
        s.todo_items = sample_items();
        sync_inline_todo_card(&mut s);
        assert!(todo_blocks(&s).is_empty());
    }

    #[test]
    fn no_inline_card_without_todos() {
        let mut s = test_state();
        s.term_width = 60;
        sync_inline_todo_card(&mut s);
        assert!(todo_blocks(&s).is_empty());
    }

    #[test]
    fn inline_card_updates_in_place_never_duplicates() {
        let mut s = test_state();
        s.term_width = 60;
        s.todo_items = sample_items();
        sync_inline_todo_card(&mut s);
        sync_inline_todo_card(&mut s);
        assert_eq!(todo_blocks(&s).len(), 1);

        // Progress the plan: the same single block refreshes.
        let mut updated = sample_items();
        updated[1].status = CardStatus::Completed;
        updated[2].status = CardStatus::InProgress;
        s.todo_items = updated.clone();
        sync_inline_todo_card(&mut s);
        let cards = todo_blocks(&s);
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0], &updated);
    }

    #[test]
    fn inline_card_removed_when_sidebar_returns() {
        let mut s = test_state();
        s.term_width = 60;
        s.todo_items = sample_items();
        sync_inline_todo_card(&mut s);
        assert_eq!(todo_blocks(&s).len(), 1);
        s.term_width = 160;
        s.show_sidebar = true;
        sync_inline_todo_card(&mut s);
        assert!(todo_blocks(&s).is_empty());
    }

    #[test]
    fn inline_card_removed_when_todos_empty() {
        let mut s = test_state();
        s.term_width = 60;
        s.todo_items = sample_items();
        sync_inline_todo_card(&mut s);
        assert_eq!(todo_blocks(&s).len(), 1);
        s.todo_items.clear();
        sync_inline_todo_card(&mut s);
        assert!(todo_blocks(&s).is_empty());
    }

    #[test]
    fn inline_card_survives_other_blocks() {
        // The card is found by kind, not position: surrounding transcript
        // content must not confuse the sync.
        let mut s = test_state();
        s.term_width = 60;
        s.blocks.push(TranscriptBlock {
            kind: BlockKind::Status("hello".to_string()),
        });
        s.todo_items = sample_items();
        sync_inline_todo_card(&mut s);
        s.blocks.push(TranscriptBlock {
            kind: BlockKind::Status("world".to_string()),
        });
        let mut updated = sample_items();
        updated[2].status = CardStatus::Completed;
        s.todo_items = updated.clone();
        sync_inline_todo_card(&mut s);
        let cards = todo_blocks(&s);
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0], &updated);
        assert_eq!(s.blocks.len(), 3);
    }
}

#[cfg(test)]
mod picker_tests {
    use super::*;

    fn test_state() -> TuiState {
        TuiState::new("test-session".to_string(), "test-model".to_string(), 0)
    }

    fn run(id: &str, title: &str, project: Option<&str>, ts: i64) -> pantheon_storage::RunListing {
        (
            id.to_string(),
            "completed".to_string(),
            ts,
            Some(title.to_string()),
            project.map(|p| p.to_string()),
            false,
            false,
        )
    }

    fn model_row(provider_id: &str, label: &str, model_id: &str) -> ModelRow {
        ModelRow {
            provider_id: provider_id.to_string(),
            provider_label: label.to_string(),
            model_id: model_id.to_string(),
            ctx: None,
        }
    }

    #[test]
    fn history_defaults_to_own_project() {
        let mut s = test_state();
        s.history = Some(vec![
            run("a", "Alpha work", Some("alpha"), 1000),
            run("b", "Beta work", Some("beta"), 2000),
            run("c", "Loose work", None, 3000),
        ]);
        s.history_own_project = Some("alpha".to_string());
        s.history_all_projects = false;
        let ids: Vec<_> = s.filtered_history().iter().map(|r| r.0.clone()).collect();
        assert_eq!(ids, vec!["a".to_string()]);
    }

    #[test]
    fn history_all_projects_toggle_shows_everything() {
        let mut s = test_state();
        s.history = Some(vec![
            run("a", "Alpha work", Some("alpha"), 1000),
            run("b", "Beta work", Some("beta"), 2000),
        ]);
        s.history_own_project = Some("alpha".to_string());
        s.history_all_projects = true;
        assert_eq!(s.filtered_history().len(), 2);
    }

    #[test]
    fn history_unassigned_groups_with_unassigned() {
        let mut s = test_state();
        s.history = Some(vec![
            run("a", "Alpha work", Some("alpha"), 1000),
            run("c", "Loose work", None, 3000),
        ]);
        s.history_own_project = None;
        s.history_all_projects = false;
        let ids: Vec<_> = s.filtered_history().iter().map(|r| r.0.clone()).collect();
        assert_eq!(ids, vec!["c".to_string()]);
    }

    #[test]
    fn history_text_filter_composes_with_project_filter() {
        let mut s = test_state();
        s.history = Some(vec![
            run("a", "Alpha work", Some("alpha"), 1000),
            run("a2", "Alpha docs", Some("alpha"), 2000),
        ]);
        s.history_own_project = Some("alpha".to_string());
        s.history_input = "docs".to_string();
        let ids: Vec<_> = s.filtered_history().iter().map(|r| r.0.clone()).collect();
        assert_eq!(ids, vec!["a2".to_string()]);
    }

    #[test]
    fn provider_rows_dedup_sort_and_count() {
        let rows = vec![
            model_row("zeta", "Zeta", "z1"),
            model_row("alpha", "Alpha", "a1"),
            model_row("alpha", "Alpha", "a2"),
            model_row("mid", "Mid", ""),
        ];
        let ps = provider_rows(&rows);
        assert_eq!(ps.len(), 3);
        assert_eq!(ps[0].provider_label, "Alpha");
        assert_eq!(ps[0].model_count, 2);
        assert_eq!(ps[1].provider_label, "Mid");
        assert_eq!(ps[1].model_count, 0);
        assert_eq!(ps[2].provider_label, "Zeta");
        assert_eq!(ps[2].model_count, 1);
    }

    #[test]
    fn filtered_providers_matches_id_and_label() {
        let mut s = test_state();
        s.providers = Some(provider_rows(&[
            model_row("anthropic", "Anthropic", "m"),
            model_row("openai", "OpenAI", "m"),
        ]));
        s.providers_input = "anth".to_string();
        let ps = s.filtered_providers();
        assert_eq!(ps.len(), 1);
        assert_eq!(ps[0].provider_id, "anthropic");
        s.providers_input = "openai".to_string();
        assert_eq!(s.filtered_providers().len(), 1);
        s.providers_input = String::new();
        assert_eq!(s.filtered_providers().len(), 2);
    }

    #[test]
    fn filtered_models_matches_model_id_only() {
        // The complaint-19 case: `route` must find only `router`, even
        // though every row's provider is LLM Router / llm-router.
        let mut s = test_state();
        s.models = Some(vec![
            model_row("llm-router", "LLM Router", "router"),
            model_row("llm-router", "LLM Router", "auto"),
            model_row("llm-router", "LLM Router", "chat"),
            model_row("llm-router", "LLM Router", "code"),
            model_row("llm-router", "LLM Router", "media"),
        ]);
        s.models_input = "route".to_string();
        let rows = s.filtered_models();
        assert_eq!(rows.len(), 1, "provider match must not pass every row");
        assert_eq!(rows[0].model_id, "router");
        s.models_input = "chat".to_string();
        assert_eq!(s.filtered_models().len(), 1);
        // A provider-only query matches no model at all now.
        s.models_input = "llm".to_string();
        assert!(s.filtered_models().is_empty());
        s.models_input = String::new();
        assert_eq!(s.filtered_models().len(), 5);
    }

    #[test]
    fn announce_command_outside_a_capture_is_its_own_command_block() {
        let mut s = test_state();
        s.announce_command(
            "/model",
            "Set model to LLM Router · router and saved as your default for new sessions"
                .to_string(),
        );
        let Some(block) = s.blocks.last() else {
            panic!("announce_command pushed no block");
        };
        match &block.kind {
            BlockKind::Command { cmd, lines, failed } => {
                assert_eq!(cmd, "/model");
                assert!(!failed);
                assert_eq!(lines.len(), 1);
                assert!(
                    lines[0].starts_with(ANNOUNCE_MARK),
                    "announce line must carry the marker: {}",
                    lines[0]
                );
                assert!(lines[0].contains("LLM Router · router"));
            }
            other => panic!("expected a Command block, got {other:?}"),
        }
    }

    #[test]
    fn announce_command_inside_a_capture_is_a_plain_announce_line() {
        let mut s = test_state();
        s.cmd_capture = Some(("/model llm-router/router".to_string(), Vec::new()));
        s.announce_command(
            "/model",
            "Set model to LLM Router · router and saved as your default for new sessions"
                .to_string(),
        );
        let (_, lines) = s.cmd_capture.take().expect("capture kept");
        assert_eq!(lines.len(), 1);
        assert!(lines[0].starts_with(ANNOUNCE_MARK));
        assert!(
            s.blocks.is_empty(),
            "in-capture announce must not push its own block"
        );
    }

    #[test]
    fn providers_move_clamps_to_filtered_list() {
        let mut s = test_state();
        s.providers = Some(provider_rows(&[
            model_row("a", "A", "m"),
            model_row("b", "B", "m"),
        ]));
        s.providers_move(5);
        assert_eq!(s.providers_sel, 1);
        s.providers_move(-5);
        assert_eq!(s.providers_sel, 0);
    }

    #[test]
    fn providers_close_clears_models_too() {
        let mut s = test_state();
        s.providers = Some(provider_rows(&[model_row("a", "A", "m")]));
        s.models = Some(vec![model_row("a", "A", "m")]);
        s.providers_close();
        assert!(s.providers.is_none());
        assert!(s.models.is_none());
    }

    #[test]
    fn picker_enter_on_empty_list_keeps_picker_open() {
        // Enter on "no matches" leaves the models browser and the history picker open
        // rather than closing silently with nothing selected.
        let mut s = test_state();
        s.providers = Some(provider_rows(&[model_row("a", "A", "m")]));
        s.models = Some(vec![model_row("a", "A", "m")]);
        s.models_input = "zzz-no-match".into();
        assert!(s.take_model_selection().is_none());
        assert!(s.models.is_some(), "models picker closed on empty Enter");
        assert!(
            s.providers.is_some(),
            "providers picker closed on empty Enter"
        );

        let mut s = test_state();
        s.history = Some(vec![run("a", "Alpha work", None, 1000)]);
        s.history_input = "zzz-no-match".into();
        assert!(s.take_history_selection().is_none());
        assert!(s.history.is_some(), "history picker closed on empty Enter");
    }

    #[test]
    fn picker_enter_with_match_takes_selection_and_closes() {
        let mut s = test_state();
        s.providers = Some(provider_rows(&[model_row("a", "A", "m")]));
        s.models = Some(vec![model_row("a", "A", "m")]);
        let row = s.take_model_selection().expect("model row");
        assert_eq!(row.model_id, "m");
        assert!(s.models.is_none());
        assert!(s.providers.is_none());

        let mut s = test_state();
        s.history = Some(vec![run("a", "Alpha work", None, 1000)]);
        let id = s.take_history_selection().expect("run id");
        assert_eq!(id, "a");
        assert!(s.history.is_none());
    }

    #[test]
    fn fmt_day_renders_reference_shape() {
        // 2026-09-27 12:00:00 UTC; Local rendering keeps the calendar day
        // for any sane timezone (UTC±14 stays on the 27th at noon).
        let label = fmt_day(1790510400000);
        assert!(
            label.starts_with("Sun Sep 27 2026"),
            "unexpected day label: {label}"
        );
    }
}

#[cfg(test)]
mod picker_render_tests {
    use super::*;
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    fn test_state() -> TuiState {
        TuiState::new("test-session".to_string(), "test-model".to_string(), 0)
    }

    fn run(id: &str, title: &str, project: Option<&str>, ts: i64) -> pantheon_storage::RunListing {
        (
            id.to_string(),
            "completed".to_string(),
            ts,
            Some(title.to_string()),
            project.map(|p| p.to_string()),
            false,
            false,
        )
    }

    fn model_row(provider_id: &str, label: &str, model_id: &str) -> ModelRow {
        ModelRow {
            provider_id: provider_id.to_string(),
            provider_label: label.to_string(),
            model_id: model_id.to_string(),
            ctx: None,
        }
    }

    fn render_to_string(
        draw: impl FnOnce(&mut Frame, Rect, &TuiState),
        state: &TuiState,
    ) -> Vec<String> {
        render_at_width(draw, state, 84, 24)
    }

    /// Same as `render_to_string`, at an explicit size: phone widths
    /// (40-60 cols) are where fixed-width picker rows used to clip.
    fn render_at_width(
        draw: impl FnOnce(&mut Frame, Rect, &TuiState),
        state: &TuiState,
        width: u16,
        height: u16,
    ) -> Vec<String> {
        let backend = TestBackend::new(width, height);
        let mut term = Terminal::new(backend).unwrap();
        term.draw(|f| draw(f, f.area(), state)).unwrap();
        let buf = term.backend().buffer().clone();
        (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol().to_string())
                    .collect::<String>()
            })
            .collect()
    }

    #[test]
    fn history_renders_groups_search_and_footer() {
        let mut s = test_state();
        // Two different calendar days (2026-09-27 and 2026-09-26 noon UTC).
        s.history = Some(vec![
            run("a", "Alpha work", Some("alpha"), 1790510400000),
            run("b", "Beta work", Some("alpha"), 1790424000000),
        ]);
        s.history_own_project = Some("alpha".to_string());
        let lines = render_to_string(render_history, &s);
        let text = lines.join("\n");
        assert!(text.contains("Search"), "search header missing");
        assert!(
            text.contains("Sun Sep 27 2026"),
            "day group missing:\n{text}"
        );
        assert!(
            text.contains("Sat Sep 26 2026"),
            "day group missing:\n{text}"
        );
        assert!(text.contains("Alpha work"), "row missing");
        assert!(text.contains("ctrl+d"), "footer hints missing");
    }

    #[test]
    fn sidebar_omits_title_and_mode_duplicates() {
        let mut s = test_state();
        s.title = Some("My Session Title".to_string());
        s.blocks.push(TranscriptBlock {
            kind: BlockKind::UserMessage("hello".to_string()),
        });
        let lines = render_to_string(render_sidebar, &s);
        let text = lines.join("\n");
        assert!(
            !text.contains("My Session Title"),
            "sidebar must not repeat the tab-bar title: {text}"
        );
        assert!(
            text.contains("Turns:"),
            "agent view must still render its metadata: {text}"
        );
    }

    #[test]
    fn splash_bottom_line_is_context_limit_only() {
        let mut s = test_state();
        s.tokens_max = 256_000;
        s.mcp_servers = vec![("srv".to_string(), "ok".to_string())];
        s.plugin_count = 75;
        let text = render_to_string(render_splash_bottom, &s).join("\n");
        assert!(text.contains("Context limit: 256.0k"), "got: {text}");
        assert!(
            !text.contains("MCP"),
            "MCP must not be in the main view: {text}"
        );
        assert!(
            !text.contains("plugin"),
            "plugins must not be in the main view: {text}"
        );
        assert!(
            !text.contains(&format!("v{}", env!("CARGO_PKG_VERSION"))),
            "version must not be in the main view: {text}"
        );
    }

    #[test]
    fn splash_bottom_line_renders_nothing_without_a_known_limit() {
        let s = test_state();
        assert_eq!(s.tokens_max, 0);
        let text = render_to_string(render_splash_bottom, &s).join("\n");
        assert!(text.trim().is_empty(), "got: {text}");
    }

    #[test]
    fn sidebar_shows_mcp_plugins_and_version() {
        let mut s = test_state();
        s.mcp_servers = vec![("srv".to_string(), "ok".to_string())];
        s.plugin_count = 75;
        let text = render_to_string(render_sidebar, &s).join("\n");
        assert!(text.contains("1 MCP /mcp"), "got: {text}");
        assert!(text.contains("75 plugins /plugins"), "got: {text}");
        assert!(
            text.contains(&format!("v{}", env!("CARGO_PKG_VERSION"))),
            "got: {text}"
        );
    }

    #[test]
    fn token_line_below_box_increments_live_and_settles_on_usage() {
        // Prior usage: 100 tokens. Deltas bump the estimate (~4 chars
        // per token), so the token line BELOW the composer footer must
        // tick up with a `~` estimate marker; the provider's Usage
        // event then snaps it to the final number with no marker.
        // The footer row must carry no token count.
        let mut s = test_state();
        s.tokens_max = 256_000;
        let lines = |s: &TuiState| render_to_string(render_input_block, s);
        let provider_row = |s: &TuiState| {
            let ls = lines(s);
            ls.iter()
                .find(|l| l.contains("Build"))
                .cloned()
                .unwrap_or_default()
        };
        let token_line = |s: &TuiState| {
            let ls = lines(s);
            // The bottom hairline is the last all-─ line; the footer
            // rides below it, and the token line rides below the
            // footer, so it is two rows under the hairline.
            let bottom = ls
                .iter()
                .rposition(|l| !l.trim().is_empty() && l.trim().chars().all(|c| c == '─'))
                .expect("bottom hairline");
            ls.get(bottom + 2).cloned().unwrap_or_default()
        };
        assert!(!lines(&s).join("\n").contains("tok"), "idle must stay base");
        s.session_tokens = 100;
        assert!(
            !provider_row(&s).contains("tok"),
            "provider row must not duplicate tokens: {}",
            provider_row(&s)
        );
        assert_eq!(
            token_line(&s).trim(),
            "100 toks",
            "token line format wrong: {}",
            token_line(&s)
        );
        s.handle_model_event(ModelEvent::TextDelta {
            text: "Hello world, this is a test.".into(), // 28 chars -> +7
        });
        assert_eq!(
            token_line(&s).trim(),
            "~107 toks",
            "estimate must tick on first delta: {}",
            token_line(&s)
        );
        s.handle_model_event(ModelEvent::TextDelta {
            text: "12345678".into(), // 8 chars -> +2
        });
        assert_eq!(
            token_line(&s).trim(),
            "~109 toks",
            "estimate must tick on second delta: {}",
            token_line(&s)
        );
        s.handle_model_event(ModelEvent::Usage {
            usage: pantheon_providers::model_event::ModelUsage {
                input_tokens: 100,
                output_tokens: 50,
                total_tokens: 150,
                cost_usd: None,
            },
        });
        assert_eq!(
            token_line(&s).trim(),
            "250 toks",
            "usage accumulates across turns: {}",
            token_line(&s)
        );
        // The context limit is a meter, not a second copy of the count.
        s.tokens_max = 256_000;
        assert_eq!(
            token_line(&s).trim(),
            "250 toks",
            "the window must never repeat the counter: {}",
            token_line(&s)
        );
    }

    /// Full-frame TestBackend snapshot at one width: the redesigned
    /// layout (tabs, transcript, tool card, unified composer, and the
    /// inspector sidebar when wide enough). This is the strongest
    /// visual check available without a live terminal: it renders
    /// through the real `render()` path, not a hand-built line list.
    /// When `PANTHEON_SNAPSHOT_DIR` is set, the buffer text is also
    /// written there as `frame-{width}.txt` for human inspection.
    fn snapshot_frame(width: u16, height: u16) -> Vec<String> {
        let mut s = test_state();
        // The transcript's second speaker is the active agent
        // profile's name, not a hardcoded "Agent".
        s.variant = "coder".to_string();
        s.tabs.refresh_from_explicit(
            &[("r1".to_string(), Some("Session 1".to_string()))],
            |_| false,
            "r1",
        );
        s.show_sidebar = true;
        // term_width is a stored field updated from real terminal
        // resizes in the event loop; TestBackend does not set it, so
        // the snapshot must, or the >=160 sidebar gate never opens.
        s.term_width = width;
        s.blocks.push(TranscriptBlock {
            kind: BlockKind::UserMessage("find the largest files in my Downloads".to_string()),
        });
        s.blocks.push(TranscriptBlock {
            kind: BlockKind::AssistantMessage("scanning Downloads".to_string()),
        });
        s.blocks.push(TranscriptBlock {
            kind: BlockKind::ToolCall {
                name: "shell".to_string(),
                args: "{\"command\": \"find ~/Downloads -type f\"}".to_string(),
                ok: None,
                call_id: "c1".to_string(),
                started: Some(std::time::Instant::now()),
                duration: None,
                error: None,
                tokens: None,
                expanded: false,
                output: vec![],
            },
        });
        swarm_spawn(
            &mut s.blocks,
            Some("call-9".to_string()),
            None,
            "researcher",
        );
        s.input = "Yes, go ahead".to_string();
        let lines = draw_frame(&mut s, width, height);
        if let Ok(dir) = std::env::var("PANTHEON_SNAPSHOT_DIR") {
            let _ = std::fs::write(format!("{dir}/frame-{width}.txt"), lines.join("\n"));
        }
        lines
    }

    /// Render the real `render()` path into text lines at one size,
    /// for tests that build their own state.
    fn draw_frame(s: &mut TuiState, width: u16, height: u16) -> Vec<String> {
        use ratatui::backend::TestBackend;
        use ratatui::Terminal;
        let mut term = Terminal::new(TestBackend::new(width, height)).unwrap();
        term.draw(|f| render(s, f)).unwrap();
        let buf = term.backend().buffer().clone();
        (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol().to_string())
                    .collect::<String>()
            })
            .collect()
    }

    #[test]
    fn full_frame_snapshots_narrow_normal_wide() {
        let narrow = snapshot_frame(80, 24).join("\n");
        let normal = snapshot_frame(120, 30).join("\n");
        let wide = snapshot_frame(180, 40).join("\n");
        for (name, text) in [("narrow", &narrow), ("normal", &normal), ("wide", &wide)] {
            assert!(text.contains("User"), "{name} missing User label:\n{text}");
            assert!(
                text.contains("coder"),
                "{name} missing profile-name label:\n{text}"
            );
            assert!(
                text.contains("Test-model"),
                "{name} missing composer identity in the footer:\n{text}"
            );
            assert!(
                text.contains("Yes, go ahead"),
                "{name} missing composer:\n{text}"
            );
        }
        // Inspector sidebar only at >=160 cols, even when toggled on.
        assert!(
            !narrow.contains("Turns:"),
            "sidebar leaked at 80:\n{narrow}"
        );
        assert!(
            !normal.contains("Turns:"),
            "sidebar leaked at 120:\n{normal}"
        );
        assert!(wide.contains("Turns:"), "sidebar missing at 180:\n{wide}");
        assert!(
            wide.contains("Swarm"),
            "wide frame missing swarm block:\n{wide}"
        );
    }

    #[test]
    fn frame_ends_with_the_composer_footer_no_line_below_it() {
        // Baseline shape: the last non-blank frame line is the
        // composer's footer (identity left, Build right), with the
        // bottom hairline directly above it. A status line or an
        // alert strip below the footer fails this.
        for (w, h) in [(80u16, 24u16), (120, 30), (180, 40)] {
            let lines = snapshot_frame(w, h);
            let last = lines
                .iter()
                .rposition(|l| !l.trim().is_empty())
                .expect("frame must not be blank");
            assert!(
                lines[last].contains("Build"),
                "{w}x{h}: last non-blank line must be the composer footer, got {:?}:\n{}",
                lines[last],
                lines.join("\n")
            );
            assert!(
                lines[last - 1].trim().chars().all(|c| c == '─'),
                "{w}x{h}: bottom hairline must sit directly above the footer, got {:?}:\n{}",
                lines[last - 1],
                lines.join("\n")
            );
            assert!(
                lines.iter().filter(|l| l.contains("Test-model")).count() == 1,
                "{w}x{h}: composer identity must appear exactly once (in the footer):\n{}",
                lines.join("\n")
            );
        }
    }

    #[test]
    fn live_turn_shows_no_sweep_or_status_line() {
        // While a turn is live, the only live indicator is the
        // transcript's tool card header; no travelling sweep text, no
        // ready/awaiting status line anywhere in the frame.
        let mut s = test_state();
        s.variant = "coder".to_string();
        s.tabs.refresh_from_explicit(
            &[("r1".to_string(), Some("Session 1".to_string()))],
            |_| false,
            "r1",
        );
        s.term_width = 120;
        s.ready = false;
        s.blocks.push(TranscriptBlock {
            kind: BlockKind::UserMessage("find files".to_string()),
        });
        s.blocks.push(TranscriptBlock {
            kind: BlockKind::ToolCall {
                name: "find_files".to_string(),
                args: "{}".to_string(),
                ok: None,
                call_id: "c1".to_string(),
                started: Some(std::time::Instant::now()),
                duration: None,
                error: None,
                tokens: None,
                expanded: false,
                output: vec![],
            },
        });
        let lines = draw_frame(&mut s, 120, 30);
        let text = lines.join("\n");
        assert!(
            text.contains("Running:"),
            "tool card header missing:\n{text}"
        );
        assert!(
            !text.contains("Thinking..."),
            "sweep status leaked:\n{text}"
        );
        assert!(!text.contains("✓ ready"), "footer status leaked:\n{text}");
        let last = lines
            .iter()
            .rposition(|l| !l.trim().is_empty())
            .expect("frame must not be blank");
        assert!(
            lines[last].contains("Build"),
            "frame must still end with the composer footer:\n{text}"
        );
    }

    #[test]
    fn failing_mcp_shows_no_alert_strip_in_main_view() {
        // Health must not appear anywhere in the main frame; it lives in `/status`.
        let mut s = test_state();
        s.tabs.refresh_from_explicit(
            &[("r1".to_string(), Some("Session 1".to_string()))],
            |_| false,
            "r1",
        );
        s.term_width = 120;
        s.mcp_servers = vec![("broken-server".to_string(), "failed".to_string())];
        s.blocks.push(TranscriptBlock {
            kind: BlockKind::UserMessage("hello".to_string()),
        });
        let lines = draw_frame(&mut s, 120, 30);
        let text = lines.join("\n");
        assert!(
            !text.contains("broken-server"),
            "failing MCP must not surface in the main view:\n{text}"
        );
        assert!(!text.contains('⚠'), "alert strip leaked:\n{text}");
    }

    #[test]
    fn rewind_offer_renders_directly_above_composer() {
        // The rewind confirmation lost its footer; it now takes one
        // row directly above the composer box.
        let mut s = test_state();
        s.tabs.refresh_from_explicit(
            &[("r1".to_string(), Some("Session 1".to_string()))],
            |_| false,
            "r1",
        );
        s.term_width = 120;
        s.blocks.push(TranscriptBlock {
            kind: BlockKind::UserMessage("hello".to_string()),
        });
        s.rewind_offer = Some(RewindOffer {
            turn_no: 2,
            block_index: 0,
            preview: "hello".to_string(),
        });
        let lines = draw_frame(&mut s, 120, 30);
        let text = lines.join("\n");
        let rewind = lines
            .iter()
            .position(|l| l.contains("rewind turn 2"))
            .expect("rewind line missing");
        // The composer opens with its top hairline, an all-─ row,
        // directly under the rewind line.
        let top = rewind + 1;
        assert!(
            !lines[top].trim().is_empty() && lines[top].trim().chars().all(|c| c == '─'),
            "rewind line must sit directly above the composer top hairline, got {:?}:\n{text}",
            lines[top]
        );
    }

    #[test]
    fn assistant_label_uses_profile_name_with_pantheon_fallback() {
        // The second-speaker label is the active profile's name;
        // with no named profile it falls back to the pre-redesign
        // label "Pantheon", never a hardcoded "Agent".
        assert_eq!(agent_label("coder"), "coder");
        assert_eq!(agent_label(""), "Pantheon");
        assert_eq!(agent_label("   "), "Pantheon");
        for (label, expected) in [("researcher", "researcher"), ("Pantheon", "Pantheon")] {
            let th = theme::Theme::pantheon();
            let mut img = crate::richtext::ImagePaintState::new();
            let mut ctx = BlockRenderCtx {
                th: &th,
                img: &mut img,
                term_width: 84,
                live_tokens: 0,
                agent_label: label,
            };
            let block = TranscriptBlock {
                kind: BlockKind::AssistantMessage("hello".to_string()),
            };
            let mut lines: Vec<Line> = Vec::new();
            render_block(&mut lines, &block, false, false, &mut ctx);
            let first: String = lines[0].spans.iter().map(|s| s.content.as_ref()).collect();
            assert_eq!(first, expected);
        }
    }

    #[test]
    fn unified_composer_carries_identity_in_footer() {
        let mut s = test_state();
        s.effort = Some("off".to_string());
        let lines = render_to_string(render_input_block, &s);
        let text = lines.join("\n");
        assert!(
            text.contains("Test-model"),
            "composer missing identity: {text}"
        );
        // The old "? Commands" hint is gone with the box: the footer
        // carries identity and mode only.
        assert!(!text.contains("? Commands"), "hint must be gone: {text}");
        let footer = lines
            .iter()
            .find(|l| l.contains("Build"))
            .expect("footer row");
        assert!(
            footer.contains("Test-model"),
            "identity must ride the footer: {footer}"
        );
        assert!(
            !footer.contains("off"),
            "effort off must be hidden, not rendered: {footer}"
        );
        // The footer sits directly under the bottom hairline, which
        // sits under the prompt: hairline, prompt, hairline, footer.
        let top = lines
            .iter()
            .position(|l| !l.trim().is_empty() && l.trim().chars().all(|c| c == '─'))
            .expect("top hairline");
        let bottom = lines
            .iter()
            .rposition(|l| !l.trim().is_empty() && l.trim().chars().all(|c| c == '─'))
            .expect("bottom hairline");
        let footer_i = lines
            .iter()
            .position(|l| l.contains("Build"))
            .expect("footer");
        assert_eq!(top, 0, "composer must open with the top hairline: {text}");
        assert_eq!(bottom, 2, "bottom hairline must follow the prompt: {text}");
        assert_eq!(
            footer_i, 3,
            "footer must sit directly under the bottom hairline: {text}"
        );
    }

    #[test]
    fn composer_subagent_count_appears_only_when_active() {
        let s = test_state();
        let lines = render_to_string(render_input_block, &s);
        let text = lines.join("\n");
        assert!(!text.contains("agent"), "count must hide at 0: {text}");

        let mut s = test_state();
        s.subagents.push(activity::SubAgentRecord {
            name: "researcher".to_string(),
            status: activity::SubAgentStatus::Running,
            parent_run_id: "r1".to_string(),
            spawned_ms: 0,
            finished_ms: None,
        });
        s.subagents.push(activity::SubAgentRecord {
            name: "done-one".to_string(),
            status: activity::SubAgentStatus::Done,
            parent_run_id: "r1".to_string(),
            spawned_ms: 0,
            finished_ms: Some(1),
        });
        let lines = render_to_string(render_input_block, &s);
        let text = lines.join("\n");
        assert!(text.contains("1 agent"), "only Running counts: {text}");
        assert!(!text.contains("2 agent"), "Done must not count: {text}");
    }

    fn swarm_text(block: &TranscriptBlock) -> String {
        let th = theme::Theme::pantheon();
        let mut img = crate::richtext::ImagePaintState::new();
        let mut ctx = BlockRenderCtx {
            th: &th,
            img: &mut img,
            term_width: 84,
            live_tokens: 0,
            agent_label: "Pantheon",
        };
        let mut lines: Vec<Line> = Vec::new();
        render_block(&mut lines, block, false, false, &mut ctx);
        lines
            .iter()
            .map(|l| {
                l.spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn swarm_block_renders_count_and_agent_rows() {
        let mut blocks = Vec::new();
        swarm_spawn(&mut blocks, Some("call-1".to_string()), None, "researcher");
        swarm_spawn(&mut blocks, Some("call-1".to_string()), None, "coder");
        assert_eq!(blocks.len(), 1, "same call id must share one block");
        let text = swarm_text(&blocks[0]);
        assert!(text.contains("Swarm · 2 agents"), "got: {text}");
        assert!(
            text.contains("researcher · ") && text.contains("running"),
            "got: {text}"
        );
        assert!(
            text.contains("coder · ") && text.contains("running"),
            "got: {text}"
        );
        assert_eq!(
            text.matches("researcher").count(),
            1,
            "each agent row must render exactly once: {text}"
        );
    }

    #[test]
    fn swarm_double_announce_does_not_duplicate_rows() {
        let mut blocks = Vec::new();
        swarm_spawn(&mut blocks, Some("call-1".to_string()), None, "researcher");
        swarm_spawn(&mut blocks, Some("call-1".to_string()), None, "researcher");
        assert_eq!(blocks.len(), 1);
        let text = swarm_text(&blocks[0]);
        assert!(text.contains("Swarm · 1 agent"), "got: {text}");
        assert_eq!(text.matches("researcher").count(), 1, "got: {text}");
    }

    #[test]
    fn swarm_different_call_ids_and_no_call_id_stay_separate() {
        let mut blocks = Vec::new();
        swarm_spawn(&mut blocks, Some("call-1".to_string()), None, "researcher");
        swarm_spawn(&mut blocks, Some("call-2".to_string()), None, "coder");
        swarm_spawn(&mut blocks, None, None, "explorer");
        swarm_spawn(&mut blocks, None, None, "explorer");
        assert_eq!(blocks.len(), 4, "distinct groups must not merge");
        let all: Vec<String> = blocks.iter().map(swarm_text).collect();
        assert_eq!(
            all.join("\n").matches("explorer").count(),
            2,
            "no-call-id spawns keep one row each, never merged: {all:?}"
        );
    }

    #[test]
    fn swarm_completion_flips_only_its_own_row() {
        let mut blocks = Vec::new();
        swarm_spawn(&mut blocks, Some("call-1".to_string()), None, "researcher");
        swarm_spawn(&mut blocks, Some("call-1".to_string()), None, "coder");
        swarm_complete(&mut blocks, Some("call-1"), "researcher");
        let text = swarm_text(&blocks[0]);
        assert!(
            text.contains("researcher · ") && text.contains("done"),
            "got: {text}"
        );
        assert!(
            text.contains("coder · ") && text.contains("running"),
            "got: {text}"
        );
        swarm_complete(&mut blocks, Some("call-1"), "unknown-agent");
        let text = swarm_text(&blocks[0]);
        assert!(
            !text.contains("unknown-agent"),
            "completion must not invent rows"
        );
    }

    #[test]
    fn approval_card_renders_inline_in_transcript_flow() {
        let th = theme::Theme::pantheon();
        let mut img = crate::richtext::ImagePaintState::new();
        let mut ctx = BlockRenderCtx {
            th: &th,
            img: &mut img,
            term_width: 84,
            live_tokens: 0,
            agent_label: "Pantheon",
        };
        let block = TranscriptBlock {
            kind: BlockKind::Approval {
                tool: "shell".to_string(),
                sentence: "Run this command?".to_string(),
                target: "rm x".to_string(),
                decision: None,
            },
        };
        let mut lines: Vec<Line> = Vec::new();
        render_block(&mut lines, &block, false, false, &mut ctx);
        let text = lines
            .iter()
            .map(|l| {
                l.spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("Permission required"), "got: {text}");
        assert!(lines.len() > 1, "card must be transcript lines: {text}");
    }

    #[test]
    fn long_assistant_line_wraps_and_rewraps_when_width_shrinks() {
        // The exact bug Umar saw: a long assistant line was clipped
        // at the viewport edge ("Sunlight looks whi…") with no
        // continuation. It must wrap at the transcript width, and
        // re-wrap (more lines) when that width shrinks, e.g. when
        // the sidebar opens, with no text lost.
        let text = "Sunlight looks white because it is made of all the colours of the rainbow mixed together, and when they reach your eyes at the same time your brain sees them as white light, not as separate colours.";
        let render_at = |width: u16| -> Vec<String> {
            let th = theme::Theme::pantheon();
            let mut img = crate::richtext::ImagePaintState::new();
            let mut ctx = BlockRenderCtx {
                th: &th,
                img: &mut img,
                term_width: width,
                live_tokens: 0,
                agent_label: "Pantheon",
            };
            let block = TranscriptBlock {
                kind: BlockKind::AssistantMessage(text.to_string()),
            };
            let mut lines: Vec<Line> = Vec::new();
            render_block(&mut lines, &block, false, false, &mut ctx);
            // First line is the speaker label; the rest is the prose.
            lines[1..]
                .iter()
                .map(|l| {
                    l.spans
                        .iter()
                        .map(|s| s.content.as_ref())
                        .collect::<String>()
                })
                .collect()
        };
        for width in [80u16, 120] {
            let prose = render_at(width);
            assert!(prose.len() > 1, "must wrap at {width}: {prose:?}");
            for l in &prose {
                assert!(
                    l.chars().count() <= width as usize,
                    "line over {width}: [{l}]"
                );
            }
            assert_eq!(prose.join(" "), text, "no text lost at {width}");
            assert!(
                prose.join(" ").contains("separate colours."),
                "tail must survive wrapping at {width}"
            );
        }
        // Sidebar opens: transcript width shrinks 120 -> 80, so the
        // same message re-wraps into more lines, still complete.
        assert!(
            render_at(80).len() > render_at(120).len(),
            "narrower transcript must wrap into more lines"
        );
    }

    #[test]
    fn timeline_toggle_opens_and_dismisses_to_base() {
        let mut s = test_state();
        assert!(s.timeline.is_none());
        s.toggle_timeline();
        assert!(s.timeline.is_some(), "timeline must open");
        s.toggle_timeline();
        assert!(s.timeline.is_none(), "dismiss must return to base layout");
    }

    #[test]
    fn provider_survives_fallback_and_renders_provider_colon_model() {
        // The bug: after a fallback, `state.model` became the bare
        // model id ("auto"), so the row rendered "Provider: auto": the model sitting in the
        // provider slot. After the fix the
        // provider must survive fallback and `/model`-style switches,
        // and the row must read `Provider: <Provider>: <Model> •
        // Build`. "exoseed" has no catalog label distinct from its id
        // in tests, so the display-name override map supplies the
        // brand's camel-case "ExoSeed"; the assertion that matters is
        // that the provider segment is the provider, not the model.
        let mut s = test_state();
        s.model = "exoseed/auto".to_string();
        // The main-view footer drops the `Provider:` prefix the old
        // box row carried, but the provider: model identity itself
        // is the same spans. The footer is the row carrying the mode
        // word, whatever the model happens to be.
        let provider_row = |s: &TuiState| {
            render_to_string(render_input_block, s)
                .into_iter()
                .find(|l| l.contains("Build") || l.contains("Plan"))
                .unwrap_or_default()
        };
        assert!(
            provider_row(&s).contains("ExoSeed: Auto"),
            "splash-time row wrong: {}",
            provider_row(&s)
        );
        // Same provider/model Attempt: no spurious routing line, and
        // the provider is not lost.
        s.handle_model_event(ModelEvent::Attempt {
            provider: "exoseed".into(),
            model: "auto".into(),
            chain_index: 0,
            streaming: true,
        });
        assert_eq!(s.model, "exoseed/auto");
        assert!(
            !s.blocks
                .iter()
                .any(|b| matches!(&b.kind, BlockKind::Status(t) if t.contains("routing:"))),
            "same-model Attempt must not print a routing line"
        );
        // Fallback to the same provider/model (e.g. a new chain
        // entry): provider must still be there afterwards.
        s.handle_model_event(ModelEvent::Fallback {
            from_index: 0,
            from_provider: "exoseed".into(),
            from_model: "auto".into(),
            from_code: "PROVIDER_HTTP".into(),
            from_cause: "timeout".into(),
            to_index: 1,
            to_provider: "exoseed".into(),
            to_model: "auto".into(),
        });
        assert_eq!(s.model, "exoseed/auto");
        assert!(
            provider_row(&s).contains("ExoSeed: Auto"),
            "fallback lost the provider: {}",
            provider_row(&s)
        );
        // Switch to a different provider/model: row follows, provider
        // segment is the new provider, never the model id.
        s.handle_model_event(ModelEvent::Attempt {
            provider: "openai".into(),
            model: "gpt-4o".into(),
            chain_index: 1,
            streaming: true,
        });
        assert_eq!(s.model, "openai/gpt-4o");
        let row = provider_row(&s);
        assert!(
            row.contains("OpenAI: Gpt-4o") && !row.trim_start().starts_with("Gpt-4o"),
            "switch row wrong (provider must not be the model): {row}"
        );
        // Splash and transcript composer rows agree: both use the
        // same provider-row renderer.
        s.model = "exoseed/auto".to_string();
        let splash = render_to_string(render_composer_box, &s).join("\n");
        assert!(
            splash.contains("Provider: ExoSeed: Auto"),
            "splash row must agree with transcript row: {splash}"
        );
    }

    #[test]
    fn composer_ctx_appears_only_at_nearly_full() {
        // The `ctx NN%` element in the provider row appears only at
        // or above the single shared threshold (default 80%, from
        // `[tui] context_warn_pct`, the same value the sidebar context
        // meter warns at. The composer's token line is now one cumulative
        // counter, so this test checks only the percentage element.
        let mut s = test_state();
        s.tokens_max = 1000;
        s.tokens_used = 500;
        let text = render_to_string(render_input_block, &s).join("\n");
        assert!(
            !text.contains("ctx 50%"),
            "ctx% must hide below 80%: {text}"
        );
        s.tokens_used = 790;
        let text = render_to_string(render_input_block, &s).join("\n");
        assert!(
            !text.contains("ctx 79%"),
            "ctx% must hide below 80%: {text}"
        );
        s.tokens_used = 800;
        let text = render_to_string(render_input_block, &s).join("\n");
        assert!(text.contains("ctx 80%"), "ctx must appear at >=80%: {text}");
        // A configured threshold moves the row with it.
        s.context_warn_pct = 50.0;
        s.tokens_used = 500;
        let text = render_to_string(render_input_block, &s).join("\n");
        assert!(
            text.contains("ctx 50%"),
            "ctx must follow context_warn_pct: {text}"
        );
    }

    #[test]
    fn context_warn_pct_resolves_from_tui_section() {
        assert_eq!(resolve_context_warn_pct(None), 80.0);
        let mut cfg = crate::config::Config::default();
        assert_eq!(resolve_context_warn_pct(Some(&cfg)), 80.0);
        cfg.tui = Some(crate::config::TuiSection {
            context_warn_pct: Some(60.0),
            ..Default::default()
        });
        assert_eq!(resolve_context_warn_pct(Some(&cfg)), 60.0);
        // Out of range falls back instead of warning always or never.
        cfg.tui = Some(crate::config::TuiSection {
            context_warn_pct: Some(0.0),
            ..Default::default()
        });
        assert_eq!(resolve_context_warn_pct(Some(&cfg)), 80.0);
        cfg.tui = Some(crate::config::TuiSection {
            context_warn_pct: Some(101.0),
            ..Default::default()
        });
        assert_eq!(resolve_context_warn_pct(Some(&cfg)), 80.0);
    }

    #[test]
    fn composer_mode_word_follows_plan_mode() {
        let mut s = test_state();
        s.plan_mode = false;
        let text = render_to_string(render_input_block, &s).join("\n");
        assert!(text.contains("Build"), "Build mode word missing: {text}");
        s.plan_mode = true;
        let text = render_to_string(render_input_block, &s).join("\n");
        assert!(text.contains("Plan"), "Plan mode word missing: {text}");
    }

    #[test]
    fn base_composer_is_hairline_framed() {
        let s = test_state();
        let lines = render_to_string(render_input_block, &s);
        let text = lines.join("\n");
        // No box any more: edge-to-edge hairlines frame the
        // composer, no side borders or corners.
        assert!(
            !text.contains('╭') && !text.contains('╰') && !text.contains('│'),
            "composer must not draw a box: {text}"
        );
        // Exactly 4 rows: top hairline, prompt, bottom hairline,
        // footer. A separate status row would be a fifth.
        let top = lines
            .iter()
            .position(|l| !l.trim().is_empty() && l.trim().chars().all(|c| c == '─'))
            .expect("top hairline");
        let bottom = lines
            .iter()
            .rposition(|l| !l.trim().is_empty() && l.trim().chars().all(|c| c == '─'))
            .expect("bottom hairline");
        assert_eq!(top, 0, "composer must open with the top hairline: {text}");
        assert_eq!(bottom - top, 2, "composer must be exactly 4 rows: {text}");
        // Hairlines run the full width, edge to edge.
        for row in [&lines[top], &lines[bottom]] {
            assert_eq!(
                row.trim().chars().count(),
                84,
                "hairline must span the full width: {row:?} in {text}"
            );
        }
    }

    #[test]
    fn providers_render_alphabetical_with_search() {
        let mut s = test_state();
        // Built through provider_rows, the way production populates the
        // picker: the sort invariant lives there, not in the test data.
        s.providers = Some(provider_rows(&[
            model_row("zeta", "Zeta", "z1"),
            model_row("zeta", "Zeta", "z2"),
            model_row("zeta", "Zeta", "z3"),
            model_row("alpha", "Alpha", "a1"),
        ]));
        let lines = render_to_string(render_providers, &s);
        let text = lines.join("\n");
        assert!(text.contains("Search"), "search header missing");
        let ai = text.find("Alpha").unwrap();
        let zi = text.find("Zeta").unwrap();
        assert!(ai < zi, "providers not alphabetical");
        assert!(text.contains("3 models"), "model count missing");
        assert!(text.contains("Esc closes"), "footer missing");
    }

    #[test]
    fn models_render_ctx_badge_right_aligned() {
        let mut s = test_state();
        s.models = Some(vec![
            ModelRow {
                provider_id: "p".into(),
                provider_label: "Pee".into(),
                model_id: "big-model".into(),
                ctx: Some(1_000_000),
            },
            ModelRow {
                provider_id: "p".into(),
                provider_label: "Pee".into(),
                model_id: "small-model".into(),
                ctx: Some(128_000),
            },
        ]);
        s.model = "p/big-model".to_string();
        let lines = render_to_string(render_models, &s);
        let text = lines.join("\n");
        assert!(text.contains("1M ctx"), "badge missing");
        assert!(text.contains("128k ctx"), "badge missing");
        assert!(text.contains("\u{25cf}"), "current marker missing");
        // Badge hugs the right edge of its row (before the border).
        let badge_line = lines.iter().find(|l| l.contains("1M ctx")).unwrap();
        let pos = badge_line.find("1M ctx").unwrap();
        assert!(
            pos + "1M ctx".len() + 1 >= 82,
            "badge not right-aligned: [{badge_line}]"
        );
    }

    #[test]
    fn models_render_narrow_keeps_badge_and_footer() {
        // Phone width: a 40-char model name used to push the ctx
        // badge off the right edge. The name shrinks, the badge stays.
        let mut s = test_state();
        s.models = Some(vec![ModelRow {
            provider_id: "llm-router".into(),
            provider_label: "LLM Router".into(),
            model_id: "a-very-long-model-name-that-exceeds-the-card".into(),
            ctx: Some(256_000),
        }]);
        s.model = "llm-router/a-very-long-model-name-that-exceeds-the-card".to_string();
        let lines = render_at_width(render_models, &s, 40, 24);
        let text = lines.join("\n");
        assert!(
            text.contains("256k ctx"),
            "badge clipped at 40 cols:\n{text}"
        );
        assert!(
            text.contains("a-very-long-model"),
            "model name missing at 40 cols:\n{text}"
        );
        assert!(
            text.contains("Enter switches"),
            "footer clipped at 40 cols:\n{text}"
        );
    }

    #[test]
    fn providers_render_narrow_keeps_model_count() {
        let mut s = test_state();
        s.providers = Some(provider_rows(&[model_row(
            "llm-router",
            "A Very Long Provider Name That Exceeds The Card",
            "router",
        )]));
        let lines = render_at_width(render_providers, &s, 40, 24);
        let text = lines.join("\n");
        assert!(
            text.contains("1 models"),
            "model count clipped at 40 cols:\n{text}"
        );
        assert!(
            text.contains("A Very Long Provider"),
            "provider label missing at 40 cols:\n{text}"
        );
        assert!(text.contains("Esc closes"), "footer clipped:\n{text}");
    }

    #[test]
    fn history_renders_narrow_keeps_age_and_footer() {
        let mut s = test_state();
        s.history = Some(vec![run(
            "a",
            "A very long session title that exceeds the card width easily",
            Some("a-very-long-project-name"),
            1790510400000,
        )]);
        s.history_all_projects = true;
        let lines = render_at_width(render_history, &s, 40, 24);
        let text = lines.join("\n");
        // The age token is time-dependent; compute it the same way
        // the renderer does, so the test checks it survives, not its value.
        let age = fmt_age(1790510400000);
        assert!(
            text.contains(&age),
            "age clipped at 40 cols (want {age}):\n{text}"
        );
        assert!(
            text.contains("ctrl+d"),
            "footer hints clipped at 40 cols:\n{text}"
        );
        assert!(
            text.contains("rename"),
            "footer hints clipped at 40 cols:\n{text}"
        );
    }

    #[test]
    fn permissions_render_narrow_keeps_footer() {
        let mut s = test_state();
        s.permissions = Some(PermissionsPanel::new(Policy::baseline()));
        let lines = render_at_width(render_permissions, &s, 40, 24);
        let text = lines.join("\n");
        assert!(text.contains("Esc"), "footer clipped at 40 cols:\n{text}");
        assert!(
            text.contains("Filter"),
            "filter header missing at 40 cols:\n{text}"
        );
    }

    #[test]
    fn diff_wraps_long_lines_at_phone_width() {
        // A diff line longer than the screen used to be cut silently
        // at the right edge. It now wraps, so the tail survives.
        let mut s = test_state();
        s.term_width = 40;
        s.blocks.push(TranscriptBlock {
            kind: BlockKind::Diff {
                lines: vec![
                    crate::diffview::DiffLine::FileHeader("src/session.rs".to_string()),
                    crate::diffview::DiffLine::Add(
                        "let very_long_variable_name = compute_something_important_here();"
                            .to_string(),
                    ),
                ],
                expanded: true,
            },
        });
        let lines = draw_frame(&mut s, 40, 24);
        let text = lines.join("\n");
        // Wrapping splits mid-word across rows, so join the rows
        // back together before checking: no char may be lost.
        let joined = lines.join("");
        assert!(
            joined.contains("compute_something_important_here"),
            "diff tail clipped at 40 cols:\n{text}"
        );
    }

    #[test]
    fn full_frame_at_phone_width_keeps_composer_and_no_sidebar() {
        // 40 cols is a phone terminal in portrait: the composer and
        // the transcript must still render, and the inspector sidebar
        // must not appear below 160 cols.
        for w in [40u16, 60] {
            let lines = snapshot_frame(w, 24);
            let text = lines.join("\n");
            assert!(text.contains("User"), "{w} cols missing User:\n{text}");
            assert!(
                text.contains("Yes, go ahead"),
                "{w} cols missing composer:\n{text}"
            );
            assert!(
                !text.contains("Turns:"),
                "sidebar leaked at {w} cols:\n{text}"
            );
        }
    }
}

#[cfg(test)]
mod block_at_line_tests {
    #[test]
    fn block_at_line_resolves_headers_and_bodies() {
        let starts = vec![0, 5, 12];
        // Exact header lines resolve to their block.
        assert_eq!(super::block_at_line(&starts, 0), Some(0));
        assert_eq!(super::block_at_line(&starts, 5), Some(1));
        assert_eq!(super::block_at_line(&starts, 12), Some(2));
        // Body lines resolve to the owning block.
        assert_eq!(super::block_at_line(&starts, 3), Some(0));
        assert_eq!(super::block_at_line(&starts, 11), Some(1));
        assert_eq!(super::block_at_line(&starts, 99), Some(2));
    }

    #[test]
    fn block_at_line_empty_map_resolves_nothing() {
        assert_eq!(super::block_at_line(&[], 0), None);
        assert_eq!(super::block_at_line(&[], 7), None);
    }
}

#[cfg(test)]
mod streaming_response_tests {
    use super::*;

    #[test]
    fn streamed_text_deltas_build_one_assistant_message() {
        let mut state = TuiState::new("run-stream".into(), "test-model".into(), 0);
        state.handle_model_event(ModelEvent::TextDelta {
            text: "Hello ".into(),
        });
        state.handle_model_event(ModelEvent::TextDelta {
            text: "there.".into(),
        });

        let assistant: Vec<_> = state
            .blocks
            .iter()
            .filter_map(|block| match &block.kind {
                BlockKind::AssistantMessage(text) => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(assistant, ["Hello there."]);
    }

    // Local helpers: this module has no shared `test_state` /
    // `render_to_string` (those live in sibling test modules and are
    // not visible here).
    fn test_state() -> TuiState {
        TuiState::new("test-session".to_string(), "test-model".to_string(), 0)
    }

    fn render_to_string(
        draw: impl FnOnce(&mut Frame, Rect, &TuiState),
        state: &TuiState,
    ) -> Vec<String> {
        use ratatui::{backend::TestBackend, Terminal};
        let backend = TestBackend::new(84, 24);
        let mut term = Terminal::new(backend).unwrap();
        term.draw(|f| draw(f, f.area(), state)).unwrap();
        let buf = term.backend().buffer().clone();
        (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol().to_string())
                    .collect::<String>()
            })
            .collect()
    }

    #[test]
    fn thinking_block_settles_with_measured_duration() {
        let mut state = TuiState::new("run-thinking".into(), "test-model".into(), 0);
        state.handle_model_event(ModelEvent::ReasoningDelta { text: "hmm".into() });
        state.handle_model_event(ModelEvent::TextDelta {
            text: "answer".into(),
        });
        let thinking = state.blocks.iter().find_map(|block| match &block.kind {
            BlockKind::Thinking { duration, .. } => Some(*duration),
            _ => None,
        });
        assert!(
            thinking.flatten().is_some(),
            "settled thinking block must carry a measured duration"
        );
    }

    #[test]
    fn thinking_settles_across_intervening_status_line() {
        // A Status line landing between reasoning and the next text event must not
        // consume `thinking_started_at` while the last block is no longer Thinking, or
        // the duration is lost.
        let mut state = TuiState::new("run-thinking".into(), "test-model".into(), 0);
        state.handle_model_event(ModelEvent::ReasoningDelta { text: "hmm".into() });
        state.blocks.push(TranscriptBlock {
            kind: BlockKind::Status("routing: x unavailable".into()),
        });
        state.handle_model_event(ModelEvent::TextDelta {
            text: "answer".into(),
        });
        let thinking = state.blocks.iter().find_map(|block| match &block.kind {
            BlockKind::Thinking { duration, .. } => Some(*duration),
            _ => None,
        });
        assert!(
            thinking.flatten().is_some(),
            "intervening Status must not lose the thinking duration"
        );
        assert!(state.thinking_started_at.is_none());
    }

    #[test]
    fn begin_turn_resets_live_estimate_not_cumulative_tokens() {
        let mut state = test_state();
        state.ready = true;
        state.session_tokens = 500;
        state.tokens_used = 120;
        state.turn_estimate = 42;
        assert!(state.begin_turn("hi".into()));
        assert_eq!(
            state.turn_estimate, 0,
            "new turn must not start at the old total"
        );
        assert_eq!(state.session_tokens, 500, "session spend stays cumulative");
        assert_eq!(
            state.tokens_used, 120,
            "the context meter keeps its last turn"
        );
    }

    #[test]
    fn collect_merges_a_burst_and_followup_replaces() {
        use pantheon_api::config::QueueMode;
        let mut state = test_state();
        state.session_id = "run-q".into();
        state.ready = false;

        state.queue_mode = QueueMode::Collect;
        assert!(!state.begin_turn("first".into()));
        assert!(!state.begin_turn("second".into()));
        assert_eq!(
            state.queued_message(),
            Some("first\n\nsecond"),
            "collect keeps both messages, separated"
        );

        state.queue_mode = QueueMode::Followup;
        assert!(!state.begin_turn("third".into()));
        assert_eq!(state.queued_message(), Some("third"));
    }

    #[test]
    fn queue_modes_parse_with_aliases() {
        use pantheon_api::config::QueueMode;
        assert_eq!(QueueMode::parse("steer"), Some(QueueMode::Steer));
        assert_eq!(QueueMode::parse("queue"), Some(QueueMode::Followup));
        assert_eq!(QueueMode::parse("batch"), Some(QueueMode::Collect));
        assert_eq!(QueueMode::parse("cancel"), Some(QueueMode::Interrupt));
        assert_eq!(QueueMode::parse("nonsense"), None);
        assert_eq!(QueueMode::default(), QueueMode::Followup);
    }

    #[test]
    fn queued_messages_are_keyed_by_run() {
        let mut state = test_state();
        state.session_id = "run-a".into();
        state.ready = false;
        assert!(!state.begin_turn("for A".into()));
        assert_eq!(state.queued_message(), Some("for A"));
        state.session_id = "run-b".into();
        assert_eq!(state.queued_message(), None);
        state.queue_message("run-b", "for B".into());
        assert_eq!(state.take_queued_for("run-a"), Some("for A".into()));
        assert_eq!(state.take_queued_for("run-b"), Some("for B".into()));
        assert!(state.queued_messages.is_empty());
    }

    #[test]
    fn lease_sync_derives_visible_turn_state() {
        let mut state = test_state();
        state.session_id = "run-b".into();
        state.ready = false;
        state.active_run = Some("run-a".into());
        state.interrupted = true;
        state.sync_turn_state_from_lease(false);
        assert!(state.ready);
        assert_eq!(state.active_run, None);
        assert_eq!(state.status_line, "ready");
        assert!(!state.interrupted);
        state.sync_turn_state_from_lease(true);
        assert!(!state.ready);
        assert_eq!(state.active_run.as_deref(), Some("run-b"));
        assert_eq!(state.status_line, "working");
    }

    #[test]
    fn background_attention_marks_only_that_tab() {
        let mut state = test_state();
        state.tabs.refresh_from_explicit(
            &[
                ("run-a".into(), Some("A".into())),
                ("run-b".into(), Some("B".into())),
            ],
            |_| false,
            "run-a",
        );
        state.session_id = "run-a".into();
        state.on_background_turn_complete("run-b");
        let a = state.tabs.tabs().iter().find(|t| t.run_id == "run-a");
        let b = state.tabs.tabs().iter().find(|t| t.run_id == "run-b");
        assert_eq!(a.map(|t| t.attention), Some(false));
        assert_eq!(b.map(|t| t.attention), Some(true));
    }

    #[test]
    fn live_estimate_counts_chars_not_bytes() {
        let mut state = test_state();
        state.bump_estimate("ああああ"); // 4 chars, 12 bytes
        assert_eq!(state.turn_estimate, 1, "byte count would give 3");
    }

    #[test]
    fn tool_completed_flips_only_exact_call_id() {
        let mut state = test_state();
        let tool_block = |call_id: &str| TranscriptBlock {
            kind: BlockKind::ToolCall {
                name: "shell".into(),
                args: "{}".into(),
                ok: None,
                call_id: call_id.into(),
                started: Some(std::time::Instant::now()),
                duration: None,
                error: None,
                tokens: None,
                expanded: false,
                output: vec![],
            },
        };
        state.blocks.push(tool_block("call-a"));
        state.blocks.push(tool_block("call-b"));
        state.handle_runtime_event(&RuntimeErrorEvent::ToolCompleted {
            run_id: "test-session".into(),
            call_id: "call-b".into(),
            tool: "shell".into(),
            provenance: pantheon_api::provenance::Provenance::system("test"),
        });
        let oks: Vec<Option<bool>> = state
            .blocks
            .iter()
            .map(|b| match &b.kind {
                BlockKind::ToolCall { ok, .. } => *ok,
                _ => None,
            })
            .collect();
        assert_eq!(
            oks,
            vec![None, Some(true)],
            "parallel call-a must stay running"
        );
    }

    #[test]
    fn approval_resolves_by_tool_not_recency() {
        let mut state = test_state();
        let card = |tool: &str| TranscriptBlock {
            kind: BlockKind::Approval {
                tool: tool.into(),
                sentence: "run it".into(),
                target: "x".into(),
                decision: None,
            },
        };
        state.blocks.push(card("shell"));
        state.blocks.push(card("read_file"));
        state.resolve_approval_block_for(Some("shell"), Some(false));
        let decisions: Vec<Option<bool>> = state
            .blocks
            .iter()
            .map(|b| match &b.kind {
                BlockKind::Approval { decision, .. } => *decision,
                _ => None,
            })
            .collect();
        assert_eq!(
            decisions,
            vec![Some(false), None],
            "the older shell card, not the newest card, must resolve"
        );
    }

    #[test]
    fn reset_ephemeral_clears_modal_state_and_meter() {
        let mut state = test_state();
        state.ready = false;
        state.tokens_used = 99;
        state.cost_cents = 5;
        state.pending_approval = Some(("run".into(), "c:shell:{}".into()));
        state.pending_confirm = Some(ConfirmAction::ClearTranscript);
        state.pending_reflect = Some(vec![]);
        state.checkpoint_names.push("before-refactor".into());
        state.approvals.insert(
            "test-session".into(),
            ("c:shell:{}".into(), "shell".into(), "{}".into()),
        );
        assert!(state.reset_ephemeral());
        assert!(state.pending_approval.is_none());
        assert!(state.pending_confirm.is_none());
        assert!(state.pending_reflect.is_none());
        assert!(state.checkpoint_names.is_empty());
        assert!(!state.approvals.contains_key("test-session"));
        assert_eq!(state.tokens_used, 0);
        assert_eq!(state.cost_cents, 0);
    }

    #[test]
    fn clear_transient_modals_clears_overlays_not_parked_maps() {
        let mut state = test_state();
        state.rewind_offer = Some(RewindOffer {
            turn_no: 1,
            block_index: 0,
            preview: "hi".into(),
        });
        state.pending_confirm = Some(ConfirmAction::ClearTranscript);
        state.form_fill = Some(FormFill {
            ui_id: "u".into(),
            revision: 1,
            node_id: "n".into(),
            action_id: "a".into(),
            title: "form".into(),
            fields: vec![],
            index: 0,
            values: serde_json::Map::new(),
        });
        state.checkpoint_names.push("cp".into());
        state.approvals.insert(
            "other-run".into(),
            ("c:shell:{}".into(), "shell".into(), "{}".into()),
        );
        state.clear_transient_modals();
        assert!(state.rewind_offer.is_none());
        assert!(state.pending_confirm.is_none());
        assert!(state.form_fill.is_none());
        assert!(state.checkpoint_names.is_empty());
        assert!(
            state.approvals.contains_key("other-run"),
            "parked decisions for other runs survive; switch rehydrates from them"
        );
    }

    #[test]
    fn toggle_sidebar_arms_overlay_only_below_160() {
        let mut state = test_state();
        state.term_width = 200;
        state.show_sidebar = false;
        state.toggle_sidebar();
        assert!(state.show_sidebar);
        assert!(
            !state.sidebar_overlay,
            "wide toggle must not arm the overlay"
        );
        assert!(!state.sidebar_overlay_open());
        state.term_width = 100;
        state.toggle_sidebar(); // off
        state.toggle_sidebar(); // on, narrow
        assert!(state.sidebar_overlay);
        assert!(state.sidebar_overlay_open());
        state.term_width = 160;
        assert!(
            !state.sidebar_overlay_open(),
            "160 is split territory, not overlay"
        );
        state.term_width = 159;
        assert!(
            state.sidebar_overlay_open(),
            "100-159 must dismiss via Esc too"
        );
    }

    #[test]
    fn vertical_move_preserves_column_across_short_line() {
        let mut state = test_state();
        state.set_composer_text("abcdef\ngh\nijklmnop".into());
        state.input_cursor = 6; // end of line 0, column 6
        assert!(state.composer_move_vertical(1));
        assert_eq!(state.input_cursor, 6 + 1 + 2, "short line clamps to 2");
        assert!(state.composer_move_vertical(1));
        assert_eq!(
            state.input_cursor,
            6 + 1 + 2 + 1 + 6,
            "down again must return to column 6, not stay at 2"
        );
    }

    #[test]
    fn composer_prompt_shows_cursor_line_with_count() {
        let mut state = test_state();
        state.set_composer_text("first line\nsecond line\nthird".into());
        state.input_cursor = 11; // inside line 2 ("second line")
        state.is_inputting = true;
        let spans = composer_prompt_spans(&state, &state.theme, 40);
        let text: String = spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(
            text.contains("second line"),
            "cursor line must show: {text}"
        );
        assert!(text.contains("L2/3"), "multi-line marker missing: {text}");
        assert!(
            !text.contains("first line"),
            "first line must not show: {text}"
        );
    }

    #[test]
    fn composer_prompt_placeholder_matches_fallback() {
        let mut state = test_state();
        state.set_composer_text("".into());
        let spans = composer_prompt_spans(&state, &state.theme, 60);
        let text: String = spans.iter().map(|s| s.content.as_ref()).collect();
        // The fallback row renders COMPOSER_PLACEHOLDER by
        // construction; the box must show the same string.
        assert!(text.contains(COMPOSER_PLACEHOLDER), "got: {text}");
    }

    #[test]
    fn composer_prompt_scrolls_long_line_to_cursor() {
        let mut state = test_state();
        state.set_composer_text("abcdefghijklmnopqrstuvwxyz0123456789".into());
        state.input_cursor = 36; // at the end, past a 20-wide box
        state.is_inputting = true;
        let spans = composer_prompt_spans(&state, &state.theme, 20);
        let text: String = spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(
            text.contains("0123456789"),
            "cursor end must be visible: {text}"
        );
        assert!(
            !text.contains("abcdefghij"),
            "window must scroll past the start: {text}"
        );
    }

    #[test]
    fn wrap_line_splits_long_status_lines() {
        let line = Line::from(Span::styled("x".repeat(100), Style::default()));
        let wrapped = wrap_line(line, 40);
        assert_eq!(
            wrapped.len(),
            3,
            "100 cells at width 40 must wrap to 3 lines"
        );
        let joined: String = wrapped
            .iter()
            .flat_map(|l| l.spans.iter().map(|s| s.content.as_ref().to_string()))
            .collect();
        assert_eq!(joined.len(), 100);
        let short = wrap_line(Line::from("tiny"), 40);
        assert_eq!(short.len(), 1);
    }

    #[test]
    fn form_prompt_row_renders_above_composer() {
        let mut state = test_state();
        state.form_fill = Some(FormFill {
            ui_id: "u".into(),
            revision: 1,
            node_id: "n".into(),
            action_id: "a".into(),
            title: "form".into(),
            fields: vec![pantheon_api::ui::FormField {
                name: "pick".into(),
                label: "Choice".into(),
                field_type: pantheon_api::ui::FieldType::Select {
                    options: vec!["a".into(), "b".into()],
                },
                required: true,
                default: None,
                placeholder: None,
            }],
            index: 0,
            values: serde_json::Map::new(),
        });
        state.status_line = state
            .form_fill
            .as_ref()
            .map(|f| f.prompt())
            .unwrap_or_default();
        state.is_inputting = true;
        let lines = render_to_string(render_input_block, &state);
        let text = lines.join("\n");
        assert!(
            text.contains("form [1/1] Choice: pick 1-2"),
            "form prompt was never rendered anywhere: {text}"
        );
    }

    #[test]
    fn timeline_window_follows_selection() {
        assert_eq!(super::timeline::window_start(0, 50, 10), 0);
        assert_eq!(super::timeline::window_start(9, 50, 10), 0);
        assert_eq!(super::timeline::window_start(10, 50, 10), 1);
        assert_eq!(super::timeline::window_start(49, 50, 10), 40);
        assert_eq!(super::timeline::window_start(3, 5, 10), 0);
    }
}

#[cfg(test)]
mod composer_arrow_tests {
    use super::*;

    fn state() -> TuiState {
        TuiState::new("run-arrows".into(), "test-model".into(), 0)
    }

    #[test]
    fn cursor_insert_backspace_delete_midline() {
        let mut s = state();
        s.set_composer_text("hello".into());
        s.composer_move_left();
        s.composer_move_left();
        assert_eq!(s.composer_cursor(), 3);
        s.composer_insert_char('X');
        assert_eq!(s.input, "helXlo");
        s.composer_backspace();
        assert_eq!(s.input, "hello");
        assert_eq!(s.composer_cursor(), 3);
        s.composer_delete();
        assert_eq!(s.input, "helo");
    }

    #[test]
    fn cursor_home_end_and_clamp_on_new_text() {
        let mut s = state();
        s.set_composer_text("abc".into());
        s.composer_move_home();
        assert_eq!(s.composer_cursor(), 0);
        s.composer_move_left();
        assert_eq!(s.composer_cursor(), 0);
        s.composer_move_end();
        assert_eq!(s.composer_cursor(), 3);
        s.composer_move_right();
        assert_eq!(s.composer_cursor(), 3);
        // A new draft must not keep a stale cursor past its end.
        s.set_composer_text("x".into());
        assert_eq!(s.composer_cursor(), 1);
    }

    #[test]
    fn cursor_is_char_not_byte_index() {
        let mut s = state();
        s.set_composer_text("aé".into());
        s.composer_move_left();
        assert_eq!(s.composer_cursor(), 1);
        s.composer_insert_char('X');
        assert_eq!(s.input, "aXé");
    }

    #[test]
    fn history_up_down_restores_draft() {
        let mut s = state();
        s.composer_push_history("first");
        s.composer_push_history("second");
        s.set_composer_text("draft".into());
        assert!(s.composer_history_up());
        assert_eq!(s.input, "second");
        assert!(s.composer_history_up());
        assert_eq!(s.input, "first");
        // Older than the oldest entry: stays put.
        assert!(s.composer_history_up());
        assert_eq!(s.input, "first");
        assert!(s.composer_history_down());
        assert_eq!(s.input, "second");
        assert!(!s.composer_history_down());
        assert_eq!(s.input, "draft");
        assert_eq!(s.input_history_idx, None);
    }

    #[test]
    fn history_ignores_empty_and_consecutive_duplicates() {
        let mut s = state();
        s.composer_push_history("");
        s.composer_push_history("a");
        s.composer_push_history("a");
        s.composer_push_history("b");
        assert_eq!(s.input_history, vec!["a".to_string(), "b".to_string()]);
        let mut s2 = state();
        assert!(!s2.composer_history_up());
    }

    #[test]
    fn history_typing_ends_recall() {
        let mut s = state();
        s.composer_push_history("old");
        s.set_composer_text(String::new());
        assert!(s.composer_history_up());
        assert_eq!(s.input, "old");
        s.composer_insert_char('!');
        assert_eq!(s.input, "old!");
        assert_eq!(s.input_history_idx, None);
        assert!(!s.composer_history_down());
    }

    #[test]
    fn multiline_up_down_moves_cursor_not_history() {
        let mut s = state();
        s.composer_push_history("history-entry");
        s.set_composer_text("aaa\nbbb".into());
        assert_eq!(s.composer_cursor(), 7);
        assert!(s.composer_move_vertical(-1));
        assert_eq!(s.composer_cursor(), 3);
        assert!(s.composer_move_vertical(1));
        assert_eq!(s.composer_cursor(), 7);
        // Single-line draft: Up is history, not a cursor move.
        let mut s2 = state();
        s2.composer_push_history("history-entry");
        s2.set_composer_text("hi".into());
        assert!(!s2.composer_move_vertical(-1));
        assert!(handle_composer_arrow(&mut s2, KeyCode::Up));
        assert_eq!(s2.input, "history-entry");
    }

    #[test]
    fn handle_arrow_moves_and_recalls() {
        let mut s = state();
        s.composer_push_history("previous");
        s.set_composer_text("hello".into());
        assert!(handle_composer_arrow(&mut s, KeyCode::Left));
        assert_eq!(s.composer_cursor(), 4);
        assert!(handle_composer_arrow(&mut s, KeyCode::Up));
        assert_eq!(s.input, "previous");
        assert!(handle_composer_arrow(&mut s, KeyCode::Down));
        assert_eq!(s.input, "hello");
    }
}

#[cfg(test)]
mod slash_help_tests {
    use super::*;

    #[test]
    fn the_short_help_stays_short_and_points_at_the_rest() {
        let start = help_lines(HelpTier::Start);
        let joined = start.join("\n");
        let command_lines = start
            .iter()
            .filter(|line| {
                // The `/` key row names the palette shortcut, not a command.
                line.split_whitespace()
                    .next()
                    .is_some_and(|token| token.len() > 1 && token.starts_with('/'))
            })
            .count();
        assert!(
            command_lines <= HELP_START.len() + 2,
            "the first screen grew into a reference manual: {command_lines} command lines"
        );
        assert!(joined.contains("/help all"), "no way to the full list");
        assert!(joined.contains("/help keys"), "no way to the key table");
        assert!(joined.contains("Ctrl+P"), "plan mode is not discoverable");
        assert!(
            !joined.contains("/swarm retry"),
            "the short list shows maintenance commands: {joined}"
        );
        // `/help keys` is the key table and nothing else.
        let keys = help_lines(HelpTier::Keys).join("\n");
        assert!(keys.contains("Shift+Tab"), "{keys}");
        assert!(!keys.contains("/permissions"), "{keys}");
        // Every group the full list prints is a group the palette can name.
        for group in HELP_GROUPS {
            assert!(
                COMMANDS
                    .iter()
                    .any(|(name, _)| command_group(name) == *group),
                "empty group in the help table: {group}"
            );
        }
    }

    #[test]
    fn help_lists_every_dispatched_command_and_true_key_hints() {
        // The full list carries every command; the short one is allowed to
        // point at it instead.
        let lines = help_lines(HelpTier::All);
        let joined = lines.join("\n");
        for cmd in [
            "/approve",
            "/deny",
            "/oauth",
            "/plugins",
            "/plugin",
            "/exit",
            "/sessions",
            "/agent soul",
            "/temp",
        ] {
            assert!(joined.contains(cmd), "/help omits {cmd}:\n{joined}");
        }
        // The three interaction types are visible in help: a bare picker or
        // panel command is tagged, a direct one is not.
        assert!(
            joined.contains("open a picker (picker)") || joined.contains("(picker)"),
            "{joined}"
        );
        assert!(joined.contains("(panel)"), "{joined}");
        assert!(joined.contains("Ctrl+Shift+Tab"), "{joined}");
        // The only "previous session" hint must be the Ctrl+Shift+Tab
        // one: a bare Shift+Tab hint with that description is the stale
        // claim (Shift+Tab cycles the permission mode).
        for line in &lines {
            if line.contains("previous session") {
                assert!(
                    line.trim_start().starts_with("Ctrl+Shift+Tab"),
                    "stale previous-session hint: {line}"
                );
            }
        }
        assert!(joined.contains("permission mode"), "{joined}");
    }
}

#[cfg(test)]
mod inline_select_tests {
    use super::*;

    #[test]
    fn reasoning_options_come_from_the_active_model() {
        // Catalogued model without reasoning: no universal level list.
        let off_only = reasoning_options("openai", "gpt-4o-mini");
        assert_eq!(off_only.len(), 1);
        assert_eq!(off_only[0].value, "off");

        // Provider with a reasoning_map advertises exactly those levels.
        let mapped = reasoning_options("deepseek", "deepseek-flash");
        assert!(mapped.iter().any(|o| o.value == "off"));
        assert!(mapped.iter().any(|o| o.value == "low"));
        assert!(mapped.iter().any(|o| o.hint.contains("sent as")));
    }

    #[test]
    fn inline_selectors_preselect_the_current_choice() {
        let state = TuiState::new("test".into(), "test/model".into(), 0);
        assert!(theme_options(&state)
            .iter()
            .any(|o| o.value == state.theme.name));
    }

    #[test]
    fn commands_declare_their_interaction_type() {
        assert_eq!(
            command_interaction("/reasoning"),
            CommandInteraction::Inline
        );
        assert_eq!(command_interaction("/model"), CommandInteraction::Inline);
        assert_eq!(command_interaction("/theme"), CommandInteraction::Inline);
        assert_eq!(command_interaction("/plugins"), CommandInteraction::Panel);
        assert_eq!(command_interaction("/tools"), CommandInteraction::Panel);
        assert_eq!(
            command_interaction("/permissions"),
            CommandInteraction::Panel
        );
        assert_eq!(command_interaction("/sessions"), CommandInteraction::Panel);
        assert_eq!(command_interaction("/clear"), CommandInteraction::Direct);
        assert_eq!(command_interaction("/compress"), CommandInteraction::Direct);
        assert_eq!(command_interaction("/undo"), CommandInteraction::Direct);
        assert_eq!(command_interaction("/exit"), CommandInteraction::Direct);
    }

    #[test]
    fn plugin_panel_rows_offer_a_toggle() {
        let panel = plugin_panel();
        assert_eq!(panel.kind, PanelKind::Plugins);
        assert!(panel
            .rows
            .iter()
            .all(|r| matches!(r.action.as_deref(), Some("enable" | "disable"))));
    }
}

#[cfg(test)]
mod slash_dispatch_tests {
    use super::*;

    /// A real runtime session over a scratch data dir: `handle_slash`
    /// needs a `Session` (supervisor, budget, secrets), so these tests
    /// drive the same entry the Enter key drives, not a copy of a
    /// handler. No network, no provider calls, with one exception:
    /// a typed `/model` to a model the catalog does not know
    /// consults the provider's live `/models` list when a key is on
    /// file; with no key on file it resolves locally like everything
    /// else. The scratch dir is per-test; the live
    /// `PANTHEON_DATA_DIR` is never touched by these paths.
    fn fixture(name: &str) -> (TuiState, Arc<Session>, std::sync::mpsc::Sender<TuiEvent>) {
        let dir =
            std::env::temp_dir().join(format!("pantheon-sweep-tui-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch dir");
        let policy = pantheon_api::capability::Policy::baseline();
        let model_policy = pantheon_api::model::ModelPolicy {
            default: pantheon_api::model::DefaultModel {
                provider: "test".into(),
                model: "test".into(),
                key_env: None,
            },
            fallbacks: Default::default(),
            auxiliaries: Vec::new(),
            reasoning: pantheon_api::model::ReasoningLevel::Off,
            reasoning_budget: None,
        };
        let secrets = pantheon_secrets::SecretsBroker::from_system_env_with_api_key(None);
        let session = Arc::new(Session::new(dir, policy, model_policy, secrets).expect("session"));
        let (tx, _rx) = std::sync::mpsc::channel();
        let state = TuiState::new("test-session".to_string(), "test/test".to_string(), 0);
        (state, session, tx)
    }

    fn cmd_lines(state: &TuiState) -> Vec<String> {
        match state.blocks.last() {
            Some(TranscriptBlock {
                kind: BlockKind::Command { lines, .. },
                ..
            }) => lines.clone(),
            Some(TranscriptBlock {
                kind: BlockKind::Status(text),
                ..
            }) => vec![text.clone()],
            other => panic!("expected a command/status block, got {other:?}"),
        }
    }

    fn run(
        state: &mut TuiState,
        session: &Arc<Session>,
        tx: &std::sync::mpsc::Sender<TuiEvent>,
        cmd: &str,
    ) -> Vec<String> {
        handle_slash(state, session, cmd, tx);
        cmd_lines(state)
    }

    /// Every status line and command-result line a switch produced, in
    /// order, so warning tests can see the warnings that sit under the
    /// announce instead of only the last block.
    fn all_lines(state: &TuiState) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for block in &state.blocks {
            match &block.kind {
                BlockKind::Status(text) => out.push(text.clone()),
                BlockKind::Command { lines, .. } => out.extend(lines.iter().cloned()),
                _ => {}
            }
        }
        out
    }

    #[test]
    fn typed_model_switch_is_session_only_and_never_warns_on_undeclared() {
        // openai is a static catalog provider with declared models; a
        // model it never heard of is a new release, not a typo, so the
        // catalog is metadata only and never a whitelist (complaint 27).
        let (mut s, sess, tx) = fixture("model-typed");
        let lines = run(&mut s, &sess, &tx, "/model openai testers");
        assert!(
            lines
                .iter()
                .any(|l| l.contains("for this session; the default model is unchanged")),
            "typed /model must say session-only: {lines:?}"
        );
        assert!(
            !lines.iter().any(|l| l.contains("saved as your default")),
            "typed /model must never claim a save: {lines:?}"
        );
        let all = all_lines(&s);
        assert!(
            !all.iter()
                .any(|l| l.contains("is not in openai's declared models")),
            "typed /model must never warn from the static catalog: {all:?}"
        );
        // No key on file here, so no live list is available and the
        // window is genuinely unknown: the fitting warning still fires.
        assert!(
            all.iter()
                .any(|l| l.contains("warning: no known context window for openai/testers")),
            "unknown model with no live limit must still warn about fitting: {all:?}"
        );
        // Soft accept, not a warning: live unreachable
        // and not in the catalog, so the note says it may still work.
        assert!(
            all.iter().any(|l| l.contains(
                "note: testers was not found in the openai catalog and the live model list was unreachable"
            )),
            "unreachable live list plus unknown model must soft-accept with a note: {all:?}"
        );
        assert!(
            all.iter().any(|l| l.contains("may still work")),
            "the soft-accept note must say it may still work: {all:?}"
        );
    }

    #[test]
    fn picker_model_switch_uses_the_live_context_limit() {
        // A model the static catalog never heard of, present in the
        // provider's live list with a limit: no declared-models
        // warning, no fitting warning, no soft-accept note, and the
        // live limit is used.
        let (mut s, sess, _tx) = fixture("model-picker");
        apply_model_switch(
            &mut s,
            &sess,
            "openai",
            "OpenAI",
            "testers",
            LiveModelCheck::Listed {
                context_limit: Some(200_000),
            },
        );
        let all = all_lines(&s);
        assert!(
            !all.iter()
                .any(|l| l.contains("is not in openai's declared models")),
            "a live-listed model must not get the catalog warning: {all:?}"
        );
        assert!(
            !all.iter().any(|l| l.contains("no known context window")),
            "a live-reported limit must not get the fitting warning: {all:?}"
        );
        assert!(
            !all.iter().any(|l| l.contains("was not found")),
            "a live-listed model must not get a soft-accept note: {all:?}"
        );
        assert_eq!(s.tokens_max, 200_000, "live limit was not used: {all:?}");
        assert!(
            all.iter()
                .any(|l| l.contains("for this session; the default model is unchanged")),
            "picker /model is session-only too: {all:?}"
        );
    }

    #[test]
    fn known_catalog_model_keeps_its_metadata() {
        let (mut s, sess, _tx) = fixture("model-known");
        apply_model_switch(
            &mut s,
            &sess,
            "openai",
            "OpenAI",
            "gpt-4o",
            LiveModelCheck::Unknown,
        );
        let all = all_lines(&s);
        assert_eq!(s.tokens_max, 128_000, "catalog limit was not used: {all:?}");
        assert!(
            !all.iter().any(|l| l.contains("no known context window")),
            "a catalog-known model must not warn about fitting: {all:?}"
        );
        assert!(
            !all.iter().any(|l| l.contains("was not found")),
            "a catalog-known model must not get a soft-accept note: {all:?}"
        );
    }

    #[test]
    fn live_limit_wins_over_the_catalog_limit() {
        // Context comes from live provider APIs, not the catalog file:
        // a live-reported limit beats the catalog's stale one.
        let (mut s, sess, _tx) = fixture("model-live-wins");
        apply_model_switch(
            &mut s,
            &sess,
            "openai",
            "OpenAI",
            "gpt-4o",
            LiveModelCheck::Listed {
                context_limit: Some(500_000),
            },
        );
        assert_eq!(
            s.tokens_max,
            500_000,
            "live limit must win: {all:?}",
            all = all_lines(&s)
        );
    }

    #[test]
    fn unknown_model_with_no_live_limit_still_warns_about_fitting() {
        let (mut s, sess, _tx) = fixture("model-unknown");
        apply_model_switch(
            &mut s,
            &sess,
            "openai",
            "OpenAI",
            "testers",
            LiveModelCheck::Unknown,
        );
        let all = all_lines(&s);
        assert_eq!(s.tokens_max, 0, "unknown window must leave tokens_max at 0");
        assert!(
            all.iter()
                .any(|l| l.contains("warning: no known context window for openai/testers")),
            "unknown model with no live limit must warn about fitting: {all:?}"
        );
        assert!(
            !all.iter()
                .any(|l| l.contains("is not in openai's declared models")),
            "even with no live data, the catalog must never warn: {all:?}"
        );
        assert!(
            all.iter().any(|l| l.contains(
                "note: testers was not found in the openai catalog and the live model list was unreachable"
            )),
            "unreachable live list plus unknown model must soft-accept with a note: {all:?}"
        );
    }

    #[test]
    fn live_list_without_the_model_soft_accepts_with_a_note() {
        // Live list fetched and the model is not in it, and the catalog
        // does not know it either: soft-accept with a note, never a
        // warning, and the fitting warning still fires (no limit known).
        let (mut s, sess, _tx) = fixture("model-not-listed");
        apply_model_switch(
            &mut s,
            &sess,
            "openai",
            "OpenAI",
            "testers",
            LiveModelCheck::NotListed,
        );
        let all = all_lines(&s);
        assert_eq!(s.tokens_max, 0, "unknown window must leave tokens_max at 0");
        assert!(
            all.iter()
                .any(|l| l.contains("note: testers was not found in openai's live model listing")),
            "a model missing from the live list must soft-accept with a note: {all:?}"
        );
        assert!(
            all.iter().any(|l| l.contains("may still work")),
            "the soft-accept note must say it may still work: {all:?}"
        );
        assert!(
            all.iter()
                .any(|l| l.contains("warning: no known context window for openai/testers")),
            "no limit from either source must still warn about fitting: {all:?}"
        );
    }

    #[test]
    fn temp_command_requests_relaunch_and_shutdown() {
        let (mut s, sess, tx) = fixture("temp");
        let lines = run(&mut s, &sess, &tx, "/temp");
        assert!(s.restart_temporary, "temp did not request a relaunch");
        assert!(s.shutting_down, "temp did not stop the current TUI");
        assert!(lines.iter().any(|l| l.contains("temporary")), "{lines:?}");
    }

    #[test]
    fn temp_command_refuses_while_a_turn_is_running() {
        let (mut s, sess, tx) = fixture("temp-busy");
        s.ready = false;
        let _ = run(&mut s, &sess, &tx, "/temp");
        assert!(!s.restart_temporary, "temp switched mid-turn");
        assert!(!s.shutting_down, "temp killed a running turn");
    }

    #[test]
    fn bare_approve_and_deny_print_usage_not_unknown_command() {
        let (mut s, sess, tx) = fixture("bare-approve");
        let lines = run(&mut s, &sess, &tx, "/approve");
        assert!(
            lines.iter().any(|l| l.contains("usage: /approve")),
            "{lines:?}"
        );
        assert!(
            !lines.iter().any(|l| l.contains("unknown command")),
            "{lines:?}"
        );
        let lines = run(&mut s, &sess, &tx, "/deny");
        assert!(
            lines.iter().any(|l| l.contains("usage: /deny")),
            "{lines:?}"
        );
        assert!(
            !lines.iter().any(|l| l.contains("unknown command")),
            "{lines:?}"
        );
    }

    #[test]
    fn approvals_and_indexed_decisions_report_empty_list_honestly() {
        let (mut s, sess, tx) = fixture("approvals-empty");
        sess.supervisor
            .start_run("test-session")
            .expect("start run");
        let lines = run(&mut s, &sess, &tx, "/approvals");
        assert_eq!(lines, vec!["no pending approvals".to_string()]);
        let lines = run(&mut s, &sess, &tx, "/approve 0");
        assert!(
            lines
                .iter()
                .any(|l| l.contains("no approval at index 0 (0 pending)")),
            "{lines:?}"
        );
        let lines = run(&mut s, &sess, &tx, "/deny 0");
        assert!(
            lines
                .iter()
                .any(|l| l.contains("no approval at index 0 (0 pending)")),
            "{lines:?}"
        );
    }

    #[test]
    fn bare_only_commands_with_args_print_usage() {
        let (mut s, sess, tx) = fixture("bare-only");
        for (cmd, want) in [
            ("/mcp bogus", "usage: /mcp [reload]"),
            ("/tools bogus", "usage: /tools [reload]"),
            ("/sessions extra", "/sessions takes no arguments"),
            ("/clear extra", "/clear takes no arguments"),
            ("/oauth", "usage: /oauth"),
        ] {
            let lines = run(&mut s, &sess, &tx, cmd);
            assert!(
                lines.iter().any(|l| l.contains(want)),
                "{cmd}: expected {want:?} in {lines:?}"
            );
            assert!(
                !lines.iter().any(|l| l.contains("unknown command")),
                "{cmd}: {lines:?}"
            );
        }
    }

    /// The two tables that describe one command surface must name the same
    /// commands: `COMMANDS` drives /help and the palette, and
    /// `crate::commands::registry` drives completion and the
    /// built-in-vs-skill check. Drift either way is a command the operator
    /// cannot find, or a suggestion that goes nowhere.
    #[test]
    fn the_help_catalog_and_the_command_registry_name_the_same_commands() {
        let mut catalog: Vec<&str> = COMMANDS
            .iter()
            .filter_map(|(name, _)| {
                let bare = name
                    .trim_start_matches('/')
                    .split_whitespace()
                    .next()
                    .unwrap_or("");
                // `/<skill>` is the dynamic skill form, not one command.
                if bare.is_empty() || bare.starts_with('<') {
                    None
                } else {
                    Some(bare)
                }
            })
            .collect();
        catalog.sort_unstable();
        catalog.dedup();
        let registered: Vec<&str> = crate::commands::registry().keys().copied().collect();
        assert_eq!(
            catalog, registered,
            "/help and the command registry must list the same commands"
        );
    }

    /// `/clear-context` used to answer when typed while appearing in neither
    /// table: /help never listed it, completion never suggested it, and the
    /// built-in check did not know it. It answers, is catalogued, and is
    /// built-in now.
    #[test]
    fn dispatch_only_commands_answer_and_are_catalogued() {
        let (mut s, sess, tx) = fixture("dispatch-only-clear-context");
        s.ready = true;
        let lines = run(&mut s, &sess, &tx, "/clear-context");
        assert!(
            lines.iter().any(|l| l.contains("no turns yet")),
            "{lines:?}"
        );
        for name in ["/clear-context", "/secrets"] {
            assert!(
                COMMANDS
                    .iter()
                    .any(|(entry, _)| entry.split_whitespace().next() == Some(name)),
                "{name} must be in the /help catalog"
            );
            assert!(
                crate::commands::is_builtin(name.trim_start_matches('/')),
                "{name} must be a built-in so an installed skill cannot shadow it"
            );
        }
    }

    /// The session-editing commands answer honestly on a fresh session:
    /// nothing to clear, and the masked entry opens.
    #[test]
    fn clear_context_and_secrets_answer_on_a_fresh_session() {
        let (mut s, sess, tx) = fixture("fresh-commands");
        s.ready = true;
        let lines = run(&mut s, &sess, &tx, "/clear-context");
        assert!(
            lines.iter().any(|l| l.contains("no turns yet")),
            "{lines:?}"
        );
        let lines = run(&mut s, &sess, &tx, "/secrets");
        assert!(s.secrets_form.is_some(), "the masked entry form must open");
        assert!(lines.iter().any(|l| l.contains("masked")), "{lines:?}");
    }

    #[test]
    fn undo_while_running_says_wait_not_no_finished_turn() {
        let (mut s, sess, tx) = fixture("undo-running");
        s.ready = false;
        let lines = run(&mut s, &sess, &tx, "/undo");
        assert!(
            lines
                .iter()
                .any(|l| l.contains("wait for the running turn")),
            "{lines:?}"
        );
        assert!(
            !lines.iter().any(|l| l.contains("no finished turn")),
            "{lines:?}"
        );
    }

    #[test]
    fn tokens_and_set_round_trip_through_dispatch() {
        let (mut s, sess, tx) = fixture("tokens-set");
        let lines = run(&mut s, &sess, &tx, "/tokens 123");
        assert!(
            lines.iter().any(|l| l.contains("max tokens: 123")),
            "{lines:?}"
        );
        let lines = run(&mut s, &sess, &tx, "/tokens");
        assert!(
            lines.iter().any(|l| l.contains("max tokens: 123")),
            "{lines:?}"
        );
        let lines = run(&mut s, &sess, &tx, "/tokens off");
        assert!(lines.iter().any(|l| l.contains("uncapped")), "{lines:?}");
        let lines = run(&mut s, &sess, &tx, "/set max_turns 3");
        assert!(
            lines
                .iter()
                .any(|l| l.contains("max_turns = 3 (this session)")),
            "{lines:?}"
        );
        let lines = run(&mut s, &sess, &tx, "/set");
        assert!(
            lines.iter().any(|l| l.contains("session budget:")),
            "{lines:?}"
        );
        assert!(
            lines.iter().any(|l| l.contains("max_turns = 3")),
            "{lines:?}"
        );
    }

    /// Complaint 15: `/set PANTHEON_TELEGRAM_BOT_TOKEN <token>` used to
    /// fail with `usage: /set pantheon_telegram_bot_token <number>` because
    /// the value was parsed as a u32 before the key was checked. /set stays
    /// for numeric limits; a token key now points at /secrets, the one
    /// masked entry form, with the exact steps - and stores nothing here,
    /// so there is no second secret store.
    #[test]
    fn set_redirects_a_telegram_token_to_secrets() {
        let (mut s, sess, tx) = fixture("set-telegram-token");
        let token = "123456:ABC-def_7890";
        let lines = run(
            &mut s,
            &sess,
            &tx,
            &format!("/set PANTHEON_TELEGRAM_BOT_TOKEN {token}"),
        );
        assert!(lines.iter().any(|l| l.contains("/secrets")), "{lines:?}");
        assert!(
            lines.iter().any(|l| l.contains("scope bot_token")),
            "{lines:?}"
        );
        assert!(
            !lines.iter().any(|l| l.contains("<number>")),
            "token path must not demand a number: {lines:?}"
        );
        assert!(
            !lines.iter().any(|l| l.contains(token)),
            "the token value must never be printed back: {lines:?}"
        );
        assert!(
            pantheon_secrets::gateway_token(
                &sess.supervisor.data_dir(),
                pantheon_secrets::TELEGRAM_TOKEN_NAME,
            )
            .is_none(),
            "/set must not store the token anywhere"
        );
        // No value at all: still the /secrets redirect, not a number demand.
        let lines = run(&mut s, &sess, &tx, "/set PANTHEON_TELEGRAM_BOT_TOKEN");
        assert!(lines.iter().any(|l| l.contains("/secrets")), "{lines:?}");
        // Numeric keys still demand a number.
        let lines = run(&mut s, &sess, &tx, "/set max_turns abc");
        assert!(
            lines
                .iter()
                .any(|l| l.contains("usage: /set max_turns <number>")),
            "{lines:?}"
        );
    }

    /// The /secrets mirror: a bot token saved through the masked form must
    /// also land in gateway.env, the only store /send and `gateway run`
    /// read. Anything else stays in the broker alone.
    #[test]
    fn secrets_mirror_puts_a_bot_token_where_send_reads_it() {
        let dir =
            std::env::temp_dir().join(format!("pantheon-secrets-mirror-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch dir");
        let token = pantheon_secrets::SecretValue::new("123456:ABC-def_7890");
        mirror_channel_token(
            &dir,
            pantheon_secrets::TELEGRAM_TOKEN_NAME,
            pantheon_secrets::SecretScope::BotToken,
            &token,
        )
        .expect("mirror a bot token");
        let stored = pantheon_secrets::gateway_token(&dir, pantheon_secrets::TELEGRAM_TOKEN_NAME)
            .expect("token was not mirrored to gateway.env");
        assert_eq!(stored.expose(), "123456:ABC-def_7890");
        // A non-channel name, and a channel name under another scope, do
        // not mirror: /secrets stays the only store for those.
        mirror_channel_token(
            &dir,
            "SOME_OTHER_SECRET",
            pantheon_secrets::SecretScope::BotToken,
            &token,
        )
        .expect("non-channel mirror is a no-op");
        assert!(
            pantheon_secrets::gateway_token(&dir, "SOME_OTHER_SECRET").is_none(),
            "non-channel names must not land in gateway.env"
        );
        mirror_channel_token(
            &dir,
            pantheon_secrets::DISCORD_TOKEN_NAME,
            pantheon_secrets::SecretScope::Custom,
            &token,
        )
        .expect("wrong-scope mirror is a no-op");
        assert!(
            pantheon_secrets::gateway_token(&dir, pantheon_secrets::DISCORD_TOKEN_NAME).is_none(),
            "a discord token under another scope must not mirror"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn reset_clears_view_but_keeps_session() {
        let (mut s, sess, tx) = fixture("reset");
        s.add_user_message("hello".into());
        let lines = run(&mut s, &sess, &tx, "/reset");
        assert!(
            lines
                .iter()
                .any(|l| l.contains("transcript and queue cleared")),
            "{lines:?}"
        );
        assert!(
            lines
                .iter()
                .any(|l| l.contains("session, title, and ledger history kept")),
            "{lines:?}"
        );
        assert!(
            !s.blocks
                .iter()
                .any(|b| matches!(b.kind, BlockKind::UserMessage(_))),
            "user message survived /reset"
        );
    }

    #[test]
    fn status_checkpoints_and_resume_paths_answer() {
        let (mut s, sess, tx) = fixture("status-cp");
        sess.supervisor
            .start_run("test-session")
            .expect("start run");
        let lines = run(&mut s, &sess, &tx, "/status");
        assert!(
            lines.iter().any(|l| l.contains("run test-session")),
            "{lines:?}"
        );
        let lines = run(&mut s, &sess, &tx, "/checkpoints");
        assert!(
            lines.iter().any(|l| l.contains("no checkpoints")),
            "{lines:?}"
        );
        let lines = run(&mut s, &sess, &tx, "/checkpoint");
        assert!(
            lines.iter().any(|l| l.contains("no turn yet to snapshot")),
            "{lines:?}"
        );
        let lines = run(&mut s, &sess, &tx, "/restore nope");
        assert!(
            lines
                .iter()
                .any(|l| l.contains("no checkpoint named 'nope'")),
            "{lines:?}"
        );
        let lines = run(&mut s, &sess, &tx, "/resume");
        assert!(
            lines.iter().any(|l| l.contains("resume which?")),
            "{lines:?}"
        );
        sess.supervisor.start_run("other-run").expect("start other");
        handle_slash(&mut s, &sess, "/resume other-run", &tx);
        assert_eq!(s.session_id, "other-run");
        assert!(matches!(
            s.blocks.last().map(|b| &b.kind),
            Some(BlockKind::Status(t)) if t.contains("resumed other-run")
        ));
    }
}

#[cfg(test)]
mod palette_tests {
    use super::*;

    fn palette(input: &str) -> PaletteState {
        PaletteState {
            input: input.to_string(),
            sel: 0,
            skills: Vec::new(),
        }
    }

    #[test]
    fn exact_typed_command_wins_over_the_highlighted_row() {
        let hit = palette("model").filtered();
        // `/model` leads its own query, and the exact typed name still wins
        // over the highlighted row.
        assert_eq!(
            super::PaletteState::enter_choice("model", &hit, 0).as_deref(),
            Some("/model")
        );
        // no match at all: the typed text runs as a slash command, so a typo
        // reaches the unknown-command path instead of a dead Enter
        let other = palette("zzz").filtered();
        assert_eq!(
            super::PaletteState::enter_choice("zzz", &other, 0).as_deref(),
            Some("/zzz")
        );
    }

    #[test]
    fn a_path_is_never_a_slash_command() {
        for path in [
            "/tmp/1ED92789-7256-42DF-9EB3-F7381F042341.jpg",
            "/Users/me/Desktop/shot.png",
            "/tmp/shot.png what is this",
        ] {
            assert!(!super::is_slash_command(path), "{path}");
        }
        for cmd in [
            "/model",
            "/model gpt",
            "/import claude",
            "/skill:name",
            "/plugin import x",
        ] {
            assert!(super::is_slash_command(cmd), "{cmd}");
        }
        // A typo is still command-shaped, so it reaches the unknown-command
        // path instead of silently becoming a message.
        assert!(super::is_slash_command("/modle"));
        assert!(!super::is_slash_command("hello /model"));
        assert!(!super::is_slash_command("/"));
    }

    #[test]
    fn the_palette_hands_a_non_command_back_to_the_composer() {
        assert_eq!(
            palette("tmp/1ED.jpg").hand_back().as_deref(),
            Some("/tmp/1ED.jpg")
        );
        // A typo names nothing, so the popup gets out of the way and the
        // text keeps being typed in the composer.
        assert_eq!(palette("modle").hand_back().as_deref(), Some("/modle"));
        // A word with a space in it is a message being typed, not a filter.
        assert_eq!(
            palette("goal fix the tests").hand_back().as_deref(),
            Some("/goal fix the tests")
        );
        // The empty filter is the browse list: it stays.
        assert_eq!(palette("").hand_back(), None);
        // A live prefix keeps the keys.
        assert_eq!(palette("mod").hand_back(), None);
        // `/tmp` is as long as a command name and exists on disk: a path.
        if std::path::Path::new("/tmp").exists() {
            assert_eq!(palette("tmp").hand_back().as_deref(), Some("/tmp"));
        }
    }

    #[test]
    fn a_path_never_runs_as_a_command_from_the_palette() {
        assert_eq!(
            super::PaletteState::enter_choice("tmp/1ED.jpg", &[], 0),
            None
        );
        assert_eq!(
            super::PaletteState::enter_choice("zzz", &[], 0).as_deref(),
            Some("/zzz")
        );
    }

    #[test]
    fn palette_offers_angle_bracket_commands_but_not_dynamic_skill() {
        // Entries with '<...>' usage in their display string stay pickable, so /team,
        // /send and /tasks are reachable in the palette.
        let team = palette("team").filtered();
        assert!(
            team.iter().any(|(n, _)| n.starts_with("/team")),
            "team not offered: {team:?}"
        );
        let send = palette("send").filtered();
        assert!(
            send.iter().any(|(n, _)| n.starts_with("/send")),
            "send not offered: {send:?}"
        );
        let tasks = palette("tasks").filtered();
        assert!(
            tasks.iter().any(|(n, _)| n.starts_with("/tasks")),
            "tasks not offered: {tasks:?}"
        );
        let all = palette("").filtered();
        assert!(
            all.iter().all(|(n, _)| !n.starts_with("/<")),
            "dynamic /<skill> entry offered: {all:?}"
        );
        // One row per command, not per usage form: the arguments are reachable
        // by typing them or on Tab, not as rows of their own.
        let mut bare: Vec<String> = COMMANDS
            .iter()
            .filter(|(name, _)| !name.starts_with("/<"))
            .map(|(name, _)| name.split_whitespace().next().unwrap_or(*name).to_string())
            .collect();
        bare.sort();
        bare.dedup();
        assert_eq!(
            all.len(),
            bare.len(),
            "palette should offer one row per command"
        );
    }

    #[test]
    fn palette_matches_ignoring_separators() {
        // `/adddir` should find `/add-dir` style names: separators never
        // decide a match.
        let hit = palette("model").filtered();
        assert!(hit.iter().any(|(n, _)| n.starts_with("/model")));
        // A query with the separator present still matches.
        let with_sep = palette("skills").filtered();
        assert!(with_sep.iter().any(|(n, _)| n.starts_with("/skills")));
        // squash() is the shared normalizer.
        assert_eq!(squash("/Add-Dir"), "/adddir");
        assert_eq!(squash("/mcp_reload"), "/mcpreload");
    }

    #[test]
    fn palette_ranks_name_prefix_ahead_of_description() {
        let hit = palette("agents").filtered();
        let first = hit.first().map(|(n, _)| n.as_str()).unwrap_or("");
        assert_eq!(first, "/agents", "name prefix must lead: {hit:?}");
    }

    #[test]
    fn installed_skills_are_offered_without_shadowing_a_command() {
        let mut p = palette("review");
        p.skills = vec![
            ("/code-reviewer".to_string(), "review a diff".to_string()),
            (
                "/model".to_string(),
                "a skill that reuses a command name".to_string(),
            ),
        ];
        let hit = p.filtered();
        assert!(
            hit.iter().any(|(n, _)| n == "/code-reviewer"),
            "an installed skill must be offered: {hit:?}"
        );
        let names: Vec<&str> = hit.iter().map(|(n, _)| n.as_str()).collect();
        let mut unique = names.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(
            names.len(),
            unique.len(),
            "a skill shadowed a built-in command: {names:?}"
        );
        // A skill named after a command is dropped, not merged: typing
        // `model` offers the built-in once, with its own description.
        let mut typed = palette("model");
        typed.skills = p.skills.clone();
        let rows = typed.filtered();
        let model: Vec<&(String, String)> =
            rows.iter().filter(|(name, _)| name == "/model").collect();
        assert_eq!(model.len(), 1, "the skill shadowed /model: {rows:?}");
        assert_eq!(model[0].1, command_description("/model"));
    }

    #[test]
    fn removed_commands_are_not_offered() {
        let all = palette("").filtered();
        for name in [
            "/history",
            "/collab",
            "/quit",
            "/agents create",
            "/soul",
            "/userfile",
            "/agentsfile",
        ] {
            assert!(
                all.iter().all(|(n, _)| *n != name),
                "removed command still offered in the palette: {name}"
            );
        }
    }

    #[test]
    fn plugin_and_plugins_have_distinct_meanings() {
        let all = palette("").filtered();
        assert!(all.iter().any(|(n, _)| n == "/plugins"));
        // `/plugin` has no bare entry, so it takes the description of its
        // only usage form.
        let plugin = all
            .iter()
            .find(|(n, _)| n == "/plugin")
            .map(|(_, d)| d.as_str());
        assert_eq!(
            plugin,
            Some("Install a plugin from a URL or clawhub slug"),
            "{all:?}"
        );
    }

    #[test]
    fn consolidated_aliases_still_resolve() {
        assert_eq!(
            normalize_command_alias("/plugin search redis").as_deref(),
            Some("/plugins search redis")
        );
        assert_eq!(
            normalize_command_alias("/plugin import clawhub:redis").as_deref(),
            Some("/plugins import clawhub:redis")
        );
        assert_eq!(
            normalize_command_alias("/plugin install https://github.com/obra/superpowers")
                .as_deref(),
            Some("/plugins import https://github.com/obra/superpowers")
        );
        assert_eq!(
            normalize_command_alias("/plugin install https://github.com/obra/superpowers --ref v1")
                .as_deref(),
            Some("/plugins import https://github.com/obra/superpowers --ref v1")
        );
        assert_eq!(
            normalize_command_alias("/plugin install clawhub:redis").as_deref(),
            Some("/plugins import clawhub:redis")
        );
        assert_eq!(
            normalize_command_alias("/plugin install").as_deref(),
            Some("/plugins import")
        );
        assert_eq!(
            normalize_command_alias("/plugin clawhub:redis").as_deref(),
            Some("/plugins import clawhub:redis")
        );
        assert_eq!(normalize_command_alias("/plugin"), None);
        assert_eq!(
            normalize_command_alias("/agent soul set be kind").as_deref(),
            Some("/soul set be kind")
        );
        assert_eq!(
            normalize_command_alias("/agents create scout").as_deref(),
            Some("/agent new scout")
        );
        assert_eq!(
            normalize_command_alias("/history").as_deref(),
            Some("/sessions")
        );
        assert_eq!(normalize_command_alias("/quit").as_deref(), Some("/exit"));
        assert_eq!(normalize_command_alias("/collab"), None);
    }

    #[test]
    fn a_usage_form_suggests_its_command_once() {
        // `/goal clear` is the `/goal` row: one command, arguments on Tab.
        let hit = palette("goal clear").filtered();
        assert_eq!(
            hit.first().map(|(n, _)| n.as_str()),
            Some("/goal"),
            "{hit:?}"
        );
        assert_eq!(
            hit.iter().filter(|(n, _)| n == "/goal").count(),
            1,
            "{hit:?}"
        );
        // the verb alone reaches the command too, so clearing the goal is one
        // word away from the empty palette
        let verb = palette("clear").filtered();
        assert!(verb.iter().any(|(n, _)| n == "/goal"), "{verb:?}");
        // and a typed usage form still runs as typed
        assert_eq!(
            PaletteState::enter_choice("goal clear", &hit, 0).as_deref(),
            Some("/goal clear")
        );
    }

    #[test]
    fn tab_leaves_a_space_only_for_commands_that_take_arguments() {
        for name in ["/goal", "/theme", "/plugins", "/swarm", "/model"] {
            assert!(takes_args(name), "{name} takes arguments");
        }
        for name in ["/clear", "/exit", "/todos", "/checkpoints", "/stats"] {
            assert!(!takes_args(name), "{name} takes none");
        }
        // that space is what the verb popup needs to open
        assert_eq!(
            arg_completion_query("/goal "),
            Some(("/goal", None, String::new()))
        );
        assert!(arg_completion_candidates("/goal", None).contains(&"clear".to_string()));
        assert!(arg_completion_candidates("/swarm", None).contains(&"retry".to_string()));
    }

    #[test]
    fn wrap_words_keeps_every_word() {
        assert_eq!(wrap_words("", 10), vec![String::new()]);
        // a word wider than the line takes a line of its own, never cut
        assert_eq!(
            wrap_words("abcdefghij bc", 4),
            vec!["abcdefghij".to_string(), "bc".to_string()]
        );
        assert_eq!(
            wrap_words("one two three", 7),
            vec!["one two".to_string(), "three".to_string()]
        );
        // CJK cells count two wide, so three fit a six-cell line
        assert_eq!(
            wrap_words("日本語 語", 6),
            vec!["日本語".to_string(), "語".to_string()]
        );
    }

    #[test]
    fn every_palette_line_fits_the_docked_list() {
        let items = palette("").filtered();
        for width in [44u16, 60, 88] {
            // Docked, so the list is the full area width: no popup
            // border to subtract, and the two-cell selection gutter
            // takes the border's old place in the description offset.
            let text_w = width as usize;
            let name_w = items
                .iter()
                .map(|(n, _)| n.chars().map(crate::markdown::char_width).sum::<usize>())
                .max()
                .unwrap_or(0)
                .min(14);
            let desc_x = 2 + name_w + 2;
            let desc_w = text_w.saturating_sub(desc_x).max(12);
            for (name, desc) in &items {
                let block = palette_lines(name, desc, name_w, desc_w, false);
                assert!(!block.is_empty(), "{name} drew nothing");
                for (i, (head, tail)) in block.iter().enumerate() {
                    let cells: usize = head.chars().map(crate::markdown::char_width).sum();
                    assert!(cells >= desc_x, "{name} drifted out of the name column");
                    if i > 0 {
                        assert!(head.trim().is_empty(), "{name} repeats its name: {head:?}");
                    }
                    let tail_cells: usize = tail.chars().map(crate::markdown::char_width).sum();
                    assert!(
                        desc_x + tail_cells <= text_w || !tail.contains(' '),
                        "{name} overflows a {width}-cell docked list: {head}{tail}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_long_description_wraps_in_full_under_the_name_column() {
        let desc = "steer folds text into the running turn; followup queues the newest \
                    (replacing); collect merges a burst into one turn; interrupt cancels \
                    and runs this next";
        let block = palette_lines("/queue", desc, 6, 20, false);
        assert!(block.len() > 2, "must wrap: {block:?}");
        // the name is drawn once, and every later line keeps the indent
        assert_eq!(
            block
                .iter()
                .filter(|(head, _)| head.contains("/queue"))
                .count(),
            1,
            "{block:?}"
        );
        let joined: String = block
            .iter()
            .map(|(head, tail)| format!("{head}{tail}"))
            .collect::<Vec<_>>()
            .join(" ");
        for word in desc.split_whitespace() {
            assert!(joined.contains(word), "lost {word}: {block:?}");
        }
    }

    /// Drawn palette rows for a state: the terminal text and the rect
    /// the docked list actually occupies. Shared by the scroll and
    /// sizing tests. The list is docked, not a popup: it starts at
    /// row 0 of the area it is given and runs to its last non-blank
    /// row, with no box around it.
    fn drawn_palette(state: &TuiState, w: u16, h: u16) -> (Vec<String>, ratatui::layout::Rect) {
        use ratatui::backend::TestBackend;
        use ratatui::Terminal;
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        term.draw(|f| render_palette(f, f.area(), state)).unwrap();
        let buf = term.backend().buffer().clone();
        let lines: Vec<String> = (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol().to_string())
                    .collect::<String>()
            })
            .collect();
        let used = lines
            .iter()
            .rposition(|l| !l.trim().is_empty())
            .map(|i| i + 1)
            .unwrap_or(0) as u16;
        (lines, ratatui::layout::Rect::new(0, 0, w, used))
    }

    #[test]
    fn the_selected_command_is_drawn_past_the_first_rows() {
        let mut state = TuiState::new("test-session".into(), "test/test".into(), 0);
        let rows = palette("").filtered();
        assert!(rows.len() > 30, "need a long list: {}", rows.len());
        state.palette = Some(PaletteState {
            input: String::new(),
            sel: 30,
            skills: Vec::new(),
        });
        let (lines, list) = drawn_palette(&state, 100, 40);
        assert_eq!(list.y, 0, "docked list starts at the top of its area");
        assert!(
            list.height <= PALETTE_MAX_LIST_LINES as u16,
            "list covered half the screen: {list:?}"
        );
        let selected = rows[30].0.clone();
        let y = lines
            .iter()
            .position(|l| l.contains(selected.as_str()))
            .unwrap_or_else(|| panic!("the selected row is not drawn:\n{}", lines.join("\n")));
        // The selected row is typographic, not a wash: a `›` in the
        // left gutter and a bold name, with nothing REVERSED anywhere.
        assert!(
            lines[y].starts_with("› "),
            "the selected row carries no › gutter:\n{}",
            lines.join("\n")
        );
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 40)).unwrap();
        term.draw(|f| render_palette(f, f.area(), &state)).unwrap();
        let buf = term.backend().buffer().clone();
        let bold = (0..buf.area.width)
            .filter(|x| buf[(*x, y as u16)].modifier.contains(Modifier::BOLD))
            .count();
        assert!(bold > 0, "the selected row must be bold: {selected}");
        let reversed = (0..buf.area.width)
            .flat_map(|x| (0..buf.area.height).map(move |y| (x, y)))
            .filter(|&(x, y)| buf[(x, y)].modifier.contains(Modifier::REVERSED))
            .count();
        assert_eq!(reversed, 0, "no row may use the old REVERSED wash");
    }

    #[test]
    fn the_palette_shows_six_commands_at_most_and_shrinks_to_fit() {
        let mut state = TuiState::new("test-session".into(), "test/test".into(), 0);
        let all = palette("").filtered();
        state.palette = Some(PaletteState {
            input: String::new(),
            sel: 0,
            skills: Vec::new(),
        });
        let (lines, list) = drawn_palette(&state, 100, 40);
        let names = all
            .iter()
            .filter(|(name, _)| lines.iter().any(|l| l.contains(name.as_str())))
            .count();
        assert!(
            names <= PALETTE_MAX_COMMANDS,
            "more than six commands drawn: {names}:\n{}",
            lines.join("\n")
        );
        assert!(
            names >= 4,
            "expected four to six commands, got {names}:\n{}",
            lines.join("\n")
        );
        assert!(
            list.height <= PALETTE_MAX_LIST_LINES as u16,
            "list too tall: {list:?}"
        );
        // A filter that narrows to two rows draws a short list, not a
        // half-screen block with a big empty body.
        state.palette.as_mut().unwrap().input = "agents".to_string();
        let (_, narrow) = drawn_palette(&state, 100, 40);
        assert!(narrow.height < list.height, "{narrow:?} after {list:?}");
    }

    /// Draw the docked composer into text lines at one size.
    fn draw_input_block(state: &TuiState, w: u16, h: u16) -> Vec<String> {
        use ratatui::backend::TestBackend;
        use ratatui::Terminal;
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        term.draw(|f| render_input_block(f, f.area(), state))
            .unwrap();
        let buf = term.backend().buffer().clone();
        (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol().to_string())
                    .collect::<String>()
            })
            .collect()
    }

    #[test]
    fn enter_completes_before_it_runs() {
        // `/mo` is a prefix of the selected `/model`: first Enter
        // completes, it does not run.
        let mo = palette("mo").filtered();
        assert_eq!(
            super::PaletteState::enter_action("mo", &mo, 0),
            super::PaletteEnter::Complete("/model".to_string())
        );
        // The completed name in the box is already complete: the
        // second Enter runs it.
        let model = palette("model").filtered();
        assert_eq!(
            super::PaletteState::enter_action("model", &model, 0),
            super::PaletteEnter::Run("/model".to_string())
        );
        // A usage form runs on the first Enter: there is nothing to
        // complete, the verb is already typed.
        let clear = palette("goal clear").filtered();
        assert_eq!(
            super::PaletteState::enter_action("goal clear", &clear, 0),
            super::PaletteEnter::Run("/goal clear".to_string())
        );
        // A typo matches nothing, so it is already complete too: it
        // runs and reaches the unknown-command path.
        let other = palette("zzz").filtered();
        assert_eq!(
            super::PaletteState::enter_action("zzz", &other, 0),
            super::PaletteEnter::Run("/zzz".to_string())
        );
        // A path runs nothing, as before.
        assert_eq!(
            super::PaletteState::enter_action("tmp/1ED.jpg", &[], 0),
            super::PaletteEnter::None
        );
        // The empty browse list completes to the first row instead
        // of running it unseen.
        let all = palette("").filtered();
        let first = all[0]
            .0
            .split_whitespace()
            .next()
            .unwrap_or(all[0].0.as_str())
            .to_string();
        assert_eq!(
            super::PaletteState::enter_action("", &all, 0),
            super::PaletteEnter::Complete(first)
        );
    }

    #[test]
    fn first_enter_fills_the_composer_and_keeps_the_palette_open() {
        // The state after the first Enter on `/mo`: the composer
        // holds `/model` and the palette is still open on it, so
        // the user sees what was completed before pressing Enter
        // again to run it.
        let mut state = TuiState::new("test-session".into(), "test/test".into(), 0);
        state.set_composer_text("/model".to_string());
        state.is_inputting = true;
        state.palette = Some(PaletteState {
            input: "model".to_string(),
            sel: 0,
            skills: Vec::new(),
        });
        let lines = draw_input_block(&state, 84, 24);
        let text = lines.join("\n");
        // The prompt line is the completed command, not the placeholder.
        assert!(
            lines[1].contains("/model"),
            "prompt must show the completed command:\n{text}"
        );
        // The list is still there, with the completed row selected.
        // (The prompt line also contains `/model`; the list row is
        // the one carrying the gutter.)
        let selected = lines
            .iter()
            .find(|l| l.starts_with("› ") && l.contains("/model"))
            .expect("completed row must still be listed");
        assert!(
            selected.starts_with("› "),
            "completed row must carry the › gutter:\n{text}"
        );
        // The counter counts the completed filter, not the old prefix.
        assert!(
            text.contains("1/"),
            "footer must count the completed filter:\n{text}"
        );
        // And the prompt mirrors the filter while typing, not only
        // after completion: `/mo` in the box while the list filters.
        let mut typing = TuiState::new("test-session".into(), "test/test".into(), 0);
        typing.set_composer_text("/mo".to_string());
        typing.is_inputting = true;
        typing.palette = Some(PaletteState {
            input: "mo".to_string(),
            sel: 0,
            skills: Vec::new(),
        });
        let typed = draw_input_block(&typing, 84, 24);
        assert!(
            typed[1].contains("/mo"),
            "prompt must mirror the filter while typing:\n{}",
            typed.join("\n")
        );
        assert!(
            !typed[1].contains("Ask anything"),
            "placeholder must not cover the filter:\n{}",
            typed.join("\n")
        );
    }

    #[test]
    fn a_short_terminal_keeps_the_selected_block_in_view() {
        let mut state = TuiState::new("test-session".into(), "test/test".into(), 0);
        let rows = palette("").filtered();
        state.palette = Some(PaletteState {
            input: String::new(),
            sel: rows.len() - 1,
            skills: Vec::new(),
        });
        let (lines, list) = drawn_palette(&state, 60, 24);
        let selected = rows.last().unwrap().0.clone();
        assert!(
            lines.iter().any(|l| l.contains(selected.as_str())),
            "last command missing on a 24-row terminal:\n{}",
            lines.join("\n")
        );
        assert!(
            list.height <= PALETTE_MAX_LIST_LINES as u16,
            "list too tall: {list:?}"
        );
    }

    #[test]
    fn an_announcement_is_one_branch_under_the_echo() {
        let th = crate::session::theme::Theme::pantheon();
        let mut lines: Vec<Line> = Vec::new();
        render_command_result(
            &mut lines,
            &[
                format!("{ANNOUNCE_MARK} Set the theme to light and saved it for new sessions"),
                "theme: light".to_string(),
            ],
            false,
            &th,
            100,
        );
        assert_eq!(lines[0].spans[0].content.as_ref(), "  └ ");
        assert_eq!(lines[0].spans[1].style.fg, Some(th.success));
        assert!(lines[0].spans[1].content.contains("Set the theme to light"));
        // drawn once: the marker line is not repeated as a report row
        assert_eq!(lines.len(), 2, "{lines:?}");
        // a failed command announces in the failure colour
        let mut failed: Vec<Line> = Vec::new();
        render_command_result(
            &mut failed,
            &[format!("{ANNOUNCE_MARK} nothing changed")],
            true,
            &th,
            100,
        );
        assert_eq!(failed[0].spans[1].style.fg, Some(th.failure));
        // a report-only result has no branch at all
        let mut report: Vec<Line> = Vec::new();
        render_command_result(&mut report, &["theme: light".to_string()], false, &th, 100);
        assert!(report.iter().all(|l| !l.spans[0].content.contains('└')));
    }

    #[test]
    fn announcement_wraps_instead_of_clipping_at_phone_width() {
        let th = crate::session::theme::Theme::pantheon();
        let mut lines: Vec<Line> = Vec::new();
        render_command_result(
            &mut lines,
            &[format!(
                "{ANNOUNCE_MARK} Set model to LLM Router · testers and saved as your default for new sessions"
            )],
            false,
            &th,
            40,
        );
        // join lines with a space and normalise whitespace: the gutter and
        // the continuation indent are layout, not part of the sentence
        let text: String = lines
            .iter()
            .map(|l| {
                l.spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join(" ")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        assert!(
            text.contains("saved as your default for new sessions"),
            "full announce must survive at 40 cols, got: {text:?}"
        );
        assert!(
            !text.contains('…'),
            "announce must wrap, never clip with an ellipsis: {text:?}"
        );
        assert!(
            lines.len() > 1,
            "long announce must take more than one line at 40 cols: {lines:?}"
        );
        assert_eq!(lines[0].spans[0].content.as_ref(), "  └ ");
        // continuation lines indent to align under the text after "└ "
        for line in lines.iter().skip(1) {
            assert_eq!(line.spans[0].content.as_ref(), "    ");
            assert_eq!(line.spans[1].style.fg, Some(th.success));
        }
        // no line runs past the command-result width (term_width - 4)
        for line in &lines {
            let w: usize = line.spans.iter().map(|s| s.content.chars().count()).sum();
            assert!(w <= 36, "line over-wide at 40 cols: {line:?}");
        }
    }
}

#[cfg(test)]
mod esc_tests {
    use super::*;

    fn state() -> TuiState {
        TuiState::new("test-session".to_string(), "test-model".to_string(), 0)
    }

    #[test]
    fn esc_clears_idle_draft_without_arming_rewind() {
        let mut s = state();
        s.input = "half-written prompt".to_string();
        s.is_inputting = true;
        assert!(!s.press_esc());
        assert!(s.input.is_empty(), "Esc must discard the idle draft");
        assert!(
            s.interrupt_armed_at.is_none(),
            "clearing a draft must not arm the interrupt/rewind path"
        );
        assert!(s.rewind_offer.is_none());
    }

    #[test]
    fn esc_on_empty_prompt_still_arms() {
        let mut s = state();
        s.ready = true;
        assert!(!s.press_esc());
        assert!(
            s.interrupt_armed_at.is_some(),
            "empty-prompt Esc keeps the arm/rewind path"
        );
    }
}

#[cfg(test)]
mod permissions_panel_tests {
    use super::*;

    fn panel() -> PermissionsPanel {
        PermissionsPanel::new(Policy::baseline())
    }

    #[test]
    fn rows_cover_every_fixed_capability() {
        let p = panel();
        let rows = p.rows();
        for cap in Capability::all_fixed() {
            assert!(
                rows.iter().any(|r| r.capability == cap),
                "panel is missing {}",
                cap.token()
            );
        }
    }

    #[test]
    fn rows_include_open_ended_rules_from_the_policy() {
        let mut policy = Policy::baseline();
        policy.rules_insert(Capability::Other("cloudflare.write".into()), Decision::Deny);
        let p = PermissionsPanel::new(policy);
        assert!(
            p.rows()
                .iter()
                .any(|r| r.capability.token() == "other.cloudflare.write"),
            "a hand-added Other(..) rule must be editable in the panel"
        );
    }

    #[test]
    fn cycle_walks_allow_approval_deny_and_pins_the_rule() {
        let mut p = panel();
        // filesystem.read is Allow under the default tool selection.
        let idx = p
            .rows()
            .iter()
            .position(|r| r.capability == Capability::FilesystemRead)
            .expect("row");
        p.sel = idx;
        assert_eq!(p.cycle_selected().map(|(_, d)| d), Some(Decision::Approval));
        assert_eq!(p.cycle_selected().map(|(_, d)| d), Some(Decision::Deny));
        assert_eq!(p.cycle_selected().map(|(_, d)| d), Some(Decision::Allow));
        let row = p
            .rows()
            .into_iter()
            .find(|r| r.capability == Capability::FilesystemRead)
            .expect("row");
        assert_eq!(row.decision, Some(Decision::Allow));
        // Back on the inherited decision: the presses wrote a rule each time
        // (there is a draft), but nothing differs from what the panel opened
        // on, so the row is not an override.
        assert!(p.draft.is_some(), "cycling must write a real rule");
        assert!(!row.overridden, "an inherited decision is not an override");
    }

    #[test]
    fn cycling_pins_an_explicit_rule_over_the_selection_default() {
        // Every fixed capability carries a rule from the `[tools]`
        // selection, so the panel shows the decision it resolves to and a
        // cycle writes a rule the user owns.
        let mut p = panel();
        let idx = p
            .rows()
            .iter()
            .position(|r| r.capability == Capability::MemoryConfirm)
            .expect("row");
        p.sel = idx;
        assert_eq!(p.rows()[idx].decision, Some(Decision::Approval));
        // Deny, then Allow, then back to the ask it inherited: the keypress
        // always writes a rule, and the row only counts as an override while
        // it differs from the decision the panel opened on.
        p.cycle_selected();
        assert_eq!(p.rows()[idx].decision, Some(Decision::Deny));
        assert!(p.rows()[idx].overridden);
        p.cycle_selected();
        assert_eq!(p.rows()[idx].decision, Some(Decision::Allow));
        assert!(p.rows()[idx].overridden);
        let (cap, decision) = p.cycle_selected().expect("third cycle");
        assert_eq!(cap, Capability::MemoryConfirm);
        assert_eq!(decision, Decision::Approval);
        assert!(!p.rows()[idx].overridden, "back on the inherited ask");
    }

    #[test]
    fn clear_returns_the_capability_to_the_selection_decision() {
        let mut p = panel();
        let idx = p
            .rows()
            .iter()
            .position(|r| r.capability == Capability::FilesystemWrite)
            .expect("row");
        p.sel = idx;
        p.cycle_selected();
        assert!(p.rows()[idx].overridden);
        let cleared = p.clear_selected();
        assert_eq!(
            cleared,
            Some((Capability::FilesystemWrite, Decision::Allow))
        );
        let row = &p.rows()[idx];
        assert_eq!(row.decision, Some(Decision::Allow));
        assert!(!row.overridden);
    }

    #[test]
    fn filter_narrows_without_losing_the_selection_target() {
        let mut p = panel();
        p.input = "shell".to_string();
        let rows = p.rows();
        assert!(rows.iter().all(|r| r.capability.token().contains("shell")));
        assert!(rows
            .iter()
            .any(|r| r.capability == Capability::ShellExecute));
    }

    #[test]
    fn change_count_tracks_edits_against_the_opening_policy() {
        let mut p = panel();
        assert_eq!(p.change_count(), 0);
        p.cycle_selected();
        assert_eq!(p.change_count(), 1);
        // Cycling the same row twice lands on a different decision again,
        // so it is still one changed capability, not two.
        p.cycle_selected();
        assert_eq!(p.change_count(), 1);
    }

    #[test]
    fn no_draft_until_the_first_edit() {
        let p = panel();
        assert!(
            p.draft.is_none(),
            "an untouched panel must not write a file"
        );
    }
}

#[cfg(test)]
mod permissions_dispatch_tests {
    use super::*;

    fn fixture(name: &str) -> (TuiState, Arc<Session>, std::sync::mpsc::Sender<TuiEvent>) {
        let dir =
            std::env::temp_dir().join(format!("pantheon-perm-tui-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch dir");
        let model_policy = pantheon_api::model::ModelPolicy {
            default: pantheon_api::model::DefaultModel {
                provider: "test".into(),
                model: "test".into(),
                key_env: None,
            },
            fallbacks: Default::default(),
            auxiliaries: Vec::new(),
            reasoning: pantheon_api::model::ReasoningLevel::Off,
            reasoning_budget: None,
        };
        let secrets = pantheon_secrets::SecretsBroker::from_system_env_with_api_key(None);
        let session = Arc::new(
            Session::new(
                dir,
                pantheon_api::capability::Policy::baseline(),
                model_policy,
                secrets,
            )
            .expect("session"),
        );
        let (tx, _rx) = std::sync::mpsc::channel();
        let state = TuiState::new("perm-test".to_string(), "test/test".to_string(), 0);
        (state, session, tx)
    }

    #[test]
    fn slash_permissions_opens_the_panel() {
        let (mut s, sess, tx) = fixture("open");
        assert!(s.permissions.is_none());
        handle_slash(&mut s, &sess, "/permissions", &tx);
        assert!(s.permissions.is_some(), "/permissions must open the panel");
        let panel = s.permissions.as_ref().unwrap();
        assert!(!panel.rows().is_empty());
    }

    #[test]
    fn panel_edits_reach_the_live_session_policy() {
        let (mut s, sess, tx) = fixture("apply");
        handle_slash(&mut s, &sess, "/permissions", &tx);
        // Drive the same path the key handler uses: cycle memory.write to
        // allow, then push it into the session.
        let (cap, decision) = {
            let panel = s.permissions.as_mut().unwrap();
            let idx = panel
                .rows()
                .iter()
                .position(|r| r.capability == Capability::MemoryWrite)
                .unwrap();
            panel.sel = idx;
            panel.cycle_selected().unwrap()
        };
        sess.set_policy_decision(cap.clone(), decision);
        assert_eq!(
            sess.policy_snapshot_caps().check(&cap),
            decision,
            "the panel edit must be what the gate reads"
        );
    }

    #[test]
    fn and_deny_is_absolute_in_the_live_policy() {
        let (mut s, sess, tx) = fixture("deny");
        handle_slash(&mut s, &sess, "/permissions", &tx);
        let (cap, decision) = {
            let panel = s.permissions.as_mut().unwrap();
            let idx = panel
                .rows()
                .iter()
                .position(|r| r.capability == Capability::ShellExecute)
                .unwrap();
            panel.sel = idx;
            // allow -> approval -> deny
            panel.cycle_selected();
            panel.cycle_selected();
            panel.cycle_selected().unwrap()
        };
        assert_eq!(decision, Decision::Allow, "cycle wraps back to allow");
        sess.set_policy_decision(cap, Decision::Deny);
        assert_eq!(
            sess.policy_snapshot_caps().check(&Capability::ShellExecute),
            Decision::Deny
        );
    }
}

#[cfg(test)]
mod search_dispatch_tests {
    //! transcript search state on a real `TuiState`. The `/` palette, the
    //! Ctrl+F panel and `n`/`N` all read the same hit list; these pin the
    //! walk (wrap, clamp, honest no-op) without a terminal.

    use super::{search, BlockKind, TranscriptBlock, TuiState};

    fn state_with_blocks() -> TuiState {
        let mut s = TuiState::new("search-test".to_string(), "test/test".to_string(), 0);
        s.blocks.push(TranscriptBlock {
            kind: BlockKind::UserMessage("alpha one".into()),
        });
        s.blocks.push(TranscriptBlock {
            kind: BlockKind::AssistantMessage("beta two".into()),
        });
        s.blocks.push(TranscriptBlock {
            kind: BlockKind::AssistantMessage("gamma alpha".into()),
        });
        s
    }

    #[test]
    fn open_search_restores_the_previous_query_and_recomputes_hits() {
        let mut s = state_with_blocks();
        s.last_search = Some(search::SearchState {
            query: "alpha".into(),
            hits: Vec::new(),
            sel: 0,
        });
        s.open_search();
        let panel = s.search.as_ref().expect("panel open");
        assert_eq!(panel.query, "alpha");
        assert_eq!(panel.hits.len(), 2, "hits are rebuilt from the blocks");
    }

    #[test]
    fn search_step_wraps_and_points_the_viewport_at_the_hit_block() {
        let mut s = state_with_blocks();
        s.last_search = Some(search::SearchState {
            query: "alpha".into(),
            hits: search::find(&s.blocks, "alpha"),
            sel: 0,
        });
        s.search_step(1);
        assert_eq!(s.jump_to_block, Some(2), "second hit is the gamma block");
        assert!(s.status_line.contains("2/2"), "{}", s.status_line);
        s.search_step(1);
        assert_eq!(
            s.jump_to_block,
            Some(0),
            "past the last hit wraps to the first"
        );
        s.search_step(-1);
        assert_eq!(s.jump_to_block, Some(2), "backwards wraps too");
    }

    #[test]
    fn search_step_is_a_no_op_without_a_previous_search() {
        let mut s = state_with_blocks();
        s.search_step(1);
        assert_eq!(s.jump_to_block, None);
    }

    #[test]
    fn search_step_with_no_hits_never_jumps() {
        let mut s = state_with_blocks();
        s.last_search = Some(search::SearchState {
            query: "zzz".into(),
            hits: Vec::new(),
            sel: 0,
        });
        s.search_step(1);
        assert_eq!(s.jump_to_block, None);
    }
}

#[cfg(test)]
mod import_dispatch_tests {
    //! `/import` against a scratch `HOME`: discovery, the numbered form, the
    //! usage paths, and the honest "unreadable" refusal. The parsing and
    //! redaction rules live in `session::import`'s own tests.

    use super::{do_import_from, do_import_in, import};

    use super::{BlockKind, TuiState};
    use pantheon_api::capability::Policy;
    use pantheon_api::model::{DefaultModel, ModelPolicy, ReasoningLevel};
    use pantheon_runtime::session::Session;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "pantheon-import-dispatch-{}-{name}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch dir");
        dir
    }

    fn session_at(dir: &Path) -> Arc<Session> {
        let model_policy = ModelPolicy {
            default: DefaultModel {
                provider: "test".into(),
                model: "test".into(),
                key_env: None,
            },
            fallbacks: Default::default(),
            auxiliaries: Vec::new(),
            reasoning: ReasoningLevel::Off,
            reasoning_budget: None,
        };
        let secrets = pantheon_secrets::SecretsBroker::from_system_env_with_api_key(None);
        Arc::new(
            Session::new(dir.to_path_buf(), Policy::baseline(), model_policy, secrets)
                .expect("session"),
        )
    }

    fn write_claude_session(home: &Path, cwd: &Path, id: &str, body: &str) -> PathBuf {
        let dir = home
            .join(".claude")
            .join("projects")
            .join(import::claude_dir_name(cwd.to_str().unwrap()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("{id}.jsonl"));
        std::fs::write(&path, body).unwrap();
        path
    }

    fn state() -> TuiState {
        let mut s = TuiState::new("import-test".to_string(), "test/test".to_string(), 0);
        s.ready = true;
        s
    }

    #[test]
    fn an_import_with_nothing_on_disk_refuses_plainly() {
        let dir = scratch("none");
        let sess = session_at(&dir);
        let (tx, _rx) = std::sync::mpsc::channel();
        let mut s = state();
        do_import_in(&mut s, &sess, &tx, "1", &dir);
        let lines = match &s.blocks.last().unwrap().kind {
            BlockKind::Status(t) => vec![t.clone()],
            other => panic!("expected status, got {other:?}"),
        };
        assert!(
            lines[0].contains("no Claude Code session found"),
            "{lines:?}"
        );
        assert!(s.ready, "a refused import never starts a turn");
    }

    #[test]
    fn a_bad_index_prints_usage_instead_of_importing() {
        let dir = scratch("list");
        let sess = session_at(&dir);
        let cwd = sess.workspace_root();
        let user = serde_json::json!({"type":"user","message":{"content":"hello"}}).to_string();
        write_claude_session(&dir, &cwd, "abc123def", &user);
        let (tx, _rx) = std::sync::mpsc::channel();
        let mut s = state();
        do_import_in(&mut s, &sess, &tx, "9", &dir);
        let last = match &s.blocks.last().unwrap().kind {
            BlockKind::Status(t) => t.clone(),
            other => panic!("expected status, got {other:?}"),
        };
        assert!(last.contains("usage: /import [1-1]"), "{last}");
        assert!(s.ready, "a bad index never starts a turn");
    }

    #[test]
    fn the_command_opens_the_picker_instead_of_importing() {
        let dir = scratch("panel");
        let sess = session_at(&dir);
        let (tx, _rx) = std::sync::mpsc::channel();

        // Bare `/import` is the harness list, not a silent newest-session
        // import, and it starts no turn.
        let mut s = state();
        super::handle_slash(&mut s, &sess, "/import", &tx);
        let panel = s.panel.as_ref().expect("bare /import opens a panel");
        assert_eq!(panel.title, "Import from a harness");
        assert!(s.blocks.is_empty(), "opening the picker runs nothing");
        assert!(s.ready);

        // `/import <harness>` is the same list, with that harness already
        // picked.
        let mut s = state();
        super::handle_slash(&mut s, &sess, "/import claude", &tx);
        let panel = s.panel.as_ref().expect("/import claude opens a panel");
        assert!(
            panel.title.starts_with("Import from Claude Code"),
            "{}",
            panel.title
        );
        assert!(s.blocks.is_empty(), "opening the picker runs nothing");
        assert!(s.ready);

        // A typo names the harnesses rather than inventing one.
        let mut s = state();
        super::handle_slash(&mut s, &sess, "/import nosuchtool", &tx);
        assert!(s.panel.is_none());
        let text = s
            .blocks
            .iter()
            .filter_map(|b| match &b.kind {
                BlockKind::Status(t) => Some(t.clone()),
                BlockKind::Command { lines, .. } => Some(lines.join("\n")),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("unknown harness"), "{text}");
        assert!(s.ready);
    }

    #[test]
    fn unreadable_session_refuses_instead_of_importing_nothing() {
        let dir = scratch("unreadable");
        let sess = session_at(&dir);
        let cwd = sess.workspace_root();
        write_claude_session(&dir, &cwd, "broken", "not json\n{}");
        let (tx, _rx) = std::sync::mpsc::channel();
        let mut s = state();
        do_import_in(&mut s, &sess, &tx, "1", &dir);
        let last = match &s.blocks.last().unwrap().kind {
            BlockKind::Status(t) => t.clone(),
            other => panic!("expected status, got {other:?}"),
        };
        assert!(last.contains("couldn't read that session"), "{last}");
        assert!(s.ready, "no turn starts on an unreadable import");
    }

    #[test]
    fn import_starts_one_turn_and_shows_a_short_line_not_the_extract() {
        let dir = scratch("start");
        let sess = session_at(&dir);
        let cwd = sess.workspace_root();
        let user =
            serde_json::json!({"type":"user","message":{"content":"fix the parser"}}).to_string();
        let reply = serde_json::json!({"type":"assistant","message":{"content":[{"type":"text","text":"on it"}]}}).to_string();
        write_claude_session(&dir, &cwd, "good", &format!("{user}\n{reply}"));
        let (tx, _rx) = std::sync::mpsc::channel();
        let mut s = state();
        do_import_in(&mut s, &sess, &tx, "1", &dir);
        let user_block = s
            .blocks
            .iter()
            .rev()
            .find_map(|b| match &b.kind {
                BlockKind::UserMessage(t) => Some(t.clone()),
                _ => None,
            })
            .expect("a user block marks the imported turn");
        assert!(user_block.starts_with("Imported from Claude Code session"));
        assert!(user_block.contains("2 messages"), "{user_block}");
        assert!(
            !user_block.contains("<transcript>"),
            "the extract must not flood the transcript"
        );
        assert!(!s.ready, "the handoff turn started");
        assert!(s.active_run.is_some(), "the turn owns a run id");
    }

    #[test]
    fn a_best_effort_harness_imports_and_names_itself() {
        let home = scratch("codex");
        let sess = session_at(&home);
        let dir = home.join(".codex").join("sessions");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("s1.jsonl"),
            "{\"role\":\"user\",\"content\":\"fix the codex parser\"}\n",
        )
        .unwrap();
        let (tx, _rx) = std::sync::mpsc::channel();
        let mut s = state();
        do_import_from(&mut s, &sess, &tx, import::SourceKind::Codex, "1", &home);
        let user_block = s
            .blocks
            .iter()
            .rev()
            .find_map(|b| match &b.kind {
                BlockKind::UserMessage(t) => Some(t.clone()),
                _ => None,
            })
            .expect("a user block marks the imported turn");
        assert!(user_block.starts_with("Imported from Codex session"));
        assert!(!user_block.contains("Claude Code"), "{user_block}");
        assert!(!s.ready, "the handoff turn started");
    }
}

#[cfg(test)]
mod goal_criteria_dispatch_tests {
    //! `/goal criteria ...` through the real slash entry: the claim/probe
    //! parser, the evidence requirement, and the mirror into `state.goal`.

    use super::{handle_slash, BlockKind, TuiState};
    use pantheon_api::capability::Policy;
    use pantheon_api::model::{DefaultModel, ModelPolicy, ReasoningLevel};
    use pantheon_runtime::session::Session;
    use std::sync::Arc;

    fn fixture(
        name: &str,
    ) -> (
        TuiState,
        Arc<Session>,
        std::sync::mpsc::Sender<super::TuiEvent>,
    ) {
        let dir = std::env::temp_dir().join(format!(
            "pantheon-goal-criteria-{}-{name}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch dir");
        let model_policy = ModelPolicy {
            default: DefaultModel {
                provider: "test".into(),
                model: "test".into(),
                key_env: None,
            },
            fallbacks: Default::default(),
            auxiliaries: Vec::new(),
            reasoning: ReasoningLevel::Off,
            reasoning_budget: None,
        };
        let secrets = pantheon_secrets::SecretsBroker::from_system_env_with_api_key(None);
        let session = Arc::new(
            Session::new(dir, Policy::baseline(), model_policy, secrets).expect("session"),
        );
        let (tx, _rx) = std::sync::mpsc::channel();
        let state = TuiState::new("goal-test".to_string(), "test/test".to_string(), 0);
        (state, session, tx)
    }

    fn run(
        s: &mut TuiState,
        sess: &Arc<Session>,
        tx: &std::sync::mpsc::Sender<super::TuiEvent>,
        cmd: &str,
    ) -> String {
        handle_slash(s, sess, cmd, tx);
        match s.blocks.last().map(|b| &b.kind) {
            Some(BlockKind::Command { lines, .. }) => lines.join("\n"),
            Some(BlockKind::Status(t)) => t.clone(),
            other => panic!("expected command/status, got {other:?}"),
        }
    }

    #[test]
    fn criteria_need_a_goal_and_a_probe() {
        let (mut s, sess, tx) = fixture("guards");
        let text = run(&mut s, &sess, &tx, "/goal criteria add claim | probe");
        assert!(text.contains("no active goal"), "{text}");
        run(&mut s, &sess, &tx, "/goal ship the feature");
        let text = run(&mut s, &sess, &tx, "/goal criteria add claim only");
        assert!(text.contains("needs a probe"), "{text}");
    }

    #[test]
    fn add_met_reopen_and_clear_stay_in_sync_with_the_session() {
        let (mut s, sess, tx) = fixture("roundtrip");
        run(&mut s, &sess, &tx, "/goal ship the feature");
        let text = run(
            &mut s,
            &sess,
            &tx,
            "/goal criteria add tests pass | cargo test",
        );
        assert!(text.contains("criterion 1 added"), "{text}");
        assert_eq!(
            s.goal.as_ref().unwrap().criteria.len(),
            1,
            "mirrored into the TUI"
        );
        assert!(
            sess.goal().unwrap().criteria.len() == 1,
            "and into the runtime"
        );

        let text = run(&mut s, &sess, &tx, "/goal criteria met 1");
        assert!(text.contains("only with evidence"), "{text}");
        assert!(!sess.goal().unwrap().criteria[0].met());

        let text = run(
            &mut s,
            &sess,
            &tx,
            "/goal criteria met 1 cargo test: 376 passed",
        );
        assert!(text.contains("1/1 met"), "{text}");
        assert_eq!(
            sess.goal().unwrap().criteria[0].evidence.as_deref(),
            Some("cargo test: 376 passed")
        );

        let text = run(&mut s, &sess, &tx, "/goal criteria reopen 1");
        assert!(text.contains("reopened"), "{text}");
        assert!(!sess.goal().unwrap().criteria[0].met());

        let text = run(&mut s, &sess, &tx, "/goal criteria");
        assert!(text.contains("goal criteria (0/1 met)"), "{text}");
        assert!(text.contains("probe: cargo test"), "{text}");

        let text = run(&mut s, &sess, &tx, "/goal criteria clear");
        assert!(text.contains("criteria cleared"), "{text}");
        assert!(sess.goal().unwrap().criteria.is_empty());
        assert_eq!(sess.goal_text().as_deref(), Some("ship the feature"));
    }

    #[test]
    fn a_new_goal_resets_criteria_and_bad_indices_are_reported() {
        let (mut s, sess, tx) = fixture("reset");
        run(&mut s, &sess, &tx, "/goal first objective");
        run(&mut s, &sess, &tx, "/goal criteria add c | p");
        run(&mut s, &sess, &tx, "/goal second objective");
        assert!(
            s.goal.as_ref().unwrap().criteria.is_empty(),
            "old criteria must not survive a new objective"
        );
        let text = run(&mut s, &sess, &tx, "/goal criteria met 4 evidence");
        assert!(text.contains("no criterion 4"), "{text}");
    }
}

#[cfg(test)]
mod verify_gate_dispatch_tests {
    //! The gate's integration with the session: it appends once per turn,
    //! and the card it appends renders what the operator needs to act on.

    use super::{BlockKind, TuiState};
    use ratatui::{backend::TestBackend, Frame, Terminal};

    fn state_with(text: &str, tool: Option<(&str, &str)>) -> TuiState {
        let mut s = TuiState::new("gate-test".to_string(), "test/test".to_string(), 0);
        s.blocks.push(super::TranscriptBlock {
            kind: BlockKind::UserMessage("ship the feature".into()),
        });
        if let Some((name, args)) = tool {
            s.blocks.push(super::TranscriptBlock {
                kind: BlockKind::ToolCall {
                    name: name.into(),
                    args: args.into(),
                    ok: Some(true),
                    call_id: "c1".into(),
                    started: None,
                    duration: None,
                    error: None,
                    tokens: None,
                    expanded: false,
                    output: Vec::new(),
                },
            });
        }
        s.blocks.push(super::TranscriptBlock {
            kind: BlockKind::AssistantMessage(text.into()),
        });
        s
    }

    fn render_gate(state: &TuiState) -> String {
        let backend = TestBackend::new(100, 12);
        let mut term = Terminal::new(backend).unwrap();
        term.draw(|f: &mut Frame| {
            let lines = {
                let mut lines = Vec::new();
                let mut img = crate::richtext::ImagePaintState::new();
                let mut ctx = super::BlockRenderCtx {
                    th: &state.theme,
                    img: &mut img,
                    term_width: 100,
                    live_tokens: 0,
                    agent_label: "Pantheon",
                };
                for b in &state.blocks {
                    super::render_block(&mut lines, b, false, false, &mut ctx);
                }
                lines
            };
            let text: Vec<ratatui::text::Line> = lines;
            f.render_widget(ratatui::widgets::Paragraph::new(text), f.area());
        })
        .unwrap();
        let buf = term.backend().buffer().clone();
        (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol().to_string())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn gate_appends_once_and_writes_nothing_on_clean_turns() {
        let mut s = state_with("All tests pass.", Some(("shell", "cargo test")));
        s.apply_verify_gate();
        assert!(
            !matches!(
                s.blocks.last().map(|b| &b.kind),
                Some(BlockKind::VerifyGate(_))
            ),
            "a backed claim gets no card"
        );

        let mut s = state_with("All tests pass.", Some(("edit_file", "src/lib.rs")));
        s.apply_verify_gate();
        match s.blocks.last().map(|b| &b.kind) {
            Some(BlockKind::VerifyGate(f)) => {
                assert_eq!(f.len(), 1);
                assert_eq!(f[0].reason, "no test command ran in this turn");
            }
            other => panic!("expected a gate card, got {other:?}"),
        }
        let len = s.blocks.len();
        s.apply_verify_gate();
        assert_eq!(
            s.blocks.len(),
            len,
            "a second call must not duplicate the card"
        );
    }

    #[test]
    fn gate_card_renders_the_claim_and_its_missing_probe() {
        let mut s = state_with("The build is green.", None);
        s.apply_verify_gate();
        let text = render_gate(&s);
        assert!(text.contains("unverified claim"), "{text}");
        assert!(text.contains("build is green"), "{text}");
        assert!(text.contains("no build or compile command ran"), "{text}");
        assert!(text.contains("run the probe"), "{text}");
    }
}

#[cfg(test)]
mod recurrence_dispatch_tests {
    //! `/recurrences` against a scratch ledger: grouped counts, the honest
    //! empty state, and marking a class fixed (including a reopened one).

    use super::{do_recurrences_at, recurrence, BlockKind, TuiState};

    fn state() -> TuiState {
        TuiState::new("rec-test".to_string(), "test/test".to_string(), 0)
    }

    /// every status line this command produced (`do_recurrences_at` is called
    /// directly, so each line is its own block, unlike the slash path)
    fn lines(s: &TuiState) -> String {
        s.blocks
            .iter()
            .filter_map(|b| match &b.kind {
                BlockKind::Status(t) => Some(t.clone()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn empty_ledger_says_so_instead_of_printing_nothing() {
        let dir = std::env::temp_dir().join(format!("pantheon-rec-empty-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(recurrence::FILE);
        let mut s = state();
        do_recurrences_at(&mut s, &path, "/recurrences");
        assert!(
            lines(&s).contains("no failures recorded yet"),
            "{}",
            lines(&s)
        );
    }

    #[test]
    fn list_counts_classes_and_marking_fixed_moves_them_out_of_open() {
        use super::recurrence::Occurrence;
        let dir = std::env::temp_dir().join(format!("pantheon-rec-list-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(recurrence::FILE);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64;
        let occ = |class: &str, ts: i64| Occurrence {
            ts_ms: ts,
            class: class.into(),
            label: "verification gate".into(),
            detail: "tests pass".into(),
            run_id: "r".into(),
            fixed: false,
        };
        recurrence::append(
            &path,
            &[
                occ("verify:no-test-probe", now - 60_000),
                occ("verify:no-test-probe", now - 30_000),
                occ("tool:shell", now - 10_000),
            ],
        );

        let mut s = state();
        do_recurrences_at(&mut s, &path, "/recurrences");
        let text = lines(&s);
        assert!(text.contains("3 occurrences across 2 classes"), "{text}");
        assert!(text.contains("2x verify:no-test-probe"), "{text}");
        assert!(text.contains("open"), "{text}");

        let mut s = state();
        do_recurrences_at(&mut s, &path, "/recurrences fixed verify:no-test-probe");
        assert!(
            lines(&s).contains("marked verify:no-test-probe fixed"),
            "{}",
            lines(&s)
        );

        let mut s = state();
        do_recurrences_at(&mut s, &path, "/recurrences");
        let text = lines(&s);
        assert!(text.contains("fixed"), "{text}");
        assert!(
            !text.contains("REOPENED"),
            "no hit after the fix yet: {text}"
        );
    }

    #[test]
    fn unknown_class_and_usage_are_reported_honestly() {
        let dir = std::env::temp_dir().join(format!("pantheon-rec-usage-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(recurrence::FILE);
        let mut s = state();
        do_recurrences_at(&mut s, &path, "/recurrences fixed nope:nothing");
        assert!(
            lines(&s).contains("no recorded class nope:nothing"),
            "{}",
            lines(&s)
        );
        let mut s = state();
        do_recurrences_at(&mut s, &path, "/recurrences nonsense");
        assert!(lines(&s).contains("usage: /recurrences"), "{}", lines(&s));
    }
}

#[cfg(test)]
mod depth_directive_dispatch_tests {
    //! The opt-in switch and its persistence: on by choice, off by default,
    //! and an explicit `off` written so a stale env default cannot win.

    use super::{do_reasoning_directives, TuiState};
    use pantheon_api::capability::Policy;
    use pantheon_api::model::{DefaultModel, ModelPolicy, ReasoningLevel};
    use pantheon_runtime::session::Session;
    use std::path::PathBuf;
    use std::sync::Arc;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "pantheon-depth-switch-{}-{name}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch dir");
        std::fs::write(
            dir.join("config.toml"),
            "[model]\nprovider = \"test\"\nmodel = \"test\"\n",
        )
        .expect("config");
        dir
    }

    fn session_at(dir: &std::path::Path) -> Arc<Session> {
        let model_policy = ModelPolicy {
            default: DefaultModel {
                provider: "test".into(),
                model: "test".into(),
                key_env: None,
            },
            fallbacks: Default::default(),
            auxiliaries: Vec::new(),
            reasoning: ReasoningLevel::Medium,
            reasoning_budget: None,
        };
        let secrets = pantheon_secrets::SecretsBroker::from_system_env_with_api_key(None);
        Arc::new(
            Session::new(dir.to_path_buf(), Policy::baseline(), model_policy, secrets)
                .expect("session"),
        )
    }

    #[test]
    fn toggle_flips_and_persists_both_directions() {
        let dir = scratch("toggle");
        let sess = session_at(&dir);
        let mut s = TuiState::new("depth-test".to_string(), "test/test".to_string(), 0);
        assert!(!sess.depth_directives(), "off unless set");

        do_reasoning_directives(&mut s, &sess, "on", &dir);
        assert!(sess.depth_directives());
        let cfg = crate::config::Config::load(&dir).expect("load");
        assert_eq!(
            cfg.model.as_ref().unwrap().depth_directives,
            Some(true),
            "the choice reaches config.toml"
        );

        // bare toggle flips back off
        do_reasoning_directives(&mut s, &sess, "", &dir);
        assert!(!sess.depth_directives());
        let cfg = crate::config::Config::load(&dir).expect("load");
        assert_eq!(
            cfg.model.as_ref().unwrap().depth_directives,
            Some(false),
            "an explicit off is written, not omitted"
        );
    }

    #[test]
    fn bad_argument_is_a_usage_line_not_a_silent_no_op() {
        let dir = scratch("usage");
        let sess = session_at(&dir);
        let mut s = TuiState::new("depth-test".to_string(), "test/test".to_string(), 0);
        do_reasoning_directives(&mut s, &sess, "maybe", &dir);
        let text = match s.blocks.last().map(|b| &b.kind) {
            Some(super::BlockKind::Status(t)) => t.clone(),
            other => panic!("expected status, got {other:?}"),
        };
        assert!(
            text.contains("usage: /reasoning directives on|off"),
            "{text}"
        );
        assert!(!sess.depth_directives());
    }
}

#[cfg(test)]
mod model_args_tests {
    use super::parse_model_args;

    #[test]
    fn one_token_keeps_the_current_provider() {
        assert_eq!(
            parse_model_args("chat", "llm-router"),
            Some(("llm-router".to_string(), "chat".to_string()))
        );
    }

    #[test]
    fn two_tokens_are_provider_and_model() {
        assert_eq!(
            parse_model_args("  llm-router   code ", "other"),
            Some(("llm-router".to_string(), "code".to_string()))
        );
    }

    #[test]
    fn model_ids_may_contain_slashes() {
        assert_eq!(
            parse_model_args("openrouter anthropic/claude-sonnet-4", "x"),
            Some((
                "openrouter".to_string(),
                "anthropic/claude-sonnet-4".to_string()
            ))
        );
    }

    #[test]
    fn blank_input_is_not_a_switch() {
        assert_eq!(parse_model_args("   ", "llm-router"), None);
        // a trailing space is still one token: `/model chat ` means the model
        assert_eq!(
            parse_model_args("chat ", "llm-router"),
            Some(("llm-router".to_string(), "chat".to_string()))
        );
    }
}

#[cfg(test)]
mod arg_complete_tests {
    use super::{arg_completion_candidates, arg_completion_query, ArgComplete};

    #[test]
    fn query_parses_command_provider_and_prefix() {
        // a bare command is not a completion context: Tab keeps its meaning
        assert_eq!(arg_completion_query("/model"), None);
        assert_eq!(arg_completion_query("/theme"), None);
        assert_eq!(arg_completion_query("/skills"), None);
        assert_eq!(
            arg_completion_query("/model "),
            Some(("/model", None, String::new()))
        );
        assert_eq!(
            arg_completion_query("/model ch"),
            Some(("/model", None, "ch".to_string()))
        );
        assert_eq!(
            arg_completion_query("/model llm-router co"),
            Some(("/model", Some("llm-router".to_string()), "co".to_string()))
        );
        assert_eq!(
            arg_completion_query("/theme da"),
            Some(("/theme", None, "da".to_string()))
        );
        assert_eq!(
            arg_completion_query("/skills lint"),
            Some(("/skills", None, "lint".to_string()))
        );
        assert_eq!(
            arg_completion_query("/agent rese"),
            Some(("/agent", None, "rese".to_string()))
        );
        assert_eq!(
            arg_completion_query("/resume run_17"),
            Some(("/resume", None, "run_17".to_string()))
        );
        assert_eq!(
            arg_completion_query("/restore bef"),
            Some(("/restore", None, "bef".to_string()))
        );
        // `/model` is the only model command, so a near spelling is not a
        // completion of anything.
        assert_eq!(arg_completion_query("/model"), None);
        // `/agents` (plural) resolves to `/agent` completion only with a space
        assert_eq!(arg_completion_query("/agents"), None);
        assert_eq!(arg_completion_query("hello"), None);
    }

    #[test]
    fn candidates_come_from_each_registry() {
        let themes = arg_completion_candidates("/theme", None);
        assert!(themes.contains(&"pantheon".to_string()), "{themes:?}");
        assert!(themes.contains(&"dark".to_string()), "{themes:?}");
        assert!(arg_completion_candidates("/nope", None).is_empty());
    }

    #[test]
    fn insert_keeps_a_typed_provider_and_marks_the_pick() {
        let mc = ArgComplete {
            command: "/model",
            provider: Some("llm-router".to_string()),
            candidates: vec!["router".into(), "chat".into(), "code".into()],
            hints: vec![String::new(); 3],
            sel: 1,
        };
        assert_eq!(
            mc.insert_text("co").as_deref(),
            Some("/model llm-router code")
        );
        // case-insensitive filter, same index
        assert_eq!(
            mc.insert_text("CH").as_deref(),
            Some("/model llm-router chat")
        );
        // no candidate: nothing to insert
        assert_eq!(mc.insert_text("zzz"), None);
    }

    #[test]
    fn insert_without_a_provider_uses_the_shorthand_and_other_commands_insert_bare() {
        let mc = ArgComplete {
            command: "/model",
            provider: None,
            candidates: vec!["chat".into(), "code".into()],
            hints: vec![String::new(); 2],
            sel: 0,
        };
        assert_eq!(mc.insert_text("").as_deref(), Some("/model chat"));

        let theme = ArgComplete {
            command: "/theme",
            provider: None,
            candidates: vec!["pantheon".into(), "dark".into(), "light".into()],
            hints: vec![String::new(); 3],
            sel: 1,
        };
        assert_eq!(theme.insert_text("d").as_deref(), Some("/theme dark"));
    }

    #[test]
    fn verb_commands_complete_their_first_token_only() {
        assert_eq!(
            arg_completion_query("/reasoning of"),
            Some(("/reasoning", None, "of".to_string()))
        );
        let levels = arg_completion_candidates("/reasoning", None);
        assert!(levels.contains(&"off".to_string()), "{levels:?}");
        assert!(levels.contains(&"directives".to_string()), "{levels:?}");

        assert_eq!(
            arg_completion_query("/set max_"),
            Some(("/set", None, "max_".to_string()))
        );
        assert!(arg_completion_candidates("/set", None).contains(&"max_tokens".to_string()));
        assert!(arg_completion_candidates("/consolidate", None).contains(&"--dry-run".to_string()));

        // past the verb token there is nothing to complete
        assert_eq!(arg_completion_query("/project set work"), None);
        assert_eq!(arg_completion_query("/design gate home"), None);
        // free-text commands are never captured
        assert_eq!(arg_completion_query("/goal fix the tests"), None);
        // near-misses keep their own meaning
        assert_eq!(arg_completion_query("/settings"), None);
    }

    #[test]
    fn hints_stay_aligned_with_the_filtered_candidates() {
        let mc = ArgComplete {
            command: "/resume",
            provider: None,
            candidates: vec!["run_aaa".into(), "run_bbb".into(), "run_abc".into()],
            hints: vec!["fix the parser".into(), String::new(), "writer".into()],
            sel: 0,
        };
        // filtering keeps the original indices, so the hint is the right one
        let hits = mc.filtered("run_b");
        assert_eq!(hits, vec![1]);
        assert_eq!(mc.hint_for(hits[0]), "");
        let hits = mc.filtered("run_a");
        assert_eq!(hits, vec![0, 2]);
        assert_eq!(mc.hint_for(hits[1]), "writer");
        assert_eq!(mc.insert_text("run_ab").as_deref(), Some("/resume run_abc"));
    }

    #[test]
    fn run_hints_prefer_the_title_then_status_and_age() {
        assert_eq!(
            super::run_completion_hint(Some("fix the parser".into()), "completed", 0),
            "fix the parser"
        );
        let recent = super::run_completion_hint(None, "failed", i64::MAX / 2);
        assert!(recent.starts_with("failed · "), "{recent}");
        assert!(recent.ends_with(" ago"), "{recent}");
        // a blank title is not a title
        assert!(
            super::run_completion_hint(Some("   ".into()), "running", i64::MAX / 2)
                .starts_with("running")
        );
    }
}

#[cfg(test)]
mod agent_note_tests {
    //! Subagent presentation: delivered agent messages become their own
    //! sender-labelled blocks, swarm rows carry elapsed time, and the status
    //! row names who is running rather than only counting.

    use super::{activity, BlockKind, BlockRenderCtx, SwarmAgent, TranscriptBlock, TuiState};
    use pantheon_api::events::Event;
    use ratatui::text::Line;

    fn state() -> TuiState {
        let mut s = TuiState::new("agent-test".to_string(), "test/test".to_string(), 0);
        // events are only applied to the visible run
        s.session_id = "r1".into();
        s
    }

    fn render_block_text(block: &TranscriptBlock) -> String {
        let th = super::theme::Theme::pantheon();
        let mut img = crate::richtext::ImagePaintState::new();
        let mut ctx = BlockRenderCtx {
            th: &th,
            img: &mut img,
            term_width: 84,
            live_tokens: 0,
            agent_label: "Pantheon",
        };
        let mut lines: Vec<Line> = Vec::new();
        super::render_block(&mut lines, block, false, false, &mut ctx);
        lines
            .iter()
            .map(|l| {
                l.spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn delivered_agent_message_is_its_own_block_and_renders_with_sender() {
        let mut s = state();
        s.handle_runtime_event(&Event::AgentMessageDelivered {
            run_id: "r1".into(),
            message_id: "m1".into(),
            sender: "researcher".into(),
            kind: "result".into(),
            task_id: None,
            correlation_id: None,
            content: "found 3 call sites".into(),
        });
        let note = s
            .blocks
            .iter()
            .find(|b| matches!(b.kind, BlockKind::AgentNote { .. }))
            .expect("agent note block");
        let text = render_block_text(note);
        assert!(text.contains("researcher"), "{text}");
        assert!(text.contains("result"), "{text}");
        assert!(text.contains("found 3 call sites"), "{text}");
    }

    #[test]
    fn empty_agent_content_does_not_create_a_block() {
        let mut s = state();
        s.handle_runtime_event(&Event::AgentMessageDelivered {
            run_id: "r1".into(),
            message_id: "m2".into(),
            sender: "researcher".into(),
            kind: "progress".into(),
            task_id: None,
            correlation_id: None,
            content: "   ".into(),
        });
        assert!(!s
            .blocks
            .iter()
            .any(|b| matches!(b.kind, BlockKind::AgentNote { .. })));
    }

    #[test]
    fn swarm_row_shows_elapsed_and_completion_keeps_it() {
        let block = TranscriptBlock {
            kind: BlockKind::Swarm {
                call_id: Some("c1".into()),
                agents: vec![
                    SwarmAgent {
                        name: "researcher".into(),
                        status: activity::SubAgentStatus::Running,
                        spawned_ms: super::bg::now_ms(),
                        finished_ms: None,
                        child_run_id: None,
                    },
                    SwarmAgent {
                        name: "coder".into(),
                        status: activity::SubAgentStatus::Done,
                        spawned_ms: 0,
                        finished_ms: Some(65_000),
                        child_run_id: Some("child-1".into()),
                    },
                ],
            },
        };
        let text = render_block_text(&block);
        assert!(text.contains("researcher · 0s · running"), "{text}");
        assert!(text.contains("coder · 1m05s · done"), "{text}");
    }

    #[test]
    fn status_row_names_running_agents_not_just_a_count() {
        let mut s = state();
        for name in ["researcher", "coder"] {
            s.subagents.push(activity::SubAgentRecord {
                name: name.into(),
                status: activity::SubAgentStatus::Running,
                parent_run_id: "r1".into(),
                spawned_ms: 0,
                finished_ms: None,
            });
        }
        let lines = render_input_text(&s);
        assert!(lines.contains("2 agents · researcher, coder"), "{lines}");
    }

    fn render_input_text(state: &TuiState) -> String {
        use ratatui::{backend::TestBackend, Terminal};
        let backend = TestBackend::new(120, 10);
        let mut term = Terminal::new(backend).unwrap();
        term.draw(|f| super::render_input_block(f, f.area(), state))
            .unwrap();
        let buf = term.backend().buffer().clone();
        (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol().to_string())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}
