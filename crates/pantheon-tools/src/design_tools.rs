//! registers the `design_*` tools on a registry.
//!
//! the schemas and the work live in `pantheon-design`; this is the glue
//! that puts them behind the capability gate. one registration per tool,
//! each with the capability that already covers the operation, so the
//! design group is the permission story and no new capability is needed.

use pantheon_api::error::PantheonError;
use pantheon_api::message::ToolSchema;
use pantheon_design::tools_group::{self as design, DesignOptions};
use std::sync::Arc;

use crate::tools::ToolRegistry;

/// Register every design tool. The caller decides whether the group is
/// enabled; a disabled group must not call this at all.
pub fn register(reg: &mut ToolRegistry, opts: DesignOptions) {
    let opts = Arc::new(opts);
    for (schema, capability) in design::tools() {
        let name = schema.name.clone();
        let opts = Arc::clone(&opts);
        reg.register(
            schema,
            capability,
            move |args: &str| -> Result<String, PantheonError> {
                design::dispatch(&opts, &name, args)
            },
        );
    }
}

/// The schemas, for tests and for the tool-ownership inventory.
pub fn catalog() -> Vec<ToolSchema> {
    design::tools()
        .into_iter()
        .map(|(schema, _)| schema)
        .collect()
}

/// Register with the working defaults: the checkout, the surface's data
/// dir, and no renderer or critic (the gate then reports what it could
/// not measure instead of passing silently).
pub fn register_default(
    reg: &mut ToolRegistry,
    workspace_root: std::path::PathBuf,
    data_dir: std::path::PathBuf,
) {
    register(reg, DesignOptions::new(workspace_root, data_dir));
}

#[cfg(test)]
mod tests {
    use super::*;
    use pantheon_api::capability::Capability;
    use pantheon_design::tools_group::DesignOptions;

    #[test]
    fn every_tool_registers_and_lists() {
        let mut reg = ToolRegistry::new();
        let dir =
            std::env::temp_dir().join(format!("pantheon-design-register-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        register(&mut reg, DesignOptions::new(dir.clone(), dir.clone()));
        assert!(reg.names().iter().any(|name| name == "design_write"));
        assert_eq!(catalog().len(), design::tools().len());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn writes_ride_the_write_capability_and_reads_the_read_one() {
        // The design group grants exactly these two capabilities, so every
        // tool has to name one of them, and the write tools are the ones that
        // change the checkout or the store.
        for (schema, capability) in design::tools() {
            let writes = matches!(
                schema.name.as_str(),
                "design_write"
                    | "design_restore"
                    | "design_resolve"
                    | "design_system"
                    | "design_export"
                    | "design_type"
                    | "design_asset"
            );
            let expected = if writes {
                Capability::FilesystemWrite
            } else {
                Capability::FilesystemRead
            };
            assert_eq!(capability, expected, "{}", schema.name);
        }
    }
}
