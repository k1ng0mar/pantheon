//! Behavioral / integration tests moved out of the crate per the test-hygiene policy.
//! Run with `cargo test -p pantheon-eval`.
use pantheon_tools::builtins::{register_builtins_with, BuiltinOptions};
use pantheon_tools::tools::ToolRegistry;

fn fresh(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "pantheon-builtins-{}-{}-{}",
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

#[test]
fn write_file_routes_through_safewrite_when_state_dir_given() {
    let work = fresh("work");
    let state = fresh("state");
    let p = work.join("f.txt");
    std::fs::write(&p, "v1\n").unwrap();
    let mut reg = ToolRegistry::new();
    register_builtins_with(
        &mut reg,
        BuiltinOptions {
            enable_terminal: true,
            enable_files: true,
            enable_ask_user: true,
            enable_plugins: true,
            enable_harness: true,
            data_dir: None,
            safewrite_state_dir: Some(state.clone()),
            workspace: Some(std::sync::Arc::new(
                pantheon_api::workspace::WorkspaceRoot::new(work.clone()),
            )),
            shell_child_hook: None,
            shell_env_hook: None,
            formatter: None,
            pty_manager: None,
        },
    );
    let out = reg
        .execute(
            "write_file",
            &format!(r#"{{"path":"{}","content":"v2\n"}}"#, p.display()),
        )
        .unwrap();
    assert!(out.contains("checkpoint="), "got: {out}");
    assert_eq!(std::fs::read_to_string(&p).unwrap(), "v2\n");
    // The checkpoint dir must now have a manifest for the file.
    let ckpts: Vec<_> = std::fs::read_dir(state.join("checkpoints"))
        .unwrap()
        .filter_map(|e| e.ok())
        .collect();
    assert!(!ckpts.is_empty());
}

#[test]
fn write_file_stale_check_rejects_mismatch() {
    let work = fresh("work-stale");
    let state = fresh("state-stale");
    let p = work.join("f.txt");
    std::fs::write(&p, "v1\n").unwrap();
    let mut reg = ToolRegistry::new();
    register_builtins_with(
        &mut reg,
        BuiltinOptions {
            enable_terminal: true,
            enable_files: true,
            enable_ask_user: true,
            enable_plugins: true,
            enable_harness: true,
            data_dir: None,
            safewrite_state_dir: Some(state.clone()),
            workspace: Some(std::sync::Arc::new(
                pantheon_api::workspace::WorkspaceRoot::new(work.clone()),
            )),
            shell_child_hook: None,
            shell_env_hook: None,
            formatter: None,
            pty_manager: None,
        },
    );
    // Pretend the file is still at "v0"; the safe path must reject.
    let err = reg
        .execute(
            "write_file",
            &format!(
                r#"{{"path":"{}","content":"v2\n","expected_hash":"deadbeef"}}"#,
                p.display()
            ),
        )
        .unwrap_err();
    // Safewrite errors are wrapped in TOOL_FS at the tool boundary.
    // The code on the wire is what callers test against.
    assert_eq!(err.code, "TOOL_FS");
    assert!(
        err.cause.contains("safewrite") || err.cause.contains("stale"),
        "cause should mention stale: {}",
        err.cause
    );
    assert_eq!(std::fs::read_to_string(&p).unwrap(), "v1\n");
}

#[test]
fn write_file_unsafe_fallback_when_no_state_dir() {
    let work = fresh("work-unsafe");
    let p = work.join("f.txt");
    let mut reg = ToolRegistry::new();
    register_builtins_with(
        &mut reg,
        BuiltinOptions {
            enable_terminal: true,
            enable_files: true,
            enable_ask_user: true,
            enable_plugins: true,
            enable_harness: true,
            data_dir: None,
            safewrite_state_dir: None,
            workspace: Some(std::sync::Arc::new(
                pantheon_api::workspace::WorkspaceRoot::new(work.clone()),
            )),
            shell_child_hook: None,
            shell_env_hook: None,
            formatter: None,
            pty_manager: None,
        },
    );
    let out = reg
        .execute(
            "write_file",
            &format!(r#"{{"path":"{}","content":"hi\n"}}"#, p.display()),
        )
        .unwrap();
    assert!(!out.contains("checkpoint="), "got: {out}");
    assert_eq!(std::fs::read_to_string(&p).unwrap(), "hi\n");
}

/// The shell tool resolves its own data dir's `[terminal]` section at call
/// time. Three arms of one contract:
/// - an explicit Direct config in the temp data dir runs the command and
///   returns its output;
/// - an absent config stays unconfigured - a refusal, never a silent
///   local run;
/// - a legacy sandbox env var is rejected outright even when a valid
///   Direct config is present; it must never be read as a fallback.
#[test]
fn shell_runs_only_through_an_explicit_terminal_config() {
    // Backend resolution reads PANTHEON_TERMINAL_BACKEND and rejects
    // legacy sandbox env vars, so pin the environment for these arms.
    // Env mutation is process-global and tests run on threads.
    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let saved_backend = std::env::var_os("PANTHEON_TERMINAL_BACKEND");
    let saved_fallback = std::env::var_os("PANTHEON_SANDBOX_FALLBACK");
    std::env::remove_var("PANTHEON_TERMINAL_BACKEND");
    std::env::remove_var("PANTHEON_SANDBOX_FALLBACK");
    let restore = || {
        match saved_backend {
            Some(v) => std::env::set_var("PANTHEON_TERMINAL_BACKEND", v),
            None => std::env::remove_var("PANTHEON_TERMINAL_BACKEND"),
        }
        match saved_fallback {
            Some(v) => std::env::set_var("PANTHEON_SANDBOX_FALLBACK", v),
            None => std::env::remove_var("PANTHEON_SANDBOX_FALLBACK"),
        }
    };

    let work = fresh("shell-direct");
    let data = fresh("shell-direct-data");
    std::fs::write(
        data.join("config.toml"),
        "[terminal]\nbackend = \"direct\"\n",
    )
    .unwrap();
    let args = serde_json::json!({ "command": "echo pantheon-direct-probe" }).to_string();
    let out = reg_with_data_dir(&work, &data)
        .execute("shell", &args)
        .expect("shell must run through the explicit Direct config");
    assert!(
        out.contains("pantheon-direct-probe"),
        "the command must actually have run, got {out:?}"
    );

    // No config in the data dir: unconfigured is a refusal, never an
    // implicit Direct run.
    let unconfigured_work = fresh("shell-unconfigured");
    let unconfigured_data = fresh("shell-unconfigured-data");
    let err = reg_with_data_dir(&unconfigured_work, &unconfigured_data)
        .execute("shell", &args)
        .expect_err("absent config must not silently run Direct");
    assert_eq!(err.code, "EXEC_BACKEND_UNCONFIGURED", "{err}");

    // A legacy sandbox opt-in is rejected even though the valid Direct
    // config from the first arm is still in place; it must never widen
    // into a fallback.
    std::env::set_var("PANTHEON_SANDBOX_FALLBACK", "allow");
    let err = reg_with_data_dir(&work, &data)
        .execute("shell", &args)
        .expect_err("legacy sandbox env must be rejected");
    restore();
    assert_eq!(err.code, "EXEC_LEGACY_CONFIG", "{err}");
}

fn reg_with_data_dir(work: &std::path::Path, data_dir: &std::path::Path) -> ToolRegistry {
    let mut reg = ToolRegistry::new();
    register_builtins_with(
        &mut reg,
        BuiltinOptions {
            enable_terminal: true,
            enable_files: true,
            enable_ask_user: true,
            enable_plugins: true,
            enable_harness: true,
            data_dir: Some(data_dir.to_path_buf()),
            safewrite_state_dir: None,
            workspace: Some(std::sync::Arc::new(
                pantheon_api::workspace::WorkspaceRoot::new(work.to_path_buf()),
            )),
            shell_child_hook: None,
            shell_env_hook: None,
            formatter: None,
            pty_manager: None,
        },
    );
    reg
}

fn reg_in(work: &std::path::Path) -> ToolRegistry {
    let mut reg = ToolRegistry::new();
    register_builtins_with(
        &mut reg,
        BuiltinOptions {
            enable_terminal: true,
            enable_files: true,
            enable_ask_user: true,
            enable_plugins: true,
            enable_harness: true,
            data_dir: None,
            safewrite_state_dir: None,
            workspace: Some(std::sync::Arc::new(
                pantheon_api::workspace::WorkspaceRoot::new(work.to_path_buf()),
            )),
            shell_child_hook: None,
            shell_env_hook: None,
            formatter: None,
            pty_manager: None,
        },
    );
    reg
}

#[test]
fn read_file_rejects_escape() {
    let work = fresh("confine-read");
    let reg = reg_in(&work);
    std::fs::write(work.join("ok.txt"), "fine\n").unwrap();
    // In-workspace read (absolute and relative) works.
    let out = reg
        .execute(
            "read_file",
            &format!(r#"{{"path":"{}"}}"#, work.join("ok.txt").display()),
        )
        .unwrap();
    assert!(out.contains("fine"), "got: {out}");
    let out = reg.execute("read_file", r#"{"path":"ok.txt"}"#).unwrap();
    assert!(out.contains("fine"), "got: {out}");
    // `..` escape is rejected.
    let err = reg
        .execute(
            "read_file",
            &format!(r#"{{"path":"{}"}}"#, work.join("../outside.txt").display()),
        )
        .unwrap_err();
    assert_eq!(err.code, "CONFINE_ESCAPE", "{err}");
    // list_dir is confined too.
    let err = reg
        .execute(
            "list_dir",
            &format!(r#"{{"path":"{}"}}"#, work.join("..").display()),
        )
        .unwrap_err();
    assert_eq!(err.code, "CONFINE_ESCAPE", "{err}");
    let out = reg
        .execute("list_dir", &format!(r#"{{"path":"{}"}}"#, work.display()))
        .unwrap();
    assert!(out.contains("ok.txt"), "got: {out}");
}

#[test]
fn write_file_rejects_deny_globs_and_escapes() {
    let work = fresh("confine-write");
    let state = fresh("confine-write-state");
    let mut reg = ToolRegistry::new();
    register_builtins_with(
        &mut reg,
        BuiltinOptions {
            enable_terminal: true,
            enable_files: true,
            enable_ask_user: true,
            enable_plugins: true,
            enable_harness: true,
            data_dir: None,
            safewrite_state_dir: Some(state),
            workspace: Some(std::sync::Arc::new(
                pantheon_api::workspace::WorkspaceRoot::new(work.clone()),
            )),
            shell_child_hook: None,
            shell_env_hook: None,
            formatter: None,
            pty_manager: None,
        },
    );
    // /etc/** is denied by glob even though the capability is granted.
    let err = reg
        .execute(
            "write_file",
            r#"{"path":"/etc/pantheon-confine-probe","content":"x"}"#,
        )
        .unwrap_err();
    assert_eq!(err.code, "CONFINE_DENIED", "{err}");
    // `..` escape is rejected.
    let err = reg
        .execute(
            "write_file",
            &format!(
                r#"{{"path":"{}","content":"x"}}"#,
                work.join("../evil.txt").display()
            ),
        )
        .unwrap_err();
    assert_eq!(err.code, "CONFINE_ESCAPE", "{err}");
    assert!(!work.join("../evil.txt").exists());
    // In-workspace write still works.
    let args = serde_json::json!({"path": work.join("w.txt"), "content": "v\n"}).to_string();
    let out = reg.execute("write_file", &args).unwrap();
    assert!(out.contains("checkpoint="), "got: {out}");
    assert_eq!(std::fs::read_to_string(work.join("w.txt")).unwrap(), "v\n");
}

#[test]
#[cfg(unix)]
fn read_file_rejects_symlink_escape() {
    let base = fresh("confine-link");
    let work = base.join("work");
    std::fs::create_dir_all(&work).unwrap();
    let secret = base.join("secret.txt");
    std::fs::write(&secret, "topsecret\n").unwrap();
    std::os::unix::fs::symlink(&secret, work.join("link")).unwrap();
    let reg = reg_in(&work);
    let err = reg
        .execute(
            "read_file",
            &format!(r#"{{"path":"{}"}}"#, work.join("link").display()),
        )
        .unwrap_err();
    assert_eq!(err.code, "CONFINE_ESCAPE", "{err}");
}
