//! Pantheon-native command panels.
//!
//! Panels pull their data directly from Pantheon:
//! `pantheon stats` for token and spend history,
//! `pantheon plugins list` for plugins, and `config.toml`
//! for lifecycle hooks. No separate control channel.
//!
//! Authorization stays with the native caller. These helpers
//! only take a workspace; the webview can't pass paths,
//! commands, or import data.

use serde::Deserialize;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

/// Cap on rows any panel returns, so a huge ledger cannot flood the webview.
const MAX_ROWS: usize = 200;

#[derive(Debug, Deserialize)]
#[serde(tag = "action", rename_all = "camelCase", deny_unknown_fields)]
pub enum Request {
    Usage,
    Plugins,
    Hooks,
}

pub async fn execute(cwd: &Path, request: Request) -> Result<Value, String> {
    match request {
        Request::Usage => usage(cwd).await,
        Request::Plugins => plugins(cwd).await,
        Request::Hooks => hooks(cwd).await,
    }
}

/// Resolve the Pantheon binary the same way a task launch does, so the panels
/// never disagree with the app about which build is running.
fn pantheon() -> Result<PathBuf, String> {
    crate::providers::executable("pantheon").ok_or_else(|| {
        "The Pantheon executable was not found. Install it, or set its path in Settings."
            .to_string()
    })
}

/// Run one read-only Pantheon command in the workspace and return stdout.
fn run(cwd: &Path, args: &[&str]) -> Result<String, String> {
    let mut command = Command::new(pantheon()?);
    command.args(args).current_dir(cwd);
    let out = crate::workspace::run_process(
        command,
        "Pantheon",
        4 * 1024 * 1024,
        Duration::from_secs(60),
    )?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr.bytes);
        let line = err
            .lines()
            .find(|line| !line.trim().is_empty())
            .unwrap_or("Pantheon failed");
        return Err(line.chars().take(300).collect());
    }
    if out.stdout.truncated {
        return Err("Pantheon returned more output than the panel can safely read.".into());
    }
    Ok(String::from_utf8_lossy(&out.stdout.bytes).into_owned())
}

