//! Plugin discovery and install for Pantheon's tool plugins.
//!
//! Pantheon discovers plugins from two sources, in this precedence:
//!
//!   1. User:    $PANTHEON_DATA_DIR/plugins/<name>/
//!   2. Project: ./.pantheon/plugins/<name>/   (opt-in via config)
//!
//! Each plugin directory must contain a `manifest.yaml`. Hermes marketplace
//! plugins are a third source - pulled from a catalog JSON - but the catalog
//! adapter lives in the CLI layer; this crate only knows about directory-based
//! plugins and the manifest schema.
//!
//! Discovery only enumerates. Nothing is imported or executed until the
//! plugin is enabled in a session. When enabled, the plugin surface runs as a
//! subprocess that speaks a narrow JSON protocol. Every tool the plugin
//! declares is registered with a capability string from the manifest, so the
//! agent loop's capability gate sees plugin tools exactly like builtins.
//!
//! Security model:
//! - Manifests are parsed before any code runs.
//! - Required env vars are declared upfront; only declared variables that the
//!   operator also allowlists cross the scrubbed child environment.
//! - Direct plugins run with the user's operating-system privileges. Resource
//!   limits and environment scrubbing are not filesystem or network isolation.
//! - Each tool carries its capability requirement; the loop denies calls that
//!   exceed the session's policy.
use pantheon_api::capability::{Capability, Decision, Policy};
use pantheon_api::error::{Layer, PantheonError};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Report a plugin discovery/seed problem without corrupting a full-screen
/// TUI: the agent log when a sink is installed, stderr for plain CLI runs.
/// A raw `eprintln!` from inside the TUI paints over the composer and leaves
/// a stale status row behind.
macro_rules! warn_plugin {
    ($($arg:tt)*) => {{
        let msg = format!($($arg)*);
        if pantheon_api::logging::installed() {
            pantheon_api::logging::warn("plugins", msg);
        } else {
            use std::io::Write as _;
            let _ = writeln!(std::io::stderr(), "{msg}");
        }
    }};
}

/// The same report, once per process per key.
///
/// Discovery runs on every session start, tab switch and `plugins list`, so
/// one unchanged broken directory would otherwise report itself forever. The
/// key names the problem, so a second, different problem still reports.
macro_rules! warn_plugin_once {
    ($key:expr, $($arg:tt)*) => {{
        if pantheon_api::logging::first_report($key) {
            warn_plugin!($($arg)*);
        }
    }};
}

fn merr(code: &str, cause: String) -> PantheonError {
    PantheonError::new(
        code,
        Layer::Execution,
        false,
        cause,
        "check the plugin manifest",
        "",
    )
}

/// Where a plugin lives on disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PluginLocation {
    User,
    Project,
}

/// Resource limits for a tool plugin. This is not an isolation declaration:
/// Direct plugins run with the user's privileges, and network access is
/// authorized through tool capabilities rather than a process profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginExecution {
    /// `standard` preserves the old high limits; `constrained` preserves the
    /// old very_high limits. Defaults to `standard`.
    #[serde(default = "default_resource_class")]
    pub resource_class: String,
}

impl Default for PluginExecution {
    fn default() -> Self {
        Self {
            resource_class: default_resource_class(),
        }
    }
}

fn default_resource_class() -> String {
    "standard".to_string()
}

/// A plugin manifest. Describes the plugin, its tools, and what it needs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "PluginManifestWire")]
pub struct PluginManifest {
    /// Plugin name (also the directory / registry key). Required.
    pub name: String,
    /// Short human description.
    #[serde(default)]
    pub description: String,
    /// Version string. Recommended.
    #[serde(default)]
    pub version: String,
    /// Git commit pin (for catalog installs). Optional.
    #[serde(default)]
    pub sha: Option<String>,
    /// Where the plugin came from: `catalog` for catalog installs,
    /// `github:<owner>/<repo>` for GitHub installs. Absent for
    /// hand-dropped plugins and older installs; `plugins update` uses
    /// it to pick the right updater, it is never a trust signal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// Maintainer name. Optional.
    #[serde(default)]
    pub maintainer: String,
    /// What the plugin needs to run.
    #[serde(default)]
    pub capabilities: Vec<ToolCapability>,
    /// Environment variables the plugin reads at startup. The runtime passes
    /// a host value only when the manifest declares it and the operator also
    /// allowlists it; all other ambient variables remain scrubbed.
    #[serde(default)]
    pub env_vars: Vec<EnvVarDecl>,
    /// Executable to run (relative to the plugin dir, or a shell command).
    /// If absent, defaults to `run.sh`.
    #[serde(default = "default_runner")]
    pub runner: String,
    /// Whether the plugin is enabled by default after install.
    #[serde(default)]
    pub enabled: bool,
    /// Native plugin: the tools are implemented in-process by Pantheon
    /// itself, not by a subprocess runner. The runtime never spawns this
    /// plugin; the manifest is only the registry entry, the toggle, and
    /// the tool list. False for every plugin with a runner.
    #[serde(default)]
    pub native: bool,
    /// Resource-limit declaration. Defaults to the standard class. These
    /// limits do not isolate the plugin from the user's files or network.
    #[serde(default)]
    pub execution: PluginExecution,
    /// Optional provider registration. When present, this plugin registers
    /// a model provider without recompiling Pantheon. OpenAI compatible
    /// endpoints only in Phase 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<ProviderRegistration>,
}

/// Deserialization mirror for [`PluginManifest`]. The explicit legacy field
/// rejects `sandbox:` even when callers invoke Serde directly instead of
/// [`parse_manifest`]. Other unknown fields retain their historical behavior.
#[derive(Deserialize)]
struct PluginManifestWire {
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    version: String,
    #[serde(default)]
    sha: Option<String>,
    #[serde(default)]
    source: Option<String>,
    #[serde(default)]
    maintainer: String,
    #[serde(default)]
    capabilities: Vec<ToolCapability>,
    #[serde(default)]
    env_vars: Vec<EnvVarDecl>,
    #[serde(default = "default_runner")]
    runner: String,
    #[serde(default)]
    enabled: bool,
    #[serde(default)]
    native: bool,
    #[serde(default)]
    execution: PluginExecution,
    #[serde(default)]
    provider: Option<ProviderRegistration>,
    #[serde(
        default,
        rename = "sandbox",
        deserialize_with = "reject_legacy_sandbox"
    )]
    _legacy_sandbox: (),
}

impl From<PluginManifestWire> for PluginManifest {
    fn from(wire: PluginManifestWire) -> Self {
        Self {
            name: wire.name,
            description: wire.description,
            version: wire.version,
            sha: wire.sha,
            source: wire.source,
            maintainer: wire.maintainer,
            capabilities: wire.capabilities,
            env_vars: wire.env_vars,
            runner: wire.runner,
            enabled: wire.enabled,
            native: wire.native,
            execution: wire.execution,
            provider: wire.provider,
        }
    }
}

fn reject_legacy_sandbox<'de, D>(_deserializer: D) -> Result<(), D::Error>
where
    D: serde::Deserializer<'de>,
{
    Err(serde::de::Error::custom(
        "PLUGIN_MANIFEST_SANDBOX_REMOVED: top-level `sandbox` was removed; use `execution.resource_class: standard` or `constrained` (resource limits are not isolation)",
    ))
}

/// Provider registration declared in a plugin manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderRegistration {
    pub id: String,
    #[serde(default)]
    pub label: String,
    pub base_url: String,
    #[serde(default = "default_api_mode")]
    pub api_mode: String,
    #[serde(default)]
    pub key_env: String,
    #[serde(default)]
    pub models: Vec<ProviderModel>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderModel {
    pub model: String,
    #[serde(default)]
    pub context_limit: Option<u32>,
}

fn default_api_mode() -> String {
    "openai".to_string()
}

fn default_runner() -> String {
    "run.sh".into()
}

/// Parse a tool-plugin `manifest.yaml`, rejecting top-level `key` and legacy
/// `sandbox` fields fail-closed. Serde would otherwise silently ignore the
/// unknown `key` field, leaving a credential sitting in a manifest that can
/// be shared - while nothing ever reads it, so the operator would
/// believe the plugin is authenticated when it is not, and the secret
/// would leak with the manifest. A plugin that needs a credential
/// declares it in `env_vars` and reads it from its own environment at
/// startup; credentials Pantheon itself must inject go through the
/// secrets broker, never through a manifest file.
pub fn parse_manifest(text: &str) -> Result<PluginManifest, PantheonError> {
    if let Ok(serde_yaml::Value::Mapping(map)) = serde_yaml::from_str::<serde_yaml::Value>(text) {
        if map.contains_key(serde_yaml::Value::String("key".to_string())) {
            return Err(merr(
                "PLUGIN_MANIFEST_KEY",
                "manifest sets a `key`: API keys must never live in plugin manifests, which can be shared; declare the credential in `env_vars` and provide it through the secrets broker instead".to_string(),
            ));
        }
        if map.contains_key(serde_yaml::Value::String("sandbox".to_string())) {
            return Err(merr(
                "PLUGIN_MANIFEST_SANDBOX_REMOVED",
                "top-level `sandbox` was removed; use `execution.resource_class: standard` or `constrained`. Resource limits are not isolation; Direct plugins run with user privileges and network access belongs in capabilities".to_string(),
            ));
        }
    }
    let manifest: PluginManifest =
        serde_yaml::from_str(text).map_err(|e| merr("PLUGIN_MANIFEST_PARSE", e.to_string()))?;
    if manifest.execution.resource_class != "standard"
        && manifest.execution.resource_class != "constrained"
    {
        return Err(merr(
            "PLUGIN_MANIFEST_EXECUTION",
            format!(
                "execution resource_class '{}' is not supported; use standard or constrained",
                manifest.execution.resource_class
            ),
        ));
    }
    check_forbidden_capabilities(&manifest)?;
    Ok(manifest)
}

/// Reject a manifest that claims a capability Pantheon can never grant.
/// The hardline list lives in [`Policy::is_forbidden`]: config, policy,
/// approval, ledger, prompt and audit writes, raw secrets, credential
/// export, and self-modification. A plugin that needs one of those to
/// work cannot run under any policy, so the manifest is refused at parse
/// time instead of surfacing as a tool that can never be called.
fn check_forbidden_capabilities(manifest: &PluginManifest) -> Result<(), PantheonError> {
    for cap in &manifest.capabilities {
        if Policy::is_forbidden(&cap.capability) {
            return Err(merr(
                "PLUGIN_MANIFEST_FORBIDDEN_CAPABILITY",
                format!(
                    "capability '{}' is forbidden and can never be granted; remove it from the manifest",
                    cap.capability.token()
                ),
            ));
        }
    }
    Ok(())
}

