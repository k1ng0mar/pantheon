//! `/History`: the learning journey timeline.
//!
//! One numbered list over what this install has learned, in the order it
//! was learned: installed skills first (the reusable lessons, by name),
//! then the agent-layer memory records for this session's namespace (the
//! remembered facts, in write order). No new store: skills come from the
//! same discovery the sessions already load, memories from the same
//! backend the memory tools write to. Deleting or editing an entry acts
//! on that record where it lives: a skill's SKILL.md on disk, a memory
//! row in the backend. Bundled skills refuse deletion; a memory edit
//! rewrites the value under the same key, so provenance stays attached
//! to the row instead of forking a second one.
//!
//! The lowercase `/history` stays the silent alias for the `/sessions`
//! picker. `/History` with a capital H is this command.

use std::path::PathBuf;

/// One row of the timeline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryEntry {
    /// 1-based position in the list, the `<id>` delete/edit take.
    pub id: usize,
    pub kind: HistoryKind,
    /// Skill name, or memory key.
    pub name: String,
    /// Skill description, or memory value (truncated at render time).
    pub detail: String,
    /// Skill file, for edit/delete. `None` for memory rows.
    pub skill_path: Option<PathBuf>,
    /// Skill directory, for delete. `None` for memory rows.
    pub skill_dir: Option<PathBuf>,
    /// Skill origin (`bundled` skills refuse deletion).
    pub skill_origin: String,
    /// Memory key, for edit/delete. `None` for skills.
    pub memory_key: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryKind {
    Skill,
    Memory,
}

impl HistoryKind {
    pub fn label(self) -> &'static str {
        match self {
            HistoryKind::Skill => "skill",
            HistoryKind::Memory => "memory",
        }
    }
}

/// What `/History ...` asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HistoryCommand {
    List,
    Delete(usize),
    Edit(usize, String),
}

/// Parse the text after `/History`. Bare means list.
pub fn parse_history_command(rest: &str) -> Result<HistoryCommand, String> {
    let usage = "usage: /History [list|delete <id>|edit <id> <text>]";
    let rest = rest.trim();
    if rest.is_empty() || rest == "list" {
        return Ok(HistoryCommand::List);
    }
    let (first, tail) = match rest.split_once(char::is_whitespace) {
        Some((f, t)) => (f, t.trim()),
        None => (rest, ""),
    };
    match first {
        "delete" => {
            let id: usize = tail
                .parse()
                .map_err(|_| format!("{usage} (got delete {tail:?})"))?;
            if id == 0 {
                return Err(format!("{usage} (ids start at 1)"));
            }
            Ok(HistoryCommand::Delete(id))
        }
        "edit" => {
            let (id_text, text) = match tail.split_once(char::is_whitespace) {
                Some((i, t)) => (i, t.trim()),
                None => (tail, ""),
            };
            let id: usize = id_text
                .parse()
                .map_err(|_| format!("{usage} (got edit {id_text:?})"))?;
            if id == 0 {
                return Err(format!("{usage} (ids start at 1)"));
            }
            if text.is_empty() {
                return Err("usage: /History edit <id> <text> (new text is required)".into());
            }
            Ok(HistoryCommand::Edit(id, text.to_string()))
        }
        _ => Err(usage.to_string()),
    }
}

/// Build the timeline from discovered skills and agent-layer memories.
/// Skills first, by discovery order (name-sorted), then memories in
/// store order. Ids are 1-based positions in this combined list.
pub fn build_entries(
    skills: &[pantheon_exec::skills::Skill],
    memories: &[(String, String)],
) -> Vec<HistoryEntry> {
    let mut out: Vec<HistoryEntry> = Vec::new();
    for skill in skills {
        out.push(HistoryEntry {
            id: out.len() + 1,
            kind: HistoryKind::Skill,
            name: skill.meta.name.clone(),
            detail: skill.meta.description.clone(),
            skill_path: Some(skill.path.clone()),
            skill_dir: Some(pantheon_exec::skills::skill_dir(skill)),
            skill_origin: skill.meta.origin.clone(),
            memory_key: None,
        });
    }
    for (key, value) in memories {
        out.push(HistoryEntry {
            id: out.len() + 1,
            kind: HistoryKind::Memory,
            name: key.clone(),
            detail: value.clone(),
            skill_path: None,
            skill_dir: None,
            skill_origin: String::new(),
            memory_key: Some(key.clone()),
        });
    }
    out
}

