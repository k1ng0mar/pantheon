//! Session loops (`/loop`): re-run a prompt on a fixed cadence, or as fast
//! as turns finish when no interval is given.
//!
//! A loop lives in the TUI state and dies with the session. Durable
//! recurrence across sessions stays `pantheon schedule`, which the gateway
//! tick drives; a loop has to fire inside a live TUI, so it is deliberately
//! not a scheduler job (a job would also fire from the gateway and run the
//! prompt twice). Duration parsing reuses the scheduler's
//! [`pantheon_scheduler::parse_duration`] first, then accepts fractions
//! (`1.5h`) and long spellings (`10min`, `2hours`) that the scheduler
//! rejects.
//!
//! `--until <condition>` is a text check on the finished run's reply: when
//! the condition appears in what the agent just said, the loop stops. It is
//! not a separate model call; a model judge is still open.

/// Default run cap for a loop: `[loops] max_ticks` when set, else this.
/// `--forever` removes the cap, `--times N` sets it per loop.
pub const DEFAULT_MAX_RUNS: u64 = 100;

/// One loop in this session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionLoop {
    pub id: u64,
    pub prompt: String,
    /// `None` = self-paced: run again as soon as the previous turn ends.
    pub interval_ms: Option<u64>,
    pub next_fire_ms: u64,
    pub runs: u64,
    /// `None` = no cap (`--forever`).
    pub max_runs: Option<u64>,
    pub paused: bool,
    pub until: Option<String>,
    /// Self-paced loop whose turn is still running: it fires again only
    /// after the turn completes.
    pub waiting_completion: bool,
}

impl SessionLoop {
    pub fn new(
        id: u64,
        prompt: String,
        interval_ms: Option<u64>,
        max_runs: Option<u64>,
        until: Option<String>,
        now_ms: u64,
        later: bool,
    ) -> Self {
        let next_fire_ms = match interval_ms {
            Some(every) if later => now_ms.saturating_add(every),
            Some(_) => now_ms,
            None => now_ms,
        };
        SessionLoop {
            id,
            prompt,
            interval_ms,
            next_fire_ms,
            runs: 0,
            max_runs,
            paused: false,
            until,
            waiting_completion: false,
        }
    }

    /// Due to fire now: not paused, not waiting on a turn, and the fire
    /// time has arrived.
    pub fn due(&self, now_ms: u64) -> bool {
        !self.paused && !self.waiting_completion && now_ms >= self.next_fire_ms
    }

    /// True once the run cap is reached.
    pub fn finished(&self) -> bool {
        self.max_runs.is_some_and(|cap| self.runs >= cap)
    }

    /// Advance after a fire. A fixed-cadence loop keeps its cadence from
    /// the previous fire time; if several fires were missed while a turn
    /// ran, only one is skipped and the next lands one interval out, so a
    /// slow turn never causes a burst of catch-up runs. A self-paced loop
    /// waits for the turn to complete before it may fire again.
    pub fn advance_after_fire(&mut self, now_ms: u64) {
        self.runs += 1;
        match self.interval_ms {
            Some(every) => {
                let next = self.next_fire_ms.saturating_add(every);
                self.next_fire_ms = if next <= now_ms {
                    now_ms.saturating_add(every)
                } else {
                    next
                };
            }
            None => {
                self.next_fire_ms = u64::MAX;
                self.waiting_completion = true;
            }
        }
    }

    /// A self-paced loop's turn ended: it may fire again at once.
    pub fn note_turn_complete(&mut self, now_ms: u64) {
        if self.waiting_completion {
            self.waiting_completion = false;
            self.next_fire_ms = now_ms;
        }
    }

    /// The `--until` check: the condition, case-insensitively, appears in
    /// the finished run's reply text.
    pub fn until_met(&self, reply_text: &str) -> bool {
        let Some(condition) = &self.until else {
            return false;
        };
        let needle = condition.to_lowercase();
        reply_text.to_lowercase().contains(&needle)
    }

