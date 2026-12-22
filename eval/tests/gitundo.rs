//! Git-based undo: repo-level snapshots + restore, backed by a real git
//! repo in a temp dir. These tests actually run `git`, so they exercise
//! the real snapshot/patch/reverse-apply path.
use pantheon_exec::gitundo::{repo_root, GitUndo};
use pantheon_tools::gitundo_tools::{register_gitundo_with, GitUndoOptions};
use pantheon_tools::tools::ToolRegistry;
use pantheon_tools::worktree_tools::register_worktrees_with_root;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

fn tempdir() -> tempfile::TempDir {
    tempfile::tempdir().expect("tempdir")
}

fn git(repo: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(repo)
        .args(args)
        .output()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn init_repo(dir: &Path) {
    git(dir, &["init", "-q"]);
    git(dir, &["config", "user.email", "t@pantheon.local"]);
    git(dir, &["config", "user.name", "pantheon"]);
    // A first commit so HEAD exists (undo diffs against HEAD).
    std::fs::write(dir.join("README.md"), "# root\n").unwrap();
    git(dir, &["add", "."]);
    git(dir, &["commit", "-q", "-m", "init"]);
}

#[test]
fn repo_root_finds_git_repo() {
    let dir = tempdir();
    let d = dir.path();
    let _ = std::fs::write(d.join("x"), "1");
    init_repo(d);
    let root = repo_root(d).expect("should find a repo");
    assert!(root.exists());

    // A plain directory with no repo returns None.
    let empty_dir = tempdir();
    let empty = empty_dir.path();
    let _ = std::fs::write(empty.join("y"), "1");
    std::thread::sleep(Duration::from_millis(5));
    assert!(repo_root(empty).is_none(), "non-repo should be None");
}

#[test]
fn snapshot_then_restore_roundtrip() {
    let dir = tempdir();
    let d = dir.path();
    std::fs::write(d.join("base.txt"), "original\n").unwrap();
    std::fs::write(d.join("old.txt"), "stay\n").unwrap();
    init_repo(d);

    let state = d.join("state");
    let undo = GitUndo::new(state.clone(), d.to_path_buf()).expect("init");

    // 1. Pre-batch the tree already has pending work (uncommitted). The
    //    snapshot captures this exact dirty state so it can be restored.
    std::fs::write(d.join("base.txt"), "original\nwork-so-far\n").unwrap();
    let point = undo.snapshot("before batch").expect("snapshot");
    assert!(
        point.changed_files.iter().any(|f| f == "base.txt"),
        "snapshot records the pending change, got {:?}",
        point.changed_files
    );

    // 2. The agent batch then runs: more changes + a deletion + a new file.
    std::fs::write(d.join("base.txt"), "original\nwork-so-far\nmore\n").unwrap();
    let _ = std::fs::remove_file(d.join("old.txt"));
    std::fs::write(d.join("new.txt"), "brand new\n").unwrap();

    // 3. The batch extended the snapshot content, so the stored patch
    //    cannot apply. Restore refuses rather than checking the snapshot
    //    out over the tree: a checkout fallback would silently overwrite
    //    hand edits and delete hand-added untracked files. The tree is
    //    left exactly as it was.
    let err = undo.restore(&point).expect_err("diverged tree must refuse");
    assert_eq!(err.code, "UNDO_FAIL", "{err}");
    assert_eq!(
        std::fs::read_to_string(d.join("base.txt")).unwrap(),
        "original\nwork-so-far\nmore\n",
        "refused restore must not touch the tree"
    );
    assert!(
        !d.join("old.txt").exists(),
        "refused restore must not touch the tree"
    );
    assert!(
        d.join("new.txt").exists(),
        "refused restore must not touch the tree"
    );

    // 4. Back at the base the patch was cut against, restore applies it
    //    and the tree returns to the snapshot state.
    git(d, &["checkout", "--", "base.txt", "old.txt"]);
    std::fs::remove_file(d.join("new.txt")).unwrap();
    let res = undo.restore(&point).expect("restore at base");
    assert!(res.via_patch, "clean base must take the patch path");
    assert_eq!(
        std::fs::read_to_string(d.join("base.txt")).unwrap(),
        "original\nwork-so-far\n",
        "base.txt should revert to the snapshot content"
    );
    assert!(d.join("old.txt").exists(), "old.txt stays present");
}

#[test]
fn list_and_delete_undo_points() {
    let dir = tempdir();
    let d = dir.path();
    std::fs::write(d.join("a"), "1\n").unwrap();
    init_repo(d);

    let state = d.join("state");
    let undo = GitUndo::new(state.clone(), d.to_path_buf()).expect("init");
    std::fs::write(d.join("a"), "1\n2\n").unwrap();
    let p1 = undo.snapshot("one").expect("snapshot 1");
    std::thread::sleep(Duration::from_millis(10));
    std::fs::write(d.join("a"), "1\n2\n3\n").unwrap();
    let p2 = undo.snapshot("two").expect("snapshot 2");

    let all = undo.list().expect("list");
    assert!(all.len() >= 2, "both snapshots listed, got {}", all.len());
    // Newest first.
    assert!(all[0].created_ms >= all[1].created_ms);

    assert_ne!(p1.id, p2.id);
    undo.delete(&p1).expect("delete p1");
    let after = undo.list().expect("list after delete");
    assert!(
        !after.iter().any(|p| p.id == p1.id),
        "deleted point should be gone"
    );
}

#[test]
fn corrupt_patch_is_rejected() {
    let dir = tempdir();
    let d = dir.path();
    std::fs::write(d.join("a"), "1\n").unwrap();
    init_repo(d);

    let state = d.join("state");
    let undo = GitUndo::new(state.clone(), d.to_path_buf()).expect("init");
    std::fs::write(d.join("a"), "1\n2\n").unwrap();
    let point = undo.snapshot("x").expect("snapshot");

    // Tamper with the stored patch on disk.
    let patch_file = state.join("git_undo").join(&point.patch_path);
    std::fs::write(&patch_file, "garbage not a real patch\n").unwrap();

    let res = undo.restore(&point);
    let err = res.expect_err("tampered patch must fail integrity");
    assert_eq!(err.code, "UNDO_CORRUPT");
}

#[test]
fn linked_worktree_session_can_snapshot_and_list_worktrees() {
    let dir = tempdir();
    let main = dir.path().join("main");
    std::fs::create_dir_all(&main).unwrap();
    init_repo(&main);
    let linked = dir.path().join("linked");
    git(
        &main,
        &[
            "worktree",
            "add",
            "-q",
            linked.to_str().unwrap(),
            "-b",
            "linked",
        ],
    );

    let state = dir.path().join("state");
    let mut reg = ToolRegistry::new();
    register_gitundo_with(
        &mut reg,
        GitUndoOptions {
            state_dir: state.join("git_undo"),
            repo_dir: Some(linked.clone()),
            workspace_root: Some(linked.clone()),
        },
    );
    register_worktrees_with_root(&mut reg, state.clone(), Some(linked.clone()));

    std::fs::write(linked.join("README.md"), "# linked\n").unwrap();
    let snap = reg
        .execute("gitundo.snapshot", r#"{"label":"linked"}"#)
        .expect("linked worktree snapshot");
    assert!(snap.contains("undo_"), "snapshot response: {snap}");
    let list = reg
        .execute("worktree.list", "{}")
        .expect("linked worktree list");
    assert!(
        list.contains(linked.to_str().unwrap()),
        "linked worktree missing from list: {list}"
    );
    assert!(
        list.contains(main.to_str().unwrap()),
        "main worktree missing from list: {list}"
    );
}

#[test]
fn subdirectory_workspace_snapshot_is_scoped_to_workspace() {
    let dir = tempdir();
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(repo.join("sub")).unwrap();
    init_repo(&repo);
    std::fs::write(repo.join("sub/a.txt"), "one\n").unwrap();
    git(&repo, &["add", "sub/a.txt"]);
    git(&repo, &["commit", "-qm", "sub base"]);

    let workspace = repo.join("sub");
    let state = dir.path().join("state");
    let undo = GitUndo::new_confined(state, workspace.clone(), workspace.clone())
        .expect("confined subdirectory undo");

    std::fs::write(repo.join("sub/a.txt"), "dirty\n").unwrap();
    std::fs::write(repo.join("README.md"), "outside\n").unwrap();
    git(&repo, &["add", "README.md"]);
    let point = undo.snapshot("subdir").expect("snapshot");
    assert_eq!(point.changed_files, vec!["sub/a.txt".to_string()]);
    let status = git(&repo, &["status", "--porcelain"]);
    assert!(
        status.contains("M  README.md"),
        "outside staged change must be preserved: {status}"
    );
    assert!(
        status.contains(" M sub/a.txt"),
        "workspace change must remain unstaged: {status}"
    );

    std::fs::write(repo.join("sub/a.txt"), "one\n").unwrap();
    let res = undo.restore(&point).expect("restore");
    assert!(res.via_patch);
    assert_eq!(
        std::fs::read_to_string(repo.join("sub/a.txt")).unwrap(),
        "dirty\n"
    );
    assert_eq!(
        std::fs::read_to_string(repo.join("README.md")).unwrap(),
        "outside\n"
    );
}

#[test]
fn empty_subdirectory_workspace_snapshot_succeeds() {
    let dir = tempdir();
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(repo.join("sub")).unwrap();
    init_repo(&repo);
    std::fs::write(repo.join(".gitignore"), "sub/ignored.txt\n").unwrap();
    git(&repo, &["add", ".gitignore"]);
    git(&repo, &["commit", "-qm", "ignore"]);

    let workspace = repo.join("sub");
    let state = dir.path().join("state");
    let undo = GitUndo::new_confined(state, workspace.clone(), workspace.clone())
        .expect("confined subdirectory undo");

    std::fs::write(repo.join("README.md"), "outside\n").unwrap();
    git(&repo, &["add", "README.md"]);
    let point = undo.snapshot("empty").expect("empty snapshot");
    assert!(point.changed_files.is_empty());
    let status = git(&repo, &["status", "--porcelain"]);
    assert!(
        status.contains("M  README.md"),
        "outside staged change must be preserved: {status}"
    );
    let res = undo.restore(&point).expect("restore empty snapshot");
    assert_eq!(res.restored_files, 0);

    std::fs::write(workspace.join("ignored.txt"), "ignored\n").unwrap();
    let point = undo
        .snapshot("ignored only")
        .expect("ignored-only snapshot");
    assert!(point.changed_files.is_empty());
    undo.restore(&point).expect("restore ignored-only snapshot");
}
