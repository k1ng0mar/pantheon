//! `/verbose`: the one "how much detail do I see" command.
//!
//! Display-only, never model-affecting: nothing here changes what is sent
//! to the model, it only hides detail the transcript already holds. Tool
//! progress cycles `off -> new -> all -> verbose`; a mode word sets it
//! directly. Focus view shows just the prompt and the final response:
//! turning it on snaps tool progress to `off` and remembers the previous
//! mode, turning it off restores it. Each turn ends with a dim recovery
//! line naming how many tool lines were hidden, and a persistent focus
//! badge sits in the status bar while focus is on.
//!
//! The TUI also reads `details` (how much of each tool card shows) and
//! `density` (how much air sits between blocks) from the same state, and
//! `messaging_verbose` records whether messaging surfaces may show the
//! same detail. The settings persist under `[tui]` in config.toml, next
//! to the theme, so a new session starts where the last one left off.

/// How much tool progress the transcript shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ToolProgress {
    /// No tool cards at all.
    Off,
    /// Only the newest tool card.
    New,
    /// Every tool card, collapsed unless opened.
    #[default]
    All,
    /// Every tool card, expanded with args and output.
    Verbose,
}

impl ToolProgress {
    /// Stable string form, the same spelling the config file stores.
    pub fn as_str(self) -> &'static str {
        match self {
            ToolProgress::Off => "off",
            ToolProgress::New => "new",
            ToolProgress::All => "all",
            ToolProgress::Verbose => "verbose",
        }
    }

    /// Parse a mode word. Case-insensitive; `full` reads as `verbose`.
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_lowercase().as_str() {
            "off" | "none" | "quiet" => Some(ToolProgress::Off),
            "new" | "latest" => Some(ToolProgress::New),
            "all" | "normal" => Some(ToolProgress::All),
            "verbose" | "full" => Some(ToolProgress::Verbose),
            _ => None,
        }
    }

    /// Next mode in the bare `/verbose` cycle: off, new, all, verbose.
    pub fn next(self) -> Self {
        match self {
            ToolProgress::Off => ToolProgress::New,
            ToolProgress::New => ToolProgress::All,
            ToolProgress::All => ToolProgress::Verbose,
            ToolProgress::Verbose => ToolProgress::Off,
        }
    }
}

/// How much of each tool card shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Details {
    /// Tool cards stay collapsed unless opened by hand.
    #[default]
    Brief,
    /// Tool cards render expanded.
    Full,
}

impl Details {
    pub fn as_str(self) -> &'static str {
        match self {
            Details::Brief => "brief",
            Details::Full => "full",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_lowercase().as_str() {
            "brief" | "short" | "collapsed" => Some(Details::Brief),
            "full" | "expanded" | "long" => Some(Details::Full),
            _ => None,
        }
    }
}

/// How much air sits between transcript blocks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Density {
    /// A blank line after every block.
    #[default]
    Airy,
    /// Blocks run together with no spacer.
    Compact,
}

impl Density {
    pub fn as_str(self) -> &'static str {
        match self {
            Density::Airy => "airy",
            Density::Compact => "compact",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_lowercase().as_str() {
            "airy" | "roomy" | "spacious" => Some(Density::Airy),
            "compact" | "dense" | "tight" => Some(Density::Compact),
            _ => None,
        }
    }
}

/// The whole verbose state: one value per knob, plus the mode focus
/// displaced when it was turned on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VerboseState {
    pub mode: ToolProgress,
    pub focus: bool,
    /// Mode focus displaced. Only meaningful while `focus` is on.
    pub previous_mode: ToolProgress,
    pub details: Details,
    pub density: Density,
    /// Whether messaging surfaces may show the same detail. Stored here
    /// so the choice is one setting; no messaging surface consumes it
    /// yet, so turning it on changes nothing outside the TUI.
    pub messaging_verbose: bool,
}

impl Default for VerboseState {
    fn default() -> Self {
        VerboseState {
            mode: ToolProgress::All,
            focus: false,
            previous_mode: ToolProgress::All,
            details: Details::Brief,
            density: Density::Airy,
            messaging_verbose: false,
        }
    }
}

