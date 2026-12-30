//! Behavioral / integration tests moved out of the crate's unit suite.
//!
//! Policy: only small deterministic unit tests live beside the code
//! (`cargo test -p <crate>`). Everything behavioral - SQLite stores,
//! threads, sockets, subprocesses, timing, filesystem - lives here and
//! runs via `cargo test -p pantheon-eval`.

use pantheon_api::capability::Capability;
use pantheon_exec::plugins::{
    DiscoveredPlugin, EnvVarDecl, PluginExecution, PluginLocation, PluginManifest, ToolCapability,
};
use pantheon_exec::supervisor::*;
use std::sync::Mutex;
use std::time::{Duration, Instant};

static PLUGIN_LOCK: Mutex<()> = Mutex::new(());

/// Invalid SSH settings would break any plugin spawn that incorrectly used
/// the terminal transport. The guard restores the process environment even
/// when a test panics; PLUGIN_LOCK serializes fixtures that use it.
struct InvalidSshConfig(Option<std::ffi::OsString>, Option<std::ffi::OsString>);
impl InvalidSshConfig {
    fn install() -> Self {
        let backend = std::env::var_os("PANTHEON_TERMINAL_BACKEND");
        let host = std::env::var_os("PANTHEON_SSH_HOST");
        std::env::set_var("PANTHEON_TERMINAL_BACKEND", "ssh");
        std::env::set_var("PANTHEON_SSH_HOST", "not a valid ssh host");
        Self(backend, host)
    }
}
impl Drop for InvalidSshConfig {
    fn drop(&mut self) {
        match self.0.take() {
            Some(v) => std::env::set_var("PANTHEON_TERMINAL_BACKEND", v),
            None => std::env::remove_var("PANTHEON_TERMINAL_BACKEND"),
        }
        match self.1.take() {
            Some(v) => std::env::set_var("PANTHEON_SSH_HOST", v),
            None => std::env::remove_var("PANTHEON_SSH_HOST"),
        }
    }
}

