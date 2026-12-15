//! Shared review surface for the nightly write-approval gate.
//!
//! The gate is the pending queue at `<data_dir>/nightly/nightly-pending.json`:
//! the nightly pass proposes memory lessons and skill/persona drafts and
//! parks them there; nothing is applied until a human grants it
//! (`pantheon_nightly::decide`). `/skills` reviews the skill entries,
//! `/memory` the memory lessons. Both commands reuse these helpers so the
//! two review surfaces can never disagree about what is pending.
//!
//! There is no `memory.write_approval` switch anywhere in the tree: the
//! gate is propose-only by design and has no off switch. `approval off`
//! says so plainly instead of inventing one; `/nightly off` stops new
//! proposals from being made.

use pantheon_nightly::Proposal;
use std::path::Path;

/// Pending proposals of one kind (`"skill"` or `"lesson"`), oldest first
/// as stored. A torn queue file loads as empty with a warning on stderr
/// (the queue writer's own behavior), so a bad file never blocks review.
pub fn pending_of_kind(data_dir: &Path, kind: &str) -> Result<Vec<Proposal>, String> {
    let all = pantheon_nightly::load_pending(data_dir)?;
    Ok(all.into_iter().filter(|p| p.kind_name() == kind).collect())
}

/// Resolve one pending proposal by id, within one kind.
pub fn pending_by_id(data_dir: &Path, kind: &str, id: &str) -> Result<Proposal, String> {
    let found = pending_of_kind(data_dir, kind)?
        .into_iter()
        .find(|p| p.id == id);
    found.ok_or_else(|| format!("no pending {kind} proposal '{id}'"))
}

/// One-line summary per pending proposal: id, title, and the first line
/// of the body. A wall of full bodies is unreadable; the `diff` verb
/// shows one in full. `command` is the slash command that reviews them
/// (`skills` or `memory`).
pub fn render_pending(proposals: &[Proposal], kind_label: &str, command: &str) -> Vec<String> {
    let mut out = Vec::new();
    if proposals.is_empty() {
        out.push(format!("no pending {kind_label} proposals"));
        return out;
    }
    out.push(format!(
        "{} pending {kind_label} proposal(s):",
        proposals.len()
    ));
    for p in proposals {
        let first = p.body.lines().next().unwrap_or("").trim();
        let first = if first.chars().count() > 100 {
            format!("{}...", first.chars().take(97).collect::<String>())
        } else {
            first.to_string()
        };
        out.push(format!("  {} - {}", p.id, p.title));
        if !first.is_empty() {
            out.push(format!("      {first}"));
        }
    }
    out.push(format!(
        "review one with: /{command} diff <id> - grant with approve, drop with reject",
    ));
    out
}

/// The full proposal: title, body, and what it was learned from.
pub fn render_diff(p: &Proposal) -> Vec<String> {
    let mut out = vec![format!("{} ({})", p.title, p.id)];
    if !p.body.trim().is_empty() {
        for line in p.body.lines() {
            out.push(line.to_string());
        }
    }
    if !p.provenance_runs.is_empty() {
        out.push(format!(
            "learned from runs: {}",
            p.provenance_runs.join(", ")
        ));
    }
    if !p.eval_tags.is_empty() {
        out.push(format!("evals passed: {}", p.eval_tags.join(", ")));
    }
    out
}

/// Apply a human decision. Returns whether the id was found.
pub fn decide_proposal(data_dir: &Path, id: &str, approve: bool) -> Result<bool, String> {
    crate::nightly_cli::decide(data_dir, id, approve)
}

/// Lines for `/skills approval` / `/memory approval`: the gate state.
/// `on` confirms the gate is on (it always is). `off` is refused
/// honestly: there is no switch that lets skill or memory writes skip
/// human review, so the command will not pretend to flip one.
pub fn approval_lines(kind_label: &str, pending: usize, want: &str) -> Vec<String> {
    match want {
        "on" => vec![format!(
            "the {kind_label} write-approval gate is on ({pending} pending) - proposals queue for a human grant and nothing applies itself",
        )],
        "off" => vec![
            format!("the {kind_label} write-approval gate cannot be turned off: skill and memory writes always need a human grant"),
            "to stop new proposals being made, run /nightly off".into(),
        ],
        _ => vec![
            format!(
                "the {kind_label} write-approval gate is on ({pending} pending) - proposals queue at <data_dir>/nightly/nightly-pending.json"
            ),
            "approval on confirms it; there is no off switch".into(),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pantheon_api::nightly::{ProposalKind, ProposalStatus};

    fn lesson(id: &str) -> Proposal {
        Proposal {
            id: id.to_string(),
            kind: ProposalKind::MemoryLesson {
                key: "k".to_string(),
            },
            title: "A lesson".to_string(),
            body: "remember to do the thing\nsecond line".to_string(),
            provenance_runs: vec!["run-1".to_string()],
            provenance_turns: Vec::new(),
            eval_tags: Vec::new(),
            status: ProposalStatus::Proposed,
        }
    }

    fn skill(id: &str) -> Proposal {
        Proposal {
            id: id.to_string(),
            kind: ProposalKind::Skill {
                name: "lint".to_string(),
                update: false,
            },
            title: "A skill".to_string(),
            body: "skill body".to_string(),
            provenance_runs: Vec::new(),
            provenance_turns: Vec::new(),
            eval_tags: vec!["eval-a".to_string()],
            status: ProposalStatus::Proposed,
        }
    }

    #[test]
    fn render_pending_lists_ids_and_first_lines() {
        let lines = render_pending(
            &[lesson("nly_lesson_1"), skill("nly_skill_1")],
            "lesson",
            "memory",
        );
        let joined = lines.join("\n");
        assert!(joined.contains("2 pending lesson"), "{joined}");
        assert!(joined.contains("nly_lesson_1"), "{joined}");
        assert!(joined.contains("remember to do the thing"), "{joined}");
        assert!(joined.contains("/memory diff <id>"), "{joined}");
        assert!(
            render_pending(&[], "lesson", "memory")[0].contains("no pending"),
            "{:?}",
            render_pending(&[], "lesson", "memory")
        );
    }

    #[test]
    fn render_diff_shows_body_provenance_and_evals() {
        let lines = render_diff(&skill("nly_skill_1"));
        let joined = lines.join("\n");
        assert!(joined.contains("skill body"), "{joined}");
        assert!(joined.contains("eval-a"), "{joined}");
    }

    #[test]
    fn approval_off_refuses_instead_of_faking_a_switch() {
        let lines = approval_lines("skill", 0, "off");
        let joined = lines.join("\n");
        assert!(joined.contains("cannot be turned off"), "{joined}");
        assert!(joined.contains("/nightly off"), "{joined}");
    }

    #[test]
    fn pending_by_id_misses_cleanly() {
        let dd = std::env::temp_dir().join("pantheon-approval-missing");
        let err = pending_by_id(&dd, "skill", "nly_nope").expect_err("must miss");
        assert!(err.contains("no pending skill proposal"), "{err}");
    }
}
