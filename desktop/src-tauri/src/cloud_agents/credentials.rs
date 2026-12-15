//! Prepares a cloud machine for a Pantheon run (docs/cloud-agents.md, step 3).
//!
//! Pantheon signs in on this computer by itself, so nothing here copies another
//! agent's login file: a cloud box gets a git identity and nothing else.
//!
//! No GitHub token crosses to the machine. The local `gh` login is the
//! operator's full OAuth token, not a scoped one, and anything running on
//! the cloud box (untrusted repo code, a prompt-injected agent) could read
//! it out of the environment and keep broad GitHub access long after the
//! task ends. Commits come back through the bundle sync and are pushed
//! from this computer, so the cloud run never needs GitHub credentials.
//! Never logs secret values.
use crate::cloud::sandbox::Sandbox;
use crate::Result;
use std::{process::Command, time::Duration};

/// Values the agent process inherits on the cloud machine.
pub(crate) fn push(sandbox: &dyn Sandbox, native: &str) -> Result<Vec<(String, String)>> {
    remove_github_helper(sandbox, native)?;
    let mut env: Vec<(String, String)> = Vec::new();
    if let Some(value) = global_git_config("user.name") {
        env.push(("GIT_AUTHOR_NAME".into(), value.clone()));
        env.push(("GIT_COMMITTER_NAME".into(), value));
    }
    if let Some(value) = global_git_config("user.email") {
        env.push(("GIT_AUTHOR_EMAIL".into(), value.clone()));
        env.push(("GIT_COMMITTER_EMAIL".into(), value));
    }
    Ok(env)
}

/// Earlier builds installed a git credential helper on the machine that
/// answered with `$GH_TOKEN`. The token no longer crosses, so take the
/// helper back out of machines that already have it. Only the helper
/// referencing `GH_TOKEN` is removed; any other helper is left alone.
/// Best effort: no helper configured is the normal case.
fn remove_github_helper(sandbox: &dyn Sandbox, native: &str) -> Result<()> {
    let command = "git config --global --unset-all credential.helper '.*GH_TOKEN.*' || true";
    crate::cloud::sandbox::checked(sandbox.exec(native, command, Duration::from_secs(30))?)?;
    Ok(())
}

fn global_git_config(key: &str) -> Option<String> {
    let mut command = Command::new("git");
    command.args(["config", "--global", "--get", key]);
    let output =
        crate::workspace::run_process(command, "Git configuration", 8192, Duration::from_secs(20))
            .ok()?;
    if !output.status.success() {
        return None;
    }
    let value = String::from_utf8(output.stdout.bytes)
        .ok()?
        .trim()
        .to_owned();
    (!value.is_empty()).then_some(value)
}
