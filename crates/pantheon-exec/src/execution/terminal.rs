//! Direct and SSH terminal backend selection.
//!
//! SSH is a transport, not a local fallback. If it is selected but unavailable,
//! callers receive an error; the command is never run locally instead.

use pantheon_api::error::{Layer, PantheonError};
use std::io::Read as _;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::RwLock;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TerminalBackend {
    #[default]
    Direct,
    Ssh,
}

impl TerminalBackend {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "direct" | "local" => Some(Self::Direct),
            "ssh" => Some(Self::Ssh),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Direct => "direct",
            Self::Ssh => "ssh",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Direct => "Run commands directly in this environment",
            Self::Ssh => "Run terminal commands on a remote host",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TerminalSettings {
    pub ssh_host: Option<String>,
    pub ssh_port: Option<u16>,
}

static CONFIGURED: RwLock<Option<(TerminalBackend, TerminalSettings)>> = RwLock::new(None);

pub fn apply_terminal_config(backend: TerminalBackend, settings: TerminalSettings) {
    if let Ok(mut slot) = CONFIGURED.write() {
        *slot = Some((backend, settings));
    }
}

/// Resolve an explicit `[terminal]` config section without consulting the
/// environment or choosing a default. Session construction uses this to reject
/// invalid configuration early; shell and PTY calls resolve their own data
/// dir's section again so later config edits take effect without global state.
pub fn resolve_terminal_section(
    section: &pantheon_api::config::TerminalSection,
) -> Result<(TerminalBackend, TerminalSettings), PantheonError> {
    let value = section
        .backend
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .ok_or_else(|| {
            config_error(
                "EXEC_BACKEND_UNCONFIGURED",
                "[terminal] has no backend; choose `direct` or `ssh` explicitly".into(),
            )
        })?;
    let backend = TerminalBackend::parse(value).ok_or_else(|| {
        config_error(
            "EXEC_BACKEND_INVALID",
            format!("unknown terminal backend {value:?}; use `direct` or `ssh`; legacy sandbox backends are removed"),
        )
    })?;
    let settings = TerminalSettings {
        ssh_host: section
            .ssh_host
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string),
        ssh_port: section.ssh_port,
    };
    if settings.ssh_port == Some(0) {
        return Err(config_error(
            "EXEC_SSH_CONFIG",
            "[terminal] ssh_port must be between 1 and 65535".into(),
        ));
    }
    if let Some(host) = settings.ssh_host.as_deref() {
        if !valid_ssh_host(host) {
            return Err(config_error(
                "EXEC_SSH_CONFIG",
                format!("invalid SSH host {host:?}; use a host name or user@host without whitespace or a leading dash"),
            ));
        }
    }
    if backend == TerminalBackend::Ssh && settings.ssh_host.is_none() {
        return Err(config_error(
            "EXEC_SSH_UNAVAILABLE",
            "SSH is selected but [terminal] ssh_host is missing; no local fallback was attempted"
                .into(),
        ));
    }
    Ok((backend, settings))
}

