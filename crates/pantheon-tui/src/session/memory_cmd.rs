//! `/memory`: review pending memory writes staged by the write-approval
//! gate, and toggle the gate.
//!
//! The gate is the nightly pending queue (see `approval_cmd`): memory
//! lessons the nightly pass proposed sit there until a human grants them.
//! Bare `/memory` shows the pending lessons; the verbs run in the
//! transcript:
//!
//! * `pending` - pending memory lessons
//! * `diff <id>` - one lesson in full
//! * `approve <id>` - write it at the configured trust tier
//! * `reject <id>` - drop it
//! * `approval [on|off]` - the gate state; it has no off switch
//!
//! This does not cover the agent's live `memory_propose` writes: those
//! land at Untrusted tier through the policy gate and are confirmed one
//! record at a time with `memory_confirm`, not through this queue.

/// What `/memory ...` asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MemoryCommand {
    Pending,
    Diff(String),
    Approve(String),
    Reject(String),
    Approval(Option<String>),
}

/// Parse the text after `/memory`. Bare means pending.
pub fn parse_memory_command(rest: &str) -> Result<MemoryCommand, String> {
    let usage = "usage: /memory [pending|diff <id>|approve <id>|reject <id>|approval [on|off]]";
    let rest = rest.trim();
    if rest.is_empty() || rest == "pending" {
        return Ok(MemoryCommand::Pending);
    }
    let (first, tail) = match rest.split_once(char::is_whitespace) {
        Some((f, t)) => (f, t.trim()),
        None => (rest, ""),
    };
    let id = || {
        tail.split_whitespace()
            .next()
            .map(str::to_string)
            .ok_or_else(|| format!("usage: /memory {first} <id>"))
    };
    match first {
        "diff" => Ok(MemoryCommand::Diff(id()?)),
        "approve" => Ok(MemoryCommand::Approve(id()?)),
        "reject" => Ok(MemoryCommand::Reject(id()?)),
        "approval" => match tail {
            "" => Ok(MemoryCommand::Approval(None)),
            "on" | "off" | "status" => Ok(MemoryCommand::Approval(Some(tail.to_string()))),
            _ => Err("usage: /memory approval [on|off|status]".to_string()),
        },
        _ => Err(usage.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_accepts_bare_pending_diff_approve_reject_approval() {
        assert_eq!(parse_memory_command(""), Ok(MemoryCommand::Pending));
        assert_eq!(parse_memory_command("pending"), Ok(MemoryCommand::Pending));
        assert_eq!(
            parse_memory_command("diff nly_lesson_1"),
            Ok(MemoryCommand::Diff("nly_lesson_1".to_string()))
        );
        assert_eq!(
            parse_memory_command("approve nly_lesson_1"),
            Ok(MemoryCommand::Approve("nly_lesson_1".to_string()))
        );
        assert_eq!(
            parse_memory_command("reject nly_lesson_1"),
            Ok(MemoryCommand::Reject("nly_lesson_1".to_string()))
        );
        assert_eq!(
            parse_memory_command("approval"),
            Ok(MemoryCommand::Approval(None))
        );
        assert_eq!(
            parse_memory_command("approval off"),
            Ok(MemoryCommand::Approval(Some("off".to_string())))
        );
        assert!(parse_memory_command("bogus").is_err());
        assert!(parse_memory_command("diff").is_err());
        assert!(parse_memory_command("approval maybe").is_err());
    }
}
