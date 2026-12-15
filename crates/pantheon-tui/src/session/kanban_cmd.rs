//! `/kanban`: drive the multi-profile, multi-project board without
//! leaving chat.
//!
//! Boards are collaborations in the collaboration store
//! (`collaboration.db`); tasks are its agent tasks; comments are its
//! agent messages. Nothing here is a stand-in: every verb reads or
//! writes that store, and a verb the store cannot do says so instead
//! of inventing a result. A board is one collaboration, so
//! multi-project means several boards, and multi-profile means tasks
//! assigned across the declared profiles.
//!
//! The board picked with `boards switch` (or `--board`) lives in the
//! session only, like the session-only tool toggles: it dies with the
//! TUI instead of being written anywhere durable.

use super::cron_cmd::split_quoted;
use pantheon_api::logging::now_ms;
use pantheon_storage::collaboration::{
    AgentTask, Collaboration, CollaborationStore, MessageKind, TaskStatus,
};

/// What `/kanban ...` asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KanbanCommand {
    List {
        board: Option<String>,
    },
    Show(String),
    Create {
        title: String,
        assignee: Option<String>,
        board: Option<String>,
    },
    Comment {
        id: String,
        text: String,
    },
    Unblock(String),
    Dispatch {
        id: Option<String>,
        assignee: Option<String>,
        board: Option<String>,
    },
    BoardsList,
    BoardsCreate {
        slug: String,
        objective: String,
    },
    BoardsSwitch(String),
}

const USAGE: &str = "usage: /kanban [list] | /kanban show <id> | /kanban create \"title\" [--assignee <profile>] | /kanban comment <id> \"text\" | /kanban unblock <id> | /kanban dispatch [<id> --assignee <profile>] | /kanban boards list|create <slug> [\"objective\"]|switch <slug> | /kanban --board <slug> <action>";

/// Parse the text after `/kanban`. A leading `--board <slug>` applies
/// to the action that follows it.
pub fn parse_kanban_command(rest: &str) -> Result<KanbanCommand, String> {
    let mut tokens = split_quoted(rest);
    let mut board: Option<String> = None;
    if tokens.first().map(String::as_str) == Some("--board") {
        let Some(slug) = tokens.get(1).cloned() else {
            return Err("usage: /kanban --board <slug> <action>".to_string());
        };
        board = Some(slug);
        tokens.drain(..2);
    }
    let Some(verb) = tokens.first().map(String::as_str) else {
        return Ok(KanbanCommand::List { board });
    };
    match verb {
        "list" => {
            if tokens.len() > 1 {
                return Err(USAGE.to_string());
            }
            Ok(KanbanCommand::List { board })
        }
        "show" => match tokens.get(1) {
            Some(id) if tokens.len() == 2 => Ok(KanbanCommand::Show(id.clone())),
            _ => Err("usage: /kanban show <id>".to_string()),
        },
        "create" => parse_create(&tokens[1..], board),
        "comment" => match tokens.get(1) {
            Some(id) if tokens.len() > 2 => Ok(KanbanCommand::Comment {
                id: id.clone(),
                text: tokens[2..].join(" "),
            }),
            _ => Err("usage: /kanban comment <id> \"text\"".to_string()),
        },
        "unblock" => match tokens.get(1) {
            Some(id) if tokens.len() == 2 => Ok(KanbanCommand::Unblock(id.clone())),
            _ => Err("usage: /kanban unblock <id>".to_string()),
        },
        "dispatch" => parse_dispatch(&tokens[1..], board),
        "boards" => parse_boards(&tokens[1..]),
        _ => Err(USAGE.to_string()),
    }
}