/// Token and spend history from the event ledger (`pantheon stats --json`).
///
/// The heatmap needs a year of days, so the window is one year wide; totals
/// and the per-model table keep their own honest labels. A ledger with no rows
/// is not an error - it is a new install, and the panel says so.
async fn usage(cwd: &Path) -> Result<Value, String> {
    let today = civil_today();
    let from = civil_days_before(&today, 364);
    let raw = run(cwd, &["stats", "--json", "--from", &from, "--to", &today])?;
    let stats: Value = serde_json::from_str(&raw)
        .map_err(|e| format!("Pantheon returned unreadable stats: {e}"))?;
    let totals = &stats["totals"];
    let number = |key: &str| totals[key].as_u64().unwrap_or(0);
    let cost = totals["cost_usd"].as_f64().unwrap_or(0.0);
    let stats_rows = vec![
        json!({"label": "Calls", "value": number("calls").to_string()}),
        json!({"label": "Input tokens", "value": number("input_tokens").to_string()}),
        json!({"label": "Output tokens", "value": number("output_tokens").to_string()}),
        json!({"label": "Total tokens", "value": number("total_tokens").to_string()}),
        json!({"label": "Spend", "value": format!("${cost:.2}")}),
    ];
    let daily: Vec<Value> = stats["by_day"]
        .as_array()
        .map(|days| {
            days.iter()
                .filter_map(|day| {
                    Some(json!({
                        "date": day["day"].as_str()?,
                        "tokens": day["totals"]["total_tokens"].as_u64().unwrap_or(0),
                    }))
                })
                .collect()
        })
        .unwrap_or_default();
    let by_model: Vec<Value> = stats["by_model"]
        .as_array()
        .map(|models| {
            models
                .iter()
                .take(MAX_ROWS)
                .map(|model| {
                    json!({
                        "id": model["model"].as_str().unwrap_or("unknown"),
                        "title": model["model"].as_str().unwrap_or("unknown"),
                        "description": format!(
                            "{} calls · {} tokens · ${:.2}",
                            model["totals"]["calls"].as_u64().unwrap_or(0),
                            model["totals"]["total_tokens"].as_u64().unwrap_or(0),
                            model["totals"]["cost_usd"].as_f64().unwrap_or(0.0)
                        ),
                        "source": "ledger",
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let mut panel = json!({
        "kind": "usage",
        "accountLabel": "Pantheon ledger",
        "plan": format!("{from} to {today}"),
        "windows": [],
        "stats": stats_rows,
        "daily": daily,
    });
    if !by_model.is_empty() {
        panel["models"] = Value::Array(by_model);
    }
    if number("calls") == 0 {
        panel["notes"] =
            json!(["No model calls in the last year. Usage appears here after the first turn."]);
    }
    Ok(panel)
}

/// The plugin registry (`pantheon plugins list`), parsed from its table.
async fn plugins(cwd: &Path) -> Result<Value, String> {
    let raw = run(cwd, &["plugins", "list"])?;
    let mut items = Vec::new();
    for line in raw.lines() {
        let line = line.trim_end();
        let trimmed = line.trim_start();
        if trimmed.is_empty() || trimmed.starts_with("NAME") || trimmed.starts_with("usage:") {
            continue;
        }
        // `NAME  KIND  VERSION  STATUS  DESCRIPTION`
        let cells: Vec<&str> = line.split_whitespace().collect();
        if cells.len() < 4 {
            continue;
        }
        let (name, kind, version, status) = (cells[0], cells[1], cells[2], cells[3]);
        let description = line
            .split_once(status)
            .map(|(_, rest)| rest.trim().to_string())
            .unwrap_or_default();
        items.push(json!({
            "id": name,
            "title": name,
            "description": if description.is_empty() { format!("{kind} {version}") } else { description },
            "status": status,
        }));
        if items.len() >= MAX_ROWS {
            break;
        }
    }
    Ok(json!({
        "kind": "plugins",
        "items": items,
        "notes": if items.is_empty() { json!(["No plugins are installed."]) } else { json!([]) },
    }))
}

/// Lifecycle hooks from the plugin registry. Pantheon implements hooks as
/// `kind: hook` plugins, with enablement in config.toml under `[plugins.<name>]`.
async fn hooks(cwd: &Path) -> Result<Value, String> {
    let raw = run(cwd, &["plugins", "list"])?;
    let mut items = Vec::new();
    for line in raw.lines() {
        let line = line.trim_end();
        let trimmed = line.trim_start();
        if trimmed.is_empty() || trimmed.starts_with("NAME") || trimmed.starts_with("usage:") {
            continue;
        }
        // `NAME  KIND  VERSION  STATUS  DESCRIPTION`
        let cells: Vec<&str> = line.split_whitespace().collect();
        if cells.len() < 4 || cells[1] != "hook" {
            continue;
        }
        let (name, status) = (cells[0], cells[3]);
        let description = line
            .split_once(status)
            .map(|(_, rest)| rest.trim().to_string())
            .unwrap_or_default();
        items.push(json!({
            "id": name,
            "title": name,
            "description": if description.is_empty() { "Lifecycle hook plugin".to_string() } else { description },
            "enabled": status == "enabled",
        }));
        if items.len() >= MAX_ROWS {
            break;
        }
    }
    Ok(json!({
        "kind": "hooks",
        "items": items,
        "notes": if items.is_empty() { json!(["No hook plugins are installed."]) } else { json!([]) },
    }))
}

/// `YYYY-MM-DD` for today, in UTC (the ledger records UTC days).
fn civil_today() -> String {
    jiff::Timestamp::now().strftime("%Y-%m-%d").to_string()
}

fn civil_days_before(today: &str, days: i64) -> String {
    let parsed = jiff::civil::Date::strptime("%Y-%m-%d", today).unwrap_or_else(|_| {
        jiff::Timestamp::now()
            .to_zoned_datetime(jiff::tz::TimeZone::UTC)
            .date()
    });
    parsed
        .checked_sub(jiff::Span::new().days(days))
        .unwrap_or(parsed)
        .strftime("%Y-%m-%d")
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_one_year_window_is_365_days_wide() {
        let today = civil_today();
        let from = civil_days_before(&today, 364);
        let today = jiff::civil::Date::strptime("%Y-%m-%d", &today).unwrap();
        let from = jiff::civil::Date::strptime("%Y-%m-%d", &from).unwrap();
        assert_eq!((today - from).get_days(), 364);
        assert_eq!(jiff::civil::date(1970, 1, 1).to_string(), "1970-01-01");
    }

    #[test]
    fn the_plugin_table_parses_into_rows_and_skips_its_header() {
        let table = "  NAME      KIND VERSION   STATUS    DESCRIPTION\n  cf-ops    tool 1.0.0     disabled  Cloudflare operations.\n";
        let mut items = Vec::new();
        for line in table.lines() {
            let trimmed = line.trim_start();
            if trimmed.is_empty() || trimmed.starts_with("NAME") || trimmed.starts_with("usage:") {
                continue;
            }
            let cells: Vec<&str> = line.split_whitespace().collect();
            if cells.len() < 4 {
                continue;
            }
            items.push((cells[0], cells[3]));
        }
        assert_eq!(items, vec![("cf-ops", "disabled")]);
    }

    #[test]
    fn hook_rows_come_from_the_plugin_registry() {
        let table = "  NAME        KIND VERSION STATUS  DESCRIPTION\n  hookify     hook 1.0.0   disabled Rules for tool calls.\n  cf-ops      tool 1.0.0   disabled Cloudflare CLI.\n";
        let mut items = Vec::new();
        for line in table.lines() {
            let cells: Vec<&str> = line.split_whitespace().collect();
            if cells.len() < 4 || cells[1] != "hook" {
                continue;
            }
            items.push(json!({
                "id": cells[0],
                "enabled": cells[3] == "enabled",
            }));
        }
        assert_eq!(items, vec![json!({"id": "hookify", "enabled": false})]);
    }

    #[test]
    fn stats_breakdowns_read_the_ledger_shape() {
        let raw = r#"{
            "totals": {"calls": 2, "input_tokens": 1200, "output_tokens": 600, "total_tokens": 1800, "cost_usd": 0.3},
            "by_model": [{"model": "anthropic:probe", "totals": {"calls": 2, "input_tokens": 1200, "output_tokens": 600, "total_tokens": 1800, "cost_usd": 0.3}}],
            "by_day": [{"day": "2026-11-26", "totals": {"calls": 2, "input_tokens": 1200, "output_tokens": 600, "total_tokens": 1800, "cost_usd": 0.3}}]
        }"#;
        let stats: Value = serde_json::from_str(raw).unwrap();
        let daily: Vec<Value> = stats["by_day"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|day| {
                Some(json!({
                    "date": day["day"].as_str()?,
                    "tokens": day["totals"]["total_tokens"].as_u64().unwrap_or(0),
                }))
            })
            .collect();
        let model = &stats["by_model"][0];
        let description = format!(
            "{} calls · {} tokens · ${:.2}",
            model["totals"]["calls"].as_u64().unwrap_or(0),
            model["totals"]["total_tokens"].as_u64().unwrap_or(0),
            model["totals"]["cost_usd"].as_f64().unwrap_or(0.0)
        );
        assert_eq!(daily, vec![json!({"date": "2026-11-26", "tokens": 1800})]);
        assert_eq!(description, "2 calls · 1800 tokens · $0.30");
    }
}
