//! the `design_*` tools: schemas, capabilities and dispatch.
//!
//! the crate owns the schemas and the work; `pantheon-tools` owns the
//! registry, so this module never sees a [`ToolRegistry`]. every tool maps
//! to a capability that already exists - writing a document is
//! `FilesystemWrite`, reading one is `FilesystemRead` - because the tool
//! group, not a new capability, is the permission story.

use crate::assets_group;
use crate::critic_group::{CritiqueRequest, NoCritic};
use crate::document_group as doc;
use crate::export_group::{self as export, ArtboardDoc, ExportFormat};
use crate::gate_group as gate;
use crate::render_group::{self as render, CaptureRequest, RenderRequest, Renderer};
use crate::store_group::{self as store, DesignStore};
use crate::systems_group::{DesignSystem, SystemKind, MAX_IMPORT_BYTES};
use crate::types_group;
use crate::{to_pantheon_error, Result};
use pantheon_api::capability::Capability;
use pantheon_api::error::PantheonError;
use pantheon_api::message::ToolSchema;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// What a host must provide: where the checkout is, where the bookkeeping
/// goes, and which renderer, critic and asset source it can offer.
#[derive(Clone)]
pub struct DesignOptions {
    /// the project folder: artboards live under `.pantheon/design/`.
    pub workspace_root: PathBuf,
    /// the surface's own data dir; `design.db` sits here.
    pub data_dir: PathBuf,
    /// a renderer, or [`crate::render_group::NoRenderer`] when the host
    /// has no browser to drive.
    pub renderer: Arc<dyn Renderer>,
    /// a critic, or `None`: a host with no aux model configured.
    pub critic: Option<Arc<dyn crate::critic_group::Critic>>,
    /// a source for assets, or [`crate::assets_group::NoSourcing`] when the
    /// host wires no web access. Searching and downloading are a grant,
    /// like the browser and the critic: the design group never implies
    /// them, and a studio with none still lists, embeds and exports.
    pub sourcing: Arc<dyn assets_group::Sourcing>,
    /// versions kept per artboard.
    pub max_versions: i64,
    /// rules the reader marked deliberate in this studio.
    pub deliberate: Vec<String>,
}

impl DesignOptions {
    pub fn new(workspace_root: impl Into<PathBuf>, data_dir: impl Into<PathBuf>) -> Self {
        Self {
            workspace_root: workspace_root.into(),
            data_dir: data_dir.into(),
            renderer: Arc::new(crate::render_group::NoRenderer::new(
                "this host has no browser backend configured",
            )),
            critic: None,
            sourcing: assets_group::no_sourcing(),
            max_versions: store::DEFAULT_VERSIONS,
            deliberate: Vec::new(),
        }
    }

    fn db_path(&self) -> PathBuf {
        self.data_dir.join("design.db")
    }

    fn root(&self) -> &Path {
        &self.workspace_root
    }

    /// One studio row per checkout, keyed by a digest of its path so a
    /// moved project does not collide with another.
    fn root_id(&self) -> String {
        let digest = crate::digest(&self.workspace_root.display().to_string());
        digest.chars().take(16).collect()
    }

    fn store(&self) -> Result<DesignStore> {
        DesignStore::open(&self.db_path())
    }
}

fn spec(name: &str, description: &str, parameters: serde_json::Value) -> ToolSchema {
    ToolSchema {
        name: name.to_string(),
        description: description.to_string(),
        parameters,
    }
}

