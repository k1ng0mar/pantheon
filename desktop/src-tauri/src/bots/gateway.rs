//! Routes inbound messages to bot conversations and sends replies back. A message
//! becomes a turn in the thread's Pantheon task; when the task is busy it waits in
//! the task's durable queue and is sent natively after the run, so bots keep working
//! with the window closed. Approvals asked during a run go to the same thread.

use super::{brief, channels, guard, owner_of, Bot};
use crate::{message_queue, storage::Store, AppState, Result};
use serde_json::json;
#[cfg(test)]
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Mutex;
use tauri::{Emitter, Manager};

/// A message for a bot from the desktop, the web UI or a chat channel.
#[derive(Debug, Clone)]
pub(crate) struct Inbound {
    pub bot_id: String,
    pub channel_id: String,
    pub thread: String,
    pub sender_id: String,
    pub sender_name: String,
    pub text: String,
    /// The desktop app and the bot's own schedules; channel senders are checked by pairing.
    pub trusted: bool,
    /// True for a private (1:1) chat. Approvals are never posted to,
    /// or decided from, a group chat other members can read.
    pub private: bool,
}

pub(crate) const NOTHING: &str = "NOTHING_TO_REPORT";
const MAX_INBOUND: usize = 32 * 1024;

/// Approvals waiting on a reply, per task: (request ID, action,
/// chat-answerable) in arrival order. Not chat-answerable when the
/// prompt could not show the full action (group chat, or too long):
/// those are decided in the desktop app, where the full text shows.
type Pending = Mutex<HashMap<String, Vec<(String, String, bool)>>>;
fn pending() -> &'static Pending {
    static PENDING: std::sync::OnceLock<Pending> = std::sync::OnceLock::new();
    PENDING.get_or_init(Default::default)
}

/// Whether each bot task's thread is a private chat, learned from
/// inbound messages. In-memory like `pending` itself: a restart drops
/// both, and unknown reads as group (the safe side).
fn thread_private() -> &'static Mutex<HashMap<String, bool>> {
    static PRIVATE: std::sync::OnceLock<Mutex<HashMap<String, bool>>> = std::sync::OnceLock::new();
    PRIVATE.get_or_init(Default::default)
}

/// What an inbound text asks for, before it is treated as a message to the agent.
#[derive(Debug, PartialEq)]
pub(crate) enum Command {
    Stop,
    Help,
    Status,
    SetHome,
    NewThread,
    Approve(bool, bool),
    Message,
}

pub(crate) fn parse_command(text: &str, has_pending_approval: bool) -> Command {
    // Telegram groups address commands as `/status@BotName`; the suffix
    // is addressing, not part of the command, on every channel.
    let text = text.trim();
    let text = match text.split_once('@') {
        Some((head, _)) if head.starts_with('/') && !head.contains(char::is_whitespace) => head,
        _ => text,
    };
    let word = text.trim_end_matches(['.', '!']).to_lowercase();
    match word.as_str() {
        "/stop" | "stop!" => Command::Stop,
        "/help" => Command::Help,
        "/status" => Command::Status,
        "/sethome" => Command::SetHome,
        "/new" | "/reset" => Command::NewThread,
        "yes" | "y" | "approve" | "allow" | "ok" if has_pending_approval => {
            Command::Approve(true, false)
        }
        "always" | "always allow" if has_pending_approval => Command::Approve(true, true),
        "no" | "n" | "deny" | "reject" if has_pending_approval => Command::Approve(false, false),
        _ => Command::Message,
    }
}

const HELP: &str = "Message me and I'll work on it. Commands: /status says what I'm doing, /stop stops it, /new starts a fresh conversation, /sethome makes this chat where my proactive messages go. When I ask for approval, reply yes, no or always.";

fn channel_kind(store: &Store, channel_id: &str) -> String {
    match channel_id {
        super::DESKTOP => "desktop".into(),
        "schedule" => "schedule".into(),
        _ => channels::kind_of(store, channel_id).unwrap_or_else(|| "web".into()),
    }
}