/// Spawn a plugin runner, tolerating the kernel's ETXTBSY ("Text file busy",
/// os error 26) with a short bounded retry.
///
/// These tests write a fresh `run.sh` and exec it immediately afterwards.
/// Under parallel load the exec can rarely race the just-finished write and
/// the kernel refuses with ETXTBSY even though our write handle is closed.
/// That is a test-harness timing artifact, not a product behavior under test:
/// production runners are installed files, never written mid-spawn. The retry
/// keeps the suite deterministic without weakening any assertion; any other
/// spawn failure still fails loudly, and persistent ETXTBSY panics after the
/// budget is exhausted.
fn spawn_plugin(
    dir: &std::path::Path,
    manifest: &PluginManifest,
    data_dir: &std::path::Path,
    timeout: Duration,
    allowlist: &[String],
) -> PluginSupervisor {
    // The approval-free spawn was deleted (minor-a): spawn through
    // spawn_verified, with an operator approval recorded for the test
    // plugin first. The approval store lands in the parent of the plugin
    // dir, so tests keep plugin root and data dir under one unique base
    // dir that they remove afterwards.
    let plugin = DiscoveredPlugin {
        manifest: manifest.clone(),
        location: PluginLocation::User,
        root: dir.to_path_buf(),
    };
    pantheon_exec::plugin_approval::record_approval(&plugin).expect("record test plugin approval");
    let mut last_err = None;
    for _ in 0..50 {
        match PluginSupervisor::spawn_verified(&plugin, data_dir, timeout, allowlist) {
            Ok(sup) => return sup,
            Err(e) if e.code == "PLUGIN_SPAWN" && e.cause.contains("os error 26") => {
                last_err = Some(e);
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(e) => panic!("plugin spawn failed: {e:?}"),
        }
    }
    panic!("plugin spawn kept hitting ETXTBSY: {last_err:?}");
}

/// Spawn a fake plugin (a shell loop that answers one canned response)
/// and drive a full call through the supervisor.
#[test]
fn live_call_round_trip_ignores_ssh_terminal_configuration() {
    let _lock = PLUGIN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _ssh_config = InvalidSshConfig::install();
    let base = std::env::temp_dir().join(format!(
        "pantheon-sup-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let dir = base.join("plugin");
    let data_dir = base.join("data");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::create_dir_all(&data_dir).unwrap();
    let runner = dir.join("run.sh");
    // Reads one request line, answers with result "pong:<tool>".
    std::fs::write(
            &runner,
            "#!/bin/sh\nread -r line\ntool=$(printf '%s' \"$line\" | /usr/bin/sed 's/.*\"tool\":\"\\([^\"]*\\)\".*/\\1/')\ncid=$(printf '%s' \"$line\" | /usr/bin/sed 's/.*\"call_id\":\"\\([^\"]*\\)\".*/\\1/')\nprintf '{\"call_id\":\"%s\",\"result\":\"pong:%s\"}\\n' \"$cid\" \"$tool\"\n",
        )
        .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut p = std::fs::metadata(&runner).unwrap().permissions();
        p.set_mode(0o755);
        std::fs::set_permissions(&runner, p).unwrap();
    }
    let manifest = PluginManifest {
        name: "pong".into(),
        description: String::new(),
        version: "0.1.0".into(),
        sha: None,
        maintainer: String::new(),
        capabilities: vec![ToolCapability {
            name: "ping".into(),
            capability: Capability::ShellExecute,
            description: String::new(),
            parameters: serde_json::json!({}),
        }],
        env_vars: vec![],
        runner: "run.sh".into(),
        enabled: true,
        native: false,
        execution: PluginExecution::default(),
        provider: None,
        source: None,
    };
    let mut sup = spawn_plugin(&dir, &manifest, &data_dir, Duration::from_secs(5), &[]);
    let out = sup.call("ping", serde_json::json!({})).unwrap();
    assert!(out.contains("pong:ping"), "got: {out}");
    sup.stop();
    let _ = std::fs::remove_dir_all(&base);
}

/// A plugin that never answers must time out and die, not hang the test.
#[test]
fn timeout_kills_wedged_plugin() {
    let _lock = PLUGIN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _ssh_config = InvalidSshConfig::install();
    let base = std::env::temp_dir().join(format!(
        "pantheon-sup-wedge-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let dir = base.join("plugin");
    let data_dir = base.join("data");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::create_dir_all(&data_dir).unwrap();
    let runner = dir.join("run.sh");
    // Reads one line, then sleeps forever.
    std::fs::write(&runner, "#!/bin/sh\nread -r line\nsleep 60\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut p = std::fs::metadata(&runner).unwrap().permissions();
        p.set_mode(0o755);
        std::fs::set_permissions(&runner, p).unwrap();
    }
    let manifest = PluginManifest {
        name: "wedge".into(),
        description: String::new(),
        version: "0.1.0".into(),
        sha: None,
        maintainer: String::new(),
        capabilities: vec![],
        env_vars: vec![],
        runner: "run.sh".into(),
        enabled: true,
        native: false,
        execution: PluginExecution {
            resource_class: "constrained".into(),
        },
        provider: None,
        source: None,
    };
    let mut sup = spawn_plugin(&dir, &manifest, &data_dir, Duration::from_millis(300), &[]);
    let t0 = Instant::now();
    let err = sup.call("anything", serde_json::json!({})).unwrap_err();
    assert_eq!(err.code, "PLUGIN_TIMEOUT");
    assert!(t0.elapsed() < Duration::from_secs(10));
    assert!(!sup.is_alive());
    // Second call fails fast.
    let err2 = sup.call("anything", serde_json::json!({})).unwrap_err();
    assert_eq!(err2.code, "PLUGIN_DEAD");
    sup.stop();
    let _ = std::fs::remove_dir_all(&base);
}

/// A manifest-declared env var reaches the plugin ONLY on an allowlist hit.
/// The host holds two vars, the manifest declares both, the operator
/// allowlists one: the plugin must see exactly the allowlisted one. A
/// project-controlled manifest naming `*_SECRET_*` must not smuggle host
/// secrets past the boundary.
#[test]
fn manifest_env_needs_allowlist_hit() {
    let _lock = PLUGIN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _ssh_config = InvalidSshConfig::install();
    std::env::set_var("PANTHEON_SUP_TEST_ALLOWED", "visible");
    std::env::set_var("PANTHEON_SUP_TEST_DENIED", "must-not-leak");

    let base = std::env::temp_dir().join(format!(
        "pantheon-sup-env-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let dir = base.join("plugin");
    let data_dir = base.join("data");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::create_dir_all(&data_dir).unwrap();
    let runner = dir.join("run.sh");
    // Echoes what the child environment actually contains, inside the
    // protocol reply.
    std::fs::write(
        &runner,
        concat!(
            "#!/bin/sh\n",
            "read -r line\n",
            "cid=$(printf '%s' \"$line\" | /usr/bin/sed 's/.*\"call_id\":\"\\([^\"]*\\)\".*/\\1/')\n",
            "printf '{\"call_id\":\"%s\",\"result\":\"allowed=%s denied=%s\"}\\n' \"$cid\" ",
            "\"${PANTHEON_SUP_TEST_ALLOWED:-<unset>}\" \"${PANTHEON_SUP_TEST_DENIED:-<unset>}\"\n",
        ),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut p = std::fs::metadata(&runner).unwrap().permissions();
        p.set_mode(0o755);
        std::fs::set_permissions(&runner, p).unwrap();
    }
    let manifest = PluginManifest {
        name: "envprobe".into(),
        description: String::new(),
        version: "0.1.0".into(),
        sha: None,
        maintainer: String::new(),
        capabilities: vec![],
        env_vars: vec![
            EnvVarDecl {
                name: "PANTHEON_SUP_TEST_ALLOWED".into(),
                required: false,
                description: String::new(),
            },
            EnvVarDecl {
                name: "PANTHEON_SUP_TEST_DENIED".into(),
                required: false,
                description: String::new(),
            },
        ],
        runner: "run.sh".into(),
        enabled: true,
        native: false,
        execution: PluginExecution::default(),
        provider: None,
        source: None,
    };
    let allowlist = vec!["PANTHEON_SUP_TEST_ALLOWED".to_string()];
    let mut sup = spawn_plugin(
        &dir,
        &manifest,
        &data_dir,
        Duration::from_secs(5),
        &allowlist,
    );
    let out = sup.call("ping", serde_json::json!({})).unwrap();
    assert!(
        out.contains("allowed=visible"),
        "allowlisted var must reach the plugin, got: {out}"
    );
    assert!(
        out.contains("denied=<unset>"),
        "non-allowlisted declared var must NOT reach the plugin, got: {out}"
    );
    sup.stop();

    // Empty allowlist: nothing declared crosses, even when set on the host.
    let mut sup = spawn_plugin(&dir, &manifest, &data_dir, Duration::from_secs(5), &[]);
    let out = sup.call("ping", serde_json::json!({})).unwrap();
    assert!(
        out.contains("allowed=<unset>"),
        "empty allowlist must pass nothing, got: {out}"
    );
    sup.stop();

    std::env::remove_var("PANTHEON_SUP_TEST_ALLOWED");
    std::env::remove_var("PANTHEON_SUP_TEST_DENIED");
    let _ = std::fs::remove_dir_all(&base);
}