/// Load a data directory's optional terminal section for session-owned
/// tools. Only a genuinely missing file means no section; an existing but
/// unreadable or invalid config is returned as an error.
pub fn terminal_section_for_data_dir(
    data_dir: &Path,
) -> Result<Option<pantheon_api::config::TerminalSection>, PantheonError> {
    match pantheon_api::config::Config::load(data_dir) {
        Ok(config) => Ok(config.terminal),
        Err(error)
            if error.code == "CONFIG_OPEN"
                && !pantheon_api::config::Config::path(data_dir).exists() =>
        {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

/// Replace process terminal configuration from a session's optional
/// `[terminal]` section. `None` explicitly clears earlier state; it never
/// means Direct. Resolving happens before taking the write lock so an invalid
/// new section cannot destroy a previously valid configuration.
pub fn configure_terminal(
    section: Option<&pantheon_api::config::TerminalSection>,
) -> Result<(), PantheonError> {
    let resolved = section.map(resolve_terminal_section).transpose()?;
    let mut slot = CONFIGURED.write().map_err(|_| {
        config_error(
            "EXEC_CONFIG",
            "terminal configuration lock is unavailable".into(),
        )
    })?;
    *slot = resolved;
    Ok(())
}

#[doc(hidden)]
pub fn clear_terminal_config() {
    if let Ok(mut slot) = CONFIGURED.write() {
        *slot = None;
    }
}

fn config_error(code: &str, cause: String) -> PantheonError {
    PantheonError::new(
        code,
        Layer::Runtime,
        false,
        cause,
        "run `pantheon setup` and choose Local or SSH, or set PANTHEON_TERMINAL_BACKEND=direct or ssh",
        "",
    )
}

fn reject_legacy_terminal_env() -> Result<(), PantheonError> {
    for key in [
        "PANTHEON_SANDBOX_BACKEND",
        "PANTHEON_SANDBOX_PROFILE",
        "PANTHEON_SANDBOX_DOCKER_IMAGE",
        "PANTHEON_SANDBOX_FALLBACK",
        "PANTHEON_SANDBOX_PATH",
    ] {
        if std::env::var_os(key).is_some() {
            return Err(config_error(
                "EXEC_LEGACY_CONFIG",
                format!(
                    "{key} selects a removed sandbox backend. Unset it and choose Direct or SSH with [terminal] or PANTHEON_TERMINAL_BACKEND; no command was run"
                ),
            ));
        }
    }
    Ok(())
}

/// Resolve environment overrides on top of an explicitly supplied base
/// configuration. No implicit Direct fallback is provided.
fn resolve_terminal_config(
    configured: Option<(TerminalBackend, TerminalSettings)>,
) -> Result<(TerminalBackend, TerminalSettings), PantheonError> {
    let env_backend = std::env::var("PANTHEON_TERMINAL_BACKEND")
        .ok()
        .filter(|value| !value.trim().is_empty());
    let backend = match env_backend.as_deref() {
        Some(value) => TerminalBackend::parse(value).ok_or_else(|| {
            config_error(
                "EXEC_BACKEND_INVALID",
                format!("unknown terminal backend {value:?}; use `direct` or `ssh`"),
            )
        })?,
        None => configured.as_ref().map(|entry| entry.0).ok_or_else(|| {
            config_error(
                "EXEC_BACKEND_UNCONFIGURED",
                "no terminal backend is configured; choose Direct or SSH before running commands"
                    .into(),
            )
        })?,
    };

    let mut settings = configured.map(|entry| entry.1).unwrap_or_default();
    if let Some(host) = std::env::var("PANTHEON_SSH_HOST")
        .ok()
        .filter(|value| !value.trim().is_empty())
    {
        settings.ssh_host = Some(host);
    }
    if let Some(port) = std::env::var("PANTHEON_SSH_PORT")
        .ok()
        .filter(|value| !value.trim().is_empty())
    {
        settings.ssh_port = Some(port.parse().map_err(|_| {
            config_error(
                "EXEC_SSH_CONFIG",
                format!("PANTHEON_SSH_PORT is not a valid port: {port:?}"),
            )
        })?);
    }
    if settings.ssh_port == Some(0) {
        return Err(config_error(
            "EXEC_SSH_CONFIG",
            "SSH port must be between 1 and 65535; no command was run".into(),
        ));
    }
    if let Some(host) = settings.ssh_host.as_deref() {
        if !valid_ssh_host(host) {
            return Err(config_error(
                "EXEC_SSH_CONFIG",
                format!("invalid SSH host {host:?}; use a host name or user@host without whitespace or a leading dash"),
            ));
        }
    }
    if backend == TerminalBackend::Ssh && settings.ssh_host.is_none() {
        return Err(config_error(
            "EXEC_SSH_UNAVAILABLE",
            "SSH is selected but no host is configured; set [terminal] ssh_host or PANTHEON_SSH_HOST; no local fallback was attempted"
                .into(),
        ));
    }
    Ok((backend, settings))
}

/// Resolve the process-global configuration explicitly installed by a
/// standalone embedder. Session-owned tools use
/// [`terminal_config_for_section`] instead, so one session cannot clear or
/// replace another session's backend.
pub fn terminal_config() -> Result<(TerminalBackend, TerminalSettings), PantheonError> {
    reject_legacy_terminal_env()?;
    let configured = CONFIGURED
        .read()
        .map_err(|_| {
            config_error(
                "EXEC_CONFIG",
                "terminal configuration lock is unavailable".into(),
            )
        })?
        .clone();
    resolve_terminal_config(configured)
}

/// Resolve a session's optional `[terminal]` section without reading global
/// state. Environment variables still override the section per call; an
/// absent section and absent environment remain unconfigured.
pub fn terminal_config_for_section(
    section: Option<&pantheon_api::config::TerminalSection>,
) -> Result<(TerminalBackend, TerminalSettings), PantheonError> {
    reject_legacy_terminal_env()?;
    let configured = section.map(resolve_terminal_section).transpose()?;
    resolve_terminal_config(configured)
}

/// Quote one shell word for the remote SSH command string.
pub fn shell_quote(word: &str) -> String {
    format!("'{}'", word.replace('\'', r"'\''"))
}

pub fn valid_ssh_host(host: &str) -> bool {
    !host.is_empty()
        && !host.starts_with('-')
        && host.chars().all(|character| {
            character.is_ascii_alphanumeric()
                || matches!(character, '.' | '-' | '_' | '@' | ':' | '[' | ']' | '%')
        })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackendProbe {
    pub ok: bool,
    pub reason: String,
}

/// Probe an SSH host without a password prompt. A timed-out probe is killed
/// and reaped; it is never left running in the background.
pub fn probe_ssh(host: Option<&str>, port: Option<u16>) -> BackendProbe {
    let Some(host) = host.filter(|host| valid_ssh_host(host)) else {
        return BackendProbe {
            ok: false,
            reason: "no valid SSH host configured. Set [terminal] ssh_host (user@host), or choose Direct.".into(),
        };
    };
    let Some(ssh) = super::runner::find_binary("ssh") else {
        return BackendProbe {
            ok: false,
            reason:
                "ssh is not installed (not found on PATH). Install an SSH client, or choose Direct."
                    .into(),
        };
    };
    let mut args: Vec<String> = vec![
        "-o".into(),
        "BatchMode=yes".into(),
        "-o".into(),
        "ConnectTimeout=5".into(),
    ];
    if let Some(port) = port {
        args.push("-p".into());
        args.push(port.to_string());
    }
    args.push(host.into());
    args.push("true".into());
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    match run_with_timeout(&ssh.to_string_lossy(), &refs, 10) {
        None => BackendProbe {
            ok: false,
            reason: format!("ssh to {host} did not finish in time; the probe was stopped. Check the host and port, or choose Direct."),
        },
        Some((true, _)) => BackendProbe {
            ok: true,
            reason: format!("ssh works: {host} answered."),
        },
        Some((false, output)) => {
            let first = output.lines().next().unwrap_or("").trim();
            let reason = if output.contains("Host key verification failed") {
                format!("ssh refused the host key for {host}. Run `ssh {host}` once by hand to accept it, or choose Direct.")
            } else if output.contains("Permission denied (publickey")
                || output.contains("Permission denied, please try again")
            {
                format!("ssh to {host} refused the login. Add this machine's public key to the host's authorized_keys, or choose Direct.")
            } else if output.contains("Connection refused")
                || output.contains("Connection timed out")
                || output.contains("Could not resolve hostname")
                || output.contains("Name or service not known")
            {
                format!("ssh could not reach {host}: {first}. Check the host and port, or choose Direct.")
            } else {
                format!("ssh to {host} failed: {first}. Check the host, or choose Direct.")
            };
            BackendProbe { ok: false, reason }
        }
    }
}

fn run_with_timeout(program: &str, args: &[&str], seconds: u64) -> Option<(bool, String)> {
    let mut child = Command::new(program)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;
    let stdout = child.stdout.take().map(|pipe| spawn_reader(pipe));
    let stderr = child.stderr.take().map(|pipe| spawn_reader(pipe));
    let deadline = Instant::now() + Duration::from_secs(seconds);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(25));
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    let mut output = String::new();
    for reader in [stdout, stderr].into_iter().flatten() {
        if let Ok(bytes) = reader.join() {
            output.push_str(&String::from_utf8_lossy(&bytes));
        }
    }
    status.map(|status| (status.success(), output))
}

fn spawn_reader<R>(mut pipe: R) -> std::thread::JoinHandle<Vec<u8>>
where
    R: std::io::Read + Send + 'static,
{
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = pipe.by_ref().take(64 * 1024).read_to_end(&mut bytes);
        bytes
    })
}

#[cfg(test)]
mod tests {
    use super::{
        configure_terminal, resolve_terminal_section, shell_quote, terminal_config_for_section,
        valid_ssh_host, TerminalBackend, CONFIGURED,
    };
    use pantheon_api::config::TerminalSection;

    #[test]
    fn backend_parser_accepts_only_direct_and_ssh() {
        assert_eq!(
            TerminalBackend::parse("direct"),
            Some(TerminalBackend::Direct)
        );
        assert_eq!(
            TerminalBackend::parse("local"),
            Some(TerminalBackend::Direct)
        );
        assert_eq!(TerminalBackend::parse("ssh"), Some(TerminalBackend::Ssh));
        assert_eq!(TerminalBackend::parse("bubblewrap"), None);
        assert_eq!(TerminalBackend::parse("docker"), None);
        assert_eq!(TerminalBackend::parse("unknown"), None);
    }

    #[test]
    fn ssh_host_rejects_option_injection() {
        assert!(valid_ssh_host("user@host.example"));
        assert!(valid_ssh_host("my-alias"));
        assert!(valid_ssh_host("user@[::1]"));
        assert!(!valid_ssh_host("-oProxyCommand=evil"));
        assert!(!valid_ssh_host("host name"));
        assert!(!valid_ssh_host(""));
    }

    #[test]
    fn terminal_section_never_defaults_or_accepts_legacy_backends() {
        let missing = resolve_terminal_section(&TerminalSection::default())
            .expect_err("an empty section is unconfigured");
        assert_eq!(missing.code, "EXEC_BACKEND_UNCONFIGURED");

        for legacy in ["bubblewrap", "docker"] {
            let error = resolve_terminal_section(&TerminalSection {
                backend: Some(legacy.into()),
                ..Default::default()
            })
            .expect_err("removed backends must be rejected");
            assert_eq!(error.code, "EXEC_BACKEND_INVALID");
        }

        let ssh = resolve_terminal_section(&TerminalSection {
            backend: Some("ssh".into()),
            ssh_host: Some("user@host".into()),
            ssh_port: Some(2222),
        })
        .expect("explicit SSH config resolves");
        assert_eq!(ssh.0, TerminalBackend::Ssh);
        assert_eq!(ssh.1.ssh_host.as_deref(), Some("user@host"));
        assert_eq!(ssh.1.ssh_port, Some(2222));

        let no_host = resolve_terminal_section(&TerminalSection {
            backend: Some("ssh".into()),
            ..Default::default()
        })
        .expect_err("SSH without a host must not run locally");
        assert_eq!(no_host.code, "EXEC_SSH_UNAVAILABLE");
    }

    #[test]
    fn absent_section_clears_a_previous_backend() {
        let _guard = crate::execution::test_env_guard();
        configure_terminal(Some(&TerminalSection {
            backend: Some("direct".into()),
            ..Default::default()
        }))
        .expect("Direct config applies");
        assert!(CONFIGURED.read().expect("config lock").is_some());

        configure_terminal(None).expect("absent config clears state");
        assert!(CONFIGURED.read().expect("config lock").is_none());
    }

    #[test]
    fn environment_ssh_port_zero_is_rejected() {
        struct RestoreEnv(Vec<(&'static str, Option<std::ffi::OsString>)>);
        impl Drop for RestoreEnv {
            fn drop(&mut self) {
                for (key, value) in self.0.drain(..) {
                    match value {
                        Some(value) => std::env::set_var(key, value),
                        None => std::env::remove_var(key),
                    }
                }
            }
        }

        let _guard = crate::execution::test_env_guard();
        const KEYS: &[&str] = &[
            "PANTHEON_TERMINAL_BACKEND",
            "PANTHEON_SSH_HOST",
            "PANTHEON_SSH_PORT",
            "PANTHEON_SANDBOX_BACKEND",
            "PANTHEON_SANDBOX_PROFILE",
            "PANTHEON_SANDBOX_DOCKER_IMAGE",
            "PANTHEON_SANDBOX_FALLBACK",
            "PANTHEON_SANDBOX_PATH",
        ];
        let _restore = RestoreEnv(
            KEYS.iter()
                .map(|key| (*key, std::env::var_os(key)))
                .collect(),
        );
        for key in KEYS {
            std::env::remove_var(key);
        }
        std::env::set_var("PANTHEON_SSH_PORT", "0");
        let error = terminal_config_for_section(Some(&TerminalSection {
            backend: Some("direct".into()),
            ..Default::default()
        }))
        .expect_err("port zero must be rejected even when Direct is selected");
        assert_eq!(error.code, "EXEC_SSH_CONFIG");
    }

    #[test]
    fn remote_shell_words_are_quoted() {
        assert_eq!(shell_quote("echo hi"), "'echo hi'");
        assert_eq!(shell_quote("a'b"), r"'a'\''b'");
    }
}
