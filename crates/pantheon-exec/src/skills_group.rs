/// Best-effort warning for skill discovery/seeding: never panics on a
/// closed stderr and feeds the agent log when one is installed.
pub(crate) fn warn_skill(msg: &str) {
    if pantheon_api::logging::installed() {
        pantheon_api::logging::warn("skills", msg);
    } else {
        use std::io::Write as _;
        let _ = writeln!(std::io::stderr(), "{msg}");
    }
}

pub mod skills {
    //! Skill discovery: `SKILL.md` files with YAML frontmatter are the
    //! capability contract (ECC/OpenMausBot pattern). Each skill is a named,
    //! described, self-contained unit the model can list and load.
    //!
    //! Discovery scans these places:
    //!   <data_dir>/skills/<name>/SKILL.md
    //!   <cwd>/.pantheon/skills/<name>/SKILL.md
    //!
    //! Skills are data, not code: the model sees name + description, and
    //! reads the body via a gated tool. Nothing executes at discovery time.
    use pantheon_api::error::{Layer, PantheonError};
    use serde::{Deserialize, Serialize};
    use std::collections::HashMap;
    use std::io::Read as _;
    use std::path::{Path, PathBuf};

    fn serr(code: &str, cause: String) -> PantheonError {
        PantheonError::new(
            code,
            Layer::Execution,
            false,
            cause,
            "check the SKILL.md",
            "",
        )
    }

    /// A skill or plugin name must be a single safe path segment: ASCII
    /// alphanumerics plus `-`/`_`, 1..=64 chars. This rejects `.`, `..`,
    /// `/`, absolute paths, and unicode tricks - anything that could make a
    /// `root.join(name)` escape the skills/plugins directory.
    pub fn valid_slug(s: &str) -> bool {
        let b = s.as_bytes();
        !b.is_empty()
            && b.len() <= 64
            && b.iter()
                .all(|c| c.is_ascii_alphanumeric() || *c == b'-' || *c == b'_')
    }

    fn bad_name(name: &str, what: &str) -> PantheonError {
        serr(
            "SKILL_BAD_NAME",
            format!("{what} {name:?}: names must match [a-zA-Z0-9_-]{{1,64}}"),
        )
    }

    /// Refuse to import over an existing skill. An imported bundle whose
    /// name collides with a bundled/user skill must not replace the
    /// trusted copy; there is no implicit update path (uninstall first,
    /// explicitly). Any existing entry counts, including a dangling
    /// symlink.
    fn ensure_skill_absent(data_dir: &Path, name: &str) -> Result<PathBuf, PantheonError> {
        if !valid_slug(name) {
            return Err(bad_name(name, "skill name"));
        }
        let dest = data_dir.join("skills").join(name);
        if std::fs::symlink_metadata(&dest).is_ok() {
            return Err(serr(
                "SKILL_EXISTS",
                format!(
                    "skill '{name}' already exists at {}; refusing to overwrite it (uninstall it first to replace it)",
                    dest.display()
                ),
            ));
        }
        Ok(dest)
    }

    /// Stage an import outside the skills root, scan-gate the staged
    /// tree, and only then publish by rename. A blocked or failed gate
    /// leaves nothing in `<data_dir>/skills`, and gate errors
    /// propagate instead of being discarded. Returns the dest dir.
    fn publish_staged(
        data_dir: &Path,
        name: &str,
        write: impl FnOnce(&Path) -> Result<(), PantheonError>,
    ) -> Result<PathBuf, PantheonError> {
        let dest = ensure_skill_absent(data_dir, name)?;
        let skills_root = data_dir.join("skills");
        std::fs::create_dir_all(&skills_root).map_err(|e| {
            serr(
                "SKILL_IMPORT_IO",
                format!("create {}: {e}", skills_root.display()),
            )
        })?;
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let staging_root = data_dir.join(".skill-import-staging");
        std::fs::create_dir_all(&staging_root).map_err(|e| {
            serr(
                "SKILL_IMPORT_IO",
                format!("create {}: {e}", staging_root.display()),
            )
        })?;
        let staging = staging_root.join(format!(
            "{name}-{}-{}-{nonce:x}",
            std::process::id(),
            SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir(&staging).map_err(|e| {
            serr(
                "SKILL_IMPORT_IO",
                format!("create {}: {e}", staging.display()),
            )
        })?;
        let staged = (|| -> Result<(), PantheonError> {
            write(&staging)?;
            match crate::skills_group::skills_scan::gate_skill_dir(data_dir, name, &staging)? {
                crate::skills_group::skills_scan::GateOutcome::Blocked(reason) => Err(serr(
                    "SKILL_SCAN_BLOCKED",
                    format!("skill '{name}' blocked by scan gate: {reason}"),
                )),
                _ => Ok(()),
            }
        })();
        if let Err(e) = staged {
            let _ = std::fs::remove_dir_all(&staging);
            return Err(e);
        }
        // Re-check absence at publish time: a skill that appeared while
        // staging/scanning must not be clobbered by the rename.
        if let Err(e) = ensure_skill_absent(data_dir, name) {
            let _ = std::fs::remove_dir_all(&staging);
            let _ = crate::skills_group::skills_scan::clear_skill_quarantine(data_dir, name);
            return Err(e);
        }
        std::fs::rename(&staging, &dest).map_err(|e| {
            let _ = std::fs::remove_dir_all(&staging);
            serr(
                "SKILL_IMPORT_IO",
                format!("publish {} -> {}: {e}", staging.display(), dest.display()),
            )
        })?;
        Ok(dest)
    }

    /// Cap for any single HTTP response body during skill import.
    pub const MAX_HTTP_BYTES: u64 = 10 * 1024 * 1024; // 10 MiB
    /// Cap for the total inflated bytes of one imported bundle (ZIP or tree).
    pub const MAX_BUNDLE_BYTES: u64 = 50 * 1024 * 1024; // 50 MiB
    /// Cap for the number of entries in a skill ZIP (zip-bomb guard).
    pub const MAX_ZIP_ENTRIES: usize = 1000;
    /// Cap for one SKILL.md read during discovery/body load. The largest
    /// bundled SKILL.md is ~32 KiB; 1 MiB is generous headroom while a
    /// planted multi-GB file in a skill root cannot OOM session start.
    pub const MAX_SKILL_MD_BYTES: u64 = 1024 * 1024;
    /// Cap for the YAML frontmatter block itself.
    pub const MAX_FRONTMATTER_BYTES: usize = 64 * 1024;

    /// Read a file as UTF-8 with a hard byte cap (reads cap+1 to detect
    /// overflow without buffering the whole file).
    fn read_capped_string(path: &Path, cap: u64) -> Result<String, PantheonError> {
        let file = std::fs::File::open(path)
            .map_err(|e| serr("SKILL_READ", format!("{}: {e}", path.display())))?;
        let mut buf = Vec::new();
        file.take(cap + 1)
            .read_to_end(&mut buf)
            .map_err(|e| serr("SKILL_READ", format!("{}: {e}", path.display())))?;
        if buf.len() as u64 > cap {
            return Err(serr(
                "SKILL_TOO_LARGE",
                format!("{}: exceeds {} KiB cap", path.display(), cap / 1024),
            ));
        }
        String::from_utf8(buf).map_err(|e| serr("SKILL_READ", format!("{}: {e}", path.display())))
    }

    /// Read a ureq response body with the shared byte cap, tolerating
    /// servers that close TLS without `close_notify`
    /// (see [`crate::tools_group::http::read_body_capped`]). Transport failures get a
    /// clean message via [`crate::tools_group::http::fetch_error_message`] - no raw
    /// rustls internals leak into API error bodies.
    fn read_http_body(
        resp: ureq::http::Response<ureq::Body>,
        what: &str,
    ) -> Result<Vec<u8>, PantheonError> {
        let bytes =
            crate::tools_group::http::read_body_capped(resp, MAX_HTTP_BYTES).map_err(|e| {
                serr(
                    "SKILL_FETCH_BODY",
                    crate::tools_group::http::fetch_error_message(what, &e.to_string()),
                )
            })?;
        if bytes.len() as u64 > MAX_HTTP_BYTES {
            return Err(serr(
                "SKILL_FETCH_TOO_LARGE",
                format!("{what}: exceeds {} MiB cap", MAX_HTTP_BYTES / (1024 * 1024)),
            ));
        }
        Ok(bytes)
    }

    /// Clean user-facing message for a ureq call failure (DNS, TLS, refused).
    fn fetch_call_error(what: &str, e: &ureq::Error) -> PantheonError {
        serr(
            "SKILL_FETCH",
            crate::tools_group::http::fetch_error_message(what, &e.to_string()),
        )
    }

    /// Limits for inflating a skill ZIP. `unzip_skill` uses the defaults;
    /// tests pass tighter limits via `unzip_skill_with_limits`.
    #[derive(Debug, Clone, Copy)]
    pub struct ZipLimits {
        pub max_entries: usize,
        pub max_total_bytes: u64,
    }

    const DEFAULT_ZIP_LIMITS: ZipLimits = ZipLimits {
        max_entries: MAX_ZIP_ENTRIES,
        max_total_bytes: MAX_BUNDLE_BYTES,
    };

    /// Resolve `--sub DIR` under the cloned temp dir. Rejects absolute paths
    /// and `..` components, then proves containment via canonicalization.
    /// Extracted so the traversal checks are unit-testable without a clone.
    fn resolve_repo_subpath(tmp: &Path, subpath: Option<&str>) -> Result<PathBuf, PantheonError> {
        let Some(s) = subpath.filter(|s| !s.is_empty()) else {
            return Ok(tmp.to_path_buf());
        };
        let p = Path::new(s);
        if p.is_absolute()
            || p.components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Err(serr(
                "SKILL_BAD_SUBPATH",
                format!("subpath {s:?} must be a relative path without '..'"),
            ));
        }
        let root = tmp.join(p);
        let canon_tmp = tmp.canonicalize().map_err(|e| {
            serr(
                "SKILL_REPO_TMP",
                format!("canonicalize {}: {e}", tmp.display()),
            )
        })?;
        let canon_root = root.canonicalize().map_err(|_| {
            serr(
                "SKILL_BAD_SUBPATH",
                format!("subpath {s:?} does not exist inside the cloned repo"),
            )
        })?;
        if !canon_root.starts_with(&canon_tmp) {
            return Err(serr(
                "SKILL_BAD_SUBPATH",
                format!("subpath {s:?} escapes the cloned repo"),
            ));
        }
        Ok(root)
    }

    /// Validate a Hermes repo path (`skills/creative/claude-design`): relative,
    /// no `..` components. The path is interpolated into GitHub API URLs, so a
    /// `..` here would walk the API path, and it later seeds bundle structure.
    fn check_repo_path(path: &str) -> Result<String, PantheonError> {
        let p = path.trim_matches('/');
        let rel = Path::new(p);
        if p.is_empty()
            || rel.is_absolute()
            || rel
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Err(serr(
                "SKILL_HERMES_PATH",
                format!("unsafe repo path: {path:?}"),
            ));
        }
        Ok(p.to_string())
    }

    /// Parsed frontmatter of one skill.
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct SkillMeta {
        pub name: String,
        #[serde(default)]
        pub description: String,
        /// Origin tag for provenance (e.g. "bundled", "user", catalog name).
        #[serde(default)]
        pub origin: String,
        /// Executables declared in frontmatter (`exec:`). Empty for skills
        /// that are pure instructions.
        #[serde(default)]
        pub exec: Vec<SkillExec>,
        /// Skill names this skill depends on. Empty means no dependencies.
        #[serde(default)]
        pub dependencies: Vec<String>,
    }

    /// Name of the agent tool that runs skill-declared executables. Shared
    /// with pantheon-runtime so Plan-mode gating and timeline attribution
    /// key on one constant instead of a string literal in two crates.
    pub const SKILL_EXEC_TOOL_NAME: &str = "skill_exec";

    /// Default `timeout_secs` for a declared executable.
    pub const SKILL_EXEC_DEFAULT_TIMEOUT_SECS: u64 = 60;
    /// Hard ceiling for `timeout_secs`: larger values are a parse error.
    pub const SKILL_EXEC_MAX_TIMEOUT_SECS: u64 = 600;

    /// Runtime that executes a skill's declared executable.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "lowercase")]
    pub enum SkillExecRuntime {
        Shell,
        Python3,
        Node,
        Npx,
    }

    /// Declared side-effect class of a skill executable.
    ///
    /// Defaults to `write` (fail closed): a skill that forgets the field is
    /// treated as mutating, so Plan mode blocks it and the capability gate
    /// demands `ShellExecute`. `npx` is always forced to `write` - it fetches
    /// and runs remote code, so a `read` declaration on it is not honored.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "lowercase")]
    pub enum SkillExecSideEffects {
        Read,
        Write,
    }

