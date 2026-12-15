//! The defaults registry: one place that says, for every critical
//! tunable, what its built-in value is and where an override may come
//! from. This is how a *default* (a value the operator can change, with
//! provenance) is told apart from a *hardcoded* value (a literal buried
//! at a call site, invisible and unchangeable).
//!
//! Precedence, highest first, everywhere a registered value resolves:
//!
//! 1. **CLI** flag (where the spec names one)
//! 2. **env** var (where the spec names one)
//! 3. **config** (`config.toml`, at the spec's dotted path)
//! 4. **built-in** (the spec's `built_in`)
//!
//! This module does not replace config loading: `Config::load` still
//! parses `config.toml` into typed sections, and serde defaults still
//! fill absent keys. The registry sits beside it so provenance can be
//! answered honestly. Config presence is read from the raw TOML text,
//! not the typed struct: a serde-filled default must report
//! `built-in`, never masquerade as `config`.
//!
//! Consumers of a registered value should take their fallback from
//! [`built_in`] / [`built_in_u64`] instead of repeating the literal, so
//! the registry and the behavior cannot drift. `pantheon doctor`
//! (`config.defaults`) prints every registered value with its source.
//! `scripts/check-defaults.py` flags new magic literals in the critical
//! paths this registry covers.

use std::collections::HashMap;

/// Where a resolved value came from, highest precedence first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Cli,
    Env,
    Config,
    BuiltIn,
}

impl Source {
    pub fn as_str(&self) -> &'static str {
        match self {
            Source::Cli => "cli",
            Source::Env => "env",
            Source::Config => "config",
            Source::BuiltIn => "built-in",
        }
    }
}

/// One registered default.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DefaultSpec {
    /// Registry key, also the dotted config path (`server.port`).
    pub key: &'static str,
    /// Env var that overrides config, if any.
    pub env: Option<&'static str>,
    /// CLI flag that overrides env, if any.
    pub cli: Option<&'static str>,
    /// The built-in value, in its config-file spelling.
    pub built_in: &'static str,
    /// One line: what this bounds.
    pub description: &'static str,
}

/// A spec resolved against CLI / env / config, with provenance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved {
    pub spec: &'static DefaultSpec,
    pub value: String,
    pub source: Source,
}

impl Resolved {
    /// `key = value (source)` — the doctor line.
    pub fn line(&self) -> String {
        format!(
            "{} = {} ({})",
            self.spec.key,
            self.value,
            self.source.as_str()
        )
    }
}

const fn spec(
    key: &'static str,
    env: Option<&'static str>,
    cli: Option<&'static str>,
    built_in: &'static str,
    description: &'static str,
) -> DefaultSpec {
    DefaultSpec {
        key,
        env,
        cli,
        built_in,
        description,
    }
}

