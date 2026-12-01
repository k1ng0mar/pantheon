//! "Set up later": the deferred path writes a config a session can open.
//!
//! The point is what is *absent*: no model, and every tool group written off
//! so the capability policy is ask-by-default. The entry point then opens a
//! session instead of sending the operator back into the wizard they declined.

use pantheon_api::capability::{Capability, Decision};
use pantheon_api::config::{Config, ToolGroup};
use pantheon_tui::entry::{config_state, is_configured, resolve_state, ConfigState, Entry};
use pantheon_tui::setup_wizard;

fn scratch_dir(tag: &str) -> tempfile::TempDir {
    tempfile::tempdir().expect(tag)
}

#[test]
fn setup_later_writes_a_session_ready_config_with_nothing_allowed() {
    let dir = scratch_dir("later");
    setup_wizard::setup_later(dir.path());

    let cfg = Config::load(dir.path()).expect("set up later must write a readable config");
    assert!(cfg.model.is_none(), "no model is configured");
    assert!(
        cfg.tools.is_some(),
        "[tools] must be written explicitly: an absent section means every group on"
    );

    let section = cfg.tools.as_ref().expect("checked above");
    for group in ToolGroup::all() {
        assert!(
            !section.is_enabled(group),
            "{} must be off so nothing runs unasked",
            group.key()
        );
    }

    // The policy built from that selection allows nothing: every fixed
    // capability still asks, so a deferred install cannot act on its own.
    let policy = cfg.policy();
    for cap in Capability::all_fixed() {
        assert_eq!(
            policy.check(&cap),
            Decision::Approval,
            "{} must ask, not allow",
            cap.token()
        );
    }
    assert!(policy.granted().is_empty(), "nothing is granted");
}

#[test]
fn a_deferred_config_opens_a_session_instead_of_returning_to_setup() {
    let dir = scratch_dir("later-entry");
    setup_wizard::setup_later(dir.path());

    assert_eq!(config_state(dir.path()), ConfigState::Deferred);
    assert!(
        is_configured(dir.path()),
        "a deferred install can open a session"
    );
    assert_eq!(
        resolve_state(config_state(dir.path()), None),
        Entry::Session { resume: None }
    );
}

#[test]
fn a_missing_config_still_opens_setup() {
    let dir = scratch_dir("later-missing");
    assert_eq!(config_state(dir.path()), ConfigState::Missing);
    assert!(!is_configured(dir.path()));
    assert_eq!(
        resolve_state(config_state(dir.path()), None),
        Entry::Setup { resume: None }
    );
}

#[test]
fn a_broken_config_is_never_overwritten_by_setup_later() {
    let dir = scratch_dir("later-broken");
    let path = Config::path(dir.path());
    let broken = "[model\nprovider = \"nous\"\n";
    std::fs::write(&path, broken).expect("seed a broken config");

    setup_wizard::setup_later(dir.path());

    let text = std::fs::read_to_string(&path).expect("the file must still exist");
    assert_eq!(text, broken, "a broken config must survive untouched");
}
