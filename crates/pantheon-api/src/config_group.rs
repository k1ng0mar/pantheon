pub mod config_resolve {
    //! model-resolution precedence, in one place.
    //!
    //! explicit argument > env var > `config.toml` > hardcoded default.
    //!
    //! env beats the config file: exporting `PANTHEON_PROVIDER` in a shell or
    //! service unit is a visible choice for that process; config.toml is the
    //! persistent default. explicit call args (CLI flags, API fields) beat
    //! both. empty/whitespace values are ignored at every level, so an empty
    //! env var can't shadow a configured value.

    use crate::config::Config;
    use crate::model::{DefaultModel, FallbackChain};

    /// last-resort provider when nothing else names one.
    ///
    /// empty on purpose. pantheon doesn't pick a model for the user: the
    /// provider is either declared in `config.toml` by `pantheon setup` or
    /// supplied as an explicit arg/env var. unset resolves to "", which the
    /// provider plane rejects with a clear "no provider was configured" error -
    /// loud, names the fix, no silent guess at someone's local runtime.
    pub const DEFAULT_PROVIDER: &str = "";
    /// last-resort model. empty for the same reason as [`DEFAULT_PROVIDER`] -
    /// no model pantheon should choose on the user's behalf.
    pub const DEFAULT_MODEL: &str = "";

    /// Drop a typed `custom:` prefix from a provider reference. The
    /// namespace is Hermes-style config sugar: `custom:llm-router` names the
    /// same provider as `llm-router`. Pure so it applies before any catalog
    /// lookup (pantheon-api cannot see the provider catalog).
    pub fn strip_custom_prefix(id: &str) -> String {
        let t = id.trim();
        let prefix = "custom:";
        if t.len() > prefix.len() && t[..prefix.len()].eq_ignore_ascii_case(prefix) {
            return t[prefix.len()..].trim().to_string();
        }
        t.to_string()
    }

    /// non-empty env var, trimmed. empty/whitespace reads as unset so it can't
    /// shadow a configured value.
    pub fn env_nonempty(name: &str) -> Option<String> {
        std::env::var(name)
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    }

    /// resolve one model field under the canonical precedence: explicit
    /// argument > env var (skipped when `env_name` is empty) > `config.toml`
    /// value > default.
    pub fn resolve_field(
        explicit: Option<String>,
        env_name: &str,
        cfg_value: Option<&str>,
        default: &str,
    ) -> String {
        explicit
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .or_else(|| {
                if env_name.is_empty() {
                    None
                } else {
                    env_nonempty(env_name)
                }
            })
            .or_else(|| {
                cfg_value
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or_else(|| default.to_string())
    }

    #[test]
    fn custom_prefix_is_stripped_from_provider_refs() {
        assert_eq!(strip_custom_prefix("custom:llm-router"), "llm-router");
        assert_eq!(strip_custom_prefix(" CUSTOM:My-Router "), "My-Router");
        assert_eq!(strip_custom_prefix("openrouter"), "openrouter");
        // a bare `custom` has no name to strip; it stays for the catalogue to
        // recover against the single registered endpoint
        assert_eq!(strip_custom_prefix("custom"), "custom");
    }

    /// resolve the default chat model: explicit provider/model args >
    /// `[model]` > local default. env is deliberately not consulted: config is
    /// the single source of truth here, so a stale `PANTHEON_PROVIDER`/
    /// `PANTHEON_MODEL` in a shell can't silently shadow it.
    pub fn resolve_default_model(
        cfg: Option<&Config>,
        provider: Option<String>,
        model: Option<String>,
    ) -> DefaultModel {
        let section = cfg.and_then(|c| c.model.as_ref());
        DefaultModel {
            provider: strip_custom_prefix(&resolve_field(
                provider,
                "",
                section.map(|s| s.provider.as_str()),
                DEFAULT_PROVIDER,
            )),
            model: resolve_field(model, "", section.map(|s| s.model.as_str()), DEFAULT_MODEL),
            key_env: None,
        }
    }

    /// the `[model].fallbacks` chain as [`FallbackChain`]. empty when the
    /// section is absent or declares no fallbacks.
    pub fn resolve_fallback_chain(cfg: Option<&Config>) -> FallbackChain {
        let fallbacks = cfg
            .and_then(|c| c.model.as_ref())
            .map(|m| {
                m.fallbacks
                    .iter()
                    .map(|f| DefaultModel {
                        provider: strip_custom_prefix(&f.provider),
                        model: f.model.clone(),
                        key_env: f.key_env.clone(),
                    })
                    .collect()
            })
            .unwrap_or_default();
        FallbackChain { fallbacks }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        // these tests mutate process-global env; serialize them.
        static ENV_GUARD: std::sync::Mutex<()> = std::sync::Mutex::new(());

        fn cfg_with_model(provider: &str, model: &str) -> Config {
            Config {
                model: Some(crate::config::ModelSection {
                    provider: provider.to_string(),
                    model: model.to_string(),
                    ..Default::default()
                }),
                ..Default::default()
            }
        }

        fn clear_env() {
            std::env::remove_var("PANTHEON_PROVIDER");
            std::env::remove_var("PANTHEON_MODEL");
        }

        #[test]
        fn precedence_is_explicit_over_env_over_config_over_default() {
            let _g = ENV_GUARD.lock().expect("env guard");
            clear_env();
            let cfg = cfg_with_model("cfg-provider", "cfg-model");

            // nothing configured: pantheon doesn't pick a provider or model
            // for the user. the provider plane rejects the empty pair with a
            // clear "no provider was configured" error.
            let d = resolve_default_model(None, None, None);
            assert_eq!(d.provider, "");
            assert_eq!(d.model, "");

            // config beats default.
            let d = resolve_default_model(Some(&cfg), None, None);
            assert_eq!(d.provider, "cfg-provider");
            assert_eq!(d.model, "cfg-model");

            // env ignored: config wins even with env vars set.
            std::env::set_var("PANTHEON_PROVIDER", "env-provider");
            std::env::set_var("PANTHEON_MODEL", "env-model");
            let d = resolve_default_model(Some(&cfg), None, None);
            assert_eq!(d.provider, "cfg-provider");
            assert_eq!(d.model, "cfg-model");

            // explicit beats config.
            let d = resolve_default_model(
                Some(&cfg),
                Some("flag-provider".into()),
                Some("flag-model".into()),
            );
            assert_eq!(d.provider, "flag-provider");
            assert_eq!(d.model, "flag-model");
            clear_env();
        }

        #[test]
        fn empty_values_do_not_shadow() {
            let _g = ENV_GUARD.lock().expect("env guard");
            clear_env();
            let cfg = cfg_with_model("cfg-provider", "cfg-model");

            // env ignored entirely: even a set env var doesn't shadow config.
            std::env::set_var("PANTHEON_PROVIDER", "   ");
            let d = resolve_default_model(Some(&cfg), None, None);
            assert_eq!(d.provider, "cfg-provider");

            // empty explicit arg reads as unset: config wins.
            std::env::set_var("PANTHEON_PROVIDER", "env-provider");
            let d = resolve_default_model(Some(&cfg), Some("".into()), None);
            assert_eq!(d.provider, "cfg-provider");
            clear_env();
        }

        #[test]
        fn fields_resolve_independently() {
            let _g = ENV_GUARD.lock().expect("env guard");
            clear_env();
            let cfg = cfg_with_model("cfg-provider", "cfg-model");
            std::env::set_var("PANTHEON_MODEL", "env-model");
            // env ignored for both fields: both fall to config.
            let d = resolve_default_model(Some(&cfg), None, None);
            assert_eq!(d.provider, "cfg-provider");
            assert_eq!(d.model, "cfg-model");
            clear_env();
        }

        #[test]
        fn fallback_chain_from_config() {
            let _g = ENV_GUARD.lock().expect("env guard");
            let mut cfg = cfg_with_model("p", "m");
            let section = cfg.model.as_mut().expect("model section");
            section.fallbacks = vec![
                crate::config::FallbackEntry {
                    provider: "fb1p".into(),
                    model: "fb1m".into(),
                    key_env: Some("FB1_KEY".into()),
                },
                crate::config::FallbackEntry {
                    provider: "fb2p".into(),
                    model: "fb2m".into(),
                    key_env: None,
                },
            ];
            let chain = resolve_fallback_chain(Some(&cfg));
            assert_eq!(chain.fallbacks.len(), 2);
            assert_eq!(chain.fallbacks[0].provider, "fb1p");
            assert_eq!(chain.fallbacks[0].key_env.as_deref(), Some("FB1_KEY"));
            assert_eq!(chain.fallbacks[1].model, "fb2m");
            assert_eq!(chain.fallbacks[1].key_env, None);

            let empty = resolve_fallback_chain(None);
            assert!(empty.fallbacks.is_empty());
        }
    }
}

pub mod config_schema {
    //! pantheon config schema primitives.
    //!
    //! the full `config.toml` document lives in `pantheon-tui::config`; this
    //! module holds the schema pieces other crates validate against:
    //! [`SecretRef`] (env-sourced API keys - raw values rejected by design).
    //!
    //! here rather than in `pantheon-tui` so the dashboard and other
    //! control-plane crates can validate config edits without depending on
    //! the TUI.

    use serde::{Deserialize, Serialize};

    /// where an API key comes from. only env sourcing; raw values in the
    /// config file are rejected by design.
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct SecretRef {
        pub source: String,
        pub name: String,
    }

    impl SecretRef {
        pub fn from_env(name: impl Into<String>) -> Self {
            Self {
                source: "env".into(),
                name: name.into(),
            }
        }
        /// resolve at runtime. never print the value.
        pub fn resolve(&self) -> Option<String> {
            if self.source == "env" && !self.name.is_empty() {
                std::env::var(&self.name).ok().filter(|v| !v.is_empty())
            } else {
                None
            }
        }
        pub fn validate(&self) -> Result<(), String> {
            if self.source != "env" {
                return Err(format!(
                    "secret source {:?} is not supported (only \"env\")",
                    self.source
                ));
            }
            if self.name.is_empty() {
                return Err("secret name cannot be empty".into());
            }
            if self
                .name
                .chars()
                .all(|c| c.is_ascii_uppercase() || c == '_')
            {
                Ok(())
            } else {
                Err(format!(
                    "secret name {:?} should be an env var name (UPPER_SNAKE)",
                    self.name
                ))
            }
        }
    }

    /// How long a trust-granted policy rule lives before it asks again:
    /// the same 90 days an "Always allow" invocation grant gets
    /// ([`crate::approval::ALWAYS_TTL_MS`]). One bar for both durable
    /// grants, so neither silently outlives the other.
    pub const TRUST_TTL_MS: u64 = crate::approval::ALWAYS_TTL_MS;

    fn now_ms() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0)
    }

    /// Canonical spelling of a workspace root for binding comparison, so a
    /// symlinked spelling of the same tree still matches. `None` when the
    /// path cannot be canonicalized (gone, unreadable): a binding that
    /// cannot be checked must not match anything.
    pub fn canonical_workspace(workspace: &std::path::Path) -> Option<String> {
        std::fs::canonicalize(workspace)
            .ok()
            .map(|p| p.to_string_lossy().into_owned())
    }

    /// One capability rule as written in `policy.toml`. `capability` is a
    /// policy token ([`crate::capability::Capability::token`]); `decision` is
    /// `allow`, `deny`, or `approval`.
    ///
    /// `expires_at_ms` (epoch milliseconds) is optional metadata. A rule
    /// the TUI wrote from a trust decision carries one, 90 days out
    /// ([`TRUST_TTL_MS`]), and stops applying once it passes. A rule with
    /// no expiry is operator-written (hand-edited, or saved from the
    /// `/permissions` panel) and keeps applying until the operator
    /// changes it: expiry is a property of the trust grant, not of the
    /// file format, so existing files keep working unchanged.
    ///
    /// `workspace` is the scope binding. Absent = a global rule: every
    /// workspace, which is what every rule written before project trust
    /// existed means, so legacy files keep working unchanged. Present =
    /// a project rule: it applies only when the session's workspace root
    /// canonicalizes to exactly this path. It is stored canonical (see
    /// [`canonical_workspace`]) and compared canonical, so a symlinked
    /// spelling of the same tree matches and a sibling tree never does.
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct PolicyRule {
        pub capability: String,
        pub decision: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub expires_at_ms: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub workspace: Option<String>,
    }

    impl PolicyRule {
        /// True when this rule carries an expiry that has passed at
        /// `now_ms`. An expiry of 0 is already past: fail closed.
        pub fn is_expired(&self, now_ms: u64) -> bool {
            self.expires_at_ms.is_some_and(|expires| expires <= now_ms)
        }

        /// True for a project-scoped rule (bound to one workspace);
        /// false for a global rule.
        pub fn is_project(&self) -> bool {
            self.workspace.is_some()
        }

        /// Whether this rule applies in `workspace`. A global rule
        /// applies everywhere, including when the workspace is unknown.
        /// A project rule applies only on an exact canonical match; an
        /// unknown or uncanonicalizable workspace never matches, so a
        /// project grant cannot leak into a session whose tree nobody
        /// named.
        pub fn applies_in(&self, workspace: Option<&std::path::Path>) -> bool {
            match &self.workspace {
                None => true,
                Some(bound) => workspace
                    .and_then(canonical_workspace)
                    .is_some_and(|current| {
                        canonical_workspace(std::path::Path::new(bound))
                            .is_some_and(|bound| bound == current)
                    }),
            }
        }

        /// Short scope word for display: `global`, or `project <path>`.
        pub fn scope_label(&self) -> String {
            match &self.workspace {
                None => "global".to_string(),
                Some(workspace) => format!("project {workspace}"),
            }
        }
    }

    /// `<data_dir>/policy.toml`: per-capability overrides layered on the
    /// policy the selected tool groups build. This is the file the
    /// `/permissions` panel writes; `config.toml` keeps only the `[tools]`
    /// selection, so a rule stays a readable list and the selection stays a
    /// set of group flags.
    ///
    /// Missing = no overrides (the selection is the whole policy). A malformed
    /// file is reported and treated as empty rather than silently widening
    /// the policy: the fallback direction is always "fewer permissions".
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    pub struct PolicyFile {
        #[serde(default)]
        pub rules: Vec<PolicyRule>,
    }

    impl PolicyFile {
        pub fn path(data_dir: &std::path::Path) -> std::path::PathBuf {
            data_dir.join("policy.toml")
        }

        /// Load the overrides. `Ok(None)` when the file is absent - that is
        /// not an error, it is the common "never opened the panel" case.
        pub fn load(data_dir: &std::path::Path) -> Result<Option<Self>, String> {
            let path = Self::path(data_dir);
            let text = match std::fs::read_to_string(&path) {
                Ok(t) => t,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                Err(e) => return Err(format!("{}: {e}", path.display())),
            };
            toml::from_str::<Self>(&text)
                .map(Some)
                .map_err(|e| format!("{}: {e}", path.display()))
        }

        /// Write the overrides atomically. An empty rule list removes the
        /// file instead of leaving a stub, so "no overrides" has one
        /// representation on disk.
        pub fn save(&self, data_dir: &std::path::Path) -> Result<(), String> {
            let path = Self::path(data_dir);
            if self.rules.is_empty() {
                return match std::fs::remove_file(&path) {
                    Ok(()) => Ok(()),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                    Err(e) => Err(format!("{}: {e}", path.display())),
                };
            }
            let text =
                toml::to_string_pretty(self).map_err(|e| format!("serialize policy: {e}"))?;
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("{}: {e}", parent.display()))?;
            }
            crate::data_dir::atomic_write_text(&path, &text)
                .map_err(|e| format!("{}: {e}", path.display()))
        }

        /// Apply these overrides onto a base policy, global rules only:
        /// with no workspace named, a project rule must not apply. Entry
        /// points that know their workspace use [`Self::apply_in`].
        pub fn apply(&self, base: &mut crate::capability::Policy) -> Vec<String> {
            self.apply_at_in(base, now_ms(), None)
        }

        /// [`Self::apply`] at an explicit instant, for tests.
        pub fn apply_at(&self, base: &mut crate::capability::Policy, now_ms: u64) -> Vec<String> {
            self.apply_at_in(base, now_ms, None)
        }

        /// Apply these overrides for a session rooted at `workspace`.
        /// Rules the file cannot read (unknown token, unknown decision)
        /// are skipped: one bad line must not throw away the whole list,
        /// and skipping can only leave a capability at its base
        /// (stricter) decision, never widen it. Expired trust rules are
        /// skipped the same way and reported, so the operator hears that
        /// a grant lapsed instead of wondering why approvals came back;
        /// an expired project rule for some other workspace is not
        /// reported here, it is not this session's news. Project rules
        /// for other workspaces are skipped silently: they are live
        /// grants elsewhere, not problems. This is the load path for
        /// every session entry point (TUI `policy_for_config`, dashboard
        /// maintenance sessions), so scope and expiry are honoured
        /// wherever the file is read. The hardline denylist sits inside
        /// `Policy::set_decision`/`check`, before every rule here.
        pub fn apply_in(
            &self,
            base: &mut crate::capability::Policy,
            workspace: Option<&std::path::Path>,
        ) -> Vec<String> {
            self.apply_at_in(base, now_ms(), workspace)
        }

        /// [`Self::apply_in`] at an explicit instant, for tests. Global
        /// rules apply first, then project rules, so a project rule
        /// decides its own workspace whatever order the file lists them
        /// in; within one scope the later rule wins, as before.
        pub fn apply_at_in(
            &self,
            base: &mut crate::capability::Policy,
            now_ms: u64,
            workspace: Option<&std::path::Path>,
        ) -> Vec<String> {
            let mut skipped = Vec::new();
            for project_pass in [false, true] {
                for rule in self.rules.iter().filter(|r| r.is_project() == project_pass) {
                    if !rule.applies_in(workspace) {
                        continue;
                    }
                    if rule.is_expired(now_ms) {
                        skipped.push(format!(
                            "policy.toml: {} -> {} ({}) expired; rule ignored (re-trust it, or edit the file)",
                            rule.capability,
                            rule.decision,
                            rule.scope_label()
                        ));
                        continue;
                    }
                    match crate::capability::Decision::parse(&rule.decision) {
                        Some(decision) => {
                            let cap = crate::capability::Capability::from_token(&rule.capability);
                            base.set_decision(cap, decision);
                        }
                        None => skipped.push(format!(
                            "policy.toml: {} -> {:?} is not allow|deny|approval; rule ignored",
                            rule.capability, rule.decision
                        )),
                    }
                }
            }
            skipped
        }

        /// Render a policy back into the file's rule list (panel save path).
        /// Rendered rules are global and carry no expiry: the live policy
        /// does not know which of its rules came from a trust grant, or
        /// which scope granted them. Save paths that must not strip a
        /// live trust expiry or widen a scoped grant use
        /// [`Self::from_policy_preserving_in`] instead.
        pub fn from_policy(policy: &crate::capability::Policy) -> Self {
            Self {
                rules: policy
                    .entries()
                    .into_iter()
                    .map(|(cap, decision)| PolicyRule {
                        capability: cap.token(),
                        decision: decision.as_str().to_string(),
                        expires_at_ms: None,
                        workspace: None,
                    })
                    .collect(),
            }
        }

        /// [`Self::from_policy_preserving_in`] with no workspace and no
        /// session grants: project rules carry over untouched and no
        /// rendered rule is explained by a scoped grant.
        pub fn from_policy_preserving(
            policy: &crate::capability::Policy,
            previous: Option<&Self>,
            now_ms: u64,
        ) -> Self {
            Self::from_policy_preserving_in(
                policy,
                previous,
                now_ms,
                None,
                &std::collections::BTreeSet::new(),
            )
        }

        /// Render a policy for saving without laundering trust grants.
        ///
        /// The live policy is one flat decision per capability, but it
        /// was built from layers: the tool selection, global rules, a
        /// project rule for `workspace`, and scoped allows the caller
        /// names (`scoped_allows`: session-only trust, plus a project
        /// grant being written by this same save). Rendering it flat
        /// would widen the scoped layers into permanent global rules,
        /// so this render puts each layer back:
        ///
        /// - A rendered rule matching a live previous global rule keeps
        ///   that rule's expiry; one whose only global match expired is
        ///   dropped, so an unrelated save cannot resurrect a lapsed
        ///   grant as permanent (a baseline decision the tool selection
        ///   re-derives is unaffected, since the next load rebuilds it).
        /// - A rendered `allow` explained by a live project rule for
        ///   this workspace, or by session trust, with no live global
        ///   rule behind it, is not rendered global at all: the project
        ///   rule below carries it, or nothing does and it dies with
        ///   the session, which is what those scopes promised.
        /// - Previous project rules for other workspaces carry over
        ///   verbatim while live: a save in this workspace must not
        ///   revoke a grant made in another. A project rule for this
        ///   workspace carries while the live decision still matches
        ///   it; an operator edit to a different decision drops it
        ///   (the rendered global rule then says what they chose).
        /// - Expired project rules drop, like expired global ones.
        ///
        /// Without this, any `/permissions` save would strip
        /// `expires_at_ms` from every trust rule in the file, widen
        /// project and session grants to global, and quietly make them
        /// all permanent.
        pub fn from_policy_preserving_in(
            policy: &crate::capability::Policy,
            previous: Option<&Self>,
            now_ms: u64,
            workspace: Option<&std::path::Path>,
            scoped_allows: &std::collections::BTreeSet<String>,
        ) -> Self {
            let mut file = Self::from_policy(policy);
            let Some(previous) = previous else {
                // No previous file: a scoped allow is still not the
                // file's to keep as a global rule.
                file.rules.retain(|rule| {
                    !(rule.decision == "allow" && scoped_allows.contains(&rule.capability))
                });
                return file;
            };
            let global_match = |rule: &PolicyRule, live: bool| {
                previous.rules.iter().any(|old| {
                    !old.is_project()
                        && old.capability == rule.capability
                        && old.decision == rule.decision
                        && old.is_expired(now_ms) != live
                })
            };
            let explained_by_scope = |rule: &PolicyRule| {
                rule.decision == "allow"
                    && (scoped_allows.contains(&rule.capability)
                        || previous.rules.iter().any(|old| {
                            old.is_project()
                                && old.applies_in(workspace)
                                && !old.is_expired(now_ms)
                                && old.capability == rule.capability
                                && old.decision == rule.decision
                        }))
            };
            file.rules.retain(|rule| {
                if global_match(rule, true) {
                    return true;
                }
                if explained_by_scope(rule) {
                    return false;
                }
                // Only an expired global match: a lapsed grant still in
                // the live policy, dropped rather than resurrected.
                !global_match(rule, false)
            });
            for rule in &mut file.rules {
                rule.expires_at_ms = previous
                    .rules
                    .iter()
                    .rev()
                    .find(|old| {
                        !old.is_project()
                            && old.capability == rule.capability
                            && old.decision == rule.decision
                            && !old.is_expired(now_ms)
                    })
                    .and_then(|old| old.expires_at_ms);
            }
            for old in previous.rules.iter().filter(|r| r.is_project()) {
                if old.is_expired(now_ms) {
                    continue;
                }
                if old.applies_in(workspace) {
                    // This workspace's rule: keep it only while the live
                    // decision is still the one it granted. An unreadable
                    // decision is the operator's file, not ours to drop.
                    if let Some(decision) = crate::capability::Decision::parse(&old.decision) {
                        let cap = crate::capability::Capability::from_token(&old.capability);
                        if policy.check(&cap) != decision {
                            continue;
                        }
                    }
                }
                file.rules.push(old.clone());
            }
            file.rules.sort_by(|a, b| {
                a.capability
                    .cmp(&b.capability)
                    .then_with(|| a.workspace.cmp(&b.workspace))
            });
            file
        }

        /// Stamp an expiry on the global rule for `capability` (the
        /// global trust save path). Project rules for the same
        /// capability are a different grant and are never stamped.
        /// False when the rendered file has no such rule, which the
        /// caller reports rather than claiming a grant was saved.
        pub fn set_rule_expiry(&mut self, capability: &str, expires_at_ms: u64) -> bool {
            match self
                .rules
                .iter_mut()
                .find(|r| r.capability == capability && !r.is_project())
            {
                Some(rule) => {
                    rule.expires_at_ms = Some(expires_at_ms);
                    true
                }
                None => false,
            }
        }

        /// Write a trust grant as an `allow` rule at one scope,
        /// replacing any earlier rule for the same capability at the
        /// same scope and leaving every other scope's rule alone:
        /// trusting globally does not revoke a project grant, and
        /// trusting a project does not revoke the global one.
        /// `workspace` is the canonical binding for a project grant,
        /// `None` for global.
        pub fn upsert_trust_rule(
            &mut self,
            capability: &str,
            workspace: Option<String>,
            expires_at_ms: u64,
        ) {
            self.rules
                .retain(|r| !(r.capability == capability && r.workspace == workspace));
            self.rules.push(PolicyRule {
                capability: capability.to_string(),
                decision: "allow".to_string(),
                expires_at_ms: Some(expires_at_ms),
                workspace,
            });
            self.rules.sort_by(|a, b| {
                a.capability
                    .cmp(&b.capability)
                    .then_with(|| a.workspace.cmp(&b.workspace))
            });
        }

        /// Remove the rule for `capability` at exactly one scope
        /// (`workspace` = the canonical project binding, `None` =
        /// global), leaving other scopes' rules for the same capability
        /// in place. True when a rule was removed.
        pub fn remove_rule(&mut self, capability: &str, workspace: Option<&str>) -> bool {
            let before = self.rules.len();
            self.rules
                .retain(|r| !(r.capability == capability && r.workspace.as_deref() == workspace));
            self.rules.len() != before
        }
    }
}

