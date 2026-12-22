//! artboards are HTML files in the checkout, under `.pantheon/design/`, so
//! turn changes, diffs, review and worktree merges cover them like any other
//! file. comments live beside them in `comments.json`. a studio is a
//! subfolder of that directory; flat artboards are the default studio, which
//! is why an existing canvas keeps working.
//!
//! versions, gate reports and design systems are bookkeeping and live in the
//! store, not here: the document is the file, the history is the database.

use crate::{colour_group, DesignError, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

pub const DIR: &str = ".pantheon/design";
/// an artboard read (the user may have written it with their own editor).
const MAX_ARTBOARD: u64 = 512 * 1024;
/// an artboard written through a tool; the MCP body limit is 160 KiB.
const MAX_WRITE: usize = 128 * 1024;
const MAX_ARTBOARDS: usize = 100;
const MAX_COMMENTS_FILE: u64 = 512 * 1024;
const MAX_COMMENTS: usize = 500;
const MAX_TEXT: usize = 4000;
const MAX_SELECTOR: usize = 1024;
pub const DEFAULT_WIDTH: u32 = 1280;
pub const MAX_HEIGHT: u32 = 6000;
pub const MAX_KNOBS: usize = 8;

/// Temp-file suffix, so two writes in the same process cannot collide.
static TEMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Artboard {
    /// empty for the default studio (a flat file in the design folder).
    pub studio: String,
    pub name: String,
    pub path: String,
    pub size: u64,
    pub modified: u64,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
pub struct Bbox {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum CommentStatus {
    Open,
    Resolved,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Comment {
    pub id: String,
    pub artboard: String,
    #[serde(default)]
    pub studio: String,
    pub selector: String,
    pub bbox: Bbox,
    pub text: String,
    pub status: CommentStatus,
    pub created_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

fn invalid(code: &'static str, cause: impl Into<String>) -> DesignError {
    DesignError::new(code, cause)
}

/// `name.html`: letters, digits, `.`, `_`, `-`, up to 64 characters, no
/// hidden files and no `..`. one rule for artboards and studios alike.
fn leaf_name(name: &str) -> std::result::Result<String, DesignError> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(invalid("DESIGN_BAD_NAME", "a name is required".to_string()));
    }
    let valid = (1..=64).contains(&trimmed.len())
        && !trimmed.starts_with('.')
        && !trimmed.ends_with('.')
        && !trimmed.contains("..")
        && trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if valid {
        Ok(trimmed.to_string())
    } else {
        Err(invalid(
            "DESIGN_BAD_NAME",
            format!("'{trimmed}' is not a name: letters, digits, '.', '_' and '-' up to 64, no leading or trailing dot"),
        )
        .with_remediation("rename it with letters, digits, '.', '_' or '-'"))
    }
}

/// `home` or `home.html` -> `home.html`.
pub fn artboard_name(name: &str) -> Result<String> {
    let trimmed = name.trim();
    let with_ext = if trimmed.to_ascii_lowercase().ends_with(".html") {
        trimmed.to_string()
    } else {
        format!("{trimmed}.html")
    };
    let stem = with_ext.trim_end_matches(".html");
    let leaf = leaf_name(stem)?;
    Ok(format!("{leaf}.html"))
}

/// A studio folder name: the same rule without the extension. empty means
/// the default studio, which is the design folder itself.
pub fn studio_name(studio: &str) -> Result<String> {
    let trimmed = studio.trim();
    if trimmed.is_empty() || trimmed == "default" {
        return Ok(String::new());
    }
    leaf_name(trimmed)
}

fn is_symlink(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink())
}

/// The design folder, created when asked. every step must be a real folder
/// inside `root`: a link could point anywhere, and this directory is where
/// the studio reads and writes.
pub fn design_dir(root: &Path, create: bool) -> Result<Option<PathBuf>> {
    let root = root.canonicalize().map_err(|e| {
        invalid(
            "DESIGN_NO_CHECKOUT",
            format!("the project folder is unavailable: {e}"),
        )
    })?;
    let mut dir = root.clone();
    for part in DIR.split('/') {
        dir.push(part);
        match std::fs::symlink_metadata(&dir) {
            Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => {
                return Err(invalid(
                    "DESIGN_DIR_ESCAPE",
                    format!("{DIR} must be a folder, not a link"),
                ))
            }
            Ok(_) => {}
            Err(_) if create => std::fs::create_dir_all(&dir).map_err(|e| {
                invalid("DESIGN_DIR_CREATE", format!("could not create {DIR}: {e}"))
            })?,
            Err(_) => return Ok(None),
        }
    }
    let dir = dir
        .canonicalize()
        .map_err(|e| invalid("DESIGN_NO_DIR", format!("{DIR} is unreadable: {e}")))?;
    if !dir.starts_with(&root) {
        return Err(invalid(
            "DESIGN_DIR_ESCAPE",
            format!("{DIR} resolves outside the project folder"),
        ));
    }
    Ok(Some(dir))
}

/// The absolute path of one artboard, with both names validated and the
/// folder (the studio's too, when it is named) created on demand.
pub fn artboard_path(root: &Path, studio: &str, name: &str) -> Result<PathBuf> {
    let file = artboard_name(name)?;
    let studio = studio_name(studio)?;
    let dir = design_dir(root, true)?.ok_or_else(|| {
        invalid(
            "DESIGN_NO_DIR",
            "the design folder is unavailable".to_string(),
        )
    })?;
    if studio.is_empty() {
        return Ok(dir.join(file));
    }
    let studio_dir = dir.join(&studio);
    match std::fs::symlink_metadata(&studio_dir) {
        Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => {
            return Err(invalid(
                "DESIGN_DIR_ESCAPE",
                format!("studio {studio} must be a folder, not a link"),
            ))
        }
        Ok(_) => {}
        Err(_) => std::fs::create_dir(&studio_dir).map_err(|e| {
            invalid(
                "DESIGN_DIR_CREATE",
                format!("could not create studio {studio}: {e}"),
            )
        })?,
    }
    Ok(studio_dir.join(file))
}

fn read_bounded(path: &Path, limit: u64) -> Result<Option<String>> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(invalid("DESIGN_READ", format!("{}: {e}", path.display()))),
    };
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(invalid(
            "DESIGN_NOT_A_FILE",
            format!("{} must be a regular file", path.display()),
        ));
    }
    if meta.len() > limit {
        return Err(invalid(
            "DESIGN_TOO_LARGE",
            format!("{} is larger than {} KiB", path.display(), limit / 1024),
        ));
    }
    let text = std::fs::read_to_string(path).map_err(|e| {
        invalid(
            "DESIGN_READ",
            format!("{} must be UTF-8 text: {e}", path.display()),
        )
    })?;
    if text.len() as u64 > limit {
        return Err(invalid(
            "DESIGN_TOO_LARGE",
            format!("{} grew while reading", path.display()),
        ));
    }
    Ok(Some(text))
}

