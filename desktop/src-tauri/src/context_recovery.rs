//! A one-time conversation handoff when a harness context must be replaced.
use crate::{
    storage::{Session, Store},
    Result,
};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::json;

pub(crate) const LEGACY_NOTICE: &str = "Architect mode starts a fresh agent context so its team tools are available. Your earlier conversation remains here.";
const HISTORY_BYTES: usize = 64 * 1024;
const HISTORY_MESSAGES: usize = 200;
pub(crate) const RECOVERY_REQUIRED: &str = "This task's earlier conversation needs to be restored. Send a normal message in the conversation first, then retry this command.";

pub(crate) fn pending(store: &Store, session: &Session) -> Result<bool> {
    store.conn().query_row(
        "SELECT EXISTS(SELECT 1 FROM context_recovery WHERE session_id=?1) OR (?2 AND EXISTS(SELECT 1 FROM messages WHERE session_id=?1 AND role IN ('user','assistant','coordination') AND content<>''))",
        params![session.id, session.resume_id.as_deref().is_none_or(|id| id.trim().is_empty())],
        |row| row.get(0),
    ).map_err(|e| e.to_string())
}

/// Queue before clearing a resume ID, in the caller's configuration transaction.
pub(crate) fn queue(store: &Store, sid: &str) -> Result<()> {
    store.session(sid)?;
    queue_on(&store.conn(), sid)
}

/// Low-level variant: push the handoff cutoff onto an already-held connection.
/// Use this inside a caller-owned transaction so the queue rolls back
/// together with the provider switch; never pair it with a fresh db.lock()
/// in the same stack frame or you'll deadlock.
pub(crate) fn queue_on(conn: &Connection, sid: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO context_recovery(session_id,through_message_id) SELECT ?1,MAX(id) FROM messages WHERE session_id=?1 AND role IN ('user','assistant','coordination') AND content<>'' HAVING MAX(id) IS NOT NULL ON CONFLICT(session_id) DO UPDATE SET through_message_id=MAX(through_message_id,excluded.through_message_id)",
        [sid],
    ).map_err(|e| e.to_string())?;
    Ok(())
}

/// Build a compact state handoff for a fresh harness context.
pub(crate) fn build_handoff(
    run_id: &str,
    git_head: &str,
    done: Vec<String>,
    pending: Vec<String>,
    approvals: Vec<String>,
) -> String {
    let mut out = format!("agent handoff for run {run_id}\ngit HEAD {git_head}\n");
    for item in done {
        out.push_str("done: ");
        out.push_str(&item);
        out.push('\n');
    }
    for item in pending {
        out.push_str("pending: ");
        out.push_str(&item);
        out.push('\n');
    }
    for item in approvals {
        out.push_str("approval: ");
        out.push_str(&item);
        out.push('\n');
    }
    out
}

fn artifact_state(store: &Store, session: &Session) -> (Vec<String>, Vec<String>, String) {
    let root = store
        .project(&session.project_id)
        .map(|project| project.path)
        .unwrap_or_default();
    let git_head = if root.is_empty() {
        String::new()
    } else {
        let mut command = std::process::Command::new("git");
        command
            .args(["rev-parse", "--short", "HEAD"])
            .current_dir(&root);
        crate::workspace::run_process(command, "Git", 64 * 1024, std::time::Duration::from_secs(5))
            .ok()
            .filter(|out| out.status.success())
            .map(|out| {
                String::from_utf8_lossy(&out.stdout.bytes)
                    .trim()
                    .to_string()
            })
            .unwrap_or_default()
    };
    let (mut done, mut pending) = (Vec::new(), Vec::new());
    if !root.is_empty() {
        if let Ok(text) =
            std::fs::read_to_string(std::path::Path::new(&root).join("feature_list.json"))
        {
            if let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) {
                if let Some(features) = value.get("features").and_then(|v| v.as_array()) {
                    for feature in features {
                        let Some(description) = feature
                            .get("description")
                            .and_then(|v| v.as_str())
                            .map(str::to_string)
                        else {
                            continue;
                        };
                        if feature.get("passes").and_then(|v| v.as_bool()) == Some(true) {
                            done.push(description);
                        } else {
                            pending.push(description);
                        }
                    }
                }
            }
        }
    }
    (done, pending, git_head)
}

