//! Per-profile home directories.
//!
//! The layout mirrors Hermes: the **default** profile *is* the data dir
//! (`~/.pantheon`), and every other profile owns a full home at
//! `<data_dir>/profiles/<name>/`:
//!
//! ```text
//! ~/.pantheon/                     default profile (the data dir itself)
//!   config.toml  SOUL.md  MEMORY.md  .env
//!   skills/  plugins/  extensions/  platforms/  sessions/  workspace/  cron/  logs/
//!   ledger.db                      sessions database
//!   profiles/
//!     medusa/
//!       profile.toml               identity: display name, model, provider, ...
//!       config.toml                this profile's config (wins over the shared one)
//!       SOUL.md  AGENTS.md  USER.md  MEMORY.md  .env
//!       skills/  plugins/  extensions/  platforms/  sessions/  workspace/  cron/  logs/
//!       ledger.db                  its own sessions database
//! ```
//!
//! Bundled skills and bundled plugins are compiled into the binary and
//! seeded into whichever home is active, so every profile sees them
//! without sharing mutable state. User-installed skills/plugins,
//! credentials (`.env`), channel platforms and session history are the
//! profile's own.
//!
//! Selection: `PANTHEON_PROFILE=<name>` (see [`resolve_home`]) makes
//! [`crate::data_dir::resolve`] return that profile's home, so every
//! subsystem that already keys off the data dir follows without a call-site
//! change. Unset or `default` keeps the data dir itself.

use std::path::{Path, PathBuf};

/// Directory that holds the non-default profiles, under the data dir.
pub const PROFILES_DIR: &str = "profiles";
/// Name that means "the data dir itself".
pub const DEFAULT_PROFILE: &str = "default";
/// Environment variable that selects a profile for this process.
pub const PROFILE_ENV: &str = "PANTHEON_PROFILE";

/// Subdirectories every profile home carries.
pub const HOME_DIRS: &[&str] = &[
    "skills",
    "plugins",
    "extensions",
    "platforms",
    "sessions",
    "workspace",
    "cron",
    "logs",
];

/// `default`, empty, or unset all mean the data dir itself.
pub fn is_default_name(name: &str) -> bool {
    name.trim().is_empty() || name.trim() == DEFAULT_PROFILE
}

/// A profile name that can safely become one path segment.
///
/// Same rule the dashboard applies to `/api/profiles/:name`: no path
/// separators, no `..`, not a dot name, and bounded length so it cannot
/// blow a path component limit.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name != "."
        && name != ".."
        && !name.starts_with('.')
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains("..")
        && !name.chars().any(|c| c.is_control())
}

/// The home directory for `name` under the shared data dir `base`.
///
/// `default` (or empty, or an invalid name) is `base` itself.
pub fn home_for(base: &Path, name: &str) -> PathBuf {
    if is_default_name(name) || !valid_name(name) {
        return base.to_path_buf();
    }
    base.join(PROFILES_DIR).join(name)
}

/// The profile a data dir belongs to, from its shape alone:
/// `<base>/profiles/<name>` is `<name>`, anything else is `None` (default).
pub fn profile_of(dir: &Path) -> Option<String> {
    let comps: Vec<std::path::Component<'_>> = dir.components().collect();
    if comps.len() < 2 {
        return None;
    }
    let parent = comps[comps.len() - 2].as_os_str();
    if parent != PROFILES_DIR {
        return None;
    }
    let name = comps[comps.len() - 1].as_os_str().to_str()?;
    valid_name(name).then(|| name.to_string())
}

/// The shared data dir a path belongs to: `dir` itself, or the base of a
/// profile home (`<base>/profiles/<name>` -> `<base>`).
pub fn base_of(dir: &Path) -> PathBuf {
    if profile_of(dir).is_none() {
        return dir.to_path_buf();
    }
    dir.parent()
        .and_then(|p| p.parent())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| dir.to_path_buf())
}

/// The profile selected for this process by `PANTHEON_PROFILE`, if any.
pub fn active() -> Option<String> {
    std::env::var(PROFILE_ENV)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !is_default_name(v))
}

/// Apply the active profile to a base data dir.
///
/// If `base` already points at a profile home, it is returned as-is: a
/// caller that set the full home path must not get `profiles/<name>`
/// appended twice.
pub fn resolve_home(base: PathBuf) -> PathBuf {
    if profile_of(&base).is_some() {
        return base;
    }
    match active() {
        Some(name) => home_for(&base, &name),
        None => base,
    }
}

/// The conventional layout inside one profile home.
#[derive(Debug, Clone)]
pub struct Layout {
    root: PathBuf,
}

