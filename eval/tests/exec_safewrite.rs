//! Behavioral / integration tests moved out of the crate's unit suite.
//!
//! Policy: only small deterministic unit tests live beside the code
//! (`cargo test -p <crate>`). Everything behavioral - SQLite stores,
//! threads, sockets, subprocesses, timing, filesystem - lives here and
//! runs via `cargo test -p pantheon-eval`.

//! Tests for `pantheon_exec::safewrite::tests` - sibling file so sources stay test-free.
use pantheon_exec::safewrite::*;
use std::path::{Path, PathBuf};
fn fresh_state(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "pantheon-safe-{}-{}-{}",
        name,
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}
fn write(p: &Path, s: &str) {
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, s).unwrap();
}
fn read(p: &Path) -> String {
    std::fs::read_to_string(p).unwrap()
}

#[test]
fn fingerprint_of_missing_file_reports_not_existed() {
    let dir = fresh_state("finger");
    let p = dir.join("nope.txt");
    let fp = fingerprint_of(&p).unwrap();
    assert!(!fp.existed);
    assert_eq!(fp.len, 0);
}

#[test]
fn preview_is_read_only() {
    let dir = fresh_state("preview");
    let p = dir.join("a.txt");
    write(&p, "hello\n");
    let before = std::fs::read(&p).unwrap();
    let _ = preview_edit(&p, b"world\n").unwrap();
    let after = std::fs::read(&p).unwrap();
    assert_eq!(before, after, "preview must not touch disk");
}

#[test]
fn atomic_write_publishes_bytes() {
    let dir = fresh_state("atomic");
    let p = dir.join("f.txt");
    atomic_write(&p, b"hi\n").unwrap();
    assert_eq!(read(&p), "hi\n");
}

#[test]
fn stale_expected_hash_is_rejected() {
    let dir = fresh_state("stale");
    let p = dir.join("f.txt");
    write(&p, "v1\n");
    let w = SafeWriter::new(dir.clone()).unwrap();
    let err = w
        .apply_edits(
            vec![FileEdit {
                path: p.clone(),
                new_content: b"v2\n".to_vec(),
                expected_hash: Some("deadbeef".into()),
            }],
            1,
        )
        .unwrap_err();
    assert_eq!(err.code, "SAFE_STALE");
    assert_eq!(read(&p), "v1\n", "stale rejection must not mutate");
}

#[test]
fn apply_then_rollback_restores_pre_image() {
    let dir = fresh_state("rollback");
    let p = dir.join("f.txt");
    write(&p, "before\n");
    let w = SafeWriter::new(dir.clone()).unwrap();
    let fp = fingerprint_of(&p).unwrap();
    let receipt = w
        .apply_edits(
            vec![FileEdit {
                path: p.clone(),
                new_content: b"after\n".to_vec(),
                expected_hash: Some(fp.hash.clone()),
            }],
            1,
        )
        .unwrap();
    assert_eq!(read(&p), "after\n");
    let restored = w.restore_checkpoint(&receipt.checkpoint_id).unwrap();
    assert!(restored.contains(&p));
    assert_eq!(read(&p), "before\n");
}

#[test]
fn rollback_to_seq_picks_latest_in_range() {
    let dir = fresh_state("seq");
    let p = dir.join("f.txt");
    write(&p, "v0\n");
    let w = SafeWriter::new(dir.clone()).unwrap();
    let mut seq = 0i64;
    for body in ["v1\n", "v2\n", "v3\n"] {
        let fp = fingerprint_of(&p).unwrap();
        seq += 1;
        w.apply_edits(
            vec![FileEdit {
                path: p.clone(),
                new_content: body.as_bytes().to_vec(),
                expected_hash: Some(fp.hash),
            }],
            seq,
        )
        .unwrap();
    }
    assert_eq!(read(&p), "v3\n");
    let (id, _) = w.rollback_to_seq(2).unwrap();
    assert!(
        w.list_checkpoints().unwrap().iter().any(|c| c.id == id),
        "rolled-back checkpoint {id} must still be listed"
    );
    // rollback_to_seq(2) restores the pre-image captured AT seq 2,
    // which was the on-disk state before seq 2's apply, i.e. v1.
    assert_eq!(read(&p), "v1\n");
}

