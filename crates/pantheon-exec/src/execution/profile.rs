//! Resource limits for a child process.
//!
//! These limits are not an isolation boundary. They do not restrict filesystem
//! or network access; capability approvals and the operating system's own
//! permissions remain the authority for what a command may do.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutionProfile {
    /// Wall-clock budget for a bounded run, in milliseconds.
    pub wall_clock_ms: u64,
    /// Optional address-space limit applied to the child on Unix.
    pub max_memory_mb: Option<u64>,
    /// Optional process-count headroom applied to the child on Unix.
    pub max_pids: Option<u32>,
    /// Set `PR_SET_NO_NEW_PRIVS` before exec on Linux.
    pub no_new_privs: bool,
}

impl ExecutionProfile {
    /// Limits previously used for interactive shell, skill, and LSP processes.
    pub fn standard() -> Self {
        Self {
            wall_clock_ms: 600_000,
            max_memory_mb: Some(4096),
            max_pids: Some(256),
            no_new_privs: true,
        }
    }

    /// Tighter limits previously used for MCP servers and hook plugins.
    pub fn constrained() -> Self {
        Self {
            wall_clock_ms: 300_000,
            max_memory_mb: Some(2048),
            max_pids: Some(64),
            no_new_privs: true,
        }
    }

    pub fn with_wall_clock_ms(mut self, wall_clock_ms: u64) -> Self {
        self.wall_clock_ms = wall_clock_ms;
        self
    }
}

#[cfg(test)]
mod tests {
    use super::ExecutionProfile;

    #[test]
    fn presets_keep_their_resource_limits() {
        let standard = ExecutionProfile::standard();
        assert_eq!(standard.wall_clock_ms, 600_000);
        assert_eq!(standard.max_memory_mb, Some(4096));
        assert_eq!(standard.max_pids, Some(256));
        assert!(standard.no_new_privs);

        let constrained = ExecutionProfile::constrained();
        assert_eq!(constrained.wall_clock_ms, 300_000);
        assert_eq!(constrained.max_memory_mb, Some(2048));
        assert_eq!(constrained.max_pids, Some(64));
        assert!(constrained.no_new_privs);
    }
}