impl VerboseState {
    /// Read the state back out of a `[tui]` section. Unknown spellings
    /// fall back to the defaults, never to a wider view: a typo must not
    /// silently turn tool cards back on.
    pub fn from_tui(tui: &pantheon_api::config::TuiSection) -> Self {
        let mut state = VerboseState::default();
        if let Some(mode) = tui.tool_progress.as_deref().and_then(ToolProgress::parse) {
            state.mode = mode;
        }
        if let Some(details) = tui.details.as_deref().and_then(Details::parse) {
            state.details = details;
        }
        if let Some(density) = tui.density.as_deref().and_then(Density::parse) {
            state.density = density;
        }
        if tui.focus == Some(true) {
            state.focus_on();
        }
        state.messaging_verbose = tui.messaging_verbose.unwrap_or(false);
        state
    }

    /// Write the state into a `[tui]` section for saving. While focus
    /// is on, the stored mode is the one focus displaced, not `off`:
    /// loading it back replays the same snap and restores the same mode.
    pub fn apply_to_tui(&self, tui: &mut pantheon_api::config::TuiSection) {
        let stored_mode = if self.focus {
            self.previous_mode
        } else {
            self.mode
        };
        tui.tool_progress = Some(stored_mode.as_str().to_string());
        tui.focus = Some(self.focus);
        tui.details = Some(self.details.as_str().to_string());
        tui.density = Some(self.density.as_str().to_string());
        tui.messaging_verbose = Some(self.messaging_verbose);
    }

    /// Bare `/verbose`: step to the next tool-progress mode.
    pub fn cycle(&mut self) {
        self.mode = self.mode.next();
    }

    /// Turn focus on: snap tool progress to off, remembering the mode
    /// it displaced. Repeating it while already focused is a no-op, so
    /// the remembered mode is never overwritten by `off` itself.
    pub fn focus_on(&mut self) {
        if !self.focus {
            self.previous_mode = self.mode;
            self.mode = ToolProgress::Off;
            self.focus = true;
        }
    }

    /// Turn focus off: restore the mode focus displaced.
    pub fn focus_off(&mut self) {
        if self.focus {
            self.mode = self.previous_mode;
            self.focus = false;
        }
    }

    /// The persistent badge the status bar shows while focus is on.
    pub fn focus_badge(&self) -> Option<&'static str> {
        if self.focus {
            Some("◉ focus")
        } else {
            None
        }
    }

    /// The dim line that ends a focused turn: how many tool lines were
    /// hidden, and how to get them back. `None` when focus is off or
    /// nothing was hidden, so an unfocused turn stays quiet.
    pub fn recovery_line(&self, hidden_tool_lines: usize) -> Option<String> {
        if self.focus && hidden_tool_lines > 0 {
            Some(format!(
                "⋯ {hidden_tool_lines} tool lines hidden · /verbose focus off to show"
            ))
        } else {
            None
        }
    }

    /// Whether one tool card renders: `seen` is its 1-based position
    /// among the session's tool cards, `total` how many there are.
    /// Off hides all, new shows only the latest, all and verbose show
    /// every card (verbose additionally expands them at render time).
    pub fn tool_visible(&self, seen: usize, total: usize) -> bool {
        match self.mode {
            ToolProgress::Off => false,
            ToolProgress::New => seen == total,
            ToolProgress::All | ToolProgress::Verbose => true,
        }
    }

    /// Whether a tool card renders expanded: verbose mode, or full
    /// details. Brief leaves the card's own toggle alone.
    pub fn tool_expanded(&self) -> bool {
        self.mode == ToolProgress::Verbose || self.details == Details::Full
    }

    /// One-line summary for bare `/verbose` status reports.
    pub fn describe(&self) -> String {
        format!(
            "tool progress: {} · focus {} · details {} · density {} · messaging {}",
            self.mode.as_str(),
            if self.focus { "on" } else { "off" },
            self.details.as_str(),
            self.density.as_str(),
            if self.messaging_verbose { "on" } else { "off" },
        )
    }
}

/// What `/verbose ...` asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VerboseCommand {
    /// Bare `/verbose`: cycle, then report.
    Cycle,
    /// Bare `/verbose` with no change: report only. Reached through the
    /// status word, not the cycle.
    Show,
    SetMode(ToolProgress),
    FocusOn,
    FocusOff,
    FocusStatus,
    DetailsShow,
    DetailsSet(Details),
    DensityShow,
    DensitySet(Density),
    MessagingShow,
    MessagingSet(bool),
}