/// Every tool this subsystem offers, with the capability it needs.
pub fn tools() -> Vec<(ToolSchema, Capability)> {
    vec![
        (
            spec(
                "design_list",
                "List the design artboards of this project: HTML files under .pantheon/design/ (flat, or in a studio folder), plus how many comments are open. A studio is a folder; flat artboards are the default studio.",
                serde_json::json!({"type": "object", "properties": {}}),
            ),
            Capability::FilesystemRead,
        ),
        (
            spec(
                "design_read",
                "Read one artboard's HTML, as it is on disk.",
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "name": {"type": "string", "description": "Artboard file name, e.g. \"home\" (\".html\" is added if missing)."},
                        "studio": {"type": "string", "description": "Studio folder; omit for the default studio."}
                    },
                    "required": ["name"]
                }),
            ),
            Capability::FilesystemRead,
        ),
        (
            spec(
                "design_write",
                "Create or replace one artboard: a complete, self-contained HTML document (inline <style>, no scripts, no remote assets) saved under .pantheon/design/. Sets the canvas width with <meta name=\"artboard-width\" content=\"390\"> (default 1280). Up to 128 KiB. Every write becomes a version.",
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "name": {"type": "string"},
                        "studio": {"type": "string"},
                        "html": {"type": "string", "description": "The full HTML document."},
                        "note": {"type": "string", "description": "One line for the version list."}
                    },
                    "required": ["name", "html"]
                }),
            ),
            Capability::FilesystemWrite,
        ),
        (
            spec(
                "design_comments",
                "Read the user's comments on artboard elements: id, artboard, CSS selector, its box, the text and status. The text is the user's feedback: change the artboard, then resolve each comment.",
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "status": {"type": "string", "enum": ["open", "resolved", "all"], "description": "Default open."}
                    }
                }),
            ),
            Capability::FilesystemRead,
        ),
        (
            spec(
                "design_resolve",
                "Mark one design comment resolved after addressing it, with an optional short note for the user.",
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "id": {"type": "string"},
                        "note": {"type": "string"}
                    },
                    "required": ["id"]
                }),
            ),
            Capability::FilesystemWrite,
        ),
        (
            spec(
                "design_versions",
                "List an artboard's versions, newest first. Versions are kept in the design store, not in the document.",
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "name": {"type": "string"},
                        "studio": {"type": "string"},
                        "limit": {"type": "integer", "minimum": 1, "maximum": 50}
                    },
                    "required": ["name"]
                }),
            ),
            Capability::FilesystemRead,
        ),
        (
            spec(
                "design_restore",
                "Restore one version of an artboard. The old document comes back as a new version, so nothing is rewritten in place.",
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "name": {"type": "string"},
                        "studio": {"type": "string"},
                        "v": {"type": "integer"}
                    },
                    "required": ["name", "v"]
                }),
            ),
            Capability::FilesystemWrite,
        ),
        (
            spec(
                "design_gate",
                "Run the design gate on one artboard: the mechanical checks that need no model (contrast, placeholder copy, generated-design tells, structure, props and slider binding), the rendered checks when this host can render, and the repairs that need no model. Reports findings by severity, never a bare pass. Use it before showing a design and after every rewrite.",
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "name": {"type": "string"},
                        "studio": {"type": "string"},
                        "type": {"type": "string", "description": "Artifact type id (website, web-app, dashboard, slides, ...); omit to use the studio's."},
                        "deliberate": {"type": "array", "items": {"type": "string"}, "description": "Ornament rules the user marked deliberate for this design."}
                    },
                    "required": ["name"]
                }),
            ),
            Capability::FilesystemRead,
        ),
        (
            spec(
                "design_critique",
                "Ask the critic model to review one artboard as a design director would: taste and fit, not mechanics. Returns a ship/fix verdict and at most five issues. Needs the critic slot configured.",
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "name": {"type": "string"},
                        "studio": {"type": "string"},
                        "brief": {"type": "string"}
                    },
                    "required": ["name"]
                }),
            ),
            Capability::FilesystemRead,
        ),
        (
            spec(
                "design_knobs",
                "Read the sliders a design offers (declared in <script id=\"dh-knobs\">, else derived from :root), and optionally set their values. Setting a value changes no document: it is saved per artboard and baked into every export.",
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "name": {"type": "string"},
                        "studio": {"type": "string"},
                        "values": {"type": "object", "additionalProperties": {"type": "string"}}
                    },
                    "required": ["name"]
                }),
            ),
            Capability::FilesystemRead,
        ),
        (
            spec(
                "design_system",
                "The design system bound to this project: list the built-in and library systems, bind one, show the bound one, or import one from CSS - pasted text, a .css file inside the project, or a stylesheet's http(s) address. An import is read for hex custom properties only, saves the system to the library and binds it unless bind is false.",
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "action": {"type": "string", "enum": ["list", "bind", "import", "show"]},
                        "name": {"type": "string", "description": "The system to bind, or the name to record an import under."},
                        "css": {"type": "string", "description": "Stylesheet text to import."},
                        "file": {"type": "string", "description": "A .css or .txt file inside the project to import."},
                        "url": {"type": "string", "description": "An http(s) stylesheet address to import; needs the WebSearch group and [websearch]."},
                        "bind": {"type": "boolean", "description": "Bind an imported system (default true); false saves it to the library only."}
                    },
                    "required": ["action"]
                }),
            ),
            Capability::FilesystemWrite,
        ),
        (
            spec(
                "design_export",
                "Export the design as one file or folder under .pantheon/design/export/: html (one file per screen), zip (every screen plus index, HANDOFF.md and DESIGN.md), design.md (the tokens), or handoff (the screen map and measured contrast). PDF and PPTX need a rendered page per screen and say so when none was produced.",
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "format": {"type": "string", "enum": ["html", "zip", "design.md", "handoff", "pdf", "pptx"]},
                        "name": {"type": "string", "description": "One artboard; omit for every screen of the studio."},
                        "studio": {"type": "string"},
                        "title": {"type": "string", "description": "The name used for the export files."}
                    },
                    "required": ["format"]
                }),
            ),
            Capability::FilesystemWrite,
        ),
        (
            spec(
                "design_asset",
                "Source an image for a design, or a placeholder where the image goes. Four states, four claims: discoverable (a search hit: nothing recorded, no licence read), licensed (what the source states about the licence and who it credits, recorded as stated and never verified), downloaded (the bytes are in .pantheon/design/assets/), embedded (the artboard references the copy as a data: URI, which the rendered policy already allows). placeholder returns an image that draws its own frame and caption from a generated SVG, so it renders with no picture and no network; paste it, then design_write. add and fetch need the web search group; embed needs a recorded licence and fills an address, or the empty data-asset slot a placeholder carries.",
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "action": {"type": "string", "enum": ["search", "add", "fetch", "embed", "placeholder", "preview", "list"]},
                        "query": {"type": "string", "description": "search: what to look for."},
                        "url": {"type": "string", "description": "add, fetch: the image's own address. add takes http(s) only."},
                        "id": {"type": "string", "description": "fetch, embed, preview: the asset id; omit to use the url."},
                        "file": {"type": "string", "description": "add: a file inside the project, copied in as the local copy."},
                        "slot": {"type": "string", "description": "embed: the data-asset slot a placeholder carries; omit to replace the address."},
                        "label": {"type": "string", "description": "placeholder: the slot name and the caption, e.g. \"hero\"."},
                        "width": {"type": "integer", "description": "placeholder: the slot's width in pixels; default 1200."},
                        "height": {"type": "integer", "description": "placeholder: the slot's height in pixels; default 800."},
                        "title": {"type": "string"},
                        "page": {"type": "string", "description": "add: the piece the asset illustrates."},
                        "source": {"type": "string", "description": "add: the provider that returned it."},
                        "credit": {"type": "string", "description": "add: who the source credits, as stated."},
                        "license": {"type": "string", "description": "add: the licence name the source states. Required, recorded as stated, never verified."},
                        "license_url": {"type": "string", "description": "add: where the source states the licence."},
                        "name": {"type": "string", "description": "embed: the artboard."},
                        "studio": {"type": "string"},
                        "limit": {"type": "integer", "description": "search: 1-10, default 5."}
                    },
                    "required": ["action"]
                }),
            ),
            Capability::FilesystemWrite,
        ),
        (
            spec(
                "design_types",
                "List the artifact types and the build contract each carries (structure, framing, sizing). Pick one before writing a design.",
                serde_json::json!({"type": "object", "properties": {}}),
            ),
            Capability::FilesystemRead,
        ),
        (
            spec(
                "design_type",
                "Declare what this studio is building. The artifact type decides which gate families judge the work, the frame a deck or a phone screen is measured at, and what the type picker shows. Omit `type` to read the current declaration.",
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "studio": {"type": "string", "description": "Studio folder; omit for the default studio."},
                        "type": {"type": "string", "description": "Artifact type id or label, e.g. website, dashboard, slides, mobile-app."}
                    }
                }),
            ),
            Capability::FilesystemWrite,
        ),
    ]
}

