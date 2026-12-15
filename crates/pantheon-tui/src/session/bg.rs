//! background tasks (`/btw`): fire-and-forget turns that run beside the main
//! session without interrupting it.
//!
//! lifecycle: queued → running → done | failed. the TUI owns the task list;
//! each task runs its turn on a worker thread against its own run id with its
//! own cancel token, so double-Esc on the main turn never touches a background
//! task and vice versa. completion arrives as `TuiEvent::BgDone` and lands in
//! the transcript as a labeled `BlockKind::BgResult` block.

use std::sync::{atomic::AtomicBool, Arc};

/// max background tasks alive (queued + running) at once
pub const MAX_BG_TASKS: usize = 4;

/// wall-clock milliseconds since the Unix epoch, as `u64`.
///
/// `crate::session::bg::now_ms` is read by the activity renderer. just a
/// widening wrapper over `pantheon_api::logging::now_ms` to keep that signature.
pub fn now_ms() -> u64 {
    pantheon_api::logging::now_ms() as u64
}

/// max chars of the prompt shown in labels and lists
pub const LABEL_CHARS: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BgStatus {
    Queued,
    Running,
    Done,
    Failed,
}

impl BgStatus {
    pub fn is_active(self) -> bool {
        matches!(self, BgStatus::Queued | BgStatus::Running)
    }

    pub fn word(self) -> &'static str {
        match self {
            BgStatus::Queued => "queued",
            BgStatus::Running => "running",
            BgStatus::Done => "done",
            BgStatus::Failed => "failed",
        }
    }
}

#[derive(Debug, Clone)]
pub struct BgTask {
    pub id: u64,
    pub label: String,
    pub status: BgStatus,
    pub run_id: String,
    pub parent_run_id: String,
    pub started_ms: u64,
    pub finished_ms: Option<u64>,
    pub output: Option<String>,
    /// own cancel token: the main turn's double-Esc writes the session token,
    /// never this one
    pub cancel: Arc<AtomicBool>,
    /// tool calls captured from this task's own run id, for the sidebar
    /// activity timeline. bounded, see [`MAX_BG_STEPS`]
    pub steps: Vec<super::activity::BgStep>,
}

/// max captured tool steps per background task (timeline display cap)
pub const MAX_BG_STEPS: usize = 12;

/// short, secret-free label for lists and result blocks: first line of the
/// prompt through the log redactor, capped at `LABEL_CHARS`
pub fn task_label(prompt: &str) -> String {
    let first = prompt.lines().next().unwrap_or("").trim();
    let redacted = pantheon_api::logging::redact(first);
    let mut label: String = redacted.chars().take(LABEL_CHARS - 3).collect();
    if redacted.chars().count() > LABEL_CHARS {
        label.push_str("...");
    }
    if label.is_empty() {
        label.push_str("(empty prompt)");
    }
    label
}

impl BgTask {
    pub fn new(id: u64, prompt: &str, run_id: String, parent_run_id: String) -> Self {
        BgTask {
            id,
            label: task_label(prompt),
            status: BgStatus::Queued,
            run_id,
            parent_run_id,
            started_ms: now_ms(),
            finished_ms: None,
            output: None,
            cancel: Arc::new(AtomicBool::new(false)),
            steps: Vec::new(),
        }
    }

    pub fn mark_running(&mut self) {
        if self.status == BgStatus::Queued {
            self.status = BgStatus::Running;
        }
    }

    pub fn finish(&mut self, output: String) {
        self.status = BgStatus::Done;
        self.finished_ms = Some(now_ms());
        self.output = Some(output);
    }

    pub fn fail(&mut self, err: String) {
        self.status = BgStatus::Failed;
        self.finished_ms = Some(now_ms());
        self.output = Some(err);
    }

    pub fn elapsed_ms(&self) -> u64 {
        self.finished_ms
            .unwrap_or_else(now_ms)
            .saturating_sub(self.started_ms)
    }
}

/// how many tasks are still alive (queued or running)
pub fn active_count(tasks: &[BgTask]) -> usize {
    tasks.iter().filter(|t| t.status.is_active()).count()
}

/// true when another background task may start
pub fn can_spawn(tasks: &[BgTask]) -> bool {
    active_count(tasks) < MAX_BG_TASKS
}

