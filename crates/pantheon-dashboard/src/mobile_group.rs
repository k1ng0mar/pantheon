//! Backend for the mobile mockups that had no server surface yet: the
//! activity/catch-up feed, background work, session media and in-session
//! search, the memory graph, commitments (goals and habits), group rooms,
//! project meta, device sharing, device registration, and per-file
//! checkpoint review. Everything here reads or writes real state: the
//! ledger, the scheduler store, the memory backend, the safewrite
//! checkpoints, or a small JSON store in the data dir. Nothing is faked
//! for the client; where delivery does not exist yet (push), the record
//! says so.

use crate::{bad_json, body_json, conflict, created_json, err_json, json_ok, App};
use pantheon_api::events::Event;
use pantheon_gateway::http::{Request, Response};
use pantheon_storage::Ledger;
use std::path::{Path, PathBuf};

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn new_id(prefix: &str) -> String {
    format!(
        "{prefix}_{}",
        &pantheon_gateway::http::generate_token()[..12]
    )
}

/// Serializes read-modify-write cycles on the JSON stores. Each mutating
/// handler takes this guard before reading and holds it through the write,
/// so two concurrent requests cannot lose one another's update.
fn store_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// Serializes corrupt-store preservation against writers: a read-only
/// handler may notice a corrupt file while another request holds
/// `store_lock`, so re-check and rename under this lock instead of racing
/// a fresh valid write.
fn corrupt_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// One JSON document per store in the data dir, written atomically. A file
/// that does not parse is preserved aside as `<name>.corrupt-<ms>` rather
/// than silently discarded, and reads report the empty default.
fn store_read(app: &App, name: &str) -> serde_json::Value {
    let path = app.data_dir.join(name);
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(_) => return serde_json::json!([]),
    };
    match serde_json::from_str(&text) {
        Ok(v) => v,
        Err(e) => {
            let _guard = corrupt_lock();
            // Re-check under the lock: another reader may have moved the
            // corrupt file, or a writer may have replaced it with valid JSON.
            let still_corrupt = std::fs::read_to_string(&path)
                .ok()
                .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).err())
                .is_some();
            if still_corrupt {
                let backup = app.data_dir.join(format!(
                    "{name}.corrupt-{}-{}",
                    now_ms(),
                    std::process::id()
                ));
                let _ = std::fs::rename(&path, &backup);
                eprintln!(
                    "mobile store {name} is corrupt ({e}); preserved at {}",
                    backup.display()
                );
            }
            serde_json::json!([])
        }
    }
}

fn store_write(app: &App, name: &str, value: &serde_json::Value) -> Result<(), Response> {
    let text = serde_json::to_string_pretty(value)
        .map_err(|e| err_json(500, "STORE", &format!("encode {name}: {e}")))?;
    let _guard = corrupt_lock();
    crate::web_group::util::atomic_write(&app.data_dir.join(name), &text)
        .map_err(|e| err_json(500, "STORE", &format!("write {name}: {e}")))
}

fn store_list(app: &App, name: &str) -> Vec<serde_json::Value> {
    store_read(app, name)
        .as_array()
        .cloned()
        .unwrap_or_default()
}

fn ledger(app: &App) -> Result<Ledger, Response> {
    Ledger::open(&app.data_dir.join("ledger.db"))
        .map_err(|e| err_json(500, "LEDGER", &format!("open ledger: {e}")))
}

fn run_row(
    ledger: &Ledger,
    id: &str,
    status: &str,
    created_ms: i64,
    title: &Option<String>,
) -> serde_json::Value {
    serde_json::json!({
        "id": id,
        "status": status,
        "created_ms": created_ms,
        "title": title.clone().unwrap_or_default(),
        "agent": ledger.run_agent(id).ok().flatten(),
        "link": format!("pantheon://session/{id}"),
    })
}

/// `GET /api/activity`: the catch-up feed. Needs-you first (pending
/// approvals, recent failures), then what is running, what finished
/// recently, and what is scheduled next. One feed, derived from the
/// ledger and the scheduler store, so every client agrees.
pub fn activity(app: &App) -> Response {
    let ledger = match ledger(app) {
        Ok(l) => l,
        Err(r) => return r,
    };
    let runs = ledger.list_runs(200).unwrap_or_default();
    let mut needs_you = Vec::new();
    let mut running = Vec::new();
    let mut finished = Vec::new();
    for (id, status, created_ms, title, ..) in &runs {
        let row = run_row(&ledger, id, status, *created_ms, title);
        match status.as_str() {
            "awaiting_approval" | "failed" => needs_you.push(row),
            "running" => running.push(row),
            "completed" | "canceled" if finished.len() < 20 => finished.push(row),
            _ => {}
        }
    }
    let jobs = pantheon_scheduler::load_jobs(&app.data_dir).unwrap_or_default();
    let upcoming: Vec<_> = jobs
        .iter()
        .filter(|j| !j.job.paused)
        .map(|j| {
            serde_json::json!({
                "id": j.job.id,
                "task": j.job.task,
                "agent": j.job.agent,
                "last_run_ms": j.last_run,
            })
        })
        .collect();
    json_ok(serde_json::json!({
        "needs_you": needs_you,
        "running": running,
        "finished": finished,
        "upcoming": upcoming,
        "counts": {
            "needs_you": needs_you.len(),
            "running": running.len(),
            "finished": finished.len(),
            "upcoming": upcoming.len(),
        },
    }))
}

