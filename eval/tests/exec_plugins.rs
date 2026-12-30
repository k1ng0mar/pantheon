//! Behavioral / integration tests moved out of the crate's unit suite.
//!
//! Policy: only small deterministic unit tests live beside the code
//! (`cargo test -p <crate>`). Everything behavioral - SQLite stores,
//! threads, sockets, subprocesses, timing, filesystem - lives here and
//! runs via `cargo test -p pantheon-eval`.

use pantheon_api::capability::Capability;
use pantheon_exec::plugins::*;
use std::path::Path;
use tempfile::tempdir;

/// Discovery also returns the bundled first-party plugins seeded
/// into the data dir, so tests select the plugin they wrote by name
/// rather than assuming it is the only (or first) hit.
fn only_plugin<'a>(found: &'a [DiscoveredPlugin], name: &str) -> &'a DiscoveredPlugin {
    found
        .iter()
        .find(|p| p.manifest.name == name)
        .unwrap_or_else(|| panic!("plugin {name} not discovered"))
}

#[test]
fn discover_finds_user_plugin() {
    let d = tempdir().unwrap();
    let data = d.path().join("data");
    let plugins = data.join("plugins");
    std::fs::create_dir_all(&plugins).unwrap();
    write_plugin(
        &plugins,
        "demo",
        "run.sh",
        vec![ToolCapability {
            name: "demo_ping".into(),
            capability: Capability::ShellExecute,
            description: "ping".into(),
            parameters: serde_json::json!({}),
        }],
    );
    let found = discover_plugins(&data, d.path());
    let demo = only_plugin(&found, "demo");
    assert_eq!(demo.location, PluginLocation::User);
}

#[test]
fn manifest_with_key_is_rejected_fail_closed() {
    // A top-level `key` in a user manifest must never load: serde
    // would otherwise silently ignore it while the credential sits in
    // a shareable file. The error must point at the secrets broker.
    let err = parse_manifest("name: keyed\nkey: sk-live-secret\n")
        .expect_err("a manifest `key` must be rejected");
    assert!(
        err.to_string().contains("secrets broker"),
        "error must point the user to the secrets broker: {err}"
    );
    let ok = parse_manifest("name: plain\nenabled: false\n").expect("keyless manifest parses");
    assert_eq!(ok.name, "plain");
    // And through discovery: the keyed plugin is never discovered.
    let d = tempdir().unwrap();
    let data = d.path().join("data");
    let plugins = data.join("plugins").join("keyed");
    std::fs::create_dir_all(&plugins).unwrap();
    std::fs::write(
        plugins.join("manifest.yaml"),
        "name: keyed\nkey: sk-live-secret\n",
    )
    .unwrap();
    let found = discover_plugins(&data, d.path());
    assert!(
        found.iter().all(|p| p.manifest.name != "keyed"),
        "a keyed plugin must never be discovered"
    );
}

#[test]
fn legacy_sandbox_manifest_is_rejected_by_parser_and_direct_serde() {
    let legacy = concat!(
        "name: legacy\n",
        "sandbox:\n",
        "  level: very_high\n",
        "  network: true\n",
        "  writable_paths: [plugin_work]\n",
        "  allow_direct_fallback: true\n",
    );
    let err = parse_manifest(legacy).expect_err("legacy sandbox must be rejected");
    assert_eq!(err.code, "PLUGIN_MANIFEST_SANDBOX_REMOVED");
    assert!(err.cause.contains("execution.resource_class"));

    // Bundled/external callers sometimes deserialize directly. The legacy key
    // must not disappear silently through Serde on those paths either.
    let direct = serde_yaml::from_str::<PluginManifest>(legacy)
        .expect_err("direct deserialization must reject legacy sandbox");
    assert!(direct
        .to_string()
        .contains("PLUGIN_MANIFEST_SANDBOX_REMOVED"));

    // Presence, not the legacy value, is what is forbidden.
    for text in [
        "name: legacy\nsandbox: null\n",
        "name: legacy\nsandbox: {}\n",
    ] {
        assert_eq!(
            parse_manifest(text).unwrap_err().code,
            "PLUGIN_MANIFEST_SANDBOX_REMOVED"
        );
        assert!(serde_yaml::from_str::<PluginManifest>(text).is_err());
    }

    let d = tempdir().unwrap();
    let data = d.path().join("data");
    let plugins = data.join("plugins").join("legacy");
    std::fs::create_dir_all(&plugins).unwrap();
    std::fs::write(plugins.join("manifest.yaml"), legacy).unwrap();
    let found = discover_plugins(&data, d.path());
    assert!(found.iter().all(|p| p.manifest.name != "legacy"));
}

