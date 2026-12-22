//! Skill evals: score a skill against its own `evals/evals.json`.
//!
//! This is the missing half of the nightly gate. A skill proposal already runs
//! `validate_with_fix_loop`: the full eval tag set is immutable, a rejected
//! draft goes back through the repair slot, and nothing is queued without a
//! `ValidationBinding`. What it could not do was *measure a skill* - every eval
//! target it knew was a `pantheon-eval` test of the code, never of the
//! document.
//!
//! SkillOpt's loop, in this repo's terms: the trainable artifact is the
//! SKILL.md, a rollout is the agent answering one of the skill's own prompts in
//! a sandbox, and the strict-improvement rule is the gate's own - a revision
//! ships only when it does not regress. The deployed artifact is the document,
//! so nothing here runs at use time.
//!
//! Fail-closed throughout: a skill with no evals, no judge slot, a rollout that
//! times out, or a judge that answers garbage all reject the proposal. "Could
//! not measure" is never a pass, for the same reason an empty tag set is never
//! a `Pass`.

use crate::heal_group::gate::{EvalOutcome, EvalRunner, SubprocessEvalRunner};
use crate::NightlyLlm;
use pantheon_api::model::AuxiliaryModel;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Tag prefix for a skill eval: `skill:<name>`.
pub const SKILL_EVAL_PREFIX: &str = "skill:";

/// A judge score at or above this counts as a pass. A skill answers prose, so
/// the judge is the only oracle, and the gate is looking for a regression
/// rather than grading style: a strict mark would reject a rewrite that is
/// merely different.
pub const DEFAULT_PASS_MARK: f64 = 0.7;

/// The tag a skill proposal carries for its own eval file.
pub fn skill_eval_tag(name: &str) -> String {
    format!("{SKILL_EVAL_PREFIX}{name}")
}

/// The skill a tag names, when it is a skill tag.
pub fn skill_of_tag(tag: &str) -> Option<&str> {
    tag.strip_prefix(SKILL_EVAL_PREFIX)
        .map(str::trim)
        .filter(|n| !n.is_empty())
}

/// A single safe path segment: letters, digits, `-`, `_`. Skill names reach
/// the filesystem, so `../x` must never resolve.
fn safe_segment(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// One eval declared by a skill: a prompt and what a good answer does.
#[derive(Debug, Clone, PartialEq, serde::Deserialize)]
pub struct SkillEval {
    pub id: u64,
    pub prompt: String,
    /// Prose description of the expected answer. Empty one rejects the
    /// proposal: there is nothing to score against.
    #[serde(default)]
    pub expected_output: String,
    /// Support files the eval expects to exist. Kept so a future eval can
    /// materialize them; the runner copies the skill dir as it is.
    #[serde(default)]
    pub files: Vec<String>,
}

/// A skill's `evals/evals.json`.
#[derive(Debug, Clone, PartialEq, serde::Deserialize)]
pub struct SkillEvals {
    #[serde(default)]
    pub skill_name: String,
    #[serde(default)]
    pub evals: Vec<SkillEval>,
}

/// Parse the eval document. A malformed file is an error, never an empty set
/// that would pass vacuously.
pub fn parse_evals(raw: &str) -> Result<SkillEvals, String> {
    serde_json::from_str(raw).map_err(|e| format!("evals.json: {e}"))
}

/// `<data_dir>/skills/<name>/evals/evals.json`, or `None` for a name that is
/// not a single safe segment.
pub fn evals_path(data_dir: &Path, name: &str) -> Option<PathBuf> {
    if !safe_segment(name) {
        return None;
    }
    Some(
        data_dir
            .join("skills")
            .join(name)
            .join("evals")
            .join("evals.json"),
    )
}

/// Read one skill's eval file.
pub fn load_evals(data_dir: &Path, name: &str) -> Result<SkillEvals, String> {
    let path = evals_path(data_dir, name)
        .ok_or_else(|| format!("skill name {name:?} is not a safe path segment"))?;
    let raw = std::fs::read_to_string(&path).map_err(|e| {
        format!(
            "skill '{name}' has no evals to gate on ({}: {e})",
            path.display()
        )
    })?;
    parse_evals(&raw)
}

/// The target's verdict from its per-eval scores: every one must clear the
/// mark. Pure, so the pass/fail rule is testable without a model.
pub fn verdict(scores: &[(u64, f64)], mark: f64) -> Result<(), String> {
    let low: Vec<String> = scores
        .iter()
        .filter(|(_, score)| *score < mark)
        .map(|(id, score)| format!("#{id} {score:.2}"))
        .collect();
    if low.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "{} of {} eval(s) below {mark:.2}: {}",
            low.len(),
            scores.len(),
            low.join(", ")
        ))
    }
}