/// `GET /api/background`: everything running outside a chat: live runs,
/// turn-child processes this dashboard spawned, and scheduled jobs.
pub fn background(app: &App) -> Response {
    let ledger = match ledger(app) {
        Ok(l) => l,
        Err(r) => return r,
    };
    let runs = ledger.list_runs(200).unwrap_or_default();
    let live: Vec<_> = runs
        .iter()
        .filter(|(_, status, ..)| matches!(status.as_str(), "running" | "awaiting_approval"))
        .map(|(id, status, created_ms, title, ..)| run_row(&ledger, id, status, *created_ms, title))
        .collect();
    let processes: Vec<_> = app
        .turn_children
        .lock()
        .map(|map| {
            map.iter()
                .map(|(run_id, pid)| serde_json::json!({"run_id": run_id, "pid": pid}))
                .collect()
        })
        .unwrap_or_default();
    let jobs = pantheon_scheduler::load_jobs(&app.data_dir).unwrap_or_default();
    json_ok(serde_json::json!({
        "runs": live,
        "processes": processes,
        "scheduled": jobs.iter().map(|j| serde_json::json!({
            "id": j.job.id, "task": j.job.task, "agent": j.job.agent,
            "paused": j.job.paused, "last_run_ms": j.last_run,
        })).collect::<Vec<_>>(),
    }))
}

/// `GET /api/runs/:id/link`: the session deep link.
pub fn run_link(app: &App, id: &str) -> Response {
    let ledger = match ledger(app) {
        Ok(l) => l,
        Err(r) => return r,
    };
    let exists = ledger
        .list_runs(10_000)
        .unwrap_or_default()
        .iter()
        .any(|(run_id, ..)| run_id == id);
    if !exists {
        return err_json(404, "NOT_FOUND", "no such run");
    }
    json_ok(serde_json::json!({
        "run_id": id,
        "link": format!("pantheon://session/{id}"),
    }))
}

fn event_text(event: &Event) -> Option<String> {
    match event {
        Event::UserMessage { text, .. } => Some(text.clone()),
        Event::AssistantMessage { message, .. } => Some(message.content.clone()),
        Event::SteeringProvided { text, .. } => Some(text.clone()),
        Event::RunProgress { detail, .. } => Some(detail.clone()),
        _ => None,
    }
}

/// `GET /api/runs/:id/search?q=`: matches inside one session, oldest first.
pub fn run_search(app: &App, id: &str, req: &Request) -> Response {
    let q = req.query.get("q").cloned().unwrap_or_default();
    if q.trim().is_empty() {
        return bad_json("search needs ?q=");
    }
    let ledger = match ledger(app) {
        Ok(l) => l,
        Err(r) => return r,
    };
    let entries = ledger.replay(id).unwrap_or_default();
    if entries.is_empty() {
        return err_json(404, "NOT_FOUND", "no such run");
    }
    let needle = q.to_lowercase();
    let mut matches = Vec::new();
    for entry in &entries {
        if let Some(text) = event_text(&entry.event) {
            if text.to_lowercase().contains(&needle) {
                matches.push(serde_json::json!({
                    "seq": entry.run_seq,
                    "ts_ms": entry.ts_ms,
                    "text": pantheon_api::logging::redact(&text),
                }));
            }
        }
    }
    json_ok(serde_json::json!({"run_id": id, "query": q, "matches": matches}))
}

/// `GET /api/runs/:id/media`: files, links and media named in the session.
/// Derived from the ledger text itself, so it cannot claim a file the
/// session never mentioned.
pub fn run_media(app: &App, id: &str) -> Response {
    let ledger = match ledger(app) {
        Ok(l) => l,
        Err(r) => return r,
    };
    let entries = ledger.replay(id).unwrap_or_default();
    if entries.is_empty() {
        return err_json(404, "NOT_FOUND", "no such run");
    }
    let mut links = Vec::new();
    let mut files = Vec::new();
    let mut media = Vec::new();
    for entry in &entries {
        let Some(text) = event_text(&entry.event) else {
            continue;
        };
        for word in text.split_whitespace() {
            let word = word.trim_matches(|c: char| ".,;:!?()[]{}\"'<>".contains(c));
            if word.starts_with("http://") || word.starts_with("https://") {
                if !links.iter().any(|l: &serde_json::Value| l["url"] == word) {
                    links.push(serde_json::json!({"url": word, "ts_ms": entry.ts_ms}));
                }
            } else if word.contains('.') && word.contains('/') {
                let lower = word.to_lowercase();
                let is_media = [
                    ".png", ".jpg", ".jpeg", ".gif", ".webp", ".mp4", ".mp3", ".wav",
                ]
                .iter()
                .any(|ext| lower.ends_with(ext));
                let bucket = if is_media { &mut media } else { &mut files };
                if !bucket.iter().any(|f: &serde_json::Value| f["path"] == word) {
                    bucket.push(serde_json::json!({"path": word, "ts_ms": entry.ts_ms}));
                }
            }
        }
    }
    json_ok(serde_json::json!({
        "run_id": id, "media": media, "files": files, "links": links,
    }))
}