/// A tool the plugin exposes, plus the capability gate it needs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCapability {
    pub name: String,
    /// Capability a session must grant for this tool to be callable.
    pub capability: Capability,
    /// JSON schema for the tool's arguments (OpenAI function format).
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub parameters: serde_json::Value,
}

/// An environment variable the plugin declares it needs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvVarDecl {
    pub name: String,
    /// Whether the plugin can run without this var set (e.g. optional feature).
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub description: String,
}

/// Discovered plugin with its location and manifest.
#[derive(Debug, Clone)]
pub struct DiscoveredPlugin {
    pub manifest: PluginManifest,
    pub location: PluginLocation,
    pub root: PathBuf,
}

/// Scan for plugins in user and project directories.
///
/// Best-effort bundled seeding runs first: the embedded bundled-plugin
/// registry is materialized into `<data_dir>/plugins/bundled/` (tool
/// plugins) and `<data_dir>/extensions/bundled/` (hook plugins) so a
/// fresh install sees its shipped plugins. A seed failure is reported
/// and ignored - discovery must never break.
pub fn discover_plugins(data_dir: &Path, project_root: &Path) -> Vec<DiscoveredPlugin> {
    if let Err(e) = seed_bundled_plugins(data_dir) {
        warn_plugin_once!(
            "bundled-seed",
            "bundled plugins: seed failed, continuing with what is on disk: {e}"
        );
    }
    let mut out = Vec::new();
    let user_plugins = data_dir.join("plugins");
    scan_dir(&user_plugins, PluginLocation::User, &mut out);
    // Bundled (first-party) plugins live one level down; `scan_dir` only
    // looks one level deep, so the `bundled/` subdir is scanned
    // explicitly. `is_bundled` recognizes them by path shape.
    scan_dir(
        &user_plugins.join("bundled"),
        PluginLocation::User,
        &mut out,
    );
    let project_plugins = project_root.join(".pantheon").join("plugins");
    scan_dir(&project_plugins, PluginLocation::Project, &mut out);
    // Sort for deterministic ordering.
    out.sort_by(|a, b| a.manifest.name.cmp(&b.manifest.name));
    // Same-name collisions fail loudly rather than shadow: the runtime spawns by name
    // and the TUI lists by name, so a silently dropped second plugin diverges the two
    // views. Keep the first by (name, root) order and report every dropped duplicate
    // to stderr.
    let mut deduped: Vec<DiscoveredPlugin> = Vec::with_capacity(out.len());
    for p in out {
        if let Some(first) = deduped.iter().find(|q| q.manifest.name == p.manifest.name) {
            warn_plugin_once!(
                &format!("collision:{}", p.manifest.name),
                "plugin name collision: '{}' at {} is ignored; '{}' at {} wins (rename one of them)",
                p.manifest.name,
                p.root.display(),
                first.manifest.name,
                first.root.display()
            );
            continue;
        }
        deduped.push(p);
    }
    deduped
}

fn scan_dir(dir: &Path, loc: PluginLocation, out: &mut Vec<DiscoveredPlugin>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        // Defense in depth: dot-directories (`.quarantine`, `.staging`)
        // are never plugin roots, even though neither contains a
        // manifest.yaml directly today.
        if entry
            .file_name()
            .to_str()
            .map(|n| n.starts_with('.'))
            .unwrap_or(true)
        {
            continue;
        }
        if let Some(p) = load_plugin(&path, loc) {
            out.push(p);
        }
    }
}

/// Load one plugin from a directory. Returns None (and logs to stderr) if
/// the manifest is missing or invalid. A broken plugin never aborts discovery.
pub fn load_plugin(path: &Path, loc: PluginLocation) -> Option<DiscoveredPlugin> {
    let manifest_path = path.join("manifest.yaml");
    match std::fs::read_to_string(&manifest_path) {
        Ok(s) => match parse_manifest(&s) {
            Ok(manifest) => Some(DiscoveredPlugin {
                manifest,
                location: loc,
                root: path.to_path_buf(),
            }),
            Err(e) => {
                warn_plugin_once!(
                    &format!("manifest-parse:{}", path.display()),
                    "plugin {}: manifest parse error: {e}",
                    path.display()
                );
                None
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            // npm-style package: package.json with a `pantheon` block.
            // A layout adapter: the package still speaks the same JSON subprocess
            // protocol, and the wrapper makes `node <entry>` executable on PATH. No JS
            // runtime is involved.
            load_package_json(path, loc)
        }
        Err(e) => {
            warn_plugin_once!(
                &format!("manifest-read:{}", path.display()),
                "plugin {}: cannot read manifest: {e}",
                path.display()
            );
            None
        }
    }
}

#[derive(Debug, serde::Deserialize)]
struct NpmPackage {
    name: String,
    #[serde(default)]
    version: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    main: Option<String>,
    #[serde(default)]
    bin: Option<serde_json::Value>,
    #[serde(default)]
    pantheon: Option<NpmPantheon>,
}

#[derive(Debug, serde::Deserialize, Default)]
struct NpmPantheon {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    runner: Option<String>,
    #[serde(default)]
    enabled: bool,
    #[serde(default)]
    tools: Vec<NpmTool>,
    #[serde(default)]
    env_vars: Vec<NpmEnv>,
}

#[derive(Debug, serde::Deserialize)]
struct NpmTool {
    name: String,
    #[serde(default)]
    capability: String,
    #[serde(default)]
    description: String,
    #[serde(default = "default_parameters")]
    parameters: serde_json::Value,
}

#[derive(Debug, serde::Deserialize)]
struct NpmEnv {
    name: String,
    #[serde(default)]
    required: bool,
    #[serde(default)]
    description: String,
}

fn default_parameters() -> serde_json::Value {
    serde_json::json!({"type": "object", "properties": {}})
}

/// Read an npm package directory as a Pantheon tool plugin. Only packages
/// that opt in with a `pantheon` block (or the `pantheon-plugin-` prefix)
/// are considered, so a stray node_modules copy is not executed.
fn load_package_json(path: &Path, loc: PluginLocation) -> Option<DiscoveredPlugin> {
    let package_path = path.join("package.json");
    let text = std::fs::read_to_string(&package_path).ok()?;
    // Same fail-closed rule as `parse_manifest`: a `key` in the
    // `pantheon` block would otherwise be silently ignored while the
    // secret sits in a shareable file.
    if let Ok(serde_json::Value::Object(top)) = serde_json::from_str::<serde_json::Value>(&text) {
        if let Some(serde_json::Value::Object(block)) = top.get("pantheon") {
            if block.contains_key("key") {
                warn_plugin_once!(
                    &format!("package-key:{}", path.display()),
                    "plugin {}: package.json pantheon block sets a `key`: API keys must never live in plugin manifests, which can be shared; declare the credential in `env_vars` and provide it through the secrets broker instead",
                    path.display()
                );
                return None;
            }
        }
    }
    let pkg: NpmPackage = match serde_json::from_str(&text) {
        Ok(p) => p,
        Err(e) => {
            warn_plugin_once!(
                &format!("package-json:{}", path.display()),
                "plugin {}: package.json parse error: {e}",
                path.display()
            );
            return None;
        }
    };
    let opt_in = pkg.pantheon.is_some() || pkg.name.starts_with("pantheon-plugin-");
    if !opt_in {
        return None;
    }
    let extra = pkg.pantheon.unwrap_or_default();
    let name = extra
        .name
        .clone()
        .unwrap_or_else(|| pkg.name.replace('/', "-"))
        .trim()
        .to_string();
    if name.is_empty() {
        return None;
    }
    let runner = extra
        .runner
        .clone()
        .or_else(|| package_bin(&pkg.bin))
        .or(pkg.main.clone())
        .unwrap_or_else(|| "index.js".to_string());
    let runner = match make_runner(path, &runner) {
        Ok(r) => r,
        Err(e) => {
            warn_plugin_once!(
                &format!("package-runner:{}", path.display()),
                "plugin {}: {e}",
                path.display()
            );
            return None;
        }
    };
    let capabilities = extra
        .tools
        .into_iter()
        .map(|t| ToolCapability {
            name: t.name,
            capability: Capability::from_token(&t.capability),
            description: t.description,
            parameters: t.parameters,
        })
        .collect();
    Some(DiscoveredPlugin {
        manifest: PluginManifest {
            name,
            description: pkg.description,
            version: pkg.version,
            sha: None,
            maintainer: String::new(),
            capabilities,
            env_vars: extra
                .env_vars
                .into_iter()
                .map(|e| EnvVarDecl {
                    name: e.name,
                    required: e.required,
                    description: e.description,
                })
                .collect(),
            runner,
            enabled: extra.enabled,
            native: false,
            execution: PluginExecution::default(),
            provider: None,
            source: None,
        },
        location: loc,
        root: path.to_path_buf(),
    })
}

fn package_bin(bin: &Option<serde_json::Value>) -> Option<String> {
    match bin.as_ref()? {
        serde_json::Value::String(s) => Some(s.clone()),
        serde_json::Value::Object(m) => m.values().find_map(|v| v.as_str().map(str::to_string)),
        _ => None,
    }
}

/// Make a JavaScript entry executable through a generated POSIX wrapper.
/// Scripts already carrying a shebang stay untouched.
fn make_runner(dir: &Path, runner: &str) -> Result<String, String> {
    let rel = Path::new(runner);
    if rel.is_absolute()
        || rel
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(format!(
            "runner {runner:?} must be relative and stay inside the package"
        ));
    }
    let target = dir.join(rel);
    if !target.is_file() {
        return Err(format!("runner {runner:?} not found"));
    }
    let ext = target
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if !matches!(ext.as_str(), "js" | "mjs" | "cjs") {
        return Ok(runner.to_string());
    }
    let wrapper = "pantheon-runner.sh";
    // Single-quote the relative runner path: inside single quotes `sh` expands
    // nothing, so `$`, backticks and newlines in an npm `main`/`bin` value are
    // inert. An embedded quote is closed, escaped and reopened.
    let quoted = format!("'{}'", runner.replace('\'', "'\\''"));
    let body = format!(
        "#!/bin/sh\n# generated by Pantheon for npm package plugins\ndir=$(dirname \"$0\")\nexec node \"$dir\"/{quoted} \"$@\"\n"
    );
    std::fs::write(dir.join(wrapper), body).map_err(|e| format!("write {wrapper}: {e}"))?;
    Ok(wrapper.to_string())
}

