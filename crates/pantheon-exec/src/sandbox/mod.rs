//! Sandbox hierarchy (spec section 10). policy picks the boundary:
//! LOW = in-process/restricted, MEDIUM = isolated process + limits,
//! HIGH = container, VERY HIGH = strict namespaces.
//!
//! isolation policy + execution engine live in one crate: the hierarchy
//! decides the boundary, `pantheon-exec` enforces it around what it spawns.
//!
//! [`level`] turns a level into the concrete limits the executor must apply;
//! [`enforce`] maps the core capability policy (Allow/Deny/Approval) onto
//! those boundaries. levels are ordered weakest -> strongest.
pub mod enforce;
pub mod kernel;
pub mod level;
pub mod runner;
pub mod terminal;

pub use enforce::{capability_label, enforce, Enforcement};
pub use kernel::kernel_layer_available;
// the seccomp policy lists are x86_64-only, like the filter they feed
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub use kernel::{ALLOWED_SYSCALLS, DENIED_SYSCALLS};
pub use level::{profile_for, ExecutionBoundary, SandboxProfile};
pub use runner::{
    build_sandboxed, build_sandboxed_checked, run_sandboxed, run_sandboxed_with_env,
    run_sandboxed_with_spawn_hook_and_env, SandboxResult,
};
pub use terminal::{
    apply_terminal_config, apply_terminal_config_full, binary_on_path, bwrap_found,
    check_remote_backend, docker_found, effective_shell_network, effective_shell_network_for,
    probe_bubblewrap, probe_docker, probe_ssh, sandbox_backend_selected,
    sandbox_backend_selected_for, shell_writable_paths, shell_writable_paths_for, ssh_found,
    terminal_config, terminal_config_full, valid_docker_image, valid_ssh_host, BubblewrapProbe,
    TerminalBackend, TerminalProfile, TerminalSettings,
};

/// Serializes tests that mutate process-global sandbox state: the
/// `CONFIGURED` terminal backend, the `PANTHEON_SANDBOX_*` env vars,
/// and PATH. The terminal and runner test modules share this one lock:
/// two separate locks would still race each other, because both
/// modules read and write the same globals.
#[cfg(test)]
pub(crate) static TEST_ENV_GUARD: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Take [`TEST_ENV_GUARD`], tolerating a poisoned lock: an environment
/// test that fails (no user namespace on this machine) panics while
/// holding it, and the next test must still be able to run.
#[cfg(test)]
pub(crate) fn test_env_guard() -> std::sync::MutexGuard<'static, ()> {
    TEST_ENV_GUARD.lock().unwrap_or_else(|e| e.into_inner())
}

use pantheon_api::capability::Capability;
use serde::{Deserialize, Serialize};

/// credential locations a model-run command must never read: the Pantheon
/// data dir as a whole (ledgers, sessions, secret stores), its secret files
/// individually (so they stay hidden even when cwd re-exposes part of the
/// data dir), SSH/GPG keys, cloud/registry creds, and shell history. shell
/// and terminal sandboxes mask these (audit SEC-01); the file-tool deny list
/// refuses [`data_dir_secret_paths`] plus the home entries (audit SEC-02).
/// paths are returned whether or not they exist.
pub fn sensitive_paths(
    data_dir: &std::path::Path,
    home: Option<&std::path::Path>,
) -> Vec<std::path::PathBuf> {
    let mut out = vec![data_dir.to_path_buf()];
    out.extend(data_dir_secret_paths(data_dir));
    out.extend(home_secret_paths(home));
    out
}