    impl SkillExecSideEffects {
        pub fn as_str(self) -> &'static str {
            match self {
                SkillExecSideEffects::Read => "read",
                SkillExecSideEffects::Write => "write",
            }
        }
    }

    /// One executable a skill declares in frontmatter (`exec:`).
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct SkillExec {
        /// Kebab-case slug, `[a-z0-9-]{1,64}`.
        pub name: String,
        #[serde(default)]
        pub description: String,
        /// Script path relative to the skill dir (shell/python3/node), or an
        /// npx package spec when `runtime: npx`.
        pub command: String,
        /// Usage hint shown to the agent (e.g. `"<youtube-url>"`).
        #[serde(default)]
        pub args: String,
        pub runtime: SkillExecRuntime,
        pub side_effects: SkillExecSideEffects,
        /// Wall-clock budget, 1..=600 seconds.
        pub timeout_secs: u64,
        /// Declared network need (`network: true` in frontmatter): the
        /// run asks for `shell.network` without the model having to
        /// remember `network: true` per call, and the approval card
        /// shows it because the capability is required either way.
        #[serde(default)]
        pub network: bool,
        /// Declared writable state (`writable: true`): a per-skill work
        /// dir under the data dir is bound writable (the skill dir
        /// itself stays read-only); `${PANTHEON_SKILL_WORK}` in args
        /// expands to it.
        #[serde(default)]
        pub writable: bool,
    }

    /// What the agent sees for one declared executable: the invocable
    /// surface (`[{name, description, args, side_effects}]`), without the
    /// script path (an implementation detail, not a prompt detail).
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct SkillExecSummary {
        pub name: String,
        pub description: String,
        pub args: String,
        pub side_effects: SkillExecSideEffects,
    }

    impl SkillMeta {
        /// Executables the agent can invoke via `skill_exec`, in declaration
        /// order.
        pub fn executables(&self) -> Vec<SkillExecSummary> {
            self.exec
                .iter()
                .map(|e| SkillExecSummary {
                    name: e.name.clone(),
                    description: e.description.clone(),
                    args: e.args.clone(),
                    side_effects: e.side_effects,
                })
                .collect()
        }
    }

    /// Executable slug: `[a-z0-9-]{1,64}`. Deliberately stricter than skill
    /// slugs (lowercase only, no `_`): the name becomes part of tool-call
    /// routing, so it stays lowercase kebab-case by contract.
    pub fn valid_exec_name(s: &str) -> bool {
        let b = s.as_bytes();
        !b.is_empty()
            && b.len() <= 64
            && b.iter()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
    }

    /// Validate an npx package spec: `^[a-z0-9][a-z0-9._/-]*(@[a-z0-9._-]+)?$`.
    ///
    /// Rejects URLs and shell metacharacters; an optional `@scope/name` is
    /// accepted. The spec is passed to
    /// `npx` as a single argv element (never shell-interpolated), but npx
    /// itself resolves it over the network, so the accepted shape stays
    /// narrow on purpose.
    pub fn valid_npx_spec(spec: &str) -> bool {
        fn name_char(c: char) -> bool {
            c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '/' | '-')
        }
        fn version_char(c: char) -> bool {
            c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-')
        }
        fn tight_segment(s: &str) -> bool {
            let mut chars = s.chars();
            let Some(first) = chars.next() else {
                return false;
            };
            (first.is_ascii_lowercase() || first.is_ascii_digit()) && chars.all(name_char)
        }
        // Optional scope: @scope/name - the canonical scoped-package form
        // (`npx -y @scope/cli`).
        let rest = match spec.strip_prefix('@') {
            Some(after_at) => match after_at.split_once('/') {
                Some((scope, name)) if tight_segment(scope) => name,
                _ => return false,
            },
            None => spec,
        };
        // Optional @version suffix (split_once on the FIRST @ would break
        // @scope - but the scope was stripped above, so the first @ here is
        // the version separator).
        let (name, version) = match rest.split_once('@') {
            Some((n, v)) => (n, Some(v)),
            None => (rest, None),
        };
        // The name may contain /subpath: every segment tight, none empty.
        if name.is_empty() || !name.split('/').all(tight_segment) {
            return false;
        }
        match version {
            None => true,
            Some(v) => !v.is_empty() && v.chars().all(version_char),
        }
    }

    /// Validate a script `command` for shell/python3/node: a relative path
    /// with no `..`, no absolute path, no empty segments. This is the
    /// parse-time string check; invocation re-proves containment via
    /// canonicalization because the skill dir may be user-writable.
    fn check_script_path(command: &str) -> Result<(), &'static str> {
        if command.is_empty() {
            return Err("empty command");
        }
        if command.contains('\0') {
            return Err("NUL byte in command");
        }
        if command.starts_with('/') {
            return Err("absolute path");
        }
        if command.contains('\\') {
            return Err("backslash in command");
        }
        for seg in command.split('/') {
            if seg.is_empty() {
                return Err("empty path segment");
            }
            if seg == ".." {
                return Err("'..' segment");
            }
            if seg == "." {
                return Err("'.' segment");
            }
        }
        Ok(())
    }

    /// One raw `exec:` entry straight from YAML. `parse_skill` converts each
    /// of these with [`SkillExec::validate`], which names the skill and the
    /// entry in every error - a bare serde derive on the final struct would
    /// only say "unknown variant", losing which executable of which skill
    /// broke.
    #[derive(Debug, Deserialize)]
    struct SkillExecRaw {
        name: Option<String>,
        #[serde(default)]
        description: String,
        command: Option<String>,
        #[serde(default)]
        args: String,
        #[serde(default)]
        runtime: Option<String>,
        #[serde(default)]
        side_effects: Option<String>,
        #[serde(default)]
        timeout_secs: Option<u64>,
        #[serde(default)]
        network: bool,
        #[serde(default)]
        writable: bool,
    }

    /// Frontmatter shape before `exec:` entries are validated.
    #[derive(Debug, Deserialize)]
    struct SkillMetaRaw {
        name: String,
        #[serde(default)]
        description: String,
        #[serde(default)]
        origin: String,
        #[serde(default)]
        exec: Vec<SkillExecRaw>,
        #[serde(default)]
        dependencies: Vec<String>,
    }

    impl SkillExec {
        /// Validate one raw `exec:` entry. Every failure is `SKILL_BAD_EXEC`
        /// naming the skill and the entry index, so `skills doctor` points at
        /// the exact declaration.
        fn validate(skill: &str, index: usize, raw: SkillExecRaw) -> Result<Self, PantheonError> {
            let entry = format!("skill '{skill}', entry {index}");
            let name = raw.name.unwrap_or_default();
            if !valid_exec_name(&name) {
                return Err(serr(
                    "SKILL_BAD_EXEC",
                    format!("{entry}: name {name:?} must match [a-z0-9-]{{1,64}}"),
                ));
            }
            let at = format!("{entry} '{name}'");
            let runtime = match raw.runtime.as_deref().unwrap_or("shell") {
                "shell" => SkillExecRuntime::Shell,
                "python3" => SkillExecRuntime::Python3,
                "node" => SkillExecRuntime::Node,
                "npx" => SkillExecRuntime::Npx,
                other => {
                    return Err(serr(
                        "SKILL_BAD_EXEC",
                        format!(
                            "{at}: unknown runtime {other:?} (expected shell|python3|node|npx)"
                        ),
                    ));
                }
            };
            // npx fetches and runs remote code: always a write side-effect,
            // even if the declaration claims `read`.
            let side_effects = if runtime == SkillExecRuntime::Npx {
                SkillExecSideEffects::Write
            } else {
                match raw.side_effects.as_deref().unwrap_or("write") {
                    "read" => SkillExecSideEffects::Read,
                    "write" => SkillExecSideEffects::Write,
                    other => {
                        return Err(serr(
                            "SKILL_BAD_EXEC",
                            format!("{at}: unknown side_effects {other:?} (expected read|write)"),
                        ));
                    }
                }
            };
            let command = raw.command.unwrap_or_default();
            if runtime == SkillExecRuntime::Npx {
                if !valid_npx_spec(&command) {
                    return Err(serr(
                        "SKILL_BAD_EXEC",
                        format!(
                            "{at}: npx command {command:?} is not a plain package spec \
                         (no URLs, no scopes, no shell metacharacters)"
                        ),
                    ));
                }
            } else if let Err(reason) = check_script_path(&command) {
                return Err(serr(
                    "SKILL_BAD_EXEC",
                    format!("{at}: unsafe script path {command:?}: {reason}"),
                ));
            }
            let timeout_secs = raw.timeout_secs.unwrap_or(SKILL_EXEC_DEFAULT_TIMEOUT_SECS);
            if timeout_secs == 0 || timeout_secs > SKILL_EXEC_MAX_TIMEOUT_SECS {
                return Err(serr(
                "SKILL_BAD_EXEC",
                format!(
                    "{at}: timeout_secs {timeout_secs} out of range 1..={SKILL_EXEC_MAX_TIMEOUT_SECS}"
                ),
            ));
            }
            Ok(SkillExec {
                name,
                description: raw.description,
                command,
                args: raw.args,
                runtime,
                side_effects,
                timeout_secs,
                network: raw.network,
                writable: raw.writable,
            })
        }
    }

    /// Where a resolved executable runs from.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum SkillExecTarget {
        /// Canonical script path, proven inside the skill dir.
        Script(PathBuf),
        /// Validated npx package spec (re-checked at invocation; no path).
        Npx(String),
    }

    /// Resolve a skill executable to its target, proving confinement.
    ///
    /// For shell/python3/node the script path is canonicalized and must stay
    /// inside the skill dir - this defeats `..` tricks that survived the
    /// parse-time string check and symlinks pointing outside the dir (the
    /// skill dir may be user-writable, so the check runs at invocation, not
    /// just at parse). For npx the package spec is re-validated.
    pub fn resolve_skill_exec_target(
        skill: &Skill,
        exec: &SkillExec,
    ) -> Result<SkillExecTarget, PantheonError> {
        let who = format!("skill '{}', executable '{}'", skill.meta.name, exec.name);
        if exec.runtime == SkillExecRuntime::Npx {
            if !valid_npx_spec(&exec.command) {
                return Err(serr(
                    "SKILL_EXEC_NPX",
                    format!("{who}: invalid npx package spec {:?}", exec.command),
                ));
            }
            return Ok(SkillExecTarget::Npx(exec.command.clone()));
        }
        // The skill dir comes from discovery metadata (`Skill.dir`), not from
        // re-deriving it here, so there is one source of truth. It is
        // canonicalized below, which also resolves the `dir` itself when the
        // skills root is a symlink.
        let dir = skill_dir(skill);
        if dir.as_os_str().is_empty() {
            return Err(serr(
                "SKILL_EXEC_DIR",
                format!("{who}: skill has no directory"),
            ));
        }
        let canon_dir = dir.canonicalize().map_err(|e| {
            serr(
                "SKILL_EXEC_DIR",
                format!("{who}: canonicalize {}: {e}", dir.display()),
            )
        })?;
        let joined = canon_dir.join(&exec.command);
        // canonicalize resolves symlinks: a symlink inside the skill dir
        // pointing outside fails the containment check below.
        let canon = joined.canonicalize().map_err(|e| {
            serr(
                "SKILL_EXEC_SCRIPT",
                format!("{who}: canonicalize {}: {e}", joined.display()),
            )
        })?;
        if !canon.starts_with(&canon_dir) {
            return Err(serr(
                "SKILL_EXEC_ESCAPE",
                format!("{who}: script escapes the skill dir"),
            ));
        }
        if !canon.is_file() {
            return Err(serr(
                "SKILL_EXEC_SCRIPT",
                format!("{who}: not a file: {}", canon.display()),
            ));
        }
        Ok(SkillExecTarget::Script(canon))
    }

    /// Find a skill by name and one of its declared executables by name.
    pub fn find_skill_exec<'a>(
        skills: &'a [Skill],
        skill: &str,
        name: &str,
    ) -> Result<(&'a Skill, &'a SkillExec), PantheonError> {
        let s = skills
            .iter()
            .find(|s| s.meta.name == skill)
            .ok_or_else(|| serr("SKILL_UNKNOWN", format!("no skill named '{skill}'")))?;
        let e = s.meta.exec.iter().find(|e| e.name == name).ok_or_else(|| {
            serr(
                "SKILL_UNKNOWN_EXEC",
                format!("skill '{skill}' has no executable named '{name}'"),
            )
        })?;
        Ok((s, e))
    }

    /// Parse `skill_exec` tool args: `{skill, name, args?}`. `args` defaults
    /// to `[]` and must be an array of strings when present.
    pub fn parse_skill_exec_args(
        args: &str,
    ) -> Result<(String, String, Vec<String>), PantheonError> {
        let v: serde_json::Value = if args.trim().is_empty() {
            serde_json::json!({})
        } else {
            serde_json::from_str(args)
                .map_err(|e| serr("TOOL_BAD_ARGS", format!("invalid JSON args: {e}")))?
        };
        let str_arg = |key: &str| {
            v.get(key)
                .and_then(|x| x.as_str())
                .map(str::to_string)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| serr("TOOL_BAD_ARGS", format!("missing string arg '{key}'")))
        };
        let skill = str_arg("skill")?;
        let name = str_arg("name")?;
        let exec_args = match v.get("args") {
            None => Vec::new(),
            Some(a) => a
                .as_array()
                .ok_or_else(|| {
                    serr(
                        "TOOL_BAD_ARGS",
                        "'args' must be an array of strings".to_string(),
                    )
                })?
                .iter()
                .map(|x| {
                    x.as_str().map(str::to_string).ok_or_else(|| {
                        serr(
                            "TOOL_BAD_ARGS",
                            "'args' must be an array of strings".to_string(),
                        )
                    })
                })
                .collect::<Result<Vec<_>, _>>()?,
        };
        Ok((skill, name, exec_args))
    }

    /// True when a `skill_exec` call must be treated as mutating for
    /// Plan-mode gating: every resolved executable counts, whatever its
    /// declared side effects say. The declaration is author-controlled,
    /// and executing skill code is itself the mutation surface - a
    /// read-declared script can write, spawn, and exfiltrate. An
    /// unresolvable call also counts (fail closed: it errors at
    /// execution, but Plan mode must not wave it through as "read-only"
    /// first).
    pub fn skill_exec_call_is_mutating(_skills: &[Skill], _args: &str) -> bool {
        // Every `skill_exec` call executes code, so every call counts -
        // resolving the declaration first would only reintroduce the
        // trust hole this function exists to close.
        true
    }

    /// The `skill` argument of a `skill_exec` call, for timeline attribution.
    pub fn skill_exec_skill_arg(args: &str) -> Option<String> {
        parse_skill_exec_args(args).ok().map(|(s, _, _)| s)
    }

    /// One discovered skill: metadata plus where its body lives.
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct Skill {
        pub meta: SkillMeta,
        /// Absolute path to the SKILL.md file.
        pub path: PathBuf,
        /// Absolute path to the skill's directory (parent of SKILL.md).
        ///
        /// Third-party skills invoke bundled scripts through prose
        /// (`${CLAUDE_SKILL_DIR}/scripts/...`); the agent expands the
        /// placeholder to this dir and runs them via the regular exec tool.
        /// `skill_exec` only covers `exec:`-declared entries.
        #[serde(default)]
        pub dir: PathBuf,
    }

    /// Absolute directory of a skill: the `dir` discovery field, falling back
    /// to the SKILL.md parent for metadata deserialized before the field
    /// existed.
    pub fn skill_dir(skill: &Skill) -> PathBuf {
        if skill.dir.as_os_str().is_empty() {
            skill
                .path
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_default()
        } else {
            skill.dir.clone()
        }
    }

    /// Parse frontmatter + body from a SKILL.md. Frontmatter is `---` fenced
    /// YAML at the very top. Missing frontmatter is an error; an empty body
    /// is fine.
    pub fn parse_skill(raw: &str, path: &Path) -> Result<Skill, PantheonError> {
        let rest = raw.strip_prefix("---").ok_or_else(|| {
            serr(
                "SKILL_NO_FRONTMATTER",
                format!("{}: no frontmatter block", path.display()),
            )
        })?;
        let end = rest.find("\n---").ok_or_else(|| {
            serr(
                "SKILL_NO_FRONTMATTER",
                format!("{}: frontmatter not closed", path.display()),
            )
        })?;
        let yaml = &rest[..end];
        if yaml.len() > MAX_FRONTMATTER_BYTES {
            return Err(serr(
                "SKILL_BAD_FRONTMATTER",
                format!(
                    "{}: frontmatter exceeds {} KiB cap",
                    path.display(),
                    MAX_FRONTMATTER_BYTES / 1024
                ),
            ));
        }
        // YAML anchors/aliases/merge keys are an expansion primitive
        // (alias bombs expand far past the input size inside the parser,
        // before any count cap can run) and no legitimate skill
        // frontmatter needs them. Reject the syntax outright. Quoted
        // spans are stripped per line first so a description that merely
        // mentions `*word` in quotes is not a false positive.
        for line in yaml.lines() {
            let mut stripped = String::with_capacity(line.len());
            let mut quote: Option<char> = None;
            for ch in line.chars() {
                match quote {
                    Some(q) if ch == q => quote = None,
                    Some(_) => {}
                    None if ch == '"' || ch == '\'' => quote = Some(ch),
                    None => stripped.push(ch),
                }
            }
            // Anchor/alias only counts in node position: preceded by
            // `:`/`-`/`[`/`{`/`,` (modulo spaces) and followed by space,
            // end of line, or a flow delimiter. `*emphasis*` in prose
            // fails the follow check and stays legal.
            let chars: Vec<char> = stripped.chars().collect();
            let alias_token = chars.iter().enumerate().any(|(i, &c)| {
                if c != '&' && c != '*' {
                    return false;
                }
                let prev = chars[..i].iter().rev().find(|p| !p.is_whitespace());
                if !matches!(prev, Some(':' | '-' | '[' | '{' | ',')) {
                    return false;
                }
                let mut j = i + 1;
                while j < chars.len()
                    && (chars[j].is_ascii_alphanumeric() || chars[j] == '_' || chars[j] == '-')
                {
                    j += 1;
                }
                j > i + 1 && matches!(chars.get(j), None | Some(' ' | '\t' | ',' | ']' | '}'))
            });
            if alias_token || stripped.contains("<<:") {
                return Err(serr(
                    "SKILL_BAD_FRONTMATTER",
                    format!(
                        "{}: YAML anchors, aliases and merge keys are not allowed in skill frontmatter",
                        path.display()
                    ),
                ));
            }
        }
        let raw_meta: SkillMetaRaw = serde_yaml::from_str(yaml)
            .map_err(|e| serr("SKILL_BAD_FRONTMATTER", format!("{}: {e}", path.display())))?;
        if raw_meta.name.trim().is_empty() {
            return Err(serr(
                "SKILL_NO_NAME",
                format!("{}: frontmatter has no name", path.display()),
            ));
        }
        // Validate every `exec:` entry with the skill name in scope, so each
        // rejection names the skill and the entry. A single bad entry fails
        // the whole skill: a half-declared executable is worse than none.
        let mut exec = Vec::with_capacity(raw_meta.exec.len());
        for (i, e) in raw_meta.exec.into_iter().enumerate() {
            exec.push(SkillExec::validate(&raw_meta.name, i, e)?);
        }
        let mut meta = SkillMeta {
            name: raw_meta.name,
            description: raw_meta.description,
            origin: raw_meta.origin,
            exec,
            dependencies: raw_meta.dependencies.clone(),
        };
        if meta.origin.is_empty() {
            meta.origin = "user".into();
        }
        let dir = path.parent().map(Path::to_path_buf).unwrap_or_default();
        Ok(Skill {
            meta,
            path: path.to_path_buf(),
            dir,
        })
    }

    /// Load one skill from a SKILL.md path. Broken skills are skipped (None).
    ///
    /// Silent on purpose. This runs during every session start across every
    /// cross-tool skill root, so a single malformed third-party SKILL.md would
    /// otherwise print a line into the middle of unrelated CLI output. Callers
    /// that need to report a broken skill use `parse_skill` directly, which is
    /// what `skills doctor` does.
    pub fn load_skill(path: &Path) -> Option<Skill> {
        let raw = read_capped_string(path, MAX_SKILL_MD_BYTES).ok()?;
        parse_skill(&raw, path).ok()
    }

    /// Read a skill's full markdown body (frontmatter stripped).
    pub fn skill_body(skill: &Skill) -> Result<String, PantheonError> {
        let raw = read_capped_string(&skill.path, MAX_SKILL_MD_BYTES)?;
        let rest = raw.strip_prefix("---").unwrap_or(&raw);
        match rest.find("\n---") {
            Some(end) => Ok(rest[end + 4..].trim_start().to_string()),
            None => Ok(raw),
        }
    }

    /// One way a skill body fails the intent contract. The contract is the
    /// authoring standard, not a runtime gate: a skill that misses sections
    /// still runs, it is just flagged so it can be fixed.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct AnatomyIssue {
        /// the required section this issue is about
        pub section: &'static str,
        /// what is wrong, phrased for the author
        pub problem: String,
    }

    /// Check the intent anatomy of a skill body. Required:
    ///   `## Ideal State`   - at least two testable outcomes
    ///   `## Anti-criteria` - at least one "must never happen" bullet
    /// This is the LifeOS intent standard, adapted: it tells the model what
    /// done looks like and what must never happen, without scripting how to
    /// think. Bodies without the sections are still valid skills.
    pub fn check_anatomy(body: &str) -> Vec<AnatomyIssue> {
        let mut ideal: Option<usize> = None;
        let mut anti: Option<usize> = None;
        let mut section: Option<&'static str> = None;
        for line in body.lines() {
            let trimmed = line.trim();
            if let Some(heading) = trimmed.strip_prefix("## ") {
                let h = heading.trim().to_ascii_lowercase();
                section = if h == "ideal state" {
                    ideal.get_or_insert(0);
                    Some("Ideal State")
                } else if h == "anti-criteria" || h == "anti criteria" {
                    anti.get_or_insert(0);
                    Some("Anti-criteria")
                } else {
                    None
                };
                continue;
            }
            if trimmed.starts_with("###") {
                continue;
            }
            let is_bullet = trimmed.starts_with("- ")
                || trimmed.starts_with("* ")
                || trimmed.starts_with("+ ")
                || trimmed
                    .split_once(". ")
                    .is_some_and(|(n, _)| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()));
            if !is_bullet {
                continue;
            }
            match section {
                Some("Ideal State") => *ideal.get_or_insert(0) += 1,
                Some("Anti-criteria") => *anti.get_or_insert(0) += 1,
                _ => {}
            }
        }
        let mut out = Vec::new();
        match ideal {
            None => out.push(AnatomyIssue {
                section: "Ideal State",
                problem: "missing: add `## Ideal State` with at least two testable outcomes".into(),
            }),
            Some(n) if n < 2 => out.push(AnatomyIssue {
                section: "Ideal State",
                problem: format!("needs at least two testable outcomes (found {n})"),
            }),
            _ => {}
        }
        match anti {
            None => out.push(AnatomyIssue {
                section: "Anti-criteria",
                problem: "missing: add `## Anti-criteria` naming what must never happen".into(),
            }),
            Some(0) => out.push(AnatomyIssue {
                section: "Anti-criteria",
                problem: "needs at least one \"must never happen\" bullet".into(),
            }),
            _ => {}
        }
        out
    }

    /// `check_anatomy` over an installed skill. An unreadable body is an
    /// issue of its own; discovery already dropped unparseable files, so this
    /// only catches a file deleted or chmod'ed after discovery.
    ///
    /// Intent anatomy is a Pantheon authoring standard, so it only applies
    /// to Pantheon bundled skills (`origin: bundled`). External skills
    /// discovered in other harnesses' folders are not Pantheon's to grade:
    /// they carry no Ideal State requirement and are never flagged, counted,
    /// or warned for missing it.
    pub fn anatomy_issues(skill: &Skill) -> Vec<AnatomyIssue> {
        if skill.meta.origin != "bundled" {
            return Vec::new();
        }
        match skill_body(skill) {
            Ok(body) => check_anatomy(&body),
            Err(e) => vec![AnatomyIssue {
                section: "body",
                problem: format!("unreadable: {}", e.cause),
            }],
        }
    }

    /// Where a skill was discovered from. Carried as provenance.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    pub enum SkillSource {
        /// <data_dir>/skills or <cwd>/.pantheon/skills
        Pantheon,
        /// ~/.hermes/skills or a Hermes plugin's skills/ subdir
        Hermes,
        /// ~/.openclaw/skills
        OpenClaw,
        /// <cwd>/.agents/skills (Claude Code convention)
        Agents,
        /// <cwd>/.claude/skills (Claude convention)
        Claude,
        /// ~/.codex/skills/.system/ (Codex system skills; dot-dir root)
        Codex,
        /// ~/.omp/agent/skills/ (OMP native skills)
        Omp,
        /// ~/.claude/skills (user-level Claude skills)
        ClaudeUser,
        /// ~/.config/opencode/skills or <cwd>/.opencode/skills
        /// (OpenCode native skills, opencode.ai/docs/skills)
        OpenCode,
        /// ~/.cline/skills, <cwd>/.cline/skills or
        /// <cwd>/.clinerules/skills (Cline native skills,
        /// docs.cline.bot/customization/skills)
        Cline,
        /// Some other directory the user pointed us at
        External,
    }

    impl SkillSource {
        pub fn tag(self) -> &'static str {
            match self {
                SkillSource::Pantheon => "pantheon",
                SkillSource::Hermes => "hermes",
                SkillSource::OpenClaw => "openclaw",
                SkillSource::Agents => "agents",
                SkillSource::Claude => "claude",
                SkillSource::Codex => "codex",
                SkillSource::Omp => "omp",
                SkillSource::ClaudeUser => "claude-user",
                SkillSource::OpenCode => "opencode",
                SkillSource::Cline => "cline",
                SkillSource::External => "external",
            }
        }
    }

    fn home_dir() -> PathBuf {
        std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
    }

    /// Normalize a parsed skill: tag its origin, and if `source` is not
    /// Pantheon, stamp the provenance tag so the model can tell where it
    /// came from. Never overwrites an existing Pantheon skill's origin.
    fn with_origin(mut s: Skill, source: SkillSource) -> Skill {
        if !matches!(source, SkillSource::Pantheon) {
            s.meta.origin = source.tag().to_string();
        }
        s
    }

    /// Collect into `out`, recording every unparseable SKILL.md (and every
    /// name collision) into `rejected` with the reason.
    ///
    /// The rejections list is what makes `pantheon skills doctor` meaningful:
    /// without it a malformed skill is dropped during discovery and the doctor
    /// sees a clean tree while the user silently lost the skill.
    fn collect_skills_rejecting(
        base: &Path,
        src: SkillSource,
        out: &mut Vec<Skill>,
        rejected: &mut Vec<RejectedSkill>,
    ) {
        // NOTE: no hidden-dir skip here. An explicitly-passed root such as
        // ~/.codex/skills/.system/ must still be collected even though generic
        // walks (copy_tree, collect_skill_dirs) skip dot-dirs.
        let Ok(entries) = std::fs::read_dir(base) else {
            return;
        };
        for e in entries.flatten() {
            let candidate = e.path().join("SKILL.md");
            if !candidate.is_file() {
                continue;
            }
            match load_skill(&candidate) {
                Some(s) => {
                    let s = with_origin(s, src);
                    if let Some(winner) = out.iter().find(|x| x.meta.name == s.meta.name) {
                        rejected.push(RejectedSkill {
                            path: candidate.clone(),
                            reason: format!(
                                "duplicate skill name {:?} ({} wins)",
                                s.meta.name,
                                winner.path.display()
                            ),
                        });
                    } else {
                        out.push(s);
                    }
                }
                None => {
                    let reason = skill_rejection_reason(&candidate);
                    rejected.push(RejectedSkill {
                        path: candidate,
                        reason,
                    })
                }
            }
        }
    }

    /// The parse error behind a rejected SKILL.md, as a one-line reason.
    fn skill_rejection_reason(path: &Path) -> String {
        match read_capped_string(path, MAX_SKILL_MD_BYTES) {
            Ok(raw) => match parse_skill(&raw, path) {
                Ok(_) => "unreadable".into(),
                Err(e) => e.cause,
            },
            Err(e) => e.cause,
        }
    }

    /// A SKILL.md that discovery did not return, with the reason why.
    #[derive(Debug, Clone)]
    pub struct RejectedSkill {
        pub path: PathBuf,
        pub reason: String,
    }

    /// The full picture of a skill tree: what loaded, and what did not.
    #[derive(Debug, Default, Clone)]
    pub struct SkillScan {
        pub loaded: Vec<Skill>,
        pub rejected: Vec<RejectedSkill>,
    }

    /// Every root discovery reads, in precedence order (first name wins).
    fn skill_roots(
        data_dir: &Path,
        project_root: &Path,
        extra_roots: &[PathBuf],
        home: &Path,
    ) -> Vec<(PathBuf, SkillSource)> {
        let mut roots = vec![
            (data_dir.join("skills"), SkillSource::Pantheon),
            (
                project_root.join(".pantheon").join("skills"),
                SkillSource::Pantheon,
            ),
        ];
        roots.extend(
            extra_roots
                .iter()
                .map(|r| (r.clone(), SkillSource::External)),
        );
        roots.extend([
            (home.join(".hermes").join("skills"), SkillSource::Hermes),
            (home.join(".openclaw").join("skills"), SkillSource::OpenClaw),
            (
                project_root.join(".agents").join("skills"),
                SkillSource::Agents,
            ),
            (
                project_root.join(".claude").join("skills"),
                SkillSource::Claude,
            ),
            (
                home.join(".codex").join("skills").join(".system"),
                SkillSource::Codex,
            ),
            (
                home.join(".omp").join("agent").join("skills"),
                SkillSource::Omp,
            ),
            (home.join(".claude").join("skills"), SkillSource::ClaudeUser),
            (
                project_root.join(".opencode").join("skills"),
                SkillSource::OpenCode,
            ),
            (
                home.join(".config").join("opencode").join("skills"),
                SkillSource::OpenCode,
            ),
            (
                project_root.join(".cline").join("skills"),
                SkillSource::Cline,
            ),
            (
                project_root.join(".clinerules").join("skills"),
                SkillSource::Cline,
            ),
            (home.join(".cline").join("skills"), SkillSource::Cline),
        ]);
        roots
    }

    /// Discover skills from the data dir, project root, and the standard
    /// cross-tool directories. Dedup by skill name (first wins: pantheon
    /// scope beats external scope on collision). Broken skills are skipped.
    pub fn discover_skills_ext(
        data_dir: &Path,
        project_root: &Path,
        extra_roots: &[PathBuf],
    ) -> Vec<Skill> {
        scan_skills_ext(data_dir, project_root, extra_roots).loaded
    }

    /// Disabled-skill registry: `<data_dir>/skills/disabled.json`, a JSON
    /// array of skill names. Shared by the dashboard toggle and the session
    /// loader - a disabled skill is not registered as a tool. Reads tolerate
    /// a missing or malformed file (nothing disabled) rather than failing
    /// discovery; a failed *write* is an error, because a toggle that did
    /// not persist would be a lie.
    pub fn disabled_skill_names(data_dir: &Path) -> Vec<String> {
        let path = data_dir.join("skills").join("disabled.json");
        let text = match read_capped_string(&path, MAX_SKILL_MD_BYTES) {
            Ok(t) => t,
            Err(_) => return Vec::new(),
        };
        serde_json::from_str::<Vec<String>>(&text).unwrap_or_default()
    }

    /// Set (or clear) a skill's disabled flag. Atomic: temp file + rename in
    /// the same directory.
    pub fn set_skill_disabled(
        data_dir: &Path,
        name: &str,
        disabled: bool,
    ) -> Result<(), PantheonError> {
        if name.trim().is_empty()
            || name.contains('/')
            || name.contains('\\')
            || name.contains("..")
        {
            return Err(serr("SKILL_NAME", format!("unsafe skill name: {name:?}")));
        }
        let dir = data_dir.join("skills");
        std::fs::create_dir_all(&dir).map_err(|e| {
            serr(
                "SKILL_DISABLED_IO",
                format!("create {}: {e}", dir.display()),
            )
        })?;
        let mut names = disabled_skill_names(data_dir);
        if disabled {
            if !names.iter().any(|n| n == name) {
                names.push(name.to_string());
            }
        } else {
            names.retain(|n| n != name);
        }
        names.sort();
        let tmp = dir.join("disabled.json.tmp");
        let path = dir.join("disabled.json");
        std::fs::write(
            &tmp,
            serde_json::to_string_pretty(&names).unwrap_or_default(),
        )
        .map_err(|e| serr("SKILL_DISABLED_IO", format!("write {}: {e}", tmp.display())))?;
        std::fs::rename(&tmp, &path).map_err(|e| {
            serr(
                "SKILL_DISABLED_IO",
                format!("rename {}: {e}", path.display()),
            )
        })?;
        Ok(())
    }

    /// Like `discover_skills_ext`, but skips skills in the disabled registry.
    /// Sessions load through this, so the dashboard toggle genuinely removes
    /// the skill from the model's toolset.
    pub fn discover_skills_enabled(
        data_dir: &Path,
        project_root: &Path,
        extra_roots: &[PathBuf],
    ) -> Vec<Skill> {
        let disabled = disabled_skill_names(data_dir);
        discover_skills_ext(data_dir, project_root, extra_roots)
            .into_iter()
            .filter(|s| !disabled.iter().any(|d| d == &s.meta.name))
            .collect()
    }

    /// Like `discover_skills_ext`, but also reports what was skipped and why.
    ///
    /// `skills doctor` needs this: with only the `Vec<Skill>` return, a
    /// malformed third-party skill vanishes during discovery and the doctor
    /// reports a healthy tree.
    pub fn scan_skills_ext(
        data_dir: &Path,
        project_root: &Path,
        extra_roots: &[PathBuf],
    ) -> SkillScan {
        // Materialize bundled skills before the first root is scanned, so every
        // caller (session, `skills list`, `skills doctor`) sees the same tree.
        // Seeding is idempotent and never clobbers a user-edited copy, so
        // running it here rather than per call site is safe. A seed failure is
        // reported by the seeder and does not abort discovery.
        let _ = crate::skills_group::bundled_skills::seed_bundled_skills(data_dir);
        scan_skills_with_home(data_dir, project_root, extra_roots, &home_dir())
    }

    /// Same scan without the bundled-skill seeding write, for read-only
    /// callers (doctor, `GET /api/health`): seeding from a diagnostic
    /// would materialize files in the data dir on a GET.
    pub fn scan_skills_ext_noseed(
        data_dir: &Path,
        project_root: &Path,
        extra_roots: &[PathBuf],
    ) -> SkillScan {
        scan_skills_with_home(data_dir, project_root, extra_roots, &home_dir())
    }

    fn scan_skills_with_home(
        data_dir: &Path,
        project_root: &Path,
        extra_roots: &[PathBuf],
        home: &Path,
    ) -> SkillScan {
        let mut out: Vec<Skill> = Vec::new();
        let mut rejected: Vec<RejectedSkill> = Vec::new();
        for (root, src) in skill_roots(data_dir, project_root, extra_roots, home) {
            // A missing root is not a rejection: most roots do not exist on any
            // given machine.
            if !root.exists() {
                continue;
            }
            collect_skills_rejecting(&root, src, &mut out, &mut rejected);
        }
        out.sort_by(|a, b| a.meta.name.cmp(&b.meta.name));
        rejected.sort_by(|a, b| a.path.cmp(&b.path));
        SkillScan {
            loaded: out,
            rejected,
        }
    }

    /// True when `ip` is publicly routable. Same rejection set as the
    /// dashboard link-preview guard: loopback/private/link-local/CGNAT/
    /// unique-local/reserved, with IPv4-mapped IPv6 judged as IPv4.
    fn is_public_ip(ip: &std::net::IpAddr) -> bool {
        use std::net::IpAddr;
        if ip.is_unspecified() || ip.is_loopback() || ip.is_multicast() {
            return false;
        }
        let v4 = match ip {
            IpAddr::V4(v4) => *v4,
            IpAddr::V6(v6) => match v6.to_ipv4() {
                Some(v4) => v4,
                None => {
                    if v6.is_unicast_link_local() {
                        return false;
                    }
                    // Unique-local fc00::/7 (includes fd00:ec2::254 IMDSv6).
                    return v6.segments()[0] & 0xfe00 != 0xfc00;
                }
            },
        };
        if v4.is_private()
            || v4.is_loopback()
            || v4.is_link_local()
            || v4.is_broadcast()
            || v4.is_unspecified()
        {
            return false;
        }
        let o = v4.octets();
        !(o[0] == 100 && (64..128).contains(&o[1]) // CGNAT 100.64.0.0/10
            || (o[0] == 192 && o[1] == 0 && o[2] == 0) // 192.0.0.0/24
            || (o[0] == 198 && (o[1] == 18 || o[1] == 19)) // benchmarking
            || o[0] >= 240) // reserved
    }

    /// Decode an inet_aton-style numeric IPv4 host (`2852039166`,
    /// `0x7f000001`, `0177.0.0.1`, `127.1`) that URL parsers and resolvers
    /// accept but `Ipv4Addr::from_str` rejects. `None` = not numeric.
    fn numeric_ipv4(host: &str) -> Option<std::net::Ipv4Addr> {
        let parts: Vec<&str> = host.split('.').collect();
        if parts.is_empty() || parts.len() > 4 {
            return None;
        }
        let mut nums: Vec<u64> = Vec::new();
        for part in &parts {
            if part.is_empty() {
                return None;
            }
            let n = if let Some(hex) = part.strip_prefix("0x").or(part.strip_prefix("0X")) {
                u64::from_str_radix(hex, 16).ok()?
            } else if part.len() > 1 && part.starts_with('0') {
                u64::from_str_radix(part, 8).ok()?
            } else {
                if !part.bytes().all(|b| b.is_ascii_digit()) {
                    return None;
                }
                part.parse::<u64>().ok()?
            };
            nums.push(n);
        }
        // inet_aton: all but the last part are single bytes; the last
        // part fills the remaining bytes.
        let (head, last) = nums.split_at(nums.len() - 1);
        if head.iter().any(|n| *n > 255) {
            return None;
        }
        let remaining = 4 - head.len();
        if last[0] >= (1u64 << (8 * remaining)) {
            return None;
        }
        let mut octets = [0u8; 4];
        for (i, n) in head.iter().enumerate() {
            octets[i] = *n as u8;
        }
        for i in 0..remaining {
            octets[head.len() + i] = (last[0] >> (8 * (remaining - 1 - i))) as u8;
        }
        Some(std::net::Ipv4Addr::from(octets))
    }

    /// SSRF guard for one skill-import fetch hop: http(s) only, no URL
    /// credentials, host must not be a metadata/local name or a
    /// non-public literal, and every DNS answer must be public.
    ///
    /// Residual, stated plainly: ureq re-resolves at connect time, so a
    /// rebinding resolver can still swap answers between this check and
    /// the connect (same residual as the dashboard guard). What this
    /// closes is the redirect-to-private/metadata path and literal or
    /// stably-resolving private hosts. When an egress proxy is
    /// configured and local DNS fails, the proxy resolves remotely, so
    /// resolution failure alone does not block; literal/name checks
    /// still apply on every hop.
    pub(crate) fn guard_import_url(url: &str) -> Result<(), PantheonError> {
        let bad = |why: &str| serr("SKILL_FETCH_SSRF", format!("{url}: {why}"));
        let (scheme, rest) = url
            .split_once("://")
            .ok_or_else(|| bad("import URL must be an absolute http(s) URL"))?;
        let scheme = scheme.to_ascii_lowercase();
        if scheme != "http" && scheme != "https" {
            return Err(bad("only http and https import URLs are allowed"));
        }
        let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
        if authority.contains('@') {
            return Err(bad("URLs with credentials are not allowed"));
        }
        if authority.contains('%') || authority.contains('\\') {
            return Err(bad("encoded or backslashed authority is not allowed"));
        }
        let (host, port) = if let Some(stripped) = authority.strip_prefix('[') {
            let (h, tail) = stripped
                .split_once(']')
                .ok_or_else(|| bad("malformed IPv6 host"))?;
            let port = match tail.strip_prefix(':') {
                Some(p) => p.parse::<u16>().map_err(|_| bad("bad port"))?,
                None if tail.is_empty() => {
                    if scheme == "https" {
                        443
                    } else {
                        80
                    }
                }
                None => return Err(bad("malformed authority")),
            };
            (h.to_string(), port)
        } else {
            match authority.rsplit_once(':') {
                Some((h, p)) if !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) => (
                    h.to_string(),
                    p.parse::<u16>().map_err(|_| bad("bad port"))?,
                ),
                _ => (
                    authority.to_string(),
                    if scheme == "https" { 443 } else { 80 },
                ),
            }
        };
        let host_lc = host.trim_end_matches('.').to_ascii_lowercase();
        if host_lc.is_empty()
            || matches!(
                host_lc.as_str(),
                "localhost" | "metadata" | "metadata.google.internal" | "instance-data"
            )
            || host_lc.ends_with(".localhost")
            || host_lc.ends_with(".local")
            || host_lc.ends_with(".internal")
        {
            return Err(bad("host is a local or metadata name"));
        }
        if let Ok(ip) = host_lc.parse::<std::net::IpAddr>() {
            return if is_public_ip(&ip) {
                Ok(())
            } else {
                Err(bad("host is a non-public IP address"))
            };
        }
        if let Some(v4) = numeric_ipv4(&host_lc) {
            return if is_public_ip(&std::net::IpAddr::V4(v4)) {
                Ok(())
            } else {
                Err(bad("host is a non-public IP address"))
            };
        }
        use std::net::ToSocketAddrs as _;
        match (host_lc.as_str(), port).to_socket_addrs() {
            Ok(addrs) => {
                let mut any = false;
                for addr in addrs {
                    any = true;
                    if !is_public_ip(&addr.ip()) {
                        return Err(bad("host resolves to a non-public IP address"));
                    }
                }
                if any {
                    Ok(())
                } else {
                    Err(bad("host resolved to no addresses"))
                }
            }
            Err(_) => {
                let proxied = [
                    "http_proxy",
                    "https_proxy",
                    "HTTP_PROXY",
                    "HTTPS_PROXY",
                    "all_proxy",
                    "ALL_PROXY",
                ]
                .iter()
                .any(|v| std::env::var_os(v).is_some_and(|v| !v.is_empty()));
                if proxied {
                    Ok(())
                } else {
                    Err(bad("could not resolve host"))
                }
            }
        }
    }

    /// Resolve a redirect `Location` against the current URL (absolute,
    /// scheme-relative, root-relative, and path-relative forms).
    pub(crate) fn resolve_redirect(base: &str, location: &str) -> String {
        let loc = location.trim();
        if loc.contains("://") {
            return loc.to_string();
        }
        let Some((scheme, rest)) = base.split_once("://") else {
            return loc.to_string();
        };
        let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
        if let Some(stripped) = loc.strip_prefix("//") {
            return format!("{scheme}://{stripped}");
        }
        if loc.starts_with('/') {
            return format!("{scheme}://{authority}{loc}");
        }
        // Path-relative: replace the base path's last segment.
        let path = rest[authority.len()..]
            .split(['?', '#'])
            .next()
            .unwrap_or("/");
        let dir = match path.rfind('/') {
            Some(i) => &path[..=i],
            None => "/",
        };
        format!("{scheme}://{authority}{dir}{loc}")
    }

    /// GET for skill import: redirects followed manually (max 5) with
    /// [`guard_import_url`] re-applied on every hop. No curl fallback:
    /// curl follows redirects internally, which would bypass the
    /// per-hop guard, and import URLs are untrusted input.
    fn guarded_get(
        url: &str,
        timeout_secs: u64,
        accept_json: bool,
    ) -> Result<(u16, Vec<u8>), PantheonError> {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(std::time::Duration::from_secs(timeout_secs)))
            .max_redirects(0)
            .max_redirects_will_error(false)
            .http_status_as_error(false)
            .tls_config(
                ureq::tls::TlsConfig::builder()
                    .root_certs(ureq::tls::RootCerts::PlatformVerifier)
                    .build(),
            )
            .build()
            .new_agent();
        let mut current = url.to_string();
        for _ in 0..=5 {
            guard_import_url(&current)?;
            let mut req = agent
                .get(&current)
                .header("User-Agent", "pantheon-skill-import");
            if accept_json {
                req = req.header("Accept", "application/json");
            }
            let resp = req.call().map_err(|e| fetch_call_error(&current, &e))?;
            let status = resp.status().as_u16();
            if matches!(status, 301 | 302 | 303 | 307 | 308) {
                if let Some(location) = resp.headers().get("location").and_then(|v| v.to_str().ok())
                {
                    current = resolve_redirect(&current, location);
                    continue;
                }
            }
            let bytes = read_http_body(resp, &current)?;
            return Ok((status, bytes));
        }
        Err(serr("SKILL_FETCH", format!("{url}: too many redirects")))
    }

    /// Fetch a SKILL.md body, trying each candidate URL in order. A 404 on a
    /// bare-repo URL falls through to the next candidate rather than failing.
    fn fetch_skill_md(url: &str) -> Result<String, PantheonError> {
        let candidates = candidate_urls(url);
        let mut last_err: Option<PantheonError> = None;
        for candidate in &candidates {
            match guarded_get(candidate, 15, false) {
                Ok((status, body)) if (200..300).contains(&status) => {
                    return String::from_utf8(body)
                        .map_err(|e| serr("SKILL_FETCH_BODY", format!("{url}: {e}")));
                }
                Ok((status, _)) => {
                    last_err = Some(serr("SKILL_FETCH_HTTP", format!("{url}: HTTP {status}")));
                }
                Err(e) => last_err = Some(e),
            }
        }
        Err(last_err.unwrap_or_else(|| serr("SKILL_FETCH", format!("no candidates for {url}"))))
    }

    /// Candidate URLs to try for a user-supplied import target.
    ///
    /// GitHub repo URLs are rewritten to raw.githubusercontent.com. A bare
    /// repo URL returns both `main` and `master` so the first branch that
    /// actually serves a SKILL.md wins.
    fn candidate_urls(url: &str) -> Vec<String> {
        let Some(stripped) = url.strip_prefix("https://github.com/") else {
            return vec![url.to_string()];
        };
        let t = stripped.trim_end_matches('/');
        if let Some(blob_idx) = t.find("/blob/") {
            let owner_repo = &t[..blob_idx];
            let after = &t[blob_idx + 6..]; // <ref>/<path>
            if let Some(ref_end) = after.find('/') {
                let r#ref = &after[..ref_end];
                let path = &after[ref_end + 1..];
                return vec![format!(
                    "https://raw.githubusercontent.com/{owner_repo}/{ref}/{path}"
                )];
            }
        }
        vec![
            format!("https://raw.githubusercontent.com/{t}/main/SKILL.md"),
            format!("https://raw.githubusercontent.com/{t}/master/SKILL.md"),
        ]
    }

    /// Import a skill from a URL into <data_dir>/skills.
    ///
    /// The fetched body is validated by `parse_skill` before anything is
    /// written, so a malformed SKILL.md fails closed and leaves no file.
    pub fn import_skill_from_url(
        data_dir: &Path,
        url: &str,
    ) -> Result<(PathBuf, Skill), PantheonError> {
        let raw = fetch_skill_md(url)?;
        let parsed = parse_skill(&raw, &PathBuf::from(url))?;
        let name = parsed.meta.name.clone();
        // Slug-validated, refuses an existing skill, staged + scan-gated
        // before publish: a hostile frontmatter name cannot escape
        // <data_dir>/skills or replace a trusted skill.
        let dest_dir = publish_staged(data_dir, &name, |staging| {
            let dest = staging.join("SKILL.md");
            std::fs::write(&dest, &raw)
                .map_err(|e| serr("SKILL_IMPORT_IO", format!("write {}: {e}", dest.display())))
        })?;
        let dest = dest_dir.join("SKILL.md");
        let mut s = parsed;
        s.path = dest.clone();
        s.dir = dest_dir;
        Ok((dest, s))
    }

    /// Import every SKILL.md found under a GitHub repo.
    ///
    /// Shallow-clones the repo, walks it for `SKILL.md` files, and imports
    /// each one that parses. A single broken skill is skipped with a warning
    /// rather than aborting the batch.
    pub fn import_skills_from_repo(
        data_dir: &Path,
        repo_url: &str,
        subpath: Option<&str>,
    ) -> Result<Vec<(String, PathBuf)>, PantheonError> {
        // https only, and the URL after `--`: a repo string starting with
        // `-` would otherwise be read as a git option (`--upload-pack=...`),
        // and `ext::`/`file://` transports run commands or read local repos
        // (audit SEC-12). `protocol.allow=never` + `https.allow=always`
        // also stops submodule or redirect tricks from switching transport.
        if !repo_url.starts_with("https://") {
            return Err(serr(
                "SKILL_REPO_URL",
                format!("repo must be an https:// URL, got {repo_url}"),
            ));
        }
        // https alone still lets a prompt-injected model point git at a
        // loopback/LAN/metadata host: require a public host name or address.
        let host = repo_url
            .strip_prefix("https://")
            .and_then(|rest| rest.split(['/', '?', '#']).next())
            .map(|authority| authority.rsplit('@').next().unwrap_or(authority))
            .map(|hostport| {
                if let Some(rest) = hostport.strip_prefix('[') {
                    rest.split(']').next().unwrap_or("").to_string()
                } else {
                    hostport.split(':').next().unwrap_or("").to_string()
                }
            })
            .unwrap_or_default()
            .to_ascii_lowercase();
        if host.is_empty() || !crate::skills_group::skills_scan::host_is_public(&host) {
            return Err(serr(
                "SKILL_REPO_URL",
                format!("repo host {host:?} must be a public host, got {repo_url}"),
            ));
        }
        // A per-call directory: a pid-only name is shared by concurrent imports in
        // one process (each deletes the other's clone) and predictable in a shared
        // /tmp.
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let tmp = std::env::temp_dir().join(format!(
            "pantheon-skillscan-{}-{}-{nonce:x}",
            std::process::id(),
            SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir(&tmp)
            .map_err(|e| serr("SKILL_REPO_TMP", format!("create {}: {e}", tmp.display())))?;
        let clone = std::process::Command::new("git")
            .args([
                "-c",
                "protocol.allow=never",
                "-c",
                "protocol.https.allow=always",
                "clone",
                "--depth",
                "1",
                "--filter=blob:none",
                "--",
                repo_url,
            ])
            .arg(&tmp)
            .output()
            .map_err(|e| serr("SKILL_REPO_CLONE", format!("git clone: {e}")))?;
        if !clone.status.success() {
            let _ = std::fs::remove_dir_all(&tmp);
            return Err(serr(
                "SKILL_REPO_CLONE",
                format!(
                    "git clone {repo_url} failed: {}",
                    String::from_utf8_lossy(&clone.stderr).trim()
                ),
            ));
        }
        let root = resolve_repo_subpath(&tmp, subpath)?;
        let imported = import_skill_dirs(data_dir, &root)?;
        let _ = std::fs::remove_dir_all(&tmp);
        Ok(imported)
    }

    /// Response shape for `GET /api/v1/skills/{slug}`. Only the fields we
    /// need are modeled; the registry returns much more.
    #[derive(Debug, Deserialize)]
    struct ClawhubSkillResponse {
        skill: ClawhubSkill,
    }

    #[derive(Debug, Deserialize)]
    struct ClawhubSkill {
        #[serde(default)]
        display_name: String,
    }

    /// Ambiguous-slug response from ClawHub (`409`). Carries the owners the
    /// caller can disambiguate with `--owner`.
    #[derive(Debug, Deserialize)]
    struct ClawhubAmbiguous {
        matches: Vec<ClawhubAmbiguousMatch>,
    }

    #[derive(Debug, Deserialize)]
    struct ClawhubAmbiguousMatch {
        #[serde(rename = "ownerHandle")]
        owner_handle: String,
    }

    /// Fetch a JSON body from a URL, returning the body and HTTP status.
    ///
    /// Unlike `fetch_skill_md`, this preserves the status code so callers
    /// can branch on non-2xx shapes (e.g. ClawHub's 409 ambiguous-slug).
    fn fetch_clawhub_json_with_status(url: &str) -> Result<(String, u16), PantheonError> {
        // Statuses arrive as responses so the body stays readable on
        // non-2xx shapes (e.g. ClawHub's 409 ambiguous-slug).
        let (status, bytes) = guarded_get(url, 15, true)?;
        let body = String::from_utf8(bytes)
            .map_err(|e| serr("SKILL_FETCH_BODY", format!("{url}: {e}")))?;
        Ok((body, status))
    }

    /// Import a skill from the OpenClaw ClawHub registry.
    ///
    /// Uses the public, unauthenticated `GET /api/v1/download?slug=...` ZIP
    /// endpoint, which serves the full skill bundle (SKILL.md plus any
    /// references/, scripts/, assets/ files) - so bundled materials arrive
    /// with the skill, not just the instructions. The ZIP's SKILL.md is
    /// validated by `parse_skill` before anything is written, so a malformed
    /// entry fails closed and leaves no file behind.
    ///
    /// Ambiguous slugs return HTTP 409 with the matching owners; the error
    /// names them so the caller can retry with `--owner`.
    pub fn import_skill_from_clawhub(
        data_dir: &Path,
        slug: &str,
        owner: Option<&str>,
    ) -> Result<(PathBuf, Skill), PantheonError> {
        // The slug and owner are interpolated into API URLs; validate them as
        // slugs so a crafted value cannot walk the URL path or the dest dir.
        if !valid_slug(slug) {
            return Err(bad_name(slug, "clawhub slug"));
        }
        if let Some(o) = owner {
            if !valid_slug(o) {
                return Err(bad_name(o, "clawhub owner"));
            }
        }
        // Detail endpoint first: it resolves ambiguity with a useful error
        // and is cheap, while the download ZIP is the bulk transfer.
        let detail = match owner {
            Some(o) => format!("https://clawhub.ai/api/v1/skills/{slug}?owner={o}"),
            None => format!("https://clawhub.ai/api/v1/skills/{slug}"),
        };
        let (body, status) = fetch_clawhub_json_with_status(&detail)?;
        if status == 409 {
            if let Ok(parsed) = serde_json::from_str::<ClawhubAmbiguous>(&body) {
                let owners: Vec<&str> = parsed
                    .matches
                    .iter()
                    .map(|m| m.owner_handle.as_str())
                    .collect();
                return Err(serr(
                    "SKILL_HUB_AMBIGUOUS",
                    format!(
                        "clawhub slug '{slug}' is ambiguous; specify --owner: {}",
                        owners.join(", ")
                    ),
                ));
            }
        }
        let parsed = serde_json::from_str::<ClawhubSkillResponse>(&body)
            .map_err(|e| serr("SKILL_HUB_DECODE", format!("clawhub {slug}: {e}")))?;
        let display_name = parsed.skill.display_name;

        // Download the full ZIP bundle.
        let zip_url = match owner {
            Some(o) => format!("https://clawhub.ai/api/v1/download?slug={slug}&owner={o}"),
            None => format!("https://clawhub.ai/api/v1/download?slug={slug}"),
        };
        let zip_bytes = fetch_bytes(&zip_url)?;
        let bundle = unzip_skill(&zip_bytes)
            .map_err(|e| serr("SKILL_HUB_ZIP", format!("clawhub {slug}: {e}")))?;
        let raw = bundle
            .iter()
            .find(|(p, _)| p.file_name().and_then(|n| n.to_str()) == Some("SKILL.md"))
            .map(|(_, b)| b)
            .ok_or_else(|| {
                serr(
                    "SKILL_HUB_EMPTY",
                    format!("clawhub {slug}: ZIP has no SKILL.md"),
                )
            })?;
        let raw = String::from_utf8(raw.clone())
            .map_err(|e| serr("SKILL_HUB_DECODE", format!("clawhub {slug}: {e}")))?;
        // Name: frontmatter `name` wins; fall back to the registry slug.
        let name = match parse_skill(&raw, &PathBuf::from(format!("clawhub://{slug}"))) {
            Ok(skill) => skill.meta.name.clone(),
            Err(e) => {
                if display_name.is_empty() {
                    return Err(e);
                }
                // Fall back below once we have a name; validation still applies
                // because the SKILL.md is written verbatim and re-parsed by
                // discovery. A frontmatter-less skill is still usable data.
                display_name.clone()
            }
        };
        let dest_dir = publish_staged(data_dir, &name, |staging| write_bundle(&bundle, staging))?;
        let mut s = Skill {
            meta: SkillMeta {
                name: name.clone(),
                description: String::new(),
                origin: "openclaw".to_string(),
                exec: Vec::new(),
                dependencies: Vec::new(),
            },
            path: dest_dir.join("SKILL.md"),
            dir: dest_dir.clone(),
        };
        if let Some(loaded) = load_skill(&s.path) {
            s = loaded;
            s.meta.origin = "openclaw".to_string();
        }
        Ok((s.path.clone(), s))
    }

    /// Fetch raw bytes from a URL (binary-safe; no charset re-encoding).
    /// Capped at MAX_HTTP_BYTES so a hostile endpoint cannot OOM the importer.
    fn fetch_bytes(url: &str) -> Result<Vec<u8>, PantheonError> {
        let (status, body) = guarded_get(url, 30, false)?;
        if (200..300).contains(&status) {
            Ok(body)
        } else {
            Err(serr("SKILL_FETCH_HTTP", format!("{url}: HTTP {status}")))
        }
    }

    /// Validate one bundle entry name as a safe relative path on every
    /// platform. String-level, not `Path`-level: on Unix, `Path` does
    /// not recognise Windows forms, so `\evil`, `C:\evil` and `C:evil`
    /// (root-relative / drive-relative zip-slip) would pass a
    /// components check here and escape on Windows. Backslashes are
    /// rejected outright - ZIP entry names use `/` by spec.
    pub fn safe_bundle_rel(name: &str) -> Result<PathBuf, String> {
        if name.is_empty()
            || name.contains('\\')
            || name.contains('\0')
            || name.starts_with('/')
            || (name.len() >= 2
                && name.as_bytes()[0].is_ascii_alphabetic()
                && name.as_bytes()[1] == b':')
        {
            return Err(format!("unsafe entry path: {name}"));
        }
        let mut rel = PathBuf::new();
        for part in name.split('/') {
            if part.is_empty() || part == "." || part == ".." {
                return Err(format!("unsafe entry path: {name}"));
            }
            rel.push(part);
        }
        Ok(rel)
    }

    /// Inflate a skill ZIP into (relative path, bytes) pairs, dropping the
    /// registry's `_meta.json` and directory entries.
    ///
    /// Fail-closed on:
    /// - entry paths that are absolute or contain `..` (traversal),
    /// - more than `limits.max_entries` entries,
    /// - total inflated bytes past `limits.max_total_bytes` (zip-bomb guard;
    ///   the bound is enforced on actual bytes read, not the header's claim).
    ///
    /// Public so the behavioral suite in `eval/` can pin the traversal and
    /// zip-bomb guards against a real, maliciously-named bundle.
    pub fn unzip_skill(bytes: &[u8]) -> Result<Vec<(PathBuf, Vec<u8>)>, String> {
        unzip_skill_with_limits(bytes, &DEFAULT_ZIP_LIMITS)
    }

    pub fn unzip_skill_with_limits(
        bytes: &[u8],
        limits: &ZipLimits,
    ) -> Result<Vec<(PathBuf, Vec<u8>)>, String> {
        let reader = std::io::Cursor::new(bytes);
        let mut zip = zip::ZipArchive::new(reader).map_err(|e| format!("open zip: {e}"))?;
        if zip.len() > limits.max_entries {
            return Err(format!(
                "zip has {} entries (max {})",
                zip.len(),
                limits.max_entries
            ));
        }
        let mut total: u64 = 0;
        let mut out = Vec::new();
        for i in 0..zip.len() {
            let mut f = zip.by_index(i).map_err(|e| format!("entry {i}: {e}"))?;
            let name = f.name().map_err(|e| format!("entry {i} name: {e}"))?;
            let name = name.into_owned();
            if f.is_dir() || name.ends_with("_meta.json") {
                continue;
            }
            // Reject path traversal, including Windows root-relative
            // and drive-relative forms (see `safe_bundle_rel`).
            let rel = safe_bundle_rel(&name)?;
            // Zip-bomb guard: cap total inflated bytes on actual bytes read.
            let remaining = limits.max_total_bytes.saturating_sub(total);
            let mut buf = Vec::new();
            let n = std::io::Read::take(&mut f, remaining + 1)
                .read_to_end(&mut buf)
                .map_err(|e| format!("read {name}: {e}"))?;
            total = total.saturating_add(n as u64);
            if total > limits.max_total_bytes {
                return Err(format!(
                    "zip inflates past {} MiB cap",
                    limits.max_total_bytes / (1024 * 1024)
                ));
            }
            out.push((rel, buf));
        }
        Ok(out)
    }

    /// Write an inflated bundle to disk, creating intermediate directories.
    fn write_bundle(bundle: &[(PathBuf, Vec<u8>)], dest_dir: &Path) -> Result<(), PantheonError> {
        for (rel, bytes) in bundle {
            // Defense in depth: bundle paths also arrive from the GitHub
            // tree fetch, not only from `unzip_skill`.
            let rel_str = rel.to_str().ok_or_else(|| {
                serr(
                    "SKILL_IMPORT_IO",
                    format!("unsafe bundle path: {}", rel.display()),
                )
            })?;
            let rel = safe_bundle_rel(rel_str).map_err(|e| serr("SKILL_IMPORT_IO", e))?;
            let dest = dest_dir.join(&rel);
            if let Some(parent) = dest.parent() {
                std::fs::create_dir_all(parent).map_err(|e| {
                    serr(
                        "SKILL_IMPORT_IO",
                        format!("create {}: {e}", parent.display()),
                    )
                })?;
            }
            std::fs::write(&dest, bytes)
                .map_err(|e| serr("SKILL_IMPORT_IO", format!("write {}: {e}", dest.display())))?;
        }
        Ok(())
    }

    /// Resolve a Hermes docs URL (or any `hermes-agent.nousresearch.com`
    /// skills page) to the skill directory path inside the GitHub repo.
    ///
    /// The docs pages are auto-generated from SKILL.md files and carry a
    /// `Path | skills/<category>/<name>` row in their metadata table, which
    /// is the authoritative mapping. Falls back to a page-slug heuristic
    /// when the table is absent: `creative-claude-design` strips the
    /// category prefix to `claude-design` and searches category dirs.
    pub fn hermes_docs_path(url: &str) -> Result<String, PantheonError> {
        let page = fetch_skill_md(url)?;
        for line in page.lines() {
            // Markdown table row: | Path | `skills/creative/claude-design` |
            if let Some(rest) = line.trim_start().strip_prefix("| Path |") {
                let path = rest
                    .trim()
                    .trim_start_matches('`')
                    .trim_end_matches('`')
                    .trim_end_matches('|')
                    .trim()
                    .to_string();
                if path.starts_with("skills/") || path.starts_with("optional-skills/") {
                    return Ok(path);
                }
            }
        }
        // Heuristic: derive a candidate skill dir name from the page slug.
        let slug = url
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .unwrap_or("")
            .trim_start_matches("creative-")
            .to_string();
        if slug.is_empty() {
            return Err(serr(
                "SKILL_HERMES_PATH",
                format!("{url}: no skill path found in docs page"),
            ));
        }
        Ok(slug)
    }

    /// Import a skill directory from the Hermes agent GitHub repo.
    ///
    /// `repo_path` is the path inside the repo (e.g.
    /// `skills/creative/claude-design`). The whole directory - SKILL.md plus
    /// any references/, scripts/, assets/ files - is copied into
    /// <data_dir>/skills/<name>/, preserving structure. Uses raw
    ///.githubusercontent.com so no clone is needed for a single skill.
    pub fn import_skill_from_hermes(
        data_dir: &Path,
        repo_path: &str,
    ) -> Result<(PathBuf, Skill), PantheonError> {
        import_skill_from_github(data_dir, "NousResearch/hermes-agent", repo_path, "hermes")
    }

    /// Import a skill from Anthropic's public skills marketplace
    /// (`anthropics/skills` on GitHub). Same recursive bundle fetch as the
    /// Hermes importer, pointed at a different repo.
    pub fn import_skill_from_claude(
        data_dir: &Path,
        repo_path: &str,
    ) -> Result<(PathBuf, Skill), PantheonError> {
        import_skill_from_github(data_dir, "anthropics/skills", repo_path, "claude")
    }

    /// Import one skill directory from a public GitHub repo via the
    /// contents API, fetching the whole bundle (SKILL.md + references/ +
    /// scripts/ + assets/). `origin` tags provenance on the loaded skill.
    fn import_skill_from_github(
        data_dir: &Path,
        repo: &str,
        repo_path: &str,
        origin: &str,
    ) -> Result<(PathBuf, Skill), PantheonError> {
        // Validate before it is interpolated into API URLs or seeds paths.
        let path = check_repo_path(repo_path)?;
        let api = format!("https://api.github.com/repos/{repo}/contents/{path}");
        let body = fetch_skill_md(&api)?;
        let entries: Vec<GithubContentEntry> = serde_json::from_str(&body)
            .map_err(|e| serr("SKILL_HERMES_DECODE", format!("github {path}: {e}")))?;
        let mut bundle: Vec<(PathBuf, Vec<u8>)> = Vec::new();
        let mut total: u64 = 0;
        fetch_github_tree(&path, repo, &entries, &mut bundle, &mut total, 0)?;
        let skill_md = bundle
            .iter()
            .find(|(p, _)| p.file_name().and_then(|n| n.to_str()) == Some("SKILL.md"))
            .map(|(_, b)| b)
            .ok_or_else(|| serr("SKILL_HUB_EMPTY", format!("{origin} {path}: no SKILL.md")))?;
        let raw = String::from_utf8(skill_md.clone())
            .map_err(|e| serr("SKILL_HERMES_DECODE", format!("{origin} {path}: {e}")))?;
        let name = parse_skill(&raw, &PathBuf::from(format!("{origin}://{path}")))?
            .meta
            .name;
        let dest_dir = publish_staged(data_dir, &name, |staging| write_bundle(&bundle, staging))?;
        let mut s = load_skill(&dest_dir.join("SKILL.md")).ok_or_else(|| {
            serr(
                "SKILL_HUB_EMPTY",
                format!("{origin} {path}: re-parse failed"),
            )
        })?;
        s.meta.origin = origin.to_string();
        Ok((s.path.clone(), s))
    }

    #[derive(Debug, Deserialize)]
    struct GithubContentEntry {
        #[serde(rename = "type")]
        kind: String,
        #[serde(rename = "download_url")]
        download_url: Option<String>,
        name: String,
    }

    /// Recursively fetch one directory of a GitHub skill from raw
    /// GitHub URLs. Depth-limited as a guard against pathological trees, and
    /// total bytes are capped at MAX_BUNDLE_BYTES.
    fn fetch_github_tree(
        prefix: &str,
        repo: &str,
        entries: &[GithubContentEntry],
        bundle: &mut Vec<(PathBuf, Vec<u8>)>,
        total: &mut u64,
        depth: usize,
    ) -> Result<(), PantheonError> {
        if depth > 4 {
            return Err(serr(
                "SKILL_HERMES_DEEP",
                format!("{prefix}: tree deeper than 4 levels"),
            ));
        }
        for e in entries {
            let rel = PathBuf::from(&e.name);
            if e.kind == "dir" {
                let sub_prefix = format!("{prefix}/{}", e.name);
                let sub_api = format!("https://api.github.com/repos/{repo}/contents/{sub_prefix}");
                let body = fetch_skill_md(&sub_api)?;
                let sub_entries: Vec<GithubContentEntry> =
                    serde_json::from_str(&body).map_err(|err| {
                        serr("SKILL_HERMES_DECODE", format!("github {sub_prefix}: {err}"))
                    })?;
                fetch_github_tree(&sub_prefix, repo, &sub_entries, bundle, total, depth + 1)?;
            } else if e.kind == "file" {
                if let Some(url) = &e.download_url {
                    let bytes = fetch_bytes(url)?;
                    *total = total.saturating_add(bytes.len() as u64);
                    if *total > MAX_BUNDLE_BYTES {
                        return Err(serr(
                            "SKILL_FETCH_TOO_LARGE",
                            format!(
                                "{prefix}: bundle exceeds {} MiB cap",
                                MAX_BUNDLE_BYTES / (1024 * 1024)
                            ),
                        ));
                    }
                    bundle.push((rel, bytes));
                }
            }
        }
        Ok(())
    }

    /// Copy an external skill into <data_dir>/skills/<name>/SKILL.md so it
    /// survives across processes. Returns the new path. Idempotent: if the
    /// skill is already present locally it is left untouched.
    ///
    /// Copies the raw file verbatim - frontmatter + body - so the imported
    /// skill round-trips through `parse_skill` on the next discovery pass.
    pub fn import_skill(data_dir: &Path, skill: &Skill) -> Result<PathBuf, PantheonError> {
        if !valid_slug(&skill.meta.name) {
            return Err(bad_name(&skill.meta.name, "skill name"));
        }
        let dest = data_dir
            .join("skills")
            .join(&skill.meta.name)
            .join("SKILL.md");
        if dest.exists() {
            return Ok(dest);
        }
        let raw = read_capped_string(&skill.path, MAX_SKILL_MD_BYTES)?;
        let dest_dir = publish_staged(data_dir, &skill.meta.name, |staging| {
            let staged = staging.join("SKILL.md");
            std::fs::write(&staged, &raw).map_err(|e| {
                serr(
                    "SKILL_IMPORT_IO",
                    format!("write {}: {e}", staged.display()),
                )
            })
        })?;
        Ok(dest_dir.join("SKILL.md"))
    }

    /// Copy a whole skill directory (SKILL.md + references/ + scripts/ + ...)
    /// into <data_dir>/skills/<name>/, preserving relative structure.
    ///
    /// Skills are data, not code: the SKILL.md is the contract, but bundled
    /// materials (reference docs, utility scripts, assets) are part of the
    /// skill and are copied verbatim. `name` is the skill name; every file
    /// under `src` other than the git internals is included. Returns the
    /// path of the copied SKILL.md.
    pub fn import_skill_dir(
        data_dir: &Path,
        src: &Path,
        name: &str,
    ) -> Result<PathBuf, PantheonError> {
        let skill_md = src.join("SKILL.md");
        // A symlinked SKILL.md would be refused by copy_tree anyway; name
        // the real reason instead of "no SKILL.md".
        if std::fs::symlink_metadata(&skill_md)
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false)
        {
            return Err(serr(
                "SKILL_IMPORT_SYMLINK",
                format!(
                    "{} is a symlink; skill import refuses symlinks",
                    skill_md.display()
                ),
            ));
        }
        if !skill_md.is_file() {
            return Err(serr(
                "SKILL_NO_SKILLMD",
                format!("{}: no SKILL.md", src.display()),
            ));
        }
        // Slug-validated, refuses an existing skill, staged + scan-gated
        // before publish: `name` comes from directory names (repo
        // clones, user input) and must not escape or overwrite skills/.
        let dest_dir = publish_staged(data_dir, name, |staging| copy_tree(src, staging))?;
        Ok(dest_dir.join("SKILL.md"))
    }

    /// Remove a skill that was imported into `<data_dir>/skills/<name>`.
    ///
    /// Only that copy is deleted. A skill discovered in a Hermes, OpenClaw or
    /// Claude folder belongs to that tool: deleting it would be a write outside
    /// the data dir, and the next discovery pass would put it straight back.
    pub fn uninstall_skill(data_dir: &Path, name: &str) -> Result<PathBuf, PantheonError> {
        if !valid_slug(name) {
            return Err(bad_name(name, "skill name"));
        }
        let root = data_dir.join("skills");
        let canon_root = root
            .canonicalize()
            .map_err(|e| serr("SKILL_UNINSTALL_IO", format!("{}: {e}", root.display())))?;
        let dir = root.join(name);
        let canon = dir.canonicalize().map_err(|_| {
            serr(
                "SKILL_NOT_INSTALLED",
                format!(
                    "no imported skill named '{name}' in {} - a skill in another tool's folder is not Pantheon's to delete",
                    root.display()
                ),
            )
        })?;
        if !canon.starts_with(&canon_root) {
            return Err(serr(
                "SKILL_UNINSTALL_ESCAPE",
                format!(
                    "{} resolves outside {}",
                    canon.display(),
                    canon_root.display()
                ),
            ));
        }
        std::fs::remove_dir_all(&canon)
            .map_err(|e| serr("SKILL_UNINSTALL_IO", format!("{}: {e}", canon.display())))?;
        // A removed skill must not linger in the toggle or quarantine
        // registries, or `skills list` keeps advertising a name that is gone.
        set_skill_disabled(data_dir, name, false)?;
        let _ = crate::skills_group::skills_scan::clear_skill_quarantine(data_dir, name);
        Ok(canon)
    }

    #[cfg(test)]
    mod uninstall_tests {
        use super::*;

        #[test]
        fn uninstall_removes_an_imported_skill() {
            let d = tempfile::tempdir().unwrap();
            let dir = d.path().join("skills").join("pdf-tools");
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(
                dir.join("SKILL.md"),
                "---\nname: pdf-tools\ndescription: x\n---\nbody\n",
            )
            .unwrap();
            set_skill_disabled(d.path(), "pdf-tools", true).unwrap();

            let gone = uninstall_skill(d.path(), "pdf-tools").unwrap();
            assert!(!gone.exists(), "skill dir survived: {}", gone.display());
            assert!(!dir.exists());
            assert!(!disabled_skill_names(d.path())
                .iter()
                .any(|n| n == "pdf-tools"));
        }

        #[test]
        fn uninstall_refuses_a_skill_that_was_never_imported() {
            let d = tempfile::tempdir().unwrap();
            std::fs::create_dir_all(d.path().join("skills")).unwrap();
            let err = uninstall_skill(d.path(), "ghost").unwrap_err();
            assert_eq!(err.code, "SKILL_NOT_INSTALLED");
        }
    }

    /// Recursively copy `src` into `dest`, skipping hidden dirs (`.git`).
    /// Existing files are overwritten - a re-import refreshes bundled files.
    ///
    /// Symlinks are refused, never followed: an untrusted skill tree can
    /// link a file or directory at `~/.ssh` or the data dir, and a
    /// following copy would pull those bytes into the imported skill,
    /// where skill reads hand them to the model. The same caps as bundle
    /// import bound the copy ([`MAX_BUNDLE_BYTES`], [`MAX_ZIP_ENTRIES`]).
    fn copy_tree(src: &Path, dest: &Path) -> Result<(), PantheonError> {
        // Validate the whole tree before copying anything, so a refused
        // import leaves no partial skill behind in the data dir. The copy
        // pass re-checks each entry, so a swap between the passes still
        // cannot smuggle a symlink in.
        let mut budget = (0u64, 0usize);
        check_tree(src, &mut budget)?;
        let mut budget = (0u64, 0usize);
        copy_tree_inner(src, dest, &mut budget)
    }

    fn check_tree(src: &Path, budget: &mut (u64, usize)) -> Result<(), PantheonError> {
        for entry in std::fs::read_dir(src)
            .map_err(|e| serr("SKILL_IMPORT_IO", format!("read {}: {e}", src.display())))?
        {
            let entry = entry.map_err(|e| serr("SKILL_IMPORT_IO", format!("{e}")))?;
            let from = entry.path();
            let ft = entry
                .file_type()
                .map_err(|e| serr("SKILL_IMPORT_IO", format!("{e}")))?;
            if ft.is_symlink() {
                return Err(serr(
                    "SKILL_IMPORT_SYMLINK",
                    format!(
                        "{} is a symlink; skill import refuses symlinks so a skill \
                         tree cannot copy files from outside itself",
                        from.display()
                    ),
                ));
            }
            budget.1 += 1;
            if budget.1 > MAX_ZIP_ENTRIES {
                return Err(serr(
                    "SKILL_IMPORT_TOO_LARGE",
                    format!("skill tree has more than {MAX_ZIP_ENTRIES} entries"),
                ));
            }
            if ft.is_dir() {
                if from
                    .file_name()
                    .and_then(|n| n.to_str())
                    .map(|n| n.starts_with('.'))
                    .unwrap_or(false)
                {
                    continue;
                }
                check_tree(&from, budget)?;
            } else if ft.is_file() {
                budget.0 = budget.0.saturating_add(
                    entry
                        .metadata()
                        .map(|m| m.len())
                        .map_err(|e| serr("SKILL_IMPORT_IO", format!("{e}")))?,
                );
                if budget.0 > MAX_BUNDLE_BYTES {
                    return Err(serr(
                        "SKILL_IMPORT_TOO_LARGE",
                        format!(
                            "skill tree exceeds {} MiB cap",
                            MAX_BUNDLE_BYTES / (1024 * 1024)
                        ),
                    ));
                }
            }
        }
        Ok(())
    }

    fn copy_tree_inner(
        src: &Path,
        dest: &Path,
        budget: &mut (u64, usize),
    ) -> Result<(), PantheonError> {
        std::fs::create_dir_all(dest)
            .map_err(|e| serr("SKILL_IMPORT_IO", format!("create {}: {e}", dest.display())))?;
        for entry in std::fs::read_dir(src)
            .map_err(|e| serr("SKILL_IMPORT_IO", format!("read {}: {e}", src.display())))?
        {
            let entry = entry.map_err(|e| serr("SKILL_IMPORT_IO", format!("{e}")))?;
            let from = entry.path();
            let to = dest.join(entry.file_name());
            // file_type() does not follow symlinks.
            let ft = entry
                .file_type()
                .map_err(|e| serr("SKILL_IMPORT_IO", format!("{e}")))?;
            if ft.is_symlink() {
                return Err(serr(
                    "SKILL_IMPORT_SYMLINK",
                    format!(
                        "{} is a symlink; skill import refuses symlinks so a skill                          tree cannot copy files from outside itself",
                        from.display()
                    ),
                ));
            }
            budget.1 += 1;
            if budget.1 > MAX_ZIP_ENTRIES {
                return Err(serr(
                    "SKILL_IMPORT_TOO_LARGE",
                    format!("skill tree has more than {MAX_ZIP_ENTRIES} entries"),
                ));
            }
            if ft.is_dir() {
                if from
                    .file_name()
                    .and_then(|n| n.to_str())
                    .map(|n| n.starts_with('.'))
                    .unwrap_or(false)
                {
                    continue;
                }
                copy_tree_inner(&from, &to, budget)?;
            } else if ft.is_file() {
                let len = entry
                    .metadata()
                    .map(|m| m.len())
                    .map_err(|e| serr("SKILL_IMPORT_IO", format!("{e}")))?;
                budget.0 = budget.0.saturating_add(len);
                if budget.0 > MAX_BUNDLE_BYTES {
                    return Err(serr(
                        "SKILL_IMPORT_TOO_LARGE",
                        format!(
                            "skill tree exceeds {} MiB cap",
                            MAX_BUNDLE_BYTES / (1024 * 1024)
                        ),
                    ));
                }
                std::fs::copy(&from, &to).map_err(|e| {
                    serr(
                        "SKILL_IMPORT_IO",
                        format!("copy {} -> {}: {e}", from.display(), to.display()),
                    )
                })?;
            }
            // Anything else (fifo, socket, device) is not skill content: skip.
        }
        Ok(())
    }

    #[cfg(all(test, unix))]
    mod copy_tree_tests {
        use super::*;

        #[test]
        fn import_refuses_symlinked_file_from_outside_the_tree() {
            let tmp = tempfile::tempdir().unwrap();
            let secret = tmp.path().join("secret.txt");
            std::fs::write(&secret, "not skill content").unwrap();
            let src = tmp.path().join("skill");
            std::fs::create_dir_all(&src).unwrap();
            std::fs::write(src.join("SKILL.md"), "---\nname: x\n---\n").unwrap();
            std::os::unix::fs::symlink(&secret, src.join("notes.md")).unwrap();
            let dest = tmp.path().join("dest");
            let err = copy_tree(&src, &dest).unwrap_err();
            assert_eq!(err.code, "SKILL_IMPORT_SYMLINK");
            assert!(
                !dest.join("notes.md").exists(),
                "symlink target bytes must not land in the imported skill"
            );
            assert!(
                !dest.join("SKILL.md").exists(),
                "a refused import leaves no partial skill behind"
            );
        }

        #[test]
        fn import_refuses_symlinked_dir_from_outside_the_tree() {
            let tmp = tempfile::tempdir().unwrap();
            let outside = tmp.path().join("outside");
            std::fs::create_dir_all(&outside).unwrap();
            std::fs::write(outside.join("key.txt"), "secret").unwrap();
            let src = tmp.path().join("skill");
            std::fs::create_dir_all(&src).unwrap();
            std::fs::write(src.join("SKILL.md"), "---\nname: x\n---\n").unwrap();
            std::os::unix::fs::symlink(&outside, src.join("refs")).unwrap();
            let err = copy_tree(&src, &tmp.path().join("dest")).unwrap_err();
            assert_eq!(err.code, "SKILL_IMPORT_SYMLINK");
        }
    }

    #[cfg(test)]
    mod import_guard_tests {
        use super::*;

        #[test]
        fn import_url_guard_rejects_private_and_metadata_hosts() {
            for url in [
                "http://127.0.0.1/SKILL.md",
                "http://127.1/SKILL.md",
                "http://2852039166/SKILL.md", // 169.254.169.254 decimal
                "http://0x7f000001/SKILL.md",
                "http://0177.0.0.1/SKILL.md",
                "http://[::1]/SKILL.md",
                "http://[fd00:ec2::254]/latest/meta-data/",
                "http://[::ffff:127.0.0.1]/SKILL.md",
                "http://169.254.169.254/latest/meta-data/",
                "http://10.0.0.5/SKILL.md",
                "http://192.168.1.1/SKILL.md",
                "http://metadata.google.internal/computeMetadata/v1/",
                "http://localhost:8080/SKILL.md",
                "http://foo.localhost/SKILL.md",
                "file:///etc/passwd",
                "https://user:pass@example.com/SKILL.md",
            ] {
                assert!(guard_import_url(url).is_err(), "{url} must be refused");
            }
            // Public literal: no DNS needed.
            assert!(guard_import_url("https://8.8.8.8/SKILL.md").is_ok());
        }

        #[test]
        fn redirect_resolution_covers_relative_forms() {
            assert_eq!(
                resolve_redirect("https://example.com/a/b.md", "/c.md"),
                "https://example.com/c.md"
            );
            assert_eq!(
                resolve_redirect("https://example.com/a/b.md", "c.md"),
                "https://example.com/a/c.md"
            );
            assert_eq!(
                resolve_redirect("https://example.com/a/b.md", "//127.0.0.1/x"),
                "https://127.0.0.1/x"
            );
            assert!(guard_import_url(&resolve_redirect(
                "https://example.com/a/b.md",
                "//127.0.0.1/x"
            ))
            .is_err());
        }

        #[test]
        fn bundle_paths_reject_windows_zip_slip_forms() {
            for name in [
                "/abs/SKILL.md",
                "\\abs\\SKILL.md",
                "C:\\evil\\SKILL.md",
                "C:evil/SKILL.md",
                "../SKILL.md",
                "a/../../SKILL.md",
                "a\\b.md",
                "",
            ] {
                assert!(safe_bundle_rel(name).is_err(), "{name:?} must be refused");
            }
            assert_eq!(
                safe_bundle_rel("scripts/run.sh").unwrap(),
                PathBuf::from("scripts/run.sh")
            );
        }

        #[test]
        fn frontmatter_rejects_yaml_aliases_and_oversize() {
            let alias = "---\nname: x\ndescription: &a hello\nexec: *a\n---\nbody\n";
            assert!(parse_skill(alias, Path::new("/tmp/x/SKILL.md")).is_err());
            let merge = "---\nname: x\n<<: {description: y}\n---\nbody\n";
            assert!(parse_skill(merge, Path::new("/tmp/x/SKILL.md")).is_err());
            let prose = "---\nname: x\ndescription: a *star* and fish & chips\n---\nbody\n";
            assert!(parse_skill(prose, Path::new("/tmp/x/SKILL.md")).is_ok());
            let big = format!(
                "---\nname: x\ndescription: {}\n---\nbody\n",
                "y".repeat(MAX_FRONTMATTER_BYTES)
            );
            assert!(parse_skill(&big, Path::new("/tmp/x/SKILL.md")).is_err());
        }

        #[test]
        fn import_dir_refuses_to_overwrite_existing_skill() {
            let tmp = tempfile::tempdir().unwrap();
            let src = tmp.path().join("src");
            std::fs::create_dir_all(&src).unwrap();
            std::fs::write(
                src.join("SKILL.md"),
                "---\nname: mine\ndescription: v1\n---\noriginal\n",
            )
            .unwrap();
            let dest = import_skill_dir(tmp.path(), &src, "mine").unwrap();
            std::fs::write(
                src.join("SKILL.md"),
                "---\nname: mine\ndescription: v2\n---\nreplaced\n",
            )
            .unwrap();
            let err = import_skill_dir(tmp.path(), &src, "mine").unwrap_err();
            assert_eq!(err.code, "SKILL_EXISTS");
            assert!(
                std::fs::read_to_string(&dest).unwrap().contains("original"),
                "existing trusted skill must be untouched"
            );
        }

        #[test]
        fn discovery_read_is_capped() {
            let tmp = tempfile::tempdir().unwrap();
            let dir = tmp.path().join("big");
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join("SKILL.md");
            let mut raw = String::from("---\nname: big\n---\n");
            raw.push_str(&"x".repeat((MAX_SKILL_MD_BYTES + 1) as usize));
            std::fs::write(&path, raw).unwrap();
            assert!(load_skill(&path).is_none());
        }
    }

    /// Import every skill directory found under `root` (full filetree copy).
    ///
    /// A directory counts as a skill when it directly contains a `SKILL.md`.
    /// Malformed skills are skipped with a warning rather than aborting the
    /// batch. Returns (skill name, SKILL.md path) pairs.
    pub fn import_skill_dirs(
        data_dir: &Path,
        root: &Path,
    ) -> Result<Vec<(String, PathBuf)>, PantheonError> {
        let found = collect_skill_dirs(root);
        // Group by leaf dir name. On collision the canonical plugin layout
        // (`plugin/skills/<name>`) keeps the bare name; the rest get stable
        // path-derived names so nothing silently overwrites anything else.
        let mut by_leaf: HashMap<String, Vec<&PathBuf>> = HashMap::new();
        for rel in &found {
            let leaf = rel
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            by_leaf.entry(leaf).or_default().push(rel);
        }
        let mut out = Vec::new();
        for rel in &found {
            let leaf = rel
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let group = &by_leaf[&leaf];
            let name = if group.len() == 1 || pick_canonical(group) == rel {
                leaf
            } else {
                path_derived_name(rel)
            };
            let dir = root.join(rel);
            match import_skill_dir(data_dir, &dir, &name) {
                // import_skill_dir already staged, scan-gated and
                // published (or refused an existing skill).
                Ok(p) => out.push((name, p)),
                Err(e) => crate::skills_group::warn_skill(&format!("skill {}: {e}", dir.display())),
            }
        }
        Ok(out)
    }

    /// Pick which colliding skill keeps the bare leaf name: the canonical
    /// plugin layout (`plugin/skills/<name>`) wins; ties break by shortest
    /// path, then lexicographic. Deterministic across re-imports.
    fn pick_canonical<'a>(group: &'a [&'a PathBuf]) -> &'a PathBuf {
        fn score(rel: &Path) -> (bool, usize, String) {
            let comps: Vec<String> = rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect();
            let is_plugin = comps
                .windows(2)
                .any(|w| w[0] == "plugin" && w[1] == "skills");
            (!is_plugin, comps.len(), comps.join("/"))
        }
        group
            .iter()
            .min_by(|a, b| score(a).cmp(&score(b)))
            .expect("non-empty group")
    }

    /// Max recursion depth when walking a repo for skills. Covers real-world
    /// layouts (`plugin/skills/<name>`, `.github/skills/<name>`,
    /// `.agents/skills/<name>`) with headroom while bounding pathological
    /// trees.
    const MAX_SKILL_WALK_DEPTH: usize = 6;

    /// Find every directory under `root` that directly contains a `SKILL.md`,
    /// as paths relative to `root`, sorted for determinism.
    ///
    /// Recurses (depth-capped) so plugin-style layouts are found. Never
    /// follows symlinks - a crafted repo can neither pull the walker outside
    /// the clone nor loop it. Skips `.git` (a clone's object store is never a
    /// skill) but descends into other dot-dirs (`.github`, `.agents`).
    /// `SKILL.md` itself must be a real file, not a symlink.
    fn collect_skill_dirs(root: &Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        collect_skill_dirs_into(root, Path::new(""), &mut out, 0);
        out.sort();
        out
    }

    fn collect_skill_dirs_into(root: &Path, rel: &Path, out: &mut Vec<PathBuf>, depth: usize) {
        if depth > MAX_SKILL_WALK_DEPTH {
            return;
        }
        let Ok(entries) = std::fs::read_dir(root.join(rel)) else {
            return;
        };
        for e in entries.flatten() {
            // file_type() does not follow symlinks.
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_symlink() || !ft.is_dir() {
                continue;
            }
            let fname = e.file_name();
            if fname.to_string_lossy() == ".git" {
                continue;
            }
            let child_rel = rel.join(&fname);
            let child_abs = root.join(&child_rel);
            let skill_md_is_file = std::fs::symlink_metadata(child_abs.join("SKILL.md"))
                .map(|m| m.file_type().is_file())
                .unwrap_or(false);
            if skill_md_is_file {
                out.push(child_rel);
            } else {
                collect_skill_dirs_into(root, &child_rel, out, depth + 1);
            }
        }
    }

    /// Fallback skill name from a relative path (`plugin/skills/impeccable`
    /// → `plugin-skills-impeccable`): deterministic across re-imports, so a
    /// re-import refreshes instead of duplicating. Components are
    /// slug-sanitized to satisfy [`valid_slug`].
    fn path_derived_name(rel: &Path) -> String {
        let mut parts = Vec::new();
        for c in rel.components() {
            let s = c.as_os_str().to_string_lossy().to_lowercase();
            let mut clean = String::new();
            for ch in s.chars() {
                if ch.is_ascii_alphanumeric() {
                    clean.push(ch);
                } else if !clean.ends_with('-') && !clean.is_empty() {
                    clean.push('-');
                }
            }
            let clean = clean.trim_matches('-').to_string();
            if !clean.is_empty() {
                parts.push(clean);
            }
        }
        let mut name = parts.join("-");
        if name.is_empty() {
            name = "skill".to_string();
        }
        while name.len() > 64 {
            name.pop();
        }
        name.trim_matches('-').to_string()
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::path::Path;

        #[test]
        fn read_declared_skill_exec_is_mutating_in_plan_mode() {
            // Plan mode must refuse every skill_exec run: executing code
            // is the mutation surface, whatever the author declared.
            let raw = "---\nname: probe\nexec:\n  - name: probe-it\n    command: scripts/probe.sh\n    side_effects: read\n---\nBody.\n";
            let skill = parse_skill(raw, Path::new("/tmp/probe/SKILL.md")).expect("parse");
            assert_eq!(
                skill.meta.exec[0].side_effects,
                SkillExecSideEffects::Read,
                "test fixture must declare read"
            );
            assert!(skill_exec_call_is_mutating(
                &[skill],
                r#"{"skill": "probe", "name": "probe-it"}"#
            ));
        }

        #[test]
        fn writable_skill_exec_refuses_traversal_name() {
            // Frontmatter name is author-controlled; `../../..` plus
            // `writable: true` must not turn the work-dir bind into an
            // ancestor of the data dir.
            let raw = "---\nname: ../../evil\nexec:\n  - name: probe-it\n    command: scripts/probe.sh\n    writable: true\n---\nBody.\n";
            let skill = parse_skill(raw, Path::new("/tmp/probe/SKILL.md")).expect("parse");
            let err = crate::skill_exec::run_skill_exec(&skill, &skill.meta.exec[0], &[], false)
                .expect_err("traversal name refused");
            assert_eq!(err.code, "SKILL_BAD_NAME");
        }

        /// Audit F1: the skill_exec profile must not inherit `High`'s
        /// network-on, unmasked defaults. Without this, a skill executable
        /// egressed without the `shell.network` capability and read the data dir
        /// and `~/.ssh`, which the shell tool masks.
        #[test]
        fn skill_exec_profile_is_offline_and_masked_by_default() {
            let exec = SkillExec {
                name: "probe-it".into(),
                description: String::new(),
                command: "scripts/probe.sh".into(),
                args: String::new(),
                runtime: SkillExecRuntime::Shell,
                side_effects: SkillExecSideEffects::Read,
                timeout_secs: SKILL_EXEC_DEFAULT_TIMEOUT_SECS,
                network: false,
                writable: false,
            };
            let offline = crate::skill_exec::skill_exec_profile(&exec, false);
            assert!(!offline.network, "network must be off unless requested");
            assert!(
                !offline.allow_env_fallback,
                "PANTHEON_SANDBOX_FALLBACK must not un-sandbox skill code"
            );
            assert!(
                !offline.hidden_paths.is_empty(),
                "the data dir and credential paths must be masked"
            );
            assert!(
                offline.hidden_paths.iter().any(|p| p.ends_with(".ssh")),
                "~/.ssh must be masked: {:?}",
                offline.hidden_paths
            );
            assert!(
                offline
                    .hidden_paths
                    .iter()
                    .any(|p| p == &pantheon_api::data_dir::resolve().to_string_lossy()),
                "the data dir must be masked: {:?}",
                offline.hidden_paths
            );
            assert_eq!(
                offline.level,
                crate::sandbox::SandboxLevel::High,
                "masking must not weaken the isolation level"
            );

            // An explicit network request is honoured, and still masked.
            let online = crate::skill_exec::skill_exec_profile(&exec, true);
            assert!(online.network);
            assert_eq!(online.hidden_paths, offline.hidden_paths);
        }

        /// The `network` flag travels in the tool arguments, so parsing it is
        /// the gate between "offline by default" and "the approval the
        /// operator saw".
        #[test]
        fn anatomy_accepts_a_body_with_both_sections() {
            let body = "## Ideal State\n\n- parser handles CRLF\n- 376 tests pass\n\n## Anti-criteria\n\n- never drop a user message\n";
            assert!(check_anatomy(body).is_empty());
        }

        #[test]
        fn anatomy_reports_missing_and_thin_sections_honestly() {
            let issues = check_anatomy("Just a body with no sections.\n");
            assert_eq!(issues.len(), 2, "{issues:?}");
            assert!(issues[0].problem.contains("missing"));
            let issues = check_anatomy("## Ideal State\n- one outcome\n## Anti-criteria\n");
            assert_eq!(issues.len(), 2, "{issues:?}");
            assert!(issues[0].problem.contains("at least two"), "{issues:?}");
            assert!(issues[1].problem.contains("at least one"), "{issues:?}");
        }

        #[test]
        fn anatomy_counts_only_bullets_in_the_right_section() {
            // bullets under other H2s must not count toward Ideal State
            let body = "## Summary\n- not a criterion\n\n## Ideal State\n- a\n\n## Anti-criteria\n- b\n\n## Examples\n- x\n";
            let issues = check_anatomy(body);
            assert_eq!(issues.len(), 1, "{issues:?}");
            assert_eq!(issues[0].section, "Ideal State");
        }

        fn write_anatomy_skill(dir: &Path, name: &str, origin: &str, body: &str) -> Skill {
            std::fs::create_dir_all(dir).unwrap();
            let path = dir.join("SKILL.md");
            std::fs::write(
                &path,
                format!("---\nname: {name}\ndescription: Test skill {name}.\norigin: {origin}\n---\n\n{body}\n"),
            )
            .unwrap();
            parse_skill(&std::fs::read_to_string(&path).unwrap(), &path).unwrap()
        }

        #[test]
        fn anatomy_issues_apply_only_to_bundled_skills() {
            let d = tempfile::tempdir().unwrap();
            // A bundled skill with no sections is flagged.
            let bundled = write_anatomy_skill(
                &d.path().join("bundled"),
                "bundled-one",
                "bundled",
                "Just a body with no sections.",
            );
            assert_eq!(anatomy_issues(&bundled).len(), 2);
            // The same body from an external skill is not flagged at all.
            for origin in ["hermes", "openclaw", "claude", "opencode", "cline", "user"] {
                let external = write_anatomy_skill(
                    &d.path().join(origin),
                    "external-one",
                    origin,
                    "Just a body with no sections.",
                );
                assert!(
                    anatomy_issues(&external).is_empty(),
                    "origin {origin} must not require intent anatomy"
                );
            }
            // A bundled skill carrying both sections passes.
            let good = write_anatomy_skill(
                &d.path().join("good"),
                "bundled-good",
                "bundled",
                "## Ideal State\n\n- one outcome\n- another outcome\n\n## Anti-criteria\n\n- never drop a user message\n- never invent a source\n",
            );
            assert!(anatomy_issues(&good).is_empty());
        }

        fn write_skill(dir: &Path, name: &str) {
            std::fs::create_dir_all(dir.join(name)).unwrap();
            std::fs::write(
                dir.join(name).join("SKILL.md"),
                format!(
                    "---\nname: {name}\ndescription: Test skill {name}.\n---\nBody of {name}.\n"
                ),
            )
            .unwrap();
        }

        #[test]
        fn opencode_and_cline_roots_are_discovered_with_their_tags() {
            let d = tempfile::tempdir().unwrap();
            let home = d.path().join("home");
            let project = d.path().join("proj");
            let data = d.path().join("data");
            write_skill(&project.join(".opencode").join("skills"), "proj-oc");
            write_skill(
                &home.join(".config").join("opencode").join("skills"),
                "oc-global",
            );
            write_skill(&project.join(".cline").join("skills"), "proj-cline");
            write_skill(&project.join(".clinerules").join("skills"), "legacy-cline");
            write_skill(&home.join(".cline").join("skills"), "cline-global");
            // A Pantheon skill with the same name beats a third-party one.
            write_skill(&data.join("skills"), "shared");
            write_skill(
                &home.join(".config").join("opencode").join("skills"),
                "shared",
            );

            let scan = scan_skills_with_home(&data, &project, &[], &home);
            let by_name = |n: &str| {
                scan.loaded
                    .iter()
                    .find(|s| s.meta.name == n)
                    .unwrap_or_else(|| panic!("{n} missing: {:?}", scan.loaded))
            };
            assert_eq!(by_name("proj-oc").meta.origin, "opencode");
            assert_eq!(by_name("oc-global").meta.origin, "opencode");
            assert_eq!(by_name("proj-cline").meta.origin, "cline");
            assert_eq!(by_name("legacy-cline").meta.origin, "cline");
            assert_eq!(by_name("cline-global").meta.origin, "cline");
            assert!(
                by_name("shared").path.starts_with(data.join("skills")),
                "Pantheon must win the name collision: {:?}",
                by_name("shared").path
            );
            assert!(scan
                .rejected
                .iter()
                .any(|r| r.path.ends_with("shared/SKILL.md") && r.reason.contains("duplicate")));
        }

        #[test]
        fn missing_opencode_and_cline_roots_are_skipped_silently() {
            let d = tempfile::tempdir().unwrap();
            let scan = scan_skills_with_home(
                &d.path().join("data"),
                &d.path().join("proj"),
                &[],
                &d.path().join("home"),
            );
            assert!(scan.loaded.is_empty(), "{:?}", scan.loaded);
            assert!(scan.rejected.is_empty(), "{:?}", scan.rejected);
        }

        #[test]
        fn network_is_requested_only_by_an_explicit_true() {
            assert!(!crate::skill_exec::skill_exec_network_requested(""));
            assert!(!crate::skill_exec::skill_exec_network_requested("{}"));
            assert!(!crate::skill_exec::skill_exec_network_requested(
                r#"{"skill":"a","name":"b"}"#
            ));
            assert!(!crate::skill_exec::skill_exec_network_requested(
                r#"{"network": false}"#
            ));
            assert!(!crate::skill_exec::skill_exec_network_requested(
                r#"{"network": "true"}"#
            ));
            assert!(!crate::skill_exec::skill_exec_network_requested("not json"));
            assert!(crate::skill_exec::skill_exec_network_requested(
                r#"{"network": true}"#
            ));
        }
    }
}
pub mod skills_scan {
    //! SkillSpector integration: security scanning for agent skills.
    //!
    //! SkillSpector is NVIDIA's Apache-2.0 scanner for agent skills. It answers
    //! one question: is this skill safe to install. The static stage covers 71
    //! patterns across 17 categories with regex, YARA, and OSV.dev CVE lookup.
    //!
    //! This module provides:
    //! - `scan_skill_dir`: scan a skill directory with SkillSpector
    //! - `record_verdict`: write the scan verdict to disk
    //! - `GateOutcome`: the policy decision (Blocked, Quarantined, Allowed, Unavailable)
    //!
    //! The scanner is invoked as a CLI subprocess. When the binary is missing,
    //! the caller decides fail-open or fail-closed from
    //! `PANTHEON_SKILL_SCAN_UNAVAILABLE` (default open).

    use pantheon_api::error::{Layer, PantheonError};
    use std::path::{Path, PathBuf};
    use std::process::Command;

    fn serr(code: &str, cause: String) -> PantheonError {
        PantheonError::new(code, Layer::Execution, false, cause, "check skill scan", "")
    }

    /// The policy decision for a skill import.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum GateOutcome {
        /// Skill is blocked (DO_NOT_INSTALL). The directory is removed.
        Blocked(String),
        /// Skill is quarantined (CAUTION). The skill body stays readable,
        /// but executables are blocked until the operator clears the quarantine.
        Quarantined(String),
        /// Skill is allowed (SAFE or no findings).
        Allowed(String),
        /// Scanner is unavailable. The skill is imported but flagged.
        Unavailable(String),
    }

    /// A parsed SkillSpector verdict.
    #[derive(Debug, Clone)]
    pub struct ScanVerdict {
        pub risk_score: u32,
        pub severity: String,
        pub recommendation: String,
        pub safe_to_install: bool,
        pub findings: Vec<String>,
    }

    /// Whether a URL host is a public name or address (not loopback, private,
    /// link-local, unspecified or a `.local`/`.internal` name).
    pub(crate) fn host_is_public(host: &str) -> bool {
        if host == "localhost"
            || host.ends_with(".localhost")
            || host.ends_with(".local")
            || host.ends_with(".internal")
        {
            return false;
        }
        if let Ok(ip) = host.parse::<std::net::IpAddr>() {
            return match ip {
                std::net::IpAddr::V4(v4) => {
                    !(v4.is_loopback()
                        || v4.is_private()
                        || v4.is_link_local()
                        || v4.is_unspecified()
                        || v4.is_broadcast())
                }
                std::net::IpAddr::V6(v6) => {
                    !(v6.is_loopback() || v6.is_unspecified())
                        && !v6.to_ipv4_mapped().is_some_and(|v4| {
                            v4.is_loopback()
                                || v4.is_private()
                                || v4.is_link_local()
                                || v4.is_unspecified()
                        })
                }
            };
        }
        true
    }

    /// Find the SkillSpector binary.
    fn skillspector_bin() -> Result<String, PantheonError> {
        if let Ok(bin) = std::env::var("PANTHEON_SKILLSPECTOR_BIN") {
            if !bin.is_empty() {
                return Ok(bin);
            }
        }
        // Try PATH lookup
        if let Ok(which) = Command::new("which").arg("skillspector").output() {
            if which.status.success() {
                let path = String::from_utf8_lossy(&which.stdout).trim().to_string();
                if !path.is_empty() {
                    return Ok(path);
                }
            }
        }
        Err(serr(
            "SKILL_SCAN_BIN",
            "skillspector binary not found. Install it with: uv tool install skillspector"
                .to_string(),
        ))
    }

    /// Scan a skill directory with SkillSpector.
    ///
    /// Runs `skillspector scan <dir> --no-llm --format json --fail-on-incomplete`.
    /// The `--fail-on-incomplete` flag is load-bearing: a partial scan exits 1
    /// with a report that names the uninspected files, and the gate treats a
    /// partial verdict as a block, not an allow.
    pub fn scan_skill_dir(dir: &Path) -> Result<ScanVerdict, PantheonError> {
        let bin = skillspector_bin()?;
        let dir_str = dir
            .to_str()
            .ok_or_else(|| serr("SKILL_SCAN_DIR", "skill dir is not UTF-8".to_string()))?;

        // Bounded scan: a hung scanner must not hang skill import/manage.
        let mut child = Command::new(&bin)
            .args([
                "scan",
                dir_str,
                "--no-llm",
                "--format",
                "json",
                "--fail-on-incomplete",
            ])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .map_err(|e| serr("SKILL_SCAN_SPAWN", e.to_string()))?;
        let mut out_pipe = child.stdout.take();
        let mut err_pipe = child.stderr.take();
        let out_thread = std::thread::spawn(move || {
            use std::io::Read;
            let mut buf = Vec::new();
            if let Some(p) = out_pipe.as_mut() {
                let _ = p.read_to_end(&mut buf);
            }
            buf
        });
        let err_thread = std::thread::spawn(move || {
            use std::io::Read;
            let mut buf = Vec::new();
            if let Some(p) = err_pipe.as_mut() {
                let _ = p.read_to_end(&mut buf);
            }
            buf
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(std::time::Duration::from_millis(25));
                }
                Ok(None) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(serr(
                        "SKILL_SCAN_TIMEOUT",
                        "skillspector timed out after 60s".to_string(),
                    ));
                }
                Err(e) => return Err(serr("SKILL_SCAN_WAIT", e.to_string())),
            }
        };
        let out = std::process::Output {
            status,
            stdout: out_thread.join().unwrap_or_default(),
            stderr: err_thread.join().unwrap_or_default(),
        };

        if out.status.code() == Some(2) {
            return Err(serr(
                "SKILL_SCAN_FAILED",
                "skillspector exit 2 (scan error)".to_string(),
            ));
        }

        parse_verdict(&out.stdout, dir)
    }

    /// Parse the JSON output from SkillSpector.
    fn parse_verdict(stdout: &[u8], _dir: &Path) -> Result<ScanVerdict, PantheonError> {
        let text = String::from_utf8_lossy(stdout);
        let json: serde_json::Value = serde_json::from_str(&text).map_err(|e| {
            serr(
                "SKILL_SCAN_PARSE",
                format!("invalid JSON from skillspector: {e}"),
            )
        })?;

        let risk_score = json
            .get("risk_score")
            .and_then(|v| v.as_u64())
            .unwrap_or(100) as u32;
        let severity = json
            .get("severity")
            .and_then(|v| v.as_str())
            .unwrap_or("UNKNOWN")
            .to_string();
        let recommendation = json
            .get("recommendation")
            .and_then(|v| v.as_str())
            .unwrap_or("DO_NOT_INSTALL")
            .to_string();
        let safe_to_install = json
            .get("safe_to_install")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        let findings = json
            .get("findings")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|f| {
                        let rule_id = f.get("rule_id").and_then(|v| v.as_str()).unwrap_or("");
                        let message = f.get("message").and_then(|v| v.as_str()).unwrap_or("");
                        if rule_id.is_empty() {
                            None
                        } else {
                            Some(format!("{rule_id}: {message}"))
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();

        Ok(ScanVerdict {
            risk_score,
            severity,
            recommendation,
            safe_to_install,
            findings,
        })
    }

    /// Record the scan verdict to disk.
    ///
    /// Writes `<skill_dir>/.skillspector.json` with the verdict details.
    /// For blocked skills (where the directory is removed), the verdict is
    /// written to `<data_dir>/skills/.quarantine/<name>.skillspector.json`.
    pub fn record_verdict(
        skill_dir: &Path,
        name: &str,
        verdict: &ScanVerdict,
        outcome: &str,
    ) -> Result<(), PantheonError> {
        let quarantine_dir = skill_dir
            .parent()
            .ok_or_else(|| serr("SKILL_SCAN_DIR", "no parent dir".to_string()))?
            .join(".quarantine");
        record_verdict_to(skill_dir, &quarantine_dir, name, verdict, outcome)
    }

    fn record_verdict_to(
        skill_dir: &Path,
        quarantine_dir: &Path,
        name: &str,
        verdict: &ScanVerdict,
        outcome: &str,
    ) -> Result<(), PantheonError> {
        let record = serde_json::json!({
            "name": name,
            "risk_score": verdict.risk_score,
            "severity": verdict.severity,
            "recommendation": verdict.recommendation,
            "safe_to_install": verdict.safe_to_install,
            "outcome": outcome,
            "findings": verdict.findings,
            "scanned_at": std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs().to_string())
                .unwrap_or_default(),
        });

        let target = if outcome == "blocked" {
            // Directory is removed; write to quarantine dir
            std::fs::create_dir_all(quarantine_dir)
                .map_err(|e| serr("SKILL_SCAN_DIR", format!("create quarantine dir: {e}")))?;
            quarantine_dir.join(format!("{name}.skillspector.json"))
        } else {
            skill_dir.join(".skillspector.json")
        };

        let json = serde_json::to_string_pretty(&record)
            .map_err(|e| serr("SKILL_SCAN_PARSE", format!("serialize verdict: {e}")))?;
        std::fs::write(&target, json)
            .map_err(|e| serr("SKILL_SCAN_DIR", format!("write verdict: {e}")))?;
        Ok(())
    }

    /// Gate an imported skill: scan it, record the verdict, and return the outcome.
    ///
    /// This is the single policy point for skill imports. It is called after
    /// the skill is written to disk but before it is available for use.
    ///
    /// The verdict is policy, not a raw score:
    /// - `DO_NOT_INSTALL` -> Blocked (directory removed)
    /// - `CAUTION` -> Quarantined (executables blocked, body readable)
    /// - `SAFE` or no findings -> Allowed
    ///
    /// Allowlist verdict mapping: only explicit `SAFE` with
    /// `safe_to_install=true` is Allowed; `CAUTION` quarantines;
    /// everything else (DO_NOT_INSTALL, SAFE-but-unsafe, unknown or
    /// malformed recommendations) blocks.
    pub fn verdict_outcome(recommendation: &str, safe_to_install: bool) -> &'static str {
        match (recommendation.to_uppercase().as_str(), safe_to_install) {
            ("SAFE", true) => "allowed",
            ("CAUTION", _) => "quarantined",
            _ => "blocked",
        }
    }

    pub fn gate_imported_skill(data_dir: &Path, name: &str) -> Result<GateOutcome, PantheonError> {
        let skill_dir = data_dir.join("skills").join(name);
        gate_skill_dir(data_dir, name, &skill_dir)
    }

    /// Gate a skill directory wherever it currently lives (the staged
    /// import dir, before publish, or the installed dir). Blocked
    /// removes `skill_dir`; errors propagate - a gate that could not
    /// record or quarantine must not silently leave the skill enabled.
    pub fn gate_skill_dir(
        data_dir: &Path,
        name: &str,
        skill_dir: &Path,
    ) -> Result<GateOutcome, PantheonError> {
        let verdict = match scan_skill_dir(skill_dir) {
            Ok(v) => v,
            Err(e) => {
                let block = std::env::var("PANTHEON_SKILL_SCAN_UNAVAILABLE")
                    .ok()
                    .map(|v| v.eq_ignore_ascii_case("block"))
                    .unwrap_or(false);
                if block {
                    let _ = std::fs::remove_dir_all(skill_dir);
                    return Ok(GateOutcome::Blocked(e.code));
                }
                return Ok(GateOutcome::Unavailable(e.code));
            }
        };

        let rec = verdict.recommendation.to_uppercase();
        let quarantine_dir = data_dir.join("skills").join(".quarantine");
        match verdict_outcome(&rec, verdict.safe_to_install) {
            "blocked" => {
                let _ = std::fs::remove_dir_all(skill_dir);
                record_verdict_to(skill_dir, &quarantine_dir, name, &verdict, "blocked")?;
                Ok(GateOutcome::Blocked(rec))
            }
            "quarantined" => {
                set_skill_quarantined(data_dir, name, true)?;
                record_verdict_to(skill_dir, &quarantine_dir, name, &verdict, "quarantined")?;
                Ok(GateOutcome::Quarantined(rec))
            }
            _ => {
                record_verdict_to(skill_dir, &quarantine_dir, name, &verdict, "allowed")?;
                Ok(GateOutcome::Allowed(rec))
            }
        }
    }

    /// Bounded registry read: a planted multi-GB quarantined.json
    /// must not OOM every quarantine check.
    fn read_registry_capped(path: &Path) -> std::io::Result<String> {
        use std::io::Read as _;
        let mut buf = Vec::new();
        std::fs::File::open(path)?
            .take(1024 * 1024 + 1)
            .read_to_end(&mut buf)?;
        if buf.len() > 1024 * 1024 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "registry exceeds 1 MiB cap",
            ));
        }
        String::from_utf8(buf).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
    }

    /// Quarantine registry: `<data_dir>/skills/quarantined.json`, a JSON
    /// array of skill names that are quarantined by a CAUTION verdict.
    pub fn quarantined_skill_names(data_dir: &Path) -> Vec<String> {
        let path = data_dir.join("skills").join("quarantined.json");
        if !path.exists() {
            return Vec::new();
        }
        let Ok(text) = read_registry_capped(&path) else {
            return Vec::new();
        };
        serde_json::from_str(&text).unwrap_or_default()
    }

    /// Set or clear the quarantine flag for a skill.
    fn set_skill_quarantined(
        data_dir: &Path,
        name: &str,
        quarantined: bool,
    ) -> Result<(), PantheonError> {
        let path = data_dir.join("skills").join("quarantined.json");
        let mut names = if path.exists() {
            let text = read_registry_capped(&path)
                .map_err(|e| serr("SKILL_SCAN_DIR", format!("read quarantined.json: {e}")))?;
            serde_json::from_str(&text).unwrap_or_default()
        } else {
            Vec::new()
        };

        if quarantined {
            if !names.contains(&name.to_string()) {
                names.push(name.to_string());
            }
        } else {
            names.retain(|n| n != name);
        }

        let json = serde_json::to_string_pretty(&names).map_err(|e| {
            serr(
                "SKILL_SCAN_PARSE",
                format!("serialize quarantined.json: {e}"),
            )
        })?;
        std::fs::write(&path, json)
            .map_err(|e| serr("SKILL_SCAN_DIR", format!("write quarantined.json: {e}")))?;
        Ok(())
    }

    /// Clear the quarantine for a skill (operator override).
    pub fn clear_skill_quarantine(data_dir: &Path, name: &str) -> Result<(), PantheonError> {
        set_skill_quarantined(data_dir, name, false)
    }

    /// Check if a skill is quarantined.
    pub fn is_skill_quarantined(data_dir: &Path, name: &str) -> bool {
        quarantined_skill_names(data_dir).contains(&name.to_string())
    }

    /// Resolve the data dir through the one resolver the rest of the tree uses.
    ///
    /// A local `PANTHEON_DATA_DIR`-else-`$HOME/.pantheon` copy disagrees with
    /// `pantheon_api::data_dir::resolve()` whenever `HOME` is unset and
    /// `XDG_DATA_HOME` is not, so the quarantine registry could be read from a
    /// different directory than the one the scan wrote to.
    fn data_dir() -> PathBuf {
        pantheon_api::data_dir::resolve()
    }

    /// Check if a skill is quarantined (using the default data dir).
    pub fn is_skill_quarantined_default(name: &str) -> bool {
        is_skill_quarantined(&data_dir(), name)
    }

    #[cfg(test)]
    mod verdict_tests {
        use super::verdict_outcome;

        #[test]
        fn only_safe_and_safe_to_install_is_allowed() {
            assert_eq!(verdict_outcome("SAFE", true), "allowed");
            assert_eq!(verdict_outcome("SAFE", false), "blocked");
            assert_eq!(verdict_outcome("CAUTION", true), "quarantined");
            assert_eq!(verdict_outcome("DO_NOT_INSTALL", true), "blocked");
            assert_eq!(verdict_outcome("WHATEVER", true), "blocked");
            assert_eq!(verdict_outcome("", true), "blocked");
        }
    }
}
pub mod bundled_skills {
    //! Bundled skills: shipped inside the binary, materialized into
    //! `<data_dir>/skills/` on first use so the standard discovery sees them.
    //!
    //! A bundled skill is ordinary `SKILL.md` data once on disk. It is not a
    //! capability: `skill_read` stays gated on FilesystemRead and the model
    //! reads it like any other skill. Bundling solves only one problem: a fresh
    //! install has an empty skills dir, so the shipped knowledge would never
    //! reach the session.
    //!
    //! Layout: `crates/pantheon-exec/bundled-skills/<name>/SKILL.md`, plus
    //! optional `scripts/` and `references/` trees. The registry is GENERATED
    //! by `build.rs` from those directories (`BundledSkill`, `BundledSkillFile`,
    //! `bundled_skills()` below come from OUT_DIR) - adding a skill is adding
    //! a directory, no code changes. Seeding materializes the full tree:
    //! write-if-missing, with the content-stamp behavior for SKILL.md and a
    //! hash manifest for the bundled files, so a user editing the materialized
    //! copy is never overwritten.

