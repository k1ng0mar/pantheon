//! Extensions: the hook spec, the `plugin.yaml` loader, the Python
//! subprocess runner (fail-open per hook, fail-closed on gates), the manager,
//! the skill doctor, and third-party plugin approval.
//!
//! Security posture: plugins are third-party code. Secrets are scrubbed from the
//! child environment. Hook spawns always run masked inside the VeryHigh
//! sandbox (`build_sandboxed_checked` in `python_runner`) and refuse to run
//! un-isolated when the boundary's wrapper cannot initialize unless the
//! direct fallback is explicitly opted in. A configured capability policy
//! additionally gates whether the spawn may run at all; with no policy
//! (standalone, gateway, operator-direct use) only that gate is skipped,
//! never the isolation. Approval remains informed consent to run third-party code
//! under that gate (see [`pantheon_api::approval`]).
//!
//! The approval store itself lives in `pantheon-api` (shared with
//! `pantheon-exec`'s tool plugins). The wrappers below only supply this
//! crate's `plugin.yaml` manifest loader.
pub mod plugins;

pub mod bundled {
    pub use crate::plugins::bundled::*;
}
pub mod doctor {
    pub use crate::plugins::doctor::*;
}
pub mod event_bridge {
    pub use crate::plugins::event_bridge::*;
}
pub mod hooks {
    pub use crate::plugins::hooks::*;
}
pub mod manager {
    pub use crate::plugins::manager::*;
}
pub mod manifest {
    pub use crate::plugins::manifest::*;
}
pub mod python_runner {
    pub use crate::plugins::python_runner::*;
}

use pantheon_api::approval;
use pantheon_api::error::PantheonError;
use std::path::{Path, PathBuf};

/// Atomically write `text` to `path`: a unique sibling temp file created with
/// `create_new`, fsynced, then renamed over `path`. Concurrent writers get
/// distinct temps instead of sharing one fixed `.tmp` name.
pub(crate) fn write_text_atomic(path: &Path, text: &str) -> Result<(), String> {
    use std::io::Write as _;
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".into());
    let tmp = dir.join(format!(
        ".{name}.{}.{}.tmp",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let result = (|| {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
            .map_err(|e| format!("write {}: {e}", tmp.display()))?;
        f.write_all(text.as_bytes())
            .and_then(|_| f.sync_all())
            .map_err(|e| format!("write {}: {e}", tmp.display()))?;
        drop(f);
        std::fs::rename(&tmp, path).map_err(|e| format!("rename to {}: {e}", path.display()))
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// Exclusive cross-process lock beside `path` (`<path>.lock`), held while the
/// returned file lives.
pub(crate) fn lock_beside(path: &Path) -> Result<std::fs::File, String> {
    let mut name = path.as_os_str().to_os_string();
    name.push(".lock");
    let lock_path = PathBuf::from(name);
    if let Some(dir) = lock_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
    {
        std::fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    }
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)
        .map_err(|e| format!("open {}: {e}", lock_path.display()))?;
    fs2::FileExt::lock_exclusive(&file).map_err(|e| format!("lock {}: {e}", lock_path.display()))?;
    Ok(file)
}

/// Extensions root for a plugin dir: `<ext>/bundled/<name>` and `<ext>/<name>`
/// both resolve to `<ext>`. Using a plugin dir's plain parent for the bundled
/// layout would yield `<ext>/bundled`, and `is_bundled` would then look for
/// `<ext>/bundled/bundled/<name>` and misclassify the shipped plugin.
pub(crate) fn extensions_root_for(plugin_dir: &Path) -> PathBuf {
    let parent = plugin_dir.parent().unwrap_or(plugin_dir);
    if parent.file_name().and_then(|n| n.to_str()) == Some("bundled") {
        parent.parent().unwrap_or(parent).to_path_buf()
    } else {
        parent.to_path_buf()
    }
}

/// Load a `plugin.yaml`'s name and version for one plugin directory; used
/// as the manifest loader for the shared approval store.
fn load_name_version(dir: &Path) -> Option<(String, String)> {
    manifest::PluginManifest::load(&dir.join("plugin.yaml"))
        .ok()
        .map(|m| (m.name, m.version))
}

/// Third-party hook plugins installed but not approved (or whose approval
/// lapsed after a code change). They are not loaded and never fire.
pub fn pending_approvals(ext_dir: &Path) -> Vec<PendingPlugin> {
    approval::pending_approvals(ext_dir, &load_name_version)
}

/// Record operator approval for the hook plugin named `name`. Errors when
/// the plugin is not in the pending set. The caller must have shown
/// [`warning_text`] and obtained explicit consent first.
pub fn record_approval(ext_dir: &Path, name: &str) -> Result<ApprovalRecord, PantheonError> {
    approval::record_approval(ext_dir, name, &load_name_version)
}

/// Revoke a recorded approval. The plugin stays installed but will no
/// longer load until re-approved.
pub fn revoke_approval(ext_dir: &Path, name: &str) -> Result<bool, PantheonError> {
    approval::revoke_approval_for(ext_dir, name)
}

pub use approval::{
    is_approved, warning_text, ApprovalRecord, ApprovalStore, PendingPlugin, PRIVILEGE_WARNING,
};
pub use plugins::bundled::{
    bundled_plugins, disable, enable, find, is_enabled, seed, set_enabled, BundledPlugin,
    PluginKind,
};
pub use plugins::doctor::{doctor, DoctorReport};
pub use plugins::event_bridge::{dispatch, dispatch_stream_edges, HookDispatcher, HookFire};
pub use plugins::hooks::{Hook, HookClass};
pub use plugins::manager::{ExtensionManager, GateDecision};
pub use plugins::manifest::PluginManifest;
pub use plugins::python_runner::{
    fire_hook, fire_hook_full, HookDirective, HookInput, HookOutput, PythonPlugin, RunnerConfig,
};

/// Wipe a plugin child process's environment down to the curated minimum.
///
/// Plugin code is third-party: it must never inherit the host's ambient
/// environment (API keys, session tokens, `PANTHEON_SECRET_*`). After the
/// clear, only PATH is restored so the interpreter resolves. Anything a
/// plugin legitimately needs beyond PATH must arrive through an explicit
/// operator allowlist, never inheritance.
pub(crate) fn minimal_child_env(cmd: &mut std::process::Command) {
    cmd.env_clear();
    // env_clear() wipes everything set before it, so PATH must come after.
    if let Ok(path) = std::env::var("PATH") {
        cmd.env("PATH", path);
    }
}
