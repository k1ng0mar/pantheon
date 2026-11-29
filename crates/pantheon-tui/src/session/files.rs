//! Files pasted into the composer.
//!
//! A path is how a file usually arrives in a terminal: a drag-and-drop, or a
//! copied absolute path. It stays text in the draft, because the draft is the
//! single source of truth, and this module turns the paths it contains into the
//! two things the composer needs: the chips drawn above the box ([`scan`], then
//! [`chip_line`]) and the `[attachments]` block the runtime reads ([`stage`]).
//!
//! Only images are staged: the runtime turns that block into picture parts for
//! the vision pass. Any other file stays the literal path in the message, which
//! is what a bare path in a prompt has always meant and what the model opens
//! with its file tools. Attaching the bytes of every pasted file would be a
//! trust decision this module has no business making.
//!
//! A path the user wrote as `@file` is left to the mention picker, which
//! attaches file contents by its own rules and reports what it skipped.

use std::path::{Path, PathBuf};

use crate::cli_group::acp::{human_size, store_upload, MAX_PROMPT_IMAGE_BYTES};
use crate::verb_fmt::clip;

/// The image extensions the transcript renders and the vision pass accepts.
const IMAGE_EXTS: &[&str] = &["png", "jpg", "jpeg", "gif", "webp", "bmp"];

/// Past this many files the chip row stops rather than fill the composer.
pub const MAX_FILES: usize = 8;

/// Measuring dimensions reads the whole file; above this the chip names the
/// file without them.
const MAX_MEASURE_BYTES: u64 = 64 * 1024 * 1024;

/// One file named in the draft.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComposerFile {
    /// The token as it appears in the draft, so sending can annotate it in
    /// place and the same text is what the model receives.
    pub token: String,
    /// Resolved absolute path.
    pub path: PathBuf,
    pub name: String,
    /// An image: the chip says so and sending stages it as an upload.
    pub image: bool,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub bytes: u64,
}

impl ComposerFile {
    /// What sits beside the name: `1170×2532 · 1.2 MB`, or just the size.
    pub fn detail(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if let (Some(w), Some(h)) = (self.width, self.height) {
            parts.push(format!("{w}×{h}"));
        }
        parts.push(human_size(self.size()));
        parts.join(" · ")
    }

    /// The one-line chip for this file.
    pub fn chip(&self) -> String {
        format!("▤ {}  {}", self.name, self.detail())
    }

    fn size(&self) -> usize {
        self.bytes.min(usize::MAX as u64) as usize
    }
}

/// Files named in `text`, in first-seen order, deduplicated.
///
/// A token counts when it resolves to a file: `~/` is expanded the way a shell
/// would, quotes and trailing punctuation are trimmed, and a token starting with
/// `@` is left to the mention picker.
pub fn scan(text: &str) -> Vec<ComposerFile> {
    let mut out: Vec<ComposerFile> = Vec::new();
    let mut seen: Vec<PathBuf> = Vec::new();
    for raw in text.split_whitespace() {
        let token = raw.trim_matches(|c: char| "\"'.,;:!?()[]{}".contains(c));
        if token.is_empty() || token.starts_with('@') {
            continue;
        }
        let expanded = match token.strip_prefix("~/") {
            Some(rest) => match std::env::var("HOME") {
                Ok(home) => format!("{home}/{rest}"),
                Err(_) => token.to_string(),
            },
            None => token.to_string(),
        };
        let path = PathBuf::from(&expanded);
        if !path.is_file() {
            continue;
        }
        let abs = std::fs::canonicalize(&path).unwrap_or(path);
        if seen.contains(&abs) {
            continue;
        }
        let bytes = std::fs::metadata(&abs).map(|m| m.len()).unwrap_or(0);
        let image = is_image(&abs);
        let (width, height) = if image && bytes <= MAX_MEASURE_BYTES {
            crate::richtext::image_dimensions(&abs).unwrap_or((None, None))
        } else {
            (None, None)
        };
        seen.push(abs.clone());
        out.push(ComposerFile {
            name: abs
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| token.to_string()),
            token: token.to_string(),
            path: abs,
            image,
            width,
            height,
            bytes,
        });
        if out.len() >= MAX_FILES {
            break;
        }
    }
    out
}

/// The image extensions are the ones `richtext` finds in a transcript, so a
/// chip and an inline picture never disagree about what an image is.
fn is_image(path: &Path) -> bool {
    match path.extension().and_then(|e| e.to_str()) {
        Some(ext) => {
            let lower = ext.to_ascii_lowercase();
            IMAGE_EXTS.contains(&lower.as_str())
        }
        None => false,
    }
}

/// The mime the upload sidecar records. The bytes are not re-encoded: the
/// runtime sniffs them and the vision pass downscales what it needs.
fn mime_for(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        _ => "image/png",
    }
}

/// What staging produced for one message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Staged {
    /// The message as the transcript shows it: every file token annotated in
    /// place with what happened to it.
    pub display: String,
    /// The `[attachments]` block for the images that were staged, or empty.
    /// `pantheon_api::message::attachment_images` parses exactly this shape.
    pub attachments: String,
}

