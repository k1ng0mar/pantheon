//! `/sethome`: mark the current chat as the platform home channel for
//! deliveries.
//!
//! There is no home channel to mark: the gateway side that would
//! record one does not exist, in messaging chats or anywhere else.
//! The command answers that plainly instead of suggesting a different
//! command, which would only pretend the marking happened somewhere
//! else.

/// Status lines for `/sethome` in the TUI.
pub fn sethome_lines() -> Vec<String> {
    vec![
        "/sethome is not available yet: no chat can be marked as the home channel, here or in a messaging app."
            .to_string(),
        "there is nothing to set, and nothing was changed.".to_string(),
        "deliveries addressed to `home` go to the home session.".to_string(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sethome_says_not_available_and_suggests_nothing_else() {
        let lines = sethome_lines();
        let joined = lines.join("\n");
        assert!(joined.contains("not available yet"), "{joined}");
        assert!(joined.contains("nothing was changed"), "{joined}");
        assert!(
            !joined.contains("/handoff")
                && !joined.contains("try ")
                && !joined.contains("instead,"),
            "must not suggest a different command: {joined}"
        );
    }
}
