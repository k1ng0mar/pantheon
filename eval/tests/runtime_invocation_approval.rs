//! Invocation-scoped approvals: once, session and always.
//!
//! All three answers are bound to the tool and its exact argument bytes,
//! never to a call id or a capability: approving `shell` running `git status`
//! must not authorize `shell` running `git push`.

use pantheon_api::approval::{InvocationApprovals, InvocationChoice};
use pantheon_api::capability::Policy;
use pantheon_api::model::{DefaultModel, FallbackChain, ModelPolicy, ReasoningLevel};
use pantheon_runtime::session::Session;
use pantheon_secrets::SecretsBroker;
use std::path::Path;

fn model_policy() -> ModelPolicy {
    ModelPolicy {
        reasoning_budget: None,
        reasoning: ReasoningLevel::default(),
        default: DefaultModel {
            provider: "local".into(),
            model: "default".into(),
            key_env: None,
        },
        fallbacks: FallbackChain { fallbacks: vec![] },
        auxiliaries: vec![],
    }
}

fn session(dir: &Path) -> Session {
    Session::new(
        dir.to_path_buf(),
        Policy::baseline(),
        model_policy(),
        SecretsBroker::from_system_env_with_api_key(None),
    )
    .expect("session")
}

const STATUS: &str = r#"{"command":"git status"}"#;
const PUSH: &str = r#"{"command":"git push"}"#;

#[test]
fn the_choice_spellings_round_trip() {
    for choice in [
        InvocationChoice::Once,
        InvocationChoice::Session,
        InvocationChoice::Always,
    ] {
        assert_eq!(InvocationChoice::parse(choice.as_str()), Some(choice));
    }
    assert_eq!(
        InvocationChoice::parse("sometimes"),
        None,
        "an unknown word must never fall back to a broader choice"
    );
}

#[test]
fn an_always_answer_survives_a_new_session() {
    let dir = tempfile::tempdir().expect("tempdir");
    {
        let session = session(dir.path());
        assert!(!session.invocation_approved("shell", STATUS));
        session.remember_invocation("shell", STATUS, InvocationChoice::Always);
        assert!(session.invocation_approved("shell", STATUS));
        assert!(
            !session.invocation_approved("shell", PUSH),
            "the same tool with different arguments is a different invocation"
        );
    }
    let reopened = session(dir.path());
    assert!(
        reopened.invocation_approved("shell", STATUS),
        "an always answer is still in force in the next session"
    );
    assert!(!reopened.invocation_approved("shell", PUSH));
}

#[test]
fn a_session_answer_does_not_outlive_the_session() {
    let dir = tempfile::tempdir().expect("tempdir");
    {
        let session = session(dir.path());
        session.remember_invocation("shell", STATUS, InvocationChoice::Session);
        assert!(session.invocation_approved("shell", STATUS));
    }
    let reopened = session(dir.path());
    assert!(
        !reopened.invocation_approved("shell", STATUS),
        "a session answer is cleared with the session"
    );
    assert!(!reopened.invocation_approved("shell", PUSH));
    assert!(
        InvocationApprovals::load(dir.path()).is_empty(),
        "a session answer writes nothing durable"
    );
}

#[test]
fn a_once_answer_records_no_standing_grant() {
    let dir = tempfile::tempdir().expect("tempdir");
    let session = session(dir.path());
    session.remember_invocation("shell", STATUS, InvocationChoice::Once);
    assert!(
        !session.invocation_approved("shell", STATUS),
        "once is the ledger grant for this call, not a standing approval"
    );
    assert!(InvocationApprovals::load(dir.path()).is_empty());
}

#[test]
fn a_scope_answer_lands_on_the_invocation_it_names() {
    let dir = tempfile::tempdir().expect("tempdir");
    let session = session(dir.path());
    session.remember_scope_choice(
        r#"call_7:shell:{"command":"git status"}"#,
        InvocationChoice::Session,
    );
    assert!(session.invocation_approved("shell", STATUS));
    assert!(
        !session.invocation_approved("shell", PUSH),
        "an approval for one shell call must not authorize another"
    );
}

#[test]
fn the_always_store_round_trips_and_revokes() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut store = InvocationApprovals::load(dir.path());
    store.grant_in("shell", STATUS, dir.path()).expect("grant");
    assert!(InvocationApprovals::load(dir.path()).is_granted_in("shell", STATUS, dir.path()));
    assert!(
        !InvocationApprovals::load(dir.path()).is_granted_in("shell", PUSH, dir.path()),
        "the store is keyed by the argument bytes, not the tool alone"
    );
    assert!(
        !InvocationApprovals::load(dir.path()).is_granted_in(
            "shell",
            STATUS,
            std::path::Path::new("/elsewhere")
        ),
        "an always grant is bound to its workspace, not global"
    );
    let mut store = InvocationApprovals::load(dir.path());
    let workspace = store.keys()[0].workspace.clone();
    assert!(store
        .revoke_in("shell", STATUS, &workspace)
        .expect("revoke"));
    assert!(!InvocationApprovals::load(dir.path()).is_granted_in("shell", STATUS, dir.path()));
}

#[test]
fn a_corrupt_store_fails_closed_and_is_never_overwritten() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = InvocationApprovals::path(dir.path());
    let broken = "not json {{{";
    std::fs::write(&path, broken).expect("seed a corrupt store");

    let mut store = InvocationApprovals::load(dir.path());
    assert!(
        !store.is_granted_in("shell", STATUS, dir.path()),
        "a corrupt store approves nothing"
    );
    assert!(
        store.grant_in("shell", STATUS, dir.path()).is_err(),
        "a corrupt store must refuse to record over itself"
    );
    assert_eq!(
        std::fs::read_to_string(&path).expect("the file must still exist"),
        broken,
        "the corrupt file is evidence and must survive untouched"
    );
}
