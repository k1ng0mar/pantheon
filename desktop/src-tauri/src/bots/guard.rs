//! Approval rules for bots: allow, ask or deny per pattern, like "Always allow" in
//! the products this follows. Deny wins over allow. A fixed list of dangerous
//! actions always asks, even when a broad allow rule matches, so "always" cannot
//! quietly cover force pushes, privilege escalation or piping downloads to a shell.

use crate::{storage::Store, AppState, Result};
use rusqlite::params;
use serde::Serialize;
use tauri::{Emitter, State};

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Rule {
    pub id: String,
    pub pattern: String,
    pub decision: String,
    pub created_at: i64,
}

#[derive(Debug, PartialEq)]
pub(crate) enum Decision {
    Allow,
    Ask,
    Deny,
}

/// Actions a rule can never auto-approve.
const ALWAYS_ASK: &[&str] = &[
    "sudo ",
    "rm -rf",
    "rm -fr",
    "git push --force",
    "git push -f",
    "| sh",
    "|sh",
    "| bash",
    "|bash",
    "mkfs",
    "dd if=",
    "chmod -r 777",
    ":(){",
    "shutdown",
    "reboot",
    "credit card",
    "card number",
    "password",
    "transfer money",
    "wire transfer",
];

/// Case-insensitive. Without `*` a pattern matches anywhere in the text; with `*` the
/// whole text must match, `*` standing for any run of characters (`npm test*`, `*deploy*`).
pub(crate) fn matches(pattern: &str, text: &str) -> bool {
    // `exact:` patterns (what "always" records) match the whole action
    // text and nothing broader: an always answer approves that action,
    // not every later action containing its first words.
    if let Some(exact) = pattern.trim().strip_prefix("exact:") {
        return exact.trim().eq_ignore_ascii_case(text.trim());
    }
    let pattern = pattern.trim().to_lowercase();
    let text = text.trim().to_lowercase();
    if pattern.is_empty() {
        return false;
    }
    if !pattern.contains('*') {
        return text.contains(&pattern);
    }
    let (p, t): (Vec<char>, Vec<char>) = (pattern.chars().collect(), text.chars().collect());
    // Greedy glob with backtracking to the last star.
    let (mut pi, mut ti, mut star, mut mark) = (0, 0, None, 0);
    while ti < t.len() {
        if pi < p.len() && p[pi] != '*' && p[pi] == t[ti] {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = ti;
            pi += 1;
        } else if let Some(position) = star {
            pi = position + 1;
            mark += 1;
            ti = mark;
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|c| *c == '*')
}

pub(crate) fn dangerous(text: &str) -> bool {
    // Normalize first: extra spaces and flag reordering (`rm -r -f`,
    // `rm  -rf`, `curl x|python`) must not slip the list.
    let lower = text.to_lowercase();
    let collapsed = lower.split_whitespace().collect::<Vec<_>>().join(" ");
    if ALWAYS_ASK.iter().any(|needle| collapsed.contains(needle)) {
        return true;
    }
    let tokens: Vec<&str> = collapsed
        .split(|c: char| c.is_whitespace() || matches!(c, ';' | '&' | '|' | '(' | ')'))
        .filter(|t| !t.is_empty())
        .collect();
    let has = |word: &str| tokens.iter().any(|t| *t == word);
    // rm with recursive and/or force flags in any spelling/order.
    if has("rm")
        && tokens.iter().any(|t| {
            t.starts_with('-') && !t.starts_with("--") && (t.contains('r') || t.contains('f'))
                || matches!(*t, "--recursive" | "--force")
        })
    {
        return true;
    }
    if has("sudo") || has("mkfs") || has("shutdown") || has("reboot") {
        return true;
    }
    // Piping into an interpreter, however spaced.
    if collapsed.contains('|')
        && [
            "sh", "bash", "zsh", "python", "python3", "perl", "ruby", "node",
        ]
        .iter()
        .any(|w| has(w))
    {
        return true;
    }
    // Force push in any flag spelling.
    if collapsed.contains("git push")
        && tokens
            .iter()
            .any(|t| matches!(*t, "-f" | "--force" | "--force-with-lease") || t.starts_with('+'))
    {
        return true;
    }
    false
}

pub(crate) fn rules(store: &Store, bot_id: &str) -> Result<Vec<Rule>> {
    let conn = store.conn();
    let mut statement = conn.prepare("SELECT id,pattern,decision,created_at FROM bot_rules WHERE bot_id=?1 ORDER BY created_at").map_err(|e| e.to_string())?;
    let rows = statement
        .query_map([bot_id], |r| {
            Ok(Rule {
                id: r.get(0)?,
                pattern: r.get(1)?,
                decision: r.get(2)?,
                created_at: r.get(3)?,
            })
        })
        .map_err(|e| e.to_string())?;
    rows.collect::<rusqlite::Result<_>>()
        .map_err(|e| e.to_string())
}

/// "Always allow" rules expire after 90 days: consent given once must
/// not silently cover the same text forever. Deny rules never expire -
/// lapsing a refusal would weaken the guard. An expired allow falls
/// back to Ask, where the operator can grant it again.
const ALLOW_RULE_TTL_MS: i64 = 90 * 24 * 60 * 60 * 1000;

fn allow_rule_live(rule: &Rule, now: i64) -> bool {
    rule.decision == "allow" && now.saturating_sub(rule.created_at) <= ALLOW_RULE_TTL_MS
}

pub(crate) fn decide(store: &Store, bot_id: &str, text: &str) -> Result<Decision> {
    let rules = rules(store, bot_id)?;
    let now = crate::storage::now();
    if rules
        .iter()
        .any(|rule| rule.decision == "deny" && matches(&rule.pattern, text))
    {
        return Ok(Decision::Deny);
    }
    if dangerous(text) {
        return Ok(Decision::Ask);
    }
    if rules
        .iter()
        .any(|rule| allow_rule_live(rule, now) && matches(&rule.pattern, text))
    {
        return Ok(Decision::Allow);
    }
    Ok(Decision::Ask)
}

/// The rule pattern for an "always" answer: the exact action text,
/// or `None` when no rule may be derived from it. The approval text is
/// agent-authored, so a first-words wildcard would let a benign label
/// auto-approve materially broader later actions (`npm test && <x>`,
/// anything containing "bash"). Shell operators, dangerous actions,
/// multi-line text, and generic one-word labels never become rules;
/// the one-time grant still stands.
pub(crate) fn pattern_for(text: &str) -> Option<String> {
    let line = text.trim();
    if line.is_empty() || line.contains('\n') || line.chars().count() > 200 {
        return None;
    }
    if dangerous(line)
        || line.contains("&&")
        || line.contains("||")
        || line.contains(';')
        || line.contains('|')
        || line.contains('`')
        || line.contains("$(")
        || line.contains('>')
        || line.contains('<')
    {
        return None;
    }
    let words: Vec<&str> = line.split_whitespace().collect();
    const GENERIC: &[&str] = &[
        "bash", "sh", "zsh", "shell", "run", "execute", "command", "allow", "approve", "yes", "ok",
        "do", "make", "open", "use",
    ];
    if words.len() < 2 || GENERIC.contains(&words[0].to_lowercase().as_str()) {
        return None;
    }
    Some(format!("exact:{line}"))
}

pub(crate) fn add_rule(store: &Store, bot_id: &str, pattern: &str, decision: &str) -> Result<Rule> {
    let pattern = pattern.trim().chars().take(200).collect::<String>();
    if pattern.trim_matches('*').trim().len() < 2 {
        return Err("A rule needs a pattern of at least two characters.".into());
    }
    if !matches!(decision, "allow" | "ask" | "deny") {
        return Err("A rule allows, asks or denies.".into());
    }
    super::get(store, bot_id)?;
    let id = crate::storage::id();
    let now = crate::storage::now();
    store
        .conn()
        .execute(
            "INSERT INTO bot_rules(id,bot_id,pattern,decision,created_at) VALUES(?1,?2,?3,?4,?5)",
            params![id, bot_id, pattern, decision, now],
        )
        .map_err(|e| e.to_string())?;
    super::log(
        store,
        bot_id,
        "rule",
        &format!("Rule: {decision} \"{pattern}\""),
        serde_json::json!({}),
    )?;
    Ok(Rule {
        id,
        pattern,
        decision: decision.into(),
        created_at: now,
    })
}

pub(crate) fn delete_rule(store: &Store, bot_id: &str, id: &str) -> Result<()> {
    store
        .conn()
        .execute(
            "DELETE FROM bot_rules WHERE id=?1 AND bot_id=?2",
            params![id, bot_id],
        )
        .map_err(|e| e.to_string())?;
    Ok(())
}

#[tauri::command]
pub async fn bot_rule_add(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    bot_id: String,
    pattern: String,
    decision: String,
) -> Result<Rule> {
    let rule = add_rule(
        &*state.store.lock().map_err(|e| e.to_string())?,
        &bot_id,
        &pattern,
        &decision,
    )?;
    let _ = app.emit("bots-changed", ());
    Ok(rule)
}

#[tauri::command]
pub async fn bot_rule_delete(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    bot_id: String,
    rule_id: String,
) -> Result<()> {
    delete_rule(
        &*state.store.lock().map_err(|e| e.to_string())?,
        &bot_id,
        &rule_id,
    )?;
    let _ = app.emit("bots-changed", ());
    Ok(())
}