#[test]
fn execution_resource_class_defaults_round_trips_and_validates() {
    let default = parse_manifest("name: plain\nfuture_field: retained-as-unknown\n")
        .expect("default execution and unknown fields parse");
    assert_eq!(default.execution.resource_class, "standard");

    let constrained = parse_manifest("name: tight\nexecution:\n  resource_class: constrained\n")
        .expect("constrained execution parses");
    assert_eq!(constrained.execution.resource_class, "constrained");
    let yaml = serde_yaml::to_string(&constrained).unwrap();
    assert!(yaml.contains("execution:"));
    assert!(yaml.contains("resource_class: constrained"));
    assert!(!yaml.contains("sandbox:"));
    let round_trip: PluginManifest = serde_yaml::from_str(&yaml).unwrap();
    assert_eq!(round_trip, constrained);

    let err = parse_manifest("name: bad\nexecution:\n  resource_class: very_high\n")
        .expect_err("legacy level names are not resource classes");
    assert_eq!(err.code, "PLUGIN_MANIFEST_EXECUTION");
}

#[test]
fn discover_ignores_dirs_without_manifest() {
    let d = tempdir().unwrap();
    let data = d.path().join("data");
    let plugins = data.join("plugins");
    std::fs::create_dir_all(&plugins).unwrap();
    std::fs::create_dir_all(plugins.join("no-manifest")).unwrap();
    let found = discover_plugins(&data, d.path());
    assert!(
        found.iter().all(|p| p.root != plugins.join("no-manifest")),
        "a directory without a manifest is never discovered as a plugin"
    );
}

#[test]
fn verify_rejects_missing_runner() {
    let d = tempdir().unwrap();
    let data = d.path().join("data");
    let plugins = data.join("plugins");
    std::fs::create_dir_all(&plugins).unwrap();
    write_plugin(&plugins, "bad", "run.sh", vec![]);
    // Delete the runner file after creation.
    std::fs::remove_file(plugins.join("bad").join("run.sh")).unwrap();
    let found = discover_plugins(&data, d.path());
    let plugin = only_plugin(&found, "bad");
    pantheon_exec::plugin_approval::record_approval(plugin).unwrap();
    let err = verify_plugin(plugin).unwrap_err();
    assert_eq!(err.code, "PLUGIN_NO_RUNNER");
}

#[test]
fn verify_rejects_missing_shebang() {
    let d = tempdir().unwrap();
    let data = d.path().join("data");
    let plugins = data.join("plugins");
    std::fs::create_dir_all(&plugins).unwrap();
    write_plugin(&plugins, "noshebang", "run.sh", vec![]);
    // Remove shebang line.
    let p = plugins.join("noshebang").join("run.sh");
    std::fs::write(&p, "echo no shebang").unwrap();
    let found = discover_plugins(&data, d.path());
    let plugin = only_plugin(&found, "noshebang");
    pantheon_exec::plugin_approval::record_approval(plugin).unwrap();
    let err = verify_plugin(plugin).unwrap_err();
    assert_eq!(err.code, "PLUGIN_NO_SHEBANG");
}