/// The text a turn receives: the message, plus the brief when the thread has not seen this version.
fn compose(
    app: &tauri::AppHandle,
    store: &Store,
    bot: &Bot,
    session_id: &str,
    kind: &str,
    sender: &str,
    text: &str,
) -> Result<String> {
    let (skills, skipped) = workspace_skills(app, store, bot, session_id);
    let seen = super::brief_version_of(store, session_id)?;
    if seen == bot.memory_version {
        return Ok(text.to_owned());
    }
    for error in &skipped {
        super::log(
            store,
            &bot.id,
            "error",
            &format!("Skill left out: {error}"),
            json!({"sessionId": session_id}),
        )?;
    }
    let memories = super::memories(store, &bot.id)?;
    super::mark_briefed(store, session_id, bot.memory_version)?;
    Ok(format!(
        "{text}{}{skills}",
        brief::compose(bot, &memories, kind, sender)
    ))
}

/// Puts the bot's skills in its own workspace for this conversation's harness (project scope,
/// never harness-global), and returns the brief text for skills that harness reads from the prompt.
fn workspace_skills(
    app: &tauri::AppHandle,
    store: &Store,
    bot: &Bot,
    session_id: &str,
) -> (String, Vec<String>) {
    let (Ok(task), Ok(root), Ok(library)) = (
        store.session(session_id),
        store.workspace_root(&bot.project_id, None),
        crate::skills::library(app),
    ) else {
        return Default::default();
    };
    let harness = task.provider;
    let mut skipped = library.sync_project(&harness, &root, &bot.skills);
    if crate::skills::scoped::has_skill_folder(&harness) {
        let installed = library
            .project_active(&harness, &root)
            .into_iter()
            .filter(|id| bot.skills.contains(id))
            .collect::<Vec<_>>();
        return (brief::skills("", &installed, &skipped), skipped);
    }
    let (text, more) = library.prompt_text(&bot.skills);
    skipped.extend(more);
    (brief::skills(&text, &[], &skipped), skipped)
}

/// Starts a turn, or queues the message when the task is already working.
async fn start_or_queue(
    app: &tauri::AppHandle,
    bot: &Bot,
    session_id: &str,
    text: String,
) -> Result<()> {
    let state = app.state::<AppState>();
    let busy = state
        .agents
        .lock()
        .map_err(|e| e.to_string())?
        .contains_key(session_id);
    if busy {
        message_queue::add(
            &*state.store.lock().map_err(|e| e.to_string())?,
            session_id,
            &text,
            &json!([]),
        )?;
        return Ok(());
    }
    crate::launch_task_in_project(
        app.clone(),
        state,
        session_id.to_owned(),
        Some(text),
        None,
        Some(bot.project_id.clone()),
    )
    .await
}

