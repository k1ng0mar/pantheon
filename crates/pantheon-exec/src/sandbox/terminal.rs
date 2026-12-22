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
    /// Run inside an isolated Docker container, one `docker run` per
    /// command, fail closed when the daemon or image is unavailable.
    Docker,
    /// Run on a remote host over `ssh`, fail closed when the host is
    /// unreachable or no host is configured.
    Ssh,
}

impl TerminalBackend {
    /// Parse a backend name from config or env. Accepts `bwrap` as an
    /// alias for `bubblewrap`, and `local` / `none` for `direct`.
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "bubblewrap" | "bwrap" => Some(Self::Bubblewrap),
            "direct" | "local" | "none" => Some(Self::Direct),
            "docker" => Some(Self::Docker),
            "ssh" => Some(Self::Ssh),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Bubblewrap => "bubblewrap",
            Self::Direct => "direct",
            Self::Docker => "docker",
            Self::Ssh => "ssh",
        }
    }

    /// One line for the setup wizard: matter-of-fact, no warning.
    pub fn description(&self) -> &'static str {
        match self {
            Self::Bubblewrap => "Isolated Linux user-namespace sandbox",
            Self::Direct => "Run commands directly on this machine",
            Self::Docker => "Isolated container environment",
            Self::Ssh => "Run commands on a remote host",
        }
    }
}

/// The per-backend settings a backend needs beyond its name: the Docker
/// image commands run in, and the SSH host (and port) commands run on.
/// Defaults are the wizard's: `ubuntu:24.04`, no SSH host until the
/// operator names one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalSettings {
    pub docker_image: String,
    pub ssh_host: Option<String>,
    pub ssh_port: Option<u16>,
}

impl Default for TerminalSettings {
    fn default() -> Self {
        Self {
            docker_image: "ubuntu:24.04".to_string(),
            ssh_host: None,
            ssh_port: None,
        }
    }
}

/// Quote one shell word so it survives a remote shell verbatim:
/// single-quote it, escaping an embedded quote as `'\''`. Used to build
/// the single remote command string `ssh` runs.
pub fn shell_quote(word: &str) -> String {
    let mut out = String::with_capacity(word.len() + 2);
    out.push('\'');
    for ch in word.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

/// Whether an executable binary is on PATH. A PATH scan, no spawn.
pub fn binary_on_path(name: &str) -> bool {
    let Some(paths) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&paths).any(|dir| {
        let candidate = dir.join(name);
        candidate.is_file() && is_executable(&candidate)
    })
}

/// Whether a `bwrap` binary is on PATH. A PATH scan, no spawn: the
/// wizard tags Bubblewrap "not installed" from this before the list is
/// shown, and the full probe still runs after the backend is picked,
/// because a present binary can still fail to start a sandbox.
pub fn bwrap_found() -> bool {
    cfg!(target_os = "linux") && binary_on_path("bwrap")
}

/// Whether a `docker` binary is on PATH. Uses the same lookup the
/// runner uses (`PANTHEON_SANDBOX_PATH`, then PATH), so a probe and the
/// command it gates never disagree about which binary exists.
pub fn docker_found() -> bool {
    super::runner::find_binary("docker").is_some()
}

/// Whether an `ssh` binary is on PATH, same lookup as [`docker_found`].
pub fn ssh_found() -> bool {
    super::runner::find_binary("ssh").is_some()
}

