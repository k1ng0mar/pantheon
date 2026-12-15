//! `/tools`: manage the tools this session may use.
//!
//! Replaces the old `/tools`, which only reloaded the registry: bare
//! `/tools` still opens the navigable panel, `/tools list` prints the
//! live toolset with disabled tools marked, and `/tools disable|enable`
//! turns tools off or back on for the current session only. Disabling
//! removes a tool from the agent's toolset and resets the session, so
//! the next turn builds its registry without it. The reload surface
//! moved to `/reload` (`/reload mcp`, `/reload skills`, bare `/reload`
//! for `.env`); `reload` here is refused with a pointer, not run.
//!
//! Session-scoped on purpose: the nightly containment list
//! (`<data_dir>/nightly/disabled-tools.json`) is durable and owned by
//! repair, while these disables die with the session and never persist.

use std::collections::HashSet;

/// What `/tools ...` asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolsCommand {
    List,
    Disable(Vec<String>),
    Enable(Vec<String>),
}

/// Parse the text after `/tools`. Bare means the panel, handled by the
/// dispatcher; this parses the argument forms.
pub fn parse_tools_command(rest: &str) -> Result<ToolsCommand, String> {
    let usage = "usage: /tools [list|disable|enable] [name...]";
    let rest = rest.trim();
    if rest.is_empty() {
        return Err(usage.to_string());
    }
    let (first, tail) = match rest.split_once(char::is_whitespace) {
        Some((f, t)) => (f, t.trim()),
        None => (rest, ""),
    };
    match first {
        "list" if tail.is_empty() => Ok(ToolsCommand::List),
        "reload" if tail.is_empty() => Err(
            "reload moved to /reload - use `/reload mcp`, `/reload skills`, or bare `/reload` for .env"
                .to_string(),
        ),
        "disable" | "enable" => {
            let names: Vec<String> = tail.split_whitespace().map(str::to_string).collect();
            if names.is_empty() {
                return Err(format!("{usage} (a tool name is required)"));
            }
            if first == "disable" {
                Ok(ToolsCommand::Disable(names))
            } else {
                Ok(ToolsCommand::Enable(names))
            }
        }
        _ => Err(usage.to_string()),
    }
}

/// Names the request mentions that the registry does not know, in
/// request order. Unknown names are refused before anything changes,
/// so a typo never half-disables a list.
pub fn unknown_names<'a>(requested: &'a [String], known: &HashSet<&str>) -> Vec<&'a str> {
    requested
        .iter()
        .filter(|n| !known.contains(n.as_str()))
        .map(String::as_str)
        .collect()
}

/// Render the list: every known tool, disabled ones marked, with a
/// count line first. Disabled tools are already out of the registry
/// the names came from, so they append at the end, marked, instead of
/// vanishing without a trace.
pub fn render_list(names: &[String], disabled: &HashSet<String>) -> Vec<String> {
    let mut out = Vec::new();
    let missing: Vec<&String> = disabled
        .iter()
        .filter(|n| !names.iter().any(|known| known == *n))
        .collect();
    let total = names.len() + missing.len();
    if total == 0 {
        out.push("no tools available".to_string());
        return out;
    }
    out.push(format!(
        "{} tool(s){}",
        total,
        if disabled.is_empty() {
            String::new()
        } else {
            format!(" ({} disabled for this session)", disabled.len())
        }
    ));
    for name in names {
        if disabled.contains(name) {
            out.push(format!("  {name} (disabled)"));
        } else {
            out.push(format!("  {name}"));
        }
    }
    for name in missing {
        out.push(format!("  {name} (disabled)"));
    }
    out.push(
        "disable with: /tools disable <name...> · enable with: /tools enable <name...>".into(),
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_accepts_list_disable_enable_and_refuses_reload() {
        assert_eq!(parse_tools_command("list"), Ok(ToolsCommand::List));
        assert_eq!(
            parse_tools_command("disable shell read_file"),
            Ok(ToolsCommand::Disable(vec![
                "shell".to_string(),
                "read_file".to_string()
            ]))
        );
        assert_eq!(
            parse_tools_command("enable shell"),
            Ok(ToolsCommand::Enable(vec!["shell".to_string()]))
        );
        // The reload surface moved to /reload: refused, with a pointer.
        let err = parse_tools_command("reload").expect_err("reload must refuse");
        assert!(err.contains("/reload"), "{err}");
        assert!(parse_tools_command("").is_err());
        assert!(parse_tools_command("disable").is_err());
        assert!(parse_tools_command("bogus").is_err());
        assert!(parse_tools_command("list extra").is_err());
    }

    #[test]
    fn unknown_names_flags_only_the_names_the_registry_lacks() {
        let known: HashSet<&str> = ["shell", "read_file"].into_iter().collect();
        let requested = vec![
            "shell".to_string(),
            "nope".to_string(),
            "alsono".to_string(),
        ];
        assert_eq!(unknown_names(&requested, &known), vec!["nope", "alsono"]);
        assert!(unknown_names(&["shell".to_string()], &known).is_empty());
    }

    #[test]
    fn render_list_marks_disabled_tools() {
        let names = vec!["read_file".to_string(), "shell".to_string()];
        let disabled: HashSet<String> = ["shell".to_string()].into_iter().collect();
        let lines = render_list(&names, &disabled);
        assert!(
            lines[0].contains("2 tool(s) (1 disabled for this session)"),
            "{lines:?}"
        );
        assert!(lines.iter().any(|l| l == "  shell (disabled)"), "{lines:?}");
        assert!(lines.iter().any(|l| l == "  read_file"), "{lines:?}");
        assert_eq!(
            render_list(&[], &HashSet::new()),
            vec!["no tools available".to_string()]
        );
        // A disabled tool is out of the registry names, so it appends
        // marked instead of vanishing.
        let lines = render_list(&["read_file".to_string()], &disabled);
        assert!(
            lines[0].contains("2 tool(s) (1 disabled for this session)"),
            "{lines:?}"
        );
        assert!(lines.iter().any(|l| l == "  shell (disabled)"), "{lines:?}");
    }
}
