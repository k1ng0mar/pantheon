//! The Design Studio workspace's native side.
//!
//! Every command here is one call into
//! `pantheon_design::tools_group::dispatch` - the same dispatcher the agent's
//! `design_*` tools and the terminal's `/design` go through. The desktop owns
//! no design logic: it asks the subsystem for artboards, gate runs, versions
//! and exports, and shows what came back. That is what keeps the studio, the
//! terminal and a run from disagreeing about what an artboard or a verdict is.
//!
//! This host's two seams are wired in [`crate::design_host`], from the same
//! `config.toml` the agent reads: the rendered pass needs `[tools] browser`,
//! and the critic is the `[verify]` auxiliary slot. Without either, the gate
//! reports `render-unverified` and a critique reports why no review ran. Both
//! are honest gaps, and neither closes by opening the studio.

use pantheon_design::tools_group::{self as design, DesignOptions};
use serde_json::{json, Value};
use std::path::Path;
use tauri::State;

use crate::AppState;

type Result<T> = std::result::Result<T, String>;

/// The options this surface runs with: the task's checkout and Pantheon's own
/// data dir, so `design.db` is the same history the terminal and the agent
/// read.
fn options(root: &Path) -> DesignOptions {
    crate::design_host::options(root, &pantheon_api::data_dir::resolve())
}

/// The same options with the data dir and the config named, so a test never
/// writes its versions into the operator's own `design.db`, and never
/// inherits their `[tools]` or `[verify]`.
#[cfg(test)]
fn options_at(
    root: &Path,
    data_dir: &Path,
    config: &pantheon_api::config::Config,
) -> DesignOptions {
    crate::design_host::options_with(root, data_dir, config)
}

/// One asset call: list, add, fetch, preview, placeholder or embed. The
/// same `design_asset` a run goes through, so the studio's library is the
/// subsystem's record, never a desktop store.
#[tauri::command]
pub async fn design_studio_asset(
    state: State<'_, AppState>,
    project_id: String,
    session_id: Option<String>,
    action: String,
    payload: Option<Value>,
) -> Result<Value> {
    let root = state.root(&project_id, session_id.as_deref())?;
    crate::blocking(move || {
        let mut payload = match payload {
            Some(Value::Object(map)) => Value::Object(map),
            _ => json!({}),
        };
        payload["action"] = json!(action);
        call(&options(&root), "design_asset", payload)
    })
    .await
}

/// One tool call, parsed back into a value the renderer can show.
fn call(options: &DesignOptions, tool: &str, args: Value) -> Result<Value> {
    let text = design::dispatch(options, tool, &args.to_string())
        .map_err(|e| format!("{}: {} - {}", e.code, e.cause, e.remediation))?;
    serde_json::from_str(&text).map_err(|e| format!("{tool} answered with unreadable JSON: {e}"))
}

/// Studios, artboards, the artifact types and the design system, in one read:
/// everything the workspace's left column and type picker need.
#[tauri::command]
pub async fn design_studio_overview(
    state: State<'_, AppState>,
    project_id: String,
    session_id: Option<String>,
) -> Result<Value> {
    let root = state.root(&project_id, session_id.as_deref())?;
    crate::blocking(move || {
        let options = options(&root);
        let listed = call(&options, "design_list", json!({}))?;
        let types = call(&options, "design_types", json!({}))?;
        let system = call(&options, "design_system", json!({"action": "list"}))?;
        Ok(json!({
            "folder": listed["folder"],
            "artboards": listed["artboards"],
            "studios": listed["studios"],
            "openComments": listed["openComments"],
            "types": types["types"],
            "system": system,
        }))
    })
    .await
}