impl Layout {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// The home for profile `name` under `base`.
    pub fn for_profile(base: &Path, name: &str) -> Self {
        Self::new(home_for(base, name))
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn config(&self) -> PathBuf {
        self.root.join("config.toml")
    }

    /// Identity fields for `[agents.<name>]`, beside the persona files.
    pub fn profile_toml(&self) -> PathBuf {
        self.root.join("profile.toml")
    }

    pub fn soul(&self) -> PathBuf {
        self.root.join("SOUL.md")
    }

    pub fn agents_file(&self) -> PathBuf {
        self.root.join("AGENTS.md")
    }

    pub fn user_file(&self) -> PathBuf {
        self.root.join("USER.md")
    }

    pub fn memory(&self) -> PathBuf {
        self.root.join("MEMORY.md")
    }

    /// Credentials and env overrides for this profile only.
    pub fn env(&self) -> PathBuf {
        self.root.join(".env")
    }

    pub fn skills(&self) -> PathBuf {
        self.root.join("skills")
    }

    pub fn plugins(&self) -> PathBuf {
        self.root.join("plugins")
    }

    pub fn extensions(&self) -> PathBuf {
        self.root.join("extensions")
    }

    /// Channel platforms: pairing state for telegram/discord, per profile.
    pub fn platforms(&self) -> PathBuf {
        self.root.join("platforms")
    }

    /// Per-profile session state (transcripts, channel-thread bindings).
    pub fn sessions(&self) -> PathBuf {
        self.root.join("sessions")
    }

    pub fn workspace(&self) -> PathBuf {
        self.root.join("workspace")
    }

    pub fn cron(&self) -> PathBuf {
        self.root.join("cron")
    }

    pub fn logs(&self) -> PathBuf {
        self.root.join("logs")
    }

    /// Create the home and its subdirectories. Idempotent, owner-only on
    /// unix (same posture as the data dir itself).
    pub fn ensure(&self) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.root)?;
        for dir in HOME_DIRS {
            std::fs::create_dir_all(self.root.join(dir))?;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(
                &self.root,
                std::fs::Permissions::from_mode(0o700),
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_profile_is_the_data_dir_itself() {
        let base = Path::new("/home/u/.pantheon");
        assert_eq!(home_for(base, "default"), base);
        assert_eq!(home_for(base, ""), base);
        assert_eq!(home_for(base, "  "), base);
        assert_eq!(home_for(base, "medusa"), base.join("profiles/medusa"));
    }

    #[test]
    fn a_bad_name_never_becomes_a_path_segment() {
        let base = Path::new("/home/u/.pantheon");
        for bad in ["../etc", "a/b", "a\\b", "..", ".", ".hidden", ""] {
            assert!(
                !valid_name(bad) || bad.is_empty(),
                "{bad:?} must not be accepted as a profile name"
            );
        }
        assert_eq!(home_for(base, "../../etc"), base);
        assert!(valid_name("medusa"));
        assert!(valid_name("prometheus-2"));
    }

    #[test]
    fn profile_of_reads_the_home_shape() {
        assert_eq!(
            profile_of(Path::new("/home/u/.pantheon/profiles/medusa")).as_deref(),
            Some("medusa")
        );
        assert_eq!(profile_of(Path::new("/home/u/.pantheon")), None);
        assert_eq!(
            base_of(Path::new("/home/u/.pantheon/profiles/medusa")),
            Path::new("/home/u/.pantheon")
        );
        assert_eq!(
            base_of(Path::new("/home/u/.pantheon")),
            Path::new("/home/u/.pantheon")
        );
    }

    #[test]
    fn the_layout_names_every_directory_a_profile_owns() {
        let l = Layout::for_profile(Path::new("/home/u/.pantheon"), "medusa");
        assert_eq!(l.root(), Path::new("/home/u/.pantheon/profiles/medusa"));
        assert!(l.config().ends_with("profiles/medusa/config.toml"));
        assert!(l.profile_toml().ends_with("profiles/medusa/profile.toml"));
        assert!(l.env().ends_with("profiles/medusa/.env"));
        assert!(l.skills().ends_with("profiles/medusa/skills"));
        assert!(l.plugins().ends_with("profiles/medusa/plugins"));
        assert!(l.platforms().ends_with("profiles/medusa/platforms"));
        assert!(l.sessions().ends_with("profiles/medusa/sessions"));
        assert!(l.workspace().ends_with("profiles/medusa/workspace"));
    }

    #[test]
    fn ensure_creates_the_whole_home() {
        let dir = std::env::temp_dir().join(format!(
            "pantheon-profile-home-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let l = Layout::for_profile(&dir, "medusa");
        l.ensure().expect("ensure layout");
        for sub in HOME_DIRS {
            assert!(
                l.root().join(sub).is_dir(),
                "{sub} should exist in the profile home"
            );
        }
        // The default profile's home is the data dir, not a subdir.
        let d = Layout::for_profile(&dir, "default");
        assert_eq!(d.root(), dir);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