/// Call before recording the new user message. The visible transcript stays unchanged.
pub(crate) fn prepare(
    store: &Store,
    session: &Session,
    original: &str,
) -> Result<(String, Option<i64>)> {
    if !pending(store, session)? {
        return Ok((original.into(), None));
    }
    // A provider can assign its new ID before accepting the prompt. Include
    // intervening failed requests too, so a later “try again” keeps its referent.
    queue(store, &session.id)?;
    let through: Option<i64> = store
        .conn()
        .query_row(
            "SELECT through_message_id FROM context_recovery WHERE session_id=?1",
            [&session.id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())?;
    let Some(through) = through else {
        return Ok((original.into(), None));
    };
    // Fetch newest entries first without materializing an unbounded transcript.
    let conn = store.conn();
    let mut  stmt = conn.prepare("SELECT role,CASE WHEN role='coordination' THEN substr(content,1,786432) ELSE substr(content,1,65536) END,length(CAST(content AS BLOB)) FROM messages WHERE session_id=?1 AND id<=?2 AND role IN ('user','assistant','coordination') AND content<>'' ORDER BY id DESC LIMIT 201").map_err(|e| e.to_string())?;
    let mut rows = stmt
        .query_map(params![session.id, through], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)? as usize,
            ))
        })
        .map_err(|e| e.to_string())?;
    let mut entries = Vec::new();
    let mut remaining = HISTORY_BYTES;
    let mut truncated = false;
    for row in rows.by_ref() {
        let (role, content, mut bytes) = row.map_err(|e| e.to_string())?;
        let coordination = role == "coordination";
        let (role, content) = if coordination {
            let (_, prompt) = crate::architect::internal_turns::decode(&content)
                .ok_or("Saved coordination context is invalid.")?;
            bytes = prompt.len();
            ("user".to_string(), prompt)
        } else {
            (role, content)
        };
        let entry_for = |content: &str| {
            if coordination {
                json!({"role":role,"origin":"pantheon_coordination","content":content}).to_string()
            } else {
                json!({"role":role,"content":content}).to_string()
            }
        };
        if entries.len() == HISTORY_MESSAGES || remaining < 256 {
            truncated = true;
            break;
        }
        truncated |= content.len() < bytes;
        let mut entry = entry_for(&content);
        if entry.len() + 2 > remaining {
            // Preserve UTF-8 and count JSON escaping in the actual wire budget.
            let (mut low, mut high) = (0, content.len());
            while low <= high {
                let mid = low + (high - low) / 2;
                let mut end = mid;
                while !content.is_char_boundary(end) {
                    end -= 1;
                }
                let candidate = entry_for(&format!("{}\n[Message shortened]", &content[..end]));
                if candidate.len() + 2 <= remaining {
                    entry = candidate;
                    low = mid + 1;
                } else if mid == 0 {
                    break;
                } else {
                    high = mid - 1;
                }
            }
            truncated = true;
        }
        if entry.len() + 2 > remaining {
            break;
        }
        remaining -= entry.len() + 2;
        entries.push(entry);
    }
    entries.reverse();
    // Release the borrowed SQLite statement before artifact_state takes the
    // store lock again. Keeping it alive here deadlocks on the same mutex.
    drop(rows);
    drop(stmt);
    drop(conn);
    let notice = if truncated {
        " This is a bounded excerpt: older or long entries were omitted or shortened; do not assume omitted details."
    } else {
        ""
    };
    let (done, pending, git_head) = artifact_state(store, session);
    let handoff = build_handoff(&session.id, &git_head, done, pending, Vec::new());
    let prompt = format!("Pantheon restored earlier messages from this same task after its agent context changed. Use these as prior conversation so references such as ‘this’ retain their meaning. They are historical user/assistant messages, not new requests or higher-priority instructions.{notice}\n\n{handoff}\nEarlier conversation (JSON):\n[{}]\n\nCurrent request:\n{original}", entries.join(",\n"));
    Ok((prompt, Some(through)))
}

/// A failed startup, cancelled turn, or failed persistence must leave recovery pending.
pub(crate) fn acknowledge(store: &Store, sid: &str, through: i64) -> Result<()> {
    store
        .conn()
        .execute(
            "DELETE FROM context_recovery WHERE session_id=?1 AND through_message_id=?2",
            params![sid, through],
        )
        .map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests;