/// One artboard: the document, its canvas width, its sliders and its version
/// list. The studio reads the document and its history together so a restore
/// cannot leave the canvas showing a version the store no longer has.
#[tauri::command]
pub async fn design_studio_artboard(
    state: State<'_, AppState>,
    project_id: String,
    session_id: Option<String>,
    name: String,
    studio: Option<String>,
    artifact_type: Option<String>,
) -> Result<Value> {
    let root = state.root(&project_id, session_id.as_deref())?;
    crate::blocking(move || {
        let options = options(&root);
        let mut args = json!({"name": name});
        if let Some(studio) = studio.as_deref().filter(|s| !s.trim().is_empty()) {
            args["studio"] = json!(studio);
        }
        let read = call(&options, "design_read", args.clone())?;
        let knobs = call(&options, "design_knobs", args.clone())?;
        let versions = call(&options, "design_versions", args.clone())?;
        let declared = call(
            &options,
            "design_type",
            json!({"studio": args["studio"].clone()}),
        )?;
        let gate = call(
            &options,
            "design_gate",
            match artifact_type.as_deref().filter(|t| !t.trim().is_empty()) {
                Some(kind) => {
                    json!({"name": read["name"], "studio": args["studio"].clone(), "type": kind})
                }
                None => json!({"name": read["name"], "studio": args["studio"].clone()}),
            },
        )?;
        Ok(json!({
            "name": read["name"],
            "studio": read["studio"],
            "html": read["html"],
            "width": read["width"],
            "slides": read["slides"],
            "knobs": knobs["knobs"],
            "values": knobs["values"],
            "knobSource": knobs["source"],
            "knobAudit": knobs["audit"],
            "versions": versions["versions"],
            "type": declared["type"],
            "gate": gate,
        }))
    })
    .await
}

/// Save a document. This is the only write path the workspace has: it goes
/// through `design_write`, so every save becomes a version and the canvas can
/// be restored from any of them.
#[tauri::command]
pub async fn design_studio_write(
    state: State<'_, AppState>,
    project_id: String,
    session_id: Option<String>,
    name: String,
    studio: Option<String>,
    html: String,
    note: Option<String>,
) -> Result<Value> {
    let root = state.root(&project_id, session_id.as_deref())?;
    crate::blocking(move || {
        let options = options(&root);
        let mut args = json!({"name": name, "html": html});
        if let Some(studio) = studio.as_deref().filter(|s| !s.trim().is_empty()) {
            args["studio"] = json!(studio);
        }
        if let Some(note) = note.as_deref().filter(|n| !n.trim().is_empty()) {
            args["note"] = json!(note);
        }
        call(&options, "design_write", args)
    })
    .await
}

/// Set slider values. Nothing is written to the document: the values are
/// stored per artboard and baked into every export, which is what makes a
/// slider a refinement rather than an edit.
#[tauri::command]
pub async fn design_studio_knobs(
    state: State<'_, AppState>,
    project_id: String,
    session_id: Option<String>,
    name: String,
    studio: Option<String>,
    values: Value,
) -> Result<Value> {
    let root = state.root(&project_id, session_id.as_deref())?;
    crate::blocking(move || {
        let options = options(&root);
        let mut args = json!({"name": name, "values": values});
        if let Some(studio) = studio.as_deref().filter(|s| !s.trim().is_empty()) {
            args["studio"] = json!(studio);
        }
        call(&options, "design_knobs", args)
    })
    .await
}

/// Run the gate. Findings are the subsystem's, not the window's: the same
/// rules, the same severities and the same repairs a run would get.
#[tauri::command]
pub async fn design_studio_gate(
    state: State<'_, AppState>,
    project_id: String,
    session_id: Option<String>,
    name: String,
    studio: Option<String>,
    artifact_type: Option<String>,
    deliberate: Option<Vec<String>>,
) -> Result<Value> {
    let root = state.root(&project_id, session_id.as_deref())?;
    crate::blocking(move || {
        let options = options(&root);
        let mut args = json!({"name": name});
        if let Some(studio) = studio.as_deref().filter(|s| !s.trim().is_empty()) {
            args["studio"] = json!(studio);
        }
        if let Some(kind) = artifact_type.as_deref().filter(|t| !t.trim().is_empty()) {
            args["type"] = json!(kind);
        }
        if let Some(rules) = deliberate.filter(|r| !r.is_empty()) {
            args["deliberate"] = json!(rules);
        }
        call(&options, "design_gate", args)
    })
    .await
}

/// The design director's review, through the `[verify]` auxiliary model. With
/// no critic configured the call reports `DESIGN_NO_CRITIC` and the panel says
/// so: no review is not a pass.
#[tauri::command]
pub async fn design_studio_critique(
    state: State<'_, AppState>,
    project_id: String,
    session_id: Option<String>,
    name: String,
    studio: Option<String>,
    brief: Option<String>,
) -> Result<Value> {
    let root = state.root(&project_id, session_id.as_deref())?;
    crate::blocking(move || {
        let options = options(&root);
        let mut args = json!({"name": name});
        if let Some(studio) = studio.as_deref().filter(|s| !s.trim().is_empty()) {
            args["studio"] = json!(studio);
        }
        if let Some(brief) = brief.as_deref().filter(|b| !b.trim().is_empty()) {
            args["brief"] = json!(brief);
        }
        call(&options, "design_critique", args)
    })
    .await
}

