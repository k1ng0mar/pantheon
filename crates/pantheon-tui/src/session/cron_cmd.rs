//! `/cron`: manage scheduled jobs through the same store `pantheon
//! schedule` uses (`schedule.json` under the data dir). No second
//! scheduler: list, add, edit, pause, resume, run and remove all read
//! and write that one store, and `/schedule` stays the read-only list
//! view of the same jobs.
//!
//! The store operations take the data dir, so the module tests run
//! them against a scratch dir instead of the operator's real store.

use pantheon_scheduler::{
    after_manual_run, load_jobs, parse_duration, update_jobs, Job, ScheduleKind, ScheduledJob,
    TemplateStore,
};
use std::path::Path;

/// Split a command line into tokens, honoring single and double quotes.
/// Quotes are stripped; a backslash escapes the next character inside
/// double quotes. Unmatched quotes swallow the rest of the line rather
/// than failing: the parse errors downstream name the real problem.
pub fn split_quoted(s: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\'' if !in_double => in_single = !in_single,
            '"' if !in_single => in_double = !in_double,
            '\\' if in_double => match chars.next() {
                Some(n) => cur.push(n),
                None => cur.push('\\'),
            },
            c if c.is_whitespace() && !in_single && !in_double => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// What `/cron ...` asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CronCommand {
    List,
    Add {
        task: String,
        kind: ScheduleKind,
        agent: Option<String>,
        deliver: Option<String>,
    },
    Edit {
        id: String,
        task: Option<String>,
        kind: Option<ScheduleKind>,
        agent: Option<String>,
        deliver: Option<String>,
    },
    Pause(String),
    Resume(String),
    Run(String),
    Remove(String),
}

const USAGE: &str = "usage: /cron [list] | /cron add <task> --every 30m|--cron '0 9 * * *'|--at <time> [--agent <name>] [--deliver <target>] | /cron edit <id> [--task <text>] [--every ...|--cron ...|--at ...] | /cron pause|resume|run|remove <id>";

/// Parse the text after `/cron`.
pub fn parse_cron_command(rest: &str) -> Result<CronCommand, String> {
    let tokens = split_quoted(rest);
    let Some(verb) = tokens.first().map(String::as_str) else {
        return Ok(CronCommand::List);
    };
    match verb {
        "list" => {
            if tokens.len() > 1 {
                return Err(USAGE.to_string());
            }
            Ok(CronCommand::List)
        }
        "add" | "create" => parse_add(&tokens[1..]),
        "edit" => parse_edit(&tokens[1..]),
        "pause" | "resume" | "run" | "remove" | "cancel" => {
            let Some(id) = tokens.get(1) else {
                return Err(format!("usage: /cron {verb} <id>"));
            };
            if tokens.len() > 2 {
                return Err(format!("usage: /cron {verb} <id>"));
            }
            let id = id.to_string();
            Ok(match verb {
                "pause" => CronCommand::Pause(id),
                "resume" => CronCommand::Resume(id),
                "run" => CronCommand::Run(id),
                _ => CronCommand::Remove(id),
            })
        }
        _ => Err(USAGE.to_string()),
    }
}

/// One schedule flag's value, plus the remaining task words.
struct ScheduleFlags {
    every: Option<String>,
    cron: Option<String>,
    at: Option<String>,
    agent: Option<String>,
    deliver: Option<String>,
    task_words: Vec<String>,
}

/// Pull `--every`/`--cron`/`--at`/`--agent`/`--deliver` out of the
/// tokens; everything else is task text, in order.
fn scan_flags(tokens: &[String]) -> Result<ScheduleFlags, String> {
    let mut flags = ScheduleFlags {
        every: None,
        cron: None,
        at: None,
        agent: None,
        deliver: None,
        task_words: Vec::new(),
    };
    let mut i = 0;
    while i < tokens.len() {
        let tok = &tokens[i];
        let name = match tok.as_str() {
            "--every" | "--cron" | "--at" | "--agent" | "--deliver" => tok.as_str(),
            t if t.starts_with("--") => return Err(format!("unknown flag '{t}' ({USAGE})")),
            _ => {
                flags.task_words.push(tok.clone());
                i += 1;
                continue;
            }
        };
        let value = tokens.get(i + 1).filter(|v| !v.starts_with("--")).cloned();
        let Some(value) = value else {
            return Err(format!("{name} needs a value ({USAGE})"));
        };
        match name {
            "--every" => flags.every = Some(value),
            "--cron" => flags.cron = Some(value),
            "--at" => flags.at = Some(value),
            "--agent" => flags.agent = Some(value),
            "--deliver" => flags.deliver = Some(value),
            _ => unreachable!(),
        }
        i += 2;
    }
    Ok(flags)
}