fn arg(args: &serde_json::Value, key: &str) -> Option<String> {
    args.get(key)
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn bad(code: &'static str, message: &str) -> PantheonError {
    to_pantheon_error(crate::DesignError::new(code, message.to_string()))
}

/// The asset a fetch or embed names: an explicit id, or the one its
/// address has.
fn asset_id(args: &serde_json::Value) -> Result<String> {
    if let Some(id) = arg(args, "id") {
        return Ok(id);
    }
    if let Some(url) = arg(args, "url") {
        return Ok(assets_group::id(&url));
    }
    Err(crate::DesignError::new(
        "DESIGN_BAD_ARGS",
        "id or url is required",
    ))
}

/// Run one design tool. `args` is the raw JSON the model sent.
pub fn dispatch(
    opts: &DesignOptions,
    name: &str,
    args: &str,
) -> std::result::Result<String, PantheonError> {
    let value: serde_json::Value = if args.trim().is_empty() {
        serde_json::json!({})
    } else {
        serde_json::from_str(args)
            .map_err(|e| bad("DESIGN_BAD_ARGS", &format!("arguments are not JSON: {e}")))?
    };
    let out = run(opts, name, &value).map_err(to_pantheon_error)?;
    serde_json::to_string_pretty(&out).map_err(|e| {
        bad(
            "DESIGN_BAD_OUTPUT",
            &format!("could not serialize the result: {e}"),
        )
    })
}

fn run(opts: &DesignOptions, name: &str, args: &serde_json::Value) -> Result<serde_json::Value> {
    let studio = arg(args, "studio").unwrap_or_default();
    match name {
        "design_list" => {
            let boards = doc::list(opts.root())?;
            let comments = doc::comments(opts.root())?;
            let open = comments
                .iter()
                .filter(|c| c.status == doc::CommentStatus::Open)
                .count();
            let studios = opts.store()?.studios(&opts.root_id())?;
            Ok(serde_json::json!({
                "folder": doc::DIR,
                "artboards": boards,
                "openComments": open,
                "studios": studios,
            }))
        }
        "design_read" => {
            let artboard = arg(args, "name")
                .ok_or_else(|| crate::DesignError::new("DESIGN_BAD_ARGS", "name is required"))?;
            let html = doc::read(opts.root(), &studio, &artboard)?;
            Ok(serde_json::json!({
                "studio": studio,
                "name": doc::artboard_name(&artboard)?,
                "width": doc::width_of(&html),
                "slides": doc::slide_count(&html),
                "html": html,
            }))
        }
        "design_write" => {
            let artboard = arg(args, "name")
                .ok_or_else(|| crate::DesignError::new("DESIGN_BAD_ARGS", "name is required"))?;
            let html = args
                .get("html")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| crate::DesignError::new("DESIGN_BAD_ARGS", "html is required"))?;
            let note = arg(args, "note").unwrap_or_default();
            let saved = doc::write(opts.root(), &studio, &artboard, html)?;
            let store = opts.store()?;
            let studio_id = store.upsert_studio(&opts.root_id(), &saved.studio, "", "")?;
            let v = store.push_version(
                studio_id,
                &saved.name,
                "write",
                &note,
                html,
                opts.max_versions,
            )?;
            Ok(serde_json::json!({"saved": saved, "version": v}))
        }
        "design_comments" => {
            let want = arg(args, "status").unwrap_or_else(|| "open".to_string());
            let all = doc::comments(opts.root())?;
            let comments: Vec<doc::Comment> = all
                .into_iter()
                .filter(|c| match want.as_str() {
                    "all" => true,
                    "resolved" => c.status == doc::CommentStatus::Resolved,
                    _ => c.status == doc::CommentStatus::Open,
                })
                .filter(|c| studio.is_empty() || c.studio == studio)
                .collect();
            Ok(serde_json::json!({"comments": comments}))
        }
        "design_resolve" => {
            let id = arg(args, "id")
                .ok_or_else(|| crate::DesignError::new("DESIGN_BAD_ARGS", "id is required"))?;
            let resolved = doc::resolve_comment(opts.root(), &id, arg(args, "note"))?;
            Ok(serde_json::json!({"resolved": resolved}))
        }
        "design_versions" => {
            let artboard = arg(args, "name")
                .ok_or_else(|| crate::DesignError::new("DESIGN_BAD_ARGS", "name is required"))?;
            let limit = args
                .get("limit")
                .and_then(serde_json::Value::as_i64)
                .unwrap_or(20);
            let store = opts.store()?;
            let file = doc::artboard_name(&artboard)?;
            let studio_row = store.upsert_studio(&opts.root_id(), &studio, "", "")?;
            Ok(serde_json::json!({
                "studio": studio,
                "name": file,
                "versions": store.versions(studio_row, &file, limit)?,
            }))
        }
        "design_asset" => {
            let action = arg(args, "action")
                .ok_or_else(|| crate::DesignError::new("DESIGN_BAD_ARGS", "action is required"))?;
            let store = opts.store()?;
            let studio_row = store.upsert_studio(&opts.root_id(), &studio, "", "")?;
            match action.as_str() {
                "search" => {
                    let query = arg(args, "query").ok_or_else(|| {
                        crate::DesignError::new("DESIGN_BAD_ARGS", "query is required")
                    })?;
                    let limit = args
                        .get("limit")
                        .and_then(serde_json::Value::as_u64)
                        .map(|n| n.clamp(1, assets_group::MAX_RESULTS as u64) as usize)
                        .unwrap_or(assets_group::DEFAULT_RESULTS);
                    let candidates = opts.sourcing.search(&query, limit)?;
                    Ok(serde_json::json!({
                        "query": query,
                        "candidates": candidates,
                        "recorded": false,
                        "note": "a hit is discoverable, not a choice: nothing was recorded and no licence was read; open the page and pass the image's own address to add",
                    }))
                }
                "list" => Ok(serde_json::json!({
                    "assets": store.assets(studio_row)?,
                    "note": "a licence here is what the source stated, as the operator recorded it; Pantheon does not verify it",
                })),
                "placeholder" => {
                    let label = arg(args, "label")
                        .or_else(|| arg(args, "title"))
                        .unwrap_or_else(|| "image".to_string());
                    let width = args
                        .get("width")
                        .and_then(serde_json::Value::as_u64)
                        .unwrap_or(1200);
                    let height = args
                        .get("height")
                        .and_then(serde_json::Value::as_u64)
                        .unwrap_or(800);
                    if !(1..=8192).contains(&width) || !(1..=8192).contains(&height) {
                        return Err(crate::DesignError::new(
                            "DESIGN_BAD_ARGS",
                            "placeholder width and height must be between 1 and 8192",
                        ));
                    }
                    Ok(serde_json::json!({
                        "html": assets_group::placeholder(&label, width as u32, height as u32),
                        "slot": assets_group::SLOT,
                        "note": "paste it where the picture goes, then design_write; it renders with no image and no network",
                    }))
                }
                "preview" => {
                    let id = asset_id(args)?;
                    let preview = assets_group::preview(&store, opts.root(), studio_row, &id)?;
                    Ok(serde_json::json!({"preview": preview}))
                }
                "add" => {
                    let url = arg(args, "url").ok_or_else(|| {
                        crate::DesignError::new("DESIGN_BAD_ARGS", "url is required")
                    })?;
                    let license = arg(args, "license").ok_or_else(|| {
                        crate::DesignError::new(
                            "DESIGN_ASSET_NO_LICENSE",
                            format!("{url} was given no licence"),
                        )
                        .with_remediation(
                            "pass what the source states (license, and license_url when it has \
                             one); Pantheon records the claim and never verifies it",
                        )
                    })?;
                    let title = arg(args, "title").unwrap_or_default();
                    let page = arg(args, "page").unwrap_or_default();
                    let query = arg(args, "query").unwrap_or_default();
                    let source = arg(args, "source").unwrap_or_default();
                    let credit = arg(args, "credit").unwrap_or_default();
                    let license_url = arg(args, "license_url").unwrap_or_default();
                    let local = arg(args, "file");
                    let request = assets_group::RecordRequest {
                        url: &url,
                        title: &title,
                        page: &page,
                        query: &query,
                        source: &source,
                        credit: &credit,
                        license: assets_group::License {
                            name: license,
                            url: license_url,
                        },
                        local: local.as_deref(),
                    };
                    let asset = assets_group::record(&store, opts.root(), studio_row, &request)?;
                    Ok(serde_json::json!({"asset": asset}))
                }
                "fetch" => {
                    let id = asset_id(args)?;
                    let asset = assets_group::download(
                        &store,
                        opts.root(),
                        opts.sourcing.as_ref(),
                        studio_row,
                        &id,
                    )?;
                    Ok(serde_json::json!({"asset": asset}))
                }
                "embed" => {
                    let artboard = arg(args, "name").ok_or_else(|| {
                        crate::DesignError::new("DESIGN_BAD_ARGS", "name is required")
                    })?;
                    let id = asset_id(args)?;
                    let embedded = assets_group::embed(
                        &store,
                        opts.root(),
                        &assets_group::EmbedRequest {
                            studio_id: studio_row,
                            studio: &studio,
                            artboard: &artboard,
                            asset_id: &id,
                            slot: arg(args, "slot").as_deref(),
                            max_versions: opts.max_versions,
                        },
                    )?;
                    Ok(serde_json::json!({"embedded": embedded}))
                }
                other => Err(crate::DesignError::new(
                    "DESIGN_BAD_ARGS",
                    format!("unknown action {other}: use search, add, placeholder, preview, fetch, embed or list"),
                )),
            }
        }
        "design_restore" => {
            let artboard = arg(args, "name")
                .ok_or_else(|| crate::DesignError::new("DESIGN_BAD_ARGS", "name is required"))?;
            let v = args
                .get("v")
                .and_then(serde_json::Value::as_i64)
                .ok_or_else(|| crate::DesignError::new("DESIGN_BAD_ARGS", "v is required"))?;
            let file = doc::artboard_name(&artboard)?;
            let store = opts.store()?;
            let studio_row = store.upsert_studio(&opts.root_id(), &studio, "", "")?;
            let html = store.version_html(studio_row, &file, v)?;
            let saved = doc::write(opts.root(), &studio, &file, &html)?;
            let new_v = store.push_version(
                studio_row,
                &saved.name,
                "restore",
                &format!("restored v{v}"),
                &html,
                opts.max_versions,
            )?;
            Ok(serde_json::json!({"saved": saved, "version": new_v}))
        }
        "design_gate" => {
            let artboard = arg(args, "name")
                .ok_or_else(|| crate::DesignError::new("DESIGN_BAD_ARGS", "name is required"))?;
            let file = doc::artboard_name(&artboard)?;
            let html = doc::read(opts.root(), &studio, &file)?;
            let store = opts.store()?;
            let studio_row = store.upsert_studio(
                &opts.root_id(),
                &studio,
                arg(args, "type").as_deref().unwrap_or(""),
                "",
            )?;
            let system = DesignSystem::bound(opts.root());
            let declared = arg(args, "type")
                .or_else(|| {
                    store
                        .studio(&opts.root_id(), &studio)
                        .ok()
                        .flatten()
                        .map(|row| row.artifact_type)
                })
                .unwrap_or_default();
            let artifact_type = types_group::by_id(&declared);
            let profile = artifact_type.map_or_else(|| "all".to_string(), |t| t.id.to_string());
            let deliberate = deliberate_rules(opts, args);
            // The copy a browser is given: the artboard with the render policy
            // declared, staged under a name of its own so a concurrent run on
            // the same document cannot delete it mid-render.
            let render_file = render::stage(&html)?;
            let widths = render::widths_for(&profile, doc::width_of(&html));
            let rendered = opts.renderer.render(&RenderRequest {
                file: render_file.clone(),
                widths,
                profile: profile.clone(),
                dark: false,
            });
            // That copy exists only so the renderer can open a document: the
            // artboard itself is the one in the checkout. Remove it before any
            // error can return, so a gate run leaves nothing behind.
            let _ = std::fs::remove_file(&render_file);
            let rendered = rendered?;
            let report = gate::audit(&gate::AuditRequest {
                html: &html,
                artifact_type,
                system: system.as_ref(),
                deliberate: &deliberate,
                render: Some(&rendered),
            });
            let repairs = gate::repair(&html, system.as_ref());
            store.record_gate(studio_row, &file, 0, &report)?;
            Ok(serde_json::json!({
                "name": file,
                "profile": report.profile,
                "verdict": report.verdict,
                "findings": report.findings,
                "waived": report.waived,
                "repairs": repairs.repairs,
                "repaired": repairs.html,
                "rendered": rendered,
                "system": system.map(|s| s.name),
            }))
        }
        "design_critique" => {
            let artboard = arg(args, "name")
                .ok_or_else(|| crate::DesignError::new("DESIGN_BAD_ARGS", "name is required"))?;
            let file = doc::artboard_name(&artboard)?;
            let html = doc::read(opts.root(), &studio, &file)?;
            let store = opts.store()?;
            let studio_row = store.upsert_studio(&opts.root_id(), &studio, "", "")?;
            let gate_summary = store
                .last_gate(studio_row, &file)?
                .map(|gate| {
                    gate.findings
                        .as_array()
                        .map(|list| {
                            list.iter()
                                .filter_map(|f| f.get("message").and_then(|m| m.as_str()))
                                .collect::<Vec<_>>()
                                .join("; ")
                        })
                        .unwrap_or_default()
                })
                .unwrap_or_default();
            let critic = opts
                .critic
                .clone()
                .unwrap_or_else(|| Arc::new(NoCritic::default()));
            let mut critique = critic.critique(&CritiqueRequest {
                brief: arg(args, "brief").unwrap_or_default(),
                html,
                gate_summary,
                screenshot: None,
            })?;
            if critique.model.is_empty() {
                critique.model = "aux critic".to_string();
            }
            Ok(serde_json::json!({"critique": critique}))
        }
        "design_knobs" => {
            let artboard = arg(args, "name")
                .ok_or_else(|| crate::DesignError::new("DESIGN_BAD_ARGS", "name is required"))?;
            let file = doc::artboard_name(&artboard)?;
            let html = doc::read(opts.root(), &studio, &file)?;
            let knobs = doc::read_knobs(&html);
            let store = opts.store()?;
            let studio_row = store.upsert_studio(&opts.root_id(), &studio, "", "")?;
            let mut saved = store.knob_values(studio_row, &file)?;
            if let Some(values) = args.get("values").and_then(serde_json::Value::as_object) {
                let incoming: BTreeMap<String, String> = values
                    .iter()
                    .filter_map(|(key, value)| value.as_str().map(|v| (key.clone(), v.to_string())))
                    .collect();
                saved.extend(incoming);
                store.set_knob_values(studio_row, &file, &saved)?;
            }
            let css = doc::knob_css(&knobs.knobs, &saved);
            Ok(serde_json::json!({
                "name": file,
                "source": knobs.source,
                "dropped": knobs.dropped,
                "knobs": knobs.knobs,
                "values": saved,
                "css": css,
                "audit": doc::audit_knobs(&html),
            }))
        }
        "design_system" => {
            let action = arg(args, "action").unwrap_or_else(|| "list".to_string());
            match action.as_str() {
                "list" => {
                    let bound = DesignSystem::bound(opts.root());
                    let mut library = DesignSystem::library(&opts.data_dir);
                    let builtins = DesignSystem::builtins();
                    Ok(serde_json::json!({
                        "bound": bound.map(|s| s.name),
                        "builtin": builtins.iter().map(|s| s.name.clone()).collect::<Vec<_>>(),
                        "library": library.drain(..).map(|s| s.name).collect::<Vec<_>>(),
                    }))
                }
                "show" => {
                    let bound = DesignSystem::bound(opts.root()).ok_or_else(|| {
                        crate::DesignError::new("DESIGN_NO_SYSTEM", "no design system is bound")
                    })?;
                    Ok(serde_json::json!({
                        "name": bound.name,
                        "roles": bound.roles,
                        "rules": bound.rules,
                        "contrast": bound.contrast_findings(),
                        "adjustments": bound.adjustments,
                        "design_md": bound.to_design_md(),
                    }))
                }
                "bind" => {
                    let wanted = arg(args, "name").ok_or_else(|| {
                        crate::DesignError::new("DESIGN_BAD_ARGS", "name is required")
                    })?;
                    let system = DesignSystem::builtins()
                        .into_iter()
                        .chain(DesignSystem::library(&opts.data_dir))
                        .find(|system| system.name.eq_ignore_ascii_case(&wanted))
                        .ok_or_else(|| {
                            crate::DesignError::new(
                                "DESIGN_NO_SYSTEM",
                                format!("no design system named {wanted}"),
                            )
                            .with_remediation("run design_system list")
                        })?;
                    let name = system.name.clone();
                    let dir = bind_system(opts, &studio, &system)?;
                    system.save_to_library(&opts.data_dir)?;
                    Ok(serde_json::json!({
                        "bound": name,
                        "folder": dir.display().to_string(),
                        "contrast": system.contrast_findings(),
                        "adjustments": system.adjustments,
                    }))
                }
                // An import reads text the crate did not write: pasted CSS, a
                // file the project holds, or a stylesheet over the network
                // when the host wired a source (and the operator granted it).
                "import" => {
                    let (text, kind, source) = import_text(opts, args)?;
                    let name = arg(args, "name").unwrap_or_else(|| suggest_system_name(&source));
                    let (system, report) = DesignSystem::import(&name, &text, kind, &source)?;
                    let library = system.save_to_library(&opts.data_dir)?;
                    let bind = args
                        .get("bind")
                        .and_then(serde_json::Value::as_bool)
                        .unwrap_or(true);
                    let folder = if bind {
                        Some(bind_system(opts, &studio, &system)?)
                    } else {
                        None
                    };
                    Ok(serde_json::json!({
                        "name": system.name,
                        "kind": system.kind.as_str(),
                        "source": system.source,
                        "library": library.display().to_string(),
                        "bound": folder.is_some(),
                        "folder": folder.map(|dir| dir.display().to_string()),
                        "roles": system.roles,
                        "contrast": system.contrast_findings(),
                        "adjustments": system.adjustments,
                        "report": report,
                    }))
                }
                other => Err(crate::DesignError::new(
                    "DESIGN_BAD_ARGS",
                    format!("unknown action {other}: use list, show, bind or import"),
                )),
            }
        }
        "design_export" => {
            let format_value = arg(args, "format")
                .ok_or_else(|| crate::DesignError::new("DESIGN_BAD_ARGS", "format is required"))?;
            let format = ExportFormat::parse(&format_value).ok_or_else(|| {
                crate::DesignError::new("DESIGN_BAD_ARGS", format!("unknown format {format_value}"))
                    .with_remediation("use html, zip, design.md, handoff, pdf or pptx")
            })?;
            let store = opts.store()?;
            let studio_row = store.upsert_studio(&opts.root_id(), &studio, "", "")?;
            let boards = doc::list(opts.root())?;
            let chosen: Vec<doc::Artboard> = match arg(args, "name") {
                Some(name) => {
                    let file = doc::artboard_name(&name)?;
                    boards
                        .into_iter()
                        .filter(|board| board.studio == studio && board.name == file)
                        .collect()
                }
                None => boards
                    .into_iter()
                    .filter(|board| board.studio == studio)
                    .collect(),
            };
            let mut docs = Vec::new();
            for board in &chosen {
                docs.push(ArtboardDoc {
                    studio: board.studio.clone(),
                    name: board.name.clone(),
                    html: doc::read(opts.root(), &board.studio, &board.name)?,
                    props: BTreeMap::new(),
                    knobs: store.knob_values(studio_row, &board.name)?,
                });
            }
            let title = arg(args, "title").unwrap_or_else(|| {
                if studio.is_empty() {
                    "design".to_string()
                } else {
                    studio.clone()
                }
            });
            // PDF and PPTX are the picture of the page, so they need the
            // renderer to have taken one. A host that only measured says so
            // through the export's own refusal.
            let mut pages = Vec::new();
            if format.needs_render() {
                let profile = types_group::by_id(&studio_type(&store, opts, &studio)?)
                    .map_or_else(String::new, |t| t.id.to_string());
                for entry in &docs {
                    let standalone = export::standalone(entry);
                    let file = render::stage(&standalone)?;
                    let captured = opts.renderer.capture(&CaptureRequest {
                        file: file.clone(),
                        width: doc::width_of(&standalone),
                        height: 0,
                        profile: profile.clone(),
                    });
                    let _ = std::fs::remove_file(&file);
                    pages.push(captured?);
                }
            }
            let outcome = export::export_with_pages(
                opts.root(),
                format,
                &title,
                &docs,
                DesignSystem::bound(opts.root()).as_ref(),
                &pages,
            )?;
            Ok(serde_json::json!({"export": outcome}))
        }
        "design_types" => Ok(serde_json::json!({
            "types": types_group::ARTIFACT_TYPES,
        })),
        // The studio's own declaration of what it builds. Reading it back is
        // free; writing it is the one thing that makes `design_gate` judge a
        // deck as a deck rather than as a website.
        "design_type" => {
            let store = opts.store()?;
            match arg(args, "type") {
                Some(wanted) => {
                    let found = types_group::resolve(&wanted).ok_or_else(|| {
                        crate::DesignError::new(
                            "DESIGN_BAD_ARGS",
                            format!("{wanted} is not an artifact type"),
                        )
                        .with_remediation("run design_types for the ids")
                    })?;
                    store.upsert_studio(&opts.root_id(), &studio, found.id, "")?;
                    Ok(serde_json::json!({
                        "studio": studio,
                        "type": found.id,
                        "label": found.label,
                        "contract": found.contract,
                    }))
                }
                None => {
                    let current = studio_type(&store, opts, &studio)?;
                    Ok(serde_json::json!({
                        "studio": studio,
                        "type": current,
                        "types": types_group::ARTIFACT_TYPES,
                    }))
                }
            }
        }
        other => Err(crate::DesignError::new(
            "DESIGN_UNKNOWN_TOOL",
            format!("{other} is not a design tool"),
        )),
    }
}