/// Parse the text after `/verbose`.
pub fn parse_verbose_command(rest: &str) -> Result<VerboseCommand, String> {
    let usage = "usage: /verbose [off|new|all|verbose] | /verbose focus [on|off|status] | /verbose details [brief|full] | /verbose density [airy|compact] | /verbose messaging [on|off|status]";
    let rest = rest.trim();
    if rest.is_empty() {
        return Ok(VerboseCommand::Cycle);
    }
    let (first, tail) = match rest.split_once(char::is_whitespace) {
        Some((f, t)) => (f, t.trim()),
        None => (rest, ""),
    };
    match first {
        "status" if tail.is_empty() => return Ok(VerboseCommand::Show),
        "focus" => match tail {
            "" => return Ok(VerboseCommand::FocusStatus),
            "on" => return Ok(VerboseCommand::FocusOn),
            "off" => return Ok(VerboseCommand::FocusOff),
            "status" => return Ok(VerboseCommand::FocusStatus),
            _ => {
                return Err(format!(
                    "unknown /verbose focus value {tail:?} (use on|off|status)"
                ));
            }
        },
        "details" => match tail {
            "" => return Ok(VerboseCommand::DetailsShow),
            _ => match Details::parse(tail) {
                Some(d) => return Ok(VerboseCommand::DetailsSet(d)),
                None => {
                    return Err(format!(
                        "unknown /verbose details value {tail:?} (use brief|full)"
                    ));
                }
            },
        },
        "density" => match tail {
            "" => return Ok(VerboseCommand::DensityShow),
            _ => match Density::parse(tail) {
                Some(d) => return Ok(VerboseCommand::DensitySet(d)),
                None => {
                    return Err(format!(
                        "unknown /verbose density value {tail:?} (use airy|compact)"
                    ));
                }
            },
        },
        "messaging" => match tail {
            "" => return Ok(VerboseCommand::MessagingShow),
            "on" => return Ok(VerboseCommand::MessagingSet(true)),
            "off" => return Ok(VerboseCommand::MessagingSet(false)),
            "status" => return Ok(VerboseCommand::MessagingShow),
            _ => {
                return Err(format!(
                    "unknown /verbose messaging value {tail:?} (use on|off|status)"
                ));
            }
        },
        _ => {}
    }
    if tail.is_empty() {
        if let Some(mode) = ToolProgress::parse(first) {
            return Ok(VerboseCommand::SetMode(mode));
        }
    }
    Err(usage.to_string())
}

