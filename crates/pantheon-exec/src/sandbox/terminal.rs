//! Selectable terminal backend and profile.
//!
//! A plain local backend runs commands with no isolation, and a sandbox is a
//! backend you switch to (`terminal.backend bubblewrap`, docker, modal,
//! ...), with per-command profiles (restricted / workspace / network).
//! Pantheon keeps its bwrap sandbox and fail-closed rule - a command is
//! never run outside the sandbox when a sandbox backend is selected -
//! but the backend and the profile are now an operator choice recorded
//! in `[sandbox]`, not a single hard path for everything:
//!
//! * backend `bubblewrap` (default): commands run inside bwrap; when
//!   bwrap cannot start the call fails closed with SANDBOX_UNAVAILABLE.
//! * backend `direct`: the operator opts in to running commands on the
//!   host without isolation. This is the same opt-in the
//!   `PANTHEON_SANDBOX_FALLBACK=allow` env var already gave, now chosen
//!   in setup and saved in config instead of only in the environment.
//!   It is never silent: the tool result says the run was unisolated.
//!
//! * profile `restricted`: read-only, loopback only. The workspace is
//!   not writable and network is never granted, even if the call asks.
//! * profile `workspace` (default): writable, loopback only. Network
//!   only when the call asks for it (cap-gated, as before).
//! * profile `network`: writable, host network. Shell calls get network
//!   by default; the shell.network capability gate still applies, and a
//!   session grant covers later calls under a policy that gates it.
//!
//! Resolution order: `PANTHEON_SANDBOX_BACKEND` /
//! `PANTHEON_SANDBOX_PROFILE` env vars win, then the value the session
//! applied from `[sandbox]` at startup ([`apply_terminal_config`]),
//! then the defaults. Env still wins so an operator can override a
//! saved choice for one run without rewriting config.

use std::sync::RwLock;

/// Which backend runs a model-issued shell/terminal command.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TerminalBackend {
    /// bwrap sandbox, fail closed when it cannot start.
    #[default]
    Bubblewrap,
    /// Run on the host without isolation. Explicit operator opt-in only.
    Direct,
}

impl TerminalBackend {
    /// Parse a backend name from config or env. Accepts `bwrap` as an
    /// alias for `bubblewrap`, and `local` / `none` for `direct`.
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "bubblewrap" | "bwrap" => Some(Self::Bubblewrap),
            "direct" | "local" | "none" => Some(Self::Direct),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Bubblewrap => "bubblewrap",
            Self::Direct => "direct",
        }
    }

    /// One line for the setup wizard.
    pub fn description(&self) -> &'static str {
        match self {
            Self::Bubblewrap => {
                "commands run inside a bwrap sandbox; fail closed when it cannot start"
            }
            Self::Direct => {
                "commands run on the host without isolation; only if you trust every command the agent runs"
            }
        }
    }
}

/// How much a sandboxed command may touch: the profiles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TerminalProfile {
    /// Read-only, loopback only.
    Restricted,
    /// Writable, loopback only.
    #[default]
    Workspace,
    /// Writable, host network.
    Network,
}

impl TerminalProfile {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "restricted" => Some(Self::Restricted),
            "workspace" => Some(Self::Workspace),
            "network" => Some(Self::Network),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Restricted => "restricted",
            Self::Workspace => "workspace",
            Self::Network => "network",
        }
    }

    /// One line for the setup wizard, in Umar's wording.
    pub fn description(&self) -> &'static str {
        match self {
            Self::Restricted => "read-only, loopback only",
            Self::Workspace => "writable, loopback only",
            Self::Network => "writable, host network",
        }
    }
}

/// The `[sandbox]` choice the session applied at startup. Env vars are
/// read per call and win over this; the lock only ever holds a value a
/// session explicitly applied, never a default.
static CONFIGURED: RwLock<Option<(TerminalBackend, TerminalProfile)>> = RwLock::new(None);

/// Record the `[sandbox]` backend and profile for this process. Called
/// once at session construction from the loaded config; a later call
/// replaces the earlier one, so a reloaded session re-applies.
pub fn apply_terminal_config(backend: TerminalBackend, profile: TerminalProfile) {
    if let Ok(mut slot) = CONFIGURED.write() {
        *slot = Some((backend, profile));
    }
}

