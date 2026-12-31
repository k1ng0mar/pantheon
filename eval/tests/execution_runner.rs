//! Bounded local execution: direct output capture, wall-clock timeouts,
//! generic Unix resource limits, output caps, and secret-safe timeout
//! errors. Run with `cargo test -p pantheon-eval --test execution_runner`.
//!
//! These tests drive `pantheon_exec::execution::run_local`, the runner
//! behind local children (skills, LSP servers, MCP, plugins). It is not an
//! isolation boundary: children inherit the local user's operating-system
//! permissions. Terminal-backend selection (Direct/SSH) is session-owned
//! and covered by the tools_builtins/tools_authority/smoke_e2e suites.

use pantheon_exec::execution::{run_local, ExecutionProfile};

/// A generous profile with no resource caps: the baseline for tests that
/// assert on output or errors, not on limits.
fn uncapped_profile() -> ExecutionProfile {
    ExecutionProfile {
        wall_clock_ms: 60_000,
        max_memory_mb: None,
        max_pids: None,
        no_new_privs: true,
    }
}

#[test]
fn echo_runs_and_produces_output() {
    let result = run_local(&uncapped_profile(), "echo", &["test-output"], "/tmp");
    let r = result.expect("run failed");
    assert_eq!(r.exit_code, 0, "run failed: {}", r.output);
    assert!(r.output.contains("test-output"), "output was: {}", r.output);
}

#[test]
fn timeout_kills_long_running_command() {
    let profile = ExecutionProfile {
        wall_clock_ms: 100, // 100ms timeout
        max_memory_mb: None,
        max_pids: None,
        no_new_privs: true,
    };
    let result = run_local(&profile, "sleep", &["5"], "/tmp");
    let e = result.expect_err("should have timed out");
    assert_eq!(e.code, "EXEC_TIMEOUT", "unexpected error: {e:?}");
}

/// Parse one limit line ("name soft hard units") from
/// `/proc/self/limits` text. `None` = unlimited.
#[cfg(target_os = "linux")]
fn parse_limit(text: &str, what: &str) -> Option<u64> {
    let line = text
        .lines()
        .find(|l| l.trim_start().starts_with(what))
        .unwrap_or_else(|| panic!("no '{what}' line in {text}"));
    // Trailing shape: "<soft> <hard> <units>" - name words vary
    // ("Max processes" vs "Max address space"), so parse from the end.
    let tokens: Vec<&str> = line.split_whitespace().collect();
    assert!(tokens.len() >= 3, "malformed line: {line}");
    tokens[tokens.len() - 3].parse().ok()
}

/// This test process's own limit - the baseline a child must keep
/// when the profile imposes nothing.
#[cfg(target_os = "linux")]
fn host_limit(what: &str) -> Option<u64> {
    let text = std::fs::read_to_string("/proc/self/limits").unwrap();
    parse_limit(&text, what)
}

/// Run a command under `profile` and read back one of the child's limits.
#[cfg(target_os = "linux")]
fn proc_limit(profile: &ExecutionProfile, what: &str) -> Option<u64> {
    let r = run_local(
        profile,
        "sh",
        &["-c", &format!("grep '{what}' /proc/self/limits")],
        "/tmp",
    )
    .expect("run");
    assert_eq!(r.exit_code, 0, "command failed: {}", r.output);
    parse_limit(&r.output, what)
}

#[test]
#[cfg(target_os = "linux")]
fn memory_cap_is_applied_as_rlimit_as() {
    // Whatever the profile carries as max_memory_mb must reach the child
    // as RLIMIT_AS, applied by the runner itself before exec.
    let profile = ExecutionProfile {
        wall_clock_ms: 30_000,
        max_memory_mb: Some(512),
        max_pids: None,
        no_new_privs: true,
    };
    assert_eq!(
        proc_limit(&profile, "Max address space"),
        Some(512 * 1024 * 1024),
        "the profile's max_memory_mb must be the child's address-space cap"
    );
}

#[test]
#[cfg(target_os = "linux")]
fn pids_cap_is_applied_as_rlimit_nproc() {
    // NPROC is calibrated against the kernel's true usage and grants
    // max_pids above it: strictly more than the raw cap (usage >= 1),
    // never more than the user's system hard limit - which the parent
    // keeps untouched. Root with CAP_SYS_RESOURCE is not subject to
    // NPROC, calibration declines, and the child keeps the inherited
    // headroom (still above max_pids, possibly unlimited). Container
    // root without the capability is enforced like anyone else and gets
    // the calibrated cap. Either way the assertions below hold.
    let profile = ExecutionProfile {
        wall_clock_ms: 30_000,
        max_memory_mb: None,
        max_pids: Some(8),
        no_new_privs: true,
    };
    let want: u64 = 8;
    // `None` = unlimited: unlimited headroom also covers the cap.
    let soft = proc_limit(&profile, "Max processes").unwrap_or(u64::MAX);
    assert!(
        soft > want,
        "nproc limit {soft} must grant max_pids ({want}) above at least our own process"
    );
    if let Some(hard) = host_limit("Max processes") {
        assert!(
            soft <= hard,
            "child cap {soft} must not exceed the host hard limit {hard}"
        );
    }
}