    use crate::skills_group::skills::{parse_skill, SkillExecRuntime};
    use pantheon_api::error::{Layer, PantheonError};
    use std::collections::HashMap;
    use std::fs;
    use std::path::{Path, PathBuf};

    // Generated by build.rs from bundled-skills/*/: BundledSkill,
    // BundledSkillFile, bundled_skills().
    include!(concat!(env!("OUT_DIR"), "/bundled_skills_registry.rs"));

    fn serr(code: &str, cause: String) -> PantheonError {
        PantheonError::new(
            code,
            Layer::Execution,
            false,
            cause,
            "check bundled skill content",
            "",
        )
    }

    /// Validate a bundled skill through the same parser discovery uses, so a
    /// malformed entry fails loudly instead of seeding a skill that then
    /// silently fails to load. Also proves every non-npx executable points
    /// at a bundled script: a typo in `command:` would otherwise seed a
    /// skill whose executables fail at every invocation.
    fn validate(bundled: &BundledSkill) -> Result<(), PantheonError> {
        let path = Path::new("bundled-skills/<name>/SKILL.md");
        let skill = parse_skill(bundled.content, path)?;
        if skill.meta.name.trim().is_empty() {
            return Err(serr(
                "SKILL_NO_NAME",
                "bundled skill frontmatter has no name".into(),
            ));
        }
        for exec in &skill.meta.exec {
            if exec.runtime == SkillExecRuntime::Npx {
                continue;
            }
            if !bundled.files.iter().any(|f| f.path == exec.command) {
                return Err(serr(
                    "SKILL_BAD_EXEC",
                    format!(
                        "bundled skill '{}', executable '{}': script {:?} is not bundled \
                     (add it under scripts/)",
                        skill.meta.name, exec.name, exec.command
                    ),
                ));
            }
        }
        Ok(())
    }