/// The effective backend and profile: env, then the session-applied
/// config, then the defaults (bubblewrap / workspace).
pub fn terminal_config() -> (TerminalBackend, TerminalProfile) {
    let backend = std::env::var("PANTHEON_SANDBOX_BACKEND")
        .ok()
        .and_then(|v| TerminalBackend::parse(&v));
    let profile = std::env::var("PANTHEON_SANDBOX_PROFILE")
        .ok()
        .and_then(|v| TerminalProfile::parse(&v));
    let configured = CONFIGURED.read().ok().and_then(|slot| *slot);
    (
        backend.or(configured.map(|c| c.0)).unwrap_or_default(),
        profile.or(configured.map(|c| c.1)).unwrap_or_default(),
    )
}

/// Whether a backend is a sandbox backend: only bubblewrap is one.
/// Direct is an explicit operator choice to run without isolation, so
/// there is no sandbox to fall back from and nothing to warn about.
pub fn sandbox_backend_selected_for(backend: TerminalBackend) -> bool {
    backend == TerminalBackend::Bubblewrap
}

/// Whether the operator's effective terminal backend is a sandbox
/// backend: env, then the session-applied config, then the default
/// (bubblewrap). Fallback warnings are gated on this: they fire only
/// when a sandbox backend was selected and it failed, never when the
/// operator explicitly chose direct.
pub fn sandbox_backend_selected() -> bool {
    sandbox_backend_selected_for(terminal_config().0)
}

/// Effective network for a shell call: the profile caps it, the call's
/// `network: true` requests it, the network profile defaults it on.
/// Restricted never grants network, even when the call asks.
pub fn effective_shell_network(requested: bool) -> bool {
    effective_shell_network_for(requested, terminal_config().1)
}

/// Pure form, for tests: no globals, no env reads.
pub fn effective_shell_network_for(requested: bool, profile: TerminalProfile) -> bool {
    match profile {
        TerminalProfile::Restricted => false,
        TerminalProfile::Workspace => requested,
        TerminalProfile::Network => true,
    }
}

/// Writable binds for a shell/terminal sandbox at `cwd`: the workspace
/// is writable under workspace and network, read-only under restricted
/// (the read-only host root bind already covers it there).
pub fn shell_writable_paths(cwd: &str) -> Vec<String> {
    shell_writable_paths_for(cwd, terminal_config().1)
}

/// Pure form, for tests.
pub fn shell_writable_paths_for(cwd: &str, profile: TerminalProfile) -> Vec<String> {
    if profile == TerminalProfile::Restricted {
        Vec::new()
    } else {
        vec![cwd.to_string()]
    }
}

/// What the bwrap probe found, in plain language. The wizard shows
/// `reason`; `/doctor` reports the same outcome.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BubblewrapProbe {
    /// `bwrap` was found on PATH.
    pub found: bool,
    /// First line of `bwrap --version`, when it ran.
    pub version: Option<String>,
    /// Whether a test sandbox started. `None` when bwrap is missing or
    /// the test could not run.
    pub userns_allowed: Option<bool>,
    /// Plain-language summary: what works, or why it does not and what
    /// fixes it.
    pub reason: String,
}

fn run_with_timeout(program: &str, args: &[&str], secs: u64) -> Option<(bool, String)> {
    let mut child = std::process::Command::new(program)
        .args(args)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .ok()?;
    // std has no wait_timeout: a waiter thread owns the child and the
    // pipes, the main thread gives up after `secs` and the child is
    // left to the waiter (it exits when its pipes close on drop).
    let (tx, rx) = std::sync::mpsc::channel();
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    std::thread::spawn(move || {
        let mut out_text = String::new();
        let mut err_text = String::new();
        if let Some(mut o) = stdout {
            use std::io::Read;
            let _ = o.read_to_string(&mut out_text);
        }
        if let Some(mut e) = stderr {
            use std::io::Read;
            let _ = e.read_to_string(&mut err_text);
        }
        let status = child.wait().ok();
        let _ = tx.send((status, out_text, err_text));
    });
    let (status, stdout, stderr) = rx.recv_timeout(std::time::Duration::from_secs(secs)).ok()?;
    let status = status?;
    Some((status.success(), format!("{stdout}{stderr}")))
}

/// Whether a failed probe's stderr says the kernel refused the user
/// namespace rather than the wrapper being missing or broken. Same
/// word lists as the doctor's `userns_refused`: a refused message
/// plus a namespace word.
pub fn userns_refused(stderr: &str) -> bool {
    let s = stderr.to_ascii_lowercase();
    let refused = [
        "permission denied",
        "operation not permitted",
        "no permissions",
        "eperm",
        "eacces",
    ]
    .iter()
    .any(|m| s.contains(m));
    let userns = [
        "uid map",
        "gid map",
        "uid_map",
        "gid_map",
        "namespace",
        "unshare",
    ]
    .iter()
    .any(|m| s.contains(m));
    refused && userns
}