/// Persist the state under `[tui]` in config.toml. Best-effort at the
/// call site: a failed save never blocks the in-session change, the
/// caller reports it.
pub fn save_verbose(
    data_dir: &std::path::Path,
    state: &VerboseState,
) -> Result<(), pantheon_api::error::PantheonError> {
    let mut cfg = crate::config::Config::load_for_save(data_dir)?;
    let mut tui = cfg.tui.unwrap_or_default();
    state.apply_to_tui(&mut tui);
    cfg.tui = Some(tui);
    cfg.save(data_dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cycle_walks_off_new_all_verbose_and_back() {
        let mut state = VerboseState {
            mode: ToolProgress::Off,
            ..VerboseState::default()
        };
        let mut seen = Vec::new();
        for _ in 0..5 {
            state.cycle();
            seen.push(state.mode);
        }
        assert_eq!(
            seen,
            vec![
                ToolProgress::New,
                ToolProgress::All,
                ToolProgress::Verbose,
                ToolProgress::Off,
                ToolProgress::New,
            ]
        );
    }

    #[test]
    fn focus_on_snaps_to_off_and_remembers_the_mode() {
        let mut state = VerboseState {
            mode: ToolProgress::Verbose,
            ..Default::default()
        };
        state.focus_on();
        assert!(state.focus);
        assert_eq!(state.mode, ToolProgress::Off);
        assert_eq!(state.previous_mode, ToolProgress::Verbose);
        // Repeating it must not overwrite the remembered mode with off.
        state.focus_on();
        assert_eq!(state.previous_mode, ToolProgress::Verbose);
    }

    #[test]
    fn focus_off_restores_the_remembered_mode() {
        let mut state = VerboseState {
            mode: ToolProgress::New,
            ..Default::default()
        };
        state.focus_on();
        state.focus_off();
        assert!(!state.focus);
        assert_eq!(state.mode, ToolProgress::New);
        // Off while already off leaves the mode alone.
        state.focus_off();
        assert_eq!(state.mode, ToolProgress::New);
    }

    #[test]
    fn recovery_line_only_when_focused_and_something_was_hidden() {
        let mut state = VerboseState::default();
        assert_eq!(state.recovery_line(7), None);
        state.focus_on();
        assert_eq!(state.recovery_line(0), None);
        assert_eq!(
            state.recovery_line(7).as_deref(),
            Some("⋯ 7 tool lines hidden · /verbose focus off to show")
        );
        assert_eq!(state.focus_badge(), Some("◉ focus"));
        state.focus_off();
        assert_eq!(state.focus_badge(), None);
    }

    #[test]
    fn tool_visibility_follows_the_mode() {
        let state = VerboseState {
            mode: ToolProgress::Off,
            ..Default::default()
        };
        assert!(!state.tool_visible(1, 1));
        let state = VerboseState {
            mode: ToolProgress::New,
            ..Default::default()
        };
        assert!(!state.tool_visible(1, 3));
        assert!(state.tool_visible(3, 3));
        let state = VerboseState {
            mode: ToolProgress::All,
            ..Default::default()
        };
        assert!(state.tool_visible(1, 3));
        assert!(!state.tool_expanded());
        let state = VerboseState {
            mode: ToolProgress::Verbose,
            ..Default::default()
        };
        assert!(state.tool_visible(2, 3));
        assert!(state.tool_expanded());
        let state = VerboseState {
            mode: ToolProgress::All,
            details: Details::Full,
            ..Default::default()
        };
        assert!(state.tool_expanded());
    }

    #[test]
    fn parse_accepts_modes_and_subcommands_and_rejects_junk() {
        assert_eq!(parse_verbose_command(""), Ok(VerboseCommand::Cycle));
        assert_eq!(
            parse_verbose_command("off"),
            Ok(VerboseCommand::SetMode(ToolProgress::Off))
        );
        assert_eq!(
            parse_verbose_command("verbose"),
            Ok(VerboseCommand::SetMode(ToolProgress::Verbose))
        );
        assert_eq!(
            parse_verbose_command("focus"),
            Ok(VerboseCommand::FocusStatus)
        );
        assert_eq!(
            parse_verbose_command("focus on"),
            Ok(VerboseCommand::FocusOn)
        );
        assert_eq!(
            parse_verbose_command("details full"),
            Ok(VerboseCommand::DetailsSet(Details::Full))
        );
        assert_eq!(
            parse_verbose_command("density compact"),
            Ok(VerboseCommand::DensitySet(Density::Compact))
        );
        assert_eq!(
            parse_verbose_command("messaging on"),
            Ok(VerboseCommand::MessagingSet(true))
        );
        assert!(parse_verbose_command("loud").is_err());
        assert!(parse_verbose_command("focus maybe").is_err());
        assert!(parse_verbose_command("details huge").is_err());
        assert!(parse_verbose_command("off extra").is_err());
    }

    #[test]
    fn tui_section_round_trips_and_bad_spellings_fall_back() {
        let mut state = VerboseState {
            mode: ToolProgress::New,
            details: Details::Full,
            density: Density::Compact,
            messaging_verbose: true,
            ..Default::default()
        };
        state.focus_on();
        let mut tui = pantheon_api::config::TuiSection::default();
        state.apply_to_tui(&mut tui);
        let back = VerboseState::from_tui(&tui);
        // The stored mode is the one focus displaced (new); loading it
        // replays the snap to off and remembers new for the restore.
        assert!(back.focus);
        assert_eq!(back.mode, ToolProgress::Off);
        assert_eq!(back.previous_mode, ToolProgress::New);
        assert_eq!(back.details, Details::Full);
        assert_eq!(back.density, Density::Compact);
        assert!(back.messaging_verbose);

        let bad = pantheon_api::config::TuiSection {
            tool_progress: Some("loud".to_string()),
            details: Some("huge".to_string()),
            ..Default::default()
        };
        let fallback = VerboseState::from_tui(&bad);
        assert_eq!(fallback.mode, ToolProgress::All);
        assert_eq!(fallback.details, Details::Brief);
    }
}
