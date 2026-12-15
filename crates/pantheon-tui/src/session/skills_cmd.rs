//! `/skills`: search, install, inspect, or manage skills, plus the review
//! surface for the skill write-approval gate.
//!
//! Bare `/skills` still opens the panel, and any text that is not a known
//! verb still filters it (including `lint`), so the old panel behavior is
//! untouched. The verbs run in the transcript:
//!
//! * `list [terms]` / `search <terms>` - skills matching the terms
//! * `info <name>` - one skill: origin, path, description, disabled state
//! * `install <slug> [--owner <owner>]` - import from the ClawHub registry
//! * `install --url <url>` - import one SKILL.md from a URL
//! * `on <name>` / `off <name>` - enable or disable a skill (durable,
//!   `<data_dir>/skills/disabled.json`; the session resets so the
//!   toolset rebuilds without it)
//! * `pending` / `diff <id>` / `approve <id>` / `reject <id>` - the
//!   nightly write-approval gate (see `approval_cmd`)
//! * `approval [on|off]` - the gate state; it has no off switch

use pantheon_exec::skills::Skill;
use std::collections::HashSet;

/// What `/skills ...` asked for. `Panel` is the old behavior: open the
/// panel, filtered by the text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkillsCommand {
    Panel,
    List(Vec<String>),
    Search(Vec<String>),
    Info(String),
    InstallSlug { slug: String, owner: Option<String> },
    InstallUrl(String),
    On(String),
    Off(String),
    Pending,
    Diff(String),
    Approve(String),
    Reject(String),
    Approval(Option<String>),
}

/// Verbs `/skills` understands; anything else is a panel filter.
pub const SKILLS_VERBS: &[&str] = &[
    "list", "search", "info", "install", "on", "off", "pending", "diff", "approve", "reject",
    "approval",
];

/// Parse the text after `/skills`.
pub fn parse_skills_command(rest: &str) -> Result<SkillsCommand, String> {
    let usage = "usage: /skills [filter] | list [terms] | search <terms> | info <name> | install <slug> [--owner <owner>] | install --url <url> | on|off <name> | pending | diff <id> | approve|reject <id> | approval [on|off]";
    let rest = rest.trim();
    if rest.is_empty() {
        return Ok(SkillsCommand::Panel);
    }
    let (first, tail) = match rest.split_once(char::is_whitespace) {
        Some((f, t)) => (f, t.trim()),
        None => (rest, ""),
    };
    if !SKILLS_VERBS.contains(&first) {
        return Ok(SkillsCommand::Panel);
    }
    let terms: Vec<String> = tail.split_whitespace().map(str::to_string).collect();
    match first {
        "list" => Ok(SkillsCommand::List(terms)),
        "search" => {
            if terms.is_empty() {
                return Err("usage: /skills search <terms>".to_string());
            }
            Ok(SkillsCommand::Search(terms))
        }
        "info" => match terms.first() {
            Some(n) => Ok(SkillsCommand::Info(n.clone())),
            None => Err("usage: /skills info <name>".to_string()),
        },
        "install" => parse_install(tail),
        "on" => match terms.first() {
            Some(n) => Ok(SkillsCommand::On(n.clone())),
            None => Err("usage: /skills on <name>".to_string()),
        },
        "off" => match terms.first() {
            Some(n) => Ok(SkillsCommand::Off(n.clone())),
            None => Err("usage: /skills off <name>".to_string()),
        },
        "pending" if tail.is_empty() => Ok(SkillsCommand::Pending),
        "diff" => match terms.first() {
            Some(id) => Ok(SkillsCommand::Diff(id.clone())),
            None => Err("usage: /skills diff <id>".to_string()),
        },
        "approve" => match terms.first() {
            Some(id) => Ok(SkillsCommand::Approve(id.clone())),
            None => Err("usage: /skills approve <id>".to_string()),
        },
        "reject" => match terms.first() {
            Some(id) => Ok(SkillsCommand::Reject(id.clone())),
            None => Err("usage: /skills reject <id>".to_string()),
        },
        "approval" => match tail {
            "" => Ok(SkillsCommand::Approval(None)),
            "on" | "off" | "status" => Ok(SkillsCommand::Approval(Some(tail.to_string()))),
            _ => Err("usage: /skills approval [on|off|status]".to_string()),
        },
        _ => Err(usage.to_string()),
    }
}

fn parse_install(tail: &str) -> Result<SkillsCommand, String> {
    let usage = "usage: /skills install <slug> [--owner <owner>] | /skills install --url <url>";
    if let Some(url) = flag_value(tail, "--url") {
        if url.is_empty() {
            return Err(usage.to_string());
        }
        return Ok(SkillsCommand::InstallUrl(url));
    }
    let parts: Vec<&str> = tail.split_whitespace().collect();
    if parts.is_empty() || parts[0].starts_with("--") {
        return Err(usage.to_string());
    }
    let owner = flag_value(tail, "--owner");
    Ok(SkillsCommand::InstallSlug {
        slug: parts[0].to_string(),
        owner,
    })
}

/// `--flag value` out of a free tail. `None` when the flag is absent.
fn flag_value(tail: &str, flag: &str) -> Option<String> {
    let parts: Vec<&str> = tail.split_whitespace().collect();
    parts
        .iter()
        .position(|p| *p == flag)
        .and_then(|i| parts.get(i + 1))
        .map(|s| s.to_string())
}

/// Skills whose name, description, or origin mention every term.
pub fn filter_skills<'a>(skills: &'a [Skill], terms: &[String]) -> Vec<&'a Skill> {
    let lows: Vec<String> = terms.iter().map(|t| t.to_lowercase()).collect();
    skills
        .iter()
        .filter(|s| {
            let hay =
                format!("{} {} {}", s.meta.name, s.meta.description, s.meta.origin).to_lowercase();
            lows.iter().all(|t| hay.contains(t.as_str()))
        })
        .collect()
}