/// Every registered default. Critical paths first: serve bind, turn
/// capacity, swarm caps, delegation budget, safety caps (`[limits]`),
/// retention and loop caps. Add a row here when a new tunable lands;
/// a tunable with no row is a hardcoded value by definition.
pub const REGISTRY: &[DefaultSpec] = &[
    spec(
        "server.port",
        Some("PANTHEON_SERVE_PORT"),
        Some("--port"),
        "18789",
        "dashboard + AG-UI listener port",
    ),
    spec(
        "server.host",
        None,
        Some("--host"),
        "127.0.0.1",
        "dashboard + AG-UI bind address",
    ),
    spec(
        "runtime.max_concurrent_turns",
        Some("PANTHEON_MAX_CONCURRENT_TURNS"),
        None,
        "4",
        "live top-level turns before queueing",
    ),
    spec(
        "runtime.turn_queue_wait_secs",
        Some("PANTHEON_TURN_QUEUE_WAIT_SECS"),
        None,
        "120",
        "seconds a queued turn waits for a slot",
    ),
    spec(
        "swarm.max_subagents",
        None,
        None,
        "4",
        "per-agent spawn cap for delegate_async",
    ),
    spec(
        "swarm.max_depth",
        None,
        None,
        "2",
        "max delegation depth (primary = 0)",
    ),
    spec(
        "swarm.max_concurrent",
        None,
        None,
        "4",
        "max live sub-agents swarm-wide",
    ),
    spec(
        "swarm.allow_child_spawn",
        None,
        None,
        "true",
        "children may delegate further",
    ),
    spec(
        "budget.max_delegations",
        None,
        None,
        "8",
        "max total delegate calls per run tree",
    ),
    spec(
        "limits.voice_audio_bytes",
        Some("PANTHEON_LIMIT_VOICE_AUDIO_BYTES"),
        None,
        "26214400",
        "decoded voice audio bytes per request",
    ),
    spec(
        "limits.voice_text_chars",
        Some("PANTHEON_LIMIT_VOICE_TEXT_CHARS"),
        None,
        "64000",
        "speak text chars per request",
    ),
    spec(
        "limits.image_bytes",
        Some("PANTHEON_LIMIT_IMAGE_BYTES"),
        None,
        "26214400",
        "image bytes per attachment",
    ),
    spec(
        "limits.images_per_message",
        Some("PANTHEON_LIMIT_IMAGES_PER_MESSAGE"),
        None,
        "10",
        "images per message",
    ),
    spec(
        "limits.videos_per_message",
        Some("PANTHEON_LIMIT_VIDEOS_PER_MESSAGE"),
        None,
        "5",
        "videos per message",
    ),
    spec(
        "limits.video_frames",
        Some("PANTHEON_LIMIT_VIDEO_FRAMES"),
        None,
        "16",
        "video frames sampled per video",
    ),
    spec(
        "limits.search_synthesis_chars",
        Some("PANTHEON_LIMIT_SEARCH_SYNTHESIS_CHARS"),
        None,
        "4000",
        "search synthesis brief cap chars",
    ),
    spec(
        "limits.mcp_synthesis_chars",
        Some("PANTHEON_LIMIT_MCP_SYNTHESIS_CHARS"),
        None,
        "3000",
        "MCP synthesis note cap chars",
    ),
    spec(
        "limits.vision_chars",
        Some("PANTHEON_LIMIT_VISION_CHARS"),
        None,
        "4000",
        "vision description cap chars",
    ),
    spec(
        "limits.video_chars",
        Some("PANTHEON_LIMIT_VIDEO_CHARS"),
        None,
        "6000",
        "video summary cap chars",
    ),
    spec(
        "limits.planner_steps",
        Some("PANTHEON_LIMIT_PLANNER_STEPS"),
        None,
        "20",
        "planner max steps",
    ),
    spec(
        "retention.keep_days",
        None,
        None,
        "90",
        "event-ledger retention days (0 = keep forever)",
    ),
    spec(
        "loops.max_ticks",
        None,
        None,
        "100",
        "max runs for one /loop before it stops",
    ),
];

/// The spec for `key`, if registered.
pub fn spec_for(key: &str) -> Option<&'static DefaultSpec> {
    REGISTRY.iter().find(|s| s.key == key)
}

/// The built-in value for `key`. Panics on an unregistered key: asking
/// the registry for a value it does not own is a programming error, and
/// a silent fallback would reintroduce the hardcoded literal.
pub fn built_in(key: &str) -> &'static str {
    spec_for(key)
        .unwrap_or_else(|| panic!("defaults registry has no entry for {key:?}"))
        .built_in
}

/// [`built_in`] parsed as `u64`, for numeric consumers.
pub fn built_in_u64(key: &str) -> u64 {
    built_in(key)
        .parse()
        .unwrap_or_else(|_| panic!("defaults registry entry {key:?} is not a u64"))
}

/// Resolve one spec. `config_text` is the raw `config.toml` (presence
/// and value come from the file itself, never from serde defaults);
/// `env` looks up a variable; `cli` maps registry keys to flag values
/// the caller already parsed. Blank env/CLI values count as absent,
/// matching the existing serve/capacity behavior.
pub fn resolve(
    spec: &'static DefaultSpec,
    config_text: Option<&str>,
    env: &dyn Fn(&str) -> Option<String>,
    cli: &HashMap<String, String>,
) -> Resolved {
    if let Some(v) = cli
        .get(spec.key)
        .map(|v| v.trim())
        .filter(|v| !v.is_empty())
    {
        return Resolved {
            spec,
            value: v.to_string(),
            source: Source::Cli,
        };
    }
    if let Some(name) = spec.env {
        if let Some(v) = env(name).filter(|v| !v.trim().is_empty()) {
            return Resolved {
                spec,
                value: v.trim().to_string(),
                source: Source::Env,
            };
        }
    }
    if let Some(v) = config_text.and_then(|text| config_value(text, spec.key)) {
        return Resolved {
            spec,
            value: v,
            source: Source::Config,
        };
    }
    Resolved {
        spec,
        value: spec.built_in.to_string(),
        source: Source::BuiltIn,
    }
}

/// Resolve the whole registry, in registry order.
pub fn resolve_all(
    config_text: Option<&str>,
    env: &dyn Fn(&str) -> Option<String>,
    cli: &HashMap<String, String>,
) -> Vec<Resolved> {
    REGISTRY
        .iter()
        .map(|s| resolve(s, config_text, env, cli))
        .collect()
}