/// first line of a result, capped - for notification summaries
pub fn summary_line(output: &str) -> String {
    output
        .lines()
        .next()
        .unwrap_or("")
        .trim()
        .chars()
        .take(120)
        .collect()
}

/// spinner frame for the status bar, driven by wall-clock millis. pure in the
/// clock value so tests can pin it
pub fn spinner_frame(now_ms: u64) -> char {
    const FRAMES: [char; 10] = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];
    FRAMES[(now_ms as usize / 200) % FRAMES.len()]
}

/// status-bar segment, e.g. `"bg 2 ⠋"`; `None` when nothing is alive, so the
/// bar stays quiet for operators who never use `/btw`
pub fn status_segment(tasks: &[BgTask]) -> Option<String> {
    let n = active_count(tasks);
    if n == 0 {
        None
    } else {
        Some(format!(
            "bg {n} {}",
            if crate::logo::reduced_motion() {
                '⠋'
            } else {
                spinner_frame(now_ms())
            }
        ))
    }
}

/// header line for the transcript result block
pub fn result_header(task: &BgTask) -> String {
    match task.status {
        BgStatus::Done => format!("◈ background result bg-{} · \"{}\"", task.id, task.label),
        BgStatus::Failed => format!(
            "× background task bg-{} failed · \"{}\"",
            task.id, task.label
        ),
        _ => format!("● background task bg-{} · \"{}\"", task.id, task.label),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn task(id: u64, status: BgStatus) -> BgTask {
        let mut t = BgTask::new(id, "check the deploy", format!("run-{id}"), "parent".into());
        t.status = status;
        t
    }

    #[test]
    fn label_is_the_first_line_capped_and_never_empty() {
        assert_eq!(
            task_label("check the deploy\nsecond line"),
            "check the deploy"
        );
        assert_eq!(task_label(""), "(empty prompt)");
        let long = "x".repeat(200);
        let label = task_label(&long);
        assert!(label.ends_with("..."), "{label}");
        assert_eq!(label.chars().count(), LABEL_CHARS);
    }

    #[test]
    fn spawn_cap_is_four_active_tasks() {
        let mut tasks: Vec<BgTask> = (0..4).map(|i| task(i, BgStatus::Running)).collect();
        assert_eq!(active_count(&tasks), 4);
        assert!(!can_spawn(&tasks));
        tasks[0].finish("done".into());
        assert_eq!(active_count(&tasks), 3);
        assert!(can_spawn(&tasks));
        tasks.push(task(9, BgStatus::Queued));
        assert_eq!(active_count(&tasks), 4);
        assert!(!can_spawn(&tasks));
    }

    #[test]
    fn finish_and_fail_settle_the_task_and_its_output() {
        let mut t = task(1, BgStatus::Running);
        assert!(t.status.is_active());
        t.finish("all green".into());
        assert_eq!(t.status, BgStatus::Done);
        assert_eq!(t.output.as_deref(), Some("all green"));
        assert!(!t.status.is_active());
        let mut f = task(2, BgStatus::Running);
        f.fail("boom".into());
        assert_eq!(f.status, BgStatus::Failed);
        assert_eq!(
            result_header(&f),
            "× background task bg-2 failed · \"check the deploy\""
        );
        assert!(result_header(&t).starts_with("◈ background result bg-1"));
    }

    #[test]
    fn status_segment_is_quiet_with_nothing_alive() {
        assert_eq!(status_segment(&[]), None);
        let tasks = vec![task(1, BgStatus::Done)];
        assert_eq!(status_segment(&tasks), None);
        let tasks = vec![task(1, BgStatus::Running)];
        let seg = status_segment(&tasks).expect("segment");
        assert!(seg.starts_with("bg 1 "), "{seg}");
    }

    #[test]
    fn summary_is_the_first_line_capped() {
        assert_eq!(summary_line("first\nsecond"), "first");
        assert_eq!(summary_line(""), "");
        assert_eq!(summary_line(&"y".repeat(200)).chars().count(), 120);
    }

    #[test]
    fn spinner_cycles_frames() {
        assert_eq!(spinner_frame(0), '⠋');
        assert_eq!(spinner_frame(200), '⠙');
        assert_eq!(spinner_frame(2000), '⠋');
    }
}