fn write_atomic(path: &Path, text: &str) -> Result<()> {
    if is_symlink(path) {
        return Err(invalid(
            "DESIGN_NOT_A_FILE",
            format!("{} must be a regular file, not a link", path.display()),
        ));
    }
    let temp = path.with_extension(format!(
        "tmp-{}-{}",
        std::process::id(),
        TEMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    let mut file = opts
        .open(&temp)
        .map_err(|e| invalid("DESIGN_WRITE", format!("{}: {e}", temp.display())))?;
    use std::io::Write;
    if let Err(e) = file.write_all(text.as_bytes()) {
        let _ = std::fs::remove_file(&temp);
        return Err(invalid(
            "DESIGN_WRITE",
            format!("{}: {e}", temp.display()),
        ));
    }
    drop(file);
    std::fs::rename(&temp, path).map_err(|e| {
        let _ = std::fs::remove_file(&temp);
        invalid("DESIGN_WRITE", format!("{}: {e}", path.display()))
    })
}

fn artboards_in(dir: &Path, studio: &str) -> Vec<Artboard> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let Ok(meta) = std::fs::symlink_metadata(entry.path()) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if artboard_name(&name).as_deref() != Ok(name.as_str()) {
            continue;
        }
        let modified = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_millis() as u64);
        let path = if studio.is_empty() {
            format!("{DIR}/{name}")
        } else {
            format!("{DIR}/{studio}/{name}")
        };
        out.push(Artboard {
            studio: studio.to_string(),
            name,
            path,
            size: meta.len(),
            modified,
        });
    }
    out
}

/// Every artboard: flat files are the default studio, one level of studio
/// folders is read too. links and anything that is not a valid name are
/// skipped, never followed.
pub fn list(root: &Path) -> Result<Vec<Artboard>> {
    let Some(dir) = design_dir(root, false)? else {
        return Ok(Vec::new());
    };
    let mut boards = artboards_in(&dir, "");
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for entry in entries.flatten() {
            let Ok(meta) = std::fs::symlink_metadata(entry.path()) else {
                continue;
            };
            if !meta.is_dir() || meta.file_type().is_symlink() {
                continue;
            }
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if studio_name(&name).as_deref() != Ok(name.as_str()) {
                continue;
            }
            boards.extend(artboards_in(&entry.path(), &name));
        }
    }
    boards.sort_by(|a, b| {
        (a.studio.as_str(), a.name.as_str()).cmp(&(b.studio.as_str(), b.name.as_str()))
    });
    boards.truncate(MAX_ARTBOARDS);
    Ok(boards)
}

pub fn read(root: &Path, studio: &str, name: &str) -> Result<String> {
    let path = {
        let file = artboard_name(name)?;
        let studio = studio_name(studio)?;
        let dir = design_dir(root, false)?
            .ok_or_else(|| invalid("DESIGN_NO_DIR", "there are no artboards yet".to_string()))?;
        if studio.is_empty() {
            dir.join(file)
        } else {
            dir.join(studio).join(file)
        }
    };
    read_bounded(&path, MAX_ARTBOARD)?.ok_or_else(|| {
        invalid(
            "DESIGN_NO_ARTBOARD",
            format!("no artboard named {}", path.display()),
        )
        .with_remediation("run design_list for the names that exist")
    })
}