    /// One status line for `/loop status`.
    pub fn describe(&self, now_ms: u64) -> String {
        let cadence = match self.interval_ms {
            Some(every) => format!("every {}", format_duration(every)),
            None => "self-paced".to_string(),
        };
        let cap = match self.max_runs {
            Some(n) => format!("{}/{}", self.runs, n),
            None => format!("{}/∞", self.runs),
        };
        let state = if self.paused {
            "paused"
        } else if self.waiting_completion {
            "running"
        } else {
            "active"
        };
        let wait = if self.paused || self.waiting_completion || self.interval_ms.is_none() {
            String::new()
        } else {
            let ms = self.next_fire_ms.saturating_sub(now_ms);
            format!(" (next in {})", format_duration(ms))
        };
        let until = self
            .until
            .as_ref()
            .map(|c| format!(" until {c:?}"))
            .unwrap_or_default();
        format!(
            "  loop-{} [{state}] {cadence} · runs {cap}{wait} · {}{until}",
            self.id,
            self.prompt.chars().take(60).collect::<String>()
        )
    }
}

/// Human duration for status lines: largest whole unit that fits.
pub fn format_duration(ms: u64) -> String {
    if ms == 0 {
        return "0s".to_string();
    }
    if ms.is_multiple_of(86_400_000) {
        return format!("{}d", ms / 86_400_000);
    }
    if ms.is_multiple_of(3_600_000) {
        return format!("{}h", ms / 3_600_000);
    }
    if ms.is_multiple_of(60_000) {
        return format!("{}m", ms / 60_000);
    }
    if ms.is_multiple_of(1000) {
        return format!("{}s", ms / 1000);
    }
    format!("{ms}ms")
}

/// Parse a duration the way `/loop` accepts it: the scheduler's spellings
/// (`30m`, `6h`, `1d`), fractions (`1.5h`), long units (`10min`,
/// `2hours`), and a bare number, which reads as minutes.
pub fn parse_loop_duration(s: &str) -> Result<u64, String> {
    let trimmed = s.trim();
    if let Ok(ms) = pantheon_scheduler::parse_duration(trimmed) {
        return Ok(ms);
    }
    let lower = trimmed.to_lowercase();
    let split = lower
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(lower.len());
    let (num, unit) = lower.split_at(split);
    if num.is_empty() {
        return Err(format!(
            "not a duration: {trimmed:?} (use 5m, 1.5h, 10min, 2hours, 1d)"
        ));
    }
    let unit = unit.trim();
    let per: f64 = match unit {
        "" | "m" | "min" | "mins" | "minute" | "minutes" => 60_000.0,
        "ms" | "millisecond" | "milliseconds" => 1.0,
        "s" | "sec" | "secs" | "second" | "seconds" => 1_000.0,
        "h" | "hr" | "hrs" | "hour" | "hours" => 3_600_000.0,
        "d" | "day" | "days" => 86_400_000.0,
        _ => {
            return Err(format!(
                "unknown unit in {trimmed:?} (use ms, s, m, h, d, or min, hours, days)"
            ));
        }
    };
    let n: f64 = num
        .parse()
        .map_err(|_| format!("not a number: {num} in {trimmed:?}"))?;
    if !n.is_finite() || n <= 0.0 {
        return Err(format!("duration must be greater than zero: {trimmed:?}"));
    }
    let ms = n * per;
    if !ms.is_finite() || ms > u64::MAX as f64 {
        return Err(format!("duration too large: {trimmed:?}"));
    }
    let ms = ms.round() as u64;
    if ms == 0 {
        return Err(format!("duration must be greater than zero: {trimmed:?}"));
    }
    Ok(ms)
}

/// What `/loop ...` asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoopCommand {
    Create {
        interval_ms: Option<u64>,
        prompt: String,
        max_runs: Option<u64>,
        later: bool,
        until: Option<String>,
    },
    Status,
    Pause(Option<u64>),
    Resume(Option<u64>),
    Stop(Option<u64>),
}

