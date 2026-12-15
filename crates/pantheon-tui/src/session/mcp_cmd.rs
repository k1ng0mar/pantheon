//! `/mcp`: CLI only.
//!
//! The TUI used to list servers and reload them in place. The picker
//! moved to the CLI (`pantheon mcp`), where it can connect, reconnect,
//! toggle individual tools, and drive OAuth without holding the TUI's
//! turn machinery hostage. The TUI answers with the CLI form instead of
//! running anything here; the reload surface lives at `/reload mcp`.

/// Lines the TUI prints for any `/mcp` form.
pub fn cli_only_lines() -> Vec<String> {
    vec![
        "/mcp is CLI only - run it outside the TUI:".into(),
        "  pantheon mcp list                         configured servers".into(),
        "  pantheon mcp status | health <name>      live state".into(),
        "  pantheon mcp tools <server>              tools, disabled ones marked".into(),
        "  pantheon mcp tool <server> <tool> on|off toggle one tool (no reconnect)".into(),
        "  pantheon mcp reconnect <name>            force a reconnect".into(),
        "  pantheon mcp enable|disable <name>       flip a server".into(),
        "  pantheon mcp login|logout|auth <name>    OAuth servers".into(),
        "  pantheon mcp approve <name>              approve a server".into(),
        "a running TUI picks tool toggles up on the next turn, or with /reload mcp".into(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_only_lines_name_the_cli_verbs() {
        let lines = cli_only_lines();
        let joined = lines.join("\n");
        for verb in ["list", "tools", "reconnect", "login", "approve"] {
            assert!(joined.contains(verb), "{joined}");
        }
        assert!(joined.contains("pantheon mcp"), "{joined}");
    }
}