#[cfg(unix)]
fn is_executable(path: &std::path::Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .map(|m| m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

#[cfg(not(unix))]
fn is_executable(path: &std::path::Path) -> bool {
    path.is_file()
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

    /// One line for the setup wizard.
    pub fn description(&self) -> &'static str {
        match self {
            Self::Restricted => "read-only, loopback only",
            Self::Workspace => "writable, loopback only",
            Self::Network => "writable, host network",
        }
    }
}

/// The `[sandbox]` choice the session applied at startup, plus the
/// per-backend settings. Env vars are read per call and win over this;
/// the lock only ever holds a value a session explicitly applied, never
/// a default.
static CONFIGURED: RwLock<Option<(TerminalBackend, TerminalProfile, TerminalSettings)>> =
    RwLock::new(None);

/// Record the `[sandbox]` backend, profile and settings for this
/// process. Called once at session construction from the loaded config;
/// a later call replaces the earlier one, so a reloaded session
/// re-applies.
pub fn apply_terminal_config(backend: TerminalBackend, profile: TerminalProfile) {
    apply_terminal_config_full(backend, profile, TerminalSettings::default());
}

/// Record the `[sandbox]` backend, profile and settings for this
/// process, settings included.
pub fn apply_terminal_config_full(
    backend: TerminalBackend,
    profile: TerminalProfile,
    settings: TerminalSettings,
) {
    if let Ok(mut slot) = CONFIGURED.write() {
        *slot = Some((backend, profile, settings));
    }
}

/// The effective backend and profile: env, then the session-applied
/// config, then the defaults (bubblewrap / workspace).
pub fn terminal_config() -> (TerminalBackend, TerminalProfile) {
    let (backend, profile, _) = terminal_config_full();
    (backend, profile)
}

/// The effective backend, profile and settings: env, then the
/// session-applied config, then the defaults. Env wins so an operator
/// can override a saved choice for one run without rewriting config:
/// `PANTHEON_SANDBOX_BACKEND` / `PANTHEON_SANDBOX_PROFILE` /
/// `PANTHEON_SANDBOX_DOCKER_IMAGE` / `PANTHEON_SSH_HOST` /
/// `PANTHEON_SSH_PORT`.
pub fn terminal_config_full() -> (TerminalBackend, TerminalProfile, TerminalSettings) {
    let backend = std::env::var("PANTHEON_SANDBOX_BACKEND")
        .ok()
        .and_then(|v| TerminalBackend::parse(&v));
    let profile = std::env::var("PANTHEON_SANDBOX_PROFILE")
        .ok()
        .and_then(|v| TerminalProfile::parse(&v));
    let configured = CONFIGURED.read().ok().and_then(|slot| slot.clone());
    let mut settings = configured.as_ref().map(|c| c.2.clone()).unwrap_or_default();
    if let Some(image) = std::env::var("PANTHEON_SANDBOX_DOCKER_IMAGE")
        .ok()
        .filter(|v| !v.trim().is_empty())
    {
        settings.docker_image = image;
    }
    if let Some(host) = std::env::var("PANTHEON_SSH_HOST")
        .ok()
        .filter(|v| !v.trim().is_empty())
    {
        settings.ssh_host = Some(host);
    }
    if let Some(port) = std::env::var("PANTHEON_SSH_PORT")
        .ok()
        .and_then(|v| v.trim().parse::<u16>().ok())
    {
        settings.ssh_port = Some(port);
    }
    // Option-injection guard, applied to every source (env and config):
    // the host and image travel as bare argv words to `ssh`/`docker run`,
    // so a leading dash would be parsed as a flag (`-oProxyCommand=...`
    // runs a local command). An invalid host is dropped (the ssh backend
    // then fails closed with no host); an invalid image falls back to
    // the default. The spawn builders re-check, defence in depth.
    if let Some(host) = &settings.ssh_host {
        if !valid_ssh_host(host) {
            settings.ssh_host = None;
        }
    }
    if !valid_docker_image(&settings.docker_image) {
        settings.docker_image = TerminalSettings::default().docker_image;
    }
    (
        backend
            .or(configured.as_ref().map(|c| c.0))
            .unwrap_or_default(),
        profile
            .or(configured.as_ref().map(|c| c.1))
            .unwrap_or_default(),
        settings,
    )
}

/// An ssh destination that cannot be read as an option: no leading dash,
/// no whitespace or control characters, only the characters a
/// `user@host`, host alias, or `[ipv6]` destination uses.
pub fn valid_ssh_host(host: &str) -> bool {
    !host.is_empty()
        && !host.starts_with('-')
        && host.chars().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '@' | ':' | '[' | ']' | '%')
        })
}

/// A docker image reference that cannot be read as a `docker run` flag:
/// no leading dash, no whitespace or control characters.
pub fn valid_docker_image(image: &str) -> bool {
    !image.is_empty()
        && !image.starts_with('-')
        && image
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '/' | ':' | '@'))
}

