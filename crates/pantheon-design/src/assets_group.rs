//! sourcing an image for an artboard: find it, record where it came from,
//! keep a copy in the checkout, and inline that copy.
//!
//! four states, and they are four different claims - never one claims
//! slipping into another:
//!
//!   - **discoverable.** a search returned it. it is a candidate, not a
//!     choice: nothing was recorded and no licence was read.
//!   - **licensed.** the operator recorded what the *source states* about
//!     the licence, and who it credits. stated is not verified: this crate
//!     has no way to confirm a licence, so it keeps the claim and never
//!     upgrades it to "verified".
//!   - **downloaded.** the bytes are in `.pantheon/design/assets/`, with
//!     their size and digest. a copy is not permission: downloading does
//!     not change what the licence says, and it does not grant it.
//!   - **embedded.** an artboard references the copy as a `data:` URI,
//!     which is what the rendered gate's policy already allows
//!     (`img-src data: blob:`), so inlining an asset never widens
//!     [`crate::render_group::STAGE_CSP`].
//!
//! the search and the download are a host seam, like the renderer and the
//! critic: the crate owns the states, the folder and the document edit, the
//! host owns the network and the provider it talks to.
//!
//! attribution is recorded, not inferred. a credit or licence this crate
//! was not given stays empty, and a record with no licence can be listed
//! and downloaded but never embedded.

use crate::document_group as doc;
use crate::store_group::DesignStore;
use crate::{DesignError, Result};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Asset folder, under the design folder.
pub const DIR: &str = "assets";

/// Bytes one asset may be. A photograph is a megabyte or two; a file
/// larger than this is someone else's data, not a design's asset.
pub const MAX_BYTES: u64 = 4 * 1024 * 1024;

/// Bytes one asset may inline into an artboard. A `data:` URI is a third
/// larger again than its bytes, and the artboard has to stay a document a
/// person can read: the copy is kept whole, and the inline one is capped.
pub const MAX_INLINE_BYTES: u64 = 512 * 1024;

/// Search hits one call may ask for.
pub const MAX_RESULTS: usize = 10;

/// Default hits one call asks for.
pub const DEFAULT_RESULTS: usize = 5;

/// What a source states about an asset's licence. `name` and `url` are
/// the source's own words, kept verbatim. Nothing here is verified.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct License {
    pub name: String,
    pub url: String,
}

/// The four states, in the order an asset passes through them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum AssetState {
    Discoverable,
    Licensed,
    Downloaded,
    Embedded,
}

impl AssetState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Discoverable => "discoverable",
            Self::Licensed => "licensed",
            Self::Downloaded => "downloaded",
            Self::Embedded => "embedded",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "discoverable" => Some(Self::Discoverable),
            "licensed" => Some(Self::Licensed),
            "downloaded" => Some(Self::Downloaded),
            "embedded" => Some(Self::Embedded),
            _ => None,
        }
    }
}

/// One asset, as the store holds it.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct Asset {
    pub id: String,
    pub title: String,
    /// the asset's own address, kept for the record even after the copy
    /// is local: the export's attribution needs where it came from.
    pub url: String,
    /// the piece the asset illustrates, when the source said.
    pub page: String,
    /// the query that found it, when a search did.
    pub query: String,
    /// the search provider that returned it, when one did.
    pub source: String,
    /// who the source credits, as stated.
    pub credit: String,
    /// what the source states about the licence. `None` is "not told",
    /// never "free": the two are different, and only one of them is a
    /// claim the operator made.
    pub license: Option<License>,
    pub state: AssetState,
    pub bytes: u64,
    pub digest: String,
    /// the copy's name inside [`DIR`], empty until it is downloaded.
    pub file: String,
}

/// A search hit. A candidate, not a choice, and nothing was recorded.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct Found {
    pub title: String,
    /// the page the hit points at. It is a page, not a picture: open it
    /// and pass the image's own address to `add`.
    pub url: String,
    pub snippet: String,
}

/// The bytes of one file, capped by the host while it reads.
#[derive(Debug)]
pub struct Fetched {
    /// what the host says the file is, e.g. `image/png`.
    pub content_type: String,
    pub bytes: Vec<u8>,
}

/// The attribute a placeholder carries, so an embed fills the same slot
/// again instead of guessing which picture goes where.
pub const SLOT: &str = "data-asset";