fn parse_create(tokens: &[String], board: Option<String>) -> Result<KanbanCommand, String> {
    let mut title_words: Vec<String> = Vec::new();
    let mut assignee: Option<String> = None;
    let mut i = 0;
    while i < tokens.len() {
        if tokens[i] == "--assignee" {
            match tokens.get(i + 1) {
                Some(a) if !a.starts_with("--") => {
                    assignee = Some(a.clone());
                    i += 2;
                }
                _ => return Err("--assignee needs a profile name".to_string()),
            }
        } else if tokens[i].starts_with("--") {
            return Err(format!("unknown flag '{}' ({USAGE})", tokens[i]));
        } else {
            title_words.push(tokens[i].clone());
            i += 1;
        }
    }
    let title = title_words.join(" ");
    if title.trim().is_empty() {
        return Err("usage: /kanban create \"title\" [--assignee <profile>]".to_string());
    }
    Ok(KanbanCommand::Create {
        title,
        assignee,
        board,
    })
}

fn parse_dispatch(tokens: &[String], board: Option<String>) -> Result<KanbanCommand, String> {
    if tokens.is_empty() {
        return Ok(KanbanCommand::Dispatch {
            id: None,
            assignee: None,
            board,
        });
    }
    let id = tokens[0].clone();
    let mut assignee: Option<String> = None;
    let mut i = 1;
    while i < tokens.len() {
        if tokens[i] == "--assignee" {
            match tokens.get(i + 1) {
                Some(a) if !a.starts_with("--") => {
                    assignee = Some(a.clone());
                    i += 2;
                }
                _ => return Err("--assignee needs a profile name".to_string()),
            }
        } else {
            return Err("usage: /kanban dispatch [<id> --assignee <profile>]".to_string());
        }
    }
    Ok(KanbanCommand::Dispatch {
        id: Some(id),
        assignee,
        board,
    })
}

fn parse_boards(tokens: &[String]) -> Result<KanbanCommand, String> {
    match tokens.first().map(String::as_str) {
        Some("list") if tokens.len() == 1 => Ok(KanbanCommand::BoardsList),
        Some("create") => {
            let Some(slug) = tokens.get(1).cloned() else {
                return Err("usage: /kanban boards create <slug> [\"objective\"]".to_string());
            };
            let objective = if tokens.len() > 2 {
                tokens[2..].join(" ")
            } else {
                slug.clone()
            };
            Ok(KanbanCommand::BoardsCreate { slug, objective })
        }
        Some("switch") => match tokens.get(1) {
            Some(slug) if tokens.len() == 2 => Ok(KanbanCommand::BoardsSwitch(slug.clone())),
            _ => Err("usage: /kanban boards switch <slug>".to_string()),
        },
        _ => Err("usage: /kanban boards list|create <slug>|switch <slug>".to_string()),
    }
}

/// The profile speaking: the TUI's current variant first, then the
/// session agent's profile, then `anonymous` when there is none.
/// The store requires a slug for origin and sender, and all three
/// sources are slugs (or blank, which falls through).
pub fn current_profile_name(variant: &str, agent_name: Option<&str>) -> String {
    let v = variant.trim();
    if !v.is_empty() {
        return v.to_string();
    }
    match agent_name {
        Some(n) if !n.trim().is_empty() => n.trim().to_string(),
        _ => "anonymous".to_string(),
    }
}

/// Active boards, oldest first.
pub fn list_boards(store: &CollaborationStore) -> Result<Vec<Collaboration>, String> {
    store.active_collaborations().map_err(|e| e.cause)
}

/// Tasks on one board, oldest first.
pub fn board_tasks(store: &CollaborationStore, board: &str) -> Result<Vec<AgentTask>, String> {
    store.tasks_in_collaboration(board).map_err(|e| e.cause)
}

/// Tasks grouped by board: one entry per active board, in board order.
pub fn all_board_tasks(
    store: &CollaborationStore,
) -> Result<Vec<(Collaboration, Vec<AgentTask>)>, String> {
    let mut out = Vec::new();
    for board in list_boards(store)? {
        let tasks = board_tasks(store, &board.collaboration_id)?;
        out.push((board, tasks));
    }
    Ok(out)
}