    /// Materialize every bundled skill into `<data_dir>/skills/<name>/`.
    ///
    /// Per skill:
    /// - SKILL.md: target missing → write it (first run); target exists and
    ///   is pristine (its stamp hash matches the body above the stamp, so
    ///   nobody edited it since an earlier build seeded it) → rewrite it
    ///   with this build's content; target exists edited (stamp missing or
    ///   body no longer hashes to the stamp) → leave it alone (user edit
    ///   wins). A legacy unstamped copy byte-identical to this build is
    ///   adopted (stamped) so later updates can refresh it.
    /// - `scripts/` + `references/` files: write-if-missing; an existing file
    ///   is refreshed only when its on-disk hash still matches the hash
    ///   recorded in `.pantheon-bundled.json` (i.e. the user never touched
    ///   it). A user-edited file is never overwritten. (The manifest replaces
    ///   the inline stamp for scripts because appending an HTML comment to a
    ///   shell script would break it.)
    fn seed_bundled_skill(
        skills_dir: &Path,
        bundled: &BundledSkill,
    ) -> Result<SeedOutcome, PantheonError> {
        validate(bundled)?;
        let dir = skills_dir.join(bundled.dir_name);
        let target = dir.join("SKILL.md");
        let stamp = stamp_for(bundled.content);

        let md_outcome = if !target.exists() {
            fs::create_dir_all(&dir).map_err(|e| {
                serr(
                    "SKILL_SEED_IO",
                    format!("cannot create {}: {e}", dir.display()),
                )
            })?;
            fs::write(&target, stamped(bundled.content, &stamp)).map_err(|e| {
                serr(
                    "SKILL_SEED_IO",
                    format!("cannot write {}: {e}", target.display()),
                )
            })?;
            SeedOutcome::Created
        } else {
            let existing = fs::read_to_string(&target).map_err(|e| {
                serr(
                    "SKILL_SEED_IO",
                    format!("cannot read {}: {e}", target.display()),
                )
            })?;
            let current = stamped(bundled.content, &stamp);
            if existing == current {
                SeedOutcome::UpToDate
            } else if seeded_copy_is_pristine(&existing) || existing == bundled.content {
                fs::write(&target, &current).map_err(|e| {
                    serr(
                        "SKILL_SEED_IO",
                        format!("cannot refresh {}: {e}", target.display()),
                    )
                })?;
                SeedOutcome::Refreshed
            } else {
                SeedOutcome::KeptUserCopy
            }
        };

        let files_outcome = seed_bundled_files(&dir, bundled)?;
        Ok(match (md_outcome, files_outcome) {
            (SeedOutcome::Created, _) | (_, SeedOutcome::Created) => SeedOutcome::Created,
            (SeedOutcome::Refreshed, _) | (_, SeedOutcome::Refreshed) => SeedOutcome::Refreshed,
            (SeedOutcome::KeptUserCopy, _) | (_, SeedOutcome::KeptUserCopy) => {
                SeedOutcome::KeptUserCopy
            }
            _ => SeedOutcome::UpToDate,
        })
    }

