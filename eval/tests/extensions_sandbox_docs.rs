//! Regression coverage for the execution-v2 plugin/hook contract.
//!
//! Tool and hook processes use local resource profiles, not namespace
//! isolation. User documentation must say that Direct plugins run with user
//! privileges and that resource limits are not isolation.

/// User guide for hook and tool plugins.
const EXTENSIONS_MD: &str = include_str!("../../docs/user-guide/extensions.md");

/// Architecture overview that repeats the plugin trust claim.
const ARCHITECTURE_MD: &str = include_str!("../../docs/developer/architecture.md");

/// Hook plugin runner (re-exported from `plugins.rs`).
const HOOK_RUNNER_RS: &str = include_str!("../../crates/pantheon-extensions/src/plugins.rs");

/// Tool plugin supervisor that seals and spawns runners.
const TOOL_SUPERVISOR_RS: &str = include_str!("../../crates/pantheon-exec/src/sandbox_group.rs");

/// Tool-plugin manifest schema and validating loader.
const PLUGIN_MANIFEST_RS: &str = include_str!("../../crates/pantheon-exec/src/plugins.rs");

/// Shared plugin/hook approval hashing.
const APPROVAL_RS: &str = include_str!("../../crates/pantheon-api/src/guard_group.rs");

#[test]
fn docs_describe_direct_execution_without_retired_sandbox_claims() {
    for doc in [EXTENSIONS_MD, ARCHITECTURE_MD] {
        assert!(
            doc.contains("Tool plugins"),
            "docs must name tool plugins separately from hook plugins"
        );
        assert!(
            doc.contains("Hook plugins"),
            "docs must name hook plugins separately from tool plugins"
        );
        let lower = doc.to_ascii_lowercase();
        assert!(
            lower.contains("resource limits are not isolation"),
            "docs must explain that resource limits are not isolation"
        );
        assert!(
            lower.contains("direct") && lower.contains("user privileges"),
            "docs must state that Direct plugins run with user privileges"
        );
        for retired in [
            "build_sandboxed_checked",
            "PLUGIN_SANDBOX_UNAVAILABLE",
            "VeryHigh",
            "allow_direct_fallback",
        ] {
            assert!(
                !doc.contains(retired),
                "docs still contain retired execution marker {retired:?}"
            );
        }
    }
}

#[test]
fn hook_runner_uses_local_constrained_execution() {
    assert!(
        HOOK_RUNNER_RS.contains("build_local_command"),
        "hook runner must use the SSH-independent local builder"
    );
    assert!(
        HOOK_RUNNER_RS.contains("ExecutionProfile::constrained()"),
        "every hook must use constrained resources"
    );
    assert!(
        HOOK_RUNNER_RS.contains("Enforcement::Run =>"),
        "capability enforcement must be separate from resource profiles"
    );
    for retired in [
        "build_sandboxed_checked",
        "mask_sensitive_paths",
        "Enforcement::Run(",
        "EXT_SANDBOX",
        "boundary_available",
    ] {
        assert!(
            !HOOK_RUNNER_RS.contains(retired),
            "hook runner still contains retired marker {retired:?}"
        );
    }
}

#[test]
fn tool_supervisor_uses_manifest_resources_and_preserves_sealing() {
    for required in [
        "spawn_verified",
        "stage_runner_bytes",
        "manifest.execution.resource_class",
        "ExecutionProfile::standard()",
        "ExecutionProfile::constrained()",
        "build_local_command",
    ] {
        assert!(
            TOOL_SUPERVISOR_RS.contains(required),
            "tool supervisor is missing required execution/sealing marker {required:?}"
        );
    }
    for retired in [
        "manifest.sandbox",
        "build_sandboxed_checked",
        "mask_sensitive_paths",
        "PLUGIN_SANDBOX_UNAVAILABLE",
    ] {
        assert!(
            !TOOL_SUPERVISOR_RS.contains(retired),
            "tool supervisor still contains retired marker {retired:?}"
        );
    }
}

#[test]
fn legacy_manifest_and_approval_domains_are_explicit() {
    assert!(PLUGIN_MANIFEST_RS.contains("PLUGIN_MANIFEST_SANDBOX_REMOVED"));
    assert!(PLUGIN_MANIFEST_RS.contains("pub execution: PluginExecution"));
    assert!(APPROVAL_RS.contains("pantheon.plugin-approval.execution-v2\\0"));
}