/// A sandbox data dir holding only the skill under test, so a rollout answers
/// from the document instead of from the operator's data dir.
struct Sandbox {
    dir: PathBuf,
}

impl Sandbox {
    fn seed(data_dir: &Path, name: &str) -> Result<Self, String> {
        if !safe_segment(name) {
            return Err(format!("skill name {name:?} is not a safe path segment"));
        }
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        // Private 0700 dir created with create_new (DirBuilder::create fails on
        // an existing path), so a pre-planted dir/symlink in shared /tmp is
        // never reused.
        let mut dir = None;
        let mut last_err = None;
        for attempt in 0..8u32 {
            let candidate = std::env::temp_dir().join(format!(
                "pantheon-skill-eval-{name}-{}-{nanos}-{attempt}",
                std::process::id()
            ));
            let mut b = std::fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt as _;
                b.mode(0o700);
            }
            match b.create(&candidate) {
                Ok(()) => {
                    dir = Some(candidate);
                    break;
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    last_err = Some(e);
                    continue;
                }
                Err(e) => return Err(format!("create skill eval sandbox: {e}")),
            }
        }
        let dir = dir.ok_or_else(|| {
            format!(
                "create skill eval sandbox: {}",
                last_err
                    .map(|e| e.to_string())
                    .unwrap_or_else(|| "no unique name".to_string())
            )
        })?;
        let dest = dir.join("skills").join(name);
        if let Err(e) = copy_tree(&data_dir.join("skills").join(name), &dest) {
            let _ = std::fs::remove_dir_all(&dir);
            return Err(format!("seed {name}: {e}"));
        }
        Ok(Self { dir })
    }

    fn path(&self) -> &Path {
        &self.dir
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Copy regular files and directories. Symlinks are skipped rather than
/// followed: a skill is data, and a link could point outside the sandbox.
fn copy_tree(src: &Path, dest: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dest)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let target = dest.join(entry.file_name());
        if kind.is_symlink() {
            continue;
        }
        if kind.is_dir() {
            copy_tree(&entry.path(), &target)?;
        } else if kind.is_file() {
            std::fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

/// What one rollout produced.
enum Rollout {
    Output(String),
    Timeout,
    Failed(String),
}

/// Scores a skill's own evals: `skill:<name>` runs each declared prompt
/// through a real agent turn in a sandbox and judges the answer against
/// `expected_output`.
pub struct SkillEvalRunner<'a> {
    pub data_dir: PathBuf,
    /// The agent binary a rollout drives. Empty rejects every target instead
    /// of spawning something arbitrary.
    pub bin: String,
    /// The judge slot. `None` fails closed: an unscored skill eval would let
    /// any edit through.
    pub judge: Option<(&'a dyn NightlyLlm, &'a AuxiliaryModel)>,
    pub pass_mark: f64,
}

impl<'a> SkillEvalRunner<'a> {
    pub fn new(
        data_dir: &Path,
        bin: &str,
        judge: Option<(&'a dyn NightlyLlm, &'a AuxiliaryModel)>,
    ) -> Self {
        Self {
            data_dir: data_dir.to_path_buf(),
            bin: bin.to_string(),
            judge,
            pass_mark: DEFAULT_PASS_MARK,
        }
    }

    /// One headless turn on the skill's prompt, bounded by `timeout`.
    fn rollout(&self, sandbox: &Path, prompt: &str, timeout: Duration) -> Rollout {
        if self.bin.trim().is_empty() {
            return Rollout::Failed("no agent binary for a skill rollout".to_string());
        }
        let mut child = match std::process::Command::new(&self.bin)
            .args(["run", "--say", prompt, "--output-format", "plain"])
            .env("PANTHEON_DATA_DIR", sandbox)
            .env("PANTHEON_SKILLS_DIR", sandbox.join("skills"))
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
        {
            Ok(c) => c,
            Err(e) => return Rollout::Failed(format!("spawn {}: {e}", self.bin)),
        };
        // Drain stdout on a reader thread from spawn: a rollout answer larger
        // than the pipe buffer (~64 KiB) would otherwise block the child in
        // write while we poll `try_wait`, and the deadline would misreport a
        // valid answer as a timeout.
        let (tx, rx) = std::sync::mpsc::channel();
        if let Some(mut out) = child.stdout.take() {
            std::thread::spawn(move || {
                use std::io::Read as _;
                let mut buf = Vec::new();
                let _ = out.read_to_end(&mut buf);
                let _ = tx.send(buf);
            });
        }
        let deadline = Instant::now() + timeout;
        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    let _ = child.wait();
                    let out = rx
                        .recv_timeout(Duration::from_secs(2))
                        .unwrap_or_default();
                    let out = String::from_utf8_lossy(&out).to_string();
                    return if status.success() {
                        Rollout::Output(out)
                    } else {
                        Rollout::Failed(format!(
                            "agent exited {} on this eval",
                            status.code().unwrap_or(-1)
                        ))
                    };
                }
                Ok(None) => {
                    if Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        return Rollout::Timeout;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
                Err(e) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Rollout::Failed(format!("wait on agent: {e}"));
                }
            }
        }
    }

    /// Judge the answer against the eval's expected behaviour, 0.0 to 1.0.
    fn score(&self, expected: &str, output: &str) -> Result<f64, String> {
        let Some((llm, model)) = self.judge else {
            return Err(
                "skill evals need the judge auxiliary slot (`pantheon model --auxiliary judge`)"
                    .to_string(),
            );
        };
        if expected.trim().is_empty() {
            return Err("eval has no expected_output to score against".to_string());
        }
        // The judge prompt goes through the same call the replay judge uses,
        // so a skill eval costs exactly one auxiliary call per eval.
        let draft = crate::Proposal {
            id: "skill-eval".to_string(),
            kind: crate::ProposalKind::MemoryLesson {
                key: "judge".to_string(),
            },
            title: "skill eval".to_string(),
            body: format!(
                "Score the answer 0.0 to 1.0 for how well it does what was expected.\n\nExpected:\n{expected}\n\nAnswer:\n{output}\n\nReply with only the number, no other text."
            ),
            provenance_runs: Vec::new(),
            provenance_turns: Vec::new(),
            eval_tags: Vec::new(),
            status: crate::ProposalStatus::Proposed,
        };
        let raw = llm.refine_proposal(model, &draft)?;
        let score: f64 = raw
            .trim()
            .parse()
            .map_err(|_| format!("judge returned a non-numeric score: {raw:?}"))?;
        if !score.is_finite() {
            return Err("judge returned a non-finite score".to_string());
        }
        Ok(score.clamp(0.0, 1.0))
    }
}