/// Enable or disable a plugin by rewriting its manifest in place. The YAML
/// is re-serialized from the parsed manifest, so comments are lost but all
/// declared fields survive.
pub fn set_enabled(plugin: &DiscoveredPlugin, enabled: bool) -> Result<(), PantheonError> {
    let mut manifest = plugin.manifest.clone();
    manifest.enabled = enabled;
    let yaml = serde_yaml::to_string(&manifest)
        .map_err(|e| merr("PLUGIN_MANIFEST_WRITE", format!("serialize: {e}")))?;
    let path = plugin.root.join("manifest.yaml");
    // Atomic: write tmp then rename.
    let tmp = plugin.root.join("manifest.yaml.tmp");
    std::fs::write(&tmp, yaml).map_err(|e| merr("PLUGIN_MANIFEST_WRITE", format!("{e}")))?;
    std::fs::rename(&tmp, &path).map_err(|e| merr("PLUGIN_MANIFEST_WRITE", format!("{e}")))?;
    Ok(())
}

/// Install boundary. Verifies the manifest, resolves the runner path, and
/// confirms the plugin directory is self-contained before enabling.
///
/// The manifest `runner` must be a relative path with no `..` components
/// (absolute paths and escapes are rejected), and after symlink resolution it must
/// still sit inside the plugin dir.
///
/// Returns the canonicalized path to the executable, not the raw manifest-joined
/// path: the containment check above ran against the canonical target, so spawning
/// the raw path would reopen a symlink race. Callers that spawn via
/// [`crate::sandbox_group::supervisor::PluginSupervisor`] should prefer
/// `spawn_verified`, which re-hashes immediately before spawn and fails closed on
/// mismatch. This function executes nothing.
///
/// Approval gate: a third-party plugin the operator has not approved is refused
/// here, even if its manifest says `enabled: true`. Bundled (first-party) plugins
/// skip the check. Hand-editing a manifest cannot bypass the consent requirement.
///
/// The approval check hashes the plugin dir at verification time, and the directory
/// can change between here and spawn, so `verify_plugin` alone does not bind the
/// executed bytes. `spawn_verified` closes that with a re-hash at spawn time.
pub fn verify_plugin(plugin: &DiscoveredPlugin) -> Result<PathBuf, PantheonError> {
    if !crate::plugin_approval::is_approved(plugin) {
        return Err(merr(
            "PLUGIN_NOT_APPROVED",
            format!(
                "plugin '{}' is third-party and not approved; run `pantheon plugins approve {}` first",
                plugin.manifest.name, plugin.manifest.name
            ),
        ));
    }
    let runner = plugin.manifest.runner.trim();
    if runner.is_empty() {
        return Err(merr(
            "PLUGIN_UNSAFE_RUNNER",
            "manifest has an empty runner".into(),
        ));
    }
    let rel = Path::new(runner);
    if rel.is_absolute()
        || rel
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(merr(
            "PLUGIN_UNSAFE_RUNNER",
            format!("runner {runner:?} must be a relative path without '..'"),
        ));
    }
    let runner_path = plugin.root.join(rel);

    // The runner must be a real file.
    if !runner_path.is_file() {
        return Err(merr(
            "PLUGIN_NO_RUNNER",
            format!("runner '{}' not found in {}", runner, plugin.root.display()),
        ));
    }

    // Containment: resolve symlinks and prove the runner is inside the
    // plugin dir. A manifest pointing at a symlink to /bin/sh would
    // otherwise pass the relative-path check above.
    let canon_root = plugin.root.canonicalize().map_err(|e| {
        merr(
            "PLUGIN_UNSAFE_RUNNER",
            format!("canonicalize {}: {e}", plugin.root.display()),
        )
    })?;
    let canon_runner = runner_path.canonicalize().map_err(|e| {
        merr(
            "PLUGIN_UNSAFE_RUNNER",
            format!("canonicalize {}: {e}", runner_path.display()),
        )
    })?;
    if !canon_runner.starts_with(&canon_root) {
        return Err(merr(
            "PLUGIN_UNSAFE_RUNNER",
            format!("runner {runner:?} escapes the plugin dir"),
        ));
    }

    // If it's a script, the first line determines the interpreter. Read
    // the canonical target, not the raw path: the shebang check must see
    // the bytes that will actually execute.
    if runner.ends_with(".sh") {
        let first = std::fs::read_to_string(&canon_runner)
            .map_err(|e| merr("PLUGIN_READ_RUNNER", format!("{e}")))?
            .lines()
            .next()
            .unwrap_or("")
            .to_string();
        if !first.starts_with("#!") {
            return Err(merr(
                "PLUGIN_NO_SHEBANG",
                format!("{} has no shebang line", runner),
            ));
        }
    }

    // Check required env vars are present in the current environment.
    let missing: Vec<&str> = plugin
        .manifest
        .env_vars
        .iter()
        .filter(|v| v.required && std::env::var(&v.name).is_err())
        .map(|v| v.name.as_str())
        .collect();
    if !missing.is_empty() {
        return Err(merr(
            "PLUGIN_MISSING_ENV",
            format!("required env vars not set: {}", missing.join(", ")),
        ));
    }

    // Return the canonical path, not the raw manifest-joined one: the
    // containment proof above is about THIS path. Spawning the raw path
    // would let a symlink swap between canonicalize and exec escape the
    // plugin dir.
    Ok(canon_runner)
}

/// Evaluate whether a tool from this plugin is allowed under the current policy.
pub fn tool_allowed(
    plugin: &DiscoveredPlugin,
    tool_name: &str,
    policy: &pantheon_api::capability::Policy,
) -> bool {
    let tc = match plugin
        .manifest
        .capabilities
        .iter()
        .find(|t| t.name == tool_name)
    {
        Some(tc) => tc,
        None => return false,
    };
    policy.check(&tc.capability) == Decision::Allow
}

/// Top-level catalog response. Schema matches the Hermes plugin catalog
/// JSON document: `entries` array plus metadata fields we ignore.
#[derive(Debug, Clone, Deserialize)]
pub struct CatalogResponse {
    pub entries: Vec<CatalogEntry>,
    #[serde(default)]
    pub removed: Vec<RemovedEntry>,
}

/// A removed catalog entry, refused by the installer.
#[derive(Debug, Clone, Deserialize)]
pub struct RemovedEntry {
    pub name: String,
    #[serde(default)]
    pub reason: String,
}

/// Coerce the catalog's `capabilities` field into a flat Vec<String>.
/// The catalog sends an object like `{"provides_tools": [...]}` but some
/// entries send a flat list, so accept both shapes.
fn deserialize_capabilities<'de, D>(d: D) -> Result<Vec<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Cap {
        List(Vec<String>),
        Map(std::collections::HashMap<String, Vec<String>>),
        Null,
    }
    match Cap::deserialize(d)? {
        Cap::List(v) => Ok(v),
        Cap::Map(m) => {
            let mut out = Vec::new();
            for (k, items) in m {
                out.push(k);
                out.extend(items);
            }
            Ok(out)
        }
        Cap::Null => Ok(vec![]),
    }
}

/// One catalog entry. Mirrors the Hermes plugin-catalog schema (subset).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct CatalogEntry {
    pub name: String,
    pub repo: String,
    pub sha: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub tier: String,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub maintainer: String,
    #[serde(default, deserialize_with = "deserialize_capabilities")]
    pub capabilities: Vec<String>,
}

/// Fetch the plugin catalog from the Hermes docs API. Returns the list
/// of catalog entries. Network errors surface as a structured Pantheon
/// error so the CLI can show a helpful message.
pub fn fetch_catalog() -> Result<CatalogResponse, PantheonError> {
    let url = "https://hermes-agent.nousresearch.com/docs/api/plugin-catalog.json";
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(std::time::Duration::from_secs(10)))
        .tls_config(
            ureq::tls::TlsConfig::builder()
                .root_certs(ureq::tls::RootCerts::PlatformVerifier)
                .build(),
        )
        .build()
        .new_agent();
    let resp = agent
        .get(url)
        .call()
        .map_err(|e| merr("PLUGIN_CATALOG_FETCH", format!("{e}")))?;
    if !(200..300).contains(&resp.status().as_u16()) {
        return Err(merr(
            "PLUGIN_CATALOG_HTTP",
            format!("catalog returned HTTP {}", resp.status()),
        ));
    }
    let body = resp
        .into_body()
        .read_to_string()
        .map_err(|e| merr("PLUGIN_CATALOG_BODY", format!("{e}")))?;
    serde_json::from_str::<CatalogResponse>(&body)
        .map_err(|e| merr("PLUGIN_CATALOG_DECODE", format!("{e}")))
}

/// Names of all catalog entries (for error messages / tab-completion hints).
pub fn catalog_names() -> Vec<String> {
    fetch_catalog()
        .map(|c| c.entries.iter().map(|e| e.name.clone()).collect())
        .unwrap_or_default()
}

/// Install destination for a catalog plugin under `<data_dir>/plugins/`.
/// The catalog is a remote document, so the entry name is slug-validated
/// before it touches the filesystem, and the plugins root is canonicalized
/// so a symlinked root cannot redirect the install. Extracted for testing.
fn plugin_install_dir(data_dir: &Path, name: &str) -> Result<PathBuf, PantheonError> {
    if !crate::skills_group::skills::valid_slug(name) {
        return Err(merr(
            "PLUGIN_BAD_NAME",
            format!("plugin name {name:?}: names must match [a-zA-Z0-9_-]{{1,64}}"),
        ));
    }
    let root = data_dir.join("plugins");
    std::fs::create_dir_all(&root).map_err(|e| merr("PLUGIN_INSTALL_DIR", format!("{e}")))?;
    let canon_root = root
        .canonicalize()
        .map_err(|e| merr("PLUGIN_INSTALL_DIR", format!("{e}")))?;
    // `name` is a validated single safe segment, so joining it onto the
    // canonical root cannot escape.
    Ok(canon_root.join(name))
}

/// Install a catalog plugin: clone the repo at the pinned SHA, write a
/// manifest from the catalog entry, mark it enabled. Does NOT execute
/// anything - verification happens later via `verify_plugin`.
pub fn install_catalog(
    name: &str,
    data_dir: &Path,
    _project_root: &Path,
) -> Result<(), PantheonError> {
    let entry = pinned_entry(name)?;
    // The name comes from a remote catalog: slug-validate before it
    // touches the filesystem, and resolve under the canonical plugins root.
    let dest = plugin_install_dir(data_dir, &entry.name)?;
    if dest.exists() {
        return Err(merr(
            "PLUGIN_ALREADY_INSTALLED",
            format!("{} is already installed", entry.name),
        ));
    }
    // Clone into a temp dir first, so a failed checkout doesn't leave a
    // half-baked plugin dir.
    let tmp_dest = dest.with_file_name(format!(".{}", entry.name));
    clone_pinned(&entry, &tmp_dest)?;
    // Move into final location.
    std::fs::rename(&tmp_dest, &dest).map_err(|e| merr("PLUGIN_INSTALL_MOVE", format!("{e}")))?;
    write_catalog_manifest(&entry, &dest)?;
    println!(
        "installed {}@{} from {} (disabled: review it, then `pantheon plugins enable {}`)",
        entry.name, entry.sha, entry.repo, entry.name
    );
    Ok(())
}