/// Parse the text after `/loop`. `default_max` is the `[loops] max_ticks`
/// cap (100 when unset).
pub fn parse_loop_command(rest: &str, default_max: u64) -> Result<LoopCommand, String> {
    let usage = "usage: /loop [interval] <prompt> [--times N] [--forever] [--later] [--until <condition>] | /loop status|pause|resume|stop|off [id]";
    let rest = rest.trim();
    if rest.is_empty() {
        return Err(usage.to_string());
    }
    let (first, tail) = match rest.split_once(char::is_whitespace) {
        Some((f, t)) => (f, t.trim()),
        None => (rest, ""),
    };
    match first {
        "status" if tail.is_empty() => return Ok(LoopCommand::Status),
        "pause" => return Ok(LoopCommand::Pause(parse_id(tail)?)),
        "resume" => return Ok(LoopCommand::Resume(parse_id(tail)?)),
        "stop" | "off" => return Ok(LoopCommand::Stop(parse_id(tail)?)),
        _ => {}
    }
    // Creation form: an optional interval, then the prompt, with flags
    // anywhere after it. `--until` takes the rest of the line as its
    // condition, so it must come last.
    let mut words: Vec<&str> = rest.split_whitespace().collect();
    let mut interval_ms = None;
    if let Some(first_word) = words.first() {
        if let Ok(ms) = parse_loop_duration(first_word) {
            interval_ms = Some(ms);
            words.remove(0);
        }
    }
    let mut prompt_words: Vec<&str> = Vec::new();
    let mut times: Option<u64> = None;
    let mut forever = false;
    let mut later = false;
    let mut until: Option<String> = None;
    let mut i = 0;
    while i < words.len() {
        let w = words[i];
        if w == "--forever" {
            forever = true;
            i += 1;
        } else if w == "--later" {
            later = true;
            i += 1;
        } else if w == "--times" || w.starts_with("--times=") {
            let value = if let Some(v) = w.strip_prefix("--times=") {
                v.to_string()
            } else {
                i += 1;
                words
                    .get(i)
                    .map(|s| s.to_string())
                    .ok_or_else(|| "--times needs a number".to_string())?
            };
            let n: u64 = value
                .parse()
                .map_err(|_| "--times needs a whole number".to_string())?;
            if n == 0 {
                return Err("--times must be greater than zero".to_string());
            }
            times = Some(n);
            i += 1;
        } else if w == "--until" || w.starts_with("--until=") {
            let condition = if let Some(v) = w.strip_prefix("--until=") {
                v.to_string()
            } else {
                words[i + 1..].join(" ")
            };
            if condition.trim().is_empty() {
                return Err("--until needs a condition".to_string());
            }
            until = Some(condition.trim().to_string());
            break;
        } else if w.starts_with("--") {
            return Err(format!("unknown /loop flag {w} ({usage})"));
        } else {
            prompt_words.push(w);
            i += 1;
        }
    }
    if forever && times.is_some() {
        return Err("--forever and --times N conflict: pick one".to_string());
    }
    let prompt = prompt_words.join(" ");
    if prompt.is_empty() {
        return Err(usage.to_string());
    }
    if prompt == "/loop" || prompt.starts_with("/loop ") {
        return Err("/loop cannot loop itself".to_string());
    }
    if interval_ms.is_none() && prompt.starts_with('/') {
        return Err("a slash command loop needs an interval (e.g. /loop 10m /status)".to_string());
    }
    let max_runs = if forever {
        None
    } else {
        Some(times.unwrap_or(default_max))
    };
    Ok(LoopCommand::Create {
        interval_ms,
        prompt,
        max_runs,
        later,
        until,
    })
}

