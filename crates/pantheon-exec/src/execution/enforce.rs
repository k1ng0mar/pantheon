//! Capability policy decides whether an operation may run.
//!
//! This module deliberately carries no isolation profile. Approval policy and
//! process resource limits are separate concerns.

use pantheon_api::capability::{Capability, Decision, Policy};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Enforcement {
    Run,
    Deny {
        capability: Capability,
        reason: String,
    },
    RequireApproval {
        capability: Capability,
        scope: String,
    },
}

impl Enforcement {
    pub fn is_denied(&self) -> bool {
        matches!(self, Enforcement::Deny { .. })
    }
}

pub fn enforce(policy: &Policy, capability: &Capability) -> Enforcement {
    match policy.check(capability) {
        Decision::Allow => Enforcement::Run,
        Decision::Deny | Decision::Forbidden => Enforcement::Deny {
            capability: capability.clone(),
            reason: "not granted by policy (default-deny); harness boundaries cannot be widened"
                .to_string(),
        },
        Decision::Approval => Enforcement::RequireApproval {
            capability: capability.clone(),
            scope: capability_label(capability),
        },
    }
}

/// Stable, log-safe label for a capability, such as `shell.execute`.
pub fn capability_label(capability: &Capability) -> String {
    capability.token()
}

#[cfg(test)]
mod tests {
    use super::{enforce, Enforcement};
    use pantheon_api::capability::{Capability, Policy};

    #[test]
    fn enforcement_contains_no_execution_profile() {
        let policy = Policy::default();
        let result = enforce(&policy, &Capability::ShellExecute);
        assert!(matches!(
            result,
            Enforcement::Run | Enforcement::Deny { .. } | Enforcement::RequireApproval { .. }
        ));
    }
}