/// Truncate a detail for one list line. Short values pass through
/// untouched; long ones cut at a word boundary where one exists.
pub fn truncate_detail(detail: &str, max_chars: usize) -> String {
    let detail = detail.replace(['\n', '\r'], " ");
    if detail.chars().count() <= max_chars {
        return detail;
    }
    let cut: String = detail.chars().take(max_chars).collect();
    match cut.rfind(' ') {
        Some(at) if at > max_chars / 2 => format!("{}…", &cut[..at]),
        _ => format!("{cut}…"),
    }
}

/// Render the timeline as transcript lines: a header, then one numbered
/// row per entry.
pub fn render_list(entries: &[HistoryEntry]) -> Vec<String> {
    let mut out = Vec::new();
    if entries.is_empty() {
        out.push("learning journey: nothing learned yet".to_string());
        out.push("skills you install and facts you ask to remember show up here".into());
        return out;
    }
    let skills = entries
        .iter()
        .filter(|e| e.kind == HistoryKind::Skill)
        .count();
    let memories = entries.len() - skills;
    out.push(format!(
        "learning journey: {} skill(s), {} memor{}",
        skills,
        memories,
        if memories == 1 { "y" } else { "ies" },
    ));
    for e in entries {
        out.push(format!(
            "  [{}] {} {} — {}",
            e.id,
            e.kind.label(),
            e.name,
            truncate_detail(&e.detail, 72)
        ));
    }
    out.push("delete with: /History delete <id> · edit with: /History edit <id> <text>".into());
    out
}

/// Resolve an id against a freshly built list, naming the miss instead
/// of acting on the wrong row.
pub fn resolve(entries: &[HistoryEntry], id: usize) -> Result<&HistoryEntry, String> {
    entries.iter().find(|e| e.id == id).ok_or_else(|| {
        format!(
            "no history entry {id} ({} entr{} listed - run /History to see them)",
            entries.len(),
            if entries.len() == 1 { "y" } else { "ies" },
        )
    })
}

/// Rewrite a skill's `description:` line in its SKILL.md frontmatter.
/// Keeps the existing quoting style where one exists; quotes when the
/// new text needs it (a colon, a leading special, or a quote inside).
/// A missing description line is inserted after the `name:` line.
pub fn set_skill_description(raw: &str, new_desc: &str) -> Result<String, String> {
    let Some(rest) = raw.strip_prefix("---") else {
        return Err("skill file has no frontmatter block".into());
    };
    let Some(end) = rest.find("\n---") else {
        return Err("skill file frontmatter is not closed".into());
    };
    let front = &rest[..end];
    let body = &rest[end..];
    let mut lines: Vec<String> = front.lines().map(str::to_string).collect();
    let desc_idx = lines
        .iter()
        .position(|l| l.trim_start().starts_with("description:"));
    let rendered = render_description_value(
        desc_idx.and_then(|i| lines[i].split_once(':').map(|(_, v)| v.trim())),
        new_desc,
    );
    match desc_idx {
        Some(i) => {
            lines[i] = format!("description: {rendered}");
        }
        None => {
            let name_idx = lines
                .iter()
                .position(|l| l.trim_start().starts_with("name:"));
            match name_idx {
                Some(i) => lines.insert(i + 1, format!("description: {rendered}")),
                None => return Err("skill frontmatter has no name line".into()),
            }
        }
    }
    Ok(format!("---{}{}", lines.join("\n"), body))
}