/// A placeholder for a picture the design does not have yet.
///
/// It is an `<img>` whose source is a generated SVG in a `data:` URI, which
/// the staged policy already allows: it renders its frame and caption in the
/// canvas, the gate's screenshot and every export with no network and no
/// change to the policy. The slot it carries is where the real picture
/// goes later, so the same place is replaced rather than guessed.
pub fn placeholder(label: &str, width: u32, height: u32) -> String {
    let label = if label.trim().is_empty() {
        "image"
    } else {
        label.trim()
    };
    let width = width.max(1);
    let height = height.max(1);
    let attr = html_escape(label);
    let svg = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {width} {height}\">\
         <rect x=\".5\" y=\".5\" width=\"{w}\" height=\"{h}\" fill=\"#f2efe8\" \
         stroke=\"#c9c2b4\" stroke-dasharray=\"8 6\"/>\
         <text x=\"50%\" y=\"50%\" text-anchor=\"middle\" dominant-baseline=\"middle\" \
         fill=\"#57534a\" font-family=\"system-ui, sans-serif\" font-size=\"{size}\">\
         {attr} · {width} × {height}</text></svg>",
        w = width.saturating_sub(1),
        h = height.saturating_sub(1),
        size = (width.min(height) / 18).max(10),
    );
    format!(
        "<img {SLOT}=\"{attr}\" alt=\"{attr}\" width=\"{width}\" height=\"{height}\" \
         style=\"display:block;width:100%;height:auto;border-radius:6px\" \
         src=\"data:image/svg+xml;base64,{}\">",
        base64(svg.as_bytes())
    )
}

/// `text` escaped for an attribute and for text, so a label never closes
/// the tag it sits in.
fn html_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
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

/// Fill `<img … data-asset="slot" …>` with `src="…"`, and keep the slot.
///
/// A slot is an image tag: the placeholder it carries and the copy an
/// embed inlines are the same element, so a second picture replaces the
/// same place rather than leaving two.
fn fill_slot(html: &str, slot: &str, uri: &str) -> (String, usize) {
    let needle = format!("{SLOT}=\"{}\"", html_escape(slot));
    let mut out = String::with_capacity(html.len() + uri.len());
    let mut rest = html;
    let mut count = 0;
    while let Some(at) = rest.find(&needle) {
        let start = rest[..at].rfind('<');
        let end = rest[at..].find('>').map(|end| at + end + 1);
        match (start, end) {
            (Some(start), Some(end)) if rest[start..].starts_with("<img") => {
                out.push_str(&rest[..start]);
                out.push_str(&replace_src(&rest[start..end], uri));
                count += 1;
                rest = &rest[end..];
            }
            _ => {
                let next = at + needle.len();
                out.push_str(&rest[..next]);
                rest = &rest[next..];
            }
        }
    }
    out.push_str(rest);
    (out, count)
}

/// The tag with its `src` set to `uri`: an existing value replaced, a
/// missing one inserted before the tag closes.
fn replace_src(tag: &str, uri: &str) -> String {
    if let Some(at) = tag.find(" src=\"") {
        let value = at + " src=\"".len();
        if let Some(len) = tag[value..].find('"') {
            let mut out = String::with_capacity(tag.len() + uri.len());
            out.push_str(&tag[..value]);
            out.push_str(uri);
            out.push_str(&tag[value + len..]);
            return out;
        }
    }
    if let Some(end) = tag.rfind('>') {
        let mut out = String::with_capacity(tag.len() + uri.len() + 6);
        out.push_str(tag[..end].trim_end());
        out.push_str(&format!(" src=\"{uri}\""));
        out.push_str(&tag[end..]);
        return out;
    }
    tag.to_string()
}

/// One recorded asset's local copy, for the preview in the studio.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct Preview {
    pub id: String,
    pub data: String,
    pub bytes: u64,
}

/// The host's side of sourcing: one search, one download.
///
/// Sync, like the renderer and the critic: a design tool call is
/// string-in/string-out, so the host uses its blocking HTTP. Neither
/// method is ever given a key: the host resolves its provider and holds
/// the credential.
pub trait Sourcing: Send + Sync {
    fn search(&self, query: &str, limit: usize) -> Result<Vec<Found>>;
    fn fetch(&self, url: &str, max_bytes: u64) -> Result<Fetched>;
}

/// A host with no web access: every call names the gap instead of
/// inventing a result. The search finds nothing and the fetch writes
/// nothing, which is why both are errors and not empty answers.
pub struct NoSourcing {
    cause: String,
}

impl NoSourcing {
    pub fn new(cause: &str) -> Self {
        Self {
            cause: cause.to_string(),
        }
    }

    fn gap(&self) -> DesignError {
        DesignError::new("DESIGN_NO_SOURCING", self.cause.clone()).with_remediation(
            "grant the WebSearch group and pin [websearch] provider, or record the asset's own \
             address and adopt a file the project already holds",
        )
    }
}

impl Sourcing for NoSourcing {
    fn search(&self, _query: &str, _limit: usize) -> Result<Vec<Found>> {
        Err(self.gap())
    }

    fn fetch(&self, _url: &str, _max_bytes: u64) -> Result<Fetched> {
        Err(self.gap())
    }
}

/// The folder the copies live in.
pub fn dir(root: &Path) -> PathBuf {
    root.join(doc::DIR).join(DIR)
}

