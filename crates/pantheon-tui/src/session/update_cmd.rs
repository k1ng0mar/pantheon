//! `/update`: update Pantheon Agent to the latest version.
//!
//! Reuses the CLI's update code (`pantheon update`): the release check
//! is the same one the splash hint runs. The TUI runs the check live
//! and reports it, but it never replaces its own binary: swapping the
//! running binary out from under the session would end the session
//! mid-update. Applying the update stays a shell command, named
//! honestly, as do `--rollback` and `--version`, which also replace
//! the binary.

/// What `/update ...` asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateCommand {
    /// Check for a newer release and report it.
    Check,
    /// Restore the previous binary (CLI only).
    Rollback,
    /// Install one tagged release (CLI only).
    Version(String),
}

const USAGE: &str = "usage: /update [--check|--rollback|--version TAG]";

/// Parse the text after `/update`.
pub fn parse_update_command(rest: &str) -> Result<UpdateCommand, String> {
    let rest = rest.trim();
    if rest.is_empty() || rest == "--check" {
        return Ok(UpdateCommand::Check);
    }
    if rest == "--rollback" {
        return Ok(UpdateCommand::Rollback);
    }
    if let Some(tag) = rest.strip_prefix("--version=") {
        let tag = tag.trim();
        if tag.is_empty() {
            return Err(USAGE.to_string());
        }
        return Ok(UpdateCommand::Version(tag.to_string()));
    }
    if rest == "--version" {
        return Err("--version needs a tag (usage: /update --version TAG)".to_string());
    }
    let mut parts = rest.split_whitespace();
    if parts.next() == Some("--version") {
        if let Some(tag) = parts.next() {
            if parts.next().is_none() {
                return Ok(UpdateCommand::Version(tag.to_string()));
            }
        }
        return Err(USAGE.to_string());
    }
    Err(USAGE.to_string())
}

/// This binary's version.
pub fn current_version() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}

/// Status lines for a check result. `latest` is the newer tag when one
/// exists; `None` means no newer release was found, which also covers
/// an unreachable release list, so the wording never claims to be up
/// to date when the check could not run.
pub fn check_lines(current: &str, latest: Option<&str>) -> Vec<String> {
    match latest {
        Some(tag) => vec![
            format!("update available: {tag} (you have {current})"),
            "apply it from a shell: pantheon update".to_string(),
        ],
        None => vec![
            format!("no newer release found (you have {current})"),
            "if you are offline, the check could not reach the release list.".to_string(),
        ],
    }
}

/// Rollback stays a shell command: it replaces the running binary.
pub fn rollback_lines() -> Vec<String> {
    vec![
        "rollback replaces this binary, so run it from a shell: pantheon update --rollback"
            .to_string(),
    ]
}

/// A pinned version install stays a shell command: it replaces the
/// running binary.
pub fn version_lines(tag: &str) -> Vec<String> {
    vec![format!(
        "installing {tag} replaces this binary, so run it from a shell: pantheon update --version {tag}"
    )]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_accepts_bare_check_rollback_and_version() {
        assert_eq!(parse_update_command(""), Ok(UpdateCommand::Check));
        assert_eq!(parse_update_command("--check"), Ok(UpdateCommand::Check));
        assert_eq!(
            parse_update_command("--rollback"),
            Ok(UpdateCommand::Rollback)
        );
        assert_eq!(
            parse_update_command("--version v1.2.3"),
            Ok(UpdateCommand::Version("v1.2.3".to_string()))
        );
        assert_eq!(
            parse_update_command("--version=v1.2.3"),
            Ok(UpdateCommand::Version("v1.2.3".to_string()))
        );
    }

    #[test]
    fn parse_refuses_unknown_flags_and_bare_version() {
        assert!(parse_update_command("--bogus").is_err());
        assert!(parse_update_command("--version").is_err());
        assert!(parse_update_command("v1.2.3").is_err());
    }

    #[test]
    fn check_lines_point_at_the_cli_when_newer() {
        let lines = check_lines("1.0.0", Some("v1.1.0"));
        assert!(lines[0].contains("v1.1.0"), "{lines:?}");
        assert!(lines[1].contains("pantheon update"), "{lines:?}");
        let none = check_lines("1.0.0", None);
        assert!(none[0].contains("no newer release found"), "{none:?}");
        assert!(!none[0].contains("up to date"), "{none:?}");
        assert!(rollback_lines()[0].contains("pantheon update --rollback"));
        assert!(version_lines("v2.0.0")[0].contains("pantheon update --version v2.0.0"));
    }
}