#[test]
fn stage_then_apply_staged_commits() {
    let dir = fresh_state("staged");
    let p = dir.join("f.txt");
    write(&p, "old\n");
    let w = SafeWriter::new(dir.clone()).unwrap();
    let fp = fingerprint_of(&p).unwrap();
    let batch = w
        .stage_edits(vec![FileEdit {
            path: p.clone(),
            new_content: b"new\n".to_vec(),
            expected_hash: Some(fp.hash),
        }])
        .unwrap();
    assert_eq!(read(&p), "old\n", "stage must not publish");
    let receipt = w.apply_staged(&batch.id, 1).unwrap();
    assert_eq!(read(&p), "new\n");
    assert_eq!(receipt.stage_id.as_deref(), Some(batch.id.as_str()));
}

#[test]
fn safewriter_confines_target_paths() {
    let base = fresh_state("confine");
    let work = base.join("work");
    std::fs::create_dir_all(&work).unwrap();
    let state = base.join("state");
    let w = SafeWriter::new(state)
        .unwrap()
        .with_workspace_root(work.clone());

    // apply_edits outside the workspace is rejected before any write.
    let outside = base.join("evil.txt");
    let err = w
        .apply_edits(
            vec![FileEdit {
                path: outside.clone(),
                new_content: b"x".to_vec(),
                expected_hash: None,
            }],
            0,
        )
        .unwrap_err();
    assert_eq!(err.code, "CONFINE_ESCAPE", "{err}");
    assert!(!outside.exists(), "rejected write must not touch disk");

    // stage_edits is confined too.
    let err = w
        .stage_edits(vec![FileEdit {
            path: base.join("evil2.txt"),
            new_content: b"x".to_vec(),
            expected_hash: None,
        }])
        .unwrap_err();
    assert_eq!(err.code, "CONFINE_ESCAPE", "{err}");

    // checkpoint() reads pre-images: confined as well.
    let err = w.checkpoint(&[base.join("evil3.txt")], 0).unwrap_err();
    assert_eq!(err.code, "CONFINE_ESCAPE", "{err}");

    // In-workspace writes still work through the confined writer.
    let p = work.join("ok.txt");
    let r = w
        .apply_edits(
            vec![FileEdit {
                path: p.clone(),
                new_content: b"v\n".to_vec(),
                expected_hash: None,
            }],
            0,
        )
        .unwrap();
    assert_eq!(r.files.len(), 1);
    assert_eq!(read(&p), "v\n");
}

#[test]
fn stage_and_checkpoint_ids_reject_traversal() {
    let dir = fresh_state("ids");
    let w = SafeWriter::new(dir).unwrap();
    let err = w.restore_checkpoint("../../nope").unwrap_err();
    assert_eq!(err.code, "SAFE_BAD_ID", "{err}");
    let err = w.apply_staged("../nope", 0).unwrap_err();
    assert_eq!(err.code, "SAFE_BAD_ID", "{err}");
    let err = w.restore_checkpoint("has space").unwrap_err();
    assert_eq!(err.code, "SAFE_BAD_ID", "{err}");
}