/// Create a board. The coordinator is the profile speaking.
pub fn create_board(
    store: &CollaborationStore,
    slug: &str,
    coordinator: &str,
    objective: &str,
) -> Result<Collaboration, String> {
    store
        .create_collaboration(slug, coordinator, objective)
        .map_err(|e| e.cause)
}

/// Create a task on a board. The id is minted `t_<millis>` with a
/// numeric suffix on collision, so two fast creates never share an id.
pub fn create_task(
    store: &CollaborationStore,
    board: &str,
    origin: &str,
    assignee: Option<&str>,
    title: &str,
) -> Result<AgentTask, String> {
    let mut n = 0;
    loop {
        let id = if n == 0 {
            format!("t_{}", now_ms())
        } else {
            format!("t_{}-{n}", now_ms())
        };
        if store.task(&id).map_err(|e| e.cause)?.is_none() {
            return store
                .create_task(&id, Some(board), origin, assignee, None, title)
                .map_err(|e| e.cause);
        }
        n += 1;
    }
}

/// Record a comment on a task as a note from `sender` to the assignee
/// (or the task's origin, or the board's coordinator). The store
/// refuses a note addressed to the sender, so when every candidate is
/// the sender the comment cannot be recorded and that is reported
/// instead of silently dropped.
pub fn comment_on_task(
    store: &CollaborationStore,
    task: &AgentTask,
    sender: &str,
    text: &str,
) -> Result<(), String> {
    let mut candidates: Vec<String> = Vec::new();
    if let Some(a) = &task.assigned_agent {
        candidates.push(a.clone());
    }
    candidates.push(task.origin_agent.clone());
    if let Some(board_id) = &task.collaboration_id {
        if let Ok(Some(board)) = store.collaboration(board_id) {
            candidates.push(board.coordinator);
        }
    }
    let recipient = candidates.into_iter().find(|c| c != sender);
    let Some(recipient) = recipient else {
        return Err(
            "cannot record that comment: the note would be addressed to yourself, and the store refuses self-addressed notes".to_string(),
        );
    };
    let message_id = format!("m_{}", now_ms());
    store
        .record_message(
            &message_id,
            task.collaboration_id.as_deref(),
            Some(&task.task_id),
            None,
            sender,
            &recipient,
            MessageKind::Note,
            text,
        )
        .map_err(|e| e.cause)?;
    Ok(())
}

/// Move a blocked task back to running. Anything else is reported
/// with its real status, not forced.
pub fn unblock_task(store: &CollaborationStore, id: &str) -> Result<AgentTask, String> {
    let Some(task) = store.task(id).map_err(|e| e.cause)? else {
        return Err(format!("no task {id}"));
    };
    if task.status != TaskStatus::Blocked {
        return Err(format!(
            "{} is {}, not blocked",
            task.task_id,
            task.status.as_str()
        ));
    }
    store
        .transition(id, None, TaskStatus::Running, None, None)
        .map_err(|e| e.to_string())
}

/// Hand a task to a profile: the dispatch. Pending becomes assigned;
/// a task already in flight keeps its status and only changes owner.
pub fn dispatch_task(
    store: &CollaborationStore,
    id: &str,
    assignee: &str,
) -> Result<AgentTask, String> {
    store.assign(id, None, assignee).map_err(|e| e.to_string())
}

/// Pending tasks with no assignee on one board (or every board when
/// `board` is None): the work waiting for a dispatch.
pub fn pending_unassigned(
    store: &CollaborationStore,
    board: Option<&str>,
) -> Result<Vec<AgentTask>, String> {
    let mut out = Vec::new();
    match board {
        Some(b) => {
            for t in board_tasks(store, b)? {
                if t.status == TaskStatus::Pending && t.assigned_agent.is_none() {
                    out.push(t);
                }
            }
        }
        None => {
            for (_, tasks) in all_board_tasks(store)? {
                for t in tasks {
                    if t.status == TaskStatus::Pending && t.assigned_agent.is_none() {
                        out.push(t);
                    }
                }
            }
        }
    }
    Ok(out)
}