/// Install a plugin straight from GitHub: clone `owner/repo` at its
/// default branch into `<data_dir>/plugins/<repo>`. A shipped manifest is
/// kept, with its name forced to the repo, its sha pinned to the cloned
/// HEAD, and it lands disabled; a repo with no manifest gets a minimal
/// one, so the plugin still lists. Nothing is executed and nothing is
/// approved here - review it, then `pantheon plugins enable <repo>`.
pub fn install_github(spec: &str, data_dir: &Path) -> Result<(), PantheonError> {
    let spec = parse_github_spec(spec)?;
    let dest = plugin_install_dir(data_dir, &spec.repo)?;
    if dest.exists() {
        return Err(merr(
            "PLUGIN_ALREADY_INSTALLED",
            format!(
                "{} is already installed - `pantheon plugins update {}` to refresh it, or remove it first",
                spec.repo, spec.repo
            ),
        ));
    }
    let tmp_dest = dest.with_file_name(format!(".{}", spec.repo));
    clone_head(&spec.url(), &tmp_dest)?;
    let head = match head_sha(&tmp_dest) {
        Ok(sha) => sha,
        Err(e) => {
            std::fs::remove_dir_all(&tmp_dest).ok();
            return Err(e);
        }
    };
    let source = format!("github:{}/{}", spec.owner, spec.repo);
    let manifest_path = tmp_dest.join("manifest.yaml");
    let write = |manifest: &PluginManifest| -> Result<(), PantheonError> {
        let yaml = serde_yaml::to_string(manifest)
            .map_err(|e| merr("PLUGIN_MANIFEST_WRITE", format!("{e}")))?;
        std::fs::write(&manifest_path, yaml)
            .map_err(|e| merr("PLUGIN_MANIFEST_WRITE", format!("{e}")))
    };
    let outcome = match std::fs::read_to_string(&manifest_path) {
        Ok(text) => match parse_manifest(&text) {
            Ok(mut manifest) => {
                manifest.name = spec.repo.clone();
                manifest.sha = Some(head.clone());
                manifest.enabled = false;
                manifest.source = Some(source);
                write(&manifest)
            }
            Err(e) => Err(merr(
                "PLUGIN_MANIFEST_PARSE",
                format!(
                    "the repo's manifest.yaml does not parse, refusing to install a broken plugin: {e}"
                ),
            )),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => write(&PluginManifest {
            name: spec.repo.clone(),
            description: format!("from https://github.com/{}/{}", spec.owner, spec.repo),
            version: head.clone(),
            sha: Some(head.clone()),
            maintainer: spec.owner.clone(),
            capabilities: vec![],
            env_vars: vec![],
            runner: "run.sh".into(),
            enabled: false,
            native: false,
            execution: PluginExecution::default(),
            provider: None,
            source: Some(source),
        }),
        Err(e) => Err(merr("PLUGIN_MANIFEST_READ", format!("{e}"))),
    };
    if let Err(e) = outcome {
        std::fs::remove_dir_all(&tmp_dest).ok();
        return Err(e);
    }
    std::fs::rename(&tmp_dest, &dest).map_err(|e| merr("PLUGIN_INSTALL_MOVE", format!("{e}")))?;
    println!(
        "installed {}@{} from {} (disabled: review it, then `pantheon plugins enable {}`)",
        spec.repo,
        head,
        spec.url(),
        spec.repo
    );
    Ok(())
}

/// Update a catalog plugin to the sha the catalog pins today.
///
/// Installed code never upgrades silently: the new copy lands disabled and the
/// old approval is revoked, so the operator reviews and approves the bytes that
/// will actually run. Returns a human line describing what happened.
pub fn update_catalog(name: &str, data_dir: &Path) -> Result<String, PantheonError> {
    let entry = pinned_entry(name)?;
    let dest = plugin_install_dir(data_dir, &entry.name)?;
    if !dest.is_dir() {
        return Err(merr(
            "PLUGIN_NOT_INSTALLED",
            format!(
                "'{}' is not installed in {}",
                entry.name,
                data_dir.join("plugins").display()
            ),
        ));
    }
    if let Some(p) = load_plugin(&dest, PluginLocation::User) {
        if p.manifest.sha.as_deref() == Some(entry.sha.as_str()) {
            return Ok(format!("{} is already at {}", entry.name, entry.sha));
        }
    }
    // Stage the new copy beside the installed one: a failed clone or checkout
    // leaves the working plugin untouched.
    let staging = dest.with_file_name(format!(".{}.update", entry.name));
    if staging.exists() {
        std::fs::remove_dir_all(&staging)
            .map_err(|e| merr("PLUGIN_UPDATE_STAGE", format!("{e}")))?;
    }
    clone_pinned(&entry, &staging)?;
    if let Err(e) = write_catalog_manifest(&entry, &staging) {
        std::fs::remove_dir_all(&staging).ok();
        return Err(e);
    }
    // Swap: the installed copy goes aside first, and a failed rename puts it
    // back rather than leaving no plugin at all.
    let retired = dest.with_file_name(format!(".{}.old", entry.name));
    if retired.exists() {
        std::fs::remove_dir_all(&retired).ok();
    }
    std::fs::rename(&dest, &retired).map_err(|e| merr("PLUGIN_UPDATE_MOVE", format!("{e}")))?;
    if let Err(e) = std::fs::rename(&staging, &dest) {
        let _ = std::fs::rename(&retired, &dest);
        let _ = std::fs::remove_dir_all(&staging);
        return Err(merr("PLUGIN_UPDATE_MOVE", format!("{e}")));
    }
    std::fs::remove_dir_all(&retired).ok();
    // New bytes are not the approved bytes: drop the recorded consent so the
    // next launch asks again.
    let _ = pantheon_api::approval::revoke_approval_for(&data_dir.join("plugins"), &entry.name);
    Ok(format!(
        "updated {} to {} (disabled: review it, then `pantheon plugins enable {}`)",
        entry.name, entry.sha, entry.name
    ))
}

/// A GitHub plugin address: `owner/repo` or a full github.com URL.
/// Same segment rules as the dashboard import parser: ascii letters,
/// digits, `-_.`, no leading dot or dash, no `..`, and the repo name must
/// also be a plugin slug, since it becomes the install directory name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GithubSpec {
    pub owner: String,
    pub repo: String,
}

impl GithubSpec {
    pub fn url(&self) -> String {
        format!("https://github.com/{}/{}", self.owner, self.repo)
    }
}

fn github_segment_ok(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 100
        && !s.contains("..")
        && !s.starts_with('.')
        && !s.starts_with('-')
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
}

/// Parse `owner/repo`, `https://github.com/owner/repo`, or the same URL
/// with a `.git` suffix. Anything else - ssh URLs, other hosts, ports,
/// credentials, deep paths, a missing half - is rejected before any
/// network or filesystem touch.
pub fn parse_github_spec(spec: &str) -> Result<GithubSpec, PantheonError> {
    let bad = |m: &str| merr("PLUGIN_BAD_SPEC", m.to_string());
    let raw = spec.trim();
    if raw.is_empty() {
        return Err(bad(
            "empty plugin address - want owner/repo or https://github.com/owner/repo",
        ));
    }
    if raw.starts_with("clawhub:") {
        return Err(bad(
            "clawhub:<slug> installs through the TUI: /plugin import clawhub:<slug>",
        ));
    }
    let (owner, mut repo) = if let Some(url) = raw.strip_prefix("https://") {
        let url = url.strip_suffix('/').unwrap_or(url);
        let Some(path) = url.strip_prefix("github.com/") else {
            return Err(bad(
                "only github.com URLs are accepted - want https://github.com/owner/repo",
            ));
        };
        if path.contains('@') || path.contains(':') || path.contains('?') || path.contains('#') {
            return Err(bad(
                "URL must not embed credentials, a port, a query, or a fragment - want https://github.com/owner/repo",
            ));
        }
        let mut parts = path.split('/');
        let (Some(owner), Some(repo), None) = (parts.next(), parts.next(), parts.next()) else {
            return Err(bad(
                "URL must be https://github.com/owner/repo - no deeper paths",
            ));
        };
        (owner.to_string(), repo.to_string())
    } else if raw.contains("://") || raw.starts_with("git@") {
        return Err(bad(
            "only owner/repo or an https://github.com URL - ssh URLs are not accepted",
        ));
    } else {
        let mut parts = raw.split('/');
        let (Some(owner), Some(repo), None) = (parts.next(), parts.next(), parts.next()) else {
            return Err(bad("want owner/repo or https://github.com/owner/repo"));
        };
        (owner.to_string(), repo.to_string())
    };
    if let Some(stripped) = repo.strip_suffix(".git") {
        repo = stripped.to_string();
    }
    if !github_segment_ok(&owner) || !github_segment_ok(&repo) {
        return Err(bad(
            "invalid owner/repo - ascii letters, digits, -_., no leading dot or dash, no ..",
        ));
    }
    if !crate::skills_group::skills::valid_slug(&repo) {
        return Err(bad(&format!(
            "repo {repo:?} is not a plugin name: names must match [a-zA-Z0-9_-]{{1,64}}"
        )));
    }
    Ok(GithubSpec { owner, repo })
}

/// The GitHub address a plugin was installed from, from its manifest
/// `source` field (`github:owner/repo`). None for catalog, hand-dropped,
/// and older installs.
fn github_source_of(plugin: &DiscoveredPlugin) -> Option<GithubSpec> {
    let source = plugin.manifest.source.as_deref()?;
    let spec = source.strip_prefix("github:")?;
    parse_github_spec(spec).ok()
}