pub(crate) async fn deliver(app: &tauri::AppHandle, inbound: Inbound) -> Result<String> {
    let text = inbound
        .text
        .trim()
        .chars()
        .take(MAX_INBOUND)
        .collect::<String>();
    if text.is_empty() {
        return Err("Send some text.".into());
    }
    let state = app.state::<AppState>();
    let (bot, session_id, created, kind) = {
        let store = state.store.lock().map_err(|e| e.to_string())?;
        let bot = super::get(&store, &inbound.bot_id)?;
        if !inbound.trusted
            && !channels::is_approved(&store, &inbound.channel_id, &inbound.sender_id)?
        {
            return Err("This sender is not paired with the bot.".into());
        }
        let kind = channel_kind(&store, &inbound.channel_id);
        let (session, created) = super::thread_session(
            &store,
            &bot,
            &inbound.channel_id,
            &inbound.thread,
            &format!("{} · {}", bot.name, inbound.sender_name),
        )?;
        (bot, session, created, kind)
    };
    if let Ok(mut map) = thread_private().lock() {
        map.insert(session_id.clone(), inbound.private);
    }
    let waiting = pending()
        .lock()
        .map_err(|e| e.to_string())?
        .get(&session_id)
        .is_some_and(|list| !list.is_empty());
    match parse_command(&text, waiting) {
        Command::Stop => {
            stop_bot(app, &bot.id).await;
            reply(
                app,
                &bot,
                &inbound.channel_id,
                &inbound.thread,
                "Stopped. I'll wait for your next message.",
            )
            .await;
            return Ok(session_id);
        }
        Command::Help => {
            reply(app, &bot, &inbound.channel_id, &inbound.thread, HELP).await;
            return Ok(session_id);
        }
        Command::Status => {
            let busy = state
                .agents
                .lock()
                .map(|agents| agents.contains_key(&session_id))
                .unwrap_or(false);
            let waiting = pending()
                .lock()
                .map(|map| map.get(&session_id).map_or(0, |list| list.len()))
                .unwrap_or(0);
            let text = if bot.paused {
                format!("{} is paused. Resume it in Pantheon to continue.", bot.name)
            } else if waiting > 0 {
                format!("Waiting for your approval ({waiting} pending). Reply yes, no or always in a private chat, or decide in Pantheon.")
            } else if busy {
                "Working on it. /stop stops me.".to_string()
            } else {
                "Idle. Message me and I'll work on it.".to_string()
            };
            reply(app, &bot, &inbound.channel_id, &inbound.thread, &text).await;
            return Ok(session_id);
        }
        Command::SetHome => {
            // Home is the notify target proactive messages already use:
            // /sethome pins it to this chat instead of the last one used.
            if inbound.channel_id == super::DESKTOP {
                reply(
                    app,
                    &bot,
                    &inbound.channel_id,
                    &inbound.thread,
                    "Send /sethome from the chat app conversation you want as home.",
                )
                .await;
                return Ok(session_id);
            }
            let saved = state
                .store
                .lock()
                .map_err(|e| e.to_string())
                .and_then(|store| {
                    super::set_notify_target(
                        &store,
                        &bot.id,
                        Some(&inbound.channel_id),
                        Some(&inbound.thread),
                    )
                });
            reply(app, &bot, &inbound.channel_id, &inbound.thread, match saved {
                Ok(()) => "This chat is now home: my proactive messages come here. Approvals still need a private chat.",
                Err(_) => "Could not save this chat as home. Try again from Pantheon.",
            }).await;
            return Ok(session_id);
        }
        Command::NewThread => {
            {
                let store = state.store.lock().map_err(|e| e.to_string())?;
                store
                    .conn()
                    .execute("DELETE FROM bot_threads WHERE session_id=?1", [&session_id])
                    .map_err(|e| e.to_string())?;
            }
            reply(
                app,
                &bot,
                &inbound.channel_id,
                &inbound.thread,
                "Starting a fresh conversation. What's next?",
            )
            .await;
            return Ok(session_id);
        }
        Command::Approve(approved, always) => {
            if !inbound.private {
                reply(
                    app,
                    &bot,
                    &inbound.channel_id,
                    &inbound.thread,
                    "Approvals are not decided in group chats. Use a private chat or the Pantheon app.",
                )
                .await;
                return Ok(session_id);
            }
            let outcome = answer_approval(app, &bot, &session_id, approved, always).await?;
            reply(app, &bot, &inbound.channel_id, &inbound.thread, &outcome).await;
            return Ok(session_id);
        }
        Command::Message => {}
    }
    if bot.paused {
        reply(
            app,
            &bot,
            &inbound.channel_id,
            &inbound.thread,
            &format!("{} is paused. Resume it in Pantheon to continue.", bot.name),
        )
        .await;
        return Err("This bot is paused.".into());
    }
    let turn = {
        let store = state.store.lock().map_err(|e| e.to_string())?;
        // Proactive messages go to the thread the user last wrote from.
        if inbound.channel_id != super::DESKTOP {
            super::set_notify_target(
                &store,
                &bot.id,
                Some(&inbound.channel_id),
                Some(&inbound.thread),
            )?;
        }
        super::log(
            &store,
            &bot.id,
            "inbound",
            &format!(
                "{} ({kind}): {}",
                inbound.sender_name,
                text.chars().take(160).collect::<String>()
            ),
            json!({"channelId": inbound.channel_id, "sessionId": session_id, "new": created}),
        )?;
        compose(
            app,
            &store,
            &bot,
            &session_id,
            &kind,
            &inbound.sender_name,
            &text,
        )?
    };
    start_or_queue(app, &bot, &session_id, turn).await?;
    let _ = app.emit("bots-changed", ());
    let _ = app.emit("sessions-changed", ());
    Ok(session_id)
}