/// Build the schedule kind: cron wins over interval wins over one-shot,
/// the same precedence `pantheon schedule` uses. One of the three is
/// required: a job with no schedule could never fire.
fn kind_from_flags(flags: &ScheduleFlags) -> Result<ScheduleKind, String> {
    if let Some(expr) = &flags.cron {
        Ok(ScheduleKind::Cron { expr: expr.clone() })
    } else if let Some(dur) = &flags.every {
        parse_duration(dur)
            .map(|ms| ScheduleKind::Interval { every_ms: ms })
            .map_err(|e| format!("bad --every: {e}"))
    } else if let Some(at) = &flags.at {
        parse_at(at)
            .map(|at_ms| ScheduleKind::OneShot { at_ms })
            .map_err(|e| format!("bad --at: {e}"))
    } else {
        Err("need --every <duration>, --cron <expr>, or --at <time>".to_string())
    }
}

/// Parse `--at <time>` the way the CLI does: epoch millis, an RFC3339
/// datetime, or a relative offset (`+30m`, `+2h`, `+1d`).
pub fn parse_at(s: &str) -> Result<i64, String> {
    let s = s.trim();
    if let Ok(ms) = s.parse::<i64>() {
        return Ok(ms);
    }
    if let Some(rest) = s.strip_prefix('+') {
        let delta = parse_duration(rest).map_err(|_| {
            format!(
                "expected epoch millis, an RFC3339 datetime, or +<duration> (e.g. +30m), got {s:?}"
            )
        })?;
        return Ok(pantheon_api::logging::now_ms().saturating_add(delta as i64));
    }
    s.parse::<jiff::Timestamp>()
        .map(|ts| ts.as_millisecond())
        .map_err(|_| {
            format!(
                "expected epoch millis, an RFC3339 datetime, or +<duration> (e.g. +30m), got {s:?}"
            )
        })
}

fn parse_add(tokens: &[String]) -> Result<CronCommand, String> {
    let flags = scan_flags(tokens)?;
    let task = flags.task_words.join(" ");
    if task.trim().is_empty() {
        return Err(
            "need a task: /cron add <task> --every 30m|--cron '0 9 * * *'|--at <time>".to_string(),
        );
    }
    let kind = kind_from_flags(&flags)?;
    Ok(CronCommand::Add {
        task,
        kind,
        agent: flags.agent,
        deliver: flags.deliver,
    })
}

fn parse_edit(tokens: &[String]) -> Result<CronCommand, String> {
    let Some(id) = tokens.first().cloned() else {
        return Err(
            "usage: /cron edit <id> [--task <text>] [--every ...|--cron ...|--at ...]".to_string(),
        );
    };
    // `--task` eats the words up to the next flag; the other flags take
    // one value each, as in `scan_flags`.
    let mut task: Option<String> = None;
    let mut rest: Vec<String> = Vec::new();
    let mut i = 1;
    while i < tokens.len() {
        if tokens[i] == "--task" {
            let mut words: Vec<String> = Vec::new();
            i += 1;
            while i < tokens.len() && !tokens[i].starts_with("--") {
                words.push(tokens[i].clone());
                i += 1;
            }
            if words.is_empty() {
                return Err("--task needs text".to_string());
            }
            task = Some(words.join(" "));
        } else {
            rest.push(tokens[i].clone());
            i += 1;
        }
    }
    let flags = scan_flags(&rest)?;
    if !flags.task_words.is_empty() {
        return Err(format!(
            "unexpected text '{}' (task changes go after --task)",
            flags.task_words.join(" ")
        ));
    }
    let has_schedule = flags.cron.is_some() || flags.every.is_some() || flags.at.is_some();
    let kind = if has_schedule {
        Some(kind_from_flags(&flags)?)
    } else {
        None
    };
    if task.is_none() && kind.is_none() && flags.agent.is_none() && flags.deliver.is_none() {
        return Err(
            "/cron edit changes nothing: pass --task, --every, --cron, --at, --agent, or --deliver"
                .to_string(),
        );
    }
    Ok(CronCommand::Edit {
        id,
        task,
        kind,
        agent: flags.agent,
        deliver: flags.deliver,
    })
}