/// The asset's identity: a digest of its address, so the same picture
/// recorded twice is one record and a different one is never mistaken
/// for it.
pub fn id(url: &str) -> String {
    crate::digest(url.trim()).chars().take(16).collect()
}

/// What a request records. The licence is required: an asset with no
/// recorded licence can be listed and downloaded, never embedded.
pub struct RecordRequest<'a> {
    pub url: &'a str,
    pub title: &'a str,
    pub page: &'a str,
    pub query: &'a str,
    pub source: &'a str,
    pub credit: &'a str,
    pub license: License,
    /// a file inside the project, copied in as the local asset. The
    /// agent's own tools can fetch a file; this adopts it without a
    /// second download.
    pub local: Option<&'a str>,
}

fn missing(id: &str) -> DesignError {
    DesignError::new("DESIGN_ASSET_UNKNOWN", format!("no asset {id}"))
        .with_remediation("run design_asset list to see the recorded assets")
}

fn write_err(path: &Path, e: impl std::fmt::Display) -> DesignError {
    DesignError::new("DESIGN_ASSET_WRITE", format!("{}: {e}", path.display()))
}

/// The image types an artboard may place. An SVG is a document, not a
/// picture: it can carry script, and the export rasteriser cannot place
/// it, so it is refused with a reason rather than silently skipped.
fn extension_of(content_type: &str) -> Option<&'static str> {
    let kind = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    match kind.as_str() {
        "image/png" => Some("png"),
        "image/jpeg" => Some("jpg"),
        "image/gif" => Some("gif"),
        "image/webp" => Some("webp"),
        _ => None,
    }
}

fn mime_of(file: &str) -> Option<&'static str> {
    let ext = file.rsplit_once('.')?.1.to_ascii_lowercase();
    match ext.as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        _ => None,
    }
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode));
}

#[cfg(not(unix))]
fn set_mode(_path: &Path, _mode: u32) {}

/// A file inside the checkout, resolved: absolute paths, links that lead
/// out of it and folders are refused before anything is read.
fn inside(root: &Path, file: &str) -> Result<PathBuf> {
    let file = file.trim();
    if file.is_empty() {
        return Err(DesignError::new("DESIGN_ASSET_FILE", "file is empty"));
    }
    if Path::new(file).is_absolute() {
        return Err(
            DesignError::new("DESIGN_ASSET_FILE", format!("{file} is an absolute path"))
                .with_remediation("pass a path inside the project"),
        );
    }
    let root = root
        .canonicalize()
        .map_err(|e| DesignError::new("DESIGN_ASSET_FILE", format!("{}: {e}", root.display())))?;
    let path = root.join(file).canonicalize().map_err(|e| {
        DesignError::new("DESIGN_ASSET_FILE", format!("{file}: {e}"))
            .with_remediation("pass a file the project holds")
    })?;
    if !path.is_file() {
        return Err(DesignError::new(
            "DESIGN_ASSET_FILE",
            format!("{} is not a file", path.display()),
        ));
    }
    if !path.starts_with(&root) {
        return Err(DesignError::new(
            "DESIGN_ASSET_FILE",
            format!("{} is outside the project", path.display()),
        )
        .with_remediation("pass a path inside the project"));
    }
    Ok(path)
}

/// Copy `bytes` into the asset folder as `id`.`ext`, owner-only, and
/// return the name. Temp + rename, so a crash never leaves half a file
/// named as a whole one.
fn keep(root: &Path, id: &str, ext: &str, bytes: &[u8]) -> Result<String> {
    let folder = dir(root);
    std::fs::create_dir_all(&folder).map_err(|e| write_err(&folder, e))?;
    set_mode(&folder, 0o700);
    let file = format!("{id}.{ext}");
    let path = folder.join(&file);
    let temp = folder.join(format!(".{id}-{}.tmp", std::process::id()));
    std::fs::write(&temp, bytes).map_err(|e| write_err(&temp, e))?;
    set_mode(&temp, 0o600);
    std::fs::rename(&temp, &path).map_err(|e| {
        let _ = std::fs::remove_file(&temp);
        write_err(&path, e)
    })?;
    Ok(file)
}