impl BubblewrapProbe {
    /// The one-line fix for the failure, for the wizard's retry row.
    /// Empty when the probe passed: there is nothing to fix.
    pub fn short_fix(&self) -> &'static str {
        if self.userns_allowed == Some(true) {
            return "";
        }
        if !self.found {
            return "install bubblewrap: apt install bubblewrap";
        }
        if self.userns_allowed == Some(false) {
            return "sudo sysctl kernel.apparmor_restrict_unprivileged_userns=0";
        }
        "check the bwrap install"
    }
}

/// Probe bwrap at setup time: is it found, what
/// version, does a test sandbox start. A present binary that cannot
/// start a sandbox (Ubuntu 24.04+ AppArmor refusing unprivileged user
/// namespaces) is the common failure, and the reason names the fix.
pub fn probe_bubblewrap() -> BubblewrapProbe {
    if !cfg!(target_os = "linux") {
        return BubblewrapProbe {
            found: false,
            version: None,
            userns_allowed: None,
            reason: format!(
                "bubblewrap is not installed on {} (Linux-only, so there is no \
                 sandbox backend on this platform). Choose the direct backend to \
                 run commands without a sandbox.",
                std::env::consts::OS
            ),
        };
    }
    let Some((ok, version_out)) = run_with_timeout("bwrap", &["--version"], 5) else {
        return BubblewrapProbe {
            found: false,
            version: None,
            userns_allowed: None,
            reason: "bwrap is not installed (not found on PATH). Install bubblewrap \
                 (`apt install bubblewrap`), or choose the direct backend to run \
                 commands without a sandbox."
                .to_string(),
        };
    };
    let version = if ok {
        version_out
            .lines()
            .next()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
    } else {
        None
    };
    let Some((started, output)) = run_with_timeout(
        "bwrap",
        &[
            "--unshare-user",
            "--cap-drop",
            "ALL",
            "--ro-bind",
            "/",
            "/",
            "--",
            "/bin/true",
        ],
        10,
    ) else {
        return BubblewrapProbe {
            found: true,
            version,
            userns_allowed: None,
            reason: "bwrap is installed but a test sandbox did not finish in time. \
                 Choose the direct backend to run without a sandbox, or check the \
                 bwrap install."
                .to_string(),
        };
    };
    if started {
        return BubblewrapProbe {
            found: true,
            version: version.clone(),
            userns_allowed: Some(true),
            reason: match &version {
                Some(v) => format!("{v} works: a test sandbox started."),
                None => "bwrap works: a test sandbox started.".to_string(),
            },
        };
    }
    if userns_refused(&output) {
        return BubblewrapProbe {
            found: true,
            version,
            userns_allowed: Some(false),
            reason: "bwrap is installed but the kernel refuses the user namespace it \
                 needs. On Ubuntu 24.04+ this is \
                 kernel.apparmor_restrict_unprivileged_userns=1. Allow it with \
                 `sudo sysctl kernel.apparmor_restrict_unprivileged_userns=0` (or an \
                 AppArmor profile), or choose the direct backend to run commands \
                 without a sandbox."
                .to_string(),
        };
    }
    BubblewrapProbe {
        found: true,
        version,
        userns_allowed: Some(false),
        reason: format!(
            "bwrap is installed but a test sandbox failed to start: {}. Choose the \
             direct backend to run without a sandbox, or check the bwrap install.",
            output.lines().next().unwrap_or("").trim()
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // These tests mutate process env and the session-applied config, so
    // they run one at a time under one lock. Other tests never touch
    // either global, so nothing outside this module can observe them.
    static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn reset_config() {
        if let Ok(mut slot) = CONFIGURED.write() {
            *slot = None;
        }
        std::env::remove_var("PANTHEON_SANDBOX_BACKEND");
        std::env::remove_var("PANTHEON_SANDBOX_PROFILE");
    }

    #[test]
    fn backend_and_profile_parse_the_names_the_wizard_writes() {
        assert_eq!(
            TerminalBackend::parse("bubblewrap"),
            Some(TerminalBackend::Bubblewrap)
        );
        assert_eq!(
            TerminalBackend::parse("bwrap"),
            Some(TerminalBackend::Bubblewrap)
        );
        assert_eq!(
            TerminalBackend::parse("direct"),
            Some(TerminalBackend::Direct)
        );
        assert_eq!(TerminalBackend::parse("docker"), None);
        assert_eq!(
            TerminalProfile::parse("restricted"),
            Some(TerminalProfile::Restricted)
        );
        assert_eq!(
            TerminalProfile::parse("workspace"),
            Some(TerminalProfile::Workspace)
        );
        assert_eq!(
            TerminalProfile::parse("network"),
            Some(TerminalProfile::Network)
        );
        assert_eq!(TerminalProfile::parse("strict"), None);
    }

    #[test]
    fn defaults_are_bubblewrap_and_workspace() {
        let _guard = TEST_LOCK.lock().unwrap();
        reset_config();
        assert_eq!(
            terminal_config(),
            (TerminalBackend::Bubblewrap, TerminalProfile::Workspace)
        );
    }

    #[test]
    fn only_bubblewrap_counts_as_a_sandbox_backend() {
        assert!(sandbox_backend_selected_for(TerminalBackend::Bubblewrap));
        assert!(!sandbox_backend_selected_for(TerminalBackend::Direct));
        let _guard = TEST_LOCK.lock().unwrap();
        reset_config();
        assert!(sandbox_backend_selected());
        apply_terminal_config(TerminalBackend::Direct, TerminalProfile::Workspace);
        assert!(!sandbox_backend_selected());
        reset_config();
    }

    #[test]
    fn env_wins_over_the_session_applied_config() {
        let _guard = TEST_LOCK.lock().unwrap();
        reset_config();
        apply_terminal_config(TerminalBackend::Direct, TerminalProfile::Network);
        assert_eq!(
            terminal_config(),
            (TerminalBackend::Direct, TerminalProfile::Network)
        );
        std::env::set_var("PANTHEON_SANDBOX_BACKEND", "bubblewrap");
        std::env::set_var("PANTHEON_SANDBOX_PROFILE", "restricted");
        assert_eq!(
            terminal_config(),
            (TerminalBackend::Bubblewrap, TerminalProfile::Restricted)
        );
        reset_config();
    }

    #[test]
    fn restricted_never_grants_network_and_is_read_only() {
        let _guard = TEST_LOCK.lock().unwrap();
        reset_config();
        apply_terminal_config(TerminalBackend::Bubblewrap, TerminalProfile::Restricted);
        assert!(!effective_shell_network(true));
        assert!(!effective_shell_network(false));
        assert!(shell_writable_paths("/work").is_empty());
        reset_config();
    }

    #[test]
    fn network_profile_defaults_network_on_workspace_keeps_the_request() {
        let _guard = TEST_LOCK.lock().unwrap();
        reset_config();
        apply_terminal_config(TerminalBackend::Bubblewrap, TerminalProfile::Network);
        assert!(effective_shell_network(false));
        apply_terminal_config(TerminalBackend::Bubblewrap, TerminalProfile::Workspace);
        assert!(!effective_shell_network(false));
        assert!(effective_shell_network(true));
        assert_eq!(shell_writable_paths("/work"), vec!["/work".to_string()]);
        reset_config();
    }

    #[test]
    fn probe_names_the_cause_in_plain_language() {
        let probe = probe_bubblewrap();
        // Environment-agnostic: this VM may or may not have a working
        // bwrap. Whatever the outcome, the reason must be non-empty and
        // consistent with it.
        assert!(!probe.reason.is_empty());
        match (probe.found, probe.userns_allowed) {
            (false, _) => {
                assert!(probe.reason.contains("not installed"));
                assert!(probe.reason.contains("direct backend"));
            }
            (true, Some(true)) => {
                assert!(probe.reason.contains("works"));
            }
            (true, Some(false)) => {
                assert!(
                    probe.reason.contains("user namespace")
                        || probe.reason.contains("failed to start")
                );
            }
            (true, None) => {
                assert!(probe.reason.contains("did not finish"));
            }
        }
    }

    #[test]
    fn userns_refused_needs_both_a_refusal_and_a_namespace_word() {
        assert!(userns_refused(
            "bwrap: Failed RTM_NEWADDR: Operation not permitted, uid map failed"
        ));
        assert!(!userns_refused("bwrap: command not found"));
        assert!(!userns_refused("Operation not permitted"));
    }
}