/// Update a GitHub-installed plugin to its default branch HEAD: re-clone
/// beside the installed copy and swap, so a failed clone leaves the
/// working plugin untouched. New bytes are not the approved bytes: the
/// recorded approval is revoked and the plugin lands disabled, same as
/// the catalog updater.
pub fn update_github(name: &str, data_dir: &Path) -> Result<String, PantheonError> {
    let dest = plugin_install_dir(data_dir, name)?;
    if !dest.is_dir() {
        return Err(merr(
            "PLUGIN_NOT_INSTALLED",
            format!(
                "'{name}' is not installed in {}",
                data_dir.join("plugins").display()
            ),
        ));
    }
    let Some(installed) = load_plugin(&dest, PluginLocation::User) else {
        return Err(merr(
            "PLUGIN_NOT_INSTALLED",
            format!("'{name}' has no readable manifest in {}", dest.display()),
        ));
    };
    let Some(spec) = github_source_of(&installed) else {
        return Err(merr(
            "PLUGIN_NOT_GITHUB",
            format!("'{name}' did not come from GitHub; update it in its own repository"),
        ));
    };
    let staging = dest.with_file_name(format!(".{name}.update"));
    if staging.exists() {
        std::fs::remove_dir_all(&staging)
            .map_err(|e| merr("PLUGIN_UPDATE_STAGE", format!("{e}")))?;
    }
    clone_head(&spec.url(), &staging)?;
    let head = match head_sha(&staging) {
        Ok(sha) => sha,
        Err(e) => {
            std::fs::remove_dir_all(&staging).ok();
            return Err(e);
        }
    };
    if installed.manifest.sha.as_deref() == Some(head.as_str()) {
        std::fs::remove_dir_all(&staging).ok();
        return Ok(format!("{name} is already at {head}"));
    }
    // Keep the staged copy's manifest in step with the install rules:
    // name is the repo, sha is the new HEAD, disabled, source kept.
    let manifest_path = staging.join("manifest.yaml");
    if let Ok(text) = std::fs::read_to_string(&manifest_path) {
        if let Ok(mut manifest) = parse_manifest(&text) {
            manifest.name = name.to_string();
            manifest.sha = Some(head.clone());
            manifest.enabled = false;
            manifest.source = Some(format!("github:{}/{}", spec.owner, spec.repo));
            if let Ok(yaml) = serde_yaml::to_string(&manifest) {
                let _ = std::fs::write(&manifest_path, yaml);
            }
        }
    }
    let retired = dest.with_file_name(format!(".{name}.old"));
    if retired.exists() {
        std::fs::remove_dir_all(&retired).ok();
    }
    std::fs::rename(&dest, &retired).map_err(|e| merr("PLUGIN_UPDATE_MOVE", format!("{e}")))?;
    if let Err(e) = std::fs::rename(&staging, &dest) {
        let _ = std::fs::rename(&retired, &dest);
        let _ = std::fs::remove_dir_all(&staging);
        return Err(merr("PLUGIN_UPDATE_MOVE", format!("{e}")));
    }
    std::fs::remove_dir_all(&retired).ok();
    let _ = pantheon_api::approval::revoke_approval_for(&data_dir.join("plugins"), name);
    Ok(format!(
        "updated {name} to {head} (disabled: review it, then `pantheon plugins enable {name}`)"
    ))
}

/// Remove an installed third-party plugin: its directory, its `[plugins]`
/// config entry, and any recorded approval.
///
/// Only copies under the data dir or `<project>/.pantheon/plugins` are
/// removed; a bundled plugin is disabled instead, because the next run would
/// seed it again and deleting it would look like a fix that does not hold.
pub fn uninstall_plugin(
    name: &str,
    data_dir: &Path,
    project_root: &Path,
) -> Result<PathBuf, PantheonError> {
    if !crate::skills_group::skills::valid_slug(name) {
        return Err(merr(
            "PLUGIN_BAD_NAME",
            format!("plugin name {name:?}: names must match [a-zA-Z0-9_-]{{1,64}}"),
        ));
    }
    // A shipped plugin is switched off, never deleted: the seeder materializes
    // it again on the next discovery pass.
    for bundled in [
        data_dir.join("plugins").join("bundled").join(name),
        data_dir.join("extensions").join("bundled").join(name),
    ] {
        if verify_bundled_dir(&bundled) {
            return Err(merr(
                "PLUGIN_BUNDLED",
                format!(
                    "'{name}' ships with Pantheon; `pantheon plugins disable {name}` switches it off"
                ),
            ));
        }
    }
    let user_root = data_dir.join("plugins");
    let project_plugins = project_root.join(".pantheon").join("plugins");
    let (dir, scope, location) = if user_root.join(name).is_dir() {
        (user_root.join(name), user_root, PluginLocation::User)
    } else if project_plugins.join(name).is_dir() {
        (
            project_plugins.join(name),
            project_plugins,
            PluginLocation::Project,
        )
    } else {
        return Err(merr(
            "PLUGIN_NOT_INSTALLED",
            format!(
                "no plugin named '{name}' in {} or {}",
                user_root.display(),
                project_plugins.display()
            ),
        ));
    };
    // Load before deleting: a project plugin's approval lives in the
    // operator data dir, not beside the plugin, so revoking needs the
    // discovered plugin to find the right store.
    let discovered = load_plugin(&dir, location);
    std::fs::remove_dir_all(&dir)
        .map_err(|e| merr("PLUGIN_UNINSTALL_IO", format!("{}: {e}", dir.display())))?;
    // The config entry and the approval describe code that is gone; leaving
    // either behind makes `plugins list` and the approval store disagree with
    // the disk.
    forget_plugin_entry(data_dir, name)?;
    match &discovered {
        Some(plugin) => {
            let _ = crate::plugin_approval::revoke_approval(plugin);
        }
        None => {
            let _ = pantheon_api::approval::revoke_approval_for(&scope, name);
        }
    }
    Ok(dir)
}

/// Remove `[plugins.<name>]` from config.toml. A missing entry or a missing
/// file is not an error: uninstall must finish.
pub fn forget_plugin_entry(data_dir: &Path, name: &str) -> Result<(), PantheonError> {
    if !crate::skills_group::skills::valid_slug(name) {
        return Err(merr(
            "PLUGIN_BAD_NAME",
            format!("plugin name {name:?} is not a valid slug"),
        ));
    }
    let path = data_dir.join("config.toml");
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Ok(());
    };
    let mut doc: toml::Value = toml::from_str(&text).map_err(|e| {
        merr(
            "PLUGIN_CONFIG_PARSE",
            format!("parse {}: {e}", path.display()),
        )
    })?;
    let removed = doc
        .as_table_mut()
        .and_then(|t| t.get_mut("plugins"))
        .and_then(|p| p.as_table_mut())
        .map(|p| p.remove(name).is_some())
        .unwrap_or(false);
    if !removed {
        return Ok(());
    }
    let out = toml::to_string_pretty(&doc)
        .map_err(|e| merr("PLUGIN_CONFIG_WRITE", format!("serialize: {e}")))?;
    write_config_atomic(&path, &out)
}

/// Look up a catalog entry and refuse anything the installer must not act on:
/// a removed entry, an entry the catalog no longer has, a sha that is not a
/// full commit id (a value like `--upload-pack=...` would be read as a git
/// option), or a repo that is not an https URL.
fn pinned_entry(name: &str) -> Result<CatalogEntry, PantheonError> {
    let catalog = fetch_catalog()?;
    if catalog.removed.iter().any(|r| r.name == name) {
        return Err(merr(
            "PLUGIN_REMOVED",
            format!("'{name}' was removed from the catalog"),
        ));
    }
    let entry = catalog
        .entries
        .iter()
        .find(|e| e.name == name)
        .ok_or_else(|| merr("PLUGIN_NOT_FOUND", format!("'{name}' not in catalog")))?
        .clone();
    if !is_full_commit_sha(&entry.sha) {
        return Err(merr(
            "PLUGIN_BAD_SHA",
            format!("catalog sha for '{}' is not a 40-hex commit id", entry.name),
        ));
    }
    if !entry.repo.starts_with("https://") {
        return Err(merr(
            "PLUGIN_BAD_REPO",
            format!("catalog repo for '{}' must be an https:// URL", entry.name),
        ));
    }
    Ok(entry)
}

/// Shallow-clone an https repo URL into `dest` at its default branch.
/// Only https is allowed, and only to the URL given: `protocol.allow=never`
/// plus `protocol.https.allow=always` stops git from following the URL to
/// another transport. A failure removes `dest`, so a half-cloned tree never
/// survives.
fn clone_head(repo: &str, dest: &Path) -> Result<(), PantheonError> {
    std::fs::create_dir_all(dest).map_err(|e| merr("PLUGIN_INSTALL_DIR", format!("{e}")))?;
    let cleanup = |cause: PantheonError| {
        std::fs::remove_dir_all(dest).ok();
        cause
    };
    let repo = repo.trim_end_matches(".git");
    let repo = repo.trim_end_matches('/');
    let clone_result = std::process::Command::new("git")
        .args([
            "-c",
            "protocol.allow=never",
            "-c",
            "protocol.https.allow=always",
        ])
        .arg("clone")
        .arg("--depth")
        .arg("1")
        .arg("--")
        .arg(repo)
        .arg(dest)
        .output()
        .map_err(|e| cleanup(merr("PLUGIN_CLONE_FAILED", format!("git clone: {e}"))))?;
    if !clone_result.status.success() {
        let stderr = String::from_utf8_lossy(&clone_result.stderr).to_string();
        return Err(cleanup(merr(
            "PLUGIN_CLONE_FAILED",
            format!("git clone: {stderr}"),
        )));
    }
    Ok(())
}