/// Bring one version back. The old document comes back as a new version, so
/// nothing is rewritten in place and the history stays honest.
#[tauri::command]
pub async fn design_studio_restore(
    state: State<'_, AppState>,
    project_id: String,
    session_id: Option<String>,
    name: String,
    studio: Option<String>,
    version: i64,
) -> Result<Value> {
    let root = state.root(&project_id, session_id.as_deref())?;
    crate::blocking(move || {
        let options = options(&root);
        let mut args = json!({"name": name, "v": version});
        if let Some(studio) = studio.as_deref().filter(|s| !s.trim().is_empty()) {
            args["studio"] = json!(studio);
        }
        call(&options, "design_restore", args)
    })
    .await
}

/// Declare what the studio is building, or read the declaration back.
#[tauri::command]
pub async fn design_studio_type(
    state: State<'_, AppState>,
    project_id: String,
    session_id: Option<String>,
    studio: Option<String>,
    artifact_type: Option<String>,
) -> Result<Value> {
    let root = state.root(&project_id, session_id.as_deref())?;
    crate::blocking(move || {
        let options = options(&root);
        let mut args = json!({});
        if let Some(studio) = studio.as_deref().filter(|s| !s.trim().is_empty()) {
            args["studio"] = json!(studio);
        }
        if let Some(kind) = artifact_type.as_deref().filter(|t| !t.trim().is_empty()) {
            args["type"] = json!(kind);
        }
        call(&options, "design_type", args)
    })
    .await
}

/// Where an import reads its stylesheet from when it is not pasted in: a file
/// inside the checkout, or an address the host's sourcing may fetch. Neither
/// changes what an import accepts — the dispatcher reads hex declarations and
/// nothing else, whatever the source.
#[derive(Debug, Default, serde::Deserialize)]
#[serde(default)]
pub struct SystemSource {
    file: Option<String>,
    url: Option<String>,
}

/// Bind, import or read the design system the studio builds inside. An
/// import reads CSS the project did not write, so it goes through
/// `design_system import`: hex custom properties only, saved to the library
/// and bound to the studio.
#[tauri::command]
pub async fn design_studio_system(
    state: State<'_, AppState>,
    project_id: String,
    session_id: Option<String>,
    action: String,
    name: Option<String>,
    css: Option<String>,
    source: Option<SystemSource>,
) -> Result<Value> {
    let root = state.root(&project_id, session_id.as_deref())?;
    crate::blocking(move || {
        let options = options(&root);
        let mut args = json!({"action": action});
        if let Some(name) = name.as_deref().filter(|n| !n.trim().is_empty()) {
            args["name"] = json!(name);
        }
        if let Some(css) = css.as_deref().filter(|c| !c.trim().is_empty()) {
            args["css"] = json!(css);
        }
        if let Some(source) = source.as_ref() {
            let file = source.file.as_deref().filter(|f| !f.trim().is_empty());
            if let Some(file) = file {
                args["file"] = json!(file);
            }
            let url = source.url.as_deref().filter(|u| !u.trim().is_empty());
            if let Some(url) = url {
                args["url"] = json!(url);
            }
        }
        call(&options, "design_system", args)
    })
    .await
}

/// Export. PDF and PPTX need a rendered page per screen: with the browser
/// granted the studio captures each artboard at its own width, and without it
/// the export refuses by name instead of writing a file that only looks like
/// the design.
#[tauri::command]
pub async fn design_studio_export(
    state: State<'_, AppState>,
    project_id: String,
    session_id: Option<String>,
    format: String,
    name: Option<String>,
    studio: Option<String>,
    title: Option<String>,
) -> Result<Value> {
    let root = state.root(&project_id, session_id.as_deref())?;
    crate::blocking(move || {
        let options = options(&root);
        let mut args = json!({"format": format});
        if let Some(name) = name.as_deref().filter(|n| !n.trim().is_empty()) {
            args["name"] = json!(name);
        }
        if let Some(studio) = studio.as_deref().filter(|s| !s.trim().is_empty()) {
            args["studio"] = json!(studio);
        }
        if let Some(title) = title.as_deref().filter(|t| !t.trim().is_empty()) {
            args["title"] = json!(title);
        }
        call(&options, "design_export", args)
    })
    .await
}

