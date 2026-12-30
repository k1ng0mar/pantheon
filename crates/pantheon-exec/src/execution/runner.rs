//! Bounded local and SSH process execution.
//!
//! This is not a security sandbox. Children inherit the local or remote user's
//! operating-system permissions. Environment scrubbing reduces accidental
//! secret inheritance; it does not prevent a process from reading files.

use super::profile::ExecutionProfile;
use super::terminal::{
    shell_quote, terminal_config, terminal_config_for_section, TerminalBackend, TerminalSettings,
};
use pantheon_api::error::{Layer, PantheonError};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

const OUTPUT_CAP_BYTES: usize = 2 * 1024 * 1024;

#[derive(Debug)]
pub struct ExecutionResult {
    pub output: String,
    pub exit_code: i32,
    pub timed_out: bool,
}

/// Transport-neutral terminal argv for `std::process::Command` and PTY users.
///
/// PTY implementations must provide their own process setup. In particular,
/// copying this spec does not apply the rlimits attached by
/// `build_terminal_command`; `portable-pty` supplies `setsid()` itself.
#[derive(Debug, Clone)]
pub struct TerminalCommand {
    pub program: OsString,
    pub args: Vec<OsString>,
    pub cwd: PathBuf,
    pub env: Vec<(OsString, OsString)>,
    pub backend: TerminalBackend,
}