/// A schedule or check-in: one ongoing scheduled conversation per bot.
pub(crate) async fn run_scheduled(
    app: &tauri::AppHandle,
    bot_id: &str,
    label: &str,
    prompt: &str,
) -> Result<()> {
    let state = app.state::<AppState>();
    let (bot, session_id, turn) = {
        let store = state.store.lock().map_err(|e| e.to_string())?;
        let bot = super::get(&store, bot_id)?;
        if bot.paused {
            return Err("This bot is paused.".into());
        }
        let (session, _) = super::thread_session(
            &store,
            &bot,
            "schedule",
            "schedule",
            &format!("{} · Scheduled work", bot.name),
        )?;
        super::log(
            &store,
            &bot.id,
            "scheduled",
            label,
            json!({"sessionId": session}),
        )?;
        let turn = compose(
            app,
            &store,
            &bot,
            &session,
            "schedule",
            "",
            &format!("{label}\n\n{prompt}"),
        )?;
        (bot, session, turn)
    };
    start_or_queue(app, &bot, &session_id, turn).await?;
    let _ = app.emit("bots-changed", ());
    Ok(())
}

/// The assistant's reply for the turn that just ended: messages after the last user prompt.
fn latest_reply(store: &Store, session_id: &str) -> Result<String> {
    let conn = store.conn();
    let mut  statement = conn.prepare("SELECT content FROM messages WHERE session_id=?1 AND role='assistant' AND id > COALESCE((SELECT MAX(id) FROM messages WHERE session_id=?1 AND role='user'),0) ORDER BY id")
        .map_err(|e| e.to_string())?;
    let parts = statement
        .query_map([session_id], |r| r.get::<_, String>(0))
        .map_err(|e| e.to_string())?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(|e| e.to_string())?;
    Ok(parts.join("\n\n").trim().to_owned())
}

/// A run ended: send the final reply back to the bot's thread.
pub(crate) async fn run_finished(app: &tauri::AppHandle, session_id: &str, successful: bool) {
    let state = app.state::<AppState>();
    let found = {
        let Ok(store) = state.store.lock() else {
            return;
        };
        match owner_of(&store, session_id) {
            Ok(Some((bot, thread))) => Some((
                bot,
                thread,
                latest_reply(&store, session_id).unwrap_or_default(),
            )),
            _ => None,
        }
    };
    if let Ok(mut map) = pending().lock() {
        map.remove(session_id);
    }
    let Some((bot, thread, text)) = found else {
        return;
    };
    if text.trim() == NOTHING {
        // Scheduled/check-in turns with nothing worth reporting stay
        // silent instead of notifying the sentinel itself.
        return;
    }
    if text.is_empty() {
        if !successful && thread.channel_id == "schedule" {
            notify(
                app,
                &bot,
                "A scheduled run failed. Open Pantheon for the details.",
            )
            .await;
        }
        return;
    }
    match thread.channel_id.as_str() {
        super::DESKTOP => {}
        "schedule" => notify(app, &bot, &text).await,
        channel => reply(app, &bot, channel, &thread.external_id, &text).await,
    }
    let _ = app.emit("bots-changed", ());
}