/// Startup recovery must be terminal: once a torn apply's checkpoint is
/// restored and journaled, a later start must not restore it again over an
/// edit made after the recovery.
#[test]
fn torn_apply_recovery_does_not_rerun_on_next_start() {
    let dir = fresh_state("recover-terminal");
    let file = dir.join("a.txt");
    write(&file, "v1");
    {
        let w = SafeWriter::new(dir.clone())
            .unwrap()
            .with_workspace_root(dir.clone());
        w.apply_edits(
            vec![FileEdit {
                path: file.clone(),
                new_content: b"v2".to_vec(),
                expected_hash: None,
            }],
            1,
        )
        .unwrap();
    }
    // Simulate a crash after the files were published but before commit:
    // drop the trailing commit entry (last line, so the hash chain holds).
    let journal = dir.join("safewrite.jsonl");
    let raw = read(&journal);
    let mut lines: Vec<&str> = raw.lines().collect();
    assert!(lines.last().unwrap().contains("\"commit\""), "{raw}");
    lines.pop();
    std::fs::write(&journal, format!("{}\n", lines.join("\n"))).unwrap();

    SafeWriter::new(dir.clone()).unwrap();
    assert_eq!(read(&file), "v1", "first start restores the pre-image");

    write(&file, "v3");
    SafeWriter::new(dir.clone()).unwrap();
    assert_eq!(
        read(&file),
        "v3",
        "a completed recovery must not restore again"
    );
}

/// A checkpoint pre-image that does not match its recorded hash is never
/// written back: before the fix a pre-image captured as empty (the second
/// read failed) silently replaced the user's file with nothing on
/// rollback (audit COR-04).
#[test]
fn restore_refuses_a_pre_image_that_does_not_match_its_hash() {
    let dir = fresh_state("ckpt-integrity");
    let p = dir.join("f.txt");
    write(&p, "precious\n");
    let w = SafeWriter::new(dir.clone()).unwrap();
    let cp = w.checkpoint(std::slice::from_ref(&p), 1).unwrap();
    // Damage the stored pre-image, as the old double-read could.
    let blob = dir
        .join("checkpoints")
        .join("objects")
        .join(&cp.files[0].blob);
    std::fs::write(&blob, b"").unwrap();
    write(&p, "edited\n");
    let err = w.restore_checkpoint(&cp.id).unwrap_err();
    assert_eq!(err.code, "SAFE_CHECKPOINT_CORRUPT");
    assert_eq!(
        read(&p),
        "edited\n",
        "a corrupt pre-image must not overwrite the file"
    );
}

/// A checkpoint records exactly the bytes it hashed.
#[test]
fn checkpoint_pre_image_matches_its_hash() {
    let dir = fresh_state("ckpt-hash");
    let p = dir.join("f.txt");
    write(&p, "content\n");
    let w = SafeWriter::new(dir.clone()).unwrap();
    let cp = w.checkpoint(std::slice::from_ref(&p), 1).unwrap();
    let blob = std::fs::read(
        dir.join("checkpoints")
            .join("objects")
            .join(&cp.files[0].blob),
    )
    .unwrap();
    assert_eq!(blob, b"content\n");
    // A standalone checkpoint has no recorded after-hash, so a later
    // change reads as a hand edit and restore refuses (SAFE_DIVERGED)
    // rather than overwriting it.
    write(&p, "changed\n");
    let err = w.restore_checkpoint(&cp.id).unwrap_err();
    assert_eq!(err.code, "SAFE_DIVERGED", "{err}");
    assert_eq!(read(&p), "changed\n");
    // Back at the pre-image, restore is a clean no-op write.
    write(&p, "content\n");
    w.restore_checkpoint(&cp.id).unwrap();
    assert_eq!(read(&p), "content\n");
}

/// A failed write removes its temp file instead of leaving litter.
#[test]
fn atomic_write_failure_leaves_no_temp_file() {
    let dir = fresh_state("atomic-fail");
    // The target is an existing directory: rename over it fails.
    let target = dir.join("is-a-dir");
    std::fs::create_dir_all(target.join("child")).unwrap();
    assert!(atomic_write(&target, b"x").is_err());
    let litter: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().contains(".tmp."))
        .collect();
    assert!(litter.is_empty(), "temp files left behind: {litter:?}");
}