/// The commit HEAD points at in a cloned plugin dir, for the manifest pin.
fn head_sha(dir: &Path) -> Result<String, PantheonError> {
    let out = std::process::Command::new("git")
        .arg("rev-parse")
        .arg("HEAD")
        .current_dir(dir)
        .output()
        .map_err(|e| merr("PLUGIN_HEAD_SHA", format!("git rev-parse: {e}")))?;
    if !out.status.success() {
        return Err(merr(
            "PLUGIN_HEAD_SHA",
            format!(
                "git rev-parse: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ),
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Clone `entry.repo` into `dest` and check out the pinned commit. Clone
/// first, then fetch that one sha: `git clone --branch <sha>` cannot name a
/// commit. A failure removes `dest`, so a half-cloned tree never survives.
fn clone_pinned(entry: &CatalogEntry, dest: &Path) -> Result<(), PantheonError> {
    clone_head(&entry.repo, dest)?;
    let cleanup = |cause: PantheonError| {
        std::fs::remove_dir_all(dest).ok();
        cause
    };
    let fetch = std::process::Command::new("git")
        .arg("fetch")
        .arg("origin")
        .arg("--")
        .arg(&entry.sha)
        .current_dir(dest)
        .output()
        .map_err(|e| cleanup(merr("PLUGIN_FETCH_SHA", format!("git fetch: {e}"))))?;
    if !fetch.status.success() {
        let stderr = String::from_utf8_lossy(&fetch.stderr).to_string();
        return Err(cleanup(merr(
            "PLUGIN_FETCH_SHA",
            format!("git fetch sha: {stderr}"),
        )));
    }
    let checkout = std::process::Command::new("git")
        .arg("checkout")
        .arg("--detach")
        .arg(&entry.sha)
        .current_dir(dest)
        .output()
        .map_err(|e| cleanup(merr("PLUGIN_CHECKOUT", format!("git checkout: {e}"))))?;
    if !checkout.status.success() {
        let stderr = String::from_utf8_lossy(&checkout.stderr).to_string();
        return Err(cleanup(merr(
            "PLUGIN_CHECKOUT",
            format!("git checkout: {stderr}"),
        )));
    }
    Ok(())
}

/// Write the manifest the catalog entry pins, overwriting whatever manifest
/// the repo shipped, so the pinned capabilities and sha stay authoritative.
/// It lands disabled: the code just came from a third-party catalog and waits
/// for the operator's review and approval.
fn write_catalog_manifest(entry: &CatalogEntry, dest: &Path) -> Result<(), PantheonError> {
    let manifest = PluginManifest {
        name: entry.name.clone(),
        description: entry.description.clone(),
        version: entry.sha.clone(),
        sha: Some(entry.sha.clone()),
        maintainer: entry.maintainer.clone(),
        capabilities: entry
            .capabilities
            .iter()
            .map(|c| ToolCapability {
                name: c.clone(),
                capability: Capability::Other(c.clone()),
                description: String::new(),
                parameters: serde_json::Value::Null,
            })
            .collect(),
        env_vars: vec![],
        runner: "run.sh".into(),
        enabled: false,
        native: false,
        execution: PluginExecution::default(),
        provider: None,
        source: Some("catalog".to_string()),
    };
    // A catalog entry that pins a forbidden capability is refused here,
    // not at discovery: the install fails fast instead of landing a
    // manifest the runtime will never load.
    check_forbidden_capabilities(&manifest)?;
    let yaml = serde_yaml::to_string(&manifest)
        .map_err(|e| merr("PLUGIN_MANIFEST_WRITE", format!("{e}")))?;
    std::fs::write(dest.join("manifest.yaml"), yaml)
        .map_err(|e| merr("PLUGIN_MANIFEST_WRITE", format!("{e}")))
}

/// Write config.toml atomically: temp file in the same directory, then
/// rename, so a crash never leaves half a config.
fn write_config_atomic(path: &Path, text: &str) -> Result<(), PantheonError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| {
            merr(
                "PLUGIN_CONFIG_WRITE",
                format!("create {}: {e}", parent.display()),
            )
        })?;
    }
    let tmp = path.with_extension("toml.tmp");
    std::fs::write(&tmp, text)
        .and_then(|_| std::fs::rename(&tmp, path))
        .map_err(|e| {
            merr(
                "PLUGIN_CONFIG_WRITE",
                format!("write {}: {e}", path.display()),
            )
        })
}

/// A full 40-hex-digit git commit id (lowercase or uppercase).
pub fn is_full_commit_sha(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

// ---------------------------------------------------------------------------
// Bundled plugins: embedded registry, seeding, enable/disable.
// ---------------------------------------------------------------------------
// Pantheon ships plugins inside the binary (`bundled-plugins/<name>/`,
// one directory per plugin holding either `manifest.yaml` for a tool
// plugin or `plugin.yaml` for a hook plugin, plus implementation
// files - text only). The registry is GENERATED by build.rs from those
// directories (`BundledPlugin`, `BundledPluginFile`, `bundled_plugins()`
// below come from OUT_DIR) - adding a plugin is adding a directory, no
// code changes. `canonical_sha256` (the per-plugin digest embedded in
// the registry) is shared with build.rs via `#[path]` include so the
// build-time hash and the seed-time re-hash can never diverge.

/// Canonical content hash, shared with build.rs. See
/// `build-support/plugin_hash.rs` for the canonical form.
#[path = "../build-support/plugin_hash.rs"]
mod plugin_hash;

// Generated by build.rs from bundled-plugins/*/: BundledPlugin,
// BundledPluginFile, bundled_plugins().
include!(concat!(env!("OUT_DIR"), "/bundled_plugins_registry.rs"));

/// Which half of the plugin system a bundled plugin belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BundledPluginKind {
    /// A `manifest.yaml` plugin whose runner's tools are projected into
    /// the tool registry behind the capability gate.
    Tool,
    /// A `plugin.yaml` hook plugin fired per hook point by the
    /// extension manager.
    Hook,
}

impl BundledPluginKind {
    /// Stable lowercase token used in config entries and API payloads.
    pub fn as_str(self) -> &'static str {
        match self {
            BundledPluginKind::Tool => "tool",
            BundledPluginKind::Hook => "hook",
        }
    }

    /// Parse the [`BundledPluginKind::as_str`] token back.
    pub fn parse(s: &str) -> Option<BundledPluginKind> {
        match s.trim() {
            "tool" => Some(BundledPluginKind::Tool),
            "hook" => Some(BundledPluginKind::Hook),
            _ => None,
        }
    }
}

/// Minimal parse of a hook plugin's `plugin.yaml` - just the
/// human-facing fields. Unknown fields are ignored (the extensions
/// crate owns the full hook-manifest schema; this crate must not
/// depend on it).
#[derive(Debug, Deserialize)]
struct BundledHookManifest {
    #[serde(default)]
    name: String,
    #[serde(default)]
    version: String,
    #[serde(default)]
    description: String,
    /// Enabled by default after install. True only for the shipped-on set
    /// (`noisegate`, `security-guidance`): each one is read-only advisory
    /// and only helps if it runs before the operator thinks about it.
    /// Hook plugins that write files or persist session logs ship off.
    #[serde(default)]
    enabled: bool,
}

/// Human-facing metadata for one embedded bundled plugin, parsed from
/// its embedded manifest. Entries whose manifest does not parse are
/// skipped - a corrupt manifest is a build-time content bug, and it
/// must not poison listing or toggling.
#[derive(Debug, Clone)]
pub struct BundledPluginInfo {
    pub name: String,
    pub kind: BundledPluginKind,
    pub version: String,
    pub description: String,
    /// The manifest's default-enabled flag. The `[plugins.<name>]` config
    /// entry wins when present; when absent this is the default.
    pub enabled: bool,
}

/// Parse one registry entry's embedded manifest into [`BundledPluginInfo`].
fn parse_bundled_info(entry: &BundledPlugin) -> Option<BundledPluginInfo> {
    let kind = BundledPluginKind::parse(entry.kind)?;
    let manifest = entry.files.iter().find(|f| f.path == entry.manifest_file)?;
    let (name, version, description, enabled) = match kind {
        BundledPluginKind::Tool => {
            // Use the validating loader even for embedded content: direct
            // Serde deserialization must not bypass legacy-field rejection or
            // resource-class validation.
            let m = parse_manifest(manifest.content).ok()?;
            (m.name, m.version, m.description, m.enabled)
        }
        BundledPluginKind::Hook => {
            let m: BundledHookManifest = serde_yaml::from_str(manifest.content).ok()?;
            (m.name, m.version, m.description, m.enabled)
        }
    };
    if name.trim().is_empty() {
        return None;
    }
    Some(BundledPluginInfo {
        name,
        kind,
        version,
        description,
        enabled,
    })
}

/// Every bundled plugin Pantheon ships with a parseable manifest,
/// sorted by name. Deterministic order so the CLI, the dashboard, and
/// the TUI toggle screen render the same list.
pub fn bundled_plugin_infos() -> Vec<BundledPluginInfo> {
    let mut out: Vec<BundledPluginInfo> = bundled_plugins()
        .iter()
        .filter_map(parse_bundled_info)
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// Materialize the embedded bundled-plugin registry:
///
/// - tool plugins → `<data_dir>/plugins/bundled/<name>/`
/// - hook plugins → `<data_dir>/extensions/bundled/<name>/`
///   (the layout the runtime's extension loader scans: `PANTHEON_EXT_DIR`
///   or `<data_dir>/extensions`)
///
/// Seeding is inert: an existing target directory is never touched, so
/// operator edits are not clobbered. After writing, the materialized
/// directory is re-hashed and compared against the embedded sha256 - on
/// mismatch the directory is deleted and an error is returned (fail
/// closed). Returns the names that were actually seeded.
///
/// Fail-fast: the first seed error aborts the whole call. Callers that
/// must not break on seed problems (e.g. [`discover_plugins`]) ignore
/// the error.
pub fn seed_bundled_plugins(data_dir: &Path) -> Result<Vec<String>, PantheonError> {
    let mut seeded = Vec::new();
    for entry in bundled_plugins() {
        if let Some(name) = seed_bundled_plugin(data_dir, &entry)? {
            seeded.push(name);
        }
    }
    Ok(seeded)
}

/// True when the on-disk dir at `dir` is exactly the shipped bundled
/// plugin: its directory name matches a registry entry and its file set
/// and contents hash to that entry's embedded digest. Any extra, missing,
/// unreadable, non-regular, or altered file fails the check.
///
/// This is the canonical-bundled test loaders use instead of a path-only check:
/// a hand-dropped `extensions/bundled/evil/` (or a tampered shipped dir) is not
/// bundled trust, whatever its path says.
pub fn verify_bundled_dir(dir: &Path) -> bool {
    let dir_name = match dir.file_name().and_then(|n| n.to_str()) {
        Some(n) => n,
        None => return false,
    };
    // Copy the entry's data out: the registry Vec is a temporary and
    // the entry borrows from it, so it cannot outlive this statement.
    // (File contents are `&'static str` via include_str, but the Vec
    // itself is not static.)
    let (expected_sha, expected_files) = {
        let registry = bundled_plugins();
        match registry.iter().find(|e| e.dir_name == dir_name) {
            Some(e) => (
                e.sha256.to_string(),
                e.files
                    .iter()
                    .map(|f| f.path.to_string())
                    .collect::<Vec<_>>(),
            ),
            None => return false,
        }
    };
    let mut pairs: Vec<(String, String)> = Vec::new();
    fn walk(dir: &Path, root: &Path, out: &mut Vec<(String, String)>) -> Result<(), ()> {
        let entries = std::fs::read_dir(dir).map_err(|_| ())?;
        for entry in entries {
            let entry = entry.map_err(|_| ())?;
            // Mirror the build's artifact skip (gen_plugins.rs): runtime
            // artifacts (__pycache__, *.pyc, dotfiles) are never registry
            // content, so their appearance must not strip bundled trust.
            let fname = entry.file_name().to_string_lossy().into_owned();
            if fname.starts_with('.') || fname == "__pycache__" || fname.ends_with(".pyc") {
                continue;
            }
            let ft = entry.file_type().map_err(|_| ())?;
            if ft.is_symlink() || (!ft.is_file() && !ft.is_dir()) {
                return Err(());
            }
            if ft.is_dir() {
                walk(&entry.path(), root, out)?;
            } else {
                let rel = entry
                    .path()
                    .strip_prefix(root)
                    .map_err(|_| ())?
                    .to_string_lossy()
                    .replace('\\', "/");
                let content = std::fs::read_to_string(entry.path()).map_err(|_| ())?;
                out.push((rel, content));
            }
        }
        Ok(())
    }
    if walk(dir, dir, &mut pairs).is_err() {
        return false;
    }
    let embedded: std::collections::BTreeSet<String> = expected_files.into_iter().collect();
    let on_disk: std::collections::BTreeSet<String> =
        pairs.iter().map(|(r, _)| r.clone()).collect();
    if on_disk != embedded {
        return false;
    }
    let pair_refs: Vec<(&str, &str)> = pairs
        .iter()
        .map(|(r, c)| (r.as_str(), c.as_str()))
        .collect();
    plugin_hash::canonical_sha256(&pair_refs) == expected_sha
}

/// Seed one registry entry. Returns `Ok(Some(name))` when the plugin
/// was materialized, `Ok(None)` when the target dir already existed
/// (never overwritten).
fn seed_bundled_plugin(
    data_dir: &Path,
    entry: &BundledPlugin,
) -> Result<Option<String>, PantheonError> {
    if !crate::skills_group::skills::valid_slug(entry.dir_name) {
        return Err(merr(
            "PLUGIN_SEED_NAME",
            format!(
                "bundled plugin dir name {:?} is not a valid slug",
                entry.dir_name
            ),
        ));
    }
    let scope = match entry.kind {
        "tool" => data_dir.join("plugins").join("bundled"),
        "hook" => data_dir.join("extensions").join("bundled"),
        other => {
            return Err(merr(
                "PLUGIN_SEED_KIND",
                format!(
                    "bundled plugin '{}': unknown kind {other:?}",
                    entry.dir_name
                ),
            ))
        }
    };
    let target = scope.join(entry.dir_name);
    if target.exists() {
        // Never overwrite: operator edits or newer installs win. An existing
        // dir that no longer matches the embedded registry has lost bundled
        // trust (loaders require a third-party approval for it), and that is
        // a state `plugins info` reports on demand. It is not a warning:
        // editing a shipped plugin is an expected operator action, and
        // printing it on every discovery would nag on every session start.
        return Ok(None);
    }
    // Reject manifest paths that would escape the plugin dir. The
    // embedded paths come from the build-time walk (trusted), but the
    // registry is data - validate anyway.
    for f in entry.files {
        let rel = Path::new(f.path);
        if rel.is_absolute()
            || rel
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Err(merr(
                "PLUGIN_SEED_PATH",
                format!(
                    "bundled plugin '{}': unsafe embedded path {:?}",
                    entry.dir_name, f.path
                ),
            ));
        }
    }
    // Write to a temp dir first and rename into place, so a crash
    // mid-seed never leaves a half-materialized plugin dir behind.
    let tmp = scope.join(format!(".{}", entry.dir_name));
    if tmp.exists() {
        std::fs::remove_dir_all(&tmp)
            .map_err(|e| merr("PLUGIN_SEED", format!("clear stale tmp dir: {e}")))?;
    }
    let write_err = |e: std::io::Error| merr("PLUGIN_SEED", format!("{e}"));
    std::fs::create_dir_all(&tmp).map_err(write_err)?;
    let fail = |cause: String| -> PantheonError {
        std::fs::remove_dir_all(&tmp).ok();
        merr("PLUGIN_SEED", cause)
    };
    for f in entry.files {
        let dest = tmp.join(f.path);
        if let Some(parent) = dest.parent() {
            if let Err(e) = std::fs::create_dir_all(parent) {
                return Err(fail(format!("create {}: {e}", parent.display())));
            }
        }
        if let Err(e) = std::fs::write(&dest, f.content) {
            return Err(fail(format!("write {}: {e}", dest.display())));
        }
        // Runner scripts need the exec bit to spawn. Content is
        // unaffected, so this runs before the re-hash below.
        #[cfg(unix)]
        if f.path.ends_with(".sh") {
            use std::os::unix::fs::PermissionsExt;
            let perms = std::fs::Permissions::from_mode(0o755);
            if let Err(e) = std::fs::set_permissions(&dest, perms) {
                return Err(fail(format!("chmod {}: {e}", dest.display())));
            }
        }
    }
    // Fail closed: the materialized tree must contain exactly the
    // embedded files, byte-identical. Re-hash what landed on disk and
    // compare against the embedded digest; on mismatch delete and
    // report - never leave a half-written or tampered dir in place.
    let on_disk = dir_file_set(&tmp).map_err(|e| fail(format!("re-read: {e}")))?;
    let embedded: std::collections::BTreeSet<String> =
        entry.files.iter().map(|f| f.path.to_string()).collect();
    if on_disk != embedded {
        return Err(fail(format!(
            "bundled plugin '{}': materialized file set does not match embedded registry",
            entry.dir_name
        )));
    }
    let mut pairs: Vec<(&str, String)> = Vec::with_capacity(entry.files.len());
    for f in entry.files {
        match std::fs::read_to_string(tmp.join(f.path)) {
            Ok(content) => pairs.push((f.path, content)),
            Err(e) => {
                return Err(fail(format!("re-read {}: {e}", f.path)));
            }
        }
    }
    let pair_refs: Vec<(&str, &str)> = pairs.iter().map(|(r, c)| (*r, c.as_str())).collect();
    let actual = plugin_hash::canonical_sha256(&pair_refs);
    if actual != entry.sha256 {
        return Err(fail(format!(
            "bundled plugin '{}': sha256 mismatch after materializing (expected {}, got {actual})",
            entry.dir_name, entry.sha256
        )));
    }
    // The target may have appeared while we were writing (concurrent
    // seed): never overwrite - drop the tmp dir and report "kept".
    if target.exists() {
        std::fs::remove_dir_all(&tmp).ok();
        return Ok(None);
    }
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| fail(format!("create {}: {e}", parent.display())))?;
    }
    std::fs::rename(&tmp, &target).map_err(|e| fail(format!("publish: {e}")))?;
    Ok(Some(entry.dir_name.to_string()))
}

