//! `/reload`: refresh the running session without restarting it.
//!
//! * bare `/reload` - re-read `<data_dir>/.env` into the process
//!   environment, so keys added since startup work on the next turn.
//!   Only names are reported, never values. A key already set in the
//!   process keeps its running value: an edited value needs a restart,
//!   because the loader never overrides an exported variable.
//! * `/reload mcp` - re-scan MCP servers from config and declarations
//!   and re-probe tool availability, so credentials or daemons that
//!   appeared mid-session work. It asks first, because it invalidates
//!   the prompt cache: `--yes` reloads once, `--always` reloads now and
//!   remembers not to ask (stored under `[tui]`), `--ask` turns the
//!   asking back on. Doing nothing cancels.
//! * `/reload skills` - re-scan the skills folders for newly installed
//!   or removed skills and rebuild the toolset.
//!
//! This replaces the old `/tools reload`: that spelling now points here.

/// What `/reload ...` asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReloadCommand {
    Env,
    Mcp(McpConfirm),
    Skills,
}

/// How `/reload mcp` was confirmed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpConfirm {
    /// No flag: ask first.
    Ask,
    /// `--yes`: reload once.
    Yes,
    /// `--always`: reload now and stop asking.
    Always,
    /// `--ask`: turn the asking back on (no reload).
    AskAgain,
}

/// Parse the text after `/reload`. Bare means the `.env` reload.
pub fn parse_reload_command(rest: &str) -> Result<ReloadCommand, String> {
    let usage = "usage: /reload [mcp [--yes|--always|--ask]|skills]";
    let rest = rest.trim();
    if rest.is_empty() {
        return Ok(ReloadCommand::Env);
    }
    let (first, tail) = match rest.split_once(char::is_whitespace) {
        Some((f, t)) => (f, t.trim()),
        None => (rest, ""),
    };
    match first {
        "mcp" => match tail {
            "" => Ok(ReloadCommand::Mcp(McpConfirm::Ask)),
            "--yes" => Ok(ReloadCommand::Mcp(McpConfirm::Yes)),
            "--always" => Ok(ReloadCommand::Mcp(McpConfirm::Always)),
            "--ask" => Ok(ReloadCommand::Mcp(McpConfirm::AskAgain)),
            _ => Err("usage: /reload mcp [--yes|--always|--ask]".to_string()),
        },
        "skills" if tail.is_empty() => Ok(ReloadCommand::Skills),
        _ => Err(usage.to_string()),
    }
}

/// Re-read `<data_dir>/.env` and report what changed, names only.
///
/// The loader sets only keys the process does not already have, so a
/// key is "new" when it was absent before the load and present after.
/// Keys already set keep their running value; keys the file dropped
/// stay set for this process. Both cases are named, because "reload"
/// that silently did nothing is worse than one that says so.
pub fn reload_env_lines(data_dir: &std::path::Path) -> Vec<String> {
    let path = data_dir.join(".env");
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(_) => {
            return vec!["no .env file in the data dir - nothing to reload".to_string()];
        }
    };
    let entries = crate::dotenv::parse_dotenv(&text);
    if entries.is_empty() {
        return vec![".env is empty - nothing to reload".to_string()];
    }
    let before: Vec<bool> = entries
        .iter()
        .map(|(k, _)| std::env::var_os(k).is_some())
        .collect();
    crate::dotenv::load_dotenv(data_dir);
    let mut fresh: Vec<&str> = Vec::new();
    let mut kept = 0usize;
    for ((k, _), was_set) in entries.iter().zip(before.iter()) {
        if *was_set {
            kept += 1;
        } else if std::env::var_os(k).is_some() {
            fresh.push(k.as_str());
        }
    }
    let mut out = Vec::new();
    if fresh.is_empty() {
        out.push(
            "reloaded .env - no new keys (everything in it was already set for this session)"
                .to_string(),
        );
    } else {
        out.push(format!(
            "reloaded .env - {} new key(s) picked up: {}",
            fresh.len(),
            fresh.join(", ")
        ));
    }
    if kept > 0 {
        out.push(format!(
            "{kept} key(s) already set for this session kept their running value - edit a value in .env, then restart to change it"
        ));
    }
    out.push("new keys work on the next turn (no restart needed)".to_string());
    out
}

