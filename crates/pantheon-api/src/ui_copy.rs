//! One permission vocabulary for every Pantheon surface.
//!
//! Four front ends show the same concepts - the terminal, Pantheon Desktop,
//! the dashboard and the mobile app. When each invents its own words the
//! product reads like several products: the permission mode was "Ask / Smart /
//! AllowAll" in one place and "Standard / Auto-approve / Full access" in
//! another.
//!
//! This module is the contract: one label and one explanation per permission
//! mode. It lives in the protocol leaf so a surface can learn the words
//! without depending on another surface.

use crate::permission_mode::PermissionMode;

/// How one permission mode is described to a person.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PermissionCopy {
    /// Short label shown next to the composer.
    pub label: &'static str,
    /// One line explaining what it does, for the line shown when it changes.
    pub hint: &'static str,
}

/// Copy for one permission mode.
///
/// Labels are prose on purpose: `allow_all` and `smart` are setting values,
/// not descriptions, and a person reading "AllowAll" next to their message has
/// no idea what they just agreed to.
pub fn permission(mode: PermissionMode) -> PermissionCopy {
    match mode {
        PermissionMode::Ask => PermissionCopy {
            label: "Ask first",
            hint: "every action that needs permission waits for you",
        },
        PermissionMode::Smart => PermissionCopy {
            label: "Smart",
            hint: "safe actions run, anything risky waits for you",
        },
        PermissionMode::AllowAll => PermissionCopy {
            label: "Full access",
            hint: "everything runs without asking; blocked actions stay blocked",
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_mode_has_distinct_plain_language_copy() {
        let copy = [
            permission(PermissionMode::Ask),
            permission(PermissionMode::Smart),
            permission(PermissionMode::AllowAll),
        ];
        for entry in copy {
            assert!(!entry.label.is_empty(), "a mode needs a label");
            assert!(!entry.hint.is_empty(), "a mode needs an explanation");
            assert!(
                !entry.label.contains('_'),
                "labels are prose, not setting values: {}",
                entry.label
            );
        }
        assert_ne!(copy[0].label, copy[1].label);
        assert_ne!(copy[1].label, copy[2].label);
    }
}