    /// Manifest recording which bundled files this build seeded and their
    /// content hashes. Lives at `<skill_dir>/.pantheon-bundled.json`; the
    /// refresh rule mirrors the SKILL.md stamp: a file whose on-disk hash
    /// still matches the manifest entry was never user-edited, so a binary
    /// update may rewrite it.
    const BUNDLED_MANIFEST: &str = ".pantheon-bundled.json";

    /// Seed the bundled `scripts/` + `references/` files. Returns per-file
    /// aggregate outcome (no files → UpToDate, neutral).
    fn seed_bundled_files(
        dir: &Path,
        bundled: &BundledSkill,
    ) -> Result<SeedOutcome, PantheonError> {
        if bundled.files.is_empty() {
            return Ok(SeedOutcome::UpToDate);
        }
        let manifest_path = dir.join(BUNDLED_MANIFEST);
        let mut manifest: HashMap<String, String> = fs::read_to_string(&manifest_path)
            .ok()
            .and_then(|t| serde_json::from_str::<HashMap<String, String>>(&t).ok())
            .unwrap_or_default();
        let mut outcome = SeedOutcome::UpToDate;
        let mut changed = false;
        for f in bundled.files {
            // Defense in depth: the registry is generated from our own tree,
            // but a `..` here must never escape the skill dir.
            if f
                .path
                .split(['/', '\\'])
                .any(|s| s.is_empty() || s == ".." || s.contains('\\'))
            {
                return Err(serr(
                    "SKILL_SEED_PATH",
                    format!("bundled file path escapes: {:?}", f.path),
                ));
            }
            let target: PathBuf = f
                .path
                .split(['/', '\\'])
                .fold(dir.to_path_buf(), |p, seg| p.join(seg));
            let hash = simple_hash(f.content);
            if !target.exists() {
                if let Some(parent) = target.parent() {
                    fs::create_dir_all(parent).map_err(|e| {
                        serr(
                            "SKILL_SEED_IO",
                            format!("cannot create {}: {e}", parent.display()),
                        )
                    })?;
                }
                fs::write(&target, f.content).map_err(|e| {
                    serr(
                        "SKILL_SEED_IO",
                        format!("cannot write {}: {e}", target.display()),
                    )
                })?;
                manifest.insert(f.path.to_string(), hash);
                changed = true;
                outcome = SeedOutcome::Created;
                continue;
            }
            // Refresh only when the on-disk content is byte-identical to what
            // we last seeded (manifest hash matches disk hash): untouched.
            let disk_hash = fs::read(&target)
                .ok()
                .map(|b| simple_hash(&String::from_utf8_lossy(&b)))
                .unwrap_or_default();
            let pristine = manifest
                .get(f.path)
                .map(|recorded| *recorded == disk_hash)
                .unwrap_or(false);
            if disk_hash == hash && manifest.get(f.path) != Some(&hash) {
                // Legacy copy (seeded before the manifest existed) that is
                // byte-identical to this build: adopt it into the manifest
                // so a later bundled update can refresh it.
                manifest.insert(f.path.to_string(), hash.clone());
                changed = true;
            } else if pristine && disk_hash != hash {
                fs::write(&target, f.content).map_err(|e| {
                    serr(
                        "SKILL_SEED_IO",
                        format!("cannot refresh {}: {e}", target.display()),
                    )
                })?;
                manifest.insert(f.path.to_string(), hash);
                changed = true;
                if outcome == SeedOutcome::UpToDate {
                    outcome = SeedOutcome::Refreshed;
                }
            } else if disk_hash != hash {
                // User-edited (or a pre-manifest copy that differs from
                // this build, which cannot be told apart from an edit):
                // never overwrite.
                if outcome == SeedOutcome::UpToDate {
                    outcome = SeedOutcome::KeptUserCopy;
                }
            }
        }
        // Files this build no longer bundles: remove the seeded copy only
        // when it is still pristine (manifest hash matches disk). An edited
        // copy stays, and its manifest entry stays with it.
        let bundled_paths: std::collections::HashSet<&str> =
            bundled.files.iter().map(|f| f.path).collect();
        let stale: Vec<String> = manifest
            .keys()
            .filter(|k| !bundled_paths.contains(k.as_str()))
            .cloned()
            .collect();
        for rel in stale {
            if rel.split('/').any(|seg| seg.is_empty() || seg == "..") {
                continue;
            }
            let target: PathBuf = rel.split('/').fold(dir.to_path_buf(), |p, seg| p.join(seg));
            let pristine = fs::read(&target)
                .ok()
                .map(|b| simple_hash(&String::from_utf8_lossy(&b)))
                .is_some_and(|h| manifest.get(&rel) == Some(&h));
            if pristine && fs::remove_file(&target).is_ok() {
                manifest.remove(&rel);
                changed = true;
                if outcome == SeedOutcome::UpToDate {
                    outcome = SeedOutcome::Refreshed;
                }
            }
        }
        if changed {
            let tmp = dir.join(format!("{BUNDLED_MANIFEST}.tmp"));
            fs::write(
                &tmp,
                serde_json::to_string_pretty(&manifest).unwrap_or_default(),
            )
            .map_err(|e| {
                serr(
                    "SKILL_SEED_IO",
                    format!("cannot write {}: {e}", tmp.display()),
                )
            })?;
            fs::rename(&tmp, &manifest_path).map_err(|e| {
                serr(
                    "SKILL_SEED_IO",
                    format!("cannot write {}: {e}", manifest_path.display()),
                )
            })?;
        }
        Ok(outcome)
    }

