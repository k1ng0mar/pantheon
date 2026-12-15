//! `/profile`: show the active profile name and home directory.
//!
//! Reuses `/agent`'s resolution: the profile attached to this session.
//! The home directory is the Pantheon data dir, where the profile's
//! config, memory and stores live; the workspace is the active project
//! root, shown alongside so the two are never confused.

use std::path::Path;

/// Status lines for the active profile.
pub fn profile_lines(
    name: &str,
    display_name: &str,
    agent_id: &str,
    parent: Option<&str>,
    data_dir: &Path,
    project_root: &Path,
) -> Vec<String> {
    let mut out = vec![
        format!("profile {name} ({display_name})"),
        format!("  id: {agent_id}"),
        format!("  home: {}", data_dir.display()),
        format!("  workspace: {}", project_root.display()),
    ];
    if let Some(parent) = parent {
        out.push(format!("  inherits: {parent}"));
    }
    out.push("switch with: /agent <profile>".to_string());
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn lines_name_the_profile_home_and_workspace() {
        let lines = profile_lines(
            "atlas",
            "Atlas",
            "agent-1",
            Some("base"),
            Path::new("/home/u/.pantheon"),
            Path::new("/home/u/work"),
        );
        assert_eq!(lines[0], "profile atlas (Atlas)");
        assert!(
            lines.iter().any(|l| l.contains("/home/u/.pantheon")),
            "{lines:?}"
        );
        assert!(
            lines.iter().any(|l| l.contains("/home/u/work")),
            "{lines:?}"
        );
        assert!(
            lines.iter().any(|l| l.contains("inherits: base")),
            "{lines:?}"
        );
        let bare = profile_lines(
            "atlas",
            "Atlas",
            "agent-1",
            None,
            &PathBuf::from("/home/u/.pantheon"),
            &PathBuf::from("/home/u/work"),
        );
        assert!(!bare.iter().any(|l| l.contains("inherits")), "{bare:?}");
    }
}