impl EvalRunner for SkillEvalRunner<'_> {
    fn run_eval(&self, target: &str, timeout: Duration) -> EvalOutcome {
        let Some(name) = skill_of_tag(target) else {
            return EvalOutcome::Error(format!(
                "'{target}' is not a {SKILL_EVAL_PREFIX}<name> target"
            ));
        };
        let evals = match load_evals(&self.data_dir, name) {
            Ok(e) => e,
            Err(e) => return EvalOutcome::Error(e),
        };
        if evals.evals.is_empty() {
            return EvalOutcome::Error(format!("skill '{name}' declares no evals"));
        }
        let sandbox = match Sandbox::seed(&self.data_dir, name) {
            Ok(s) => s,
            Err(e) => return EvalOutcome::Error(e),
        };
        let mut scores: Vec<(u64, f64)> = Vec::with_capacity(evals.evals.len());
        for eval in &evals.evals {
            let output = match self.rollout(sandbox.path(), &eval.prompt, timeout) {
                Rollout::Output(o) => o,
                Rollout::Timeout => return EvalOutcome::Timeout,
                Rollout::Failed(e) => return EvalOutcome::Error(e),
            };
            match self.score(&eval.expected_output, &output) {
                Ok(score) => scores.push((eval.id, score)),
                Err(e) => return EvalOutcome::Error(e),
            }
        }
        match verdict(&scores, self.pass_mark) {
            Ok(()) => EvalOutcome::Pass,
            Err(e) => EvalOutcome::Fail(e),
        }
    }
}