/// The value at dotted `key` in raw TOML text, in config spelling.
/// `None` when the key is absent or the text does not parse (the
/// config-file check reports parse errors; provenance just falls
/// through to built-in).
fn config_value(text: &str, key: &str) -> Option<String> {
    let root: toml::Value = toml::from_str(text).ok()?;
    let mut cur = &root;
    for part in key.split('.') {
        cur = cur.as_table()?.get(part)?;
    }
    Some(match cur {
        toml::Value::String(s) => s.clone(),
        toml::Value::Integer(n) => n.to_string(),
        toml::Value::Float(f) => f.to_string(),
        toml::Value::Boolean(b) => b.to_string(),
        other => other.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn no_env(_: &str) -> Option<String> {
        None
    }

    #[test]
    fn precedence_is_cli_over_env_over_config_over_built_in() {
        let spec = spec_for("server.port").expect("registered");
        let config = "[server]\nport = 9000\n";
        let env = |name: &str| (name == "PANTHEON_SERVE_PORT").then(|| "9100".to_string());
        let mut cli = HashMap::new();

        let r = resolve(spec, None, &no_env, &cli);
        assert_eq!((r.value.as_str(), r.source), ("18789", Source::BuiltIn));

        let r = resolve(spec, Some(config), &no_env, &cli);
        assert_eq!((r.value.as_str(), r.source), ("9000", Source::Config));

        let r = resolve(spec, Some(config), &env, &cli);
        assert_eq!((r.value.as_str(), r.source), ("9100", Source::Env));

        cli.insert("server.port".to_string(), "9200".to_string());
        let r = resolve(spec, Some(config), &env, &cli);
        assert_eq!((r.value.as_str(), r.source), ("9200", Source::Cli));
        assert_eq!(r.line(), "server.port = 9200 (cli)");
    }

    #[test]
    fn serde_filled_defaults_report_built_in_not_config() {
        // Section present, key absent: the typed struct would carry the
        // serde default, but provenance must still say built-in.
        let spec = spec_for("runtime.turn_queue_wait_secs").expect("registered");
        let r = resolve(
            spec,
            Some("[runtime]\nmax_concurrent_turns = 2\n"),
            &no_env,
            &HashMap::new(),
        );
        assert_eq!((r.value.as_str(), r.source), ("120", Source::BuiltIn));
        let r = resolve(
            spec,
            Some("[runtime]\nturn_queue_wait_secs = 30\n"),
            &no_env,
            &HashMap::new(),
        );
        assert_eq!((r.value.as_str(), r.source), ("30", Source::Config));
    }

    #[test]
    fn blank_env_and_cli_count_as_absent() {
        let spec = spec_for("server.port").expect("registered");
        let env = |_: &str| Some("  ".to_string());
        let cli = HashMap::from([("server.port".to_string(), "".to_string())]);
        let r = resolve(spec, Some("[server]\nport = 9000\n"), &env, &cli);
        assert_eq!((r.value.as_str(), r.source), ("9000", Source::Config));
    }

    #[test]
    fn registry_keys_are_unique_and_built_ins_match_named_constants() {
        let mut keys: Vec<&str> = REGISTRY.iter().map(|s| s.key).collect();
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(keys.len(), REGISTRY.len(), "duplicate registry key");
        // The registry and the pre-existing named constants must agree,
        // or one of them is lying about the default.
        assert_eq!(
            built_in_u64("server.port"),
            crate::config::DEFAULT_SERVE_PORT as u64
        );
        assert_eq!(built_in("server.host"), crate::config::DEFAULT_SERVE_HOST);
        assert_eq!(
            built_in_u64("budget.max_delegations"),
            crate::config::DEFAULT_MAX_DELEGATIONS as u64
        );
        assert_eq!(
            built_in_u64("retention.keep_days"),
            crate::config::DEFAULT_RETENTION_DAYS as u64
        );
        assert_eq!(
            built_in_u64("loops.max_ticks"),
            crate::config::DEFAULT_LOOPS_MAX_TICKS
        );
        assert_eq!(
            built_in_u64("limits.image_bytes"),
            crate::message::MAX_IMAGE_BYTES as u64
        );
        assert_eq!(
            built_in_u64("limits.images_per_message"),
            crate::message::MAX_IMAGES_PER_MESSAGE as u64
        );
        assert_eq!(
            built_in_u64("limits.videos_per_message"),
            crate::message::MAX_VIDEOS_PER_MESSAGE as u64
        );
    }

    #[test]
    fn resolve_all_covers_every_registered_default() {
        let all = resolve_all(None, &no_env, &HashMap::new());
        assert_eq!(all.len(), REGISTRY.len());
        assert!(all.iter().all(|r| r.source == Source::BuiltIn));
        assert!(all
            .iter()
            .any(|r| r.line() == "limits.images_per_message = 10 (built-in)"));
    }
}
