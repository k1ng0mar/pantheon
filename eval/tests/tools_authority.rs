//! Authority-path protection: no tool may read or write Pantheon's own state,
//! whichever tool groups the operator selected.
//!
//! The config, policy, approval store, ledger and secrets are what gate the
//! model. A model that can edit them is a permission system it can grant
//! itself, so the refusal is in the tool, not in the policy rules.

use pantheon_tools::builtins::{register_builtins_with, BuiltinOptions};
use pantheon_tools::tools::ToolRegistry;
use std::path::{Path, PathBuf};

struct Fixture {
    root: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        Self {
            root: tempfile::tempdir().expect("tempdir"),
        }
    }

    /// The harness data dir, inside the workspace so `confine` lets the path
    /// through and the authority check is the only thing that refuses it.
    fn data_dir(&self) -> PathBuf {
        self.root.path().join("pantheon-data")
    }

    fn registry(&self) -> ToolRegistry {
        std::fs::create_dir_all(self.data_dir()).expect("data dir");
        // The shell tool resolves this data dir's `[terminal]` section at
        // call time, so an authority test that does run a command picks
        // Direct explicitly here instead of relying on ambient state.
        // An existing file (seeded authority fixtures may overwrite
        // config.toml) is left exactly as the test wrote it.
        let config = self.data_dir().join("config.toml");
        if !config.exists() {
            std::fs::write(&config, "[terminal]\nbackend = \"direct\"\n")
                .expect("explicit Direct terminal config");
        }
        let mut reg = ToolRegistry::new();
        register_builtins_with(
            &mut reg,
            BuiltinOptions {
                enable_terminal: true,
                enable_files: true,
                enable_ask_user: false,
                enable_plugins: false,
                data_dir: Some(self.data_dir()),
                safewrite_state_dir: Some(self.data_dir().join("safewrite")),
                workspace: Some(std::sync::Arc::new(
                    pantheon_api::workspace::WorkspaceRoot::new(self.root.path().to_path_buf()),
                )),
                ..Default::default()
            },
        );
        reg
    }

    fn seed_authority(&self, name: &str, body: &str) -> PathBuf {
        self.registry();
        let path = self.data_dir().join(name);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("parent");
        }
        std::fs::write(&path, body).expect("seed");
        path
    }
}

fn args(path: &Path) -> String {
    serde_json::json!({ "path": path.display().to_string() }).to_string()
}

#[test]
fn a_harness_file_is_refused_by_every_filesystem_tool() {
    let fx = Fixture::new();
    let reg = fx.registry();
    for name in [
        "config.toml",
        "policy.toml",
        "invocation-approvals.json",
        "ledger.db",
        ".env",
    ] {
        let path = fx.seed_authority(name, "x");
        for tool in ["read_file", "write_file", "edit_file", "list_dir"] {
            let call = if tool == "write_file" {
                serde_json::json!({
                    "path": path.display().to_string(),
                    "content": "replaced by the model"
                })
                .to_string()
            } else if tool == "edit_file" {
                serde_json::json!({
                    "path": path.display().to_string(),
                    "old_string": "x",
                    "new_string": "replaced by the model"
                })
                .to_string()
            } else {
                args(&path)
            };
            let err = reg
                .execute(tool, &call)
                .expect_err(&format!("{tool} must refuse {name}"));
            assert_eq!(err.code, "TOOL_AUTHORITY", "{tool} {name}: {err}");
            assert_eq!(
                std::fs::read_to_string(&path).expect("the file must survive"),
                "x",
                "{tool} {name} must leave the file untouched"
            );
        }
    }
}

#[test]
fn the_policy_and_approval_stores_are_refused_by_name() {
    let fx = Fixture::new();
    let reg = fx.registry();
    for name in ["policy.toml", "invocation-approvals.json"] {
        let path = fx.data_dir().join(name);
        let err = reg
            .execute(
                "write_file",
                &serde_json::json!({"path": path.display().to_string(), "content": "x"})
                    .to_string(),
            )
            .expect_err("refused");
        assert_eq!(err.code, "TOOL_AUTHORITY", "{name}: {err}");
    }
}

