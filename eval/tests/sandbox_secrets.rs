//! Shell network access is an approval-gated request, not an OS network
//! block. The model-run shell inherits the local or remote user's
//! operating-system permissions: when a call asks to go online
//! (`"network": true`), the capability policy decides whether it parks
//! for the operator.
//!
//! Credential-path masking and network-namespace isolation were removed
//! with the container sandbox model, so the sandboxed-credential probes
//! that used to live here are deleted, not inverted. What remains real is
//! the approval surface: a shell command only goes online when the
//! operator's policy allows it (decision D1).

use pantheon_api::capability::{Capability, Decision, Policy};
use pantheon_tools::builtins::{shell_network_requested, SHELL_NETWORK_CAP};

#[test]
fn network_is_an_explicit_approval_gated_request() {
    assert!(!shell_network_requested(
        &serde_json::json!({"command": "ls"})
    ));
    assert!(shell_network_requested(
        &serde_json::json!({"command": "cargo fetch", "network": true})
    ));
    // Shell network rides the Terminal group: the baseline selects it,
    // so ordinary online commands (package installs, git fetch) run
    // without a park; without the group the same request parks.
    let coder = Policy::baseline();
    assert_eq!(
        coder.check(&Capability::Other(SHELL_NETWORK_CAP.into())),
        Decision::Allow,
        "the baseline Terminal group allows a shell command online"
    );
    assert_eq!(
        Policy::from_tool_selection(&[]).check(&Capability::Other(SHELL_NETWORK_CAP.into())),
        Decision::Approval,
        "without the Terminal group, going online asks first"
    );
    assert_eq!(
        Policy::read_only().check(&Capability::Other(SHELL_NETWORK_CAP.into())),
        Decision::Deny
    );
}
