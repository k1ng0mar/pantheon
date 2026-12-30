//! Credential paths used by file-confinement policy.
//!
//! These lists deny file-tool access to sensitive locations. They are not
//! process isolation and must not be described as masking files from shell,
//! plugin, MCP, or other child processes.

use std::path::{Path, PathBuf};

pub fn data_dir_secret_paths(data_dir: &Path) -> Vec<PathBuf> {
    DATA_DIR_SECRET_FILES
        .iter()
        .map(|file| data_dir.join(file))
        .collect()
}

pub fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}

pub fn home_secret_paths(home: Option<&Path>) -> Vec<PathBuf> {
    home.map(|home| {
        SENSITIVE_HOME_PATHS
            .iter()
            .map(|relative| home.join(relative))
            .collect()
    })
    .unwrap_or_default()
}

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
    ".vault-token",
    ".config/sops",
    ".config/age",
    ".terraform.d",
    ".password-store",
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
    ".bash_history",
    ".zsh_history",
    ".python_history",
];

#[cfg(test)]
mod tests {
    use super::{data_dir_secret_paths, home_secret_paths};
    use std::path::Path;

    #[test]
    fn file_confinement_still_covers_credential_stores() {
        let home = Path::new("/home/operator");
        let paths = home_secret_paths(Some(home));
        for relative in [".ssh", ".aws", ".npmrc", ".claude", ".codex"] {
            assert!(paths.contains(&home.join(relative)));
        }
        let data = Path::new("/tmp/pantheon-data");
        assert!(data_dir_secret_paths(data).contains(&data.join(".env")));
    }
}