/// A run asked for approval: queue it for a chat answer and post the
/// prompt to the bot's thread, within the privacy rules below.
pub(crate) async fn approval_requested(
    app: &tauri::AppHandle,
    session_id: &str,
    request_id: &str,
    text: &str,
) {
    let state = app.state::<AppState>();
    let found = {
        let Ok(store) = state.store.lock() else {
            return;
        };
        match owner_of(&store, session_id) {
            Ok(Some((bot, thread))) => Some((bot, thread)),
            _ => None,
        }
    };
    let Some((bot, thread)) = found else {
        return;
    };
    // Standing rules decide first: an always-allow rule answers
    // without a prompt, a deny rule refuses, anything else asks.
    // Dangerous actions always ask (guard::decide enforces that).
    let decision = state
        .store
        .lock()
        .ok()
        .and_then(|store| guard::decide(&store, &bot.id, text).ok());
    match decision {
        Some(guard::Decision::Allow) | Some(guard::Decision::Deny) => {
            let approved = decision == Some(guard::Decision::Allow);
            if answer(app, session_id, request_id, approved).await.is_ok() {
                super::note(
                    app,
                    &bot.id,
                    "approval",
                    &format!(
                        "{} by rule: {}",
                        if approved { "Allowed" } else { "Denied" },
                        text.chars().take(160).collect::<String>()
                    ),
                    json!({"sessionId": session_id}),
                );
                let _ = app.emit("bots-changed", ());
                return;
            }
            // Answering failed (agent gone): fall through to the
            // prompt path so the request is not silently dropped.
        }
        _ => {}
    }
    let text = text.to_owned();
    // Group threads never see the action text and never decide it;
    // a private prompt shows the full action, and one too long to
    // show in full is desktop-only rather than truncated-and-approvable.
    let private = match thread.channel_id.as_str() {
        super::DESKTOP | "schedule" => true,
        _ => thread_private()
            .lock()
            .ok()
            .and_then(|map| map.get(session_id).copied())
            .unwrap_or(false),
    };
    let chat_answerable =
        private && thread.channel_id != "schedule" && text.chars().count() <= 3500;
    if let Ok(mut map) = pending().lock() {
        map.entry(session_id.to_owned()).or_default().push((
            request_id.to_owned(),
            text.to_owned(),
            chat_answerable,
        ));
    }
    if let Ok(store) = state.store.lock() {
        let _ = super::log(
            &store,
            &bot.id,
            "approval",
            &format!("Asked: {}", text.chars().take(160).collect::<String>()),
            json!({"sessionId": session_id}),
        );
    }
    let message = if thread.channel_id == "schedule" {
        // The notification thread may be a group chat; never put the
        // action text there. The desktop app shows it in full.
        "Approval needed. Decide it in a private chat or the Pantheon app.".to_string()
    } else if !private {
        "Approval needed. Approvals are not posted or decided in group chats;          decide it in a private chat or the Pantheon app."
            .to_string()
    } else if chat_answerable {
        format!(
            "Approval needed: {text}\nReply yes, no, or always (allow this exact action from now on)."
        )
    } else {
        "Approval needed, but the action is too long to show in full here.          Decide it in the Pantheon app, where the full text is readable."
            .to_string()
    };
    match thread.channel_id.as_str() {
        super::DESKTOP => {}
        "schedule" => notify(app, &bot, &message).await,
        channel => reply(app, &bot, channel, &thread.external_id, &message).await,
    }
    let _ = app.emit("bots-changed", ());
}

/// Answer one pending approval through the running agent, the same
/// path the desktop respond_approval command takes.
async fn answer(
    app: &tauri::AppHandle,
    session_id: &str,
    request_id: &str,
    approved: bool,
) -> Result<()> {
    let state = app.state::<AppState>();
    let agents = state.agents.lock().map_err(|e| e.to_string())?;
    let tx = agents
        .get(session_id)
        .ok_or("This agent is no longer running.")?;
    tx.respond_approval(&state.store, session_id, request_id.to_owned(), approved)
}

async fn answer_approval(
    app: &tauri::AppHandle,
    bot: &Bot,
    session_id: &str,
    approved: bool,
    always: bool,
) -> Result<String> {
    // Requests answered in the desktop app meanwhile are gone; skip to the oldest live one.
    loop {
        let next = pending()
            .lock()
            .map_err(|e| e.to_string())?
            .get_mut(session_id)
            .and_then(|list| (!list.is_empty()).then(|| list.remove(0)));
        let Some((request_id, text, chat_answerable)) = next else {
            return Err("Nothing is waiting for approval.".into());
        };
        if !chat_answerable {
            // Put it back: the desktop app can still decide it.
            if let Ok(mut map) = pending().lock() {
                map.entry(session_id.to_owned())
                    .or_default()
                    .insert(0, (request_id, text, chat_answerable));
            }
            return Err(
                "That approval was not shown in full here; decide it in the Pantheon app.".into(),
            );
        }
        if answer(app, session_id, &request_id, approved)
            .await
            .is_err()
        {
            continue;
        }
        if always && approved {
            let state = app.state::<AppState>();
            // No rule is derived from operator/generic/dangerous text:
            // the grant stands once, and the note says why.
            let added = match guard::pattern_for(&text) {
                Some(pattern) => state
                    .store
                    .lock()
                    .map_err(|e| e.to_string())
                    .and_then(|store| guard::add_rule(&store, &bot.id, &pattern, "allow"))
                    .map(|_| ()),
                None => Err(
                    "this action cannot become an always rule (shell operators, \
                     a generic label, or a dangerous action); approved once only"
                        .to_string(),
                ),
            };
            if let Err(error) = added {
                super::note(
                    app,
                    &bot.id,
                    "error",
                    &format!("Could not save the rule: {error}"),
                    json!({}),
                );
            }
        }
        let outcome = if !approved {
            "Denied"
        } else if always {
            "Always allowed"
        } else {
            "Approved"
        };
        super::note(
            app,
            &bot.id,
            "approval",
            &format!("{outcome}: {}", text.chars().take(160).collect::<String>()),
            json!({"sessionId": session_id}),
        );
        // The chat that decided it hears the result; silence reads as
        // the answer never landed.
        return Ok(format!("{outcome}."));
    }
}