/// Every stored job, or an empty vec when no schedule file exists.
pub fn list_jobs(data_dir: &Path) -> Vec<ScheduledJob> {
    load_jobs(data_dir).unwrap_or_default()
}

/// One stored job by id.
pub fn find_job(data_dir: &Path, id: &str) -> Option<ScheduledJob> {
    list_jobs(data_dir).into_iter().find(|j| j.job.id == id)
}

/// Add a job to the store. The id is minted the way the CLI mints it.
/// The cron expression is validated before anything is stored, so a
/// broken expression fails here instead of becoming a job that never
/// fires.
pub fn add_job(
    data_dir: &Path,
    task: &str,
    kind: ScheduleKind,
    agent: &str,
    deliver: Option<&str>,
) -> Result<String, String> {
    let job_id = format!("job_{}", pantheon_runtime::new_run_id());
    let mut job = Job::new(&job_id, kind, agent);
    job.task = task.to_string();
    job.deliver = deliver.map(str::to_string);
    job.validate()
        .map_err(|e| format!("invalid --cron expression: {e}"))?;
    if let Some(d) = deliver {
        pantheon_gateway::schedule_delivery::Deliver::parse(d)
            .map_err(|e| format!("bad --deliver: {e}"))?;
    }
    let stored = ScheduledJob {
        job,
        last_run: None,
    };
    update_jobs(data_dir, |jobs| {
        jobs.push(stored);
        Ok(())
    })?;
    Ok(job_id)
}

/// Apply an edit. Returns false when no job has that id.
pub fn edit_job(
    data_dir: &Path,
    id: &str,
    task: Option<&str>,
    kind: Option<ScheduleKind>,
    agent: Option<&str>,
    deliver: Option<&str>,
) -> Result<bool, String> {
    if let Some(kind) = &kind {
        let probe = Job::new("probe", kind.clone(), "probe");
        probe
            .validate()
            .map_err(|e| format!("invalid --cron expression: {e}"))?;
    }
    if let Some(d) = deliver {
        pantheon_gateway::schedule_delivery::Deliver::parse(d)
            .map_err(|e| format!("bad --deliver: {e}"))?;
    }
    update_jobs(data_dir, |jobs| {
        let Some(pos) = jobs.iter().position(|j| j.job.id == id) else {
            return Ok(false);
        };
        if let Some(t) = task {
            jobs[pos].job.task = t.to_string();
        }
        if let Some(k) = kind {
            jobs[pos].job.kind = k;
        }
        if let Some(a) = agent {
            jobs[pos].job.agent = a.to_string();
        }
        if let Some(d) = deliver {
            jobs[pos].job.deliver = Some(d.to_string());
        }
        Ok(true)
    })
}

/// Pause or resume one job. Returns false when no job has that id.
pub fn set_paused(data_dir: &Path, id: &str, paused: bool) -> Result<bool, String> {
    update_jobs(data_dir, |jobs| {
        let Some(pos) = jobs.iter().position(|j| j.job.id == id) else {
            return Ok(false);
        };
        jobs[pos].job.paused = paused;
        Ok(true)
    })
}

/// Remove one job. Returns false when no job has that id.
pub fn remove_job(data_dir: &Path, id: &str) -> Result<bool, String> {
    update_jobs(data_dir, |jobs| {
        let before = jobs.len();
        jobs.retain(|j| j.job.id != id);
        Ok(jobs.len() != before)
    })
}

/// Record a manual run: one-shot jobs are removed, recurring jobs keep
/// their row with `last_run` refreshed. Returns true when the job was a
/// one-shot and is now gone, false when it stays. Errors when no job
/// has that id.
pub fn record_manual_run(data_dir: &Path, id: &str, now_ms: i64) -> Result<bool, String> {
    let was_oneshot = find_job(data_dir, id)
        .map(|j| matches!(j.job.kind, ScheduleKind::OneShot { .. }))
        .unwrap_or(false);
    if !was_oneshot && find_job(data_dir, id).is_none() {
        return Err(format!("no scheduled job {id}"));
    }
    update_jobs(data_dir, |jobs| {
        after_manual_run(jobs, id, now_ms);
        Ok(())
    })?;
    Ok(was_oneshot)
}

