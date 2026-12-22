//! Remote imports cannot smuggle git options or local transports
//! (audit SEC-12, SEC-13).

use pantheon_exec::plugins::is_full_commit_sha;

#[test]
fn catalog_sha_must_be_a_full_commit_id() {
    assert!(is_full_commit_sha(
        "0123456789abcdef0123456789abcdef01234567"
    ));
    assert!(!is_full_commit_sha("--upload-pack=touch /tmp/pwned"));
    assert!(!is_full_commit_sha("main"));
    assert!(!is_full_commit_sha("0123456"));
}

#[test]
fn skill_repo_import_refuses_option_and_local_transport_urls() {
    let dir = tempfile::tempdir().unwrap();
    let sentinel = dir.path().join("sec12-sentinel");
    let sentinel_path = sentinel.to_string_lossy().into_owned();
    for repo in [
        format!("--upload-pack=touch {sentinel_path}"),
        format!("ext::sh -c touch% {sentinel_path}"),
        "file:///etc".to_string(),
        "/etc".to_string(),
        "http://example.com/repo.git".to_string(),
    ] {
        let e = pantheon_exec::skills::import_skills_from_repo(dir.path(), &repo, None)
            .expect_err(&repo);
        assert_eq!(e.code, "SKILL_REPO_URL", "{repo}: {e:?}");
    }
    assert!(
        !sentinel.exists(),
        "a refused repo URL must not run its shell"
    );
}