#[test]
fn verify_rejects_missing_required_env() {
    let d = tempdir().unwrap();
    let data = d.path().join("data");
    let plugins = data.join("plugins");
    std::fs::create_dir_all(&plugins).unwrap();
    write_plugin(&plugins, "envcheck", "run.sh", vec![]);
    // Patch the manifest to require an env var.
    let p = plugins.join("envcheck");
    std::fs::write(
            p.join("manifest.yaml"),
            "name: envcheck\ndescription: ''\nversion: '0.1.0'\nrunner: run.sh\nenv_vars:\n  - name: MY_API_KEY\n    required: true\n",
        )
        .unwrap();
    // Ensure MY_API_KEY is not in the environment.
    std::env::remove_var("MY_API_KEY");
    let found = discover_plugins(&data, d.path());
    let plugin = only_plugin(&found, "envcheck");
    pantheon_exec::plugin_approval::record_approval(plugin).unwrap();
    let err = verify_plugin(plugin).unwrap_err();
    assert_eq!(err.code, "PLUGIN_MISSING_ENV");
}

#[test]
fn verify_rejects_unapproved_plugin() {
    // The privilege gate itself: a third-party plugin with no recorded
    // approval is refused with PLUGIN_NOT_APPROVED, even with a valid runner.
    let d = tempdir().unwrap();
    let data = d.path().join("data");
    let plugins = data.join("plugins");
    std::fs::create_dir_all(&plugins).unwrap();
    write_plugin(&plugins, "shady", "run.sh", vec![]);
    let found = discover_plugins(&data, d.path());
    let err = verify_plugin(only_plugin(&found, "shady")).unwrap_err();
    assert_eq!(err.code, "PLUGIN_NOT_APPROVED");
}

#[test]
fn tool_allowed_filters_by_capability() {
    let d = tempdir().unwrap();
    let data = d.path().join("data");
    let plugins = data.join("plugins");
    std::fs::create_dir_all(&plugins).unwrap();
    write_plugin(
        &plugins,
        "capprod",
        "run.sh",
        vec![ToolCapability {
            name: "safe_read".into(),
            capability: Capability::ShellExecute,
            description: "s".into(),
            parameters: serde_json::json!({}),
        }],
    );
    let found = discover_plugins(&data, d.path());
    let plugin = only_plugin(&found, "capprod");
    // default policy denies everything.
    let policy = pantheon_api::capability::Policy::default();
    assert!(!tool_allowed(plugin, "safe_read", &policy));
    let coder = pantheon_api::capability::Policy::baseline();
    assert!(tool_allowed(plugin, "safe_read", &coder));
}

#[test]
fn verify_rejects_dotdot_runner() {
    let d = tempdir().unwrap();
    for bad in ["../evil.sh", "sub/../../evil.sh"] {
        let plugin = plugin_with_runner(d.path(), bad);
        approve_runner_fixture(d.path(), &plugin);
        let err = verify_plugin(&plugin).unwrap_err();
        assert_eq!(err.code, "PLUGIN_UNSAFE_RUNNER", "{bad:?}");
    }
}

#[cfg(windows)]
#[test]
fn verify_rejects_dotdot_runner_windows_separator() {
    // On Windows `\` is a path separator, so `..\evil.sh` is a traversal.
    let d = tempdir().unwrap();
    let err = verify_plugin(&plugin_with_runner(d.path(), "..\\evil.sh")).unwrap_err();
    assert_eq!(err.code, "PLUGIN_UNSAFE_RUNNER");
}

#[test]
fn verify_rejects_absolute_runner() {
    let d = tempdir().unwrap();
    let plugin = plugin_with_runner(d.path(), "/bin/sh");
    approve_runner_fixture(d.path(), &plugin);
    let err = verify_plugin(&plugin).unwrap_err();
    assert_eq!(err.code, "PLUGIN_UNSAFE_RUNNER");
}