/// One artboard's comments: the reader's own words about named elements, which
/// is what the repair loop works from.
#[tauri::command]
pub async fn design_studio_comments(
    state: State<'_, AppState>,
    project_id: String,
    session_id: Option<String>,
    status: Option<String>,
) -> Result<Value> {
    let root = state.root(&project_id, session_id.as_deref())?;
    crate::blocking(move || {
        let options = options(&root);
        let args = match status.as_deref().filter(|s| !s.trim().is_empty()) {
            Some(status) => json!({"status": status}),
            None => json!({"status": "all"}),
        };
        call(&options, "design_comments", args)
    })
    .await
}

/// Mark a comment resolved once the change is in, with an optional note.
#[tauri::command]
pub async fn design_studio_resolve(
    state: State<'_, AppState>,
    project_id: String,
    session_id: Option<String>,
    id: String,
    note: Option<String>,
) -> Result<Value> {
    let root = state.root(&project_id, session_id.as_deref())?;
    crate::blocking(move || {
        let options = options(&root);
        let mut args = json!({"id": id});
        if let Some(note) = note.as_deref().filter(|n| !n.trim().is_empty()) {
            args["note"] = json!(note);
        }
        call(&options, "design_resolve", args)
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "pantheon-desktop-design-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.canonicalize().unwrap()
    }

    /// No grants: the browser group off and no `[verify]` slot, which is what
    /// this host has to report honestly rather than paper over.
    fn ungranted() -> pantheon_api::config::Config {
        pantheon_api::config::Config {
            tools: Some(pantheon_api::config::ToolsSection {
                browser: Some(false),
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    #[test]
    fn a_command_is_one_dispatcher_call_and_a_version_is_written() {
        let root = temp_dir("write");
        let data = temp_dir("write-data");
        let options = options_at(&root, &data, &ungranted());
        let saved = call(
            &options,
            "design_write",
            json!({"name": "home", "html": "<!doctype html><html lang=\"en\"><head><title>Home</title></head><body><h1>Hi</h1></body></html>"}),
        )
        .unwrap();
        assert_eq!(saved["version"], 1);
        let listed = call(&options, "design_list", json!({})).unwrap();
        assert_eq!(listed["artboards"][0]["name"], "home.html");
        let gate = call(&options, "design_gate", json!({"name": "home"})).unwrap();
        // No renderer on this host: the gap is named, never silently passed.
        let rules: Vec<&str> = gate["findings"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|f| f["rule"].as_str())
            .collect();
        assert!(rules.contains(&"render-unverified"), "{rules:?}");
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn a_studios_type_is_declared_and_read_back() {
        let root = temp_dir("type");
        let data = temp_dir("type-data");
        let options = options_at(&root, &data, &ungranted());
        let declared = call(
            &options,
            "design_type",
            json!({"studio": "deck", "type": "slides"}),
        )
        .unwrap();
        assert_eq!(declared["type"], "slides");
        let read = call(&options, "design_type", json!({"studio": "deck"})).unwrap();
        assert_eq!(read["type"], "slides");
        // An unknown type is refused with the ids to pick from.
        let refused = call(
            &options,
            "design_type",
            json!({"type": "interpretive dance"}),
        )
        .unwrap_err();
        assert!(refused.contains("DESIGN_BAD_ARGS"), "{refused}");
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn a_studio_with_no_grants_names_every_gap() {
        // No browser and no `[verify]`: the surface must still list, write and
        // gate what it can read, and say plainly what it could not do.
        let root = temp_dir("gaps");
        let data = temp_dir("gaps-data");
        let options = options_at(&root, &data, &ungranted());
        call(
            &options,
            "design_write",
            json!({"name": "home", "html": "<!doctype html><html lang=\"en\"><head><title>Home</title></head><body><h1>Hi</h1></body></html>"}),
        )
        .unwrap();
        let gate = call(&options, "design_gate", json!({"name": "home"})).unwrap();
        let rules: Vec<&str> = gate["findings"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|f| f["rule"].as_str())
            .collect();
        assert!(rules.contains(&"render-unverified"), "{rules:?}");
        let critique = call(&options, "design_critique", json!({"name": "home"})).unwrap_err();
        assert!(critique.contains("DESIGN_NO_CRITIC"), "{critique}");
        let export = call(&options, "design_export", json!({"format": "pdf"})).unwrap_err();
        assert!(
            export.contains("DESIGN_NO_CAPTURE") || export.contains("DESIGN_EXPORT_UNAVAILABLE"),
            "{export}"
        );
        // The formats that need no picture still work.
        let zipped = call(&options, "design_export", json!({"format": "zip"})).unwrap();
        assert_eq!(zipped["export"]["format"], "zip");
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&data);
    }
}