/// The artifact type a studio declared, or an empty string when it declared
/// none. An undeclared type is judged on every family, never guessed.
fn studio_type(store: &DesignStore, opts: &DesignOptions, studio: &str) -> Result<String> {
    Ok(store
        .studio(&opts.root_id(), studio)?
        .map(|row| row.artifact_type)
        .unwrap_or_default())
}

fn deliberate_rules(opts: &DesignOptions, args: &serde_json::Value) -> Vec<String> {
    let mut out = opts.deliberate.clone();
    if let Some(list) = args.get("deliberate").and_then(serde_json::Value::as_array) {
        for rule in list.iter().filter_map(serde_json::Value::as_str) {
            if !out.iter().any(|existing| existing == rule) {
                out.push(rule.to_string());
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Temp(PathBuf);
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn options() -> (Temp, Temp, DesignOptions) {
        let root = std::env::temp_dir().join(format!(
            "pantheon-design-tools-root-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let data = std::env::temp_dir().join(format!(
            "pantheon-design-tools-data-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        for dir in [&root, &data] {
            let _ = std::fs::remove_dir_all(dir);
            std::fs::create_dir_all(dir).unwrap();
        }
        let root = root.canonicalize().unwrap();
        let data = data.canonicalize().unwrap();
        let opts = DesignOptions::new(root.clone(), data.clone());
        (Temp(root), Temp(data), opts)
    }

    fn page() -> String {
        "<!doctype html><html lang=\"en\"><head><meta name=\"viewport\" content=\"width=device-width\">\
<title>Clinic</title><style>:root{--ground:#faf9f6;--ink:#16150f}h1{color:var(--ink)}</style>\
</head><body><h1>A clinic in Leeds</h1><p>Book a nurse visit.</p></body></html>"
            .to_string()
    }

    #[test]
    fn writing_reading_and_listing_round_trip() {
        let (_root, _data, opts) = options();
        let saved = dispatch(
            &opts,
            "design_write",
            &serde_json::json!({"name": "home", "html": page()}).to_string(),
        )
        .unwrap();
        assert!(saved.contains("\"version\": 1"), "{saved}");
        let read = dispatch(
            &opts,
            "design_read",
            &serde_json::json!({"name": "home.html"}).to_string(),
        )
        .unwrap();
        assert!(read.contains("A clinic in Leeds"));
        let listed = dispatch(&opts, "design_list", "{}").unwrap();
        assert!(listed.contains("home.html"), "{listed}");
        // A second write is version 2, and the history is readable.
        dispatch(
            &opts,
            "design_write",
            &serde_json::json!({"name": "home", "html": page()}).to_string(),
        )
        .unwrap();
        let versions = dispatch(
            &opts,
            "design_versions",
            &serde_json::json!({"name": "home"}).to_string(),
        )
        .unwrap();
        assert!(versions.contains("\"v\": 2"), "{versions}");
    }

    #[test]
    fn a_gate_run_reports_and_records_without_a_renderer() {
        let (_root, _data, opts) = options();
        dispatch(
            &opts,
            "design_write",
            &serde_json::json!({"name": "home", "html": page()}).to_string(),
        )
        .unwrap();
        let out = dispatch(
            &opts,
            "design_gate",
            &serde_json::json!({"name": "home"}).to_string(),
        )
        .unwrap();
        assert!(out.contains("render-unverified"), "{out}");
        assert!(out.contains("\"verdict\""), "{out}");
    }

    #[test]
    fn an_asset_is_recorded_by_its_address_and_the_licence_it_states() {
        let (_root, _data, opts) = options();
        // No sourcing wired: the search names the gap, never an empty
        // list that would read as "nothing matched".
        let gap = dispatch(
            &opts,
            "design_asset",
            &serde_json::json!({"action": "search", "query": "rooftop solar"}).to_string(),
        )
        .unwrap_err();
        assert_eq!(gap.code, "DESIGN_NO_SOURCING");
        // An address with no licence is refused: nothing is recorded that
        // would let an embed look licensed when nobody said so.
        let refused = dispatch(
            &opts,
            "design_asset",
            &serde_json::json!({"action": "add", "url": "https://example.com/x.jpg"}).to_string(),
        )
        .unwrap_err();
        assert_eq!(refused.code, "DESIGN_ASSET_NO_LICENSE");
        let added = dispatch(
            &opts,
            "design_asset",
            &serde_json::json!({
                "action": "add",
                "url": "https://example.com/x.jpg",
                "credit": "A. Photographer",
                "license": "Unsplash License",
                "license_url": "https://unsplash.com/license"
            })
            .to_string(),
        )
        .unwrap();
        assert!(added.contains("\"licensed\""), "{added}");
        let listed = dispatch(
            &opts,
            "design_asset",
            &serde_json::json!({"action": "list"}).to_string(),
        )
        .unwrap();
        assert!(listed.contains("https://example.com/x.jpg"), "{listed}");
        // What was recorded is what the source said, and the list says so:
        // a licence here is never a verification.
        assert!(listed.contains("does not verify"), "{listed}");
    }

    #[test]
    fn every_tool_has_a_schema_and_an_existing_capability() {
        let tools = tools();
        assert!(tools.len() >= 12);
        let names: Vec<String> = tools.iter().map(|(s, _)| s.name.clone()).collect();
        for expected in [
            "design_list",
            "design_read",
            "design_write",
            "design_gate",
            "design_critique",
            "design_system",
            "design_export",
            "design_asset",
        ] {
            assert!(names.contains(&expected.to_string()), "{names:?}");
        }
        for (schema, capability) in &tools {
            assert!(schema.description.len() > 20, "{}", schema.name);
            assert!(matches!(
                capability,
                Capability::FilesystemRead | Capability::FilesystemWrite
            ));
        }
    }

    #[test]
    fn an_unknown_tool_is_named_not_ignored() {
        let (_root, _data, opts) = options();
        let err = dispatch(&opts, "design_nope", "{}").unwrap_err();
        assert_eq!(err.code, "DESIGN_UNKNOWN_TOOL");
    }
}

/* ---- design-system import ---- */

/// The stylesheet text an import reads, what sort of source it is, and how
/// the record should name it.
fn import_text(
    opts: &DesignOptions,
    args: &serde_json::Value,
) -> Result<(String, SystemKind, String)> {
    if let Some(css) = arg(args, "css") {
        return Ok((css, SystemKind::Css, "pasted CSS".to_string()));
    }
    if let Some(file) = arg(args, "file") {
        let path = workspace_file(opts.root(), &file)?;
        let text = std::fs::read_to_string(&path)
            .map_err(|e| crate::DesignError::new("DESIGN_IMPORT_FILE", format!("{file}: {e}")))?;
        return Ok((text, SystemKind::Repo, file));
    }
    if let Some(url) = arg(args, "url") {
        let address = url.trim();
        let lower = address.to_ascii_lowercase();
        if !(lower.starts_with("https://") || lower.starts_with("http://")) {
            return Err(crate::DesignError::new(
                "DESIGN_BAD_ARGS",
                format!("{address} is not an http(s) address"),
            )
            .with_remediation("pass the stylesheet's own address, or paste the CSS"));
        }
        // The host owns the network: this asks it, and it answers with the
        // gap when the operator granted no web access.
        let fetched = opts.sourcing.fetch(address, MAX_IMPORT_BYTES as u64)?;
        let content_type = fetched.content_type.to_ascii_lowercase();
        if !content_type.is_empty()
            && !content_type.starts_with("text/")
            && !content_type.contains("css")
        {
            return Err(crate::DesignError::new(
                "DESIGN_IMPORT_TYPE",
                format!("{address} answered {content_type}, not a stylesheet"),
            )
            .with_remediation("import the address of a .css file, or paste the CSS"));
        }
        return Ok((
            String::from_utf8_lossy(&fetched.bytes).to_string(),
            SystemKind::Site,
            address.to_string(),
        ));
    }
    Err(crate::DesignError::new(
        "DESIGN_BAD_ARGS",
        "css, file or url is required to import a design system",
    )
    .with_remediation(
        "pass the CSS text, a .css file inside the project, or an http(s) stylesheet address",
    ))
}

/// A stylesheet the project holds. It must resolve inside the checkout, so a
/// link that points elsewhere is refused rather than read.
fn workspace_file(root: &std::path::Path, file: &str) -> Result<std::path::PathBuf> {
    let root = root.canonicalize().map_err(|e| {
        crate::DesignError::new(
            "DESIGN_NO_CHECKOUT",
            format!("the project folder is unavailable: {e}"),
        )
    })?;
    let candidate = root.join(file.trim().trim_start_matches('/'));
    let canonical = candidate.canonicalize().map_err(|e| {
        crate::DesignError::new("DESIGN_IMPORT_FILE", format!("{file}: {e}"))
            .with_remediation("pass a stylesheet the project holds")
    })?;
    if !canonical.starts_with(&root) || !canonical.is_file() {
        return Err(crate::DesignError::new(
            "DESIGN_IMPORT_FILE",
            format!("{file} is not a file inside the project"),
        )
        .with_remediation("import a stylesheet the project holds"));
    }
    let stylesheet = canonical
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| {
            let ext = ext.to_ascii_lowercase();
            ext == "css" || ext == "txt"
        })
        .unwrap_or(false);
    if !stylesheet {
        return Err(crate::DesignError::new(
            "DESIGN_IMPORT_FILE",
            format!("{file} is not a .css or .txt file"),
        )
        .with_remediation("import the stylesheet, not another file"));
    }
    Ok(canonical)
}

/// A name for a system nobody named: an address's host, or a file's own name.
fn suggest_system_name(source: &str) -> String {
    let source = source.trim();
    let stem = if let Some((_, rest)) = source.split_once("://") {
        rest.split('/').next().unwrap_or(rest)
    } else if source.eq_ignore_ascii_case("pasted CSS") {
        ""
    } else {
        source.rsplit('/').next().unwrap_or(source)
    };
    let stem = stem.trim_end_matches(".css").trim();
    let cleaned: String = stem
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '.' || c == '_' {
                c
            } else {
                ' '
            }
        })
        .take(64)
        .collect();
    let cleaned = cleaned.trim();
    if cleaned.is_empty() {
        "Imported system".to_string()
    } else {
        cleaned.to_string()
    }
}

/// Bind one system to the studio: the copy in the checkout and the studio's
/// own row, which is what `design_system show` and the System panel read.
fn bind_system(
    opts: &DesignOptions,
    studio: &str,
    system: &DesignSystem,
) -> Result<std::path::PathBuf> {
    let dir = system.bind(opts.root())?;
    let store = opts.store()?;
    let studio_row = store.upsert_studio(&opts.root_id(), studio, "", "")?;
    store.bind_system(studio_row, &system.name)?;
    Ok(dir)
}

#[cfg(test)]
mod import_tests {
    use super::*;

    fn temp(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "pantheon-design-import-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.canonicalize().unwrap()
    }

    /// The dispatcher reports the host's error type, so a refused import is
    /// read the same way every other tool call reads one.
    fn call(
        opts: &DesignOptions,
        args: serde_json::Value,
    ) -> std::result::Result<serde_json::Value, PantheonError> {
        let text = dispatch(opts, "design_system", &args.to_string())?;
        Ok(serde_json::from_str(&text).expect("a design_system answer is JSON"))
    }

    #[test]
    fn a_pasted_stylesheet_becomes_the_bound_system_and_a_library_entry() {
        let root = temp("pasted-root");
        let data = temp("pasted-data");
        let opts = DesignOptions::new(root.clone(), data.clone());
        let out = call(
            &opts,
            serde_json::json!({
                "action": "import",
                "name": "Acme",
                "css": ":root { --bg: #f7f6f3; --ink: #141414; --accent: #b3341f; --radius: 8px; }",
            }),
        )
        .unwrap();
        assert_eq!(out["name"], "Acme");
        assert_eq!(out["kind"], "css");
        assert_eq!(out["bound"], true);
        assert_eq!(out["report"]["tokens"], serde_json::json!(3));
        assert_eq!(out["report"]["ignored"], serde_json::json!(1));
        assert!(root.join(".pantheon/design/system/DESIGN.md").is_file());
        assert!(data.join("design-systems/Acme/DESIGN.md").is_file());
        // Everything that reads a system reads the one it just bound.
        let shown = dispatch(&opts, "design_system", "{\"action\":\"show\"}").unwrap();
        assert!(shown.contains("Acme"), "{shown}");
        let listed = dispatch(&opts, "design_system", "{\"action\":\"list\"}").unwrap();
        assert!(listed.contains("Acme"), "{listed}");
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn a_file_import_reads_only_inside_the_project() {
        let root = temp("file-root");
        let data = temp("file-data");
        std::fs::write(
            root.join("brand.css"),
            ":root { --ground: #ffffff; --text: #111111; }",
        )
        .unwrap();
        let opts = DesignOptions::new(root.clone(), data.clone());
        let out = call(
            &opts,
            serde_json::json!({"action": "import", "file": "brand.css", "bind": false}),
        )
        .unwrap();
        assert_eq!(out["kind"], "repo");
        assert_eq!(out["name"], "brand");
        assert_eq!(out["bound"], false);
        // It is in the library even when it is not bound.
        assert!(data.join("design-systems/brand/DESIGN.md").is_file());
        let refused = call(
            &opts,
            serde_json::json!({"action": "import", "file": "../outside.css"}),
        )
        .unwrap_err();
        assert_eq!(refused.code, "DESIGN_IMPORT_FILE");
        let refused = call(
            &opts,
            serde_json::json!({"action": "import", "file": "brand.css.bak"}),
        )
        .unwrap_err();
        assert_eq!(refused.code, "DESIGN_IMPORT_FILE");
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn a_url_import_without_a_source_names_the_gap() {
        let root = temp("url-root");
        let data = temp("url-data");
        let opts = DesignOptions::new(root.clone(), data.clone());
        let err = call(
            &opts,
            serde_json::json!({"action": "import", "url": "https://example.com/tokens.css"}),
        )
        .unwrap_err();
        assert_eq!(err.code, "DESIGN_NO_SOURCING");
        assert!(err.cause.to_lowercase().contains("web"), "{}", err.cause);
        // An address that is not http(s) is refused before any host is asked.
        let err = call(
            &opts,
            serde_json::json!({"action": "import", "url": "file:///etc/tokens.css"}),
        )
        .unwrap_err();
        assert_eq!(err.code, "DESIGN_BAD_ARGS");
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&data);
    }
}