/// `GET /api/memory/graph?namespace=`: memory records as nodes, linked when
/// they share a namespace, a provenance source, or a `kind:` key prefix.
/// Edges only ever state a shared fact about the two records.
pub fn memory_graph(app: &App, req: &Request) -> Response {
    let ns = req
        .query
        .get("namespace")
        .cloned()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "anonymous".to_string());
    let backend = match pantheon_memory::open_selected(&app.data_dir) {
        Ok(b) => b,
        Err(e) => return err_json(500, "MEMORY", &format!("open backend: {e}")),
    };
    let pairs = match backend.list_agent(&ns) {
        Ok(p) => p,
        Err(e) => return err_json(500, "MEMORY", &format!("list: {e}")),
    };
    let mut nodes = Vec::new();
    let mut kinds: Vec<Option<String>> = Vec::new();
    for (key, value) in &pairs {
        let kind = key.split_once(':').map(|(k, _)| k.to_string());
        nodes.push(serde_json::json!({
            "id": key,
            "label": key,
            "kind": kind,
            "namespace": ns,
            "preview": value.chars().take(120).collect::<String>(),
        }));
        kinds.push(kind);
    }
    // Same-kind pairing is quadratic; cap the edge list so a large
    // namespace cannot make one GET allocate without bound.
    const MAX_EDGES: usize = 1000;
    let mut edges = Vec::new();
    'outer: for i in 0..pairs.len() {
        for j in (i + 1)..pairs.len() {
            if kinds[i].is_some() && kinds[i] == kinds[j] {
                edges.push(serde_json::json!({
                    "from": pairs[i].0, "to": pairs[j].0,
                    "why": format!("both {}", kinds[i].clone().unwrap_or_default()),
                }));
                if edges.len() >= MAX_EDGES {
                    break 'outer;
                }
            }
        }
    }
    json_ok(serde_json::json!({"namespace": ns, "nodes": nodes, "edges": edges}))
}

// ---------------------------------------------------------------------------
// Commitments: goals and habits the agent keeps in focus.
// ---------------------------------------------------------------------------

const COMMITMENTS: &str = "commitments.json";

pub fn commitments_list(app: &App) -> Response {
    json_ok(serde_json::json!({"commitments": store_list(app, COMMITMENTS)}))
}

pub fn commitments_create(app: &App, req: &Request) -> Response {
    let _guard = store_lock();
    let body = match body_json(req) {
        Ok(b) => b,
        Err(r) => return r,
    };
    let title = body["title"].as_str().unwrap_or("").trim().to_string();
    if title.is_empty() {
        return bad_json("a commitment needs a title");
    }
    let kind = body["kind"].as_str().unwrap_or("goal");
    if !matches!(kind, "goal" | "habit") {
        return bad_json("kind is goal or habit");
    }
    let record = serde_json::json!({
        "id": new_id("commit"),
        "kind": kind,
        "title": title,
        "detail": body["detail"].as_str().unwrap_or(""),
        "status": body["status"].as_str().unwrap_or("active"),
        "schedule": body["schedule"].as_str().unwrap_or(""),
        "streak": 0,
        "last_checkin_ms": serde_json::Value::Null,
        "created_ms": now_ms(),
    });
    let mut all = store_list(app, COMMITMENTS);
    all.push(record.clone());
    if let Err(r) = store_write(app, COMMITMENTS, &serde_json::json!(all)) {
        return r;
    }
    created_json(record)
}

pub fn commitments_update(app: &App, id: &str, req: &Request) -> Response {
    let _guard = store_lock();
    let body = match body_json(req) {
        Ok(b) => b,
        Err(r) => return r,
    };
    let mut all = store_list(app, COMMITMENTS);
    let Some(record) = all.iter_mut().find(|c| c["id"] == id) else {
        return err_json(404, "NOT_FOUND", "no such commitment");
    };
    for field in ["title", "detail", "status", "schedule"] {
        if let Some(v) = body[field].as_str() {
            record[field] = serde_json::json!(v);
        }
    }
    let out = record.clone();
    if let Err(r) = store_write(app, COMMITMENTS, &serde_json::json!(all)) {
        return r;
    }
    json_ok(out)
}

pub fn commitments_delete(app: &App, id: &str) -> Response {
    let _guard = store_lock();
    let mut all = store_list(app, COMMITMENTS);
    let before = all.len();
    all.retain(|c| c["id"] != id);
    if all.len() == before {
        return err_json(404, "NOT_FOUND", "no such commitment");
    }
    if let Err(r) = store_write(app, COMMITMENTS, &serde_json::json!(all)) {
        return r;
    }
    json_ok(serde_json::json!({"ok": true}))
}

/// A habit check-in: same UTC day twice counts once, consecutive days
/// extend the streak, a gap restarts it at one.
pub fn commitments_checkin(app: &App, id: &str) -> Response {
    let _guard = store_lock();
    let mut all = store_list(app, COMMITMENTS);
    let Some(record) = all.iter_mut().find(|c| c["id"] == id) else {
        return err_json(404, "NOT_FOUND", "no such commitment");
    };
    let today = now_ms().div_euclid(86_400_000);
    let last = record["last_checkin_ms"]
        .as_i64()
        .map(|ms| ms.div_euclid(86_400_000));
    let streak = record["streak"].as_i64().unwrap_or(0);
    record["streak"] = serde_json::json!(match last {
        Some(day) if day == today => streak.max(1),
        Some(day) if day == today - 1 => streak + 1,
        _ => 1,
    });
    record["last_checkin_ms"] = serde_json::json!(now_ms());
    let out = record.clone();
    if let Err(r) = store_write(app, COMMITMENTS, &serde_json::json!(all)) {
        return r;
    }
    json_ok(out)
}

// ---------------------------------------------------------------------------
// Rooms: a shared thread several agents sit in. Messages are stored with
// who they route to; an agent answering is a normal run, started by the
// client through the runs API, never invented here.
// ---------------------------------------------------------------------------

const ROOMS: &str = "rooms.json";

pub fn rooms_list(app: &App) -> Response {
    json_ok(serde_json::json!({"rooms": store_list(app, ROOMS)}))
}