fn render_description_value(existing: Option<&str>, new_desc: &str) -> String {
    let needs_quotes = new_desc.contains(':')
        || new_desc.contains('"')
        || new_desc.contains('#')
        || new_desc.trim() != new_desc
        || new_desc.is_empty();
    let quoted_before = existing
        .map(|v| v.starts_with('"') && v.ends_with('"') && v.len() >= 2)
        .unwrap_or(false);
    if quoted_before || needs_quotes {
        let escaped = new_desc.replace('\\', "\\\\").replace('"', "\\\"");
        format!("\"{escaped}\"")
    } else {
        new_desc.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn skill(name: &str, desc: &str, origin: &str) -> pantheon_exec::skills::Skill {
        pantheon_exec::skills::Skill {
            meta: pantheon_exec::skills::SkillMeta {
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
    fn parse_accepts_bare_list_delete_and_edit() {
        assert_eq!(parse_history_command(""), Ok(HistoryCommand::List));
        assert_eq!(parse_history_command("list"), Ok(HistoryCommand::List));
        assert_eq!(
            parse_history_command("delete 3"),
            Ok(HistoryCommand::Delete(3))
        );
        assert_eq!(
            parse_history_command("edit 2 new text here"),
            Ok(HistoryCommand::Edit(2, "new text here".into()))
        );
        assert!(parse_history_command("delete 0").is_err());
        assert!(parse_history_command("delete x").is_err());
        assert!(parse_history_command("edit 1").is_err());
        assert!(parse_history_command("show").is_err());
    }

    #[test]
    fn entries_number_skills_then_memories() {
        let skills = vec![
            skill("alpha", "first skill", "user"),
            skill("beta", "second", "user"),
        ];
        let memories = vec![("likes".to_string(), "tea".to_string())];
        let entries = build_entries(&skills, &memories);
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].id, 1);
        assert_eq!(entries[0].kind, HistoryKind::Skill);
        assert_eq!(entries[2].id, 3);
        assert_eq!(entries[2].kind, HistoryKind::Memory);
        assert_eq!(entries[2].memory_key.as_deref(), Some("likes"));
        assert_eq!(resolve(&entries, 2).unwrap().name, "beta");
        assert!(resolve(&entries, 9).is_err());
    }

    #[test]
    fn render_lists_numbered_rows_and_empty_state() {
        assert_eq!(
            render_list(&[]),
            vec![
                "learning journey: nothing learned yet".to_string(),
                "skills you install and facts you ask to remember show up here".to_string(),
            ]
        );
        let skills = vec![skill("alpha", "first skill", "user")];
        let memories = vec![("likes".to_string(), "tea".to_string())];
        let lines = render_list(&build_entries(&skills, &memories));
        assert!(lines[0].contains("1 skill(s), 1 memory"), "{lines:?}");
        assert!(
            lines
                .iter()
                .any(|l| l.contains("[1] skill alpha — first skill")),
            "{lines:?}"
        );
        assert!(
            lines.iter().any(|l| l.contains("[2] memory likes — tea")),
            "{lines:?}"
        );
    }

    #[test]
    fn truncate_cuts_long_details_at_a_word() {
        assert_eq!(truncate_detail("short", 72), "short");
        let long = "word ".repeat(30);
        let cut = truncate_detail(&long, 72);
        assert!(cut.ends_with('…'));
        assert!(cut.chars().count() <= 73);
        assert!(!cut.contains('\n'));
    }

    #[test]
    fn set_skill_description_rewrites_quoted_and_plain_lines() {
        let raw = "---\nname: alpha\ndescription: old text\n---\n\nbody\n";
        let out = set_skill_description(raw, "new text").unwrap();
        assert!(out.contains("description: new text"), "{out}");
        assert!(out.contains("body"), "{out}");

        let quoted = "---\nname: alpha\ndescription: \"old: text\"\n---\n\nbody\n";
        let out = set_skill_description(quoted, "new: text").unwrap();
        assert!(out.contains("description: \"new: text\""), "{out}");

        let missing = "---\nname: alpha\n---\n\nbody\n";
        let out = set_skill_description(missing, "added").unwrap();
        assert!(out.contains("description: added"), "{out}");
        assert!(set_skill_description("no frontmatter", "x").is_err());
    }
}