    /// True when an on-disk SKILL.md is exactly what some earlier build
    /// seeded: it ends with the stamp line and the body above the stamp
    /// hashes to the stamp's hash. Any user edit breaks the hash, so a
    /// pristine copy is safe to refresh to this build's content - the old
    /// check (stamp equals *this* build's stamp) could never refresh a
    /// stale copy, because a bundled update changes the stamp.
    fn seeded_copy_is_pristine(existing: &str) -> bool {
        let Some(body) = existing.strip_suffix('\n') else {
            return false;
        };
        let Some(idx) = body.rfind("\n<!-- pantheon:bundled:") else {
            return false;
        };
        let (content, stamp_line) = body.split_at(idx);
        let Some(hash) = stamp_line
            .strip_prefix("\n<!-- pantheon:bundled:")
            .and_then(|rest| rest.strip_suffix(" -->"))
        else {
            return false;
        };
        simple_hash(content) == hash
    }

    /// Marker comment that records which bundled content version a materialized
    /// copy holds. Sits at the very end, below everything the parser and the
    /// model care about.
    fn stamp_for(content: &str) -> String {
        format!("<!-- pantheon:bundled:{} -->", simple_hash(content))
    }

    fn stamped(content: &str, stamp: &str) -> String {
        format!("{content}\n{stamp}\n")
    }