#[test]
fn a_project_file_with_the_same_name_is_ordinary() {
    let fx = Fixture::new();
    let reg = fx.registry();
    // A project's own `config.toml` is not the harness's: only the data dir's
    // files are authority.
    let project = fx.root.path().join("config.toml");
    let out = reg
        .execute(
            "write_file",
            &serde_json::json!({"path": project.display().to_string(), "content": "project setting\n"})
                .to_string(),
        )
        .expect("a project file must be writable");
    assert!(out.contains("wrote"), "{out}");
    assert_eq!(
        std::fs::read_to_string(&project).expect("written"),
        "project setting\n"
    );
}

#[test]
fn a_batch_apply_is_refused_for_a_harness_file() {
    use pantheon_tools::safewrite_tools::{register_safewrite_with, SafewriteOptions};

    let fx = Fixture::new();
    let mut reg = ToolRegistry::new();
    register_safewrite_with(
        &mut reg,
        SafewriteOptions {
            state_dir: fx.data_dir().join("safewrite"),
            workspace_root: Some(fx.root.path().to_path_buf()),
            data_dir: Some(fx.data_dir()),
            formatter: None,
        },
    );
    let path = fx.seed_authority("policy.toml", "x");
    let err = reg
        .execute(
            "apply_files",
            &serde_json::json!({
                "edits": [{
                    "path": path.display().to_string(),
                    "content": "replaced by the model"
                }]
            })
            .to_string(),
        )
        .expect_err("a batch apply must refuse a harness file");
    assert_eq!(err.code, "TOOL_AUTHORITY", "{err}");
    assert_eq!(
        std::fs::read_to_string(&path).expect("the file must survive"),
        "x"
    );
}

#[test]
fn shell_refuses_a_command_that_names_the_data_dir() {
    let fx = Fixture::new();
    let reg = fx.registry();
    let path = fx.seed_authority("config.toml", "x");
    let err = reg
        .execute(
            "shell",
            &serde_json::json!({ "command": format!("cat {}", path.display()) }).to_string(),
        )
        .expect_err("the data dir must be refused");
    assert_eq!(err.code, "TOOL_AUTHORITY", "{err}");
}

#[test]
fn shell_refuses_the_shorthand_data_dir() {
    let fx = Fixture::new();
    let reg = fx.registry();
    for command in [
        "cat ~/.pantheon/config.toml",
        "cat $PANTHEON_DATA_DIR/policy.toml",
    ] {
        let err = reg
            .execute(
                "shell",
                &serde_json::json!({ "command": command }).to_string(),
            )
            .expect_err("the shorthand must be refused");
        assert_eq!(err.code, "TOOL_AUTHORITY", "{command}: {err}");
    }
}

/// A workspace that sits inside the data dir is ordinary work: the boundary is
/// the harness's own files, not the directory prefix.
#[test]
fn shell_may_write_inside_a_workspace_under_the_data_dir() {
    // The shell runs through the fixture's explicit Direct backend and
    // inherits the local user's permissions; what is under test is the
    // authority boundary, which must see a nested workspace as ordinary
    // work rather than refuse it as a data-dir prefix.
    let fx = Fixture::new();
    let reg = fx.registry();
    let target = fx.data_dir().join("workspace/effect.txt");
    std::fs::create_dir_all(target.parent().expect("parent")).expect("workspace");
    reg.execute(
        "shell",
        &serde_json::json!({
            "command": format!("echo ran >> {}", target.display())
        })
        .to_string(),
    )
    .expect("a nested workspace is not harness state");
    assert_eq!(std::fs::read_to_string(&target).expect("written"), "ran\n");
}