/// One task line: id, status, assignee, objective.
pub fn render_task_line(task: &AgentTask) -> String {
    let assignee = task
        .assigned_agent
        .clone()
        .unwrap_or_else(|| "unassigned".to_string());
    format!(
        "  {} [{}] {}: {}",
        task.task_id,
        task.status.as_str(),
        assignee,
        task.objective.chars().take(70).collect::<String>()
    )
}

/// A board's tasks as status lines.
pub fn render_board(board: &Collaboration, tasks: &[AgentTask]) -> Vec<String> {
    let mut out = vec![format!(
        "board {}: {} ({} task(s))",
        board.collaboration_id,
        board.objective,
        tasks.len()
    )];
    if tasks.is_empty() {
        out.push("  no tasks yet".to_string());
    } else {
        for t in tasks {
            out.push(render_task_line(t));
        }
    }
    out
}

/// One task in full, with its comments oldest first.
pub fn render_task_detail(
    task: &AgentTask,
    messages: &[pantheon_storage::collaboration::AgentMessage],
) -> Vec<String> {
    let mut out = vec![
        format!("{} [{}]", task.task_id, task.status.as_str()),
        format!("  objective: {}", task.objective),
        format!("  from: {}", task.origin_agent),
        format!(
            "  assigned: {}",
            task.assigned_agent
                .clone()
                .unwrap_or_else(|| "nobody".to_string())
        ),
    ];
    if let Some(board) = &task.collaboration_id {
        out.push(format!("  board: {board}"));
    }
    if let Some(result) = &task.result {
        out.push(format!("  result: {result}"));
    }
    if let Some(error) = &task.error {
        out.push(format!("  error: {error}"));
    }
    if messages.is_empty() {
        out.push("  comments: none".to_string());
    } else {
        out.push(format!("  comments ({}):", messages.len()));
        for m in messages.iter().take(10) {
            out.push(format!("    {}: {}", m.sender, m.content));
        }
        if messages.len() > 10 {
            out.push(format!("    ... and {} more", messages.len() - 10));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use pantheon_storage::collaboration::CollaborationStore;

    fn store(name: &str) -> (CollaborationStore, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "pantheon-kanban-test-{}-{name}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("collaboration.db");
        (CollaborationStore::open(&db).unwrap(), dir)
    }

    #[test]
    fn parse_accepts_the_full_surface() {
        assert_eq!(
            parse_kanban_command(""),
            Ok(KanbanCommand::List { board: None })
        );
        assert_eq!(
            parse_kanban_command("--board web list"),
            Ok(KanbanCommand::List {
                board: Some("web".to_string())
            })
        );
        assert_eq!(
            parse_kanban_command("show t_abc"),
            Ok(KanbanCommand::Show("t_abc".to_string()))
        );
        assert_eq!(
            parse_kanban_command("create \"ship the site\" --assignee atlas"),
            Ok(KanbanCommand::Create {
                title: "ship the site".to_string(),
                assignee: Some("atlas".to_string()),
                board: None,
            })
        );
        assert_eq!(
            parse_kanban_command("comment t_abc \"looks good\""),
            Ok(KanbanCommand::Comment {
                id: "t_abc".to_string(),
                text: "looks good".to_string(),
            })
        );
        assert_eq!(
            parse_kanban_command("unblock t_abc"),
            Ok(KanbanCommand::Unblock("t_abc".to_string()))
        );
        assert_eq!(
            parse_kanban_command("dispatch"),
            Ok(KanbanCommand::Dispatch {
                id: None,
                assignee: None,
                board: None,
            })
        );
        assert_eq!(
            parse_kanban_command("dispatch t_abc --assignee atlas"),
            Ok(KanbanCommand::Dispatch {
                id: Some("t_abc".to_string()),
                assignee: Some("atlas".to_string()),
                board: None,
            })
        );
        assert_eq!(
            parse_kanban_command("boards list"),
            Ok(KanbanCommand::BoardsList)
        );
        assert_eq!(
            parse_kanban_command("boards create web \"Website work\""),
            Ok(KanbanCommand::BoardsCreate {
                slug: "web".to_string(),
                objective: "Website work".to_string(),
            })
        );
        assert_eq!(
            parse_kanban_command("boards switch web"),
            Ok(KanbanCommand::BoardsSwitch("web".to_string()))
        );
    }

    #[test]
    fn parse_refuses_bad_forms() {
        assert!(parse_kanban_command("frobnicate").is_err());
        assert!(parse_kanban_command("show").is_err());
        assert!(parse_kanban_command("create").is_err());
        assert!(parse_kanban_command("comment t_abc").is_err());
        assert!(parse_kanban_command("boards").is_err());
        assert!(parse_kanban_command("--board").is_err());
    }

    #[test]
    fn current_profile_prefers_variant_then_agent_then_anonymous() {
        assert_eq!(current_profile_name("atlas", Some("other")), "atlas");
        assert_eq!(current_profile_name("", Some("other")), "other");
        assert_eq!(current_profile_name("", None), "anonymous");
    }

    #[test]
    fn board_task_comment_unblock_dispatch_round_trip() {
        let (s, dir) = store("roundtrip");
        create_board(&s, "web", "atlas", "Website work").unwrap();
        assert_eq!(list_boards(&s).unwrap().len(), 1);
        // Assignee differs from the commenter: the store refuses
        // self-addressed notes (see comment_to_self_is_refused_not_dropped).
        let task = create_task(&s, "web", "atlas", Some("beta"), "ship the site").unwrap();
        assert!(task.task_id.starts_with("t_"));
        assert_eq!(task.status, TaskStatus::Assigned);
        comment_on_task(&s, &task, "atlas", "design is ready").unwrap();
        let messages = s.messages_for_task(&task.task_id).unwrap();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].content, "design is ready");
        let detail = render_task_detail(&task, &messages);
        assert!(detail.iter().any(|l| l.contains("ship the site")));
        assert!(detail.iter().any(|l| l.contains("design is ready")));
        // Blocked then unblocked: the transition table only allows
        // Assigned -> Blocked, so go through it in order.
        let blocked = s
            .transition(&task.task_id, None, TaskStatus::Blocked, None, None)
            .unwrap();
        assert_eq!(blocked.status, TaskStatus::Blocked);
        let running = unblock_task(&s, &task.task_id).unwrap();
        assert_eq!(running.status, TaskStatus::Running);
        assert!(unblock_task(&s, &task.task_id).is_err());
        // Dispatch reassigns to another profile.
        let reassigned = dispatch_task(&s, &task.task_id, "atlas").unwrap();
        assert_eq!(reassigned.assigned_agent.as_deref(), Some("atlas"));
        // Pending unassigned work is what bare dispatch reports.
        let pending = create_task(&s, "web", "atlas", None, "triage inbox").unwrap();
        assert_eq!(pending.status, TaskStatus::Pending);
        let waiting = pending_unassigned(&s, Some("web")).unwrap();
        assert_eq!(waiting.len(), 1);
        assert_eq!(waiting[0].task_id, pending.task_id);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn comment_to_self_is_refused_not_dropped() {
        let (s, dir) = store("selfcomment");
        create_board(&s, "web", "atlas", "Website work").unwrap();
        let task = create_task(&s, "web", "atlas", None, "solo work").unwrap();
        let err = comment_on_task(&s, &task, "atlas", "note to self").unwrap_err();
        assert!(err.contains("yourself"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