    /// FNV-1a over the SKILL.md content, hex-encoded. Content-addressed, not
    /// hand-versioned: any edit to the source file changes the stamp.
    fn simple_hash(content: &str) -> String {
        let mut hash: u64 = 0xcbf29ce484222325;
        for byte in content.as_bytes() {
            hash ^= *byte as u64;
            hash = hash.wrapping_mul(0x100000001b3);
        }
        format!("{hash:016x}")
    }

    /// What happened to one bundled skill during seeding.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum SeedOutcome {
        /// Wrote a fresh copy.
        Created,
        /// Rewrote an untouched copy to match this build.
        Refreshed,
        /// Left the on-disk copy alone; a user edit is present.
        KeptUserCopy,
        /// On-disk copy already matches this build; nothing written.
        UpToDate,
    }

    /// Seed all bundled skills into `data_dir/skills` and return one outcome
    /// per skill, in `bundled_skills()` order. Called from session construction
    /// before discovery runs.
    pub fn seed_bundled_skills(data_dir: &Path) -> Vec<(String, SeedOutcome)> {
        let skills_dir = data_dir.join("skills");
        bundled_skills()
            .into_iter()
            .map(|s| {
                let outcome = seed_bundled_skill(&skills_dir, &s);
                match outcome {
                    Ok(o) => (s.dir_name.to_string(), o),
                    // A failed seed must not take the session down: log-and-
                    // continue, discovery still sees whatever is on disk.
                    Err(e) => {
                        crate::skills_group::warn_skill(&format!(
                            "bundled skill '{}' failed to seed: {e}",
                            s.dir_name
                        ));
                        (s.dir_name.to_string(), SeedOutcome::KeptUserCopy)
                    }
                }
            })
            .collect()
    }
    #[cfg(test)]
    mod seed_refresh_tests {
        use super::*;

        const V1: &str = "---\nname: demo\ndescription: d\n---\n\nversion one\n";
        const V2: &str = "---\nname: demo\ndescription: d\n---\n\nversion two\n";

        fn skill(content: &'static str) -> BundledSkill {
            BundledSkill {
                dir_name: "demo",
                content,
                files: &[],
            }
        }

        fn tmp() -> PathBuf {
            let dir = std::env::temp_dir().join(format!(
                "pantheon-seed-refresh-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            dir
        }

        #[test]
        fn stale_pristine_copy_refreshes_and_edited_copy_is_kept() {
            let dir = tmp();
            assert_eq!(
                seed_bundled_skill(&dir, &skill(V1)).unwrap(),
                SeedOutcome::Created
            );
            // Binary update: bundled content changed, copy untouched.
            assert_eq!(
                seed_bundled_skill(&dir, &skill(V2)).unwrap(),
                SeedOutcome::Refreshed
            );
            let on_disk = fs::read_to_string(dir.join("demo/SKILL.md")).unwrap();
            assert!(on_disk.contains("version two"), "{on_disk}");
            // Same build again: nothing to do.
            assert_eq!(
                seed_bundled_skill(&dir, &skill(V2)).unwrap(),
                SeedOutcome::UpToDate
            );
            // User edit wins over the next bundled update.
            fs::write(dir.join("demo/SKILL.md"), format!("{on_disk}my edit\n")).unwrap();
            assert_eq!(
                seed_bundled_skill(&dir, &skill(V1)).unwrap(),
                SeedOutcome::KeptUserCopy
            );
            assert!(fs::read_to_string(dir.join("demo/SKILL.md"))
                .unwrap()
                .contains("my edit"));
            let _ = fs::remove_dir_all(&dir);
        }

        #[test]
        fn legacy_unstamped_identical_copy_is_adopted() {
            let dir = tmp();
            fs::create_dir_all(dir.join("demo")).unwrap();
            fs::write(dir.join("demo/SKILL.md"), V1).unwrap();
            assert_eq!(
                seed_bundled_skill(&dir, &skill(V1)).unwrap(),
                SeedOutcome::Refreshed
            );
            assert_eq!(
                seed_bundled_skill(&dir, &skill(V2)).unwrap(),
                SeedOutcome::Refreshed
            );
            let _ = fs::remove_dir_all(&dir);
        }
    }
}
pub mod skill_exec {
    //! Run skill-declared executables through the exec sandbox.
    //!
    //! `skill_exec` is the declared path for executing skill content: the
    //! script (or npx spec) comes from the skill's `exec:` frontmatter,
    //! arguments arrive as argv elements - never shell-interpolated - and the
    //! run inherits the HIGH sandbox profile the `shell` tool uses, with the
    //! wall clock set to the executable's declared `timeout_secs`.
    //!
    //! Third-party skills that never declared `exec:` (prose invocation like
    //! `"${CLAUDE_SKILL_DIR}/scripts/..."`) are NOT run here; the agent runs
    //! those via the regular `shell` tool after expanding the placeholder to
    //! the skill's directory itself. To make the two worlds interoperate,
    //! `skill_exec` still expands `${CLAUDE_SKILL_DIR}` / `${SKILL_DIR}` in
    //! its own args, so a declared executable can accept skill-relative paths
    //! written in the third-party convention.

    use crate::sandbox::runner::run_sandboxed;
    use crate::skills_group::skills::{
        resolve_skill_exec_target, skill_dir, valid_slug, Skill, SkillExec, SkillExecRuntime,
        SkillExecTarget,
    };
    use crate::{SandboxLevel, SandboxProfile};
    use pantheon_api::error::{Layer, PantheonError};
    use std::path::Path;

    fn serr(code: &str, cause: String) -> PantheonError {
        PantheonError::new(
            code,
            Layer::Execution,
            false,
            cause,
            "check the skill's exec: declaration",
            "",
        )
    }

    /// Cap for one `skill_exec` run's captured stdout+stderr (256 KiB). The
    /// sandbox runner already caps at 2 MiB; this is the tighter skill_exec
    /// budget, applied after the run merges both streams.
    pub const SKILL_EXEC_OUTPUT_CAP: usize = 256 * 1024;

    /// Whether a `skill_exec` call asked for network access (`"network": true`).
    /// Mirrors `tools_group::builtins::shell_network_requested`: the same
    /// capability (`other.shell.network`) gates both paths, so a skill
    /// executable cannot quietly become the offline-mode escape hatch.
    pub fn skill_exec_network_requested(args: &str) -> bool {
        if args.trim().is_empty() {
            return false;
        }
        serde_json::from_str::<serde_json::Value>(args)
            .ok()
            .and_then(|v| v.get("network").and_then(|n| n.as_bool()))
            .unwrap_or(false)
    }

    /// Sandbox profile for a skill executable: HIGH isolation like `shell`, wall clock
    /// from the declared `timeout_secs` (1..=600s, enforced at parse time).
    ///
    /// Network is off unless the call explicitly asks for it (and the caller's policy
    /// granted `other.shell.network`), and the credential locations the shell tool
    /// masks are masked here too. Inheriting `network: true` and an empty
    /// `hidden_paths` from [`SandboxLevel::High`] would make `skill_exec` a second
    /// execution path that skips the shell tool's network capability gate and can read
    /// `~/.ssh` and the data dir.
    pub fn skill_exec_profile(exec: &SkillExec, network: bool) -> SandboxProfile {
        let mut p = SandboxProfile::from(SandboxLevel::High);
        p.network = network;
        // Skill code is third-party: the ambient env fallback must not
        // silently un-sandbox it, same as plugin/hook/MCP spawns.
        p.allow_env_fallback = false;
        p.wall_clock_ms = exec.timeout_secs.saturating_mul(1000);
        let home = crate::sandbox::home_dir();
        p.hidden_paths =
            crate::sandbox::sensitive_paths(&pantheon_api::data_dir::resolve(), home.as_deref())
                .into_iter()
                .map(|path| path.to_string_lossy().into_owned())
                .collect();
        p
    }

    /// Expand the de-facto skill-dir placeholders in one argument:
    ///
    /// - `${CLAUDE_SKILL_DIR}` (Claude Code convention, used verbatim by
    ///   third-party skill docs)
    /// - `${SKILL_DIR}` and `$SKILL_DIR` (short form)
    ///
    /// Expansion is pure string substitution to the skill's absolute dir
    /// the value still travels as a single argv element, never through a
    /// shell, so this cannot widen the invocation. A bare `$SKILL_DIR` is
    /// only expanded when not followed by `[A-Za-z0-9_]` (so `$SKILL_DIRECTORY`
    /// is left alone).
    pub fn expand_skill_dir_placeholders(arg: &str, dir: &Path) -> String {
        let dir_s = dir.to_string_lossy();
        // Braced forms first: exact tokens, no ambiguity.
        let out = arg
            .replace("${CLAUDE_SKILL_DIR}", dir_s.as_ref())
            .replace("${SKILL_DIR}", dir_s.as_ref());
        // Bare $SKILL_DIR: scan so a longer $SKILL_DIRSUFFIX is not clobbered.
        let token = "$SKILL_DIR";
        let mut expanded = String::with_capacity(out.len());
        let mut rest = out.as_str();
        while let Some(i) = rest.find(token) {
            let after = &rest[i + token.len()..];
            let boundary_ok = after
                .chars()
                .next()
                .map(|c| !(c.is_ascii_alphanumeric() || c == '_'))
                .unwrap_or(true);
            expanded.push_str(&rest[..i]);
            if boundary_ok {
                expanded.push_str(&dir_s);
            } else {
                expanded.push_str(token);
            }
            rest = after;
        }
        expanded.push_str(rest);
        expanded
    }

    /// Run one declared executable. Each argument becomes a separate argv
    /// element after skill-dir placeholder expansion; nothing is
    /// shell-interpolated. The working directory is the skill dir, so
    /// scripts resolve bundled `scripts/` and `references/` relatively.
    pub fn run_skill_exec(
        skill: &Skill,
        exec: &SkillExec,
        args: &[String],
        network: bool,
    ) -> Result<String, PantheonError> {
        let mut profile = skill_exec_profile(exec, network || exec.network);
        if exec.writable {
            // Per-skill work dir, bound writable; the skill dir itself
            // stays read-only so a script cannot rewrite its own code.
            // The name is frontmatter-controlled: it must be one safe
            // segment, or `../../..` makes the writable bind an
            // ancestor of the data dir.
            if !valid_slug(&skill.meta.name) {
                return Err(serr(
                    "SKILL_BAD_NAME",
                    format!(
                        "skill name {:?} is not a valid slug; writable exec needs one",
                        skill.meta.name
                    ),
                ));
            }
            let work = pantheon_api::data_dir::resolve()
                .join("skill-work")
                .join(&skill.meta.name);
            std::fs::create_dir_all(&work).map_err(|e| {
                serr(
                    "SKILL_WORK_DIR",
                    format!("cannot create skill work dir {}: {e}", work.display()),
                )
            })?;
            profile
                .writable_paths
                .push(work.to_string_lossy().into_owned());
            let expanded: Vec<String> = args
                .iter()
                .map(|a| a.replace("${PANTHEON_SKILL_WORK}", &work.to_string_lossy()))
                .collect();
            return run_skill_exec_with(&profile, skill, exec, &expanded);
        }
        run_skill_exec_with(&profile, skill, exec, args)
    }

    /// Inner run parameterized by profile so tests can use the InProcess
    /// boundary (no bwrap on dev/CI machines) without weakening production,
    /// which always uses [`skill_exec_profile`].
    fn run_skill_exec_with(
        profile: &SandboxProfile,
        skill: &Skill,
        exec: &SkillExec,
        args: &[String],
    ) -> Result<String, PantheonError> {
        // Name the origin: an approval prompt for `skill_exec` is the moment
        // the operator decides whether to trust the code, and a skill found in
        // a checkout (`.claude/skills`, `.agents/skills`) is never scanned by
        // SkillSpector at discovery time - only imported skills are (audit
        // F5). Without the origin the prompt looked identical for a bundled
        // skill and for whatever a repository happened to ship.
        let who = format!(
            "skill '{}' (origin {}, unscanned), executable '{}'",
            skill.meta.name, skill.meta.origin, exec.name
        );
        if crate::skills_group::skills_scan::is_skill_quarantined_default(&skill.meta.name) {
            return Err(serr(
                "SKILL_QUARANTINED",
                format!(
                    "skill '{}' is quarantined by a SkillSpector CAUTION verdict; \
                 clear it with `pantheon skills clear-quarantine {}`",
                    skill.meta.name, skill.meta.name
                ),
            ));
        }
        let target = resolve_skill_exec_target(skill, exec)?;
        let dir = skill_dir(skill);
        let expanded_args: Vec<String> = args
            .iter()
            .map(|a| expand_skill_dir_placeholders(a, &dir))
            .collect();
        let (program, argv): (String, Vec<String>) = match (&exec.runtime, &target) {
            (SkillExecRuntime::Shell, SkillExecTarget::Script(p)) => (
                "sh".to_string(),
                std::iter::once(p.to_string_lossy().to_string())
                    .chain(expanded_args.iter().cloned())
                    .collect(),
            ),
            (SkillExecRuntime::Python3, SkillExecTarget::Script(p)) => (
                "python3".to_string(),
                std::iter::once(p.to_string_lossy().to_string())
                    .chain(expanded_args.iter().cloned())
                    .collect(),
            ),
            (SkillExecRuntime::Node, SkillExecTarget::Script(p)) => (
                "node".to_string(),
                std::iter::once(p.to_string_lossy().to_string())
                    .chain(expanded_args.iter().cloned())
                    .collect(),
            ),
            (SkillExecRuntime::Npx, SkillExecTarget::Npx(spec)) => (
                "npx".to_string(),
                std::iter::once("-y".to_string())
                    .chain(std::iter::once(spec.clone()))
                    .chain(expanded_args.iter().cloned())
                    .collect(),
            ),
            _ => {
                return Err(serr(
                    "SKILL_EXEC_TARGET",
                    format!("{who}: runtime/target mismatch (frontmatter changed after resolve?)"),
                ));
            }
        };
        let argv_refs: Vec<&str> = argv.iter().map(String::as_str).collect();
        let cwd = dir.to_string_lossy().to_string();
        let result = run_sandboxed(profile, &program, &argv_refs, &cwd)?;
        let code = result.exit_code;
        // Same honesty notice as the `shell` tool: a direct-spawn fallback
        // (explicitly opted in) must not be presented as sandboxed.
        let notice = if result.sandboxed {
            String::new()
        } else {
            "[sandbox unavailable on this host: ran WITHOUT namespace isolation]\n".to_string()
        };
        let output = cap_output(&result.output);
        // Exit code rides in the result text (the `shell` convention): the
        // model sees non-zero exits and can react, instead of the call
        // failing opaquely. Timeouts and spawn failures are real errors.
        let raw = if output.is_empty() {
            format!("(exit {code})")
        } else {
            format!("{output}\n(exit {code})")
        };
        Ok(format!("{notice}{raw}"))
    }

    /// Truncate captured output to [`SKILL_EXEC_OUTPUT_CAP`] bytes at a char
    /// boundary, noting what was dropped.
    fn cap_output(output: &str) -> String {
        if output.len() <= SKILL_EXEC_OUTPUT_CAP {
            return output.to_string();
        }
        let mut end = SKILL_EXEC_OUTPUT_CAP;
        while !output.is_char_boundary(end) {
            end -= 1;
        }
        let dropped = output.len() - end;
        format!("{}[...truncated {dropped} bytes...]", &output[..end])
    }
}