/// Persist the `/reload mcp --always` preference under `[tui]`.
pub fn save_reload_mcp_always(
    data_dir: &std::path::Path,
    always: bool,
) -> Result<(), pantheon_api::error::PantheonError> {
    let mut cfg = crate::config::Config::load_for_save(data_dir)?;
    let mut tui = cfg.tui.unwrap_or_default();
    tui.reload_mcp_always = Some(always);
    cfg.tui = Some(tui);
    cfg.save(data_dir)
}

/// Read the remembered `/reload mcp` preference. Absent = ask.
pub fn reload_mcp_always(data_dir: &std::path::Path) -> bool {
    crate::config::Config::load(data_dir)
        .ok()
        .and_then(|c| c.tui)
        .and_then(|t| t.reload_mcp_always)
        .unwrap_or(false)
}

/// Lines for bare `/reload mcp` (ask first): the cost, then the three
/// ways to answer. Doing nothing cancels.
pub fn mcp_ask_lines() -> Vec<String> {
    vec![
        "reloading MCP servers re-scans config and declarations and re-probes tool availability, and it invalidates the prompt cache - new credentials and daemons that appeared mid-session start working, but the next turn re-reads the full context".into(),
        "run /reload mcp --yes to reload once, /reload mcp --always to reload now and stop asking, or do nothing to cancel".into(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_accepts_bare_mcp_skills_and_flags() {
        assert_eq!(parse_reload_command(""), Ok(ReloadCommand::Env));
        assert_eq!(
            parse_reload_command("mcp"),
            Ok(ReloadCommand::Mcp(McpConfirm::Ask))
        );
        assert_eq!(
            parse_reload_command("mcp --yes"),
            Ok(ReloadCommand::Mcp(McpConfirm::Yes))
        );
        assert_eq!(
            parse_reload_command("mcp --always"),
            Ok(ReloadCommand::Mcp(McpConfirm::Always))
        );
        assert_eq!(
            parse_reload_command("mcp --ask"),
            Ok(ReloadCommand::Mcp(McpConfirm::AskAgain))
        );
        assert_eq!(parse_reload_command("skills"), Ok(ReloadCommand::Skills));
        assert!(parse_reload_command("bogus").is_err());
        assert!(parse_reload_command("mcp --now").is_err());
        assert!(parse_reload_command("skills extra").is_err());
        assert!(parse_reload_command("tools").is_err());
    }

    #[test]
    fn reload_env_reports_a_missing_file_plainly() {
        let dd = std::env::temp_dir().join("pantheon-reload-noenv");
        let _ = std::fs::remove_dir_all(&dd);
        std::fs::create_dir_all(&dd).expect("scratch");
        let lines = reload_env_lines(&dd);
        assert!(lines[0].contains("no .env file"), "{lines:?}");
        let _ = std::fs::remove_dir_all(&dd);
    }

    #[test]
    fn reload_env_picks_up_a_new_key_by_name_only() {
        let dd = std::env::temp_dir().join(format!(
            "pantheon-reload-env-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dd).expect("scratch");
        let key = format!("PANTHEON_RELOAD_TEST_{}", std::process::id());
        std::env::remove_var(&key);
        std::fs::write(dd.join(".env"), format!("{key}=test-value-123\n")).expect("write .env");
        let lines = reload_env_lines(&dd);
        let joined = lines.join("\n");
        assert!(joined.contains(&key), "{joined}");
        assert!(
            !joined.contains("test-value-123"),
            "value must never print: {joined}"
        );
        assert!(
            std::env::var_os(&key).is_some(),
            "key must be set after reload"
        );
        std::env::remove_var(&key);
        let _ = std::fs::remove_dir_all(&dd);
    }
}