/// Create or replace one artboard. the write is atomic and refuses a link
/// at the target, so a document can never be redirected elsewhere.
pub fn write(root: &Path, studio: &str, name: &str, html: &str) -> Result<Artboard> {
    if html.len() > MAX_WRITE {
        return Err(invalid(
            "DESIGN_TOO_LARGE",
            format!("artboards are limited to {} KiB", MAX_WRITE / 1024),
        ));
    }
    if html.contains('\0') {
        return Err(invalid(
            "DESIGN_NOT_TEXT",
            "artboard HTML must be text".to_string(),
        ));
    }
    let path = artboard_path(root, studio, name)?;
    let existing = list(root)?.len();
    if !path.exists() && existing >= MAX_ARTBOARDS {
        return Err(invalid(
            "DESIGN_TOO_MANY",
            format!("a project holds at most {MAX_ARTBOARDS} artboards"),
        )
        .with_remediation("delete one you no longer need"));
    }
    write_atomic(&path, html)?;
    let studio = studio_name(studio)?;
    let file = artboard_name(name)?;
    list(root)?
        .into_iter()
        .find(|a| a.studio == studio && a.name == file)
        .ok_or_else(|| invalid("DESIGN_WRITE", "the artboard was not saved".to_string()))
}

/// The artboard's canvas width: `<meta name="artboard-width" content="390">`
/// wins, otherwise 1280. clamped so a typo cannot ask for a 40-metre page.
pub fn width_of(html: &str) -> u32 {
    let marker = "artboard-width";
    let Some(pos) = html.find(marker) else {
        return DEFAULT_WIDTH;
    };
    let tail = &html[pos..];
    let Some(content) = tail.find("content=") else {
        return DEFAULT_WIDTH;
    };
    let after = &tail[content + "content=".len()..];
    let digits: String = after
        .trim_start_matches(['"', '\''])
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    digits
        .parse::<u32>()
        .map(|w| w.clamp(200, 4000))
        .unwrap_or(DEFAULT_WIDTH)
}

/// Slides a deck declares. `<section data-slide>` is the marker the export
/// splits on, so the count and the export cannot disagree. The marker is
/// read inside a `<section` start tag only: a stylesheet's own
/// `section[data-slide]` selector is not a slide.
pub fn slide_count(html: &str) -> usize {
    let mut count = 0;
    let mut search = 0;
    while let Some(pos) = html[search..].find("<section") {
        let start = search + pos;
        let Some(close) = html[start..].find('>') else {
            break;
        };
        let tag = &html[start..start + close];
        if tag.contains("data-slide") {
            count += 1;
        }
        search = start + close;
    }
    count
}

/* ---- comments ---- */

fn check(comment: &Comment) -> Result<()> {
    artboard_name(&comment.artboard)?;
    studio_name(&comment.studio)?;
    let finite = [
        comment.bbox.x,
        comment.bbox.y,
        comment.bbox.width,
        comment.bbox.height,
    ]
    .iter()
    .all(|n| n.is_finite());
    let ok = (1..=64).contains(&comment.id.len())
        && comment
            .id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-')
        && !comment.selector.trim().is_empty()
        && comment.selector.len() <= MAX_SELECTOR
        && !comment.text.trim().is_empty()
        && comment.text.len() <= MAX_TEXT
        && comment.note.as_ref().is_none_or(|n| n.len() <= MAX_TEXT)
        && finite;
    if ok {
        Ok(())
    } else {
        Err(invalid(
            "DESIGN_BAD_COMMENT",
            format!(
                "comment {} is not valid",
                comment.id.chars().take(64).collect::<String>()
            ),
        ))
    }
}

pub fn comments(root: &Path) -> Result<Vec<Comment>> {
    let Some(dir) = design_dir(root, false)? else {
        return Ok(Vec::new());
    };
    match read_bounded(&dir.join("comments.json"), MAX_COMMENTS_FILE)? {
        None => Ok(Vec::new()),
        Some(text) => serde_json::from_str(&text).map_err(|e| {
            invalid(
                "DESIGN_BAD_COMMENTS",
                format!("{DIR}/comments.json is not valid JSON: {e}"),
            )
            .with_remediation("delete the file to start the comment list again")
        }),
    }
}

pub fn save_comments(root: &Path, list: &[Comment]) -> Result<()> {
    if list.len() > MAX_COMMENTS {
        return Err(invalid(
            "DESIGN_TOO_MANY_COMMENTS",
            format!("at most {MAX_COMMENTS} comments"),
        ));
    }
    list.iter().try_for_each(check)?;
    let text = serde_json::to_string_pretty(list)
        .map_err(|e| invalid("DESIGN_BAD_COMMENTS", e.to_string()))?
        + "\n";
    if text.len() as u64 > MAX_COMMENTS_FILE {
        return Err(invalid(
            "DESIGN_TOO_MANY_COMMENTS",
            "the comment list is too large".to_string(),
        ));
    }
    let dir = design_dir(root, true)?.ok_or_else(|| {
        invalid(
            "DESIGN_NO_DIR",
            "the design folder is unavailable".to_string(),
        )
    })?;
    write_atomic(&dir.join("comments.json"), &text)
}