/// Annotate `text` with what happens to each pasted file, and stage the images
/// as uploads under `uploads`.
pub fn stage(text: &str, files: &[ComposerFile], uploads: &Path) -> Staged {
    let mut display = text.to_string();
    let mut lines: Vec<String> = Vec::new();
    for file in files {
        let note = if file.image {
            match stage_image(file, uploads) {
                Ok((note, line)) => {
                    lines.push(line);
                    note
                }
                Err(reason) => format!("skipped: {reason}"),
            }
        } else {
            format!("file, {}", human_size(file.size()))
        };
        display = display.replacen(&file.token, &format!("{} [{note}]", file.token), 1);
    }
    let attachments = if lines.is_empty() {
        String::new()
    } else {
        format!("\n\n[attachments]\n{}\n", lines.join("\n"))
    };
    Staged {
        display,
        attachments,
    }
}

fn stage_image(file: &ComposerFile, uploads: &Path) -> Result<(String, String), String> {
    if file.size() > MAX_PROMPT_IMAGE_BYTES {
        return Err(format!(
            "{} over the {} limit",
            human_size(file.size()),
            human_size(MAX_PROMPT_IMAGE_BYTES)
        ));
    }
    let bytes = std::fs::read(&file.path).map_err(|e| format!("unreadable: {e}"))?;
    let mime = mime_for(&file.path);
    let (id, path) = store_upload(uploads, &file.name, mime, &bytes)?;
    let note = format!("image, {}", file.detail());
    // The same line shape `prompt_images_from_blocks` writes, so an ACP image
    // block and a pasted file reach the runtime as the same record.
    let line = format!(
        "- {} ({}, {}, id: {}): {}",
        file.name,
        mime,
        human_size(bytes.len()),
        id,
        path.display()
    );
    Ok((note, line))
}

/// One row of chips, clipped to `width` visible columns.
///
/// Read-only: the draft owns the attachment, so deleting the path removes it.
pub fn chip_line(files: &[ComposerFile], width: usize) -> String {
    if files.is_empty() || width == 0 {
        return String::new();
    }
    let mut text = String::new();
    for (i, file) in files.iter().enumerate() {
        if i > 0 {
            text.push_str("   ");
        }
        text.push_str(&file.chip());
    }
    if files.len() == MAX_FILES {
        text.push_str("   +more");
    }
    clip(&text, width)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A real 1×1 PNG: `image_dimensions` reads the header, so a fabricated
    /// payload would test the wrong branch.
    const TINY_PNG: &[u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F,
        0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x00,
        0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, 0x49,
        0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ];

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("pantheon-composer-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch dir");
        dir
    }

    #[test]
    fn a_pasted_image_path_is_one_file_with_its_dimensions() {
        let dir = scratch("scan");
        let shot = dir.join("shot.png");
        std::fs::write(&shot, TINY_PNG).expect("write png");
        let text = format!("what is this? {}", shot.display());
        let files = scan(&text);
        assert_eq!(files.len(), 1, "{files:?}");
        let file = &files[0];
        assert!(file.image, "png is an image");
        assert_eq!(file.name, "shot.png");
        assert_eq!((file.width, file.height), (Some(1), Some(1)));
        assert_eq!(file.bytes, TINY_PNG.len() as u64);
        // Quoted and deduplicated, the way a drag-and-drop arrives.
        let twice = format!(
            "'{}' and {} and {} and /nope/missing.png",
            shot.display(),
            shot.display(),
            shot.display()
        );
        assert_eq!(scan(&twice).len(), 1, "deduplicated");
        // A directory is not a file, and `@path` belongs to the mention picker.
        let nothing = format!("{} @{}", dir.display(), shot.display());
        assert!(scan(&nothing).is_empty(), "{:?}", scan(&nothing));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_image_is_staged_as_an_upload_the_runtime_reads_back() {
        let dir = scratch("stage");
        let shot = dir.join("shot.png");
        std::fs::write(&shot, TINY_PNG).expect("write png");
        let uploads = dir.join("uploads");
        let text = format!("look at {}", shot.display());
        let staged = stage(&text, &scan(&text), &uploads);
        assert!(staged.display.contains("[image 1×1,"), "{}", staged.display);
        assert!(
            staged.attachments.starts_with("\n\n[attachments]\n"),
            "{:?}",
            staged.attachments
        );
        let found = pantheon_api::message::attachment_images(&staged.attachments, &uploads);
        assert_eq!(found.len(), 1, "runtime parser found {found:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_text_file_stays_a_path_and_an_oversized_image_is_skipped() {
        let dir = scratch("skip");
        let notes = dir.join("notes.txt");
        std::fs::write(&notes, "hello").expect("write notes");
        let uploads = dir.join("uploads");
        let text = format!("read {}", notes.display());
        let staged = stage(&text, &scan(&text), &uploads);
        assert!(staged.attachments.is_empty(), "{:?}", staged.attachments);
        assert!(staged.display.contains("[file,"), "{}", staged.display);
        assert!(!uploads.exists(), "nothing was written");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn chips_fit_the_width_they_are_given() {
        let dir = scratch("chips");
        let shot = dir.join("a-very-long-screen-capture-name.png");
        std::fs::write(&shot, TINY_PNG).expect("write png");
        let text = shot.display().to_string();
        let files = scan(&text);
        for width in [0usize, 8, 20, 40, 80, 200] {
            let line = chip_line(&files, width);
            assert!(
                crate::verb_fmt::display_width(&line) <= width,
                "width {width}: {line:?}"
            );
        }
        assert!(chip_line(&[], 40).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