/// Render a skill list: name, origin, disabled mark, short description.
pub fn render_skill_list(skills: &[&Skill], disabled: &HashSet<String>) -> Vec<String> {
    let mut out = Vec::new();
    if skills.is_empty() {
        out.push("no skills match".to_string());
        return out;
    }
    out.push(format!("{} skill(s):", skills.len()));
    for s in skills {
        let off = if disabled.contains(&s.meta.name) {
            " (disabled)"
        } else {
            ""
        };
        let desc = s.meta.description.lines().next().unwrap_or("").trim();
        if desc.is_empty() {
            out.push(format!("  {} [{}]{off}", s.meta.name, s.meta.origin));
        } else {
            out.push(format!(
                "  {} [{}]{off} - {desc}",
                s.meta.name, s.meta.origin
            ));
        }
    }
    out
}

/// Render one skill in full.
pub fn render_skill_info(skill: &Skill, disabled: bool) -> Vec<String> {
    let mut out = vec![
        format!("{} [{}]", skill.meta.name, skill.meta.origin),
        format!("path: {}", skill.path.display()),
    ];
    if !skill.meta.description.trim().is_empty() {
        out.push(format!("description: {}", skill.meta.description.trim()));
    }
    if !skill.meta.exec.is_empty() {
        let names: Vec<&str> = skill.meta.exec.iter().map(|e| e.name.as_str()).collect();
        out.push(format!("executables: {}", names.join(", ")));
    }
    if !skill.meta.dependencies.is_empty() {
        out.push(format!(
            "depends on: {}",
            skill.meta.dependencies.join(", ")
        ));
    }
    out.push(format!(
        "state: {}",
        if disabled { "disabled" } else { "enabled" }
    ));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use pantheon_exec::skills::{Skill, SkillMeta};
    use std::path::PathBuf;

    fn skill(name: &str, desc: &str, origin: &str) -> Skill {
        Skill {
            meta: SkillMeta {
                name: name.to_string(),
                description: desc.to_string(),
                origin: origin.to_string(),
                exec: Vec::new(),
                dependencies: Vec::new(),
            },
            path: PathBuf::from(format!("/skills/{name}/SKILL.md")),
            dir: PathBuf::from(format!("/skills/{name}")),
        }
    }

    #[test]
    fn parse_routes_verbs_and_keeps_panel_for_filters() {
        assert_eq!(parse_skills_command(""), Ok(SkillsCommand::Panel));
        assert_eq!(parse_skills_command("lint"), Ok(SkillsCommand::Panel));
        assert_eq!(parse_skills_command("foo"), Ok(SkillsCommand::Panel));
        assert_eq!(
            parse_skills_command("list"),
            Ok(SkillsCommand::List(Vec::new()))
        );
        assert_eq!(
            parse_skills_command("search lint"),
            Ok(SkillsCommand::Search(vec!["lint".to_string()]))
        );
        assert!(parse_skills_command("search").is_err());
        assert_eq!(
            parse_skills_command("info my-skill"),
            Ok(SkillsCommand::Info("my-skill".to_string()))
        );
        assert!(parse_skills_command("info").is_err());
        assert_eq!(
            parse_skills_command("install my-slug --owner alice"),
            Ok(SkillsCommand::InstallSlug {
                slug: "my-slug".to_string(),
                owner: Some("alice".to_string()),
            })
        );
        assert_eq!(
            parse_skills_command("install --url https://example.com/s.md"),
            Ok(SkillsCommand::InstallUrl(
                "https://example.com/s.md".to_string()
            ))
        );
        assert!(parse_skills_command("install").is_err());
        assert_eq!(
            parse_skills_command("on my-skill"),
            Ok(SkillsCommand::On("my-skill".to_string()))
        );
        assert_eq!(parse_skills_command("pending"), Ok(SkillsCommand::Pending));
        assert_eq!(
            parse_skills_command("diff nly_skill_1"),
            Ok(SkillsCommand::Diff("nly_skill_1".to_string()))
        );
        assert_eq!(
            parse_skills_command("approval"),
            Ok(SkillsCommand::Approval(None))
        );
        assert_eq!(
            parse_skills_command("approval off"),
            Ok(SkillsCommand::Approval(Some("off".to_string())))
        );
        assert!(parse_skills_command("approval maybe").is_err());
    }

    #[test]
    fn filter_matches_name_description_and_origin() {
        let skills = vec![
            skill("lint", "finds vague skills", "bundled"),
            skill("deploy", "ships the app", "user"),
        ];
        assert_eq!(filter_skills(&skills, &["lint".to_string()]).len(), 1);
        assert_eq!(filter_skills(&skills, &["bundled".to_string()]).len(), 1);
        assert_eq!(filter_skills(&skills, &["skill".to_string()]).len(), 1);
        assert!(filter_skills(&skills, &["nope".to_string()]).is_empty());
        assert_eq!(filter_skills(&skills, &[]).len(), 2);
    }

    #[test]
    fn render_list_marks_disabled_skills() {
        let skills = [skill("lint", "finds vague skills", "bundled")];
        let refs: Vec<&Skill> = skills.iter().collect();
        let disabled: HashSet<String> = ["lint".to_string()].into_iter().collect();
        let lines = render_skill_list(&refs, &disabled);
        assert!(
            lines
                .iter()
                .any(|l| l.contains("lint") && l.contains("(disabled)")),
            "{lines:?}"
        );
        assert!(render_skill_list(&[], &HashSet::new())[0].contains("no skills match"));
    }
}