/// Marks one comment resolved, keeping any note it already had.
pub fn resolve_comment(root: &Path, id: &str, note: Option<String>) -> Result<Comment> {
    let current = comments(root)?;
    let found = current
        .iter()
        .find(|c| c.id == id)
        .ok_or_else(|| {
            invalid("DESIGN_NO_COMMENT", format!("no comment with id {id}"))
                .with_remediation("run design_comments for the open ids")
        })?
        .clone();
    let resolved = Comment {
        status: CommentStatus::Resolved,
        note: note.or(found.note.clone()),
        ..found
    };
    let next: Vec<Comment> = current
        .iter()
        .map(|c| {
            if c.id == id {
                resolved.clone()
            } else {
                c.clone()
            }
        })
        .collect();
    save_comments(root, &next)?;
    Ok(resolved)
}

/* ---- the JSON blocks a design declares ---- */

fn json_block<'a>(html: &'a str, id: &str) -> Option<&'a str> {
    let quoted = [format!("id=\"{id}\""), format!("id='{id}'")];
    let mut search = 0;
    while let Some(pos) = html[search..].find("<script") {
        let start = search + pos;
        let open_end = start + html[start..].find('>')?;
        let opening = &html[start..open_end];
        if quoted.iter().any(|q| opening.contains(q.as_str())) {
            let body_start = open_end + 1;
            let close = html[body_start..].find("</script")?;
            return Some(&html[body_start..body_start + close]);
        }
        search = open_end + 1;
    }
    None
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum KnobKind {
    Range,
    Color,
    Select,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Knob {
    #[serde(rename = "var")]
    pub name: String,
    pub label: String,
    #[serde(rename = "type")]
    pub kind: KnobKind,
    pub min: f64,
    pub max: f64,
    pub step: f64,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub unit: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
    pub default: String,
}

fn text_of(value: &serde_json::Value, key: &str) -> String {
    match value.get(key) {
        Some(serde_json::Value::String(s)) => s.clone(),
        Some(serde_json::Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

fn number_of(value: &serde_json::Value, key: &str) -> Option<f64> {
    value.get(key).and_then(serde_json::Value::as_f64)
}

/// One declared knob, read by hand: a slider declares a numeric `default`
/// and a colour declares a hex string, so both are accepted, and anything
/// malformed is dropped instead of failing the whole set.
fn knob_from_value(value: &serde_json::Value) -> Option<Knob> {
    let name = text_of(value, "var");
    let kind = match text_of(value, "type").to_ascii_lowercase().as_str() {
        "color" => KnobKind::Color,
        "select" => KnobKind::Select,
        "range" => KnobKind::Range,
        _ => return None,
    };
    let options: Vec<String> = value
        .get("options")
        .and_then(serde_json::Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|o| o.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let declared = text_of(value, "label");
    let label = if declared.is_empty() {
        knob_label(&name)
    } else {
        declared.chars().take(40).collect()
    };
    let raw_default = text_of(value, "default");
    let default = if raw_default.is_empty() {
        if kind == KnobKind::Select {
            options.first().cloned().unwrap_or_default()
        } else {
            String::new()
        }
    } else {
        raw_default
    };
    let knob = Knob {
        name,
        label,
        kind,
        min: number_of(value, "min").unwrap_or(0.0),
        max: number_of(value, "max").unwrap_or(0.0),
        step: number_of(value, "step").unwrap_or(0.0),
        unit: text_of(value, "unit"),
        options,
        default,
    };
    knob.is_valid().then_some(knob)
}

impl Knob {
    fn is_valid(&self) -> bool {
        let name_ok = self.name.starts_with("--")
            && self.name.len() > 2
            && self.name.len() <= 50
            && self.name[2..]
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-');
        if !name_ok {
            return false;
        }
        match self.kind {
            KnobKind::Color => colour_group::parse_hex(&self.default).is_some(),
            KnobKind::Select => {
                (2..=8).contains(&self.options.len())
                    && self
                        .options
                        .iter()
                        .all(|o| !o.contains([';', '{', '}', '<', '>']) && o.len() <= 40)
                    && self.options.contains(&self.default)
            }
            KnobKind::Range => self.max > self.min && self.default.parse::<f64>().is_ok(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct KnobSet {
    pub knobs: Vec<Knob>,
    /// `design` when the document declared them, `derived` when they were
    /// read off `:root`, `none` when there is nothing to tune.
    pub source: &'static str,
    pub dropped: usize,
}

fn knob_schema(knobs: Vec<Knob>, source: &'static str, dropped: usize) -> KnobSet {
    KnobSet {
        knobs,
        source,
        dropped,
    }
}

/// The knobs a design offers: the ones it declared, filtered to those it
/// actually reads with `var()`, else those derived from `:root`.
pub fn read_knobs(html: &str) -> KnobSet {
    let mut declared = Vec::new();
    if let Some(raw) = json_block(html, "dh-knobs") {
        let parsed: std::result::Result<serde_json::Value, _> = serde_json::from_str(raw);
        match parsed {
            Ok(serde_json::Value::Array(items)) => declared = items,
            Ok(serde_json::Value::Object(map)) => {
                if let Some(serde_json::Value::Array(items)) = map.get("knobs") {
                    declared = items.clone();
                }
            }
            Err(_) => {
                return knob_schema(Vec::new(), "none", 0);
            }
            Ok(_) => {}
        }
    }
    if !declared.is_empty() {
        let sheet = css_of(html);
        let mut knobs: Vec<Knob> = Vec::new();
        let mut dropped = 0;
        for item in declared {
            let Some(knob) = knob_from_value(&item) else {
                dropped += 1;
                continue;
            };
            if !uses(&sheet, &knob.name) {
                dropped += 1;
                continue;
            }
            if knobs.len() >= MAX_KNOBS {
                dropped += 1;
                continue;
            }
            knobs.push(knob);
        }
        if !knobs.is_empty() {
            return knob_schema(knobs, "design", dropped);
        }
    }
    let derived = derive_knobs(html);
    if derived.is_empty() {
        knob_schema(Vec::new(), "none", 0)
    } else {
        knob_schema(derived, "derived", 0)
    }
}

/// Every style body plus inline styles, without the declaration block.
fn css_of(html: &str) -> String {
    let mut out = String::new();
    let mut search = 0;
    while let Some(pos) = html[search..].find("<style") {
        let start = search + pos;
        let Some(open_end) = html[start..].find('>') else {
            break;
        };
        let body_start = start + open_end + 1;
        let Some(close) = html[body_start..].find("</style") else {
            break;
        };
        out.push_str(&html[body_start..body_start + close]);
        out.push('\n');
        search = body_start + close;
    }
    out
}

fn uses(css: &str, name: &str) -> bool {
    let needle = format!("var({name}");
    css.contains(&needle)
}

/// Sliders for a design that declared none: its `:root` colours and
/// lengths that something actually reads.
fn derive_knobs(html: &str) -> Vec<Knob> {
    let css = css_of(html);
    let Some(start) = css.find(":root") else {
        return Vec::new();
    };
    let body_start = match css[start..].find('{') {
        Some(i) => start + i + 1,
        None => return Vec::new(),
    };
    let Some(body_end) = css[body_start..].find('}') else {
        return Vec::new();
    };
    let body = &css[body_start..body_start + body_end];
    let mut colours = Vec::new();
    let mut lengths = Vec::new();
    for decl in body.split(';') {
        let Some((name, value)) = decl.split_once(':') else {
            continue;
        };
        let (name, value) = (name.trim(), value.trim());
        if !name.starts_with("--") || name.len() > 50 || !uses(&css, name) {
            continue;
        }
        if name.contains("font")
            || name.contains("shadow")
            || name.contains("ease")
            || name.contains("duration")
            || name.contains("weight")
            || name.contains("line-height")
        {
            continue;
        }
        let label = knob_label(name);
        if let Some(colour) = colour_group::parse_hex(value) {
            colours.push(Knob {
                name: name.to_string(),
                label,
                kind: KnobKind::Color,
                min: 0.0,
                max: 0.0,
                step: 0.0,
                unit: String::new(),
                options: Vec::new(),
                default: colour_group::hex(colour),
            });
            continue;
        }
        let numeric: String = value
            .chars()
            .take_while(|c| c.is_ascii_digit() || *c == '.' || *c == '-')
            .collect();
        let unit = value[numeric.len()..].trim().to_string();
        let Ok(number) = numeric.parse::<f64>() else {
            continue;
        };
        if number <= 0.0 || !matches!(unit.as_str(), "px" | "rem") {
            continue;
        }
        lengths.push(Knob {
            name: name.to_string(),
            label,
            kind: KnobKind::Range,
            min: 0.0,
            max: if unit == "px" {
                (number * 2.5).max(number + 24.0).ceil()
            } else {
                ((number * 2.5).max(number + 1.5) * 100.0).ceil() / 100.0
            },
            step: if unit == "px" { 1.0 } else { 0.05 },
            unit,
            options: Vec::new(),
            default: numeric,
        });
    }
    colours.extend(lengths);
    colours.truncate(MAX_KNOBS);
    colours
}

fn knob_label(name: &str) -> String {
    let raw = name.trim_start_matches("--");
    let named = match raw {
        "bg" | "background" => "Page background",
        "surface" => "Surface",
        "text" => "Text",
        "muted" => "Muted text",
        "accent" | "primary" => "Accent",
        "border" => "Borders",
        "radius" => "Corner radius",
        "gutter" => "Page gutter",
        "gap" => "Gap",
        "space" => "Spacing",
        "max-width" | "container" => "Content width",
        "measure" => "Line length",
        _ => "",
    };
    if !named.is_empty() {
        return named.to_string();
    }
    let stripped = raw
        .trim_start_matches("color-")
        .trim_start_matches("clr-")
        .trim_start_matches("font-")
        .trim_start_matches("size-")
        .trim_start_matches("space-")
        .replace('-', " ");
    let mut chars = stripped.chars();
    match chars.next() {
        Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
        None => name.to_string(),
    }
}

/// A knob value reaches a stylesheet, so it is filtered here and nowhere
/// else: no statement break, comment, quote pair mismatch or `url()`.
fn safe_value(value: &str) -> bool {
    let text = value.trim();
    !text.is_empty()
        && text.len() <= 40
        && !text.contains([';', '{', '}', '<', '>', '\\'])
        && !text.contains("/*")
        && !text.to_ascii_lowercase().contains("url(")
        && !text.to_ascii_lowercase().contains("@import")
}

/// Keep only values that belong to a knob and are safe to write as CSS.
pub fn sanitize_knobs(knobs: &[Knob], values: &BTreeMap<String, String>) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for knob in knobs {
        let Some(raw) = values.get(&knob.name) else {
            continue;
        };
        let value = match knob.kind {
            KnobKind::Color => match colour_group::parse_hex(raw) {
                Some(colour) => colour_group::hex(colour),
                None => continue,
            },
            KnobKind::Select => {
                if !knob.options.iter().any(|o| o == raw) {
                    continue;
                }
                raw.clone()
            }
            KnobKind::Range => {
                let numeric: String = raw
                    .chars()
                    .take_while(|c| c.is_ascii_digit() || *c == '.' || *c == '-')
                    .collect();
                let Ok(number) = numeric.parse::<f64>() else {
                    continue;
                };
                format!("{}{}", number.clamp(knob.min, knob.max), knob.unit)
            }
        };
        if safe_value(&value) {
            out.push((knob.name.clone(), value));
        }
    }
    out
}

/// `:root { --x: v !important; }`, or an empty string when nothing is set.
pub fn knob_css(knobs: &[Knob], values: &BTreeMap<String, String>) -> String {
    let pairs = sanitize_knobs(knobs, values);
    if pairs.is_empty() {
        return String::new();
    }
    let body = pairs
        .iter()
        .map(|(name, value)| format!("{name}: {value} !important;"))
        .collect::<Vec<_>>()
        .join(" ");
    format!(":root {{ {body} }}")
}

/// Findings about the declaration itself: a knob nothing reads would move
/// without changing anything, so it is a defect, not a preference.
pub fn audit_knobs(html: &str) -> Vec<(&'static str, String)> {
    let Some(raw) = json_block(html, "dh-knobs") else {
        return Vec::new();
    };
    let parsed: std::result::Result<serde_json::Value, _> = serde_json::from_str(raw);
    let Ok(value) = parsed else {
        return vec![(
            "knobs-schema",
            "dh-knobs is not valid JSON, so the design has no sliders".to_string(),
        )];
    };
    let items = match value {
        serde_json::Value::Array(items) => items,
        serde_json::Value::Object(map) => match map.get("knobs") {
            Some(serde_json::Value::Array(items)) => items.clone(),
            _ => Vec::new(),
        },
        _ => Vec::new(),
    };
    if items.is_empty() {
        return vec![(
            "knobs-schema",
            "dh-knobs declares no knobs; each needs var, label, type and default".to_string(),
        )];
    }
    let sheet = css_of(html);
    let unbound: Vec<String> = items
        .iter()
        .filter_map(knob_from_value)
        .filter(|knob| !uses(&sheet, &knob.name))
        .map(|knob| knob.name)
        .collect();
    if unbound.is_empty() {
        Vec::new()
    } else {
        vec![(
            "knobs-unbound",
            format!(
                "{} never read with var(), so moving them does nothing",
                unbound.join(", ")
            ),
        )]
    }
}

/* ---- editable props ---- */

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PropField {
    pub key: String,
    pub label: String,
    #[serde(rename = "type", default = "text_kind")]
    pub kind: String,
    #[serde(default)]
    pub default: String,
}

fn text_kind() -> String {
    "text".to_string()
}

impl PropField {
    fn is_valid(&self) -> bool {
        !self.key.is_empty()
            && self.key.len() <= 40
            && self
                .key
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
            && matches!(self.kind.as_str(), "text" | "link" | "toggle")
            && self.default.len() <= 400
            && self.label.len() <= 60
    }
}

pub fn props_schema(html: &str) -> Vec<PropField> {
    let Some(raw) = json_block(html, "dh-props") else {
        return Vec::new();
    };
    let parsed: std::result::Result<serde_json::Value, _> = serde_json::from_str(raw);
    let Ok(value) = parsed else {
        return Vec::new();
    };
    let items = match value {
        serde_json::Value::Array(items) => items,
        serde_json::Value::Object(map) => match map.get("props") {
            Some(serde_json::Value::Array(items)) => items.clone(),
            _ => Vec::new(),
        },
        _ => Vec::new(),
    };
    items
        .into_iter()
        .filter_map(|item| serde_json::from_value::<PropField>(item).ok())
        .filter(PropField::is_valid)
        .take(40)
        .collect()
}

fn escape_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            other => out.push(other),
        }
    }
    out
}

/// Apply the editable fields to a copy of the document. `{{key}}` is a value,
/// `{{#key}}...{{/key}}` is a section shown when the toggle is on. Markers
/// with no field are left alone: the gate reports them, and nothing silently
/// disappears from the page.
pub fn apply_props(html: &str, values: &BTreeMap<String, String>) -> String {
    let fields = props_schema(html);
    let value_for = |key: &str| -> Option<String> {
        let field = fields.iter().find(|f| f.key == key)?;
        let raw = values.get(key).unwrap_or(&field.default);
        Some(match field.kind.as_str() {
            "toggle" => escape_html(raw),
            _ => escape_html(raw),
        })
    };
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after = &rest[start..];
        let Some(end) = after.find("}}") else {
            out.push_str(after);
            return out;
        };
        let marker = &after[..end + 2];
        let inner = &after[2..end];
        if let Some(key) = inner.strip_prefix('#') {
            let open = marker.to_string();
            let close = format!("{{{{/{key}}}}}");
            if let Some(close_at) = rest[start + open.len()..].find(&close) {
                let body_start = start + open.len();
                let body = &rest[body_start..body_start + close_at];
                let on = value_for(key).is_some_and(|v| v != "false" && v != "0");
                if on {
                    out.push_str(body);
                }
                rest = &rest[body_start + close_at + close.len()..];
                continue;
            }
            out.push_str(marker);
            rest = &rest[start + marker.len()..];
            continue;
        }
        match (value_for(inner), fields.iter().find(|f| f.key == inner)) {
            // A toggle in a value position keeps its text only when on.
            (Some(value), Some(field)) if field.kind == "toggle" => {
                if value != "false" && value != "0" {
                    out.push_str(&value);
                }
            }
            (Some(value), _) => out.push_str(&value),
            (None, _) => out.push_str(marker),
        }
        rest = &rest[start + marker.len()..];
    }
    out.push_str(rest);
    out
}

/// The document as every export starts from: props applied, slider values
/// baked in. attachments are already inline by contract (the studio refuses
/// remote assets), so nothing here has to fetch.
pub fn standalone(html: &str, props: &BTreeMap<String, String>) -> String {
    let with_props = apply_props(html, props);
    let knobs = read_knobs(&with_props);
    let values: BTreeMap<String, String> = knobs
        .knobs
        .iter()
        .map(|k| (k.name.clone(), k.default.clone()))
        .collect();
    let css = knob_css(&knobs.knobs, &values);
    insert_head(&with_props, &css)
}

fn insert_head(html: &str, css: &str) -> String {
    if css.is_empty() {
        return html.to_string();
    }
    let block = format!("<style id=\"dh-knob-values\">{css}</style>");
    match html.to_ascii_lowercase().find("</head>") {
        Some(pos) => {
            let mut out = String::with_capacity(html.len() + block.len());
            out.push_str(&html[..pos]);
            out.push_str(&block);
            out.push('\n');
            out.push_str(&html[pos..]);
            out
        }
        None => format!("{block}{html}"),
    }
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

    fn checkout() -> Temp {
        let dir = std::env::temp_dir().join(format!(
            "pantheon-design-doc-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Temp(dir.canonicalize().unwrap())
    }

    fn comment(id: &str) -> Comment {
        Comment {
            id: id.into(),
            artboard: "home.html".into(),
            studio: String::new(),
            selector: "body > main > h1".into(),
            bbox: Bbox {
                x: 10.0,
                y: 20.0,
                width: 300.0,
                height: 40.0,
            },
            text: "Bigger title".into(),
            status: CommentStatus::Open,
            created_at: 1,
            note: None,
        }
    }

    #[test]
    fn names_refuse_traversal_and_hidden_files() {
        assert_eq!(artboard_name("home").unwrap(), "home.html");
        assert_eq!(
            artboard_name("v2.home-page_x.html").unwrap(),
            "v2.home-page_x.html"
        );
        for bad in ["../x", "a/b", ".hidden", "a..b", "", "x y", "é"] {
            assert!(artboard_name(bad).is_err(), "{bad}");
        }
        assert!(artboard_name(&"a".repeat(65)).is_err());
        assert_eq!(studio_name("").unwrap(), "");
        assert_eq!(studio_name("default").unwrap(), "");
        assert_eq!(studio_name("launch").unwrap(), "launch");
        assert!(studio_name("../x").is_err());
    }

    #[test]
    fn artboards_round_trip_in_a_studio_and_flat() {
        let t = checkout();
        assert!(list(&t.0).unwrap().is_empty());
        let saved = write(&t.0, "", "home", "<h1>Hi</h1>").unwrap();
        assert_eq!(
            (saved.studio.as_str(), saved.path.as_str()),
            ("", ".pantheon/design/home.html")
        );
        write(&t.0, "launch", "hero", "<h1>Launch</h1>").unwrap();
        let all = list(&t.0).unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(
            all[1].path, ".pantheon/design/launch/hero.html",
            "{:?}",
            all
        );
        assert_eq!(read(&t.0, "launch", "hero").unwrap(), "<h1>Launch</h1>");
        assert!(read(&t.0, "", "hero").is_err());
        assert!(write(&t.0, "", "big", &"x".repeat(MAX_WRITE + 1)).is_err());
    }

    #[test]
    fn comments_round_trip_validate_and_resolve() {
        let t = checkout();
        assert!(comments(&t.0).unwrap().is_empty());
        save_comments(&t.0, &[comment("c1"), comment("c2")]).unwrap();
        let raw = std::fs::read_to_string(t.0.join(DIR).join("comments.json")).unwrap();
        assert!(raw.contains("\"createdAt\": 1"));
        let done = resolve_comment(&t.0, "c2", Some("now 48px".into())).unwrap();
        assert_eq!(done.status, CommentStatus::Resolved);
        assert_eq!(done.note.as_deref(), Some("now 48px"));
        assert!(resolve_comment(&t.0, "nope", None).is_err());
        let bad = Comment {
            artboard: "../x".into(),
            ..comment("c3")
        };
        assert!(save_comments(&t.0, &[bad]).is_err());
        assert_eq!(comments(&t.0).unwrap().len(), 2);
    }

    #[test]
    fn declared_knobs_are_kept_and_unread_ones_are_dropped() {
        let html = r#"<html><head><style>:root { --accent: #c2410c; --hero: 96px; }
h1 { color: var(--accent); padding: var(--hero); }</style>
<script type="application/json" id="dh-knobs">{"knobs":[
 {"var":"--hero","label":"Hero spacing","type":"range","min":24,"max":160,"step":4,"unit":"px","default":96},
 {"var":"--nobody","label":"Nobody","type":"range","min":1,"max":2,"default":1}]}</script></head><body><h1>Hi</h1></body></html>"#;
        let set = read_knobs(html);
        assert_eq!(set.source, "design");
        assert_eq!(set.knobs.len(), 1);
        assert_eq!(set.knobs[0].name, "--hero");
        assert_eq!(set.dropped, 1);
        // A value inside the declared range is written as given; one outside
        // it is clamped to the slider's own bounds, so the declaration is the
        // envelope the design holds to.
        assert_eq!(
            knob_css(
                &set.knobs,
                &BTreeMap::from([("--hero".to_string(), "128".to_string())])
            ),
            ":root { --hero: 128px !important; }"
        );
        assert_eq!(
            knob_css(
                &set.knobs,
                &BTreeMap::from([("--hero".to_string(), "400".to_string())])
            ),
            ":root { --hero: 160px !important; }"
        );
        // The declaration nothing reads is a defect the author hears about,
        // not a silent drop.
        let audit = audit_knobs(html);
        assert_eq!(audit.len(), 1, "{audit:?}");
        assert_eq!(audit[0].0, "knobs-unbound");
        assert!(audit[0].1.contains("--nobody"), "{}", audit[0].1);
    }

    #[test]
    fn a_design_without_a_declaration_derives_sliders_from_root() {
        let html = r#"<html><head><style>:root { --bg: #101010; --gutter: 32px; --font-body: Inter; }
body { background: var(--bg); padding: var(--gutter); }</style></head><body>x</body></html>"#;
        let set = read_knobs(html);
        assert_eq!(set.source, "derived");
        let names: Vec<&str> = set.knobs.iter().map(|k| k.name.as_str()).collect();
        assert!(names.contains(&"--bg"), "{names:?}");
        assert!(names.contains(&"--gutter"));
        assert!(!names.contains(&"--font-body"));
    }

    #[test]
    fn props_apply_and_unknown_markers_stay() {
        // `##` because the JSON carries a `"#start"` value, whose first two
        // characters would close a single-hash raw string.
        let html = r##"<html><head><script type="application/json" id="dh-props">{"props":[
 {"key":"name","label":"Name","type":"text","default":"Acme"},
 {"key":"cta","label":"Call to action","type":"link","default":"#start"},
 {"key":"promo","label":"Promo","type":"toggle","default":"true"}]}</script></head>
<body><h1>{{name}}</h1><a href="{{cta}}">Start</a>{{#promo}}<p>Offer</p>{{/promo}}<p>{{left}}</p></body></html>"##;
        let out = apply_props(html, &BTreeMap::new());
        assert!(out.contains("<h1>Acme</h1>"));
        assert!(out.contains("href=\"#start\""));
        assert!(out.contains("<p>Offer</p>"));
        assert!(out.contains("{{left}}"), "an unknown marker must survive");
        let changed = apply_props(
            html,
            &BTreeMap::from([
                ("name".to_string(), "<b>Bold</b>".to_string()),
                ("promo".to_string(), "false".to_string()),
            ]),
        );
        assert!(changed.contains("&lt;b&gt;Bold&lt;/b&gt;"));
        assert!(!changed.contains("<p>Offer</p>"));
    }

    #[test]
    fn width_and_slides_come_from_the_document() {
        assert_eq!(width_of("<html><head></head></html>"), DEFAULT_WIDTH);
        assert_eq!(
            width_of(r#"<meta name="artboard-width" content="390">"#),
            390
        );
        assert_eq!(width_of(r#"<meta name="artboard-width" content="9">"#), 200);
        assert_eq!(
            slide_count("<section data-slide>a</section><section data-slide>b</section>"),
            2
        );
        assert_eq!(slide_count("<h1>no slides</h1>"), 0);
    }

    #[test]
    fn a_standalone_document_bakes_its_sliders_in() {
        let html = r#"<html><head><style>:root { --accent: #c2410c; }
h1 { color: var(--accent); }</style></head><body><h1>x</h1></body></html>"#;
        let out = standalone(html, &BTreeMap::new());
        assert!(out.contains("id=\"dh-knob-values\""), "{out}");
        assert!(out.contains("--accent: #c2410c"));
        assert!(out.find("dh-knob-values").unwrap() < out.find("</head>").unwrap());
    }
}