/// Record one asset: where it came from, who the source credits, and
/// what the source states about its licence.
///
/// With `local`, the file is copied in and the asset is `downloaded`;
/// without it the asset is `licensed`, which is a claim about the
/// licence and nothing about the bytes.
pub fn record(
    store: &DesignStore,
    root: &Path,
    studio_id: i64,
    req: &RecordRequest<'_>,
) -> Result<Asset> {
    let url = req.url.trim();
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err(DesignError::new(
            "DESIGN_ASSET_URL",
            format!("{url} is not an http(s) address"),
        )
        .with_remediation("pass the address the source published"));
    }
    let mut asset = Asset {
        id: id(url),
        title: req.title.trim().to_string(),
        url: url.to_string(),
        page: req.page.trim().to_string(),
        query: req.query.trim().to_string(),
        source: req.source.trim().to_string(),
        credit: req.credit.trim().to_string(),
        license: Some(req.license.clone()),
        state: AssetState::Licensed,
        bytes: 0,
        digest: String::new(),
        file: String::new(),
    };
    if let Some(local) = req.local {
        let path = inside(root, local)?;
        let bytes = std::fs::read(&path).map_err(|e| write_err(&path, e))?;
        if bytes.len() as u64 > MAX_BYTES {
            return Err(DesignError::new(
                "DESIGN_ASSET_TOO_LARGE",
                format!(
                    "{local} is {} bytes, over the {} an asset may be",
                    bytes.len(),
                    MAX_BYTES
                ),
            )
            .with_remediation("place a smaller copy of the picture"));
        }
        let ext = mime_of(&path.display().to_string())
            .and_then(extension_of)
            .ok_or_else(|| {
                DesignError::new(
                    "DESIGN_ASSET_TYPE",
                    format!("{local} is not a png, jpeg, gif or webp"),
                )
                .with_remediation("an SVG is a document, not a picture: drop it as a file")
            })?;
        asset.file = keep(root, &asset.id, ext, &bytes)?;
        asset.bytes = bytes.len() as u64;
        asset.digest = crate::digest_bytes(&bytes);
        asset.state = AssetState::Downloaded;
    }
    store.save_asset(studio_id, &asset)?;
    // The store is the record: a second claim about a downloaded picture
    // keeps its copy, so this answers with what the store holds rather
    // than with what this call asked for.
    store
        .asset(studio_id, &asset.id)?
        .ok_or_else(|| missing(&asset.id))
}

/// Download one record through the host's sourcing, and keep the copy.
pub fn download(
    store: &DesignStore,
    root: &Path,
    sourcing: &dyn Sourcing,
    studio_id: i64,
    asset_id: &str,
) -> Result<Asset> {
    let mut asset = store
        .asset(studio_id, asset_id)?
        .ok_or_else(|| missing(asset_id))?;
    let fetched = sourcing.fetch(&asset.url, MAX_BYTES)?;
    if fetched.bytes.is_empty() {
        return Err(DesignError::new(
            "DESIGN_ASSET_EMPTY",
            format!("{} returned no bytes", asset.url),
        ));
    }
    let ext = extension_of(&fetched.content_type).ok_or_else(|| {
        DesignError::new(
            "DESIGN_ASSET_TYPE",
            format!("{} is {}, not an image an export can place", asset.url, fetched.content_type),
        )
        .with_remediation(
            "use a png, jpeg, gif or webp: an SVG is a document, and its scripts are refused anyway",
        )
    })?;
    asset.file = keep(root, &asset.id, ext, &fetched.bytes)?;
    asset.bytes = fetched.bytes.len() as u64;
    asset.digest = crate::digest_bytes(&fetched.bytes);
    asset.state = AssetState::Downloaded;
    store.save_asset(studio_id, &asset)?;
    Ok(asset)
}

/// The result of inlining one asset into an artboard.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct Embedded {
    pub id: String,
    pub version: i64,
    /// how many references the address had in the document.
    pub replaced: usize,
    pub bytes: u64,
}

/// What an embed fills: the artboard, the asset, and the slot when the
/// design marks one rather than naming the address.
pub struct EmbedRequest<'a> {
    pub studio_id: i64,
    pub studio: &'a str,
    pub artboard: &'a str,
    pub asset_id: &'a str,
    /// the `data-asset` slot a placeholder carries; `None` replaces the
    /// asset's own address instead.
    pub slot: Option<&'a str>,
    pub max_versions: i64,
}