/// The template store for re-rendering a job's task at run time.
pub fn template_store(data_dir: &Path) -> TemplateStore {
    TemplateStore::open(data_dir)
}

/// A duration in millis as `30m`, `2h`, `1d`, or raw millis when it
/// does not divide cleanly.
pub fn format_duration_ms(ms: u64) -> String {
    if ms > 0 && ms.is_multiple_of(86_400_000) {
        format!("{}d", ms / 86_400_000)
    } else if ms.is_multiple_of(3_600_000) {
        format!("{}h", ms / 3_600_000)
    } else if ms.is_multiple_of(60_000) {
        format!("{}m", ms / 60_000)
    } else if ms.is_multiple_of(1_000) {
        format!("{}s", ms / 1_000)
    } else {
        format!("{ms}ms")
    }
}

/// A schedule kind as the operator typed it.
pub fn format_kind(kind: &ScheduleKind) -> String {
    match kind {
        ScheduleKind::Cron { expr } => format!("cron {expr}"),
        ScheduleKind::Interval { every_ms } => format!("every {}", format_duration_ms(*every_ms)),
        ScheduleKind::OneShot { at_ms } => format!("once at {}", format_time_ms(*at_ms)),
    }
}

/// Epoch millis as `YYYY-MM-DD HH:MM` in local time.
pub fn format_time_ms(ms: i64) -> String {
    match jiff::Timestamp::from_millisecond(ms) {
        Ok(ts) => ts.strftime("%Y-%m-%d %H:%M").to_string(),
        Err(_) => ms.to_string(),
    }
}