fn parse_id(tail: &str) -> Result<Option<u64>, String> {
    let tail = tail.trim();
    if tail.is_empty() {
        return Ok(None);
    }
    let digits = tail.strip_prefix("loop-").unwrap_or(tail);
    digits
        .parse::<u64>()
        .map(Some)
        .map_err(|_| format!("not a loop id: {tail:?} (use /loop status, then /loop stop <id>)"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_accept_scheduler_spellings_fractions_and_long_units() {
        assert_eq!(parse_loop_duration("5m").unwrap(), 300_000);
        assert_eq!(parse_loop_duration("30s").unwrap(), 30_000);
        assert_eq!(parse_loop_duration("1d").unwrap(), 86_400_000);
        assert_eq!(parse_loop_duration("1.5h").unwrap(), 5_400_000);
        assert_eq!(parse_loop_duration("10min").unwrap(), 600_000);
        assert_eq!(parse_loop_duration("2hours").unwrap(), 7_200_000);
        assert_eq!(parse_loop_duration("90min").unwrap(), 5_400_000);
        assert_eq!(parse_loop_duration("1day").unwrap(), 86_400_000);
        assert_eq!(parse_loop_duration("500ms").unwrap(), 500);
        assert_eq!(parse_loop_duration("5").unwrap(), 300_000);
    }

    #[test]
    fn durations_reject_zero_unknown_and_blank() {
        assert!(parse_loop_duration("0m").is_err());
        assert!(parse_loop_duration("0").is_err());
        assert!(parse_loop_duration("5x").is_err());
        assert!(parse_loop_duration("").is_err());
        assert!(parse_loop_duration("hour").is_err());
    }

    #[test]
    fn create_parses_interval_prompt_and_flags() {
        let cmd = parse_loop_command("10m check the deploy --later --forever", 100).unwrap();
        assert_eq!(
            cmd,
            LoopCommand::Create {
                interval_ms: Some(600_000),
                prompt: "check the deploy".to_string(),
                max_runs: None,
                later: true,
                until: None,
            }
        );
        let cmd = parse_loop_command("check the deploy --times 3", 100).unwrap();
        assert_eq!(
            cmd,
            LoopCommand::Create {
                interval_ms: None,
                prompt: "check the deploy".to_string(),
                max_runs: Some(3),
                later: false,
                until: None,
            }
        );
        // No interval: self-paced, default cap.
        let cmd = parse_loop_command("poll the inbox", 100).unwrap();
        assert_eq!(
            cmd,
            LoopCommand::Create {
                interval_ms: None,
                prompt: "poll the inbox".to_string(),
                max_runs: Some(100),
                later: false,
                until: None,
            }
        );
    }

    #[test]
    fn until_takes_the_rest_of_the_line() {
        let cmd = parse_loop_command("5m check the deploy --until deploy is green", 100).unwrap();
        assert_eq!(
            cmd,
            LoopCommand::Create {
                interval_ms: Some(300_000),
                prompt: "check the deploy".to_string(),
                max_runs: Some(100),
                later: false,
                until: Some("deploy is green".to_string()),
            }
        );
    }

    #[test]
    fn subcommands_parse_and_bad_forms_fail() {
        assert_eq!(
            parse_loop_command("status", 100).unwrap(),
            LoopCommand::Status
        );
        assert_eq!(
            parse_loop_command("pause 2", 100).unwrap(),
            LoopCommand::Pause(Some(2))
        );
        assert_eq!(
            parse_loop_command("stop", 100).unwrap(),
            LoopCommand::Stop(None)
        );
        assert_eq!(
            parse_loop_command("off loop-1", 100).unwrap(),
            LoopCommand::Stop(Some(1))
        );
        assert!(parse_loop_command("", 100).is_err());
        assert!(parse_loop_command("/loop check", 100).is_err());
        assert!(parse_loop_command("5m --forever --times 2 x", 100).is_err());
        assert!(parse_loop_command("5m --bogus x", 100).is_err());
        assert!(parse_loop_command("5m --times 0 x", 100).is_err());
    }

    #[test]
    fn fixed_cadence_advances_from_the_previous_fire_not_from_now() {
        let mut l = SessionLoop::new(
            1,
            "x".into(),
            Some(600_000),
            Some(100),
            None,
            1_000_000,
            false,
        );
        l.advance_after_fire(1_000_000);
        assert_eq!(l.next_fire_ms, 1_600_000);
        assert_eq!(l.runs, 1);
        // A turn that ran 25 minutes late: one fire skipped, next lands
        // one interval out, not a burst of catch-up runs.
        l.next_fire_ms = 1_600_000;
        l.advance_after_fire(1_600_000 + 25 * 60_000);
        assert_eq!(l.next_fire_ms, 1_600_000 + 25 * 60_000 + 600_000);
    }

    #[test]
    fn self_paced_loop_waits_for_the_turn_then_fires_again() {
        let mut l = SessionLoop::new(1, "x".into(), None, Some(100), None, 1_000, false);
        assert!(l.due(1_000));
        l.advance_after_fire(1_000);
        assert!(!l.due(2_000));
        assert!(l.waiting_completion);
        l.note_turn_complete(2_000);
        assert!(l.due(2_000));
    }

    #[test]
    fn cap_and_until_checks() {
        let mut l = SessionLoop::new(1, "x".into(), None, Some(2), Some("done".into()), 0, false);
        assert!(!l.finished());
        l.runs = 2;
        assert!(l.finished());
        assert!(l.until_met("All DONE here"));
        assert!(!l.until_met("still working"));
    }

    #[test]
    fn later_holds_the_first_run_one_interval() {
        let l = SessionLoop::new(
            1,
            "x".into(),
            Some(600_000),
            Some(100),
            None,
            1_000_000,
            true,
        );
        assert_eq!(l.next_fire_ms, 1_600_000);
        assert!(!l.due(1_000_000));
        let l = SessionLoop::new(
            1,
            "x".into(),
            Some(600_000),
            Some(100),
            None,
            1_000_000,
            false,
        );
        assert!(l.due(1_000_000));
    }
}