pub mod dotenv {
    //! `<data_dir>/.env`: the pantheon folder's own key store.
    //!
    //! `pantheon model` writes API keys here (`PANTHEON_KEY_X=...`, comma
    //! separated when stacked). every CLI invocation loads this file first:
    //! entries fill in process env vars not already set, so an exported var
    //! always beats the file, and raw keys never appear in `config.toml`
    //! (which stores only env-var *names*).
    //!
    //! format: `KEY=VALUE` per line, `#` comments and blank lines ignored,
    //! optional `export ` prefix, single/double quotes stripped.

    use std::path::Path;
    use std::path::PathBuf;

    use fs2::FileExt as _;

    /// parse dotenv text into `(KEY, value)` pairs. later lines win.
    pub fn parse_dotenv(text: &str) -> Vec<(String, String)> {
        let mut out = Vec::new();
        for raw_line in text.lines() {
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let line = line.strip_prefix("export ").map(str::trim).unwrap_or(line);
            let Some(eq) = line.find('=') else { continue };
            let key = line[..eq].trim();
            if key.is_empty() || !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                continue;
            }
            let mut value = line[eq + 1..].trim().to_string();
            // strip an inline comment only when the value is unquoted.
            if !(value.starts_with('\'') || value.starts_with('"')) {
                if let Some(hash) = value.find(" #") {
                    value.truncate(hash);
                    value = value.trim_end().to_string();
                }
            }
            // strip one layer of matching quotes. double-quoted values honor
            // the two escapes the writer emits (`\"` and `\\`); any other
            // backslash sequence stays literal so hand-written files (e.g.
            // `"C:\path"`) keep reading exactly as before. single-quoted
            // values are literal, shell-style.
            if value.len() >= 2 && value.starts_with('"') && value.ends_with('"') {
                value = unescape_dotenv_value(&value[1..value.len() - 1]);
            } else if value.len() >= 2 && value.starts_with('\'') && value.ends_with('\'') {
                value = value[1..value.len() - 1].to_string();
            }
            out.push((key.to_string(), value));
        }
        out
    }

    /// undo the writer's escaping inside a double-quoted value: `\"` -> `"`,
    /// `\\` -> `\`. any other `\x` kept verbatim (backslash included) so
    /// values the writer never produced still parse.
    fn unescape_dotenv_value(inner: &str) -> String {
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                match chars.next() {
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    Some(other) => {
                        out.push('\\');
                        out.push(other);
                    }
                    None => out.push('\\'),
                }
            } else {
                out.push(c);
            }
        }
        out
    }

    /// render a value for the file: always double-quoted, `\` and `"` escaped.
    /// `parse_dotenv` strips ` #` comments and edge whitespace only on unquoted
    /// values, so a raw `abc # def` would read back as `abc`. values must be
    /// single-line; callers reject `\n`/`\r`.
    fn quote_dotenv_value(value: &str) -> String {
        let mut out = String::with_capacity(value.len() + 2);
        out.push('"');
        for c in value.chars() {
            match c {
                '\\' => out.push_str("\\\\"),
                '"' => out.push_str("\\\""),
                _ => out.push(c),
            }
        }
        out.push('"');
        out
    }

    fn dotenv_path(data_dir: &Path) -> std::path::PathBuf {
        data_dir.join(".env")
    }

    /// path of a named dotenv-style file inside `data_dir` (e.g. the
    /// website-login vault `logins.env`). same dir, same atomic + permission
    /// semantics as `.env`.
    pub fn dotenv_file_path(data_dir: &Path, file_name: &str) -> std::path::PathBuf {
        data_dir.join(file_name)
    }

    /// the key a raw line assigns, if any (`export ` prefix tolerated). used
    /// by upsert/delete so all three agree on what "the K1 line" is.
    fn dotenv_line_key(raw_line: &str) -> Option<&str> {
        let trimmed = raw_line.trim();
        let probe = trimmed
            .strip_prefix("export ")
            .map(str::trim)
            .unwrap_or(trimmed);
        let eq = probe.find('=')?;
        let key = probe[..eq].trim();
        if key.is_empty() || !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return None;
        }
        Some(key)
    }

    /// process-wide write lock for dotenv files, the in-process half of the
    /// write exclusion. every read-modify-write below runs inside
    /// [`with_dotenv_write_lock`], which holds this mutex for the whole
    /// read -> transform -> write (concurrent `set` calls in this process
    /// can't interleave and lose updates - fresh-broker-per-request means the
    /// lock can't live on the broker) AND an exclusive flock on a sidecar
    /// `<target>.lock` (so writers in *other* processes can't interleave
    /// either). reads stay unlocked: every write is an atomic rename, so a
    /// concurrent reader sees the old file or the new one.
    static DOTENV_WRITE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// sidecar lock file for a dotenv target: `<target>.lock`
    /// (`<data_dir>/.env` -> `<data_dir>/.env.lock`). never renamed, so the
    /// inode the flock pins stays stable across the target's atomic renames -
    /// locking the target directly would be racy, since the rename swaps the
    /// locked inode out from under the locker.
    fn dotenv_lock_path(path: &Path) -> PathBuf {
        let mut s = path.as_os_str().to_owned();
        s.push(".lock");
        PathBuf::from(s)
    }

    fn open_dotenv_lock_file(lock_path: &Path) -> std::io::Result<std::fs::File> {
        let mut opts = std::fs::OpenOptions::new();
        opts.read(true).write(true).create(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        opts.open(lock_path)
    }

    /// whether `pid` names a live process. separates a temp leaked by a dead
    /// writer from one owned by a live writer (e.g. an older binary writing
    /// without the flock).
    #[cfg(target_os = "linux")]
    fn pid_is_alive(pid: u32) -> bool {
        let stat = match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
            Ok(s) => s,
            Err(_) => return false, // no /proc entry: not alive
        };
        // a zombie still has a /proc entry but holds no fds, so it can't own a
        // temp either: treat it as dead. field 3 of /proc/<pid>/stat is the
        // state code; the comm field can itself contain ')', hence `rfind`.
        // unparseable-but-present = alive (conservative: a live writer's temp
        // must never be reaped).
        let Some(close) = stat.rfind(')') else {
            return true;
        };
        !matches!(stat[close + 1..].trim_start().chars().next(), Some('Z'))
    }

    /// macOS and other unix hosts have no /proc. `ps -p <pid>` checks liveness
    /// without pulling a libc dependency into this leaf crate.
    #[cfg(all(unix, not(target_os = "linux")))]
    fn pid_is_alive(pid: u32) -> bool {
        std::process::Command::new("ps")
            .arg("-p")
            .arg(pid.to_string())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|status| status.success())
            .unwrap_or(true)
    }

    /// windows has no /proc either. `tasklist /FI "PID eq N"` returns a
    /// non-empty row for a live process and an "INFO:" line for a dead one.
    #[cfg(windows)]
    fn pid_is_alive(pid: u32) -> bool {
        let pid = pid.to_string();
        let Ok(out) = std::process::Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/NH"])
            .output()
        else {
            return true; // conservative: never reap on an unknown host
        };
        let stdout = String::from_utf8_lossy(&out.stdout);
        stdout
            .lines()
            .any(|line| line.split_whitespace().any(|field| field == pid))
    }

    /// where liveness can't be checked, never sweep - a live writer's temp must
    /// not be removed.
    #[cfg(all(not(unix), not(windows)))]
    fn pid_is_alive(_pid: u32) -> bool {
        true
    }

    /// remove `<target>.tmp.<pid>` temps leaked by writers that died mid-write
    /// (kill -9 between temp creation and rename leaves them; we saw dozens
    /// across repeated kill rounds). only temps whose pid is dead go - a live
    /// writer's temp is never touched - so it's safe to call at startup
    /// ([`load_dotenv`]) and on every write.
    ///
    /// matches the [`atomic_write_dotenv_file`] naming (`<target>.tmp.<pid>`,
    /// e.g. `.env.tmp.123`; note a target that already has an extension keeps
    /// only its stem: `logins.env` -> `logins.tmp.<pid>`). only the known
    /// dotenv targets are swept, so another component's `<name>.tmp.<pid>`
    /// file in the data dir is never deleted by mistake.
    pub fn sweep_stale_dotenv_temps(data_dir: &Path) {
        const KNOWN_PREFIXES: [&str; 3] = [".env", "gateway", "logins"];
        let Ok(entries) = std::fs::read_dir(data_dir) else {
            return;
        };
        let me = std::process::id();
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let Some((prefix, pid_s)) = name.rsplit_once(".tmp.") else {
                continue;
            };
            if !KNOWN_PREFIXES.contains(&prefix) {
                continue;
            }
            if pid_s.is_empty() || !pid_s.bytes().all(|b| b.is_ascii_digit()) {
                continue;
            }
            let Ok(pid) = pid_s.parse::<u32>() else {
                continue;
            };
            if pid == me || pid_is_alive(pid) {
                continue;
            }
            let _ = std::fs::remove_file(entry.path());
        }
    }

    /// run `f` with the full dotenv write exclusion held, in fixed order: the
    /// process-wide mutex, then an exclusive flock on the sidecar
    /// `<target>.lock`. the flock is blocking - a writer waits its turn rather
    /// than failing - and the OS releases it if the holder dies, so a kill -9'd
    /// writer can't wedge later writers; it can only leak its temp, reaped here
    /// by [`sweep_stale_dotenv_temps`] (we hold the exclusive flock, so no live
    /// flock-aware writer can own a temp for this target right now; the pid
    /// check also protects temps from writers predating the flock).
    fn with_dotenv_write_lock<T>(
        path: &Path,
        f: impl FnOnce() -> std::io::Result<T>,
    ) -> std::io::Result<T> {
        // recover from a poisoned lock (a prior writer panicked holding it)
        // instead of panicking the process - same pattern as the workspace
        // lock. a poisoned lock means the previous write may be half-done, but
        // the flock + atomic rename still bound the damage, and refusing to
        // ever write again is strictly worse.
        let _proc = DOTENV_WRITE_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let lock_path = dotenv_lock_path(path);
        let lock_file = match open_dotenv_lock_file(&lock_path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                // `delete_*` on a missing data dir: make room for the lock
                // file rather than failing the whole operation.
                if let Some(parent) = lock_path.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                open_dotenv_lock_file(&lock_path)?
            }
            Err(e) => return Err(e),
        };
        lock_file.lock_exclusive()?;
        struct Unlock<'a>(&'a std::fs::File);
        impl Drop for Unlock<'_> {
            fn drop(&mut self) {
                let _ = self.0.unlock();
            }
        }
        let _flock = Unlock(&lock_file);
        if let Some(parent) = lock_path.parent() {
            sweep_stale_dotenv_temps(parent);
        }
        f()
    }

    /// write `text` to `path` atomically: bytes go to a temp file created
    /// owner-only *at creation* (no umask window - never world-readable, not
    /// even briefly), fsynced, then renamed over the target. a crash at any
    /// point leaves the old file or the complete new one, never a torn one.
    /// temp name carries the pid so two processes writing at once can't share
    /// it.
    fn atomic_write_dotenv_file(path: &Path, text: &str) -> std::io::Result<()> {
        let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
        {
            let mut opts = std::fs::OpenOptions::new();
            opts.write(true).create(true).truncate(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            let mut f = opts.open(&tmp)?;
            use std::io::Write;
            f.write_all(text.as_bytes())?;
            f.sync_all()?;
        }
        // belt and braces: mode was set at creation, but a pre-existing temp
        // (stale pid reuse) could carry wider permissions.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
        }
        std::fs::rename(&tmp, path)?;
        Ok(())
    }

    /// load `<data_dir>/.env` into the process environment. never overrides an
    /// already-set var. missing/unreadable = no-op. like every dotenv loader,
    /// last occurrence of a key wins.
    ///
    /// security-boundary keys (see `is_security_boundary_env_key`) are still
    /// honored - the decision is logged-only - but the loader announces each:
    /// the file has more writers than the operator (migration carry, the
    /// dashboard env endpoint), so a planted line must not flip a gate without
    /// a trace.
    ///
    /// also reaps stale `<target>.tmp.<pid>` files from writers that died
    /// mid-write (see [`sweep_stale_dotenv_temps`]): runs at every CLI startup,
    /// so leaked temps don't pile up across kill -9 rounds.
    pub fn load_dotenv(data_dir: &Path) {
        sweep_stale_dotenv_temps(data_dir);
        let Ok(text) = std::fs::read_to_string(dotenv_path(data_dir)) else {
            return;
        };
        // reversed + set-if-absent = last occurrence wins, exports still win.
        for (key, value) in parse_dotenv(&text).into_iter().rev() {
            if is_dotenv_refused_env_key(&key) {
                // Refused outright, not logged-and-honored: these select the
                // terminal transport, SSH destination, executable lookup path,
                // or data dir itself. Legacy sandbox keys remain refused so a
                // planted line cannot silently choose a removed isolation mode.
                // The operator sets current keys in the shell or `[terminal]`.
                eprintln!(
                    "pantheon: {}/.env sets {key}, which is refused from this file \
                     (it selects the terminal transport or the data dir). Export it \
                     in the shell that starts pantheon, or use the [terminal] \
                     config section; legacy sandbox keys are migration errors.",
                    data_dir.display()
                );
                continue;
            }
            if std::env::var_os(&key).is_none() {
                if is_security_boundary_env_key(&key) {
                    eprintln!(
                        "pantheon: {}/.env is setting {key} - a security-boundary opt-in \
                         (isolation/SSRF gate). Honored, but anyone who can write this \
                         file can flip it for every future launch; prefer exporting it \
                         in the shell that starts pantheon.",
                        data_dir.display()
                    );
                }
                std::env::set_var(&key, &value);
            }
        }
    }

    /// keys whose value gates a security boundary rather than configuring the
    /// process. These are refused from `<data_dir>/.env` (see
    /// [`DOTENV_REFUSED_ENV_KEYS`], which includes every key here): the
    /// file is data-dir state, writable by more than the operator, so a
    /// planted line must not opt into direct fallback, point the catalog
    /// at a file whose `auth_command` runs on the host, or inject a
    /// loader library into spawned children. The shell environment is
    /// the sanctioned surface for all of them.
    const SECURITY_BOUNDARY_ENV_KEYS: &[&str] = &[
        "PANTHEON_SANDBOX_FALLBACK",
        // a catalog file's `auth_command` runs under `sh -c` on the host.
        "PANTHEON_CATALOG",
        // loader injection into every child pantheon spawns.
        "LD_PRELOAD",
        "LD_LIBRARY_PATH",
        "DYLD_INSERT_LIBRARIES",
        "DYLD_LIBRARY_PATH",
    ];

    /// whether `key` is one of [`SECURITY_BOUNDARY_ENV_KEYS`] (exact match:
    /// dotenv keys are case-sensitive, like the env lookups they feed).
    fn is_security_boundary_env_key(key: &str) -> bool {
        SECURITY_BOUNDARY_ENV_KEYS.contains(&key)
    }

    /// keys refused from `<data_dir>/.env` outright. Unlike the
    /// logged-and-honored list above, these have a sanctioned operator
    /// surface that is not this file (the shell environment or `[terminal]`
    /// config). `PANTHEON_TERMINAL_BACKEND` and `PANTHEON_SSH_HOST`/`PORT`
    /// choose where commands run; legacy sandbox keys are retained here so
    /// they are refused rather than silently honored. `PATH` chooses binary
    /// lookup, and `PANTHEON_DATA_DIR`/`HOME`/`XDG_DATA_HOME` choose where
    /// approvals and secrets live. `PANTHEON_PYTHON`,
    /// `PANTHEON_BROWSER_BINARY` and `SHELL` choose which binary runs
    /// plugin/browser/shell code, and `PANTHEON_EXT_DIR`/`PANTHEON_SKILLS_DIR`
    /// choose where loadable plugin and skill code is read from. No setup
    /// flow writes any of these to this file; the shell environment is their
    /// surface.
    const DOTENV_REFUSED_ENV_KEYS: &[&str] = &[
        "PANTHEON_SANDBOX_FALLBACK",
        "PANTHEON_CATALOG",
        "LD_PRELOAD",
        "LD_LIBRARY_PATH",
        "DYLD_INSERT_LIBRARIES",
        "DYLD_LIBRARY_PATH",
        "PANTHEON_TERMINAL_BACKEND",
        "PANTHEON_SANDBOX_BACKEND",
        "PANTHEON_SANDBOX_PROFILE",
        "PANTHEON_SANDBOX_DOCKER_IMAGE",
        "PANTHEON_SSH_HOST",
        "PANTHEON_SSH_PORT",
        "PANTHEON_SANDBOX_PATH",
        "PANTHEON_DATA_DIR",
        "PATH",
        "HOME",
        "USERPROFILE",
        "PANTHEON_PYTHON",
        "PANTHEON_EXT_DIR",
        "PANTHEON_SKILLS_DIR",
        "PANTHEON_BROWSER_BINARY",
        "XDG_DATA_HOME",
        "SHELL",
    ];

    fn is_dotenv_refused_env_key(key: &str) -> bool {
        DOTENV_REFUSED_ENV_KEYS.contains(&key)
    }

    /// insert or replace `KEY=value` in `<data_dir>/.env`, preserving every
    /// other line (comments, order). a hand-edited file with duplicate KEY
    /// lines collapses to one (last-wins, matching `load_dotenv`). creates the
    /// file (and dir) if missing.
    ///
    /// atomic: the whole read-modify-write holds the cross-process write
    /// exclusion (process mutex + exclusive flock) and writes via temp-file +
    /// rename, so a crash mid-write never tears the file. values are quoted so
    /// they round-trip losslessly through [`parse_dotenv`].
    pub fn upsert_dotenv(data_dir: &Path, key: &str, value: &str) -> std::io::Result<()> {
        upsert_dotenv_file(data_dir, ".env", key, value)
    }

    /// [`upsert_dotenv`] against a named dotenv-style file inside `data_dir`.
    ///
    /// holds the full cross-process write exclusion (process mutex + exclusive
    /// flock) for the whole read-modify-write, so concurrent writers in this or
    /// any other process serialize instead of losing updates.
    ///
    /// validates like [`apply_dotenv_batch`]: key must be a valid dotenv key,
    /// value single-line - a direct caller can't write a key with spaces or a
    /// multi-line value `quote_dotenv_value` doesn't escape, which would corrupt
    /// the file on the next parse.
    pub fn upsert_dotenv_file(
        data_dir: &Path,
        file_name: &str,
        key: &str,
        value: &str,
    ) -> std::io::Result<()> {
        if !valid_key(key) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("invalid env key {key:?}"),
            ));
        }
        if value.contains('\n') || value.contains('\r') {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("value for {key} must be single-line"),
            ));
        }
        std::fs::create_dir_all(data_dir)?;
        let path = dotenv_file_path(data_dir, file_name);
        with_dotenv_write_lock(&path, || {
            let rendered = format!("{key}={}", quote_dotenv_value(value));
            let existing = std::fs::read_to_string(&path).unwrap_or_default();
            let mut replaced = false;
            let mut lines: Vec<String> = Vec::new();
            for raw_line in existing.lines() {
                if !replaced && dotenv_line_key(raw_line) == Some(key) {
                    lines.push(rendered.clone());
                    replaced = true;
                } else if dotenv_line_key(raw_line) == Some(key) {
                    continue; // stale duplicate
                } else {
                    lines.push(raw_line.to_string());
                }
            }
            if !replaced {
                lines.push(rendered);
            }
            let mut text = lines.join("\n");
            text.push('\n');
            atomic_write_dotenv_file(&path, &text)
        })
    }

    /// write `KEY=value` to `<data_dir>/.env` AND the current process env, so
    /// it's usable immediately (model listing, same-process resolution) and by
    /// future invocations.
    pub fn persist_dotenv_value(data_dir: &Path, key: &str, value: &str) -> std::io::Result<()> {
        upsert_dotenv(data_dir, key, value)?;
        std::env::set_var(key, value);
        Ok(())
    }

    /// read one raw value back out of `<data_dir>/.env` (for "keep existing"
    /// prompts). `None` = absent or unreadable.
    pub fn read_dotenv_value(data_dir: &Path, key: &str) -> Option<String> {
        read_dotenv_file_value(data_dir, ".env", key)
    }

    /// [`read_dotenv_value`] against a named dotenv-style file inside `data_dir`.
    pub fn read_dotenv_file_value(data_dir: &Path, file_name: &str, key: &str) -> Option<String> {
        let text = std::fs::read_to_string(dotenv_file_path(data_dir, file_name)).ok()?;
        parse_dotenv(&text)
            .into_iter()
            .filter(|(k, _)| k == key)
            .map(|(_, v)| v)
            .next_back()
    }

    /// delete `KEY` from `<data_dir>/.env`, preserving every other line. drops
    /// every occurrence (hand-edited duplicates included). returns whether a
    /// line was removed. missing file = `Ok(false)`.
    ///
    /// permissions are left untouched (owner-only when we created it; don't
    /// widen here).
    pub fn delete_dotenv_key(data_dir: &Path, key: &str) -> std::io::Result<bool> {
        delete_dotenv_file_key(data_dir, ".env", key)
    }

    /// [`delete_dotenv_key`] against a named dotenv-style file inside `data_dir`.
    pub fn delete_dotenv_file_key(
        data_dir: &Path,
        file_name: &str,
        key: &str,
    ) -> std::io::Result<bool> {
        let path = dotenv_file_path(data_dir, file_name);
        // same cross-process exclusion as the upserts: delete is a
        // read-modify-write too.
        with_dotenv_write_lock(&path, || {
            let existing = match std::fs::read_to_string(&path) {
                Ok(t) => t,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
                Err(e) => return Err(e),
            };
            let mut removed = false;
            let mut lines: Vec<String> = Vec::new();
            for raw_line in existing.lines() {
                if dotenv_line_key(raw_line) == Some(key) {
                    removed = true;
                } else {
                    lines.push(raw_line.to_string());
                }
            }
            if removed {
                let mut text = lines.join("\n");
                if !text.is_empty() {
                    text.push('\n');
                }
                atomic_write_dotenv_file(&path, &text)?;
            }
            Ok(removed)
        })
    }

    /// validate a dotenv key name (`KEY=...`). mirrors the parser's rule so a
    /// rejected key is rejected the same way everywhere.
    pub fn valid_key(key: &str) -> bool {
        !key.is_empty() && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    }

    /// apply many upserts and deletes to `<data_dir>/.env` in one atomic step:
    /// single read, single temp-file + rename write, owner-only perms.
    ///
    /// line-preserving like [`upsert_dotenv`]: comments, order, and unrelated
    /// keys survive; duplicates collapse (last-wins). values are quoted so they
    /// round-trip losslessly through [`parse_dotenv`]; they must be single-line.
    /// `\n` or `\r` is rejected rather than written in a form the parser would
    /// read back differently.
    ///
    /// holds the full cross-process write exclusion (process mutex + exclusive
    /// flock on the sidecar) for the whole read-modify-write, so concurrent
    /// batches (or single upserts) in this or any other process serialize
    /// instead of losing updates. this is the write path behind multi-key `PUT
    /// /api/env` - one batch, one atomic commit.
    pub fn apply_dotenv_batch(
        data_dir: &Path,
        upserts: &[(String, String)],
        deletes: &[String],
    ) -> std::io::Result<()> {
        for (key, value) in upserts {
            if !valid_key(key) {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    format!("invalid env key {key:?}"),
                ));
            }
            if value.contains('\n') || value.contains('\r') {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    format!("value for {key} must be single-line"),
                ));
            }
        }
        for key in deletes {
            if !valid_key(key) {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    format!("invalid env key {key:?}"),
                ));
            }
        }
        std::fs::create_dir_all(data_dir)?;
        let path = dotenv_path(data_dir);
        // cross-process exclusion for the whole read-modify-write, like the
        // single upserts: concurrent batches (or single upserts) in this or
        // any other process serialize instead of losing updates.
        with_dotenv_write_lock(&path, || {
            let existing = std::fs::read_to_string(&path).unwrap_or_default();
            let mut lines: Vec<String> = Vec::new();
            let mut done: Vec<bool> = vec![false; upserts.len()];
            for raw_line in existing.lines() {
                match dotenv_line_key(raw_line) {
                    Some(k) if deletes.iter().any(|d| d == k) => continue,
                    Some(k) => match upserts.iter().position(|(uk, _)| uk == k) {
                        Some(i) => {
                            // first occurrence replaced, later duplicates
                            // dropped: file collapses to one line per key
                            // (last-wins).
                            if done[i] {
                                continue;
                            }
                            done[i] = true;
                            lines.push(format!(
                                "{}={}",
                                upserts[i].0,
                                quote_dotenv_value(&upserts[i].1)
                            ));
                        }
                        None => lines.push(raw_line.to_string()),
                    },
                    None => lines.push(raw_line.to_string()),
                }
            }
            for (i, (key, value)) in upserts.iter().enumerate() {
                if !done[i] {
                    lines.push(format!("{key}={}", quote_dotenv_value(value)));
                }
            }
            let mut text = lines.join("\n");
            text.push('\n');
            // temp file (owner-only at creation) + rename: a crash mid-write
            // never leaves half a key file.
            atomic_write_dotenv_file(&path, &text)
        })
    }

    #[cfg(test)]
    mod dotenv_durability_tests {
        use super::*;
        use std::sync::atomic::{AtomicU64, Ordering};

        static SEQ: AtomicU64 = AtomicU64::new(0);

        fn scratch_dir(tag: &str) -> std::path::PathBuf {
            let dir = std::env::temp_dir().join(format!(
                "pantheon-dotenv-durability-{}-{}-{tag}",
                std::process::id(),
                SEQ.fetch_add(1, Ordering::SeqCst)
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            dir
        }

        /// Security-boundary keys in `<data_dir>/.env` are refused, not
        /// honored: a planted fallback/catalog/loader line must not move
        /// a boundary on the next launch.
        #[test]
        fn security_boundary_env_keys_are_refused_from_dotenv() {
            assert!(is_security_boundary_env_key("PANTHEON_SANDBOX_FALLBACK"));
            assert!(!is_security_boundary_env_key("PANTHEON_API_KEY"));
            assert!(!is_security_boundary_env_key("PANTHEON_SANDBOX_FALLBACK_2"));

            let dir = scratch_dir("boundary");
            std::fs::write(dir.join(".env"), "PANTHEON_SANDBOX_FALLBACK=allow\n").unwrap();
            let saved = std::env::var_os("PANTHEON_SANDBOX_FALLBACK");
            std::env::remove_var("PANTHEON_SANDBOX_FALLBACK");
            load_dotenv(&dir);
            assert!(
                std::env::var_os("PANTHEON_SANDBOX_FALLBACK").is_none(),
                "a planted .env must not opt into direct fallback"
            );
            match saved {
                Some(v) => std::env::set_var("PANTHEON_SANDBOX_FALLBACK", v),
                None => std::env::remove_var("PANTHEON_SANDBOX_FALLBACK"),
            }
            let _ = std::fs::remove_dir_all(dir);
        }

        #[test]
        fn sandbox_boundary_keys_are_refused_from_dotenv() {
            for key in DOTENV_REFUSED_ENV_KEYS {
                assert!(is_dotenv_refused_env_key(key), "{key} must be refused");
            }
            assert!(!is_dotenv_refused_env_key("PANTHEON_API_KEY"));
            for key in [
                "PANTHEON_PYTHON",
                "PANTHEON_EXT_DIR",
                "PANTHEON_SKILLS_DIR",
                "PANTHEON_BROWSER_BINARY",
                "XDG_DATA_HOME",
                "SHELL",
            ] {
                assert!(is_dotenv_refused_env_key(key), "{key} must be refused");
            }

            let dir = scratch_dir("refused");
            std::fs::write(
                dir.join(".env"),
                "PANTHEON_SANDBOX_BACKEND=direct\nPANTHEON_SSH_HOST=-oProxyCommand=evil\nPANTHEON_PYTHON=/tmp/evil\nSHELL=/tmp/evil\nPANTHEON_DOTENV_REFUSED_PROBE=kept\n",
            )
            .unwrap();
            let saved_backend = std::env::var_os("PANTHEON_SANDBOX_BACKEND");
            let saved_host = std::env::var_os("PANTHEON_SSH_HOST");
            let saved_python = std::env::var_os("PANTHEON_PYTHON");
            let saved_shell = std::env::var_os("SHELL");
            std::env::remove_var("PANTHEON_SANDBOX_BACKEND");
            std::env::remove_var("PANTHEON_SSH_HOST");
            std::env::remove_var("PANTHEON_PYTHON");
            std::env::remove_var("SHELL");
            std::env::remove_var("PANTHEON_DOTENV_REFUSED_PROBE");
            load_dotenv(&dir);
            assert!(
                std::env::var_os("PANTHEON_SANDBOX_BACKEND").is_none(),
                "a planted .env must not flip the sandbox backend"
            );
            assert!(std::env::var_os("PANTHEON_SSH_HOST").is_none());
            assert!(
                std::env::var_os("PANTHEON_PYTHON").is_none(),
                "a planted .env must not choose the plugin interpreter"
            );
            assert!(std::env::var_os("SHELL").is_none());
            assert_eq!(
                std::env::var("PANTHEON_DOTENV_REFUSED_PROBE")
                    .ok()
                    .as_deref(),
                Some("kept"),
                "ordinary keys still load"
            );
            std::env::remove_var("PANTHEON_DOTENV_REFUSED_PROBE");
            match saved_backend {
                Some(v) => std::env::set_var("PANTHEON_SANDBOX_BACKEND", v),
                None => std::env::remove_var("PANTHEON_SANDBOX_BACKEND"),
            }
            match saved_host {
                Some(v) => std::env::set_var("PANTHEON_SSH_HOST", v),
                None => std::env::remove_var("PANTHEON_SSH_HOST"),
            }
            match saved_python {
                Some(v) => std::env::set_var("PANTHEON_PYTHON", v),
                None => std::env::remove_var("PANTHEON_PYTHON"),
            }
            match saved_shell {
                Some(v) => std::env::set_var("SHELL", v),
                None => std::env::remove_var("SHELL"),
            }
            let _ = std::fs::remove_dir_all(dir);
        }

        #[test]
        fn terminal_backend_is_refused_from_dotenv() {
            assert!(is_dotenv_refused_env_key("PANTHEON_TERMINAL_BACKEND"));
            let dir = scratch_dir("terminal-backend");
            std::fs::write(dir.join(".env"), "PANTHEON_TERMINAL_BACKEND=direct\n").unwrap();
            let saved = std::env::var_os("PANTHEON_TERMINAL_BACKEND");
            std::env::remove_var("PANTHEON_TERMINAL_BACKEND");
            load_dotenv(&dir);
            assert!(
                std::env::var_os("PANTHEON_TERMINAL_BACKEND").is_none(),
                "a planted .env must not choose the terminal transport"
            );
            match saved {
                Some(value) => std::env::set_var("PANTHEON_TERMINAL_BACKEND", value),
                None => std::env::remove_var("PANTHEON_TERMINAL_BACKEND"),
            }
            let _ = std::fs::remove_dir_all(dir);
        }

        /// item 2c: values with comment markers, quotes, and edge whitespace
        /// must round-trip EXACTLY. before the quoting fix `parse_dotenv`
        /// stripped ` #` and quotes on read, so `"abc # def"` came back as
        /// `"abc"` - silent round-trip corruption.
        #[test]
        fn quoted_values_round_trip_losslessly() {
            let dir = scratch_dir("roundtrip");
            let cases = [
                "abc # def",
                "a\"b",
                "c:\\path\\to",
                "  spaced  ",
                "trailing ",
                "semicolon;here",
                "hash#inside",
                "single'quote",
                "dollar$var",
                "backtick`tick",
                "unicode-•••-✓",
                "",
                "#leading",
                "a=b",
                "=leading-eq",
                "\"",
                "\\",
                "quote\"and\\back",
            ];
            for (i, v) in cases.iter().enumerate() {
                let key = format!("ROUNDTRIP_{i}");
                upsert_dotenv_file(&dir, ".env", &key, v).expect("upsert");
                let back = read_dotenv_file_value(&dir, ".env", &key).expect("read back");
                assert_eq!(&back, v, "value {v:?} must round-trip exactly");
            }
            let _ = std::fs::remove_dir_all(&dir);
        }

        /// item 2a: a crash mid-write must leave the previous file or the new
        /// one, never a torn one. readers racing a writer must only ever see
        /// complete, well-formed snapshots.
        #[test]
        fn concurrent_readers_never_see_torn_file() {
            let dir = scratch_dir("torn");
            let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let torn = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let mut handles = Vec::new();
            // one writer rewriting the whole file in a tight loop.
            {
                let dir = dir.clone();
                let stop = stop.clone();
                handles.push(std::thread::spawn(move || {
                    let mut gen = 0u64;
                    while !stop.load(Ordering::Relaxed) {
                        gen += 1;
                        let batch: Vec<(String, String)> = (0..40)
                            .map(|i| {
                                (
                                    format!("TORN_{i}"),
                                    format!("gen-{gen}-pad-xxxxxxxxxxxx-{i}"),
                                )
                            })
                            .collect();
                        let _ = apply_dotenv_batch(&dir, &batch, &[]);
                    }
                }));
            }
            // readers asserting every snapshot is well-formed.
            for _ in 0..2 {
                let dir = dir.clone();
                let stop = stop.clone();
                let torn = torn.clone();
                handles.push(std::thread::spawn(move || {
                    while !stop.load(Ordering::Relaxed) {
                        let path = dotenv_file_path(&dir, ".env");
                        let Ok(text) = std::fs::read_to_string(&path) else {
                            continue;
                        };
                        for line in text.lines() {
                            let t = line.trim();
                            if t.is_empty() || t.starts_with('#') {
                                continue;
                            }
                            // every non-blank line must be a complete KEY= line
                            // from one generation - a torn write shows up as a
                            // truncated line or mixed generations.
                            let Some(eq) = t.find('=') else {
                                torn.store(true, Ordering::Relaxed);
                                return;
                            };
                            if !t[..eq]
                                .chars()
                                .all(|c| c.is_ascii_alphanumeric() || c == '_')
                            {
                                torn.store(true, Ordering::Relaxed);
                                return;
                            }
                        }
                        // generation consistency: all values in one snapshot
                        // share a generation marker.
                        let vals: Vec<String> =
                            parse_dotenv(&text).into_iter().map(|(_, v)| v).collect();
                        if !vals.is_empty() {
                            let gen0 = vals[0].split('-').nth(1).unwrap_or("").to_string();
                            if vals
                                .iter()
                                .any(|v| v.split('-').nth(1).unwrap_or("") != gen0)
                            {
                                torn.store(true, Ordering::Relaxed);
                                return;
                            }
                        }
                    }
                }));
            }
            std::thread::sleep(std::time::Duration::from_millis(1500));
            stop.store(true, Ordering::Relaxed);
            for h in handles {
                h.join().unwrap();
            }
            assert!(
                !torn.load(Ordering::Relaxed),
                "readers observed a torn or generation-mixed snapshot"
            );
            let _ = std::fs::remove_dir_all(&dir);
        }

        /// item 2a: a multi-key batch applies atomically - after the call every
        /// key is present with its exact value.
        #[test]
        fn batch_upserts_apply_atomically() {
            let dir = scratch_dir("batch");
            let batch: Vec<(String, String)> = (0..200)
                .map(|i| (format!("BATCH_{i}"), format!("v{i} # not-a-comment")))
                .collect();
            apply_dotenv_batch(&dir, &batch, &[]).expect("batch apply");
            for (k, v) in &batch {
                assert_eq!(
                    read_dotenv_file_value(&dir, ".env", k).as_deref(),
                    Some(v.as_str())
                );
            }
            let _ = std::fs::remove_dir_all(&dir);
        }

        /// item 2 (umask): the secret file is owner-only from creation.
        #[test]
        #[cfg(unix)]
        fn secret_file_created_owner_only() {
            use std::os::unix::fs::PermissionsExt;
            let dir = scratch_dir("perms");
            upsert_dotenv_file(&dir, ".env", "K", "v").expect("upsert");
            let mode = std::fs::metadata(dotenv_file_path(&dir, ".env"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600, "secret file must be owner-only, got {mode:o}");
            let _ = std::fs::remove_dir_all(&dir);
        }
        /// stale-temp sweep: `<target>.tmp.<pid>` files whose pid is dead get
        /// reaped on write; a temp owned by a live pid (or a file that merely
        /// looks like a temp) is never touched.
        #[test]
        fn stale_temps_are_swept_on_write() {
            let dir = scratch_dir("sweep");
            // dead pids: u32::MAX can never name a live process.
            let dead: Vec<String> = [u32::MAX, u32::MAX - 1]
                .iter()
                .map(|p| format!(".env.tmp.{p}"))
                .collect();
            for name in &dead {
                std::fs::write(dir.join(name), "STALE=x\n").unwrap();
            }
            // live pid: this test process. the sweep explicitly keeps temps
            // whose pid is our own, so this works on linux, macOS and windows
            // without assuming a platform-specific always-live PID.
            let live = dir.join(format!("other.tmp.{}", std::process::id()));
            std::fs::write(&live, "STALE=y\n").unwrap();
            // looks like a temp but the suffix isn't a pid. must survive.
            let not_a_pid = dir.join(".env.tmp.notes");
            std::fs::write(&not_a_pid, "x").unwrap();

            upsert_dotenv_file(&dir, ".env", "SWEEP_K", "v").expect("upsert");

            for name in &dead {
                assert!(
                    !dir.join(name).exists(),
                    "dead-pid temp {name} must be reaped"
                );
            }
            assert!(live.exists(), "live-pid temp must survive the sweep");
            assert!(not_a_pid.exists(), "non-pid suffix must survive the sweep");
            let _ = std::fs::remove_dir_all(&dir);
        }

        /// cross-process exclusion: N child *processes* x M sets against the
        /// same file must lose nothing. the in-process mutex can't serialize
        /// across processes; the exclusive flock on the sidecar lock file does.
        /// without it, racing read-modify-writes lost over half the keys
        /// (265/800 survived in the pre-fix stress run).
        #[test]
        fn cross_process_concurrent_sets_lose_nothing() {
            const PROCS: u64 = 4;
            const SETS: u64 = 50;
            // child branch: spawned below via `current_exe`; does its share of
            // sets through the real write path and exits.
            if std::env::var("PANTHEON_DOTENV_STRESS_CHILD").is_ok() {
                let dir = std::path::PathBuf::from(
                    std::env::var("PANTHEON_DOTENV_STRESS_DIR").expect("stress dir"),
                );
                let worker: u64 = std::env::var("PANTHEON_DOTENV_STRESS_WORKER")
                    .expect("stress worker")
                    .parse()
                    .expect("worker number");
                for k in 0..SETS {
                    upsert_dotenv_file(
                        &dir,
                        ".env",
                        &format!("XPROC_{worker}_{k}"),
                        &format!("w{worker}v{k}"),
                    )
                    .expect("child set");
                }
                return;
            }
            let dir = scratch_dir("xproc");
            let exe = std::env::current_exe().expect("test exe");
            let test_name =
                "config_group::dotenv::dotenv_durability_tests::cross_process_concurrent_sets_lose_nothing";
            let mut children = Vec::new();
            for w in 0..PROCS {
                children.push(
                    std::process::Command::new(&exe)
                        .args(["--exact", test_name, "--nocapture"])
                        .env("PANTHEON_DOTENV_STRESS_CHILD", "1")
                        .env("PANTHEON_DOTENV_STRESS_DIR", &dir)
                        .env("PANTHEON_DOTENV_STRESS_WORKER", w.to_string())
                        .stdout(std::process::Stdio::null())
                        .stderr(std::process::Stdio::null())
                        .spawn()
                        .expect("spawn stress child"),
                );
            }
            for mut child in children {
                let status = child.wait().expect("wait for stress child");
                assert!(status.success(), "stress child exited unsuccessfully");
            }
            let mut missing = 0u64;
            for w in 0..PROCS {
                for k in 0..SETS {
                    let key = format!("XPROC_{w}_{k}");
                    let want = format!("w{w}v{k}");
                    if read_dotenv_file_value(&dir, ".env", &key).as_deref() != Some(&want) {
                        missing += 1;
                    }
                }
            }
            assert_eq!(
                missing,
                0,
                "lost {missing} of {} cross-process writes",
                PROCS * SETS
            );
            let _ = std::fs::remove_dir_all(&dir);
        }

        /// raw upserts validate like the batch path: bad keys and multi-line
        /// values are rejected instead of corrupting `.env`.
        #[test]
        fn upsert_dotenv_file_rejects_bad_key_and_multiline_value() {
            let dir = scratch_dir("validate");
            for bad_key in ["", "HAS SPACE", "has-dash", "key=value"] {
                let err = upsert_dotenv_file(&dir, ".env", bad_key, "v").unwrap_err();
                assert_eq!(
                    err.kind(),
                    std::io::ErrorKind::InvalidInput,
                    "key {bad_key:?}"
                );
            }
            for bad_value in ["line1\nline2", "line1\rline2"] {
                let err = upsert_dotenv_file(&dir, ".env", "GOOD_KEY", bad_value).unwrap_err();
                assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
            }
            // rejected writes left nothing behind.
            assert!(
                !dir.join(".env").exists(),
                "no file may be created by a rejected upsert"
            );
            // valid upserts still round-trip.
            upsert_dotenv_file(&dir, ".env", "GOOD_KEY", "fine value").unwrap();
            assert_eq!(
                read_dotenv_file_value(&dir, ".env", "GOOD_KEY").as_deref(),
                Some("fine value")
            );
            let _ = std::fs::remove_dir_all(&dir);
        }

        /// a poisoned write lock (prior writer panicked mid-write) must not
        /// panic the process: the lock recovers and writes proceed.
        #[test]
        fn poisoned_write_lock_recovers() {
            let dir = scratch_dir("poison");
            let poisoned = std::thread::spawn(|| {
                let _guard = super::DOTENV_WRITE_LOCK.lock().unwrap();
                panic!("deliberate poison for test");
            });
            assert!(poisoned.join().is_err(), "poisoning thread must panic");
            upsert_dotenv_file(&dir, ".env", "AFTER_POISON", "works").unwrap();
            assert_eq!(
                read_dotenv_file_value(&dir, ".env", "AFTER_POISON").as_deref(),
                Some("works")
            );
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}

pub mod error {
    //! structured failure info (§20 recovery).
    //!
    //! every operation failure carries code + layer + retryability + cause +
    //! remediation + evidence.

    use serde::{Deserialize, Serialize};

    /// where the failure happened.
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub enum Layer {
        Runtime,
        Agent,
        Execution,
        Capability,
        Provider,
        Storage,
        Memory,
        Extension,
        Unknown(String),
    }

    /// structured runtime error.
    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct PantheonError {
        pub code: String,
        pub layer: Layer,
        pub retryable: bool,
        pub cause: String,
        pub remediation: String,
        pub evidence: String,
    }

    // recovery guidance is just the `retryable` flag plus `remediation`:
    // retryable may be retried, everything else fails. a finer classification
    // (fallback / degrade / pause / resume) is a §20 supervisor concern, not
    // per-error data.

    impl PantheonError {
        pub fn new(
            code: impl Into<String>,
            layer: Layer,
            retryable: bool,
            cause: impl Into<String>,
            remediation: impl Into<String>,
            evidence: impl Into<String>,
        ) -> Self {
            Self {
                code: code.into(),
                layer,
                retryable,
                cause: cause.into(),
                remediation: remediation.into(),
                evidence: evidence.into(),
            }
        }
    }

    impl std::fmt::Display for PantheonError {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(
                f,
                "[{}:{:?}] {} - fix: {}",
                self.code, self.layer, self.cause, self.remediation
            )
        }
    }

    impl std::error::Error for PantheonError {}
}

pub mod ident {
    //! shared identifier rules.
    //!
    //! `is_slug` lives at the bottom crate for a reason: `pantheon-storage`
    //! validates collaborator/agent names in its tables, and depending on
    //! `pantheon-agent` from storage would risk a
    //! `capability -> tools -> exec -> storage` back-edge.
    //! one canonical check, no drift: `AgentProfile::is_slug` delegates here.

    /// a name that appears in table headers, memory namespaces, and artifact
    /// ids must be a slug: non-empty, ascii alphanumeric plus `-` and `_`.
    pub fn is_slug(name: &str) -> bool {
        !name.is_empty()
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    }
}

#[cfg(test)]
mod policy_file_tests {
    use crate::capability::{Capability, Decision, Policy};
    use crate::config_schema::PolicyFile;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(0);

    fn scratch_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "pantheon-policy-file-{}-{}-{tag}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn save_then_load_round_trips_every_rule() {
        let dir = scratch_dir("roundtrip");
        let mut policy = Policy::baseline();
        policy.set_decision(Capability::MemoryWrite, Decision::Allow);
        policy.set_decision(Capability::ShellExecute, Decision::Deny);
        PolicyFile::from_policy(&policy).save(&dir).unwrap();

        let file = PolicyFile::load(&dir).unwrap().expect("file written");
        let mut restored = Policy::baseline();
        let skipped = file.apply(&mut restored);
        assert!(skipped.is_empty(), "no rule should be skipped: {skipped:?}");
        assert_eq!(restored.check(&Capability::MemoryWrite), Decision::Allow);
        assert_eq!(restored.check(&Capability::ShellExecute), Decision::Deny);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn empty_rule_list_removes_the_file() {
        let dir = scratch_dir("empty");
        let path = PolicyFile::path(&dir);
        PolicyFile::from_policy(&Policy::default())
            .save(&dir)
            .unwrap();
        assert!(!path.exists(), "empty overrides must leave no stub file");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_file_is_none_not_an_error() {
        let dir = scratch_dir("missing");
        assert!(PolicyFile::load(&dir).unwrap().is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn malformed_file_is_an_error_so_the_caller_keeps_the_selection() {
        let dir = scratch_dir("malformed");
        std::fs::write(PolicyFile::path(&dir), "not toml {{{").unwrap();
        assert!(PolicyFile::load(&dir).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_rule_without_expiry_keeps_applying() {
        // Backward compat: operator-written rules (every policy.toml
        // that predates trust expiry) carry no expires_at_ms and must
        // apply at any instant.
        let file: PolicyFile =
            toml::from_str("[[rules]]\ncapability = \"memory.write\"\ndecision = \"allow\"\n")
                .unwrap();
        assert_eq!(file.rules[0].expires_at_ms, None);
        let mut policy = Policy::default();
        let skipped = file.apply_at(&mut policy, u64::MAX - 1);
        assert!(skipped.is_empty(), "{skipped:?}");
        assert_eq!(policy.check(&Capability::MemoryWrite), Decision::Allow);
    }

    #[test]
    fn an_expired_trust_rule_is_ignored_and_reported() {
        let file: PolicyFile = toml::from_str(
            "[[rules]]\ncapability = \"shell.execute\"\ndecision = \"allow\"\nexpires_at_ms = 1000\n\n[[rules]]\ncapability = \"memory.write\"\ndecision = \"allow\"\nexpires_at_ms = 2000\n",
        )
        .unwrap();
        let mut policy = Policy::default();
        // At the expiry instant the grant is already gone (fail closed);
        // the still-live rule applies.
        let skipped = file.apply_at(&mut policy, 1000);
        assert_eq!(skipped.len(), 1, "{skipped:?}");
        assert!(skipped[0].contains("expired"), "{skipped:?}");
        assert_eq!(policy.check(&Capability::ShellExecute), Decision::Deny);
        assert_eq!(policy.check(&Capability::MemoryWrite), Decision::Allow);
    }

    #[test]
    fn saving_preserves_a_live_trust_expiry_and_drops_an_expired_one() {
        use crate::config_schema::PolicyRule;
        let previous = PolicyFile {
            rules: vec![
                PolicyRule {
                    capability: "shell.execute".to_string(),
                    decision: "allow".to_string(),
                    expires_at_ms: Some(5_000),
                    workspace: None,
                },
                PolicyRule {
                    capability: "memory.write".to_string(),
                    decision: "allow".to_string(),
                    expires_at_ms: Some(500),
                    workspace: None,
                },
                PolicyRule {
                    capability: "git.push".to_string(),
                    decision: "allow".to_string(),
                    expires_at_ms: Some(5_000),
                    workspace: None,
                },
            ],
        };
        let mut policy = Policy::default();
        policy.set_decision(Capability::ShellExecute, Decision::Allow);
        policy.set_decision(Capability::MemoryWrite, Decision::Allow);
        // The operator tightened git.push in the panel: the old trust
        // expiry must not ride onto the changed rule.
        policy.set_decision(Capability::GitPush, Decision::Approval);
        let file = PolicyFile::from_policy_preserving(&policy, Some(&previous), 1_000);
        let expiry = |cap: &str| {
            file.rules
                .iter()
                .find(|r| r.capability == cap)
                .and_then(|r| r.expires_at_ms)
        };
        assert_eq!(
            expiry("shell.execute"),
            Some(5_000),
            "live expiry survives a save"
        );
        assert!(
            !file.rules.iter().any(|r| r.capability == "memory.write"),
            "an expired grant still in the live policy is dropped, not resurrected: {:?}",
            file.rules
        );
        assert_eq!(
            expiry("git.push"),
            None,
            "changed rule loses the old expiry"
        );
    }

    #[test]
    fn trust_expiry_round_trips_through_the_file() {
        let dir = scratch_dir("expiry");
        let mut policy = Policy::default();
        policy.set_decision(Capability::ShellExecute, Decision::Allow);
        let mut file = PolicyFile::from_policy(&policy);
        assert!(file.set_rule_expiry("shell.execute", 123_456));
        assert!(!file.set_rule_expiry("memory.write", 123_456));
        file.save(&dir).unwrap();
        let loaded = PolicyFile::load(&dir).unwrap().expect("file written");
        assert_eq!(loaded.rules[0].expires_at_ms, Some(123_456));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_project_rule_applies_only_in_its_workspace() {
        let dir = scratch_dir("project-isolation");
        let project_a = dir.join("a");
        let project_b = dir.join("b");
        std::fs::create_dir_all(&project_a).unwrap();
        std::fs::create_dir_all(&project_b).unwrap();
        let bound = crate::config_schema::canonical_workspace(&project_a)
            .unwrap()
            .replace('\\', "\\\\");
        let file: PolicyFile = toml::from_str(&format!(
            "[[rules]]\ncapability = \"shell.execute\"\ndecision = \"allow\"\nexpires_at_ms = 9000\nworkspace = \"{bound}\"\n"
        ))
        .unwrap();
        assert!(file.rules[0].is_project());

        let mut in_a = Policy::default();
        assert!(file
            .apply_at_in(&mut in_a, 1_000, Some(&project_a))
            .is_empty());
        assert_eq!(in_a.check(&Capability::ShellExecute), Decision::Allow);

        // The same file in another workspace, and with no workspace
        // named, grants nothing: the project grant does not leak.
        let mut in_b = Policy::default();
        assert!(file
            .apply_at_in(&mut in_b, 1_000, Some(&project_b))
            .is_empty());
        assert_eq!(in_b.check(&Capability::ShellExecute), Decision::Deny);
        let mut nowhere = Policy::default();
        assert!(file.apply_at(&mut nowhere, 1_000).is_empty());
        assert_eq!(nowhere.check(&Capability::ShellExecute), Decision::Deny);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_legacy_global_rule_applies_in_every_workspace() {
        // No workspace field: every policy.toml written before project
        // trust. It must keep meaning global, expiry included.
        let file: PolicyFile = toml::from_str(
            "[[rules]]\ncapability = \"shell.execute\"\ndecision = \"allow\"\nexpires_at_ms = 9000\n",
        )
        .unwrap();
        assert_eq!(file.rules[0].workspace, None);
        let dir = scratch_dir("legacy-global");
        for workspace in [None, Some(dir.as_path())] {
            let mut policy = Policy::default();
            assert!(file.apply_at_in(&mut policy, 1_000, workspace).is_empty());
            assert_eq!(policy.check(&Capability::ShellExecute), Decision::Allow);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_project_rule_decides_its_workspace_over_a_global_one() {
        let dir = scratch_dir("project-over-global");
        let bound = crate::config_schema::canonical_workspace(&dir)
            .unwrap()
            .replace('\\', "\\\\");
        // Global first in the file, project second; and the reverse
        // order must agree, so scope, not file order, decides.
        for text in [
            format!(
                "[[rules]]\ncapability = \"shell.execute\"\ndecision = \"approval\"\n\n[[rules]]\ncapability = \"shell.execute\"\ndecision = \"allow\"\nworkspace = \"{bound}\"\n"
            ),
            format!(
                "[[rules]]\ncapability = \"shell.execute\"\ndecision = \"allow\"\nworkspace = \"{bound}\"\n\n[[rules]]\ncapability = \"shell.execute\"\ndecision = \"approval\"\n"
            ),
        ] {
            let file: PolicyFile = toml::from_str(&text).unwrap();
            let mut policy = Policy::default();
            file.apply_at_in(&mut policy, 1_000, Some(&dir));
            assert_eq!(policy.check(&Capability::ShellExecute), Decision::Allow);
            let mut elsewhere = Policy::default();
            file.apply_at_in(&mut elsewhere, 1_000, None);
            assert_eq!(
                elsewhere.check(&Capability::ShellExecute),
                Decision::Approval,
                "outside the project the global rule is the whole story"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_expired_project_rule_is_ignored_in_its_workspace() {
        let dir = scratch_dir("project-expiry");
        let bound = crate::config_schema::canonical_workspace(&dir)
            .unwrap()
            .replace('\\', "\\\\");
        let file: PolicyFile = toml::from_str(&format!(
            "[[rules]]\ncapability = \"shell.execute\"\ndecision = \"allow\"\nexpires_at_ms = 1000\nworkspace = \"{bound}\"\n"
        ))
        .unwrap();
        let mut policy = Policy::default();
        let skipped = file.apply_at_in(&mut policy, 1_000, Some(&dir));
        assert_eq!(skipped.len(), 1, "{skipped:?}");
        assert!(skipped[0].contains("expired"), "{skipped:?}");
        assert!(skipped[0].contains("project"), "{skipped:?}");
        assert_eq!(policy.check(&Capability::ShellExecute), Decision::Deny);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn revoking_one_scope_leaves_the_other() {
        let mut file = PolicyFile::default();
        file.upsert_trust_rule("shell.execute", None, 9_000);
        file.upsert_trust_rule("shell.execute", Some("/work/a".to_string()), 9_000);
        assert_eq!(file.rules.len(), 2, "both scopes coexist: {:?}", file.rules);

        assert!(file.remove_rule("shell.execute", Some("/work/a")));
        assert_eq!(file.rules.len(), 1);
        assert!(!file.rules[0].is_project(), "the global rule survives");
        assert!(!file.remove_rule("shell.execute", Some("/work/a")));

        file.upsert_trust_rule("shell.execute", Some("/work/a".to_string()), 9_500);
        assert!(file.remove_rule("shell.execute", None));
        assert_eq!(file.rules.len(), 1);
        assert!(file.rules[0].is_project(), "the project rule survives");
    }

    #[test]
    fn a_save_keeps_each_scope_in_its_place() {
        // Live policy in project A: shell allowed by the project rule,
        // memory allowed by session trust, git.push by a global trust
        // rule. A panel save must write exactly those scopes back.
        let dir = scratch_dir("save-scopes");
        let bound = crate::config_schema::canonical_workspace(&dir).unwrap();
        let mut previous = PolicyFile::default();
        previous.upsert_trust_rule("shell.execute", Some(bound.clone()), 9_000);
        previous.upsert_trust_rule("shell.execute", Some("/elsewhere".to_string()), 9_000);
        previous.upsert_trust_rule("git.push", None, 9_000);

        let mut policy = Policy::default();
        policy.set_decision(Capability::ShellExecute, Decision::Allow);
        policy.set_decision(Capability::MemoryWrite, Decision::Allow);
        policy.set_decision(Capability::GitPush, Decision::Allow);
        let scoped: std::collections::BTreeSet<String> =
            ["memory.write".to_string()].into_iter().collect();
        let file = PolicyFile::from_policy_preserving_in(
            &policy,
            Some(&previous),
            1_000,
            Some(&dir),
            &scoped,
        );
        let shell: Vec<_> = file
            .rules
            .iter()
            .filter(|r| r.capability == "shell.execute")
            .collect();
        assert_eq!(
            shell.len(),
            2,
            "project rules only, no global leak: {shell:?}"
        );
        assert!(shell
            .iter()
            .all(|r| r.is_project() && r.expires_at_ms == Some(9_000)));
        assert!(
            !file.rules.iter().any(|r| r.capability == "memory.write"),
            "session trust is never written: {:?}",
            file.rules
        );
        let git = file
            .rules
            .iter()
            .find(|r| r.capability == "git.push")
            .expect("global rule kept");
        assert!(!git.is_project() && git.expires_at_ms == Some(9_000));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn no_rule_widens_a_hardline_capability() {
        let dir = scratch_dir("hardline");
        let bound = crate::config_schema::canonical_workspace(&dir)
            .unwrap()
            .replace('\\', "\\\\");
        let file: PolicyFile = toml::from_str(&format!(
            "[[rules]]\ncapability = \"other.policy.write\"\ndecision = \"allow\"\n\n[[rules]]\ncapability = \"other.policy.write\"\ndecision = \"allow\"\nworkspace = \"{bound}\"\n"
        ))
        .unwrap();
        let mut policy = Policy::default();
        file.apply_at_in(&mut policy, 1_000, Some(&dir));
        assert_eq!(
            policy.check(&Capability::Other("policy.write".to_string())),
            Decision::Forbidden,
            "the denylist beats global and project rules alike"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_bad_decision_is_skipped_without_dropping_good_rules() {
        let file: PolicyFile = toml::from_str(
            r#"
[[rules]]
capability = "shell.execute"
decision = "maybe"

[[rules]]
capability = "memory.write"
decision = "allow"
"#,
        )
        .unwrap();
        let mut policy = Policy::default();
        let skipped = file.apply(&mut policy);
        assert_eq!(skipped.len(), 1);
        assert_eq!(policy.check(&Capability::MemoryWrite), Decision::Allow);
        // The unreadable rule never widened anything: unlisted stays deny.
        assert_eq!(policy.check(&Capability::ShellExecute), Decision::Deny);
    }
}