#[test]
#[cfg(target_os = "linux")]
fn memory_and_pids_caps_apply_together_on_one_child() {
    // Both caps ride the same pre-exec setup: neither may disable the
    // other when the profile asks for both at once.
    let profile = ExecutionProfile {
        wall_clock_ms: 30_000,
        max_memory_mb: Some(512),
        max_pids: Some(8),
        no_new_privs: true,
    };
    assert_eq!(
        proc_limit(&profile, "Max address space"),
        Some(512 * 1024 * 1024)
    );
    let soft = proc_limit(&profile, "Max processes").unwrap_or(u64::MAX);
    assert!(soft > 8, "nproc limit {soft} must cover the 8-pid cap");
    if let Some(hard) = host_limit("Max processes") {
        assert!(soft <= hard, "got {soft}, host hard {hard}");
    }
}

#[test]
#[cfg(target_os = "linux")]
fn profile_without_caps_imposes_no_limits() {
    // A profile with neither cap leaves the child on the system's own
    // defaults exactly - proven against this process's limits.
    let profile = uncapped_profile();
    assert_eq!(
        proc_limit(&profile, "Max address space"),
        host_limit("Max address space"),
        "a profile without max_memory_mb must not impose a memory cap"
    );
    assert_eq!(
        proc_limit(&profile, "Max processes"),
        host_limit("Max processes"),
        "a profile without max_pids must not impose a pids cap"
    );
}

#[test]
fn large_stdout_does_not_deadlock() {
    // 200KiB of stdout - over the 64KiB pipe buffer. The pipes must be
    // drained while the child runs, not only after it exits: a child
    // blocked on a full pipe would otherwise wedge until the wall-clock
    // timeout.
    let r = run_local(
        &uncapped_profile(),
        "sh",
        &["-c", "head -c 200000 /dev/zero | tr '\\0' 'x'"],
        "/tmp",
    )
    .expect("large-output child must complete");
    assert_eq!(
        r.exit_code,
        0,
        "command failed: {}",
        &r.output[..r.output.len().min(200)]
    );
    assert_eq!(r.output.len(), 200_000, "expected all 200KiB captured");
}

#[test]
fn output_over_cap_is_truncated_with_marker() {
    // 3MiB of stdout against the 2MiB cap: output must be cut at the cap
    // with a marker naming the dropped byte count.
    let r = run_local(
        &uncapped_profile(),
        "sh",
        &["-c", "head -c 3000000 /dev/zero | tr '\\0' 'x'"],
        "/tmp",
    )
    .expect("over-cap child must complete");
    assert_eq!(r.exit_code, 0, "command failed");
    let dropped = 3_000_000 - 2 * 1024 * 1024;
    let marker = format!("\n[...truncated {dropped} bytes...]");
    assert!(
        r.output.ends_with(&marker),
        "missing truncation marker; tail was: {:?}",
        &r.output[r.output.len().saturating_sub(80)..]
    );
    assert!(
        r.output.len() < 3_000_000,
        "output was not capped: {} bytes",
        r.output.len()
    );
}

#[test]
fn timeout_error_redacts_secret_bearing_args() {
    let profile = ExecutionProfile {
        wall_clock_ms: 100, // 100ms timeout
        max_memory_mb: None,
        max_pids: None,
        no_new_privs: true,
    };
    // The canary rides in the args: a timeout error that echoes them
    // verbatim leaks secrets into the ledger and the model transcript.
    let result = run_local(
        &profile,
        "sh",
        &["-c", "sleep 5 # CANARY_do_not_leak_9f8e7d"],
        "/tmp",
    );
    let Err(e) = result else {
        panic!("expected an EXEC_TIMEOUT, the command finished instead");
    };
    assert_eq!(e.code, "EXEC_TIMEOUT");
    assert!(
        !e.cause.contains("CANARY_do_not_leak_9f8e7d"),
        "timeout error leaked raw arg text: {}",
        e.cause
    );
    assert!(
        !e.cause.contains("sleep 5"),
        "timeout error leaked raw arg text: {}",
        e.cause
    );
    // ...but it still carries the digest+length treatment, so the timeout
    // can be correlated with the request that caused it.
    assert!(
        e.cause.contains("cmd:") && e.cause.contains("len:"),
        "timeout error lost its digest: {}",
        e.cause
    );
}