/// Inline a downloaded asset into an artboard, as a new version.
///
/// The address in the document becomes a `data:` URI, which is what the
/// rendered policy already allows; the copy stays in the folder and the
/// record keeps the address and the credit, so the export's attribution
/// still says where it came from. Embedding needs a recorded licence:
/// an asset whose terms nobody wrote down is one this crate will not
/// place in a page it hands to a client.
pub fn embed(store: &DesignStore, root: &Path, req: &EmbedRequest<'_>) -> Result<Embedded> {
    let EmbedRequest {
        studio_id,
        studio,
        artboard,
        asset_id,
        slot,
        max_versions,
    } = *req;
    let mut asset = store
        .asset(studio_id, asset_id)?
        .ok_or_else(|| missing(asset_id))?;
    if asset.license.is_none() {
        return Err(DesignError::new(
            "DESIGN_ASSET_NO_LICENSE",
            format!("{} has no recorded licence", asset.url),
        )
        .with_remediation(
            "record what the source states with design_asset add (credit and license); Pantheon \
             cannot verify a licence and will not inline one it was never told about",
        ));
    }
    if asset.file.is_empty() || asset.state == AssetState::Licensed {
        return Err(DesignError::new(
            "DESIGN_ASSET_NOT_DOWNLOADED",
            format!(
                "{} is {}, and has no copy to inline",
                asset.url,
                asset.state.as_str()
            ),
        )
        .with_remediation("run design_asset fetch first"));
    }
    let path = dir(root).join(&asset.file);
    let bytes = std::fs::read(&path).map_err(|e| write_err(&path, e))?;
    if bytes.len() as u64 > MAX_INLINE_BYTES {
        return Err(DesignError::new(
            "DESIGN_ASSET_TOO_LARGE",
            format!(
                "{} is {} bytes, over the {} an artboard may inline",
                asset.file,
                bytes.len(),
                MAX_INLINE_BYTES
            ),
        )
        .with_remediation("place a smaller copy of the picture"));
    }
    let mime = mime_of(&asset.file).ok_or_else(|| {
        DesignError::new(
            "DESIGN_ASSET_TYPE",
            format!("{} has no image type", asset.file),
        )
    })?;
    let uri = format!("data:{mime};base64,{}", base64(&bytes));
    let html = doc::read(root, studio, artboard)?;
    let slot = slot.map(str::trim).filter(|slot| !slot.is_empty());
    let (next, replaced) = match slot {
        // A slot the design marks is where the picture goes: fill it, and
        // leave an image that already has a source alone.
        Some(slot) => fill_slot(&html, slot, &uri),
        None => {
            let replaced = html.matches(asset.url.as_str()).count();
            (html.replace(asset.url.as_str(), &uri), replaced)
        }
    };
    if replaced == 0 {
        return Err(DesignError::new(
            "DESIGN_ASSET_NOT_REFERENCED",
            match slot {
                Some(slot) => format!("{artboard} has no empty {SLOT}=\"{slot}\" image"),
                None => format!("{artboard} does not reference {}", asset.url),
            },
        )
        .with_remediation(
            "write the address or the placeholder into the document first: \
             <img data-asset=\"hero\" alt=\"...\">, then embed",
        ));
    }
    let saved = doc::write(root, studio, artboard, &next)?;
    let version = store.push_version(
        studio_id,
        &saved.name,
        "asset",
        &format!("inline {}", asset.id),
        &next,
        max_versions,
    )?;
    asset.state = AssetState::Embedded;
    store.save_asset(studio_id, &asset)?;
    Ok(Embedded {
        id: asset.id,
        version,
        replaced,
        bytes: bytes.len() as u64,
    })
}

/// One recorded asset's local copy as a `data:` URI, for the studio's own
/// preview. The copy is the one an embed would inline; nothing is fetched.
pub fn preview(
    store: &DesignStore,
    root: &Path,
    studio_id: i64,
    asset_id: &str,
) -> Result<Preview> {
    let asset = store
        .asset(studio_id, asset_id)?
        .ok_or_else(|| missing(asset_id))?;
    if asset.file.is_empty() {
        return Err(DesignError::new(
            "DESIGN_ASSET_NOT_DOWNLOADED",
            format!("{} has no local copy to preview", asset.url),
        )
        .with_remediation("run design_asset fetch first"));
    }
    let path = dir(root).join(&asset.file);
    let bytes = std::fs::read(&path).map_err(|e| write_err(&path, e))?;
    if bytes.len() as u64 > MAX_INLINE_BYTES {
        return Err(DesignError::new(
            "DESIGN_ASSET_TOO_LARGE",
            format!(
                "{} is {} bytes, over the {} a preview shows",
                asset.file,
                bytes.len(),
                MAX_INLINE_BYTES
            ),
        )
        .with_remediation("place a smaller copy of the picture"));
    }
    let mime = mime_of(&asset.file).ok_or_else(|| {
        DesignError::new(
            "DESIGN_ASSET_TYPE",
            format!("{} has no image type", asset.file),
        )
    })?;
    Ok(Preview {
        id: asset.id,
        data: format!("data:{mime};base64,{}", base64(&bytes)),
        bytes: bytes.len() as u64,
    })
}

