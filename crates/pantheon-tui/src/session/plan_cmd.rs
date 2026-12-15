//! `/plan [task]`: write a markdown implementation plan to
//! `.pantheon/plans/` in the active workspace, planning only.
//!
//! The plan skill lives on as the `writing-plans` bundled skill; this
//! command is the built-in front door to it, so planning survives the
//! messaging command-menu caps that drop skill commands. The command
//! itself writes nothing: it starts one turn whose only job is the plan.
//! An empty argument means the agent infers the task from the
//! conversation. No code changes, no execution, just the plan file.

use std::path::{Path, PathBuf};

/// File name for a plan slug.
pub fn plan_file_name(slug: &str) -> String {
    format!("{slug}.md")
}

/// Slug from task text: the first words, lowercased, with every run of
/// non-alphanumeric characters folded to one hyphen, capped at six words
/// and 48 characters. Falls back to `plan` when nothing usable remains.
pub fn plan_slug(task: &str) -> String {
    let mut words: Vec<String> = Vec::new();
    for word in task.split_whitespace().take(6) {
        let mut clean = String::new();
        for c in word.chars() {
            if c.is_alphanumeric() {
                clean.push(c.to_ascii_lowercase());
            } else if !clean.ends_with('-') && !clean.is_empty() {
                clean.push('-');
            }
        }
        let clean = clean.trim_matches('-').to_string();
        if !clean.is_empty() {
            words.push(clean);
        }
    }
    let mut slug = words.join("-");
    if slug.len() > 48 {
        slug.truncate(48);
        slug = slug.trim_matches('-').to_string();
    }
    if slug.is_empty() {
        slug = "plan".to_string();
    }
    slug
}

/// Path of the plan file in the workspace.
pub fn plan_path(project_root: &Path, slug: &str) -> PathBuf {
    project_root
        .join(".pantheon")
        .join("plans")
        .join(plan_file_name(slug))
}

/// First unused plan path: `slug.md`, then `slug-2.md`, `slug-3.md`,
/// and so on, so a second plan for the same task never overwrites the
/// first one unseen.
pub fn unused_plan_path(project_root: &Path, slug: &str) -> PathBuf {
    let first = plan_path(project_root, slug);
    if !first.exists() {
        return first;
    }
    let mut n = 2;
    loop {
        let candidate = plan_path(project_root, &format!("{slug}-{n}"));
        if !candidate.exists() {
            return candidate;
        }
        n += 1;
    }
}

/// The turn prompt: planning only, no code changes, read the
/// `writing-plans` skill first, write the plan to `path`.
pub fn build_plan_prompt(task: Option<&str>, path: &Path) -> String {
    let task_line = match task {
        Some(t) => format!("Task: {t}"),
        None => "Task: infer it from this conversation (the most recent thing I asked to be built or changed). If no task is in the conversation, say so and write nothing."
            .to_string(),
    };
    format!(
        "Write an implementation plan and nothing else.\n\n{task_line}\n\nRead the `writing-plans` skill first and follow it: file structure first, small tasks, each with its own test.\n\nRules:\n- Planning only. Change no code and run no command that changes files, except writing the plan itself.\n- Write the plan to {} (create `.pantheon/plans/` if it is missing).\n- When the plan is written, reply with the path and one line saying what it covers.",
        path.display()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slug_folds_words_and_caps_length() {
        assert_eq!(plan_slug("Fix the retry loop!"), "fix-the-retry-loop");
        assert_eq!(plan_slug("  Add   MCP   reconnect  "), "add-mcp-reconnect");
        assert_eq!(plan_slug("!!!"), "plan");
        assert_eq!(plan_slug(""), "plan");
        let long = plan_slug("one two three four five six seven eight nine ten");
        assert_eq!(long, "one-two-three-four-five-six");
        assert!(long.len() <= 48);
    }

    #[test]
    fn plan_path_lives_under_dot_pantheon_plans() {
        let root = Path::new("/work/root");
        assert_eq!(
            plan_path(root, "fix-retry"),
            PathBuf::from("/work/root/.pantheon/plans/fix-retry.md")
        );
    }

    #[test]
    fn unused_path_skips_existing_files() {
        let dir = std::env::temp_dir().join(format!("pantheon-plan-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(".pantheon").join("plans")).unwrap();
        std::fs::write(dir.join(".pantheon").join("plans").join("fix.md"), "x").unwrap();
        assert_eq!(
            unused_plan_path(&dir, "fix"),
            dir.join(".pantheon").join("plans").join("fix-2.md")
        );
        assert_eq!(
            unused_plan_path(&dir, "other"),
            dir.join(".pantheon").join("plans").join("other.md")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn prompt_names_the_path_and_forbids_code_changes() {
        let prompt = build_plan_prompt(Some("fix retry"), Path::new("/w/.pantheon/plans/x.md"));
        assert!(prompt.contains("Task: fix retry"));
        assert!(prompt.contains("writing-plans"));
        assert!(prompt.contains("/w/.pantheon/plans/x.md"));
        assert!(prompt.contains("Change no code"));
        let inferred = build_plan_prompt(None, Path::new("/w/.pantheon/plans/x.md"));
        assert!(inferred.contains("infer it from this conversation"));
    }
}
