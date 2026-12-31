//! single resolver for the data dir.
//!
//! security decisions key off this path (file-tool deny list, shell sandbox
//! hidden paths), so it has to resolve identically everywhere. if we only knew
//! the dir when `PANTHEON_DATA_DIR` was exported, the default `~/.pantheon` and
//! its `.env` would be readable/writable by the file tools.

use std::path::{Path, PathBuf};

/// `PANTHEON_DATA_DIR` if set + non-empty, else `$HOME/.pantheon`
/// (`%USERPROFILE%` on windows), else `$XDG_DATA_HOME/pantheon`, else a
/// per-user dir under temp.
///
/// `PANTHEON_PROFILE` then selects a profile home under that dir (see
/// [`crate::profile_home`]): unset or `default` is the dir itself, any
/// other name is `<dir>/profiles/<name>`. Everything that keys off the
/// data dir - config, `.env`, skills, plugins, platform state, the
/// sessions database, the workspace - follows the profile with no
/// further call-site change.
pub fn resolve() -> PathBuf {
    crate::profile_home::resolve_home(resolve_base())
}

/// [`resolve`] without the profile step: the shared data dir, wherever a
/// profile home hangs off it.
pub fn resolve_base() -> PathBuf {
    if let Some(d) = std::env::var_os("PANTHEON_DATA_DIR").filter(|d| !d.is_empty()) {
        return PathBuf::from(d);
    }
    if let Some(h) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
        return PathBuf::from(h).join(".pantheon");
    }
    if let Some(xdg) = std::env::var_os("XDG_DATA_HOME").filter(|d| !d.is_empty()) {
        return PathBuf::from(xdg).join("pantheon");
    }
    let user = std::env::var_os("USER")
        .or_else(|| std::env::var_os("USERNAME"))
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "default".into());
    std::env::temp_dir()
        .join("pantheon")
        .join(user)
        .join(".pantheon")
}

/// create the dir owner-only.
///
/// sqlite and every plain `File::create` use the process umask, so a default
/// `022` gives us a `0755` data dir and `0644` ledgers: transcripts and memory
/// readable by every local user, sitting next to a `0600` secret store
///. startup calls this before anything opens a db. best effort on
/// non-unix and when the mode can't be changed; `pantheon doctor` flags a
/// loose mode.
///
/// returns the resolved path so callers can do `let dir = data_dir::ensure_private();`
pub fn ensure_private() -> PathBuf {
    let dir = resolve();
    ensure_private_at(&dir);
    dir
}

/// [`ensure_private`] body, with the dir passed in so callers that resolved it
/// themselves (and tests) use the same rule.
pub fn ensure_private_at(dir: &Path) {
    let _ = std::fs::create_dir_all(dir);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let Ok(meta) = std::fs::metadata(dir) else {
            return;
        };
        // only chmod when it's actually loose, so normal startup is one stat
        // instead of one chmod.
        if meta.permissions().mode() & 0o077 != 0 {
            let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
        }
    }
}

/// Atomic text write: a unique sibling temp file (pid + process-wide
/// sequence) created with create-new, fsynced, then renamed over `path`.
/// Concurrent writers never share one fixed `*.tmp` name, and a crash
/// leaves the previous file intact.
pub fn atomic_write_text(path: &Path, text: &str) -> std::io::Result<()> {
    use std::io::Write as _;
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let mut name = path
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_default();
    name.push(format!(".{}.{}.tmp", std::process::id(), n));
    let tmp = path.with_file_name(name);
    let result = (|| {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        let mut f = opts.open(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn ensure_private_tightens_a_loose_directory() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("pantheon-data-dir-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();

        ensure_private_at(&dir);
        let mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700, "data dir must be owner-only, got {mode:o}");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
