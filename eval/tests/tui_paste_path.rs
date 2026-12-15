//! A pasted path is a message, not a slash command; a pasted image becomes a
//! chip in the composer and an upload the runtime reads back.
//!
//! Run with `cargo test -p pantheon-eval`.

use pantheon_tui::session::files::{chip_line, scan, stage};
use pantheon_tui::session::{is_slash_command, PaletteState};
use std::path::PathBuf;

/// A real 1×1 PNG: the dimension reader parses the header, so a fabricated
/// payload would test a different branch.
const TINY_PNG: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F, 0x15, 0xC4,
    0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x00, 0x01, 0x00, 0x00,
    0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE,
    0x42, 0x60, 0x82,
];

fn scratch(name: &str) -> PathBuf {
    let dir =
        std::env::temp_dir().join(format!("pantheon-paste-path-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

#[test]
fn commands_and_paths_are_told_apart() {
    // Every one of these is a path a terminal delivers, and every one of them
    // used to run as a slash command.
    for path in [
        "/tmp/1ED92789-7256-42DF-9EB3-F7381F042341.jpg",
        "/Users/me/Desktop/shot.png",
        "/tmp/shot.png what is this",
        "/etc/hosts",
    ] {
        assert!(!is_slash_command(path), "{path}");
    }
    for cmd in [
        "/model",
        "/model gpt",
        "/import",
        "/import claude",
        "/skill:name",
        "/skill-name arg",
        "/plugin import x",
    ] {
        assert!(is_slash_command(cmd), "{cmd}");
    }
    // A typo still reaches the unknown-command path.
    assert!(is_slash_command("/modle"));
    // Only the first token decides, and only a leading slash counts.
    assert!(!is_slash_command("look at /model"));
    assert!(!is_slash_command("/"));
}

#[test]
fn the_palette_hands_paths_and_typos_back() {
    let hand_back = |input: &str| {
        PaletteState {
            input: input.to_string(),
            sel: 0,
            followed: false,
            skills: Vec::new(),
        }
        .hand_back()
    };
    assert_eq!(hand_back("tmp/1ED.jpg").as_deref(), Some("/tmp/1ED.jpg"));
    // A typo names nothing, so the popup gets out of the way instead of
    // trapping the keys behind an empty "no matching command" box.
    assert_eq!(hand_back("modle").as_deref(), Some("/modle"));
    // An empty filter is the browse list, and a live prefix keeps the keys.
    assert_eq!(hand_back(""), None);
    assert_eq!(hand_back("mod"), None);
    // Nothing to run for a path, even from the no-match fallback.
    assert_eq!(PaletteState::enter_choice("tmp/1ED.jpg", &[], 0), None);
    assert_eq!(
        PaletteState::enter_choice("zzz", &[], 0).as_deref(),
        Some("/zzz")
    );
}

#[test]
fn a_pasted_image_is_a_chip_and_an_upload() {
    let dir = scratch("image");
    let shot = dir.join("shot.png");
    std::fs::write(&shot, TINY_PNG).expect("write png");
    let uploads = dir.join("uploads");
    let text = format!("what is this? {}", shot.display());

    let files = scan(&text);
    assert_eq!(files.len(), 1, "{files:?}");
    assert!(files[0].image);
    assert_eq!((files[0].width, files[0].height), (Some(1), Some(1)));
    let chips = chip_line(&files, 80);
    assert!(chips.contains("shot.png"), "{chips}");
    assert!(chips.contains("1×1"), "{chips}");

    let staged = stage(&text, &files, &uploads);
    assert!(staged.display.contains("[image, 1×1"), "{}", staged.display);
    // The runtime's own parser is the acceptance test: it must find the
    // picture, resolve it inside the uploads dir, and read it back.
    let found = pantheon_api::message::attachment_images(&staged.attachments, &uploads);
    assert_eq!(found.len(), 1, "runtime parser found {found:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_text_file_stays_a_path_and_nothing_is_written() {
    let dir = scratch("text");
    let notes = dir.join("notes.txt");
    std::fs::write(&notes, "hello").expect("write notes");
    let uploads = dir.join("uploads");
    let text = format!("read {}", notes.display());
    let staged = stage(&text, &scan(&text), &uploads);
    assert!(staged.attachments.is_empty(), "{:?}", staged.attachments);
    assert!(staged.display.contains("[file,"), "{}", staged.display);
    assert!(!uploads.exists(), "no upload for a text file");

    // A directory, a missing path and an `@` mention are not composer files.
    let nothing = format!("{} /nope/missing.png @{}", dir.display(), notes.display());
    assert!(scan(&nothing).is_empty(), "{:?}", scan(&nothing));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn chips_fit_every_width() {
    let dir = scratch("width");
    let shot = dir.join("a-very-long-screen-capture-name.png");
    std::fs::write(&shot, TINY_PNG).expect("write png");
    let text = shot.display().to_string();
    let files = scan(&text);
    for width in [0usize, 8, 20, 33, 40, 80, 200] {
        let line = chip_line(&files, width);
        assert!(
            pantheon_tui::verb_fmt::display_width(&line) <= width,
            "width {width}: {line:?}"
        );
    }
    assert!(chip_line(&[], 40).is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}