/// Sends text to one thread, splitting it to fit the channel.
pub(crate) async fn reply(
    app: &tauri::AppHandle,
    bot: &Bot,
    channel_id: &str,
    thread: &str,
    text: &str,
) {
    if channel_id == super::DESKTOP {
        let _ = app.emit("bot-notification", json!({"botId": bot.id, "text": text}));
        return;
    }
    if let Err(error) = channels::send(app, channel_id, thread, text).await {
        super::note(
            app,
            &bot.id,
            "error",
            &format!("Could not send a reply: {error}"),
            json!({"channelId": channel_id}),
        );
    }
}

/// A proactive message: to the bot's notification thread, and always to the desktop app.
pub(crate) async fn notify(app: &tauri::AppHandle, bot: &Bot, text: &str) {
    let _ = app.emit("bot-notification", json!({"botId": bot.id, "text": text}));
    if let (Some(channel), Some(thread)) = (&bot.notify_channel_id, &bot.notify_thread) {
        reply(app, bot, channel, thread, text).await;
    }
    super::note(
        app,
        &bot.id,
        "notify",
        &text.chars().take(200).collect::<String>(),
        json!({}),
    );
}

/// Stops every running conversation of a bot.
pub(crate) async fn stop_bot(app: &tauri::AppHandle, bot_id: &str) {
    let sessions: Vec<String> = {
        let state = app.state::<AppState>();
        let Ok(store) = state.store.lock() else {
            return;
        };
        super::threads(&store, bot_id)
            .map(|threads| {
                threads
                    .into_iter()
                    .map(|thread| thread.session_id)
                    .collect()
            })
            .unwrap_or_default()
    };
    for session in sessions {
        let running = app
            .state::<AppState>()
            .agents
            .lock()
            .map(|agents| agents.contains_key(&session))
            .unwrap_or(false);
        if running {
            let _ =
                crate::stop_session(app.clone(), app.state::<AppState>(), session.clone()).await;
        }
        if let Ok(mut map) = pending().lock() {
            map.remove(&session);
        }
    }
    super::note(app, bot_id, "stopped", "Stopped running work", json!({}));
}

/// Folds queued attachments into prompt context. Images ride by id so the
/// run can attach the bytes; documents, folders and paths become text the
/// model can read. Unknown kinds are skipped, never guessed at.
#[cfg(test)]
fn queued_prompt(attachments: &Value) -> (String, Vec<String>) {
    let mut context = String::new();
    let mut images = Vec::new();
    for item in attachments.as_array().into_iter().flatten() {
        let field = |name: &str| item[name].as_str().unwrap_or_default();
        match field("kind") {
            "image" => {
                if !field("id").is_empty() {
                    images.push(field("id").to_string());
                }
                context.push_str(&format!(
                    "\n\nAttached image: {} ({} \u{d7} {})",
                    field("name"),
                    item["width"].as_u64().unwrap_or_default(),
                    item["height"].as_u64().unwrap_or_default()
                ));
            }
            "document" => context.push_str(&format!(
                "\n\nDocument context: {}\n{}",
                field("name"),
                field("text")
            )),
            "folder" => context.push_str(&format!(
                "\n\nFolder context: {}\n{}",
                field("path"),
                field("listing")
            )),
            "path" => context.push_str(&format!("\n\nFile: {}", field("path"))),
            _ => {}
        }
    }
    (context, images)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queued_attachments_reach_the_prompt() {
        let (context, images) = queued_prompt(&json!([
            {"kind":"image","id":"img-1","name":"shot.png","width":10,"height":20},
            {"kind":"document","name":"a.md","path":"/a.md","text":"hello"},
            {"kind":"folder","path":"/src","listing":"main.rs"},
            {"kind":"path","path":"lib.rs"}
        ]));
        assert_eq!(images, ["img-1"]);
        for part in [
            "Attached image: shot.png (10 × 20)",
            "Document context: a.md",
            "hello",
            "Folder context: /src",
            "main.rs",
            "File: lib.rs",
        ] {
            assert!(context.contains(part), "{part} missing from {context}");
        }
        assert_eq!(queued_prompt(&json!([])), (String::new(), vec![]));
    }
}
