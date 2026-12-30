//! Process execution without namespace or container isolation.
//!
//! Local children and SSH terminal commands share environment scrubbing,
//! resource limits, bounded output, timeouts, and process-group cleanup where
//! the transport supports them. They inherit the local or remote user's normal
//! operating-system permissions.

pub mod enforce;
pub mod profile;
pub mod runner;
pub mod terminal;

pub use enforce::{capability_label, enforce, Enforcement};
pub use profile::ExecutionProfile;
pub use runner::{
    build_local_command, build_terminal_command, build_terminal_command_for_section, run_local,
    run_local_with_spawn_hook_and_env, run_terminal_with_section_and_spawn_hook_and_env,
    run_terminal_with_spawn_hook_and_env, scrub_child_env, terminal_command,
    terminal_command_for_section, ExecutionResult, TerminalCommand,
};
pub use terminal::{
    apply_terminal_config, configure_terminal, probe_ssh, resolve_terminal_section,
    terminal_config, terminal_config_for_section, terminal_section_for_data_dir, valid_ssh_host,
    BackendProbe, TerminalBackend, TerminalSettings,
};

#[cfg(test)]
pub(crate) static TEST_ENV_GUARD: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
pub(crate) fn test_env_guard() -> std::sync::MutexGuard<'static, ()> {
    TEST_ENV_GUARD.lock().unwrap_or_else(|e| e.into_inner())
}