/// Routes a tag to the runner that can measure it: `skill:<name>` runs the
/// skill's own evals, every other tag is a `pantheon-eval` test.
///
/// One eval-runner slot, two oracles - a host builds this instead of choosing
/// between them, so a skill proposal's tags reach the scorer that understands
/// them and a code target keeps the cargo runner.
pub struct RoutedEvalRunner<'a> {
    pub skill: SkillEvalRunner<'a>,
    pub other: SubprocessEvalRunner,
}

impl EvalRunner for RoutedEvalRunner<'_> {
    fn run_eval(&self, target: &str, timeout: Duration) -> EvalOutcome {
        if skill_of_tag(target).is_some() {
            self.skill.run_eval(target, timeout)
        } else {
            self.other.run_eval(target, timeout)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tags_round_trip_and_refuse_an_empty_name() {
        assert_eq!(skill_eval_tag("anatomy"), "skill:anatomy");
        assert_eq!(skill_of_tag("skill:anatomy"), Some("anatomy"));
        assert_eq!(skill_of_tag("tools_skills"), None);
        assert_eq!(skill_of_tag("skill:"), None);
        assert_eq!(skill_of_tag("skill:  "), None);
    }

    #[test]
    fn eval_path_refuses_a_name_that_could_escape() {
        let dir = Path::new("/data");
        assert!(evals_path(dir, "../etc").is_none());
        assert!(evals_path(dir, "a/b").is_none());
        assert!(evals_path(dir, "").is_none());
        assert_eq!(
            evals_path(dir, "anatomy").expect("safe name"),
            dir.join("skills")
                .join("anatomy")
                .join("evals")
                .join("evals.json")
        );
    }

    #[test]
    fn a_skill_eval_file_parses_and_garbage_does_not() {
        let raw = r#"{
          "skill_name": "anatomy",
          "evals": [{
            "id": 1,
            "prompt": "make an isometric figure",
            "expected_output": "one standalone HTML file",
            "files": []
          }]
        }"#;
        let parsed = parse_evals(raw).expect("valid document");
        assert_eq!(parsed.skill_name, "anatomy");
        assert_eq!(parsed.evals.len(), 1);
        assert_eq!(parsed.evals[0].id, 1);
        assert!(parse_evals("{ not json").is_err());
    }

    #[test]
    fn one_low_score_rejects_the_target() {
        assert!(verdict(&[(1, 0.9), (2, 0.7)], 0.7).is_ok());
        assert!(verdict(&[], 0.7).is_ok(), "nothing scored is not a failure");
        let err = verdict(&[(1, 0.9), (2, 0.4)], 0.7).unwrap_err();
        assert!(err.contains("#2"), "unexpected: {err}");
        assert!(err.contains("1 of 2"), "unexpected: {err}");
    }

    #[test]
    fn seeding_copies_the_skill_and_skips_nothing_else() {
        let data = tempfile::tempdir().unwrap();
        let skill = data.path().join("skills").join("anatomy");
        std::fs::create_dir_all(skill.join("evals")).unwrap();
        std::fs::write(skill.join("SKILL.md"), "---\nname: anatomy\n---\n").unwrap();
        std::fs::write(skill.join("evals").join("evals.json"), "{\"evals\":[]}").unwrap();

        let sandbox = Sandbox::seed(data.path(), "anatomy").expect("seed");
        let seeded = sandbox.path().join("skills").join("anatomy");
        assert!(seeded.join("SKILL.md").exists());
        assert!(seeded.join("evals").join("evals.json").exists());
        // The operator's data dir is not copied: a rollout must not read it.
        assert!(!sandbox.path().join("config.toml").exists());
    }

    #[test]
    fn a_missing_judge_fails_closed() {
        let runner = SkillEvalRunner::new(Path::new("/data"), "pantheon", None);
        let err = runner.score("expected", "answer").unwrap_err();
        assert!(err.contains("judge"), "unexpected: {err}");
    }
}