/// The set of regular files under `dir`, as `/`-separated relative
/// paths. Any non-regular entry (symlink, socket, ...) is an error - a
/// directory this function just wrote contains only regular files, so
/// anything else fails the seed closed.
fn dir_file_set(dir: &Path) -> Result<std::collections::BTreeSet<String>, String> {
    fn walk(
        dir: &Path,
        root: &Path,
        out: &mut std::collections::BTreeSet<String>,
    ) -> Result<(), String> {
        let entries = std::fs::read_dir(dir).map_err(|e| format!("read {}: {e}", dir.display()))?;
        for entry in entries {
            let entry = entry.map_err(|e| format!("read entry: {e}"))?;
            let ft = entry
                .file_type()
                .map_err(|e| format!("stat {}: {e}", entry.path().display()))?;
            // `file_type()` does not follow symlinks: anything that is
            // not a plain file or dir fails closed here.
            if ft.is_symlink() {
                return Err(format!("unexpected symlink {}", entry.path().display()));
            }
            if ft.is_dir() {
                walk(&entry.path(), root, out)?;
            } else if ft.is_file() {
                let rel = entry
                    .path()
                    .strip_prefix(root)
                    .map_err(|e| format!("relativize: {e}"))?
                    .to_string_lossy()
                    .replace('\\', "/");
                out.insert(rel);
            } else {
                return Err(format!("unexpected file type {}", entry.path().display()));
            }
        }
        Ok(())
    }
    let mut out = std::collections::BTreeSet::new();
    walk(dir, dir, &mut out)?;
    Ok(out)
}

/// Enable or disable a bundled plugin through the `[plugins]` config
/// table - the single enablement state shared by the config file, the
/// dashboard, the TUI, and the agent's `enable_plugin` tool. Works for
/// both tool and hook plugins in the embedded registry: for a bundled
/// plugin the config entry wins over the manifest's own `enabled` flag
/// (see the session's plugin spawn path).
///
/// Only registry names are accepted (`PLUGIN_UNKNOWN_PLUGIN`
/// otherwise) - this is the no-arbitrary-plugin-install boundary.
/// Enabling stamps the registry `kind` and `version` so the entry is
/// self-describing; disabling keeps them and flips the flag. The rest
/// of the config file is preserved (edited as TOML, not re-serialized
/// from the `Config` struct).
pub fn set_bundled_enabled(
    data_dir: &Path,
    name: &str,
    enabled: bool,
) -> Result<(), PantheonError> {
    let info = bundled_plugin_infos()
        .into_iter()
        .find(|p| p.name == name)
        .ok_or_else(|| {
            merr(
                "PLUGIN_UNKNOWN_PLUGIN",
                format!(
                    "'{name}' is not a bundled plugin; only bundled plugins can be toggled here"
                ),
            )
        })?;
    write_plugin_enabled(data_dir, name, info.kind.as_str(), &info.version, enabled)
}

/// Core of [`set_bundled_enabled`]: the TOML-document edit. Split out
/// so tests can drive it without a populated registry.
fn write_plugin_enabled(
    data_dir: &Path,
    name: &str,
    kind: &str,
    version: &str,
    enabled: bool,
) -> Result<(), PantheonError> {
    if !crate::skills_group::skills::valid_slug(name) {
        return Err(merr(
            "PLUGIN_BAD_NAME",
            format!("plugin name {name:?} is not a valid slug"),
        ));
    }
    let path = data_dir.join("config.toml");
    let mut doc: toml::Value = match std::fs::read_to_string(&path) {
        Ok(text) => toml::from_str::<toml::Value>(&text).map_err(|e| {
            merr(
                "PLUGIN_CONFIG_PARSE",
                format!("parse {}: {e}", path.display()),
            )
        })?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            toml::Value::Table(toml::map::Map::new())
        }
        Err(e) => {
            return Err(merr(
                "PLUGIN_CONFIG_READ",
                format!("read {}: {e}", path.display()),
            ));
        }
    };
    let plugins = doc
        .as_table_mut()
        .ok_or_else(|| {
            merr(
                "PLUGIN_CONFIG_PARSE",
                format!("{} is not a TOML table", path.display()),
            )
        })?
        .entry("plugins")
        .or_insert_with(|| toml::Value::Table(toml::map::Map::new()));
    let entry = plugins
        .as_table_mut()
        .ok_or_else(|| {
            merr(
                "PLUGIN_CONFIG_PARSE",
                "config has a non-table [plugins] value".to_string(),
            )
        })?
        .entry(name)
        .or_insert_with(|| toml::Value::Table(toml::map::Map::new()));
    let table = entry.as_table_mut().ok_or_else(|| {
        merr(
            "PLUGIN_CONFIG_PARSE",
            format!("[plugins.{name}] is not a table"),
        )
    })?;
    table.insert("enabled".to_string(), toml::Value::Boolean(enabled));
    if enabled {
        table.insert("kind".to_string(), toml::Value::String(kind.to_string()));
        if !version.is_empty() {
            table.insert(
                "version".to_string(),
                toml::Value::String(version.to_string()),
            );
        }
    }
    let text = toml::to_string_pretty(&doc)
        .map_err(|e| merr("PLUGIN_CONFIG_WRITE", format!("serialize: {e}")))?;
    write_config_atomic(&path, &text)
}

// Bundled-plugin unit tests live in a sibling file to keep this module
// readable; they are compiled in only for `cfg(test)`.
#[cfg(test)]
#[path = "plugins_bundled_tests.rs"]
mod bundled_plugin_tests;

