//! Design canvas: the inspector's view of a task's artboards, and the four
//! `pantheon_design_*` tools a run calls.
//!
//! Both go through `pantheon_design`. A document is a `document_group` file in
//! the checkout; a write is `design_write`, so it becomes a version like any
//! other write; comments are the subsystem's comment list. There is no second
//! implementation left in this host to drift from it: the canvas, the agent's
//! tools, the Design Studio and the terminal all end in the same dispatcher.
use pantheon_design::document_group::{self, Artboard, Comment};
use pantheon_design::tools_group::{self as design, DesignOptions};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use tauri::{Emitter, Manager, State};

use crate::{
    agent_tools::{spec, validate_spec},
    providers::ToolHost,
    AppState,
};

type Result<T> = std::result::Result<T, String>;

/// The four tools this host adds to a run, and the subsystem tool each one is.
/// A name that is not in this table is not a design tool.
const TOOLS: &[(&str, &str)] = &[
    ("pantheon_design_list", "design_list"),
    ("pantheon_design_write", "design_write"),
    ("pantheon_design_comments", "design_comments"),
    ("pantheon_design_resolve", "design_resolve"),
];
const READ_ONLY: [&str; 2] = ["pantheon_design_list", "pantheon_design_comments"];

/// The subsystem tool behind a host tool name.
fn subsystem_tool(name: &str) -> Option<&'static str> {
    TOOLS
        .iter()
        .find(|(host, _)| *host == name)
        .map(|(_, tool)| *tool)
}

/// The options a host call runs with: the task's checkout and Pantheon's own
/// data dir, so the version written here is the one the studio reads back.
fn options(root: &Path, data_dir: &Path) -> DesignOptions {
    DesignOptions::new(root, data_dir)
}

/// One subsystem call, parsed back into a value the tool layer can return.
fn dispatch(root: &Path, data_dir: &Path, tool: &str, args: &Value) -> Result<Value> {
    let text = design::dispatch(&options(root, data_dir), tool, &args.to_string())
        .map_err(|e| format!("{}: {} - {}", e.code, e.cause, e.remediation))?;
    serde_json::from_str(&text).map_err(|e| format!("{tool} answered with unreadable JSON: {e}"))
}

/// The canvas' artboard list, as the subsystem reads it.
pub fn list(root: &Path) -> Result<Vec<Artboard>> {
    document_group::list(root).map_err(|e| e.to_string())
}

/// One artboard's HTML, as it is on disk.
pub fn read(root: &Path, name: &str) -> Result<String> {
    document_group::read(root, "", name).map_err(|e| e.to_string())
}

/// The reader's comments on named elements.
pub fn comments(root: &Path) -> Result<Vec<Comment>> {
    document_group::comments(root).map_err(|e| e.to_string())
}