/// Whether a backend is a sandbox backend: bubblewrap, docker and ssh
/// are; direct is an explicit operator choice to run without isolation,
/// so there is no sandbox to fall back from and nothing to warn about.
pub fn sandbox_backend_selected_for(backend: TerminalBackend) -> bool {
    matches!(
        backend,
        TerminalBackend::Bubblewrap | TerminalBackend::Docker | TerminalBackend::Ssh
    )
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

/// A spawn error that can clear on its own: EINTR/EAGAIN/EMFILE/ENFILE and,
/// on Unix, ETXTBSY (a sibling thread's fork briefly holding a freshly
/// written stub's write fd makes exec fail with "Text file busy"). On macOS
/// posix_spawn reports EINVAL instead when exec'ing a script whose write fd
/// is still open, so that is transient there too.
pub(super) fn transient_spawn_error(e: &std::io::Error) -> bool {
    if matches!(
        e.kind(),
        std::io::ErrorKind::Interrupted | std::io::ErrorKind::WouldBlock
    ) {
        return true;
    }
    #[cfg(unix)]
    {
        if matches!(
            e.raw_os_error(),
            Some(libc::EAGAIN | libc::EINTR | libc::EMFILE | libc::ENFILE | libc::ETXTBSY)
        ) {
            return true;
        }
    }
    #[cfg(target_os = "macos")]
    {
        if e.raw_os_error() == Some(libc::EINVAL) {
            return true;
        }
    }
    false
}

/// Spawn `cmd`, retrying briefly on transient errors. A sibling thread's
/// fork can inherit a freshly written stub script's write fd for a few
/// milliseconds, so exec fails with ETXTBSY; retrying like the gateway and
/// browser spawners closes that race for every sandbox spawn path.
pub(crate) fn spawn_with_retry(
    cmd: &mut std::process::Command,
) -> std::io::Result<std::process::Child> {
    const ATTEMPTS: u32 = 50;
    let mut attempt = 0;
    loop {
        match cmd.spawn() {
            Ok(child) => return Ok(child),
            Err(e) if attempt < ATTEMPTS && transient_spawn_error(&e) => {
                attempt += 1;
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(e) => return Err(e),
        }
    }
}

fn run_with_timeout(program: &str, args: &[&str], secs: u64) -> Option<(bool, String)> {
    use std::io::Read;
    let mut cmd = std::process::Command::new(program);
    cmd.args(args)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut child = spawn_with_retry(&mut cmd).ok()?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let out_h = std::thread::spawn(move || {
        let mut out_text = String::new();
        if let Some(mut o) = stdout {
            let _ = o.read_to_string(&mut out_text);
        }
        out_text
    });
    let err_h = std::thread::spawn(move || {
        let mut err_text = String::new();
        if let Some(mut e) = stderr {
            let _ = e.read_to_string(&mut err_text);
        }
        err_text
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(secs);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            // Timed out (or wait failed): kill the child instead of
            // leaking it to a detached waiter thread.
            Ok(None) | Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = out_h.join();
                let _ = err_h.join();
                return None;
            }
        }
    };
    let stdout = out_h.join().unwrap_or_default();
    let stderr = err_h.join().unwrap_or_default();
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
        if self.userns_allowed == Some(false)
            && self
                .reason
                .contains("apparmor_restrict_unprivileged_userns")
        {
            return "sudo sysctl kernel.apparmor_restrict_unprivileged_userns=0";
        }
        if self.userns_allowed == Some(false) {
            return "check the host sandbox restrictions (mounts/namespaces refused)";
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
    // Mirror the real Container boundary (runner.rs): --proc/--dev/
    // tmpfs mounts and the pid/cgroup/uts/ipc namespaces. The old
    // probe only unshared the user namespace, so it passed on hosts
    // where a real Execute then died mounting proc (complaint 56).
    let Some((started, output)) = run_with_timeout(
        "bwrap",
        &[
            "--die-with-parent",
            "--ro-bind",
            "/",
            "/",
            "--dev",
            "/dev",
            "--proc",
            "/proc",
            "--tmpfs",
            "/tmp",
            "--tmpfs",
            "/var/tmp",
            "--unshare-user",
            "--cap-drop",
            "ALL",
            "--unshare-pid",
            "--unshare-cgroup",
            "--unshare-uts",
            "--unshare-ipc",
            "--unshare-net",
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

/// What a Docker or SSH probe found, in plain language. The wizard
/// shows `reason`; `/doctor` reports the same outcome.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackendProbe {
    /// Whether a command can run under this backend right now.
    pub ok: bool,
    /// Plain-language summary: what works, or why it does not and what
    /// fixes it.
    pub reason: String,
}

/// Probe Docker at setup time: is the binary there, is the daemon
/// reachable, is the image present locally. Each failure names its fix;
/// a missing image is a failure, not a silent pull, so setup never
/// starts a multi-hundred-megabyte download the operator did not ask for.
pub fn probe_docker(image: &str) -> BackendProbe {
    if !valid_docker_image(image) {
        return BackendProbe {
            ok: false,
            reason: format!("docker image {image:?} is not a valid image reference."),
        };
    }
    let Some(docker) = super::runner::find_binary("docker") else {
        return BackendProbe {
            ok: false,
            reason: "docker is not installed (not found on PATH). Install Docker, \
                 or choose another backend."
                .to_string(),
        };
    };
    let docker = docker.to_string_lossy().into_owned();
    match run_with_timeout(&docker, &["info"], 5) {
        None => BackendProbe {
            ok: false,
            reason: "docker is installed but `docker info` did not finish in time. \
                 Start the Docker daemon, or choose another backend."
                .to_string(),
        },
        Some((false, _)) => BackendProbe {
            ok: false,
            reason: "docker is installed but the daemon is not reachable (`docker \
                 info` failed). Start the Docker daemon, or choose another backend."
                .to_string(),
        },
        Some((true, _)) => match run_with_timeout(&docker, &["image", "inspect", image], 5) {
            Some((true, _)) => BackendProbe {
                ok: true,
                reason: format!("docker works: daemon reachable, image {image} present locally."),
            },
            _ => BackendProbe {
                ok: false,
                reason: format!(
                    "docker image {image} is not present locally. Pull it with \
                     `docker pull {image}`, or choose another backend."
                ),
            },
        },
    }
}

/// Probe SSH at setup time: is a host configured, is the binary there,
/// does the host answer a key-based login. `BatchMode` means no password
/// prompt ever: a host that needs one fails here with the fix, instead
/// of hanging the wizard.
pub fn probe_ssh(host: Option<&str>, port: Option<u16>) -> BackendProbe {
    let Some(host) = host.filter(|h| valid_ssh_host(h)) else {
        return BackendProbe {
            ok: false,
            reason: "no valid SSH host configured. Set [sandbox] ssh_host (user@host) \
                 in setup, or choose another backend."
                .to_string(),
        };
    };
    let Some(ssh) = super::runner::find_binary("ssh") else {
        return BackendProbe {
            ok: false,
            reason: "ssh is not installed (not found on PATH). Install an SSH \
                 client, or choose another backend."
                .to_string(),
        };
    };
    let ssh = ssh.to_string_lossy().into_owned();
    let mut args: Vec<&str> = vec!["-o", "BatchMode=yes", "-o", "ConnectTimeout=5"];
    let port_arg;
    if let Some(port) = port {
        port_arg = port.to_string();
        args.push("-p");
        args.push(&port_arg);
    }
    args.push(host);
    args.push("true");
    match run_with_timeout(&ssh, &args, 10) {
        None => BackendProbe {
            ok: false,
            reason: format!(
                "ssh to {host} did not finish in time. Check the host is reachable, \
                 or choose another backend."
            ),
        },
        Some((true, _)) => BackendProbe {
            ok: true,
            reason: format!("ssh works: {host} answered."),
        },
        Some((false, output)) => {
            let first = output.lines().next().unwrap_or("").trim();
            let reason = if output.contains("Host key verification failed") {
                format!(
                    "ssh refused the host key for {host}. Run `ssh {host}` once by hand \
                     to accept it, or choose another backend."
                )
            } else if output.contains("Permission denied (publickey")
                || output.contains("Permission denied, please try again")
            {
                format!(
                    "ssh to {host} refused the login. Add this machine's public key to \
                     the host's authorized_keys, or choose another backend."
                )
            } else if output.contains("Connection refused")
                || output.contains("Connection timed out")
                || output.contains("Could not resolve hostname")
                || output.contains("Name or service not known")
            {
                format!("ssh could not reach {host}: {first}. Check the host and port, or choose another backend.")
            } else {
                format!("ssh to {host} failed: {first}. Check the host, or choose another backend.")
            };
            BackendProbe { ok: false, reason }
        }
    }
}

/// Why the selected backend cannot run anything at all, without a probe:
/// a missing binary or, for SSH, a missing host. `None` when the backend
/// needs a probe to tell. Used by the fail-closed gate so the refusal
/// names the cause instead of only saying the wrapper is missing.
pub fn backend_unavailable_reason() -> Option<String> {
    let (backend, _, settings) = terminal_config_full();
    match backend {
        TerminalBackend::Docker if !docker_found() => {
            Some("docker is not installed (not found on PATH)".to_string())
        }
        TerminalBackend::Ssh
            if settings
                .ssh_host
                .as_deref()
                .is_none_or(|h| h.trim().is_empty()) =>
        {
            Some("no SSH host configured (set [sandbox] ssh_host)".to_string())
        }
        TerminalBackend::Ssh if !ssh_found() => {
            Some("ssh is not installed (not found on PATH)".to_string())
        }
        _ => None,
    }
}

/// Whether the selected remote backend (Docker or SSH) can run a command
/// right now, from its probe, cached for 60 seconds so every shell call
/// does not pay for a daemon round-trip or an SSH handshake. Bubblewrap
/// and direct never reach this: `true` with no reason, there is nothing
/// remote to check.
type ProbeCache =
    std::sync::Mutex<std::collections::HashMap<String, (bool, String, std::time::Instant)>>;
static PROBE_CACHE: std::sync::LazyLock<ProbeCache> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));

#[cfg(test)]
pub(crate) fn clear_remote_probe_cache() {
    if let Ok(mut cache) = PROBE_CACHE.lock() {
        cache.clear();
    }
}

pub fn check_remote_backend() -> (bool, String) {
    let (backend, _, settings) = terminal_config_full();
    let key = match backend {
        TerminalBackend::Docker => format!("docker:{}", settings.docker_image),
        TerminalBackend::Ssh => format!(
            "ssh:{}:{}",
            settings.ssh_host.clone().unwrap_or_default(),
            settings.ssh_port.map(|p| p.to_string()).unwrap_or_default()
        ),
        _ => return (true, String::new()),
    };
    if let Ok(cache) = PROBE_CACHE.lock() {
        if let Some((ok, reason, at)) = cache.get(&key) {
            if at.elapsed() < std::time::Duration::from_secs(60) {
                return (*ok, reason.clone());
            }
        }
    }
    let probe = match backend {
        TerminalBackend::Docker => probe_docker(&settings.docker_image),
        TerminalBackend::Ssh => probe_ssh(settings.ssh_host.as_deref(), settings.ssh_port),
        _ => unreachable!(),
    };
    let result = (probe.ok, probe.reason.clone());
    if let Ok(mut cache) = PROBE_CACHE.lock() {
        cache.insert(key, (probe.ok, probe.reason, std::time::Instant::now()));
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssh_host_and_docker_image_reject_option_injection() {
        assert!(valid_ssh_host("user@host.example"));
        assert!(valid_ssh_host("my-alias"));
        assert!(valid_ssh_host("user@[::1]"));
        assert!(!valid_ssh_host("-oProxyCommand=evil"));
        assert!(!valid_ssh_host("-luser"));
        assert!(!valid_ssh_host("host name"));
        assert!(!valid_ssh_host(""));
        assert!(valid_docker_image("ubuntu:24.04"));
        assert!(valid_docker_image("ghcr.io/owner/image@sha256:abc123"));
        assert!(!valid_docker_image("--privileged"));
        assert!(!valid_docker_image("-v/:/host"));
        assert!(!valid_docker_image("image name"));
        assert!(!valid_docker_image(""));
    }

    #[cfg(unix)]
    #[test]
    fn transient_spawn_error_includes_text_file_busy() {
        let busy = std::io::Error::from_raw_os_error(libc::ETXTBSY);
        assert!(transient_spawn_error(&busy));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn transient_spawn_error_includes_macos_einval() {
        let busy = std::io::Error::from_raw_os_error(libc::EINVAL);
        assert!(transient_spawn_error(&busy));
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn transient_spawn_error_does_not_treat_einval_as_transient() {
        let invalid = std::io::Error::from_raw_os_error(libc::EINVAL);
        assert!(!transient_spawn_error(&invalid));
    }

    #[cfg(unix)]
    #[test]
    fn run_with_timeout_retries_text_file_busy() {
        use std::os::unix::fs::PermissionsExt;
        let _guard = crate::sandbox::test_env_guard();
        let dir = std::env::temp_dir().join(format!(
            "pantheon-terminal-etxtbsy-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("stub.sh");
        std::fs::write(&script, "#!/bin/sh\necho retried\n").unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let writer = std::fs::OpenOptions::new()
            .write(true)
            .open(&script)
            .unwrap();
        let release = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(50));
            drop(writer);
        });
        let out = run_with_timeout(script.to_str().unwrap(), &[], 5);
        release.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        let (ok, output) = out.expect("ETXTBSY must be retried");
        assert!(ok, "stub should succeed: {output}");
        assert!(output.contains("retried"), "stub output: {output}");
    }

    // These tests mutate process env and the session-applied config, so
    // they run one at a time under one lock. Other tests never touch
    // either global, so nothing outside this module can observe them.
    fn reset_config() {
        if let Ok(mut slot) = CONFIGURED.write() {
            *slot = None;
        }
        std::env::remove_var("PANTHEON_SANDBOX_BACKEND");
        std::env::remove_var("PANTHEON_SANDBOX_PROFILE");
        std::env::remove_var("PANTHEON_SANDBOX_DOCKER_IMAGE");
        std::env::remove_var("PANTHEON_SSH_HOST");
        std::env::remove_var("PANTHEON_SSH_PORT");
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
        assert_eq!(
            TerminalBackend::parse("docker"),
            Some(TerminalBackend::Docker)
        );
        assert_eq!(TerminalBackend::parse("ssh"), Some(TerminalBackend::Ssh));
        assert_eq!(
            TerminalBackend::parse("local"),
            Some(TerminalBackend::Direct)
        );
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
        let _guard = crate::sandbox::test_env_guard();
        reset_config();
        assert_eq!(
            terminal_config(),
            (TerminalBackend::Bubblewrap, TerminalProfile::Workspace)
        );
    }

    #[test]
    fn sandbox_backends_are_bubblewrap_docker_and_ssh() {
        assert!(sandbox_backend_selected_for(TerminalBackend::Bubblewrap));
        assert!(sandbox_backend_selected_for(TerminalBackend::Docker));
        assert!(sandbox_backend_selected_for(TerminalBackend::Ssh));
        assert!(!sandbox_backend_selected_for(TerminalBackend::Direct));
        let _guard = crate::sandbox::test_env_guard();
        reset_config();
        assert!(sandbox_backend_selected());
        apply_terminal_config(TerminalBackend::Direct, TerminalProfile::Workspace);
        assert!(!sandbox_backend_selected());
        reset_config();
    }

    #[test]
    fn env_wins_over_the_session_applied_config() {
        let _guard = crate::sandbox::test_env_guard();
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
        let _guard = crate::sandbox::test_env_guard();
        reset_config();
        apply_terminal_config(TerminalBackend::Bubblewrap, TerminalProfile::Restricted);
        assert!(!effective_shell_network(true));
        assert!(!effective_shell_network(false));
        assert!(shell_writable_paths("/work").is_empty());
        reset_config();
    }

    #[test]
    fn network_profile_defaults_network_on_workspace_keeps_the_request() {
        let _guard = crate::sandbox::test_env_guard();
        reset_config();
        apply_terminal_config(TerminalBackend::Bubblewrap, TerminalProfile::Network);
        assert!(effective_shell_network(false));
        apply_terminal_config(TerminalBackend::Bubblewrap, TerminalProfile::Workspace);
        assert!(!effective_shell_network(false));
        assert!(effective_shell_network(true));
        assert_eq!(shell_writable_paths("/work"), vec!["/work".to_string()]);
        reset_config();
    }

    #[cfg(unix)]
    #[test]
    fn bwrap_found_scans_path_for_an_executable() {
        use std::os::unix::fs::PermissionsExt;
        let _guard = crate::sandbox::test_env_guard();
        let dir = std::env::temp_dir().join(format!("pantheon-bwrap-found-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let fake = dir.join("bwrap");
        std::fs::write(&fake, "#!/bin/sh\n").unwrap();
        let old_path = std::env::var_os("PATH");
        std::env::set_var("PATH", &dir);
        // Not executable yet: not found.
        assert!(!bwrap_found());
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        if cfg!(target_os = "linux") {
            assert!(bwrap_found(), "an executable bwrap on PATH is found");
        }
        match old_path {
            Some(p) => std::env::set_var("PATH", p),
            None => std::env::remove_var("PATH"),
        }
        let _ = std::fs::remove_dir_all(&dir);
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
    fn shell_quote_survives_a_remote_shell_verbatim() {
        assert_eq!(shell_quote("echo hi"), "'echo hi'");
        assert_eq!(shell_quote("it's"), "'it'\\''s'");
        assert_eq!(shell_quote(""), "''");
        assert_eq!(shell_quote("a$b`c"), "'a$b`c'");
    }

    #[cfg(unix)]
    #[test]
    fn docker_probe_needs_a_binary_a_daemon_and_the_image() {
        use std::os::unix::fs::PermissionsExt;
        let _guard = crate::sandbox::test_env_guard();
        let dir =
            std::env::temp_dir().join(format!("pantheon-docker-probe-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // A stub docker: `info` succeeds, `image inspect` succeeds only
        // for the image named `present:1`.
        std::fs::write(
            dir.join("docker"),
            "#!/bin/sh\nif [ \"$1\" = \"info\" ]; then exit 0; fi\nif [ \"$1\" = \"image\" ] && [ \"$3\" = \"present:1\" ]; then exit 0; fi\nexit 1\n",
        )
        .unwrap();
        std::fs::set_permissions(dir.join("docker"), std::fs::Permissions::from_mode(0o755))
            .unwrap();
        let old_path = std::env::var_os("PATH");
        std::env::set_var("PATH", &dir);
        assert!(docker_found());
        let ok = probe_docker("present:1");
        assert!(ok.ok, "daemon up and image present: {}", ok.reason);
        let missing = probe_docker("absent:1");
        assert!(!missing.ok);
        assert!(
            missing.reason.contains("docker pull absent:1"),
            "{}",
            missing.reason
        );
        match old_path {
            Some(p) => std::env::set_var("PATH", p),
            None => std::env::remove_var("PATH"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn ssh_probe_needs_a_host_and_a_key_login() {
        use std::os::unix::fs::PermissionsExt;
        let _guard = crate::sandbox::test_env_guard();
        // No host at all: a plain reason, no spawn.
        let no_host = probe_ssh(None, None);
        assert!(!no_host.ok);
        assert!(
            no_host.reason.contains("no valid SSH host configured"),
            "{}",
            no_host.reason
        );
        let dir = std::env::temp_dir().join(format!("pantheon-ssh-probe-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // A stub ssh: succeeds for `good@host`, refuses the key otherwise.
        std::fs::write(
            dir.join("ssh"),
            "#!/bin/sh\nfor a in \"$@\"; do if [ \"$a\" = \"good@host\" ]; then exit 0; fi; done\necho 'Permission denied (publickey).' >&2\nexit 255\n",
        )
        .unwrap();
        std::fs::set_permissions(dir.join("ssh"), std::fs::Permissions::from_mode(0o755)).unwrap();
        let old_path = std::env::var_os("PATH");
        std::env::set_var("PATH", &dir);
        assert!(ssh_found());
        let ok = probe_ssh(Some("good@host"), None);
        assert!(ok.ok, "{}", ok.reason);
        let refused = probe_ssh(Some("bad@host"), None);
        assert!(!refused.ok);
        assert!(
            refused.reason.contains("authorized_keys"),
            "{}",
            refused.reason
        );
        match old_path {
            Some(p) => std::env::set_var("PATH", p),
            None => std::env::remove_var("PATH"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn settings_come_from_env_over_config() {
        let _guard = crate::sandbox::test_env_guard();
        reset_config();
        apply_terminal_config_full(
            TerminalBackend::Docker,
            TerminalProfile::Workspace,
            TerminalSettings {
                docker_image: "config-image:1".to_string(),
                ssh_host: Some("config@host".to_string()),
                ssh_port: Some(2222),
            },
        );
        let (_, _, settings) = terminal_config_full();
        assert_eq!(settings.docker_image, "config-image:1");
        assert_eq!(settings.ssh_host.as_deref(), Some("config@host"));
        assert_eq!(settings.ssh_port, Some(2222));
        std::env::set_var("PANTHEON_SANDBOX_DOCKER_IMAGE", "env-image:2");
        std::env::set_var("PANTHEON_SSH_HOST", "env@host");
        std::env::set_var("PANTHEON_SSH_PORT", "2200");
        let (_, _, settings) = terminal_config_full();
        assert_eq!(settings.docker_image, "env-image:2");
        assert_eq!(settings.ssh_host.as_deref(), Some("env@host"));
        assert_eq!(settings.ssh_port, Some(2200));
        reset_config();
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