/// The job list as status lines, with the next fire when the scheduler
/// can say it.
pub fn render_jobs(jobs: &[ScheduledJob]) -> Vec<String> {
    if jobs.is_empty() {
        return vec![
            "no scheduled jobs".to_string(),
            "create with: /cron add <task> --every 30m".to_string(),
        ];
    }
    let now = pantheon_api::logging::now_ms();
    let mut out = vec![format!("{} scheduled job(s):", jobs.len())];
    for stored in jobs {
        let job = &stored.job;
        let status = if job.paused { "paused" } else { "active" };
        let next = job
            .next_fire_ms(now, stored.last_run)
            .map(|ms| format!(" next: {}", format_time_ms(ms)))
            .unwrap_or_default();
        let last = match stored.last_run {
            Some(ms) => format!(" last: {}", format_time_ms(ms)),
            None => " last: never".to_string(),
        };
        out.push(format!(
            "  {} [{}] {} | {}{}{}",
            job.id,
            status,
            format_kind(&job.kind),
            job.task.chars().take(60).collect::<String>(),
            next,
            last
        ));
    }
    out.push(
        "manage with: /cron pause|resume|run|remove <id> · edit with: /cron edit <id> --task <text> --every ...".into(),
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("pantheon-cron-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn split_quoted_honors_quotes() {
        assert_eq!(
            split_quoted("add \"do the thing\" --every 30m"),
            vec!["add", "do the thing", "--every", "30m"]
        );
        assert_eq!(
            split_quoted("add 'cron job' --cron '0 9 * * *'"),
            vec!["add", "cron job", "--cron", "0 9 * * *"]
        );
        assert_eq!(split_quoted("list"), vec!["list"]);
    }

    #[test]
    fn parse_accepts_list_add_edit_and_verbs() {
        assert_eq!(parse_cron_command(""), Ok(CronCommand::List));
        assert_eq!(parse_cron_command("list"), Ok(CronCommand::List));
        assert_eq!(
            parse_cron_command("add check mail --every 30m"),
            Ok(CronCommand::Add {
                task: "check mail".to_string(),
                kind: ScheduleKind::Interval {
                    every_ms: 1_800_000
                },
                agent: None,
                deliver: None,
            })
        );
        assert_eq!(
            parse_cron_command("add \"nightly digest\" --cron '0 9 * * *' --agent atlas"),
            Ok(CronCommand::Add {
                task: "nightly digest".to_string(),
                kind: ScheduleKind::Cron {
                    expr: "0 9 * * *".to_string(),
                },
                agent: Some("atlas".to_string()),
                deliver: None,
            })
        );
        assert_eq!(
            parse_cron_command("edit job_1 --task new text --every 1h"),
            Ok(CronCommand::Edit {
                id: "job_1".to_string(),
                task: Some("new text".to_string()),
                kind: Some(ScheduleKind::Interval {
                    every_ms: 3_600_000
                }),
                agent: None,
                deliver: None,
            })
        );
        assert_eq!(
            parse_cron_command("pause job_1"),
            Ok(CronCommand::Pause("job_1".to_string()))
        );
        assert_eq!(
            parse_cron_command("cancel job_1"),
            Ok(CronCommand::Remove("job_1".to_string()))
        );
    }

    #[test]
    fn parse_refuses_missing_schedule_and_unknown_verbs() {
        assert!(parse_cron_command("add just words").is_err());
        assert!(parse_cron_command("frobnicate").is_err());
        assert!(parse_cron_command("pause").is_err());
        assert!(parse_cron_command("edit job_1").is_err());
        assert!(parse_cron_command("add x --bogus 1").is_err());
    }

    #[test]
    fn parse_at_accepts_epoch_relative_and_rfc3339() {
        assert_eq!(parse_at("1790845200000"), Ok(1_790_845_200_000));
        let rel = parse_at("+30m").unwrap();
        assert!(rel > pantheon_api::logging::now_ms());
        assert_eq!(parse_at("2026-10-01T09:00:00+01:00"), Ok(1_790_841_600_000));
        assert!(parse_at("soon").is_err());
    }

    #[test]
    fn store_round_trips_add_edit_pause_run_remove() {
        let dir = scratch("roundtrip");
        let id = add_job(
            &dir,
            "check mail",
            ScheduleKind::Interval {
                every_ms: 1_800_000,
            },
            "atlas",
            None,
        )
        .unwrap();
        assert_eq!(list_jobs(&dir).len(), 1);
        assert!(edit_job(&dir, &id, Some("check inbox"), None, None, None).unwrap());
        assert_eq!(find_job(&dir, &id).unwrap().job.task, "check inbox");
        assert!(set_paused(&dir, &id, true).unwrap());
        assert!(find_job(&dir, &id).unwrap().job.paused);
        assert!(set_paused(&dir, &id, false).unwrap());
        assert!(!record_manual_run(&dir, &id, 1_000).unwrap());
        assert_eq!(find_job(&dir, &id).unwrap().last_run, Some(1_000));
        assert!(remove_job(&dir, &id).unwrap());
        assert!(list_jobs(&dir).is_empty());
        assert!(!remove_job(&dir, &id).unwrap());
        assert!(!edit_job(&dir, &id, Some("x"), None, None, None).unwrap());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn manual_run_removes_a_one_shot() {
        let dir = scratch("oneshot");
        let id = add_job(
            &dir,
            "once",
            ScheduleKind::OneShot { at_ms: 1_000 },
            "atlas",
            None,
        )
        .unwrap();
        assert!(record_manual_run(&dir, &id, 2_000).unwrap());
        assert!(find_job(&dir, &id).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn add_rejects_a_broken_cron_expression() {
        let dir = scratch("badcron");
        let err = add_job(
            &dir,
            "x",
            ScheduleKind::Cron {
                expr: "not a cron".to_string(),
            },
            "atlas",
            None,
        )
        .unwrap_err();
        assert!(err.contains("invalid --cron"), "{err}");
        assert!(list_jobs(&dir).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn render_lists_jobs_with_kind_and_status() {
        let dir = scratch("render");
        let id = add_job(
            &dir,
            "check mail",
            ScheduleKind::Interval {
                every_ms: 1_800_000,
            },
            "atlas",
            None,
        )
        .unwrap();
        let lines = render_jobs(&list_jobs(&dir));
        assert!(lines[0].contains("1 scheduled job"), "{lines:?}");
        assert!(
            lines
                .iter()
                .any(|l| l.contains(&id) && l.contains("every 30m")),
            "{lines:?}"
        );
        assert!(render_jobs(&[])[0].contains("no scheduled jobs"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
