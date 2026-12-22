//! Shared child-process runner for the CLI backends (`gsd-browser`,
//! `playwright-cli`): spawn with piped stdio, wait with a kill-on-timeout,
//! and map spawn failures to [`BrowserError`].
//!
//! Env values are never included in any error string here.

use super::error::BrowserError;
use std::collections::HashMap;
use std::io;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

/// Poll interval while waiting for a child to exit.
const WAIT_POLL: Duration = Duration::from_millis(5);

/// Everything [`run_with_timeout`] needs for one spawn.
pub(crate) struct SpawnSpec<'a> {
    /// Binary to spawn (bare name resolved via PATH, or explicit path).
    pub binary: &'a Path,
    /// Full argv after the binary.
    pub args: &'a [String],
    /// Extra environment for the child.
    pub extra_env: &'a HashMap<String, String>,
    /// Seconds before the child is killed.
    pub timeout_secs: u64,
    /// The canonical command echoed in errors (the tool-level command,
    /// not the transport's full argv).
    pub error_argv: &'a [String],
}

/// Map a spawn failure to either `BinaryMissing` (the actionable,
/// never-panic case) or a generic `Failed`.
pub(crate) fn spawn_error(binary: &Path, error_argv: &[String], e: io::Error) -> BrowserError {
    match e.kind() {
        io::ErrorKind::NotFound => BrowserError::BinaryMissing {
            binary: binary.display().to_string(),
            detail: format!("binary not found: {e}"),
        },
        io::ErrorKind::PermissionDenied => BrowserError::BinaryMissing {
            binary: binary.display().to_string(),
            detail: format!("binary is not executable: {e}"),
        },
        _ => BrowserError::Failed {
            argv: error_argv.to_vec(),
            exit: None,
            stderr: format!("failed to spawn browser binary: {e}"),
        },
    }
}

/// Spawn, wait with a timeout (killing on expiry), and return the
/// captured output. stdout and stderr are drained on reader threads while
/// the child runs, so a child that writes more than the pipe buffer cannot
/// block before exiting.
pub(crate) fn run_with_timeout(spec: &SpawnSpec) -> Result<Output, BrowserError> {
    use std::io::Read as _;
    let mut cmd = Command::new(spec.binary);
    cmd.args(spec.args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .envs(spec.extra_env);
    // A sibling thread's fork can briefly inherit a stub script's write fd,
    // making exec fail with ETXTBSY; retry briefly like the gateway spawner.
    let mut child = {
        const ETXTBSY: i32 = 26;
        let mut attempt = 0;
        loop {
            match cmd.spawn() {
                Err(e) if cfg!(unix) && e.raw_os_error() == Some(ETXTBSY) && attempt < 50 => {
                    attempt += 1;
                    std::thread::sleep(Duration::from_millis(10));
                }
                other => break other,
            }
        }
    }
    .map_err(|e| spawn_error(spec.binary, spec.error_argv, e))?;
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let out_thread = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut out) = stdout_pipe {
            let _ = out.read_to_end(&mut buf);
        }
        buf
    });
    let err_thread = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut err) = stderr_pipe {
            let _ = err.read_to_end(&mut buf);
        }
        buf
    });
    let deadline = Instant::now() + Duration::from_secs(spec.timeout_secs.max(1));
    let outcome = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    break Err(BrowserError::Timeout {
                        argv: spec.error_argv.to_vec(),
                        secs: spec.timeout_secs,
                    });
                }
                std::thread::sleep(WAIT_POLL);
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                break Err(BrowserError::Failed {
                    argv: spec.error_argv.to_vec(),
                    exit: None,
                    stderr: format!("failed waiting on browser child: {e}"),
                });
            }
        }
    };
    // The pipes close once the child exits or is killed, so the readers
    // always finish here.
    let stdout = out_thread.join().unwrap_or_default();
    let stderr = err_thread.join().unwrap_or_default();
    let status = outcome?;
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

/// Truncate a long string for error detail (keeps errors bounded). The cut
/// is moved back to a UTF-8 character boundary so non-ASCII output never
/// panics.
pub(crate) fn snip(s: &str, max: usize) -> String {
    if s.len() <= max {
        s.to_string()
    } else {
        let mut end = max.min(s.len());
        while end > 0 && !s.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}...[truncated {} chars]", &s[..end], s.len() - end)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snip_never_splits_a_multibyte_character() {
        let text = "é".repeat(20);
        let out = snip(&text, 5);
        assert!(out.starts_with("éé"), "{out}");
        assert!(out.contains("truncated"), "{out}");
        assert_eq!(snip("short", 10), "short");
    }

    #[cfg(unix)]
    #[test]
    fn run_with_timeout_drains_large_output() {
        let args = vec![
            "-c".to_string(),
            "head -c 200000 /dev/zero | tr '\\0' 'x'".to_string(),
        ];
        let env = HashMap::new();
        let spec = SpawnSpec {
            binary: Path::new("sh"),
            args: &args,
            extra_env: &env,
            timeout_secs: 5,
            error_argv: &args,
        };
        let out = run_with_timeout(&spec).expect("large output must not deadlock");
        assert!(out.status.success());
        assert_eq!(out.stdout.len(), 200_000);
    }

    #[cfg(unix)]
    #[test]
    fn run_with_timeout_retries_text_file_busy() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!(
            "pantheon-proc-etxtbsy-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("stub.sh");
        std::fs::write(&script, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let writer = std::fs::OpenOptions::new()
            .write(true)
            .open(&script)
            .unwrap();
        let release = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            drop(writer);
        });
        let args = Vec::new();
        let env = HashMap::new();
        let spec = SpawnSpec {
            binary: &script,
            args: &args,
            extra_env: &env,
            timeout_secs: 5,
            error_argv: &args,
        };
        let out = run_with_timeout(&spec).expect("ETXTBSY must be retried");
        assert!(out.status.success());
        release.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