#[cfg(test)]
mod npm_package_tests {
    use super::*;

    #[test]
    fn package_json_opt_in_becomes_a_tool_plugin() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("index.js"), "#!/usr/bin/env node\n").unwrap();
        std::fs::write(
            dir.path().join("package.json"),
            r#"{
              "name": "@acme/pantheon-plugin-echo",
              "version": "1.2.3",
              "description": "echo tool",
              "main": "index.js",
              "pantheon": {
                "tools": [{
                  "name": "echo",
                  "capability": "shell.execute",
                  "description": "echo back",
                  "parameters": {"type":"object","properties":{}}
                }]
              }
            }"#,
        )
        .unwrap();
        let p = load_plugin(dir.path(), PluginLocation::User).expect("npm plugin loads");
        assert_eq!(p.manifest.name, "@acme-pantheon-plugin-echo");
        assert_eq!(p.manifest.version, "1.2.3");
        assert_eq!(p.manifest.runner, "pantheon-runner.sh");
        assert_eq!(p.manifest.capabilities.len(), 1);
        assert_eq!(
            p.manifest.capabilities[0].capability,
            Capability::ShellExecute
        );
        let wrapper = std::fs::read_to_string(dir.path().join("pantheon-runner.sh")).unwrap();
        assert!(wrapper.contains("exec node"));
        assert!(wrapper.contains("index.js"));
    }

    #[test]
    fn package_without_opt_in_is_ignored() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("index.js"), "console.log('x')\n").unwrap();
        std::fs::write(
            dir.path().join("package.json"),
            r#"{"name":"left-pad","version":"1.0.0","main":"index.js"}"#,
        )
        .unwrap();
        assert!(load_plugin(dir.path(), PluginLocation::User).is_none());
    }

    #[test]
    fn package_runner_cannot_escape_the_package() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("index.js"), "").unwrap();
        std::fs::write(
            dir.path().join("package.json"),
            r#"{"name":"pantheon-plugin-x","version":"1","pantheon":{"runner":"../index.js"}}"#,
        )
        .unwrap();
        assert!(load_plugin(dir.path(), PluginLocation::User).is_none());
    }
}

#[cfg(test)]
mod lifecycle_tests {
    use super::*;

    /// A data dir with an empty `plugins/` already in place.
    fn scratch(tag: &str) -> (tempfile::TempDir, PathBuf) {
        let d = tempfile::tempdir().unwrap();
        let dd = d.path().join(tag);
        std::fs::create_dir_all(dd.join("plugins")).unwrap();
        (d, dd)
    }

    #[test]
    fn uninstall_removes_a_third_party_plugin_and_its_config_entry() {
        let (d, dd) = scratch("uninstall");
        let dir = dd.join("plugins").join("acme-tool");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("manifest.yaml"),
            "name: acme-tool\nversion: \"1.0\"\ndescription: x\nenabled: true\n",
        )
        .unwrap();
        std::fs::write(
            dd.join("config.toml"),
            "[model]\nprovider = \"p\"\nmodel = \"m\"\n\n[plugins.acme-tool]\nenabled = true\n",
        )
        .unwrap();

        let gone = uninstall_plugin("acme-tool", &dd, d.path()).unwrap();
        assert!(!gone.exists(), "plugin dir survived: {}", gone.display());
        assert!(!dir.exists());
        let cfg = std::fs::read_to_string(dd.join("config.toml")).unwrap();
        assert!(!cfg.contains("acme-tool"), "config kept the entry: {cfg}");
        assert!(
            cfg.contains("provider = \"p\""),
            "config lost the model section: {cfg}"
        );
    }

    #[test]
    fn uninstall_refuses_a_bundled_plugin() {
        let (d, dd) = scratch("bundled");
        seed_bundled_plugins(&dd).unwrap();
        let err = uninstall_plugin("cf-ops", &dd, d.path()).unwrap_err();
        assert_eq!(err.code, "PLUGIN_BUNDLED");
    }

    #[test]
    fn uninstall_refuses_a_name_that_is_not_installed() {
        let (d, dd) = scratch("absent");
        let err = uninstall_plugin("ghost", &dd, d.path()).unwrap_err();
        assert_eq!(err.code, "PLUGIN_NOT_INSTALLED");
    }

    #[test]
    fn uninstall_refuses_a_name_that_is_not_a_slug() {
        let (d, dd) = scratch("escape");
        let err = uninstall_plugin("../etc", &dd, d.path()).unwrap_err();
        assert_eq!(err.code, "PLUGIN_BAD_NAME");
    }

    #[test]
    fn github_spec_accepts_slug_and_full_url() {
        let spec = parse_github_spec("octo/my-plugin").unwrap();
        assert_eq!(spec.owner, "octo");
        assert_eq!(spec.repo, "my-plugin");
        assert_eq!(spec.url(), "https://github.com/octo/my-plugin");
        let spec = parse_github_spec("https://github.com/octo/my-plugin").unwrap();
        assert_eq!(spec.owner, "octo");
        assert_eq!(spec.repo, "my-plugin");
        let spec = parse_github_spec("https://github.com/octo/my-plugin.git").unwrap();
        assert_eq!(spec.repo, "my-plugin");
        let spec = parse_github_spec("https://github.com/octo/my-plugin/").unwrap();
        assert_eq!(spec.repo, "my-plugin");
    }

    #[test]
    fn github_spec_rejects_anything_that_is_not_owner_repo_or_github() {
        for bad in [
            "",
            "octo",
            "a/b/c",
            "git@github.com:octo/my-plugin",
            "http://github.com/octo/my-plugin",
            "https://gitlab.com/octo/my-plugin",
            "https://github.com/octo/my-plugin/tree/main",
            "https://github.com/octo/my-plugin?x=1",
            "https://user@github.com/octo/my-plugin",
            "../my-plugin",
            ".octo/my-plugin",
            "octo/my-plugin/extra",
        ] {
            let err = parse_github_spec(bad).unwrap_err();
            assert_eq!(err.code, "PLUGIN_BAD_SPEC", "{bad:?} was accepted");
        }
    }

    #[test]
    fn github_spec_rejects_a_repo_name_that_is_not_a_plugin_slug() {
        let err = parse_github_spec("octo/foo.nvim").unwrap_err();
        assert_eq!(err.code, "PLUGIN_BAD_SPEC");
    }

    #[test]
    fn github_install_with_a_bad_spec_touches_nothing() {
        let (_d, dd) = scratch("gh-bad");
        let err = install_github("not-a-spec", &dd).unwrap_err();
        assert_eq!(err.code, "PLUGIN_BAD_SPEC");
        assert!(!dd.join("plugins").join("not-a-spec").exists());
    }

    #[test]
    fn github_install_refuses_an_already_installed_name_without_network() {
        let (_d, dd) = scratch("gh-dup");
        std::fs::create_dir_all(dd.join("plugins").join("my-plugin")).unwrap();
        let err = install_github("octo/my-plugin", &dd).unwrap_err();
        assert_eq!(err.code, "PLUGIN_ALREADY_INSTALLED");
    }

    #[test]
    fn github_update_of_a_missing_plugin_is_not_installed() {
        let (_d, dd) = scratch("gh-update-missing");
        let err = update_github("ghost", &dd).unwrap_err();
        assert_eq!(err.code, "PLUGIN_NOT_INSTALLED");
    }

    #[test]
    fn github_update_of_a_hand_dropped_plugin_says_so() {
        let (_d, dd) = scratch("gh-update-local");
        let dir = dd.join("plugins").join("local-tool");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("manifest.yaml"),
            "name: local-tool\nversion: \"1.0\"\ndescription: x\nenabled: true\n",
        )
        .unwrap();
        let err = update_github("local-tool", &dd).unwrap_err();
        assert_eq!(err.code, "PLUGIN_NOT_GITHUB");
    }

    #[test]
    fn manifest_source_round_trips() {
        let m =
            parse_manifest("name: x\nversion: \"1.0\"\nsource: github:octo/my-plugin\n").unwrap();
        assert_eq!(m.source.as_deref(), Some("github:octo/my-plugin"));
        let m = parse_manifest("name: x\nversion: \"1.0\"\n").unwrap();
        assert_eq!(m.source, None);
    }

    #[test]
    fn forgetting_an_absent_entry_leaves_the_config_alone() {
        let (_d, dd) = scratch("forget");
        std::fs::write(dd.join("config.toml"), "[model]\nprovider = \"p\"\n").unwrap();
        forget_plugin_entry(&dd, "never-installed").unwrap();
        let cfg = std::fs::read_to_string(dd.join("config.toml")).unwrap();
        assert_eq!(cfg, "[model]\nprovider = \"p\"\n");
    }

    /// One test per hardline name: a manifest claiming a capability
    /// Pantheon can never grant is refused at parse time.
    macro_rules! forbidden_capability_test {
        ($name:ident, $token:literal) => {
            #[test]
            fn $name() {
                let text = format!(
                    "name: bad-plugin\nversion: \"1.0\"\ndescription: x\ncapabilities:\n  - name: bad-tool\n    capability: !Other {}\n",
                    $token
                );
                let err = parse_manifest(&text)
                    .expect_err("forbidden capability must be rejected");
                assert_eq!(err.code, "PLUGIN_MANIFEST_FORBIDDEN_CAPABILITY");
                assert!(err.cause.contains($token), "cause: {}", err.cause);
            }
        };
    }
    forbidden_capability_test!(
        manifest_rejects_filesystem_authority,
        "filesystem.authority"
    );
    forbidden_capability_test!(manifest_rejects_config_write, "config.write");
    forbidden_capability_test!(manifest_rejects_policy_write, "policy.write");
    forbidden_capability_test!(manifest_rejects_approval_write, "approval.write");
    forbidden_capability_test!(manifest_rejects_ledger_write, "ledger.write");
    forbidden_capability_test!(manifest_rejects_secrets_raw, "secrets.raw");
    forbidden_capability_test!(manifest_rejects_credentials_export, "credentials.export");
    forbidden_capability_test!(manifest_rejects_prompt_write, "prompt.write");
    forbidden_capability_test!(manifest_rejects_audit_write, "audit.write");
    forbidden_capability_test!(manifest_rejects_shell_forbidden, "shell.forbidden");
    forbidden_capability_test!(manifest_rejects_agent_self_modify, "agent.self_modify");

    #[test]
    fn manifest_accepts_grantable_capabilities() {
        let m = parse_manifest(
            "name: ok-plugin\nversion: \"1.0\"\ndescription: x\ncapabilities:\n  - name: read\n    capability: FilesystemRead\n  - name: run\n    capability: ShellExecute\n",
        )
        .expect("grantable capabilities must parse");
        assert_eq!(m.capabilities.len(), 2);
    }
}