pub fn rooms_create(app: &App, req: &Request) -> Response {
    let _guard = store_lock();
    let body = match body_json(req) {
        Ok(b) => b,
        Err(r) => return r,
    };
    let title = body["title"].as_str().unwrap_or("").trim().to_string();
    if title.is_empty() {
        return bad_json("a room needs a title");
    }
    let who = body["who_answers"].as_str().unwrap_or("lead");
    if !matches!(who, "everyone" | "lead" | "automatic") {
        return bad_json("who_answers is everyone, lead, or automatic");
    }
    let members: Vec<String> = body["members"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let record = serde_json::json!({
        "id": new_id("room"),
        "title": title,
        "purpose": body["purpose"].as_str().unwrap_or(""),
        "members": members,
        "lead": body["lead"].as_str().unwrap_or(""),
        "who_answers": who,
        "messages": [],
        "created_ms": now_ms(),
    });
    let mut all = store_list(app, ROOMS);
    all.push(record.clone());
    if let Err(r) = store_write(app, ROOMS, &serde_json::json!(all)) {
        return r;
    }
    created_json(record)
}

pub fn rooms_get(app: &App, id: &str) -> Response {
    match store_list(app, ROOMS).into_iter().find(|r| r["id"] == id) {
        Some(room) => json_ok(room),
        None => err_json(404, "NOT_FOUND", "no such room"),
    }
}

pub fn rooms_delete(app: &App, id: &str) -> Response {
    let _guard = store_lock();
    let mut all = store_list(app, ROOMS);
    let before = all.len();
    all.retain(|r| r["id"] != id);
    if all.len() == before {
        return err_json(404, "NOT_FOUND", "no such room");
    }
    if let Err(r) = store_write(app, ROOMS, &serde_json::json!(all)) {
        return r;
    }
    json_ok(serde_json::json!({"ok": true}))
}

/// Post to a room. `@name` mentions route to those members; `@all` to
/// everyone; naming nobody routes by the room's who-answers rule.
pub fn rooms_post(app: &App, id: &str, req: &Request) -> Response {
    let _guard = store_lock();
    let body = match body_json(req) {
        Ok(b) => b,
        Err(r) => return r,
    };
    let text = body["text"].as_str().unwrap_or("").trim().to_string();
    if text.is_empty() {
        return bad_json("a room message needs text");
    }
    let mut all = store_list(app, ROOMS);
    let Some(room) = all.iter_mut().find(|r| r["id"] == id) else {
        return err_json(404, "NOT_FOUND", "no such room");
    };
    let members: Vec<String> = room["members"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let mentioned: Vec<String> = members
        .iter()
        .filter(|m| text.contains(&format!("@{m}")))
        .cloned()
        .collect();
    let routed_to = if text.contains("@all") {
        members.clone()
    } else if !mentioned.is_empty() {
        mentioned
    } else {
        match room["who_answers"].as_str().unwrap_or("lead") {
            "everyone" => members.clone(),
            _ => {
                let lead = room["lead"].as_str().unwrap_or("");
                if lead.is_empty() {
                    members.iter().take(1).cloned().collect()
                } else {
                    vec![lead.to_string()]
                }
            }
        }
    };
    let message = serde_json::json!({
        "id": new_id("msg"),
        "from": body["from"].as_str().unwrap_or("you"),
        "text": text,
        "routed_to": routed_to,
        "ts_ms": now_ms(),
    });
    if let Some(messages) = room["messages"].as_array_mut() {
        messages.push(message.clone());
    }
    if let Err(r) = store_write(app, ROOMS, &serde_json::json!(all)) {
        return r;
    }
    created_json(message)
}

// ---------------------------------------------------------------------------
// Project meta: budget, stages, owner, next check-in for a named project.
// The runs themselves already carry the project label.
// ---------------------------------------------------------------------------

const PROJECTS: &str = "project-meta.json";

pub fn project_meta_get(app: &App, name: &str) -> Response {
    let all = store_read(app, PROJECTS);
    match all.get(name) {
        Some(meta) => json_ok(meta.clone()),
        None => err_json(404, "NOT_FOUND", "no meta for that project"),
    }
}

pub fn project_meta_put(app: &App, name: &str, req: &Request) -> Response {
    let _guard = store_lock();
    let body = match body_json(req) {
        Ok(b) => b,
        Err(r) => return r,
    };
    let mut all = store_read(app, PROJECTS);
    if !all.is_object() {
        all = serde_json::json!({});
    }
    let meta = serde_json::json!({
        "name": name,
        "budget_usd": body["budget_usd"].as_f64(),
        "owner": body["owner"].as_str().unwrap_or(""),
        "next_checkin_ms": body["next_checkin_ms"].as_i64(),
        "stages": body["stages"].as_array().cloned().unwrap_or_default(),
        "updated_ms": now_ms(),
    });
    all[name] = meta.clone();
    if let Err(r) = store_write(app, PROJECTS, &all) {
        return r;
    }
    json_ok(meta)
}

// ---------------------------------------------------------------------------
// Device sharing: what a phone may send this server, per category, and
// the data itself. Turning a category off deletes what it already sent.
// ---------------------------------------------------------------------------

const SHARING: &str = "device-sharing.json";
const DEVICE_DATA: &str = "device-data.json";
const CATEGORIES: &[&str] = &["calendar", "contacts", "health", "location"];

fn sharing_state(app: &App) -> serde_json::Value {
    let stored = store_read(app, SHARING);
    let mut out = serde_json::json!({});
    for cat in CATEGORIES {
        out[*cat] = serde_json::json!({
            "enabled": stored[cat]["enabled"].as_bool().unwrap_or(false),
            "precision": stored[cat]["precision"].as_str().unwrap_or(
                if *cat == "location" { "area" } else { "full" }),
            "retention": stored[cat]["retention"].as_str().unwrap_or("until_deleted"),
        });
    }
    out
}

pub fn sharing_get(app: &App) -> Response {
    json_ok(serde_json::json!({"categories": sharing_state(app)}))
}

pub fn sharing_put(app: &App, req: &Request) -> Response {
    let _guard = store_lock();
    let body = match body_json(req) {
        Ok(b) => b,
        Err(r) => return r,
    };
    let mut state = sharing_state(app);
    for cat in CATEGORIES {
        if let Some(update) = body.get(cat) {
            if let Some(enabled) = update["enabled"].as_bool() {
                state[cat]["enabled"] = serde_json::json!(enabled);
                if !enabled {
                    // Off means gone, not just paused.
                    let mut data = store_read(app, DEVICE_DATA);
                    if data.is_object() {
                        data.as_object_mut().map(|o| o.remove(*cat));
                        if let Err(r) = store_write(app, DEVICE_DATA, &data) {
                            return r;
                        }
                    }
                }
            }
            if let Some(p) = update["precision"].as_str() {
                if !matches!(p, "precise" | "area" | "full" | "off") {
                    return bad_json("precision is precise, area, full, or off");
                }
                state[cat]["precision"] = serde_json::json!(p);
            }
            if let Some(r) = update["retention"].as_str() {
                if !matches!(
                    r,
                    "until_deleted" | "7_days" | "30_days" | "90_days" | "session_only"
                ) {
                    return bad_json(
                        "retention is until_deleted, 7_days, 30_days, 90_days, or session_only",
                    );
                }
                state[cat]["retention"] = serde_json::json!(r);
            }
        }
    }
    if let Err(r) = store_write(app, SHARING, &state) {
        return r;
    }
    json_ok(serde_json::json!({"categories": state}))
}

pub fn device_data_post(app: &App, category: &str, req: &Request) -> Response {
    let _guard = store_lock();
    if !CATEGORIES.contains(&category) {
        return err_json(404, "NOT_FOUND", "unknown sharing category");
    }
    let sharing = sharing_state(app);
    if sharing[category]["enabled"].as_bool() != Some(true)
        || sharing[category]["precision"].as_str() == Some("off")
    {
        return err_json(
            403,
            "SHARING_OFF",
            "that category is off; turn it on before sending",
        );
    }
    let body = match body_json(req) {
        Ok(b) => b,
        Err(r) => return r,
    };
    let mut data = store_read(app, DEVICE_DATA);
    if !data.is_object() {
        data = serde_json::json!({});
    }
    let received_ms = now_ms();
    data[category] = serde_json::json!({"received_ms": received_ms, "payload": body});
    if let Err(r) = store_write(app, DEVICE_DATA, &data) {
        return r;
    }
    json_ok(serde_json::json!({
        "ok": true,
        "category": category,
        "received_ms": received_ms,
        "retention": sharing[category]["retention"],
    }))
}

pub fn device_data_get(app: &App, category: &str) -> Response {
    if !CATEGORIES.contains(&category) {
        return err_json(404, "NOT_FOUND", "unknown sharing category");
    }
    // Expired data is never served between the daily retention passes.
    let _ = pantheon_scheduler::retention::purge_device_data(&app.data_dir, now_ms());
    let data = store_read(app, DEVICE_DATA);
    json_ok(serde_json::json!({
        "category": category,
        "data": data.get(category).cloned().unwrap_or(serde_json::Value::Null),
    }))
}

// ---------------------------------------------------------------------------
// Device commands: work the agent asked the phone to do. The agent runs on
// this server and the phone is a client that is usually closed, so a write
// cannot be synchronous. It is queued here and the phone drains it on its
// next foreground pass, then acks each one. Nothing claims a command ran
// until the phone says so.
// ---------------------------------------------------------------------------

const DEVICE_COMMANDS: &str = "device-commands.json";

/// Commands the phone has not finished, oldest first. A command the phone
/// is mid-way through stays in the list until it acks, so a crash retries
/// rather than losing the write.
pub fn device_commands_list(app: &App) -> Response {
    // Finished commands are dropped on read, so the queue cannot grow
    // between passes - the same rule expired device data follows.
    device_commands_prune(app);
    let store = store_read(app, DEVICE_COMMANDS);
    let all: Vec<serde_json::Value> = store
        .as_object()
        .map(|o| o.values().cloned().collect())
        .unwrap_or_default();
    // The phone executes `commands` and nothing else. `failed` rides along
    // so a write that did not land is visible instead of silently leaving
    // the queue - the phone must not retry it, the agent must see it.
    let mut pending: Vec<serde_json::Value> = all
        .iter()
        .filter(|c| c["status"] == "pending")
        .cloned()
        .collect();
    let mut failed: Vec<serde_json::Value> = all
        .iter()
        .filter(|c| c["status"] == "failed")
        .cloned()
        .collect();
    pending.sort_by_key(|c| c["created_ms"].as_i64().unwrap_or(0));
    failed.sort_by_key(|c| c["done_ms"].as_i64().unwrap_or(0));
    json_ok(serde_json::json!({
        "commands": pending,
        "count": pending.len(),
        "failed": failed,
        "note": "queued by the agent; the phone applies these, this server does not",
    }))
}

/// The phone reports what happened to one command. A success drops it from
/// the queue; a failure is recorded so the agent can see it failed instead
/// of the command silently vanishing.
pub fn device_commands_ack(app: &App, id: &str, req: &Request) -> Response {
    let _guard = store_lock();
    let body = match body_json(req) {
        Ok(b) => b,
        Err(r) => return r,
    };
    let mut store = store_read(app, DEVICE_COMMANDS);
    if !store.is_object() {
        store = serde_json::json!({});
    }
    let Some(cmd) = store.as_object_mut().and_then(|o| o.get_mut(id)) else {
        return err_json(404, "NOT_FOUND", "no such device command");
    };
    if body["ok"].as_bool().unwrap_or(false) {
        cmd["status"] = serde_json::json!("done");
        cmd["done_ms"] = serde_json::json!(now_ms());
    } else {
        cmd["status"] = serde_json::json!("failed");
        cmd["error"] = serde_json::json!(body["error"]
            .as_str()
            .unwrap_or("the phone did not say why"));
        cmd["done_ms"] = serde_json::json!(now_ms());
    }
    // Clone the outcome out before the immutable borrow below.
    let status = cmd["status"].clone();
    if let Err(r) = store_write(app, DEVICE_COMMANDS, &store) {
        return r;
    }
    json_ok(serde_json::json!({
        "ok": true,
        "id": id,
        "status": status,
    }))
}

/// Drop finished commands so the queue cannot grow without bound. Called on
/// the read path, the same way expired device data is purged on read.
pub fn device_commands_prune(app: &App) {
    let _guard = store_lock();
    let mut store = store_read(app, DEVICE_COMMANDS);
    let Some(obj) = store.as_object_mut() else {
        return;
    };
    let cutoff = now_ms() - 7 * 86_400_000;
    obj.retain(|_, c| {
        let finished = c["status"] != "pending";
        !finished || c["done_ms"].as_i64().unwrap_or(0) >= cutoff
    });
    let _ = store_write(app, DEVICE_COMMANDS, &store);
}

// ---------------------------------------------------------------------------
// Devices: push registration and notification preferences. Delivery
// goes through the push relay (`push_group`) when credentials and a
// real token exist; until then the record says
// `delivery: "registered_only"` rather than pretending.
// ---------------------------------------------------------------------------

const DEVICES: &str = "devices.json";

/// Stored device records, raw. The push relay reads these.
pub fn device_records(app: &App) -> Vec<serde_json::Value> {
    store_list(app, DEVICES)
}

/// What delivery this record can honestly claim right now.
fn delivery_state(app: &App, device: &serde_json::Value) -> &'static str {
    let kind = device["token_kind"].as_str().unwrap_or("local");
    if crate::push_group::load_state(app).ready_for(kind) {
        match kind {
            "fcm" => "fcm_ready",
            _ => "apns_ready",
        }
    } else {
        "registered_only"
    }
}

pub fn devices_list(app: &App) -> Response {
    let devices: Vec<_> = device_records(app)
        .into_iter()
        .map(|mut d| {
            d["delivery"] = serde_json::json!(delivery_state(app, &d));
            d
        })
        .collect();
    json_ok(serde_json::json!({"devices": devices}))
}

pub fn devices_register(app: &App, req: &Request) -> Response {
    let _guard = store_lock();
    let body = match body_json(req) {
        Ok(b) => b,
        Err(r) => return r,
    };
    let push_token = body["push_token"].as_str().unwrap_or("").trim().to_string();
    if push_token.is_empty() {
        return bad_json("a device registration needs a push_token");
    }
    // A local install id is not a push token and must never be sent
    // to FCM/APNs; the kind is recorded so dispatch can say so.
    let token_kind = match body["token_kind"].as_str() {
        Some(kind @ ("fcm" | "apns" | "local")) => kind.to_string(),
        _ if push_token.starts_with("local:") => "local".to_string(),
        _ => match body["platform"].as_str().unwrap_or("") {
            "ios" => "apns".to_string(),
            "android" => "fcm".to_string(),
            _ => "local".to_string(),
        },
    };
    let mut all = store_list(app, DEVICES);
    // Re-registering the same token updates the one record.
    if let Some(existing) = all.iter_mut().find(|d| d["push_token"] == push_token) {
        existing["name"] = serde_json::json!(body["name"].as_str().unwrap_or("phone"));
        existing["platform"] = serde_json::json!(body["platform"].as_str().unwrap_or(""));
        existing["token_kind"] = serde_json::json!(token_kind);
        existing["preferences"] = body["preferences"].clone();
        existing["updated_ms"] = serde_json::json!(now_ms());
        let mut out = existing.clone();
        out["delivery"] = serde_json::json!(delivery_state(app, &out));
        if let Err(r) = store_write(app, DEVICES, &serde_json::json!(all)) {
            return r;
        }
        return json_ok(out);
    }
    let mut record = serde_json::json!({
        "id": new_id("device"),
        "name": body["name"].as_str().unwrap_or("phone"),
        "platform": body["platform"].as_str().unwrap_or(""),
        "push_token": push_token,
        "token_kind": token_kind,
        "preferences": body["preferences"].clone(),
        "delivery": "registered_only",
        "created_ms": now_ms(),
        "updated_ms": now_ms(),
    });
    record["delivery"] = serde_json::json!(delivery_state(app, &record));
    all.push(record.clone());
    if let Err(r) = store_write(app, DEVICES, &serde_json::json!(all)) {
        return r;
    }
    created_json(record)
}

pub fn devices_delete(app: &App, id: &str) -> Response {
    let _guard = store_lock();
    let mut all = store_list(app, DEVICES);
    let before = all.len();
    all.retain(|d| d["id"] != id);
    if all.len() == before {
        return err_json(404, "NOT_FOUND", "no such device");
    }
    if let Err(r) = store_write(app, DEVICES, &serde_json::json!(all)) {
        return r;
    }
    json_ok(serde_json::json!({"ok": true}))
}

// ---------------------------------------------------------------------------
// Checkpoint review: list safewrite checkpoints with their files, revert
// one file, or keep it (recorded, so the review queue can clear it).
// ---------------------------------------------------------------------------

const REVIEW: &str = "checkpoint-review.json";

fn safewrite_dir(app: &App) -> PathBuf {
    app.data_dir.join("safewrite")
}

pub fn checkpoints_list(app: &App) -> Response {
    let writer = match pantheon_exec::safewrite::SafeWriter::new(safewrite_dir(app)) {
        Ok(w) => w,
        Err(e) => return err_json(500, "SAFEWRITE", &format!("open checkpoints: {e}")),
    };
    let kept = store_read(app, REVIEW);
    let checkpoints = match writer.list_checkpoints() {
        Ok(c) => c,
        Err(e) => return err_json(500, "SAFEWRITE", &format!("list checkpoints: {e}")),
    };
    let out: Vec<_> = checkpoints
        .iter()
        .map(|cp| {
            serde_json::json!({
                "id": cp.id,
                "created_ms": cp.created_ms,
                "ledger_seq": cp.ledger_seq,
                "files": cp.files.iter().map(|f| serde_json::json!({
                    "path": f.path.display().to_string(),
                    "existed": f.existed,
                    "kept": kept[&cp.id][f.path.display().to_string()].as_bool().unwrap_or(false),
                })).collect::<Vec<_>>(),
            })
        })
        .collect();
    json_ok(serde_json::json!({"checkpoints": out}))
}

pub fn checkpoint_revert_file(app: &App, id: &str, req: &Request) -> Response {
    let body = match body_json(req) {
        Ok(b) => b,
        Err(r) => return r,
    };
    let Some(path) = body["path"].as_str().filter(|p| !p.is_empty()) else {
        return bad_json("revert needs a path");
    };
    let writer = match pantheon_exec::safewrite::SafeWriter::new(safewrite_dir(app)) {
        Ok(w) => w,
        Err(e) => return err_json(500, "SAFEWRITE", &format!("open checkpoints: {e}")),
    };
    match writer.restore_checkpoint_file(id, Path::new(path)) {
        Ok(restored) => json_ok(serde_json::json!({
            "ok": true,
            "restored": restored.iter().map(|p| p.display().to_string()).collect::<Vec<_>>(),
        })),
        Err(e) => conflict(&e.code, &e.cause),
    }
}

/// `GET /api/checkpoints/:id/diff?path=`: unified diff of one file's
/// checkpoint pre-image against the file as it stands now.
pub fn checkpoint_diff(app: &App, id: &str, req: &Request) -> Response {
    let Some(path) = req.query.get("path").filter(|p| !p.is_empty()) else {
        return bad_json("diff needs a path query parameter");
    };
    let writer = match pantheon_exec::safewrite::SafeWriter::new(safewrite_dir(app)) {
        Ok(w) => w,
        Err(e) => return err_json(500, "SAFEWRITE", &format!("open checkpoints: {e}")),
    };
    match writer.checkpoint_file_diff(id, Path::new(path)) {
        Ok(d) => json_ok(serde_json::json!({
            "id": id,
            "path": d.path.display().to_string(),
            "existed": d.existed,
            "current_exists": d.current_exists,
            "binary": d.binary,
            "truncated": d.truncated,
            "diff": d.diff,
        })),
        Err(e) if e.code == "SAFE_NO_CHECKPOINT_FILE" || e.code == "SAFE_NO_CHECKPOINT" => {
            err_json(404, "NOT_FOUND", &e.cause)
        }
        Err(e) => conflict(&e.code, &e.cause),
    }
}

pub fn checkpoint_keep_file(app: &App, id: &str, req: &Request) -> Response {
    let _guard = store_lock();
    let body = match body_json(req) {
        Ok(b) => b,
        Err(r) => return r,
    };
    let Some(path) = body["path"].as_str().filter(|p| !p.is_empty()) else {
        return bad_json("keep needs a path");
    };
    let mut kept = store_read(app, REVIEW);
    if !kept.is_object() {
        kept = serde_json::json!({});
    }
    if !kept[id].is_object() {
        kept[id] = serde_json::json!({});
    }
    kept[id][path] = serde_json::json!(true);
    if let Err(r) = store_write(app, REVIEW, &kept) {
        return r;
    }
    json_ok(serde_json::json!({"ok": true, "kept": path}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app() -> (App, PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "pantheon-mobile-test-{}-{}",
            std::process::id(),
            new_id("t")
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let app = App {
            data_dir: dir.clone(),
            token: "t".into(),
            bind: "127.0.0.1".into(),
            bind_all: false,
            on_approval: None,
            send_locks: Default::default(),
            ui_action_locks: Default::default(),
            turn_children: Default::default(),
            swarm: crate::swarm::orchestrator_for(&dir),
            desktop: Default::default(),
        };
        (app, dir)
    }

    fn req(body: serde_json::Value) -> Request {
        Request {
            method: "POST".into(),
            path: "/".into(),
            query: Default::default(),
            headers: Default::default(),
            body: serde_json::to_vec(&body).unwrap(),
        }
    }

    fn body_of(resp: &Response) -> serde_json::Value {
        match resp {
            Response::Buffered { body, .. } => serde_json::from_slice(body).unwrap(),
            _ => panic!("expected buffered response"),
        }
    }

    /// Seed the queue the way the agent's `device_write` tool leaves it.
    fn seed(app: &App, cmds: serde_json::Value) {
        // Response is not Debug, so unwrap() cannot print a failure here.
        store_write(app, DEVICE_COMMANDS, &cmds).ok().expect("seed");
    }

    fn cmd(id: &str, created_ms: i64) -> serde_json::Value {
        serde_json::json!({
            "id": id,
            "category": "calendar",
            "action": "add_event",
            "params": {"title": "standup", "begin_ms": 1_700_000_000_000i64},
            "created_ms": created_ms,
            "status": "pending",
        })
    }

    #[test]
    fn queue_lists_pending_oldest_first_and_acks_clears_it() {
        let (app, dir) = app();
        seed(
            &app,
            serde_json::json!({"b": cmd("b", 200), "a": cmd("a", 100)}),
        );
        let listed = body_of(&device_commands_list(&app));
        let ids: Vec<&str> = listed["commands"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, vec!["a", "b"], "oldest first: {listed}");
        assert_eq!(listed["count"], 2);

        let acked = body_of(&device_commands_ack(
            &app,
            "a",
            &req(serde_json::json!({"ok": true})),
        ));
        assert_eq!(acked["status"], "done");

        let after = body_of(&device_commands_list(&app));
        assert_eq!(after["count"], 1, "acked command leaves the queue: {after}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn ack_records_why_the_phone_failed() {
        let (app, dir) = app();
        seed(&app, serde_json::json!({"x": cmd("x", 100)}));
        let acked = body_of(&device_commands_ack(
            &app,
            "x",
            &req(serde_json::json!({"ok": false, "error": "calendar permission denied"})),
        ));
        assert_eq!(acked["status"], "failed");
        let after = body_of(&device_commands_list(&app));
        // The phone must not retry it...
        assert_eq!(after["count"], 0, "failed work leaves the queue: {after}");
        // ...but it must not vanish either, or the agent never learns the
        // write did not land.
        assert_eq!(after["failed"].as_array().unwrap().len(), 1, "{after}");
        assert_eq!(
            after["failed"][0]["error"], "calendar permission denied",
            "{after}"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn ack_of_an_unknown_command_is_a_404() {
        let (app, dir) = app();
        seed(&app, serde_json::json!({}));
        let resp = device_commands_ack(&app, "nope", &req(serde_json::json!({"ok": true})));
        assert!(matches!(&resp, Response::Buffered { status, .. } if *status == 404));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn finished_commands_are_pruned_on_read() {
        let (app, dir) = app();
        let old = now_ms() - 30 * 86_400_000;
        let mut done = cmd("done", 100);
        done["status"] = serde_json::json!("done");
        done["done_ms"] = serde_json::json!(old);
        seed(
            &app,
            serde_json::json!({"done": done, "live": cmd("live", 200)}),
        );
        let after = body_of(&device_commands_list(&app));
        let ids: Vec<&str> = after["commands"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["id"].as_str().unwrap())
            .collect();
        assert_eq!(
            ids,
            vec!["live"],
            "old finished command is dropped: {after}"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_command_never_claims_the_server_ran_it() {
        let (app, dir) = app();
        seed(&app, serde_json::json!({"q": cmd("q", 100)}));
        let listed = body_of(&device_commands_list(&app));
        assert!(
            listed["note"]
                .as_str()
                .unwrap()
                .contains("the phone applies"),
            "the list must say who does the work: {listed}"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn commitment_checkin_counts_once_a_day() {
        let (app, dir) = app();
        let created = commitments_create(
            &app,
            &req(serde_json::json!({"kind": "habit", "title": "study"})),
        );
        let id = body_of(&created)["id"].as_str().unwrap().to_string();
        assert_eq!(body_of(&commitments_checkin(&app, &id))["streak"], 1);
        assert_eq!(body_of(&commitments_checkin(&app, &id))["streak"], 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn room_message_routes_by_mention_then_lead() {
        let (app, dir) = app();
        let created = rooms_create(
            &app,
            &req(serde_json::json!({
                "title": "launch", "members": ["nyx", "forge"], "lead": "nyx",
            })),
        );
        let id = body_of(&created)["id"].as_str().unwrap().to_string();
        let mentioned = rooms_post(
            &app,
            &id,
            &req(serde_json::json!({"text": "@forge green?"})),
        );
        assert_eq!(
            body_of(&mentioned)["routed_to"],
            serde_json::json!(["forge"])
        );
        let plain = rooms_post(&app, &id, &req(serde_json::json!({"text": "status?"})));
        assert_eq!(body_of(&plain)["routed_to"], serde_json::json!(["nyx"]));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn sharing_off_refuses_and_deletes() {
        let (app, dir) = app();
        let refused = device_data_post(&app, "health", &req(serde_json::json!({"steps": 10})));
        assert!(matches!(refused, Response::Buffered { status: 403, .. }));
        sharing_put(&app, &req(serde_json::json!({"health": {"enabled": true}})));
        device_data_post(&app, "health", &req(serde_json::json!({"steps": 10})));
        assert!(body_of(&device_data_get(&app, "health"))["data"].is_object());
        sharing_put(
            &app,
            &req(serde_json::json!({"health": {"enabled": false}})),
        );
        assert!(body_of(&device_data_get(&app, "health"))["data"].is_null());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn expired_device_data_is_not_served() {
        let (app, dir) = app();
        sharing_put(
            &app,
            &req(serde_json::json!({"health": {"enabled": true, "retention": "30_days"}})),
        );
        device_data_post(&app, "health", &req(serde_json::json!({"steps": 10})));
        // Backdate past the recorded retention.
        let mut data = store_read(&app, DEVICE_DATA);
        data["health"]["received_ms"] = serde_json::json!(now_ms() - 31 * 86_400_000);
        assert!(store_write(&app, DEVICE_DATA, &data).is_ok());
        assert!(body_of(&device_data_get(&app, "health"))["data"].is_null());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn bad_retention_is_refused() {
        let (app, dir) = app();
        let resp = sharing_put(
            &app,
            &req(serde_json::json!({"health": {"retention": "forever-ish"}})),
        );
        assert!(matches!(resp, Response::Buffered { status: 400, .. }));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn local_install_id_registers_as_no_push_token() {
        let (app, dir) = app();
        let created = devices_register(
            &app,
            &req(serde_json::json!({
                "push_token": "local:abc", "platform": "android",
            })),
        );
        let body = body_of(&created);
        assert_eq!(body["token_kind"], "local");
        assert_eq!(body["delivery"], "registered_only");
        let sent = crate::push_group::dispatch(&app, "T", "B", &serde_json::json!({}), None);
        assert_eq!(sent[0]["status"], "no_push_token");
        let _ = std::fs::remove_dir_all(dir);
    }
}