pub(crate) fn find_binary(binary: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for directory in std::env::split_paths(&path) {
        let candidate = directory.join(binary);
        if is_executable(&candidate) {
            return Some(candidate);
        }
    }
    None
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.is_file()
        && path
            .metadata()
            .map(|metadata| metadata.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
}

#[cfg(not(unix))]
fn is_executable(path: &Path) -> bool {
    path.is_file()
}

fn scrubbed_env() -> Vec<(OsString, OsString)> {
    let mut env = Vec::new();
    let path = std::env::var_os("PATH").unwrap_or_else(|| {
        OsString::from("/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin")
    });
    env.push((OsString::from("PATH"), path));
    for key in [
        "HOME", "TMPDIR", "TEMP", "TMP", "LANG", "LC_ALL", "LC_CTYPE", "LANGUAGE", "TZ", "TERM",
    ] {
        if let Some(value) = std::env::var_os(key) {
            env.push((OsString::from(key), value));
        }
    }
    env
}

pub fn scrub_child_env(command: &mut Command) {
    command.env_clear();
    for (key, value) in scrubbed_env() {
        command.env(key, value);
    }
}

fn execution_error(code: &str, cause: String, recoverable: bool) -> PantheonError {
    PantheonError::new(
        code,
        Layer::Execution,
        recoverable,
        cause,
        "check the execution profile, terminal configuration, and system dependencies",
        "",
    )
}

fn valid_env_key(key: &str) -> bool {
    let mut characters = key.chars();
    characters
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
        && characters.all(|character| character.is_ascii_alphanumeric() || character == '_')
}

fn validate_extra_env(extra_env: &[(String, String)]) -> Result<(), PantheonError> {
    if let Some((key, _)) = extra_env.iter().find(|(key, _)| !valid_env_key(key)) {
        return Err(execution_error(
            "EXEC_ENV_INVALID",
            format!("invalid environment variable name {key:?}"),
            false,
        ));
    }
    Ok(())
}

/// Build a local child with scrubbed environment and generic Unix process
/// limits. This builder is for skills, LSP, MCP, and plugins; it never reads
/// the SSH terminal backend.
pub fn build_local_command(
    profile: &ExecutionProfile,
    program: &str,
    args: &[&str],
    cwd: &str,
) -> Command {
    let mut command = Command::new(program);
    command.args(args).current_dir(cwd);
    scrub_child_env(&mut command);
    confine_child(&mut command, profile);
    command
}

/// Construct terminal argv without attaching `std::process::Command` pre-exec
/// hooks. PTY callers use this directly; `pty = true` adds SSH PTY allocation.
fn terminal_command_resolved(
    program: &str,
    args: &[&str],
    cwd: &str,
    extra_env: &[(String, String)],
    pty: bool,
    backend: TerminalBackend,
    settings: TerminalSettings,
) -> Result<TerminalCommand, PantheonError> {
    validate_extra_env(extra_env)?;
    match backend {
        TerminalBackend::Direct => {
            let mut env = scrubbed_env();
            env.extend(
                extra_env
                    .iter()
                    .map(|(key, value)| (OsString::from(key), OsString::from(value))),
            );
            Ok(TerminalCommand {
                program: OsString::from(program),
                args: args.iter().map(OsString::from).collect(),
                cwd: PathBuf::from(cwd),
                env,
                backend,
            })
        }
        TerminalBackend::Ssh => {
            // Extra values would be embedded in the remote command string and
            // visible in the local ssh argv. Do not expose tokens that way.
            if !extra_env.is_empty() {
                return Err(execution_error(
                    "EXEC_SSH_ENV_UNSUPPORTED",
                    "this terminal call needs extra environment values, which cannot be sent over SSH without exposing them in process argv; run it Direct or use a secret-file transport; no command was run"
                        .into(),
                    false,
                ));
            }
            let host = settings.ssh_host.ok_or_else(|| {
                execution_error(
                    "EXEC_SSH_UNAVAILABLE",
                    "SSH is selected but no host is configured; no local fallback was attempted"
                        .into(),
                    false,
                )
            })?;
            let ssh = find_binary("ssh").ok_or_else(|| {
                execution_error(
                    "EXEC_SSH_UNAVAILABLE",
                    "ssh is not installed on PATH; no local fallback was attempted".into(),
                    false,
                )
            })?;
            let mut remote = format!("cd {} &&", shell_quote(cwd));
            remote.push(' ');
            remote.push_str(&shell_quote(program));
            for argument in args {
                remote.push(' ');
                remote.push_str(&shell_quote(argument));
            }
            let mut ssh_args: Vec<OsString> = vec![
                OsString::from("-o"),
                OsString::from("BatchMode=yes"),
                OsString::from("-o"),
                OsString::from("ConnectTimeout=10"),
            ];
            if pty {
                ssh_args.push(OsString::from("-tt"));
            }
            if let Some(port) = settings.ssh_port {
                ssh_args.push(OsString::from("-p"));
                ssh_args.push(OsString::from(port.to_string()));
            }
            ssh_args.push(OsString::from(host));
            ssh_args.push(OsString::from(remote));
            Ok(TerminalCommand {
                program: ssh.into_os_string(),
                args: ssh_args,
                cwd: PathBuf::from(cwd),
                env: scrubbed_env(),
                backend,
            })
        }
    }
}

/// Construct terminal argv using the explicit process-global configuration.
pub fn terminal_command(
    program: &str,
    args: &[&str],
    cwd: &str,
    extra_env: &[(String, String)],
    pty: bool,
) -> Result<TerminalCommand, PantheonError> {
    let (backend, settings) = terminal_config()?;
    terminal_command_resolved(program, args, cwd, extra_env, pty, backend, settings)
}

/// Construct terminal argv from a session's optional `[terminal]` section,
/// without reading or changing process-global configuration.
pub fn terminal_command_for_section(
    program: &str,
    args: &[&str],
    cwd: &str,
    extra_env: &[(String, String)],
    pty: bool,
    section: Option<&pantheon_api::config::TerminalSection>,
) -> Result<TerminalCommand, PantheonError> {
    let (backend, settings) = terminal_config_for_section(section)?;
    terminal_command_resolved(program, args, cwd, extra_env, pty, backend, settings)
}

fn command_from_terminal_spec(spec: &TerminalCommand, profile: &ExecutionProfile) -> Command {
    let mut command = Command::new(&spec.program);
    command.args(&spec.args).current_dir(&spec.cwd).env_clear();
    for (key, value) in &spec.env {
        command.env(key, value);
    }
    confine_child(&mut command, profile);
    command
}

/// Build a non-PTY shell command using the explicitly selected Direct or SSH
/// terminal backend.
pub fn build_terminal_command(
    profile: &ExecutionProfile,
    program: &str,
    args: &[&str],
    cwd: &str,
    extra_env: &[(String, String)],
) -> Result<Command, PantheonError> {
    let spec = terminal_command(program, args, cwd, extra_env, false)?;
    Ok(command_from_terminal_spec(&spec, profile))
}

/// Build a non-PTY command from a session's optional `[terminal]` section.
pub fn build_terminal_command_for_section(
    profile: &ExecutionProfile,
    program: &str,
    args: &[&str],
    cwd: &str,
    extra_env: &[(String, String)],
    section: Option<&pantheon_api::config::TerminalSection>,
) -> Result<Command, PantheonError> {
    let spec = terminal_command_for_section(program, args, cwd, extra_env, false, section)?;
    Ok(command_from_terminal_spec(&spec, profile))
}

/// Run a bounded local command with no spawn hook or extra environment.
pub fn run_local(
    profile: &ExecutionProfile,
    program: &str,
    args: &[&str],
    cwd: &str,
) -> Result<ExecutionResult, PantheonError> {
    run_local_with_spawn_hook_and_env(profile, program, args, cwd, None, &[])
}

pub fn run_local_with_spawn_hook_and_env(
    profile: &ExecutionProfile,
    program: &str,
    args: &[&str],
    cwd: &str,
    on_spawn: Option<&dyn Fn(u32)>,
    extra_env: &[(String, String)],
) -> Result<ExecutionResult, PantheonError> {
    validate_extra_env(extra_env)?;
    let mut command = build_local_command(profile, program, args, cwd);
    for (key, value) in extra_env {
        command.env(key, value);
    }
    run_command(command, profile, program, args, on_spawn)
}

pub fn run_terminal_with_spawn_hook_and_env(
    profile: &ExecutionProfile,
    program: &str,
    args: &[&str],
    cwd: &str,
    on_spawn: Option<&dyn Fn(u32)>,
    extra_env: &[(String, String)],
) -> Result<ExecutionResult, PantheonError> {
    let command = build_terminal_command(profile, program, args, cwd, extra_env)?;
    run_command(command, profile, program, args, on_spawn)
}

/// Run a terminal command using a session's optional `[terminal]` section,
/// with no process-global backend reads or writes.
pub fn run_terminal_with_section_and_spawn_hook_and_env(
    profile: &ExecutionProfile,
    program: &str,
    args: &[&str],
    cwd: &str,
    on_spawn: Option<&dyn Fn(u32)>,
    extra_env: &[(String, String)],
    section: Option<&pantheon_api::config::TerminalSection>,
) -> Result<ExecutionResult, PantheonError> {
    let command =
        build_terminal_command_for_section(profile, program, args, cwd, extra_env, section)?;
    run_command(command, profile, program, args, on_spawn)
}

struct DrainedPipe {
    bytes: Vec<u8>,
    dropped: usize,
}

fn spawn_drainer<R>(
    pipe: R,
    budget: std::sync::Arc<std::sync::Mutex<usize>>,
) -> std::thread::JoinHandle<DrainedPipe>
where
    R: std::io::Read + Send + 'static,
{
    std::thread::spawn(move || {
        let mut pipe = pipe;
        let mut kept = Vec::new();
        let mut dropped = 0usize;
        let mut chunk = [0u8; 8192];
        loop {
            let count = match std::io::Read::read(&mut pipe, &mut chunk) {
                Ok(0) => break,
                Ok(count) => count,
                Err(_) => break,
            };
            let take = {
                let mut budget = budget.lock().unwrap_or_else(|error| error.into_inner());
                let take = (*budget).min(count);
                *budget -= take;
                take
            };
            kept.extend_from_slice(&chunk[..take]);
            dropped += count - take;
        }
        DrainedPipe {
            bytes: kept,
            dropped,
        }
    })
}

#[cfg(unix)]
fn kill_child_tree(child: &mut std::process::Child) {
    let pgid = child.id() as libc::pid_t;
    if pgid > 1 && pgid != std::process::id() as libc::pid_t {
        unsafe {
            libc::killpg(pgid, libc::SIGKILL);
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(not(unix))]
fn kill_child_tree(child: &mut std::process::Child) {
    let _ = child.kill();
    let _ = child.wait();
}

fn run_command(
    mut command: Command,
    profile: &ExecutionProfile,
    program: &str,
    args: &[&str],
    on_spawn: Option<&dyn Fn(u32)>,
) -> Result<ExecutionResult, PantheonError> {
    let timeout_ms = profile.wall_clock_ms;
    let deadline = std::time::Instant::now() + Duration::from_millis(timeout_ms);
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| {
            execution_error("EXEC_SPAWN", format!("spawn {program}: {error}"), false)
        })?;

    if let Some(hook) = on_spawn {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| hook(child.id())));
    }

    let budget = std::sync::Arc::new(std::sync::Mutex::new(OUTPUT_CAP_BYTES));
    let stdout_drainer = child
        .stdout
        .take()
        .map(|pipe| spawn_drainer(pipe, std::sync::Arc::clone(&budget)));
    let stderr_drainer = child
        .stderr
        .take()
        .map(|pipe| spawn_drainer(pipe, std::sync::Arc::clone(&budget)));

    let mut timed_out = false;
    let mut wait_error = None;
    let mut status = None;
    loop {
        match child.try_wait() {
            Ok(Some(exit)) => {
                status = Some(exit);
                break;
            }
            Ok(None) => {
                if std::time::Instant::now() > deadline {
                    timed_out = true;
                    kill_child_tree(&mut child);
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(error) => {
                wait_error = Some(error);
                kill_child_tree(&mut child);
                break;
            }
        }
    }

    let mut output = String::new();
    let mut dropped_total = 0usize;
    for handle in [stdout_drainer, stderr_drainer].into_iter().flatten() {
        if let Ok(drained) = handle.join() {
            output.push_str(&String::from_utf8_lossy(&drained.bytes));
            dropped_total += drained.dropped;
        }
    }
    if dropped_total > 0 {
        output.push_str(&format!("\n[...truncated {dropped_total} bytes...]"));
    }

    if timed_out {
        let digest = cmd_digest(&args.join(" "));
        return Err(execution_error(
            "EXEC_TIMEOUT",
            format!(
                "command exceeded {}s: {program} ({digest})",
                timeout_ms / 1000
            ),
            true,
        ));
    }
    if let Some(error) = wait_error {
        return Err(execution_error(
            "EXEC_WAIT",
            format!("wait: {error}"),
            false,
        ));
    }
    let status = status.expect("wait loop exits with status, timeout, or wait error");
    Ok(ExecutionResult {
        output,
        exit_code: status.code().unwrap_or(-1),
        timed_out: false,
    })
}

/// Apply generic Unix process setup. This does not confine filesystem or
/// network access. For SSH, these limits apply only to the local ssh client.
#[cfg(unix)]
fn confine_child(command: &mut Command, profile: &ExecutionProfile) {
    use std::os::unix::process::CommandExt;

    let memory_bytes = profile
        .max_memory_mb
        .map(|megabytes| megabytes.saturating_mul(1024 * 1024));
    let wanted_pids = profile.max_pids.map(u64::from);
    #[cfg(target_os = "linux")]
    let no_new_privs = profile.no_new_privs;
    let inherited_nproc = wanted_pids.and_then(|_| {
        let mut limit = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        (unsafe { libc::getrlimit(libc::RLIMIT_NPROC, &mut limit) } == 0)
            .then_some((limit.rlim_cur, limit.rlim_max))
    });

    unsafe {
        command.pre_exec(move || {
            if libc::setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            #[cfg(target_os = "linux")]
            if no_new_privs && libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            if let Some(bytes) = memory_bytes {
                let limit = libc::rlimit {
                    rlim_cur: bytes as libc::rlim_t,
                    rlim_max: bytes as libc::rlim_t,
                };
                if libc::setrlimit(libc::RLIMIT_AS, &limit) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
            }
            if let (Some(wanted), Some((soft, hard))) = (wanted_pids, inherited_nproc) {
                let limit = match calibrate_nproc(wanted, soft, hard) {
                    Some(cap) => libc::rlimit {
                        rlim_cur: cap,
                        rlim_max: cap,
                    },
                    None => libc::rlimit {
                        rlim_cur: soft,
                        rlim_max: hard,
                    },
                };
                if libc::setrlimit(libc::RLIMIT_NPROC, &limit) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
}

#[cfg(not(unix))]
fn confine_child(_command: &mut Command, _profile: &ExecutionProfile) {}

#[cfg(unix)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ForkProbe {
    Forks,
    Refused,
    Unknown,
}

#[cfg(unix)]
unsafe fn calibrate_nproc(
    wanted: u64,
    soft: libc::rlim_t,
    hard: libc::rlim_t,
) -> Option<libc::rlim_t> {
    unsafe fn forkable(limit: u64, hard: libc::rlim_t) -> ForkProbe {
        let limit_value = libc::rlimit {
            rlim_cur: limit,
            rlim_max: hard,
        };
        if unsafe { libc::setrlimit(libc::RLIMIT_NPROC, &limit_value) } != 0 {
            return ForkProbe::Unknown;
        }
        let pid = unsafe { libc::fork() };
        if pid < 0 {
            return if std::io::Error::last_os_error().raw_os_error() == Some(libc::EAGAIN) {
                ForkProbe::Refused
            } else {
                ForkProbe::Unknown
            };
        }
        if pid == 0 {
            unsafe { libc::_exit(0) };
        }
        let mut status = 0;
        while unsafe { libc::waitpid(pid, &mut status, 0) } < 0
            && std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR)
        {}
        ForkProbe::Forks
    }
    nproc_search(wanted, soft, hard, |limit| unsafe { forkable(limit, hard) })
}

#[cfg(unix)]
fn nproc_search(
    wanted: u64,
    soft: libc::rlim_t,
    hard: libc::rlim_t,
    mut probe: impl FnMut(u64) -> ForkProbe,
) -> Option<libc::rlim_t> {
    if hard == 0 || probe(1) != ForkProbe::Refused {
        return None;
    }
    let top = hard.min(soft).min(1 << 20);
    let mut low = 1u64;
    let mut high = top;
    if probe(high) != ForkProbe::Forks {
        return None;
    }
    while high - low > 16 {
        let middle = low + (high - low) / 2;
        match probe(middle) {
            ForkProbe::Forks => high = middle,
            ForkProbe::Refused => low = middle,
            ForkProbe::Unknown => return None,
        }
    }
    let cap = high.saturating_add(wanted).min(hard).min(soft);
    if probe(cap) != ForkProbe::Forks {
        return None;
    }
    Some(cap)
}

fn cmd_digest(args: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_4842_2235;
    for byte in args.bytes() {
        hash ^= byte as u64;
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("cmd:{:08x} len:{}", (hash >> 32) as u32, args.len())
}

#[cfg(test)]
mod tests {
    use super::{cmd_digest, valid_env_key};

    #[test]
    fn environment_names_are_validated() {
        assert!(valid_env_key("PATH"));
        assert!(valid_env_key("_TOKEN"));
        assert!(!valid_env_key("2FAST"));
        assert!(!valid_env_key("BAD=NAME"));
        assert!(!valid_env_key(""));
    }

    #[test]
    fn timeout_digest_does_not_contain_arguments() {
        let digest = cmd_digest("token=secret-value");
        assert!(!digest.contains("secret"));
        assert!(digest.starts_with("cmd:"));
        assert!(digest.contains("len:18"));
    }

    #[cfg(unix)]
    #[test]
    fn nproc_calibration_preserves_inherited_limits_when_unenforced() {
        use super::{nproc_search, ForkProbe};
        assert_eq!(nproc_search(8, 4096, 4096, |_| ForkProbe::Forks), None);
        assert_eq!(nproc_search(8, 0, 0, |_| ForkProbe::Refused), None);
    }
}