/// base64, standard alphabet with padding. The `data:` URI is the one
/// form the rendered policy accepts for an image, and a base64 crate for
/// this is a dependency the crate does not otherwise need.
fn base64(data: &[u8]) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b0 = chunk[0];
        let b1 = chunk.get(1).copied().unwrap_or(0);
        let b2 = chunk.get(2).copied().unwrap_or(0);
        let n = (u32::from(b0) << 16) | (u32::from(b1) << 8) | u32::from(b2);
        out.push(ALPHABET[(n >> 18) as usize & 63] as char);
        out.push(ALPHABET[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            ALPHABET[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            ALPHABET[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

/// A host seam for the tests, and for a host that has a search but no
/// download: what it was told is what it answers.
pub struct StubSourcing {
    pub hits: Vec<Found>,
    pub file: Fetched,
}

impl Sourcing for StubSourcing {
    fn search(&self, _query: &str, _limit: usize) -> Result<Vec<Found>> {
        Ok(self.hits.clone())
    }

    fn fetch(&self, _url: &str, _max_bytes: u64) -> Result<Fetched> {
        Ok(Fetched {
            content_type: self.file.content_type.clone(),
            bytes: self.file.bytes.clone(),
        })
    }
}

/// The default, for a host that wires no web access at all.
pub fn no_sourcing() -> Arc<dyn Sourcing> {
    Arc::new(NoSourcing::new(
        "this host wires no asset search: [websearch] is off or has no provider",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render_group::STAGE_CSP;

    struct Temp(PathBuf);
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn root(tag: &str) -> Temp {
        let dir = std::env::temp_dir().join(format!(
            "pantheon-design-assets-{tag}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(".pantheon/design")).unwrap();
        Temp(dir.canonicalize().unwrap())
    }

    fn store() -> DesignStore {
        DesignStore::in_memory().unwrap()
    }

    fn license() -> License {
        License {
            name: "Unsplash License".to_string(),
            url: "https://unsplash.com/license".to_string(),
        }
    }

    fn png() -> Vec<u8> {
        // the smallest PNG: a signature and an IHDR, enough to be bytes
        // a copy is made of
        let mut bytes = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        bytes.extend_from_slice(&[0, 0, 0, 13, b'I', b'H', b'D', b'R']);
        bytes
    }

    #[test]
    fn base64_matches_the_standard_vectors() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foob"), "Zm9vYg==");
        assert_eq!(base64(b"fooba"), "Zm9vYmE=");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn a_recorded_asset_is_licensed_and_one_with_a_file_is_downloaded() {
        let root = root("record");
        let store = store();
        let studio = store.upsert_studio("plan", "", "", "").unwrap();
        let remote = record(
            &store,
            &root.0,
            studio,
            &RecordRequest {
                url: "https://images.example/hero.jpg",
                title: "A hero",
                page: "https://example.com/article",
                query: "rooftop solar",
                source: "stub",
                credit: "A. Photographer",
                license: license(),
                local: None,
            },
        )
        .unwrap();
        assert_eq!(remote.state, AssetState::Licensed);
        assert_eq!(remote.bytes, 0, "a claim about a licence copies nothing");

        std::fs::write(root.0.join("hero.png"), png()).unwrap();
        let local = record(
            &store,
            &root.0,
            studio,
            &RecordRequest {
                url: "https://images.example/roof.png",
                title: "A roof",
                page: "",
                query: "",
                source: "",
                credit: "B. Photographer",
                license: license(),
                local: Some("hero.png"),
            },
        )
        .unwrap();
        assert_eq!(local.state, AssetState::Downloaded);
        assert!(local.bytes > 0);
        assert_eq!(local.digest.len(), 64);
        assert!(dir(&root.0).join(&local.file).is_file());

        // A second record with the same address is the same record, not a
        // second asset: the id is the address.
        let again = record(
            &store,
            &root.0,
            studio,
            &RecordRequest {
                url: "https://images.example/roof.png",
                title: "A roof, again",
                page: "",
                query: "",
                source: "",
                credit: "B. Photographer",
                license: license(),
                local: None,
            },
        )
        .unwrap();
        assert_eq!(again.id, local.id);
        // The stored record keeps its copy: a claim about a licence does
        // not throw the download away.
        let stored = store.asset(studio, &local.id).unwrap().unwrap();
        assert_eq!(stored.state, AssetState::Downloaded);
        assert_eq!(store.assets(studio).unwrap().len(), 2);
    }

    #[test]
    fn a_downloaded_asset_is_inlined_as_a_data_uri_and_leaves_the_policy_alone() {
        let root = root("embed");
        let store = store();
        let studio = store.upsert_studio("plan", "", "", "").unwrap();
        std::fs::write(root.0.join("hero.png"), png()).unwrap();
        let written =
            "<html><head></head><body><img src=\"https://images.example/roof.png\"></body></html>";
        crate::document_group::write(&root.0, "", "home", written).unwrap();
        // The artboard as a person would have written it: one version.
        let first = store
            .push_version(studio, "home.html", "write", "", written, 20)
            .unwrap();
        assert_eq!(first, 1, "the artboard starts as a version");
        let asset = record(
            &store,
            &root.0,
            studio,
            &RecordRequest {
                url: "https://images.example/roof.png",
                title: "A roof",
                page: "",
                query: "",
                source: "",
                credit: "B. Photographer",
                license: license(),
                local: Some("hero.png"),
            },
        )
        .unwrap();
        let embedded = embed(
            &store,
            &root.0,
            &EmbedRequest {
                studio_id: studio,
                studio: "",
                artboard: "home",
                asset_id: &asset.id,
                slot: None,
                max_versions: 20,
            },
        )
        .unwrap();
        assert_eq!(embedded.replaced, 1);
        assert_eq!(embedded.version, 2, "an embed is a version, not an edit");
        let html = crate::document_group::read(&root.0, "", "home").unwrap();
        assert!(html.contains("data:image/png;base64,"), "{html}");
        assert!(!html.contains("https://images.example/roof.png"), "{html}");
        // The policy is untouched: data: was already the one image form
        // it allowed, so inlining widens nothing.
        assert!(STAGE_CSP.contains("img-src data: blob:"));
        assert!(!STAGE_CSP.contains("http"));
        let stored = store.asset(studio, &asset.id).unwrap().unwrap();
        assert_eq!(stored.state, AssetState::Embedded);
        // The record still says where the picture came from.
        assert_eq!(stored.url, "https://images.example/roof.png");
        assert_eq!(stored.credit, "B. Photographer");
    }

    #[test]
    fn an_asset_nobody_licensed_is_never_embedded() {
        let root = root("unlicensed");
        let store = store();
        let studio = store.upsert_studio("plan", "", "", "").unwrap();
        let asset = Asset {
            id: "abc".to_string(),
            title: String::new(),
            url: "https://images.example/x.png".to_string(),
            page: String::new(),
            query: String::new(),
            source: String::new(),
            credit: String::new(),
            license: None,
            state: AssetState::Downloaded,
            bytes: 0,
            digest: String::new(),
            file: "abc.png".to_string(),
        };
        std::fs::create_dir_all(dir(&root.0)).unwrap();
        std::fs::write(dir(&root.0).join("abc.png"), png()).unwrap();
        store.save_asset(studio, &asset).unwrap();
        let err = embed(
            &store,
            &root.0,
            &EmbedRequest {
                studio_id: studio,
                studio: "",
                artboard: "home",
                asset_id: "abc",
                slot: None,
                max_versions: 20,
            },
        )
        .unwrap_err();
        assert_eq!(err.code, "DESIGN_ASSET_NO_LICENSE");
    }

    #[test]
    fn a_document_that_never_mentions_the_address_is_refused() {
        let root = root("unreferenced");
        let store = store();
        let studio = store.upsert_studio("plan", "", "", "").unwrap();
        std::fs::write(root.0.join("hero.png"), png()).unwrap();
        crate::document_group::write(&root.0, "", "home", "<html><body><h1>x</h1></body></html>")
            .unwrap();
        let asset = record(
            &store,
            &root.0,
            studio,
            &RecordRequest {
                url: "https://images.example/roof.png",
                title: "",
                page: "",
                query: "",
                source: "",
                credit: "",
                license: license(),
                local: Some("hero.png"),
            },
        )
        .unwrap();
        let err = embed(
            &store,
            &root.0,
            &EmbedRequest {
                studio_id: studio,
                studio: "",
                artboard: "home",
                asset_id: &asset.id,
                slot: None,
                max_versions: 20,
            },
        )
        .unwrap_err();
        assert_eq!(err.code, "DESIGN_ASSET_NOT_REFERENCED");
    }

    #[test]
    fn a_host_without_web_access_names_the_gap() {
        let sourcing = NoSourcing::new("this host wires no asset search");
        let err = sourcing.search("solar", 5).unwrap_err();
        assert_eq!(err.code, "DESIGN_NO_SOURCING");
        let err = sourcing
            .fetch("https://images.example/x.png", MAX_BYTES)
            .unwrap_err();
        assert_eq!(err.code, "DESIGN_NO_SOURCING");
    }

    #[test]
    fn a_download_keeps_the_copy_and_only_the_pictures_it_can_place() {
        let root = root("download");
        let store = store();
        let studio = store.upsert_studio("plan", "", "", "").unwrap();
        let asset = record(
            &store,
            &root.0,
            studio,
            &RecordRequest {
                url: "https://images.example/roof.png",
                title: "",
                page: "",
                query: "",
                source: "",
                credit: "",
                license: license(),
                local: None,
            },
        )
        .unwrap();
        let sourcing = StubSourcing {
            hits: Vec::new(),
            file: Fetched {
                content_type: "image/png".to_string(),
                bytes: png(),
            },
        };
        let fetched = download(&store, &root.0, &sourcing, studio, &asset.id).unwrap();
        assert_eq!(fetched.state, AssetState::Downloaded);
        assert!(dir(&root.0).join(&fetched.file).is_file());

        // An SVG is a document, not a picture: refused by name.
        let svg = StubSourcing {
            hits: Vec::new(),
            file: Fetched {
                content_type: "image/svg+xml".to_string(),
                bytes: b"<svg/>".to_vec(),
            },
        };
        let err = download(&store, &root.0, &svg, studio, &asset.id).unwrap_err();
        assert_eq!(err.code, "DESIGN_ASSET_TYPE");
    }

    #[test]
    fn a_file_outside_the_project_is_never_adopted() {
        let root = root("outside");
        let store = store();
        let studio = store.upsert_studio("plan", "", "", "").unwrap();
        let outside = root.0.parent().unwrap().join(format!(
            "pantheon-design-assets-outside-{}.png",
            std::process::id()
        ));
        std::fs::write(&outside, png()).unwrap();
        let err = record(
            &store,
            &root.0,
            studio,
            &RecordRequest {
                url: "https://images.example/x.png",
                title: "",
                page: "",
                query: "",
                source: "",
                credit: "",
                license: license(),
                local: Some(outside.display().to_string().as_str()),
            },
        )
        .unwrap_err();
        assert_eq!(err.code, "DESIGN_ASSET_FILE");
        let _ = std::fs::remove_file(&outside);
    }

    #[test]
    fn a_label_never_closes_the_placeholder_it_sits_in() {
        let block = placeholder("a \"quote\" & <tag>", 3, 2);
        assert!(
            block.contains("data-asset=\"a &quot;quote&quot; &amp; &lt;tag&gt;\""),
            "{block}"
        );
        assert!(
            block.contains("src=\"data:image/svg+xml;base64,"),
            "a placeholder draws itself: {block}"
        );
    }

    #[test]
    fn a_placeholder_renders_without_an_image_and_its_slot_takes_one() {
        let root = root("placeholder");
        let store = store();
        let studio = store.upsert_studio("plan", "", "", "").unwrap();
        let block = placeholder("hero", 1200, 800);
        assert!(block.contains("data-asset=\"hero\""), "{block}");
        assert!(
            block.contains("src=\"data:image/svg+xml;base64,"),
            "a slot with no picture still draws a frame and its size: {block}"
        );
        assert!(
            !block.contains("http://") && !block.contains("https://"),
            "a placeholder reaches nothing: {block}"
        );
        let html = format!("<html><body><h1>A roof</h1>{block}</body></html>");
        crate::document_group::write(&root.0, "", "home", &html).unwrap();
        // A placeholder page is a document an export writes as it is:
        // nothing in it reaches the network.
        let docs = vec![crate::export_group::ArtboardDoc {
            studio: String::new(),
            name: "home.html".to_string(),
            html: crate::document_group::read(&root.0, "", "home").unwrap(),
            props: std::collections::BTreeMap::new(),
            knobs: std::collections::BTreeMap::new(),
        }];
        let exported = crate::export_group::export(
            &root.0,
            crate::export_group::ExportFormat::Html,
            "Clinic",
            &docs,
            None,
        )
        .unwrap();
        let written =
            std::fs::read_to_string(std::path::PathBuf::from(&exported.path).join("home.html"))
                .unwrap();
        assert!(written.contains("data-asset=\"hero\""), "{written}");

        std::fs::write(root.0.join("hero.png"), png()).unwrap();
        let asset = record(
            &store,
            &root.0,
            studio,
            &RecordRequest {
                url: "https://images.example/roof.png",
                title: "A roof",
                page: "",
                query: "",
                source: "",
                credit: "B. Photographer",
                license: license(),
                local: Some("hero.png"),
            },
        )
        .unwrap();
        // The slot is where the picture goes: filling it keeps the slot,
        // so a second picture replaces the same place.
        let embedded = embed(
            &store,
            &root.0,
            &EmbedRequest {
                studio_id: studio,
                studio: "",
                artboard: "home",
                asset_id: &asset.id,
                slot: Some("hero"),
                max_versions: 20,
            },
        )
        .unwrap();
        assert_eq!(embedded.replaced, 1);
        let after = crate::document_group::read(&root.0, "", "home").unwrap();
        assert!(after.contains("data:image/png;base64,"), "{after}");
        assert!(after.contains("data-asset=\"hero\""), "{after}");
        // A slot the document does not carry is refused, not skipped.
        let err = embed(
            &store,
            &root.0,
            &EmbedRequest {
                studio_id: studio,
                studio: "",
                artboard: "home",
                asset_id: &asset.id,
                slot: Some("pricing"),
                max_versions: 20,
            },
        )
        .unwrap_err();
        assert_eq!(err.code, "DESIGN_ASSET_NOT_REFERENCED");
        assert!(err.cause.contains("pricing"), "{}", err.cause);
        // The preview shows the same copy the embed inlines.
        let preview = preview(&store, &root.0, studio, &asset.id).unwrap();
        assert!(preview.data.starts_with("data:image/png;base64,"));
        assert!(preview.bytes > 0);
    }
}