/// Fill a spawn profile's `hidden_paths` with the credential locations
/// shell/skill already mask, so plugin, MCP and hook processes cannot
/// read the data dir's secrets, SSH keys or cloud creds through the
/// read-only root bind. Masks both the caller's data dir and the
/// resolved operator data dir when they differ (a spawn handed a
/// scratch data dir must not unmask the real one). Existing entries are
/// kept; duplicates are not added.
pub fn mask_sensitive_paths(profile: &mut SandboxProfile, data_dir: &std::path::Path) {
    let home = home_dir();
    let mut paths = sensitive_paths(data_dir, home.as_deref());
    let resolved = pantheon_api::data_dir::resolve();
    if resolved != data_dir {
        paths.extend(sensitive_paths(&resolved, None));
    }
    for path in paths {
        let text = path.to_string_lossy().into_owned();
        if !profile.hidden_paths.contains(&text) {
            profile.hidden_paths.push(text);
        }
    }
}

/// secret stores Pantheon writes under its data dir
pub fn data_dir_secret_paths(data_dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    DATA_DIR_SECRET_FILES
        .iter()
        .map(|f| data_dir.join(f))
        .collect()
}

/// home on every platform: HOME on Unix, USERPROFILE on Windows (same
/// fallback `pantheon_api::data_dir::resolve` uses)
pub fn home_dir() -> Option<std::path::PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(std::path::PathBuf::from)
}

/// home-relative credential locations (absolute), empty without a home
pub fn home_secret_paths(home: Option<&std::path::Path>) -> Vec<std::path::PathBuf> {
    home.map(|h| SENSITIVE_HOME_PATHS.iter().map(|rel| h.join(rel)).collect())
        .unwrap_or_default()
}

/// dotenv (provider keys, gateway tokens), vault key + vault, OAuth logins,
/// gateway env, secure-forms metadata, operator config/policy and the
/// ledger - all under the data dir. Config and policy name providers,
/// servers and permission rules; the ledger holds session history. They
/// are listed individually so a cwd inside the data dir (bound back
/// read-only by the runner) does not re-expose them.
pub const DATA_DIR_SECRET_FILES: &[&str] = &[
    ".env",
    "config.toml",
    "policy.toml",
    "ledger.db",
    "ledger.db-wal",
    "ledger.db-shm",
    ".secrets.key",
    "secrets",
    "secrets.json",
    "logins.env",
    "logins.json",
    "gateway.env",
    "secure-forms.json",
];

/// home-relative credential locations covered by [`sensitive_paths`]
pub const SENSITIVE_HOME_PATHS: &[&str] = &[
    ".ssh",
    ".gnupg",
    ".aws",
    ".azure",
    ".kube",
    ".docker",
    ".config/gh",
    ".config/gcloud",
    ".config/hub",
    ".config/op",
    // secrets managers + IaC creds: a plaintext token file each
    ".vault-token",
    ".config/sops",
    ".config/age",
    ".terraform.d",
    ".password-store",
    // browser profiles. cookie/login DBs are the highest-value files on most
    // desktops and Firefox doesn't encrypt them at rest on Linux, so a shell
    // that can read the home tree must not see these (audit F12).
    ".mozilla",
    ".config/google-chrome",
    ".config/chromium",
    ".config/microsoft-edge",
    ".config/BraveSoftware",
    ".local/share/keyrings",
    ".config/kwalletd",
    ".netrc",
    ".npmrc",
    ".pypirc",
    ".git-credentials",
    ".cargo/credentials",
    ".cargo/credentials.toml",
    // Other agent CLIs keep reusable OAuth tokens and API keys here. Pantheon
    // reads some of these dirs for session import, but a model-run command must
    // not be able to read their credentials through the read-only root bind.
    ".claude",
    ".codex",
    ".cursor",
    ".config/github-copilot",
    // Headless Linux has no keyring, so Copilot CLI falls back to a plaintext
    // OAuth token in ~/.copilot/config.json.
    ".copilot",
    ".config/opencode",
    // OpenCode keeps auth.json and its credential db under its data root,
    // not the config dir.
    ".local/share/opencode",
    // Database and package-registry credentials are just as reusable as cloud
    // tokens when a sandboxed command can read them.
    ".pgpass",
    ".my.cnf",
    ".gem/credentials",
    ".bash_history",
    ".zsh_history",
    ".python_history",
];