#[test]
fn verify_rejects_empty_runner() {
    let d = tempdir().unwrap();
    for bad in ["", "   "] {
        let plugin = plugin_with_runner(d.path(), bad);
        approve_runner_fixture(d.path(), &plugin);
        let err = verify_plugin(&plugin).unwrap_err();
        assert_eq!(err.code, "PLUGIN_UNSAFE_RUNNER", "{bad:?}");
    }
}

#[cfg(unix)]
#[test]
fn verify_rejects_symlinked_runner_escape() {
    // The runner is a relative symlink pointing outside the plugin dir:
    // the lexical check passes, the canonical containment check must not.
    let d = tempdir().unwrap();
    let plugin = plugin_with_runner(d.path(), "link.sh");
    std::os::unix::fs::symlink("/bin/true", plugin.root.join("link.sh")).unwrap();
    approve_runner_fixture(d.path(), &plugin);
    let err = verify_plugin(&plugin).unwrap_err();
    assert_eq!(err.code, "PLUGIN_UNSAFE_RUNNER");
}

#[test]
fn verify_accepts_nested_relative_runner() {
    let d = tempdir().unwrap();
    let plugin = plugin_with_runner(d.path(), "bin/run.sh");
    std::fs::create_dir_all(plugin.root.join("bin")).unwrap();
    std::fs::write(
        plugin.root.join("bin").join("run.sh"),
        "#!/bin/sh\necho hi\n",
    )
    .unwrap();
    approve_runner_fixture(d.path(), &plugin);
    let out = verify_plugin(&plugin).unwrap();
    // verify_plugin returns the CANONICAL runner path (symlinks resolved):
    // the containment proof is about this path, so it is the only safe
    // exec target.
    assert_eq!(
        out,
        plugin
            .root
            .canonicalize()
            .unwrap()
            .join("bin")
            .join("run.sh")
    );
}

fn write_plugin(dir: &Path, name: &str, runner: &str, caps: Vec<ToolCapability>) {
    let p = dir.join(name);
    std::fs::create_dir_all(&p).unwrap();
    let manifest = PluginManifest {
        name: name.to_string(),
        description: "test".into(),
        version: "0.1.0".into(),
        sha: None,
        maintainer: "".into(),
        capabilities: caps,
        env_vars: vec![],
        runner: runner.into(),
        enabled: false,
        native: false,
        execution: PluginExecution::default(),
        provider: None,
        source: None,
    };
    std::fs::write(
        p.join("manifest.yaml"),
        serde_yaml::to_string(&manifest).unwrap(),
    )
    .unwrap();
    if !runner.is_empty() {
        std::fs::write(p.join(runner), "#!/bin/sh\necho hi\n").unwrap();
    }
}

/// Runner-safety tests must pass the approval gate to reach the
/// runner checks: a hand-written fixture dir under `bundled/` is
/// path-bundled but NOT canonical-bundled (registry-verified), so it
/// no longer skips approval. Record a real approval for the fixture
/// bytes after all fixture files are written, before verifying.
fn approve_runner_fixture(d: &Path, plugin: &DiscoveredPlugin) {
    pantheon_api::approval::record_approval_for(d, "t", "0.1.0", &plugin.root).unwrap();
}

fn plugin_with_runner(root: &Path, runner: &str) -> DiscoveredPlugin {
    // Bundled-path location (see approve_runner_fixture: callers
    // record a real approval for the fixture bytes).
    let proot = root.join("bundled").join("t");
    std::fs::create_dir_all(&proot).unwrap();
    DiscoveredPlugin {
        manifest: PluginManifest {
            name: "t".into(),
            description: String::new(),
            version: "0.1.0".into(),
            sha: None,
            maintainer: String::new(),
            capabilities: vec![],
            env_vars: vec![],
            runner: runner.into(),
            enabled: false,
            native: false,
            execution: PluginExecution::default(),
            provider: None,
            source: None,
        },
        location: PluginLocation::User,
        root: proot,
    }
}