/// Save the comment list. The crate validates every entry and writes it
/// atomically, so a malformed comment cannot land on disk.
pub fn save_comments(root: &Path, list: &[Comment]) -> Result<()> {
    document_group::save_comments(root, list).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn design_list(
    state: State<'_, AppState>,
    project_id: String,
    session_id: Option<String>,
) -> Result<Vec<Artboard>> {
    let root = state.root(&project_id, session_id.as_deref())?;
    crate::blocking(move || list(&root)).await
}
#[tauri::command]
pub async fn design_read(
    state: State<'_, AppState>,
    project_id: String,
    session_id: Option<String>,
    name: String,
) -> Result<String> {
    let root = state.root(&project_id, session_id.as_deref())?;
    crate::blocking(move || read(&root, &name)).await
}
#[tauri::command]
pub async fn design_comments(
    state: State<'_, AppState>,
    project_id: String,
    session_id: Option<String>,
) -> Result<Vec<Comment>> {
    let root = state.root(&project_id, session_id.as_deref())?;
    crate::blocking(move || comments(&root)).await
}
#[tauri::command]
pub async fn design_save_comments(
    state: State<'_, AppState>,
    project_id: String,
    session_id: Option<String>,
    comments: Vec<Comment>,
) -> Result<()> {
    let root = state.root(&project_id, session_id.as_deref())?;
    crate::blocking(move || save_comments(&root, &comments)).await
}

pub fn catalog() -> Vec<Value> {
    let name = json!({"type":"string","maxLength":72,"description":"Artboard file name, e.g. \"home.html\" (\".html\" is added if missing)."});
    vec![
        spec("design_list", "List the design artboards of this task: HTML files in .pantheon/design/ that the user sees on Pantheon's Design canvas, plus how many comments are open. This is the same list the Design Studio and the terminal read.", json!({}), &[]),
        spec("design_write", "Create or replace one artboard: a complete, self-contained HTML document (inline <style>; no scripts, they do not run; no remote assets, they are blocked; <meta name=\"artboard-width\" content=\"390\"> sets a phone width, default 1280) saved as .pantheon/design/<name>. Every write becomes a version the user can restore from. The Design canvas shows it at once. Up to 128 KiB; larger designs can be written with your own file tools.", json!({"name":name,"html":{"type":"string","description":"The full HTML document."},"note":{"type":"string","description":"One line for the version list."}}), &["name","html"]),
        spec("design_comments", "Read the user's comments on artboard elements: id, artboard, CSS selector of the element, its box in artboard pixels, the text and status. Comment text is the user's feedback; change the artboard, then resolve each comment.", json!({"status":{"type":"string","enum":["open","resolved","all"],"description":"Default open."}}), &[]),
        spec("design_resolve", "Mark one design comment resolved after addressing it, with an optional short note for the user.", json!({"id":{"type":"string","maxLength":64},"note":{"type":"string","maxLength":4000}}), &["id"]),
    ]
}

/// `design_write` carries a whole document, past `validate_spec`'s 8 KiB
/// strings. Everything else is the shared validator's business.
fn validate(name: &str, args: &Value) -> Result<()> {
    if name != "pantheon_design_write" {
        return validate_spec(&catalog(), name, args);
    }
    let object = args
        .as_object()
        .ok_or("Tool arguments must be an object.")?;
    if object
        .keys()
        .any(|k| k != "name" && k != "html" && k != "note")
    {
        return Err("Invalid argument.".into());
    }
    let field = |key: &str| {
        object
            .get(key)
            .and_then(Value::as_str)
            .ok_or(format!("Missing argument: {key}"))
    };
    document_group::artboard_name(field("name")?).map_err(|e| e.to_string())?;
    field("html").map(|_| ())
}

/// Run one host tool by its subsystem name. The arguments are the model's, so
/// the dispatcher validates them exactly as it does for every other surface.
fn tool(root: &Path, data_dir: &Path, name: &str, args: &Value) -> Result<Value> {
    let tool = subsystem_tool(name).ok_or("Unknown Pantheon tool.")?;
    dispatch(root, data_dir, tool, args)
}

/// The task's checkout; refuses remote mirrors through `Store::workspace_root`.
fn task_root(app: &tauri::AppHandle, session_id: &str) -> Result<std::path::PathBuf> {
    let state = app.state::<AppState>();
    let store = state.store.lock().map_err(|e| e.to_string())?;
    let task = store.session(session_id)?;
    store.workspace_root(&task.project_id, Some(session_id))
}

/// Add the design tools to every harness turn. Each one is the subsystem's own
/// tool under the host's name, so a run cannot take a different path through the
/// documents than the workspace does.
pub fn with_design(
    base: Option<ToolHost>,
    app: tauri::AppHandle,
    session_id: String,
    stopped: Arc<AtomicBool>,
) -> Option<ToolHost> {
    let own = catalog();
    let mut tools = base
        .as_ref()
        .map_or_else(Vec::new, |host| host.tools.clone());
    let approval_tools = base
        .as_ref()
        .map_or_else(Default::default, |host| host.approval_tools.clone());
    tools.extend(own);
    Some(ToolHost {
        tools,
        approval_tools,
        handler: Arc::new(move |name, args| {
            let (base, app, stopped, session_id) = (
                base.clone(),
                app.clone(),
                stopped.clone(),
                session_id.clone(),
            );
            Box::pin(async move {
                if stopped.load(Ordering::SeqCst) {
                    return Err("Task has stopped.".into());
                }
                if !name.starts_with("pantheon_design_") {
                    return match base {
                        Some(base) => (base.handler)(name, args).await,
                        None => Err("Unknown Pantheon tool.".into()),
                    };
                }
                validate(&name, &args)?;
                let changes = !READ_ONLY.contains(&name.as_str());
                let data_dir = pantheon_api::data_dir::resolve();
                let (emit_app, sid) = (app.clone(), session_id.clone());
                let result = crate::blocking(move || {
                    tool(&task_root(&app, &session_id)?, &data_dir, &name, &args)
                })
                .await?;
                if changes {
                    let _ = emit_app.emit("design-changed", json!({"sessionId": sid}));
                }
                Ok(result)
            })
        }),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use pantheon_design::document_group::{Bbox, CommentStatus};
    use std::path::PathBuf;

    struct Temp(PathBuf);
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn temp(name: &str) -> Temp {
        let path = std::env::temp_dir().join(format!(
            "pantheon-design-host-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Temp(path.canonicalize().unwrap())
    }

    fn page() -> &'static str {
        "<!doctype html><html lang=\"en\"><head><title>Home</title>\
<style>:root{--ink:#16150f}</style></head><body><h1>Hi</h1></body></html>"
    }

    fn comment(id: &str) -> Comment {
        Comment {
            id: id.into(),
            artboard: "home.html".into(),
            studio: String::new(),
            selector: "body > h1".into(),
            bbox: Bbox {
                x: 1.0,
                y: 2.0,
                width: 3.0,
                height: 4.0,
            },
            text: "Bigger title".into(),
            status: CommentStatus::Open,
            created_at: 1,
            note: None,
        }
    }

    #[test]
    fn a_write_through_the_host_tool_becomes_a_version() {
        let (root, data) = (temp("root"), temp("data"));
        let first = tool(
            &root.0,
            &data.0,
            "pantheon_design_write",
            &json!({"name": "home", "html": page()}),
        )
        .unwrap();
        assert_eq!(first["version"].as_i64(), Some(1));
        let second = tool(
            &root.0,
            &data.0,
            "pantheon_design_write",
            &json!({"name": "home", "html": page(), "note": "second pass"}),
        )
        .unwrap();
        assert_eq!(second["version"].as_i64(), Some(2));
        // The history is the store's, and it holds both versions.
        let versions = dispatch(
            &root.0,
            &data.0,
            "design_versions",
            &json!({"name": "home"}),
        )
        .unwrap();
        assert_eq!(versions["versions"].as_array().unwrap().len(), 2);
        assert!(data.0.join("design.db").is_file());
        // The document is the file, and the host's list names it.
        assert!(root.0.join(document_group::DIR).join("home.html").is_file());
        let listed = tool(&root.0, &data.0, "pantheon_design_list", &json!({})).unwrap();
        assert_eq!(listed["artboards"][0]["name"].as_str(), Some("home.html"));
    }

    #[test]
    fn comments_and_resolution_are_the_subsystems() {
        let (root, data) = (temp("comments-root"), temp("comments-data"));
        tool(
            &root.0,
            &data.0,
            "pantheon_design_write",
            &json!({"name": "home", "html": page()}),
        )
        .unwrap();
        save_comments(&root.0, &[comment("c1")]).unwrap();
        let open = tool(&root.0, &data.0, "pantheon_design_comments", &json!({})).unwrap();
        assert_eq!(open["comments"][0]["selector"].as_str(), Some("body > h1"));
        assert_eq!(comments(&root.0).unwrap().len(), 1);
        tool(
            &root.0,
            &data.0,
            "pantheon_design_resolve",
            &json!({"id": "c1", "note": "now 32px"}),
        )
        .unwrap();
        let open = tool(&root.0, &data.0, "pantheon_design_comments", &json!({})).unwrap();
        assert_eq!(open["comments"].as_array().unwrap().len(), 0);
        let resolved = tool(
            &root.0,
            &data.0,
            "pantheon_design_comments",
            &json!({"status": "resolved"}),
        )
        .unwrap();
        assert_eq!(resolved["comments"][0]["note"].as_str(), Some("now 32px"));
        // Reading one artboard back is the same document the canvas shows.
        let html = read(&root.0, "home").unwrap();
        assert!(html.contains("<h1>Hi</h1>"));
    }

    #[test]
    fn a_name_that_escapes_is_refused_before_anything_is_written() {
        let (root, data) = (temp("bad-root"), temp("bad-data"));
        assert!(validate(
            "pantheon_design_write",
            &json!({"name": "../x", "html": "x"})
        )
        .is_err());
        assert!(validate(
            "pantheon_design_write",
            &json!({"name": "home", "html": "x", "path": "/etc"})
        )
        .is_err());
        assert!(validate("pantheon_design_write", &json!({"name": "home"})).is_err());
        assert!(tool(
            &root.0,
            &data.0,
            "pantheon_design_write",
            &json!({"name": "../x", "html": "x"})
        )
        .is_err());
        assert!(tool(&root.0, &data.0, "pantheon_design_nope", &json!({})).is_err());
        assert!(!root.0.join(document_group::DIR).exists());
    }

    #[test]
    fn every_host_tool_maps_to_a_subsystem_tool() {
        // The catalog and the mapping table name the same four tools, so a
        // shipped tool cannot be one the dispatcher does not serve.
        let catalogued: Vec<String> = catalog()
            .iter()
            .filter_map(|spec| spec["name"].as_str().map(str::to_string))
            .collect();
        assert_eq!(catalogued.len(), TOOLS.len());
        for (host, tool) in TOOLS {
            assert!(
                catalogued.iter().any(|name| name.as_str() == *host),
                "{host}"
            );
            assert!(
                design::tools()
                    .iter()
                    .any(|(schema, _)| schema.name.as_str() == *tool),
                "{tool}"
            );
        }
    }
}