/// can THIS host actually build the given boundary?
///
/// binary existing != boundary working. both `unshare --map-root-user` and
/// `bwrap --unshare-user` need to write a uid map, and hardened / container
/// hosts refuse that with EPERM even w/ the binary installed. when the probe
/// fails the runner fails closed w/ `SANDBOX_UNAVAILABLE`, which is correct;
/// callers that want "host can't do this" vs "code is broken" ask here first.
pub fn boundary_available(boundary: ExecutionBoundary) -> bool {
    // Probe the real wrapper shape, not just namespace creation:
    // `unshare --map-root-user true` succeeds on hosts where the mount
    // setup script still cannot make the tree read-only, and a caller
    // told "available" then hits SANDBOX_UNAVAILABLE on the first run.
    let level = match boundary {
        ExecutionBoundary::InProcess => return true,
        ExecutionBoundary::IsolatedProcess => SandboxLevel::Medium,
        ExecutionBoundary::Container => SandboxLevel::High,
        ExecutionBoundary::StrictNamespaces => SandboxLevel::VeryHigh,
    };
    runner::wrapper_initializes(&level.profile(), "/tmp")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum SandboxLevel {
    Low,
    Medium,
    High,
    VeryHigh,
}

impl SandboxLevel {
    /// minimum level for a capability use
    pub fn for_capability(cap: &Capability) -> SandboxLevel {
        match cap {
            Capability::FilesystemRead | Capability::MemoryRead => SandboxLevel::Low,
            Capability::FilesystemWrite
            | Capability::MemoryWrite
            | Capability::GitRead
            | Capability::MessageSend(_) => SandboxLevel::Medium,
            Capability::ShellExecute
            | Capability::GitWrite
            | Capability::NetworkOutbound
            // Generation leaves the machine and writes a file, but drives no
            // local process: the same rung as any other network call that
            // produces an artifact.
            | Capability::MediaGenerate => SandboxLevel::High,
            Capability::GitPush
            | Capability::Browser
            | Capability::BrowserAct
            | Capability::BrowserFillLogin
            | Capability::ComputerUse
            | Capability::BinaryTrace
            | Capability::SecretsUse
            | Capability::AgentSpawn
            | Capability::AgentMessage
            | Capability::MemoryConfirm
            | Capability::PluginEnable
            | Capability::McpEnable
            | Capability::McpUnclassified
            | Capability::Other(_) => SandboxLevel::VeryHigh,
        }
    }
    pub fn name(&self) -> &'static str {
        match self {
            SandboxLevel::Low => "low",
            SandboxLevel::Medium => "medium",
            SandboxLevel::High => "high",
            SandboxLevel::VeryHigh => "very-high",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn agent_and_database_credential_stores_are_masked() {
        let home = Path::new("/home/operator");
        let paths = home_secret_paths(Some(home));
        for relative in [
            ".claude",
            ".codex",
            ".cursor",
            ".config/github-copilot",
            ".copilot",
            ".config/opencode",
            ".local/share/opencode",
            ".pgpass",
            ".my.cnf",
            ".gem/credentials",
            ".ssh",
            ".aws",
            ".npmrc",
        ] {
            assert!(
                paths.contains(&home.join(relative)),
                "{relative} must be hidden from model-run processes"
            );
        }
    }

    #[test]
    fn sensitive_paths_include_data_dir_and_home_credentials() {
        let data = Path::new("/tmp/pantheon-data");
        let home = Path::new("/home/operator");
        let paths = sensitive_paths(data, Some(home));
        assert!(paths.contains(&data.to_path_buf()));
        assert!(paths.contains(&data.join(".env")));
        assert!(paths.contains(&home.join(".claude")));
        assert!(paths.contains(&home.join(".codex")));
    }
}
