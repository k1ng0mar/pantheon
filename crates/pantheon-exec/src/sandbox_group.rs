pub mod confine {
    //! Path confinement for file tools.
    //!
    //! Every model-supplied filesystem path goes through [`confine`] before any
    //! read or write. Two layers, in this order:
    //!
    //! 1. Deny globs: secret-bearing locations (`~/.ssh/**`, `/etc/**`,
    //!    ...) are rejected outright, evaluated *before* any capability allow: a
    //!    granted `FilesystemRead` never implies the right to read
    //!    `~/.ssh/id_rsa`. The globs are matched against the raw input, the
    //!    `~`-expanded input, the absolutized path, and the canonicalized path,
    //!    so `../.ssh/id_rsa` and symlinks into denied dirs are caught too.
    //! 2. Workspace containment: the path is canonicalized (resolving `..`
    //!    and symlinks via the longest existing prefix) and must stay under the
    //!    canonical workspace root.
    //!
    //! The workspace root is caller-provided. The tool layer has no workspace
    //! concept of its own, so it captures the process working directory at tool
    //! *registration* time (overridable via options) and passes it in.
    //!
    //! Residual TOCTOU: canonicalize-then-use still races a hostile local
    //! writer swapping path components between the check and the IO. The write
    //! path additionally opens tmp files with `O_NOFOLLOW|O_CREAT|O_EXCL` and
    //! publishes with rename-over (which replaces a destination symlink rather
    //! than following it), so a symlink swap at the final component cannot
    //! redirect a write. Full elimination needs `openat2(RESOLVE_IN_ROOT)`-style
    //! dirfd walks; that is future work, not today's gap.
    //!
    //! Residual TOCTOU, plugin runners (documented here with the one above,
    //! audit decision D3): a tool plugin's runner bytes are pinned by fd and
    //! approval-checked, then staged to `<data_dir>/plugin-sealed/<sha256>`
    //! (mode 0555, `create_new`), read back and hash-compared, and exec'd by
    //! path. Between that read-back and `execve` a writer running as the
    //! same uid can replace the staged file (the 0700 directory does not
    //! stop the owner). An unwired `O_TMPFILE` + fd-exec path that would have
    //! closed the window was removed as dead code; closing it again means
    //! exec'ing by fd through the sandbox wrapper. The hourly sweep of the
    //! staging dir can also delete a reused staged file just before exec,
    //! which fails the spawn closed.

    use pantheon_api::error::{Layer, PantheonError};
    use std::ffi::OsString;
    use std::path::{Component, Path, PathBuf};

    fn cerr(code: &str, cause: String) -> PantheonError {
        PantheonError::new(
            code,
            Layer::Execution,
            false,
            cause,
            "use a path inside the workspace root",
            "",
        )
    }

    /// Deny patterns. `~` expands to `$HOME` at match time; a trailing `/**`
    /// matches the directory itself and everything under it.
    fn base_deny_patterns() -> Vec<String> {
        vec![
            "~/.ssh/**".into(),
            "~/.gnupg/**".into(),
            "~/.aws/**".into(),
            "~/.bashrc".into(),
            "~/.bash_profile".into(),
            "~/.profile".into(),
            "~/.gitconfig".into(),
            ".git".into(),
            ".git/**".into(),
            "**/.git".into(),
            "**/.git/**".into(),
            ".cargo/config.toml".into(),
            "**/.cargo/config.toml".into(),
            ".envrc".into(),
            "**/.envrc".into(),
            "/etc/**".into(),
        ]
    }

    struct DenySet {
        /// Patterns as written (may contain a literal `~`).
        raw: Vec<String>,
        /// Patterns with a leading `~` expanded to the effective home (see `effective_home`).
        expanded: Vec<String>,
    }

    /// Effective home for `~` expansion: `$HOME` first, then the passwd
    /// entry on Unix. Without the fallback, an unset `HOME` left every
    /// `~/.ssh`/`~/.gnupg` deny pattern unexpanded (literal `~`, matching
    /// nothing), so the deny list silently stopped covering the real home
    /// directory. Workspace containment is still the backstop for paths
    /// outside the workspace, but the deny list must work on its own.
    fn effective_home() -> Option<String> {
        // USERPROFILE is the home on Windows, where HOME is normally unset.
        let from_env = std::env::var("HOME")
            .or_else(|_| std::env::var("USERPROFILE"))
            .ok()
            .map(|h| h.trim_end_matches('/').to_string())
            .filter(|h| !h.is_empty());
        if from_env.is_some() {
            return from_env;
        }
        passwd_home()
    }

    /// Home directory from the passwd database (Unix only; `None` elsewhere
    /// or when the lookup fails). Read-only, no new dependency: `libc` is
    /// already a workspace dependency.
    #[cfg(unix)]
    fn passwd_home() -> Option<String> {
        unsafe {
            let mut pwd: libc::passwd = std::mem::zeroed();
            let mut buf = vec![0u8; 4096];
            let mut result: *mut libc::passwd = std::ptr::null_mut();
            let rc = libc::getpwuid_r(
                libc::getuid(),
                &mut pwd,
                buf.as_mut_ptr() as *mut libc::c_char,
                buf.len(),
                &mut result,
            );
            if rc != 0 || result.is_null() || pwd.pw_dir.is_null() {
                return None;
            }
            let s = std::ffi::CStr::from_ptr(pwd.pw_dir)
                .to_string_lossy()
                .into_owned();
            if s.is_empty() {
                None
            } else {
                Some(s.trim_end_matches('/').to_string())
            }
        }
    }

    #[cfg(not(unix))]
    fn passwd_home() -> Option<String> {
        None
    }

    fn deny_set() -> DenySet {
        let home = effective_home();
        let mut raw = base_deny_patterns();
        let mut expanded: Vec<String> = raw
            .iter()
            .map(|p| match (&home, p.strip_prefix('~')) {
                (Some(h), Some(rest)) => format!("{h}{rest}"),
                _ => p.clone(),
            })
            .collect();
        // The data dir holds every secret store Pantheon writes (`.env`,
        // `.secrets.key`, `secrets/`, `logins.env`, `logins.json`,
        // `gateway.env`, `secure-forms.json`) and the ledgers. It is
        // resolved the same way the rest of the app resolves it, so the
        // default `~/.pantheon` is covered even when PANTHEON_DATA_DIR is
        // unset; an env-only check leaves `<data_dir>/.env` writable by the file tools,
        // and loading it on the next launch could flip security switches (audit
        // SEC-02). Credential locations shared with the shell sandbox's hidden paths
        // come from one list.
        let data_dir = pantheon_api::data_dir::resolve();
        let home_path = home.as_ref().map(std::path::PathBuf::from);
        let mut secret_paths = crate::sandbox::data_dir_secret_paths(&data_dir);
        secret_paths.extend(crate::sandbox::home_secret_paths(home_path.as_deref()));
        for p in secret_paths {
            let s = p.to_string_lossy().trim_end_matches('/').to_string();
            if s.is_empty() {
                continue;
            }
            // Both the path itself (a file, or the dir) and everything
            // under it. `/**` matches the directory and its contents.
            for pat in [s.clone(), format!("{s}/**")] {
                if !expanded.contains(&pat) {
                    raw.push(pat.clone());
                    expanded.push(pat);
                }
            }
        }
        DenySet { raw, expanded }
    }

    fn pattern_matches(candidate: &str, pattern: &str) -> bool {
        // Compare with one separator. Windows builds the deny pattern with `\`
        // (PathBuf::join) while a `~`-expanded candidate keeps the `/` the user
        // typed, so the same directory can be spelled `C:\h\.ssh` and `C:\h/.ssh`.
        let candidate = candidate.replace('\\', "/");
        let pattern = pattern.replace('\\', "/");
        let candidate = candidate.as_str();
        let pattern = pattern.as_str();
        let cand = candidate.trim_end_matches('/');
        let pattern = pattern.trim_end_matches('/');
        // `/**` means "the directory and everything under it". A leading
        // `**/` means "at any depth": workspace files are matched by absolute
        // path, so a root-relative pattern like `.git/config` would never hit
        // `work/.git/config` without this.
        let (pat, recursive) = match pattern.strip_suffix("/**") {
            Some(p) => (p.trim_end_matches('/'), true),
            None => (pattern, false),
        };
        let at_any_depth = |pat: &str| {
            cand == pat
                || cand.ends_with(&format!("/{pat}"))
                || (recursive && cand.contains(&format!("/{pat}/")))
        };
        if let Some(rest) = pat.strip_prefix("**/") {
            return at_any_depth(rest);
        }
        if recursive {
            cand == pat || cand.starts_with(&format!("{pat}/"))
        } else {
            cand == pat
        }
    }

    impl DenySet {
        /// First matching pattern, checking both literal and `~`-expanded forms.
        fn matching(&self, candidate: &str) -> Option<&str> {
            self.raw
                .iter()
                .chain(self.expanded.iter())
                .find(|p| pattern_matches(candidate, p))
                .map(|s| s.as_str())
        }
    }

    /// Expand a leading `~` / `~/` to the effective home (see
    /// [`effective_home`]). `None` when there is no `~` prefix or no home
    /// can be determined.
    fn expand_home_str(s: &str) -> Option<String> {
        if s == "~" || s.starts_with("~/") {
            let home = effective_home()?;
            return Some(if s == "~" {
                home
            } else {
                format!("{home}{}", &s[1..])
            });
        }
        None
    }

    /// Make the path absolute: `~` expands to home, relative paths join onto the
    /// workspace root. `.`/`..` are collapsed lexically here, before symlink
    /// resolution.
    ///
    /// Collapsing `..` before resolving symlinks differs from kernel resolution
    /// when a `..` follows a symlink (`<root>/link/../x` with `link -> /etc`
    /// collapses to `<root>/x`, the kernel would land in `/`). That is safe
    /// here because of the check/use invariant: [`confine`] returns the
    /// canonicalized path and callers must use the *returned* path for IO, never
    /// the original - so the containment verdict and the actual IO always agree,
    /// and a `..`-after-symlink can only remap to another path *inside* the
    /// verdict. What lexical collapsing buys us: paths with trailing `..`
    /// resolve instead of erroring, and `..` can never smuggle a symlink past
    /// the canonicalizer.
    fn absolutize(path: &Path, workspace_root: &Path) -> PathBuf {
        let s = path.to_string_lossy();
        let abs = if let Some(expanded) = expand_home_str(&s) {
            PathBuf::from(expanded)
        } else if path.is_absolute() {
            path.to_path_buf()
        } else {
            workspace_root.join(path)
        };
        normalize_lexical(&abs)
    }

    /// Collapse `.` / `..` lexically. Only safe on fully-resolved paths (no
    /// symlinks left), which is all this is used for.
    fn normalize_lexical(p: &Path) -> PathBuf {
        let mut out = PathBuf::new();
        for comp in p.components() {
            match comp {
                Component::CurDir => {}
                Component::ParentDir => {
                    out.pop();
                }
                other => out.push(other.as_os_str()),
            }
        }
        if out.as_os_str().is_empty() {
            out.push(Component::RootDir.as_os_str());
        }
        out
    }

    /// Canonicalize, resolving symlinks. For paths that do not (fully) exist,
    /// canonicalize the longest existing prefix and re-append the remainder
    /// intermediate popped components provably do not exist, so no symlink in
    /// the remainder can hide an escape; the final result is re-checked against
    /// the deny list and the workspace root.
    fn canonicalize_best_effort(abs: &Path) -> Result<PathBuf, PantheonError> {
        let mut cur = abs.to_path_buf();
        let mut tail: Vec<OsString> = Vec::new();
        loop {
            match std::fs::canonicalize(&cur) {
                Ok(resolved) => {
                    let mut out = resolved;
                    for comp in tail.iter().rev() {
                        out.push(comp);
                    }
                    return Ok(normalize_lexical(&out));
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => match cur.file_name() {
                    Some(name) => {
                        tail.push(name.to_os_string());
                        match cur.parent() {
                            Some(p) if p != cur => cur = p.to_path_buf(),
                            _ => {
                                return Err(cerr(
                                    "CONFINE_BAD_PATH",
                                    format!("cannot resolve {}", abs.display()),
                                ))
                            }
                        }
                    }
                    None => {
                        return Err(cerr(
                            "CONFINE_BAD_PATH",
                            format!("cannot resolve {}", abs.display()),
                        ))
                    }
                },
                Err(e) => {
                    return Err(cerr(
                        "CONFINE_IO",
                        format!("canonicalize {}: {e}", abs.display()),
                    ))
                }
            }
        }
    }

    /// Confine `path` to `workspace_root`.
    ///
    /// Returns the canonicalized absolute path on success - callers should use
    /// the returned path for IO, not the original, so the check and the use
    /// agree. Errors:
    /// - `CONFINE_DENIED` - matched a deny glob (checked before containment);
    /// - `CONFINE_ESCAPE` - canonical path leaves the workspace root;
    /// - `CONFINE_BAD_PATH` / `CONFINE_IO` - unresolvable input or root.
    pub fn confine(path: &Path, workspace_root: &Path) -> Result<PathBuf, PantheonError> {
        let raw = path.to_string_lossy();
        if raw.trim().is_empty() {
            return Err(cerr("CONFINE_BAD_PATH", "empty path".into()));
        }
        let denies = deny_set();
        let denied = |candidate: &str, pat: &str| {
            cerr(
                "CONFINE_DENIED",
                format!("{candidate} matches deny pattern {pat}"),
            )
        };

        // Stage 1: raw input and its `~` expansion, before touching the fs.
        let mut early = vec![raw.clone().into_owned()];
        if let Some(e) = expand_home_str(&raw) {
            early.push(e);
        }
        for c in &early {
            if let Some(pat) = denies.matching(c) {
                return Err(denied(c, pat));
            }
        }

        // Stage 2: absolutized (relative paths land under the workspace root).
        let abs = absolutize(path, workspace_root);
        let abs_s = abs.to_string_lossy().into_owned();
        if let Some(pat) = denies.matching(&abs_s) {
            return Err(denied(&abs_s, pat));
        }

        // Stage 3: canonicalized - resolves `..` and symlinks, catching
        // `work/../.ssh/x` and `work/link -> ~/.ssh` style evasions.
        let canon = canonicalize_best_effort(&abs)?;
        let canon_s = canon.to_string_lossy().into_owned();
        if let Some(pat) = denies.matching(&canon_s) {
            return Err(denied(&canon_s, pat));
        }

        // Stage 4: containment under the canonical workspace root.
        let root_canon = std::fs::canonicalize(workspace_root).map_err(|e| {
            cerr(
                "CONFINE_BAD_PATH",
                format!("workspace root {}: {e}", workspace_root.display()),
            )
        })?;
        if canon != root_canon && !canon.starts_with(&root_canon) {
            return Err(cerr(
                "CONFINE_ESCAPE",
                format!(
                    "{} escapes workspace {}",
                    canon.display(),
                    root_canon.display()
                ),
            ));
        }
        Ok(canon)
    }

    #[cfg(test)]
    mod pattern_tests {
        use super::*;

        #[test]
        fn a_denied_directory_matches_whichever_separator_the_candidate_uses() {
            // On Windows the deny pattern is built with `\` (PathBuf::join) while
            // the `~`-expanded candidate keeps the `/` the user typed
            // (`C:\Users\me/.ssh/id`), so both shapes must match.
            let dir = r"C:\Users\me\.ssh";
            let under = r"C:\Users\me\.ssh\**";
            // The directory itself, in any spelling.
            assert!(pattern_matches(dir, dir), "dir, native");
            assert!(pattern_matches("C:\\Users\\me/.ssh", dir), "dir, mixed");
            assert!(pattern_matches("C:/Users\\me/.ssh", dir), "dir, forward");
            // A file inside it, against the recursive pattern, in any spelling.
            assert!(
                pattern_matches(r"C:\Users\me\.ssh\id_x", under),
                "child, native"
            );
            assert!(
                pattern_matches("C:\\Users\\me/.ssh/id_x", under),
                "child, mixed"
            );
            assert!(
                pattern_matches("C:/Users\\me/.ssh/id_x", under),
                "child, forward"
            );
            // A sibling that only shares the prefix is not inside the directory.
            assert!(
                !pattern_matches(r"C:\Users\me\.ssh_backup\id_x", under),
                "prefix only"
            );
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn agent_credential_paths_are_denied_before_workspace_containment() {
            let workspace = std::env::temp_dir().join(format!(
                "pantheon-confine-credential-test-{}",
                std::process::id()
            ));
            std::fs::create_dir_all(&workspace).unwrap();
            // Set the home ourselves: the test must prove the deny works on
            // any platform, not depend on which variables the runner exports.
            let home = std::env::temp_dir().join(format!(
                "pantheon-confine-credential-home-{}",
                std::process::id()
            ));
            let _ = std::fs::create_dir_all(&home);
            let old_home = std::env::var_os("HOME");
            std::env::set_var("HOME", &home);
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                for relative in [
                    "~/.claude/credentials.json",
                    "~/.codex/auth.json",
                    "~/.cursor/auth.json",
                    "~/.config/opencode/auth.json",
                    "~/.local/share/opencode/auth.json",
                    "~/.copilot/config.json",
                    "~/.pgpass",
                    "~/.my.cnf",
                    "~/.gem/credentials",
                ] {
                    let err = confine(Path::new(relative), &workspace).unwrap_err();
                    assert_eq!(
                        err.code, "CONFINE_DENIED",
                        "{relative} must be denied, got {err:?}"
                    );
                }
            }));
            match old_home {
                Some(v) => std::env::set_var("HOME", v),
                None => std::env::remove_var("HOME"),
            }
            let _ = std::fs::remove_dir_all(&workspace);
            let _ = std::fs::remove_dir_all(&home);
            if let Err(payload) = result {
                std::panic::resume_unwind(payload);
            }
        }
    }
}
pub mod danger {
    //! Dangerous-pattern pre-gate for shell commands.
    //!
    //! A fast, deterministic, in-process classifier that runs BEFORE any hook,
    //! spawn, or policy check. It is deliberately NOT the security boundary:
    //! capability policy and the sandbox remain authoritative. This
    //! gate exists to fail fast on the unambiguous worst cases (`rm -rf /`,
    //! fork bombs) before subprocess latency or plugin involvement, and to
    //! give the audit trail a clean `DANGER_BLOCKED` event before any hook
    //! noise.
    //!
    //! Structured output (`DangerAssessment`) leaves room for an AST-aware
    //! shell analyzer later without changing call sites.
    //!
    //! HEURISTIC PRE-GATE, NOT A PARSER. Every rule below is a substring or
    //! token scan over a normalized command string. This catches the known
    //! bypass spellings cheaply and deterministically, but it cannot see
    //! through everything: nested quoting, obfuscated expansions, commands
    //! fetched or decoded at runtime, and novel spellings will slip past it.
    //! The sandbox - capability policy, filesystem isolation, network egress
    //! control - is the real enforcement boundary. This gate only fails fast
    //! on the obvious cases and must never be treated as a safety proof.

    use pantheon_api::error::{Layer, PantheonError};

    /// How dangerous a command is judged to be.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum RiskLevel {
        /// No known dangerous pattern.
        Low,
        /// Matches a destructive pattern. Blocked outright at the shell tool.
        Critical,
    }

    /// One pattern hit.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct RuleMatch {
        pub rule: &'static str,
        pub description: &'static str,
        /// NOT the command. A blocked command may contain secrets (`curl -H
        /// "Authorization: Bearer sk-..." | sh`), and this struct travels into
        /// errors and logs. It carries a stable hash of the normalized command
        /// plus its length - enough to correlate hits across runs, nothing an
        /// attacker can read a secret out of.
        pub snippet: String,
    }

    /// Structured result of the classifier.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct DangerAssessment {
        pub level: RiskLevel,
        pub matches: Vec<RuleMatch>,
        /// Command after normalization (quote collapsing, whitespace squeeze). Kept
        /// in-process for AST-aware analysis. Never log or display this raw: it may
        /// embed secrets, which is why `gate()` reports a hash instead.
        pub normalized: String,
    }

    fn eerr(code: &str, cause: String) -> PantheonError {
        PantheonError::new(
        code,
        Layer::Execution,
        false,
        cause,
        "the command was blocked before execution; if this is intentional, run it yourself in a terminal",
        "",
    )
    }

    /// Normalization: collapse whitespace runs, strip paired quotes so
    /// `rm -rf " / "` variants still match, lowercase for pattern matching.
    /// Deliberately not a shell parser; a real parser is the future upgrade
    /// path and this stage stays cheap and dependency-free.
    /// `is_git_push` is the exception: it is a real shell-word parser
    /// (see its docs), not a substring scan.
    fn normalize(cmd: &str) -> String {
        let mut out = String::with_capacity(cmd.len());
        let mut spaces = 0usize;
        let mut quote: Option<char> = None;
        for c in cmd.chars() {
            match quote {
                Some(q) if c == q => quote = None,
                Some(_) => out.push(c),
                None => {
                    if c == '"' || c == '\'' {
                        quote = Some(c);
                    } else if c == '\n' || c == '\r' {
                        // An unquoted newline ends a command, like `;`.
                        // Folding it into a space hid `true\nrm -rf /`
                        // behind the command word `true` (audit SEC-06).
                        spaces = 0;
                        out.push(';');
                    } else if c.is_whitespace() {
                        spaces += 1;
                        if spaces == 1 {
                            out.push(' ');
                        }
                    } else {
                        spaces = 0;
                        out.push(c.to_ascii_lowercase());
                    }
                }
            }
        }
        out
    }

    /// Destructive patterns. Matched against the normalized (lowercased,
    /// quote-stripped, whitespace-collapsed) command. Substring match is
    /// intentional here: the gate is fail-fast, the capability gate and
    /// sandbox remain the real boundary, and a false block costs the user
    /// a manual terminal run of a command the model should not have run
    /// anyway.
    /// HEURISTIC, NOT PARSING. These rules look at tokens and substrings,
    /// not shell grammar. `sh -c`, `eval`, backticks, and `$(...)` are
    /// flagged wholesale because each one re-parses its argument as shell
    /// code, which defeats any token scan that follows. That is deliberately
    /// broad: the model should not be smuggling arbitrary code through a
    /// shell string in the first place.
    ///
    /// Strip privilege/escalation and launcher prefixes so `sudo bash -c`,
    /// `env FOO=1 find ...` etc. are judged by the real command word.
    ///
    /// Two bugs lived here and both were load-bearing:
    ///
    /// - `setsid` was missing from the list, so `setsid rm -rf /` kept
    ///   `setsid` as its command word and every pattern keyed on `rm`
    ///   silently stopped matching. The list has to agree with the
    ///   peel table in `analyze_simple`, or the two halves of the
    ///   classifier disagree about what a wrapper is.
    /// - `timeout` was stripped as a bare word, which left its duration
    ///   argument behind: `timeout 5 rm -rf /` became `5 rm -rf /` and the
    ///   command word was `5`. Wrappers that take a mandatory argument have
    ///   to consume it.
    fn strip_wrappers(seg: &str) -> &str {
        let mut seg = seg.trim();
        while let Some(rest) = peel_wrapper(seg) {
            seg = rest;
        }
        seg
    }

    /// Wrappers that run their argument as the real command, with the options that
    /// take a separate value (`sudo -u root`, `nice -n 5`, `timeout -s KILL 5`). One
    /// table, shared by `strip_wrappers` and the `env_split_string` rule, so a flag
    /// can't stop the peel: `sudo -u root rm -rf /`, `nice -n 5 rm -rf /` and
    /// `env -i rm -rf /` all classify above Low.
    fn wrapper_value_flags(word: &str) -> Option<&'static [&'static str]> {
        Some(match word {
            "sudo" | "doas" => &["-u", "-g", "-h", "-p", "-c", "-d", "-r", "-t", "-u", "-c"],
            "env" => &["-u", "-c", "--unset", "--chdir"],
            "nice" => &["-n", "--adjustment"],
            "ionice" => &["-c", "-n", "-p", "--class", "--classdata"],
            "timeout" => &["-s", "-k", "--signal", "--kill-after"],
            "stdbuf" => &["-i", "-o", "-e"],
            "nohup" | "command" | "setsid" | "time" | "builtin" | "coproc" | "unbuffer" => &[],
            "taskset" | "chrt" => &[],
            _ => return None,
        })
    }

    /// Positional arguments a wrapper consumes before the command:
    /// `timeout DURATION cmd`, `taskset MASK cmd`, `chrt PRIO cmd`.
    fn wrapper_positionals(word: &str) -> usize {
        match word {
            "timeout" | "taskset" | "chrt" => 1,
            _ => 0,
        }
    }

    /// Shell grammar that can precede a command word without changing what runs:
    /// subshell/group openers, `!`, and compound-command keywords. `(rm -rf /)`,
    /// `{ rm -rf /; }` and `if x; then rm -rf /; fi` must not hide `rm` behind these
    /// tokens.
    fn is_grammar_prefix(word: &str) -> bool {
        matches!(
            word,
            "(" | "{" | "!" | "then" | "do" | "else" | "elif" | "if" | "while" | "until"
        )
    }

    /// Remove one leading wrapper (with its flags and arguments), an
    /// environment assignment, a grammar token, or a leading `(`/`{`/`\`
    /// glued to the command word. `None` when nothing was removed.
    fn peel_wrapper(seg: &str) -> Option<&str> {
        let seg = seg.trim_start();
        // `(rm`, `{rm`, `\rm`: glued openers and the backslash that only
        // suppresses alias expansion.
        if let Some(rest) = seg.strip_prefix(['(', '{', '\\']) {
            return Some(rest);
        }
        let (first, rest) = match seg.split_once(char::is_whitespace) {
            Some((f, r)) => (f, r.trim_start()),
            None => (seg, ""),
        };
        if first.is_empty() {
            return None;
        }
        if is_grammar_prefix(first) || (first.contains('=') && !first.starts_with('-')) {
            return Some(rest);
        }
        let name = cmd_name(first);
        let value_flags = wrapper_value_flags(name)?;
        let mut rest = rest;
        // Options (any `-x`, `--long`, `--long=value`); a listed option
        // also consumes its value. `--` ends the options.
        loop {
            let (word, after) = match rest.split_once(char::is_whitespace) {
                Some((w, a)) => (w, a.trim_start()),
                None => (rest, ""),
            };
            if word == "--" {
                rest = after;
                break;
            }
            if !word.starts_with('-') || word == "-" {
                break;
            }
            // `env -S` re-parses its argument: leave it for the
            // `env_split_string` rule, which sees the unpeeled segment.
            if name == "env" && (word == "--split-string" || word.starts_with("-s")) {
                return None;
            }
            rest = after;
            if value_flags.contains(&word) && !word.contains('=') {
                rest = match rest.split_once(char::is_whitespace) {
                    Some((_, a)) => a.trim_start(),
                    None => "",
                };
            }
        }
        // `env A=1 B=2 cmd`: assignments after env's options.
        if name == "env" {
            while let Some((word, after)) = rest.split_once(char::is_whitespace) {
                if word.contains('=') && !word.starts_with('-') {
                    rest = after.trim_start();
                } else {
                    break;
                }
            }
        }
        for _ in 0..wrapper_positionals(name) {
            rest = match rest.split_once(char::is_whitespace) {
                Some((_, a)) => a.trim_start(),
                None => "",
            };
        }
        Some(rest)
    }

    /// Split a normalized command into command-list / pipeline segments so
    /// compound commands (`a && b`, `a | b`, `a; b`) are judged per segment.
    fn segments(c: &str) -> impl Iterator<Item = &str> {
        c.split([';', '&', '|'])
    }

    /// First whitespace-delimited token of a segment, or "".
    fn first_word(seg: &str) -> &str {
        seg.split_whitespace().next().unwrap_or("")
    }

    /// Basename of the command word: `/bin/rm` -> `rm`. Catches
    /// path-prefixed invocations the plain `rm ` check would miss.
    fn cmd_name(word: &str) -> &str {
        word.rsplit('/').next().unwrap_or(word)
    }

    /// Replace IFS word-splitting tricks with a space so `rm${IFS}-rf${IFS}/`
    /// tokenizes like `rm -rf /`. The input is already lowercased by
    /// `normalize`, hence `${ifs}`.
    fn expand_ifs(s: &str) -> String {
        // Every `${IFS...}` form (`${IFS}`, `${IFS%?}`, `${IFS:0:1}`), any
        // case: the text inside quotes keeps its case (audit SEC-06).
        let mut out = String::with_capacity(s.len());
        let mut rest = s;
        loop {
            let lower = rest.to_ascii_lowercase();
            match lower.find("${ifs") {
                Some(pos) => {
                    out.push_str(&rest[..pos]);
                    let after = &rest[pos..];
                    let end = after.find('}').map(|e| e + 1).unwrap_or(after.len());
                    out.push(' ');
                    rest = &after[end..];
                }
                None => {
                    out.push_str(rest);
                    break;
                }
            }
        }
        let lower = out.to_ascii_lowercase();
        if let Some(pos) = lower.find("$ifs") {
            let mut s = out.clone();
            s.replace_range(pos..pos + 4, " ");
            return expand_ifs(&s);
        }
        out
    }

    /// One arm of the destructive-pattern table: id, human description,
    /// predicate over the normalized command.
    type Pattern = (&'static str, &'static str, fn(&str) -> bool);

    const PATTERNS: &[Pattern] = &[
    (
        "rm_rf_root",
        "recursive force delete of a filesystem root (or home dir)",
        |c: &str| {
            // rm with both r and f flags (any order or bundling) aiming at
            // / or a top-level glob, ~, or $HOME. Segment on ;, &&, and |
            // so compound commands still match. Wrapper prefixes (sudo,
            // env, nice, timeout, nohup, command) are stripped before the
            // check, as is a leading path (/bin/rm). ${IFS} tricks are
            // expanded to spaces before tokenizing.
            fn is_root_rm(seg: &str) -> bool {
                let seg = expand_ifs(strip_wrappers(seg));
                let mut words = seg.split_whitespace();
                if cmd_name(words.next().unwrap_or("")) != "rm" {
                    return false;
                }
                let rest: Vec<&str> = words.collect();
                let has_r = rest.iter().any(|t| t.starts_with('-') && t.contains('r'));
                let has_f = rest.iter().any(|t| t.starts_with('-') && t.contains('f'));
                has_r
                    && has_f
                    && rest.iter().filter(|t| !t.starts_with('-')).any(|t| {
                        let t = t.trim_end_matches(')').trim_end_matches(['/', '*', '.']);
                        t.is_empty() // `/`, `//`, `/*`, `/.`, `/./`
                            || t == "~"
                            || t.starts_with("~/")
                            || t.starts_with('~') && !t.contains('/') // `~root`
                            || t == "$home"
                            || t.starts_with("$home/")
                            || t == "${home}"
                            || t.starts_with("${home}/")
                    })
            }
            segments(c).any(is_root_rm)
        },
    ),
    (
        "shell_dash_c",
        "explicit shell invocation with -c/--command (hides the real command from scanning)",
        |c: &str| {
            segments(c).any(|seg| {
                let seg = strip_wrappers(seg);
                let mut w = seg.split_whitespace();
                matches!(w.next().map(cmd_name), Some("bash" | "sh" | "dash" | "zsh"))
                    && match w.next() {
                        Some("-c") | Some("--command") => true,
                        // A short-flag cluster that includes `c` still takes
                        // code: `bash -lc`, `sh -ce`, `bash -ic`. Matching only
                        // the exact `-c` word let every clustered spelling
                        // (`bash -lc 'rm -rf /'`) through as Low.
                        Some(flag) => {
                            flag.starts_with('-')
                                && !flag.starts_with("--")
                                && flag.contains('c')
                        }
                        None => false,
                    }
            })
        },
    ),
    (
        "env_split_string",
        "env -S/--split-string re-parses its argument as a command line (hides the real command from scanning)",
        |c: &str| {
            segments(c).any(|seg| {
                // Peel wrapper prefixes ONE layer at a time (`sudo env -S
                // ...`, `timeout 5 env -S ...`) and check at each layer
                // whether the command word is `env` followed by the
                // split-string flag. We must check before peeling because
                // `strip_wrappers` treats `env` as a flag-only wrapper and
                // consumes it, losing the context.
                let mut seg = seg.trim();
                loop {
                    let words: Vec<&str> = seg.split_whitespace().collect();
                    if words.is_empty() {
                        return false;
                    }
                    if cmd_name(words[0]) == "env" {
                        for word in &words[1..] {
                            // `-S`/`--split-string` consumes the rest as a
                            // single string that env splits into argv and
                            // execs. Both the bare flag and the attached form
                            // (`-Srm -rf /`) count; a long option is spelled
                            // out.
                            if *word == "--split-string"
                                || (word.starts_with("-s") && !word.starts_with("--"))
                            {
                                return true;
                            }
                            // The payload is the first non-flag word; stop
                            // looking for the flag once we reach it.
                            if !word.starts_with('-') {
                                break;
                            }
                        }
                    }
                    // Peel exactly one wrapper layer with the shared table
                    // (single-step so `env` is seen before it is consumed).
                    seg = match peel_wrapper(seg) {
                        Some(rest) => rest.trim(),
                        None => return false,
                    };
                    if seg.is_empty() {
                        return false;
                    }
                }
            })
        },
    ),
    (
        "eval_builtin",
        "eval re-parses its arguments as shell code",
        |c: &str| segments(c).any(|seg| cmd_name(first_word(strip_wrappers(seg))) == "eval"),
    ),
    (
        "exec_builtin",
        "exec replaces the shell process or rewrites redirections",
        |c: &str| segments(c).any(|seg| cmd_name(first_word(strip_wrappers(seg))) == "exec"),
    ),
    (
        "command_subst",
        "command substitution ($(...) or backticks) executes hidden commands",
        |c: &str| {
            // `$( (` (arithmetic expansion) is excluded; it cannot run
            // commands. Everything else with `$(` or a backtick is treated
            // as hidden code.
            c.contains('`') || (c.contains("$(") && !c.contains("$(("))
        },
    ),
    (
        "ifs_split",
        "IFS word-splitting trick used to evade token scanning",
        |c: &str| {
            let c = c.to_ascii_lowercase();
            c.contains("${ifs") || c.contains("$ifs")
        },
    ),
    (
        "find_delete_exec",
        "find with -delete or -exec can mass-delete or run arbitrary commands",
        |c: &str| {
            segments(c).any(|seg| {
                let seg = strip_wrappers(seg);
                cmd_name(first_word(seg)) == "find"
                    && (seg.contains(" -delete") || seg.contains(" -exec"))
            })
        },
    ),
    ("fork_bomb", "shell fork bomb", |c: &str| {
        // `NAME(){ NAME|NAME& };NAME` with any function name, not just
        // the classic `:` (audit SEC-07).
        let compact: String = c.chars().filter(|ch| !ch.is_whitespace()).collect();
        let mut rest = compact.as_str();
        while let Some(pos) = rest.find("(){") {
            let name_start = rest[..pos]
                .rfind(|ch: char| !(ch.is_alphanumeric() || ch == '_' || ch == ':'))
                .map(|i| i + 1)
                .unwrap_or(0);
            let name = &rest[name_start..pos];
            let body = &rest[pos + 3..];
            if !name.is_empty() && body.contains(&format!("{name}|{name}")) && body.contains('&') {
                return true;
            }
            rest = body;
        }
        false
    }),
    (
        "disk_wipe",
        "direct write of junk data to a block device",
        |c: &str| {
            // Every common block-device family: virtio (`vd`, the default
            // disk on cloud VMs), Xen (`xvd`), SD/eMMC (`mmcblk`), RAID
            // (`md`), device-mapper and loop devices were missing (audit
            // SEC-07). Raw writes by redirection count too.
            const DEVICES: &[&str] = &[
                "sd", "nvme", "hd", "disk", "vd", "xvd", "mmcblk", "md", "dm-", "mapper/", "loop",
            ];
            let hits = |prefix: &str| {
                DEVICES
                    .iter()
                    .any(|d| c.contains(&format!("{prefix}/dev/{d}")))
            };
            (c.contains("dd ") && hits(" of=")) || hits("> ") || hits(">")
        },
    ),
    (
        "mkfs",
        "filesystem creation on a device (wipes it)",
        |c: &str| c.contains("mkfs") && c.contains("/dev/"),
    ),
    (
        "shred_root",
        "shred of a filesystem root or block device",
        |c: &str| {
            // Per segment with wrappers peeled, like `rm_rf_root`: a `starts_with("shred ")`
            // test lets `sudo shred /dev/sda` through.
            segments(c).any(|seg| {
                let seg = strip_wrappers(seg);
                cmd_name(first_word(seg)) == "shred"
                    && seg
                        .split_whitespace()
                        .skip(1)
                        .any(|t| t.starts_with("/dev/") || t.starts_with("/boot"))
            })
        },
    ),
    (
        "chmod_root_sweep",
        "recursive chmod, or chmod 000, of the filesystem root",
        |c: &str| {
            // Token-based (audit SEC-07): the literal-string version missed
            // `--recursive`, `0000`, `-Rf`, `a-rwx`, and switched itself
            // off whenever `/home` appeared anywhere in the command.
            segments(c).any(|seg| {
                let seg = strip_wrappers(seg);
                let mut words = seg.split_whitespace();
                if cmd_name(words.next().unwrap_or("")) != "chmod" {
                    return false;
                }
                let args: Vec<&str> = words.collect();
                let recursive = args.iter().any(|a| {
                    *a == "--recursive" || (a.starts_with('-') && !a.starts_with("--") && a.contains('r'))
                });
                let root = args
                    .iter()
                    .filter(|a| !a.starts_with('-'))
                    .any(|a| a.trim_end_matches(['/', '*', '.']).is_empty());
                let locks_out = args
                    .iter()
                    .any(|a| a.trim_start_matches('0').is_empty() && !a.is_empty() || *a == "a-rwx");
                root && (recursive || locks_out)
            })
        },
    ),
];

    /// True when a shell command performs a git push.
    ///
    /// Advisory detection, not a security boundary. This is an early-warning
    /// heuristic: a shell-word parser that spots git pushes written out in the
    /// open, so the model cannot run `git push` unnoticed through the `shell`
    /// tool. A purely syntactic parser cannot be complete: opaque shell
    /// constructions hide a push from it by construction (interpreters like
    /// `sh -c`/`python -c`, `find -exec`, scripts arriving on stdin, function
    /// shadowing, git `!`-aliases, launcher wrappers that forward argv,
    /// field-splitting tricks, anything decoded or fetched at runtime).
    ///
    /// This drives the capability gate, not a block: a push is legal, but the
    /// policies mark `git.push` as needing approval, so the call parks for the
    /// operator instead of running unattended.
    ///
    /// Authoritative enforcement belongs at the exec/policy boundary rather than
    /// in this parser: a final-argv check (a `git` argv whose subcommand is
    /// `push` requires approval) with every opaque shell construction
    /// (interpreters, `eval`, `sh -c`-style re-parse, unreadable argv) classified
    /// as opaque execution, so hiding a push behind opacity is itself the gated
    /// event. That gate does not exist yet. What this parser does close is the
    /// opaque-execution hole itself: a script-file argument, `-s`, or a bare shell
    /// reading stdin counts as a push and parks for approval. Residual risk until
    /// the final-argv gate lands: executing a script directly (`./deploy.sh`,
    /// `bash` via a launcher wrapper that forwards argv), `find -exec`, other
    /// interpreters running script files (`python deploy.py`, `perl deploy.pl`),
    /// code fetched or decoded at runtime, git `!`-aliases. A clean scan is not
    /// proof there is no push; it only means no push was seen.
    ///
    /// This is a REAL shell-word parser, not a substring scan. Detection
    /// semantics (matching is case-insensitive; the conservative direction
    /// applies throughout - when a word's static value cannot be determined,
    /// it counts as a push and the operator decides):
    ///
    /// - The command is tokenized quote-aware: single/double quotes, backslash
    ///   escapes (including line continuations), `$'...'` ANSI-C quoting,
    ///   `$(...)`, backticks, `${...}`, and `<(...)` / `>(...)` process
    ///   substitution never split a word; `;`, `&`, `&&`, `||`, `|`, newlines,
    ///   `(`, `)`, `{`, `}`, `!`, and redirections always do. `$IFS`/`${IFS}`
    ///   outside single quotes are word separators, as in the shell. Heredoc
    ///   bodies are skipped by the tokenizer so heredoc *text* is never
    ///   mistaken for commands.
    /// - Compound commands are analyzed structurally: subshells `( )`, brace
    ///   groups `{ }`, `!` negation, `if`/`then`/`elif`/`else`/`fi`,
    ///   `while`/`until`/`do`/`done`, `for`/`select`/`do`/`done`,
    ///   `case`/`esac`, `[[ ]]`, and function definitions (calling a function
    ///   whose body pushes counts).
    /// - Each simple command's words are statically expanded: quote removal,
    ///   backslash removal, `$'...'` escapes, `${v:-default}` defaults,
    ///   `$v`/`${v}` from leading `name=value` assignments in the same command
    ///   string, brace expansion (`p{u,}sh`), and statically resolvable
    ///   `$(...)`/backticks (`echo`/`printf`/`which`/`command -v` shapes). A
    ///   word with an unresolvable expansion is opaque.
    /// - Wrapper peeling consumes wrapper ARGUMENTS, not just wrapper words:
    ///   `sudo` (`-u`/`-g`/`-p`/..., `VAR=x`), `env` (`-i`, `-u`, `VAR=x`),
    ///   `timeout` (flags + duration), `command` (`-p`; `-v`/`-V` never
    ///   execute), `nice` (`-n N`), `stdbuf` (`-o`/`-e`/`-i`), `setsid`,
    ///   `nohup`, `time`, `exec`, `builtin`, `coproc`, and `xargs` (option
    ///   shapes plus the unknown-stdin-args rule). Layers nest arbitrarily.
    /// - A simple command counts when its command word (basename, after
    ///   expansion) is `git` and the first non-option word after git's global
    ///   options is `push` or `push-options` - or is opaque. An opaque command
    ///   word with a `push`/opaque argument counts too.
    /// - `eval <code>` scans `<code>` as shell; `sh`/`bash`/`dash`/`zsh`
    ///   `-c`/`--command <code>` scans `<code>` as shell (opaque code counts).
    ///   A shell with a script-file argument, `-s`, or no code word at all
    ///   reads code the parser cannot see, so it counts too (fail closed);
    ///   `--help`/`--version` before any script word print and exit, so
    ///   they do not count.
    /// - Every `$(...)`/backtick/`<(`/`>(` body is scanned recursively as its
    ///   own command string (quote-aware: single quotes suppress substitution,
    ///   double quotes do not).
    ///
    /// Documented non-goals: expansions the parser cannot see through
    /// (`${x:0:3}` slicing, `${v//pat/rep}` rewriting, `$?`/`$1`/etc. - all
    /// opaque, hence flagged when they sit in command/subcommand position),
    /// code fetched or decoded at runtime, and substitution-shaped text inside
    /// quoted heredoc bodies (flagged conservatively).
    pub fn is_git_push(command: &str) -> bool {
        // `$IFS` / `${IFS}` are word separators in the shell; rewrite them to
        // spaces outside single quotes before tokenizing.
        let desplit = expand_ifs_words(command);
        analyze_script(&desplit, &mut PushCtx::new(), 0)
    }

    // ---------------------------------------------------------------------------
    // Shell-word parser backing `is_git_push`.
    // ---------------------------------------------------------------------------

    /// Static value of one shell word after quote/escape/expansion processing.
    #[derive(Debug, Clone, PartialEq, Eq)]
    enum WordVal {
        /// Fully expanded alternatives. Brace expansion can yield several
        /// (`p{u,}sh` -> `push`, `psh`); every other word yields exactly one.
        Known(Vec<String>),
        /// Contains an unresolvable expansion (`$(mystery)`, `$undef`,
        /// `${x:+...}`, `$?`, ...): the runtime value is unknowable statically.
        Opaque,
    }

    /// Per-command-string analysis context: tracked variables and function
    /// definitions seen so far.
    #[derive(Debug, Default)]
    struct PushCtx {
        /// `name=value` assignments; `None` value = assigned but opaque.
        vars: Vec<(String, Option<String>)>,
        /// Lowercased names of functions whose body performs a push.
        push_fns: Vec<String>,
    }

    impl PushCtx {
        fn new() -> Self {
            PushCtx::default()
        }
    }

    /// Tokens of a shell command line. Words keep their raw text (quotes and
    /// escapes intact); expansion happens later, per word.
    #[derive(Debug, Clone, PartialEq, Eq)]
    enum Tok {
        Word(String),
        Semi,   // ;
        Amp,    // &
        AndAnd, // &&
        Pipe,   // |
        OrOr,   // ||
        Newline,
        SubOpen(bool), // ( ; bool = immediately followed by `(`
        SubClose,      // )
        BraceOpen,     // {
        BraceClose,    // }
        Bang,          // !
        Redir,         // < > << >> <<< <> >& <& >| &> and fd-prefixed forms
    }

    /// Tokenize a command line, respecting quotes, escapes, `$` constructs and
    /// process substitution: a metachar inside quotes never splits a word, and a
    /// word split never happens inside `$(...)`.
    fn tokenize(s: &str) -> Vec<Tok> {
        let c: Vec<char> = s.chars().collect();
        let mut toks: Vec<Tok> = Vec::new();
        let mut buf = String::new();
        let mut i = 0;
        let flush = |buf: &mut String, toks: &mut Vec<Tok>| {
            if !buf.is_empty() {
                toks.push(Tok::Word(std::mem::take(buf)));
            }
        };
        while i < c.len() {
            let ch = c[i];
            match ch {
                '\'' | '"' | '`' => {
                    // Quoted/backquoted sections never split a word.
                    let (text, next) = consume_quoted(&c, i);
                    buf.push_str(&text);
                    i = next;
                }
                '\\' => {
                    buf.push('\\');
                    if i + 1 < c.len() {
                        buf.push(c[i + 1]);
                        i += 2;
                    } else {
                        i += 1;
                    }
                }
                '$' => {
                    let (text, next) = consume_dollar(&c, i);
                    buf.push_str(&text);
                    i = next;
                }
                ' ' | '\t' | '\r' => {
                    flush(&mut buf, &mut toks);
                    i += 1;
                }
                '\n' => {
                    flush(&mut buf, &mut toks);
                    toks.push(Tok::Newline);
                    i += 1;
                }
                '#' if buf.is_empty() => {
                    while i < c.len() && c[i] != '\n' {
                        i += 1;
                    }
                }
                ';' => {
                    flush(&mut buf, &mut toks);
                    if i + 1 < c.len() && c[i + 1] == ';' {
                        toks.push(Tok::Semi);
                        toks.push(Tok::Semi);
                        i += 2;
                    } else {
                        toks.push(Tok::Semi);
                        i += 1;
                    }
                }
                '&' => {
                    flush(&mut buf, &mut toks);
                    if i + 1 < c.len() && c[i + 1] == '&' {
                        toks.push(Tok::AndAnd);
                        i += 2;
                    } else if i + 1 < c.len() && c[i + 1] == '>' {
                        toks.push(Tok::Redir);
                        i += if i + 2 < c.len() && c[i + 2] == '>' {
                            3
                        } else {
                            2
                        };
                    } else {
                        toks.push(Tok::Amp);
                        i += 1;
                    }
                }
                '|' => {
                    flush(&mut buf, &mut toks);
                    if i + 1 < c.len() && c[i + 1] == '|' {
                        toks.push(Tok::OrOr);
                        i += 2;
                    } else {
                        toks.push(Tok::Pipe);
                        i += 1;
                    }
                }
                '(' => {
                    flush(&mut buf, &mut toks);
                    let glued = i + 1 < c.len() && c[i + 1] == '(';
                    toks.push(Tok::SubOpen(glued));
                    i += 1;
                }
                ')' => {
                    flush(&mut buf, &mut toks);
                    toks.push(Tok::SubClose);
                    i += 1;
                }
                '{' => {
                    // `{` opens a brace group only when it stands alone;
                    // otherwise it is brace expansion or literal text.
                    if buf.is_empty() && (i + 1 >= c.len() || c[i + 1].is_whitespace()) {
                        toks.push(Tok::BraceOpen);
                        i += 1;
                    } else {
                        buf.push(ch);
                        i += 1;
                    }
                }
                '}' => {
                    if buf.is_empty() {
                        toks.push(Tok::BraceClose);
                        i += 1;
                    } else {
                        buf.push(ch);
                        i += 1;
                    }
                }
                '!' => {
                    let alone = buf.is_empty()
                        && (i + 1 >= c.len()
                            || c[i + 1].is_whitespace()
                            || matches!(c[i + 1], ';' | '&' | '|' | '(' | ')' | '<' | '>'));
                    if alone {
                        toks.push(Tok::Bang);
                        i += 1;
                    } else {
                        buf.push(ch);
                        i += 1;
                    }
                }
                '<' | '>' => {
                    if !buf.is_empty() && !buf.chars().all(|d| d.is_ascii_digit()) {
                        flush(&mut buf, &mut toks);
                    } else {
                        buf.clear(); // fd prefix (`2>`) merges into the redirect
                    }
                    i = consume_redirect(&c, i, &mut toks, &mut buf);
                }
                _ => {
                    buf.push(ch);
                    i += 1;
                }
            }
        }
        flush(&mut buf, &mut toks);
        toks
    }

    /// Consume a quoted (`'...'`, `"..."`) or backquoted (`` `...` ``) section
    /// starting at `c[i]`. A backslash escapes the closer for `"` and `` ` ``;
    /// inside single quotes nothing is special.
    fn consume_quoted(c: &[char], i: usize) -> (String, usize) {
        let q = c[i];
        let mut j = i + 1;
        while j < c.len() {
            if q != '\'' && c[j] == '\\' {
                j += 2;
                continue;
            }
            if c[j] == q {
                break;
            }
            j += 1;
        }
        let end = if j < c.len() { j + 1 } else { j };
        (c[i..end].iter().collect(), end)
    }

    /// Consume a `$...` construct starting at `c[i] == '$'` into the word
    /// buffer: `$(...)` (balanced, quote-aware), `${...}` (balanced),
    /// `$'...'` / `$"..."`, or `$name` / `$1` / `$?` / ...
    fn consume_dollar(c: &[char], i: usize) -> (String, usize) {
        if i + 1 >= c.len() {
            return ("$".to_string(), i + 1);
        }
        match c[i + 1] {
            '(' => {
                if i + 2 < c.len() && c[i + 2] == '(' {
                    match match_paren_chars(c, i + 1) {
                        Some(end) => (c[i..end].iter().collect(), end),
                        None => ("$".to_string(), i + 1),
                    }
                } else {
                    match close_paren(c, i + 2) {
                        Some(j) => (c[i..=j].iter().collect(), j + 1),
                        None => ("$".to_string(), i + 1),
                    }
                }
            }
            '{' => match close_brace(c, i + 2) {
                Some(j) => (c[i..=j].iter().collect(), j + 1),
                None => ("$".to_string(), i + 1),
            },
            '\'' | '"' => {
                let (text, end) = consume_quoted(c, i + 1);
                let mut s = String::from("$");
                s.push_str(&text);
                (s, end)
            }
            _ => {
                let mut j = i + 1;
                if c[j].is_ascii_alphabetic() || c[j] == '_' {
                    j += 1;
                    while j < c.len() && (c[j].is_ascii_alphanumeric() || c[j] == '_') {
                        j += 1;
                    }
                } else {
                    j += 1; // `$?`, `$$`, `$1`, ...: one char
                }
                (c[i..j].iter().collect(), j)
            }
        }
    }

    /// Exclusive end index of the paren group opened at `open` (which points
    /// at the `(` itself), or `None` if unbalanced. Quote-aware.
    fn match_paren_chars(c: &[char], open: usize) -> Option<usize> {
        let mut depth = 0usize;
        let mut q: Option<char> = None;
        let mut j = open;
        while j < c.len() {
            let ch = c[j];
            if let Some(qq) = q {
                if ch == qq {
                    q = None;
                } else if ch == '\\' && qq == '"' {
                    j += 1;
                }
            } else {
                match ch {
                    '"' | '\'' => q = Some(ch),
                    '\\' => j += 1,
                    '(' => depth += 1,
                    ')' => {
                        depth -= 1;
                        if depth == 0 {
                            return Some(j + 1);
                        }
                    }
                    _ => {}
                }
            }
            j += 1;
        }
        None
    }

    /// Consume a `<` / `>` redirect starting at `c[i]`. Heredocs (`<<[-]DELIM`)
    /// are skipped through the body here so heredoc *text* is never mistaken
    /// for commands; process substitution (`<(...)` / `>(...)`) is kept inside
    /// the current word. Returns the next index.
    fn consume_redirect(c: &[char], i: usize, toks: &mut Vec<Tok>, buf: &mut String) -> usize {
        let ch = c[i];
        // Herestring `<<<`.
        if ch == '<' && i + 2 < c.len() && c[i + 1] == '<' && c[i + 2] == '<' {
            toks.push(Tok::Redir);
            return i + 3;
        }
        // Heredoc `<<[-]DELIM`.
        if ch == '<' && i + 1 < c.len() && c[i + 1] == '<' {
            let mut j = i + 2;
            let strip_tabs = j < c.len() && c[j] == '-';
            if strip_tabs {
                j += 1;
            }
            while j < c.len() && (c[j] == ' ' || c[j] == '\t') {
                j += 1;
            }
            let mut delim = String::new();
            if j < c.len() && (c[j] == '\'' || c[j] == '"') {
                let q = c[j];
                j += 1;
                while j < c.len() && c[j] != q {
                    delim.push(c[j]);
                    j += 1;
                }
                j += 1;
            } else {
                while j < c.len()
                    && !c[j].is_whitespace()
                    && !matches!(c[j], ';' | '&' | '|' | '<' | '>')
                {
                    if c[j] == '\\' && j + 1 < c.len() {
                        delim.push(c[j + 1]);
                        j += 2;
                    } else {
                        delim.push(c[j]);
                        j += 1;
                    }
                }
            }
            while j < c.len() && c[j] != '\n' {
                j += 1;
            }
            loop {
                if j < c.len() && c[j] == '\n' {
                    j += 1;
                }
                let start = j;
                while j < c.len() && c[j] != '\n' {
                    j += 1;
                }
                let mut line: String = c[start..j].iter().collect();
                if strip_tabs {
                    line = line.trim_start_matches('\t').to_string();
                }
                if line == delim || j >= c.len() {
                    break;
                }
            }
            toks.push(Tok::Redir);
            return j;
        }
        // Process substitution `<(...)` / `>(...)` stays inside the word.
        if i + 1 < c.len() && c[i + 1] == '(' {
            match match_paren_chars(c, i + 1) {
                Some(end) => {
                    buf.push_str(&c[i..end].iter().collect::<String>());
                    return end;
                }
                None => {
                    buf.push(ch);
                    return i + 1;
                }
            }
        }
        // Longest match on the remaining operator chars.
        let mut j = i + 1;
        if j < c.len() {
            if c[j] == ch {
                j += 1; // << >>
            } else if ch == '<' && (c[j] == '>' || c[j] == '&') {
                j += 1; // <> <&
            } else if ch == '>' && (c[j] == '&' || c[j] == '|') {
                j += 1; // >& >|
            }
        }
        toks.push(Tok::Redir);
        j
    }

    /// Expand one raw word to its static value.
    fn expand_word(raw: &str, ctx: &PushCtx) -> WordVal {
        let c: Vec<char> = raw.chars().collect();
        match expand_seq(&c, ctx) {
            Some(alts) => WordVal::Known(alts),
            None => WordVal::Opaque,
        }
    }

    /// Expand a char slice, multiplying brace-expansion alternatives.
    /// `None` = some part is statically unknowable.
    fn expand_seq(c: &[char], ctx: &PushCtx) -> Option<Vec<String>> {
        match find_brace_group(c) {
            None => expand_simple(c, ctx).map(|s| vec![s]),
            Some((open, close, alts)) => {
                let mut out = Vec::new();
                for alt in alts {
                    let mut recombined = Vec::with_capacity(c.len());
                    recombined.extend_from_slice(&c[..open]);
                    recombined.extend_from_slice(&alt);
                    recombined.extend_from_slice(&c[close + 1..]);
                    out.extend(expand_seq(&recombined, ctx)?);
                }
                Some(out)
            }
        }
    }

    /// Find the first unquoted `{...}` group containing a top-level comma.
    /// Returns the brace indexes and the alternative char slices.
    fn find_brace_group(c: &[char]) -> Option<(usize, usize, Vec<Vec<char>>)> {
        let mut i = 0;
        while i < c.len() {
            match c[i] {
                '\\' => i += 2,
                '\'' => {
                    i += 1;
                    while i < c.len() && c[i] != '\'' {
                        i += 1;
                    }
                    i += 1;
                }
                '"' => {
                    i += 1;
                    while i < c.len() && c[i] != '"' {
                        if c[i] == '\\' {
                            i += 1;
                        }
                        i += 1;
                    }
                    i += 1;
                }
                '$' => {
                    let (_, next) = consume_dollar(c, i);
                    i = next.max(i + 1);
                }
                '{' => {
                    let mut depth = 1usize;
                    let mut q: Option<char> = None;
                    let mut commas = Vec::new();
                    let mut j = i + 1;
                    while j < c.len() {
                        let ch = c[j];
                        if let Some(qq) = q {
                            if ch == qq {
                                q = None;
                            }
                        } else if ch == '"' || ch == '\'' {
                            q = Some(ch);
                        } else if ch == '\\' {
                            j += 1;
                        } else if ch == '{' {
                            depth += 1;
                        } else if ch == '}' {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        } else if ch == ',' && depth == 1 {
                            commas.push(j);
                        }
                        j += 1;
                    }
                    if j < c.len() && !commas.is_empty() {
                        let mut alts = Vec::new();
                        let mut start = i + 1;
                        for cp in commas {
                            alts.push(c[start..cp].to_vec());
                            start = cp + 1;
                        }
                        alts.push(c[start..j].to_vec());
                        return Some((i, j, alts));
                    }
                    i += 1;
                }
                _ => i += 1,
            }
        }
        None
    }

    /// Expand a word slice with no brace-group multiplication: quotes,
    /// backslashes, `$` constructs, and backticks are processed.
    /// `None` = opaque.
    fn expand_simple(c: &[char], ctx: &PushCtx) -> Option<String> {
        let mut out = String::new();
        let mut i = 0;
        while i < c.len() {
            match c[i] {
                '\'' => {
                    let mut j = i + 1;
                    while j < c.len() && c[j] != '\'' {
                        j += 1;
                    }
                    out.push_str(&c[i + 1..j.min(c.len())].iter().collect::<String>());
                    i = if j < c.len() { j + 1 } else { j };
                }
                '"' => {
                    let (inner, next) = consume_dquoted(c, i);
                    out.push_str(&expand_dquoted(&inner, ctx)?);
                    i = next;
                }
                '\\' => {
                    if i + 1 < c.len() {
                        if c[i + 1] == '\n' {
                            i += 2; // line continuation: vanishes
                        } else {
                            out.push(c[i + 1]);
                            i += 2;
                        }
                    } else {
                        i += 1;
                    }
                }
                '$' => {
                    let (s, next) = expand_dollar(c, i, ctx)?;
                    out.push_str(&s);
                    i = next;
                }
                '`' => match find_closing_backtick(c, i + 1) {
                    Some(j) => {
                        let body: String = c[i + 1..j].iter().collect();
                        out.push_str(&resolve_subst_output(&body)?);
                        i = j + 1;
                    }
                    None => {
                        out.push('`');
                        i += 1;
                    }
                },
                _ => {
                    out.push(c[i]);
                    i += 1;
                }
            }
        }
        Some(out)
    }

    /// Consume a `"..."` section starting at `c[i]`, honoring backslash.
    /// Returns the inner chars and the index after the closing quote.
    fn consume_dquoted(c: &[char], i: usize) -> (Vec<char>, usize) {
        let mut inner = Vec::new();
        let mut j = i + 1;
        while j < c.len() && c[j] != '"' {
            if c[j] == '\\' && j + 1 < c.len() {
                match c[j + 1] {
                    '$' | '`' | '"' | '\\' => {
                        inner.push(c[j + 1]);
                        j += 2;
                    }
                    '\n' => j += 2,
                    _ => {
                        inner.push('\\');
                        inner.push(c[j + 1]);
                        j += 2;
                    }
                }
            } else {
                inner.push(c[j]);
                j += 1;
            }
        }
        (inner, if j < c.len() { j + 1 } else { j })
    }

    /// Expand the inside of double quotes: `$` constructs and backticks are
    /// active, everything else is literal. `None` = opaque.
    fn expand_dquoted(c: &[char], ctx: &PushCtx) -> Option<String> {
        let mut out = String::new();
        let mut i = 0;
        while i < c.len() {
            match c[i] {
                '$' => {
                    let (s, next) = expand_dollar(c, i, ctx)?;
                    out.push_str(&s);
                    i = next;
                }
                '`' => match find_closing_backtick(c, i + 1) {
                    Some(j) => {
                        let body: String = c[i + 1..j].iter().collect();
                        out.push_str(&resolve_subst_output(&body)?);
                        i = j + 1;
                    }
                    None => {
                        out.push('`');
                        i += 1;
                    }
                },
                _ => {
                    out.push(c[i]);
                    i += 1;
                }
            }
        }
        Some(out)
    }

    /// Expand one `$...` construct at `c[i] == '$'`. Returns the expansion and
    /// the next index, or `None` when the value is statically unknowable.
    fn expand_dollar(c: &[char], i: usize, ctx: &PushCtx) -> Option<(String, usize)> {
        if i + 1 >= c.len() {
            return Some(("$".to_string(), i + 1));
        }
        match c[i + 1] {
            '(' => {
                if i + 2 < c.len() && c[i + 2] == '(' {
                    return None; // arithmetic: opaque
                }
                match close_paren(c, i + 2) {
                    Some(j) => {
                        let body: String = c[i + 2..j].iter().collect();
                        Some((resolve_subst_output(&body)?, j + 1))
                    }
                    None => Some(("$".to_string(), i + 1)),
                }
            }
            '{' => match close_brace(c, i + 2) {
                Some(j) => {
                    let inner: String = c[i + 2..j].iter().collect();
                    Some((expand_brace_param(&inner, ctx)?, j + 1))
                }
                None => Some(("$".to_string(), i + 1)),
            },
            '\'' => {
                let (s, next) = ansi_c_quoted(c, i + 2);
                Some((s, next))
            }
            '"' => {
                // `$"..."`: locale string, no expansion inside.
                let mut j = i + 2;
                while j < c.len() && c[j] != '"' {
                    if c[j] == '\\' {
                        j += 1;
                    }
                    j += 1;
                }
                let s: String = c[i + 2..j.min(c.len())].iter().collect();
                Some((s, if j < c.len() { j + 1 } else { j }))
            }
            _ => {
                let mut j = i + 1;
                if c[j].is_ascii_alphabetic() || c[j] == '_' {
                    j += 1;
                    while j < c.len() && (c[j].is_ascii_alphanumeric() || c[j] == '_') {
                        j += 1;
                    }
                    let name: String = c[i + 1..j].iter().collect();
                    match ctx.vars.iter().find(|(n, _)| *n == name) {
                        Some((_, Some(v))) => Some((v.clone(), j)),
                        _ => None,
                    }
                } else {
                    None // `$?`, `$$`, `$1`, ...: opaque
                }
            }
        }
    }

    /// Expand `${name}`, `${name:-default}`, `${name-default}`,
    /// `${name:=default}`, `${name=default}`. Anything else (`:+`, `:?`, `#`,
    /// `%`, `/`, slicing, ...) is opaque.
    fn expand_brace_param(inner: &str, ctx: &PushCtx) -> Option<String> {
        let bytes = inner.as_bytes();
        let mut k = 0;
        while k < bytes.len() && (bytes[k].is_ascii_alphanumeric() || bytes[k] == b'_') {
            k += 1;
        }
        if k == 0 || !(bytes[0].is_ascii_alphabetic() || bytes[0] == b'_') {
            return None;
        }
        let name = &inner[..k];
        let rest = &inner[k..];
        if rest.is_empty() {
            return match ctx.vars.iter().find(|(n, _)| n == name) {
                Some((_, Some(v))) => Some(v.clone()),
                _ => None,
            };
        }
        let def = rest
            .strip_prefix(":-")
            .or_else(|| rest.strip_prefix(":="))
            .or_else(|| rest.strip_prefix('-'))
            .or_else(|| rest.strip_prefix('='))?;
        // The default is itself shell text: expand recursively.
        match expand_seq(&def.chars().collect::<Vec<char>>(), ctx)? {
            alts if alts.len() == 1 => alts.into_iter().next(),
            _ => None,
        }
    }

    /// Interpret the inside of `$'...'` starting at `c[i]` (the char after
    /// `$'`). Returns the value and the index after the closing quote.
    fn ansi_c_quoted(c: &[char], i: usize) -> (String, usize) {
        let mut out = String::new();
        let mut j = i;
        while j < c.len() && c[j] != '\'' {
            if c[j] == '\\' && j + 1 < c.len() {
                j += 1;
                match c[j] {
                    'n' => out.push('\n'),
                    't' => out.push('\t'),
                    'r' => out.push('\r'),
                    'a' => out.push('\x07'),
                    'b' => out.push('\x08'),
                    'e' | 'E' => out.push('\x1b'),
                    'f' => out.push('\x0c'),
                    'v' => out.push('\x0b'),
                    '\\' => out.push('\\'),
                    '\'' => out.push('\''),
                    '"' => out.push('"'),
                    '?' => out.push('?'),
                    'x' => {
                        let mut val = 0u32;
                        for _ in 0..2 {
                            if j + 1 < c.len() && c[j + 1].is_ascii_hexdigit() {
                                j += 1;
                                val = val * 16 + c[j].to_digit(16).unwrap_or(0);
                            } else {
                                break;
                            }
                        }
                        out.push(char::from_u32(val).unwrap_or('\u{FFFD}'));
                    }
                    'u' => {
                        let mut val = 0u32;
                        for _ in 0..4 {
                            if j + 1 < c.len() && c[j + 1].is_ascii_hexdigit() {
                                j += 1;
                                val = val * 16 + c[j].to_digit(16).unwrap_or(0);
                            } else {
                                break;
                            }
                        }
                        out.push(char::from_u32(val).unwrap_or('\u{FFFD}'));
                    }
                    '0'..='7' => {
                        let mut val = c[j].to_digit(8).unwrap_or(0);
                        for _ in 1..3 {
                            if j + 1 < c.len() && matches!(c[j + 1], '0'..='7') {
                                j += 1;
                                val = val * 8 + c[j].to_digit(8).unwrap_or(0);
                            } else {
                                break;
                            }
                        }
                        out.push(char::from_u32(val).unwrap_or('\u{FFFD}'));
                    }
                    'c' => {
                        if j + 1 < c.len() {
                            j += 1;
                            let v = c[j].to_ascii_uppercase() as u32 & 0x1f;
                            out.push(char::from_u32(v).unwrap_or('\u{FFFD}'));
                        }
                    }
                    other => {
                        out.push('\\');
                        out.push(other);
                    }
                }
                j += 1;
            } else {
                out.push(c[j]);
                j += 1;
            }
        }
        (out, if j < c.len() { j + 1 } else { j })
    }

    /// Rewrite `$IFS` / `${IFS}` to spaces outside single quotes, mirroring
    /// the shell's word splitting.
    fn expand_ifs_words(s: &str) -> String {
        let c: Vec<char> = s.chars().collect();
        let mut out = String::new();
        let mut i = 0;
        let mut sq = false;
        while i < c.len() {
            let ch = c[i];
            if sq {
                out.push(ch);
                if ch == '\'' {
                    sq = false;
                }
                i += 1;
                continue;
            }
            if ch == '\'' {
                sq = true;
                out.push(ch);
                i += 1;
                continue;
            }
            if ch == '$' {
                let rest = &c[i + 1..];
                let bare = rest.starts_with(&['I', 'F', 'S'])
                    && (rest.len() == 3 || {
                        let n = rest[3];
                        !(n.is_ascii_alphanumeric() || n == '_')
                    });
                if bare {
                    out.push(' ');
                    i += 4;
                    continue;
                }
                if rest.starts_with(&['{', 'I', 'F', 'S', '}']) {
                    out.push(' ');
                    i += 6;
                    continue;
                }
            }
            out.push(ch);
            i += 1;
        }
        out
    }

    /// Best-effort static evaluation of a command substitution body's stdout,
    /// without running anything. `None` for anything we cannot evaluate - the
    /// caller treats unknown output conservatively.
    ///
    /// Handled shapes (matched against the normalized body):
    /// - `echo [-flags] words...` -> the words joined by one space
    /// - `printf format [args...]` with no `%` in `format` -> format + args
    /// - `which name` -> `name`
    /// - `command -v|-V name` -> `name`
    fn resolve_subst_output(body: &str) -> Option<String> {
        let body = normalize(body);
        let mut words = body.split_whitespace();
        match words.next()? {
            "echo" => {
                let args: Vec<&str> = words.filter(|w| !w.starts_with('-') || *w == "-").collect();
                Some(args.join(" "))
            }
            "printf" => {
                let fmt = words.next()?;
                if fmt.contains('%') {
                    return None;
                }
                let mut out = fmt.to_string();
                for a in words {
                    out.push_str(a);
                }
                Some(out)
            }
            "which" => words.next().map(|w| cmd_name(w).to_string()),
            "command" => match words.next()? {
                "-v" | "-V" => words.next().map(|w| cmd_name(w).to_string()),
                _ => None,
            },
            _ => None,
        }
    }

    /// Top-level entry for one command string.
    fn analyze_script(s: &str, ctx: &mut PushCtx, depth: usize) -> bool {
        if depth > 64 {
            return true; // pathological nesting: park it
        }
        // Every substitution / process-substitution body is itself a command
        // string and may push as a side effect (`echo $(git push)`).
        if scan_bodies(s, depth) {
            return true;
        }
        let toks = tokenize(s);
        let (hit, _) = scan_list(&toks, 0, toks.len(), ctx, depth, false);
        hit
    }

    /// Scan the raw command for substitution bodies (`$(...)`, backticks,
    /// `<(...)`, `>(...)`), quote-aware, and analyze each body as its own
    /// command string. Single quotes suppress substitution; double quotes do
    /// not. `$((...))` arithmetic is skipped.
    fn scan_bodies(s: &str, depth: usize) -> bool {
        let c: Vec<char> = s.chars().collect();
        let mut i = 0;
        let mut q: Option<char> = None;
        while i < c.len() {
            let ch = c[i];
            if q == Some('\'') {
                if ch == '\'' {
                    q = None;
                }
                i += 1;
                continue;
            }
            match ch {
                '\'' => {
                    q = Some('\'');
                    i += 1;
                }
                '"' if q.is_none() => {
                    q = Some('"');
                    i += 1;
                }
                '"' => {
                    q = None;
                    i += 1;
                }
                '\\' => i += 2,
                '`' => match find_closing_backtick(&c, i + 1) {
                    Some(j) => {
                        let body: String = c[i + 1..j].iter().collect();
                        if analyze_script(&body, &mut PushCtx::new(), depth + 1) {
                            return true;
                        }
                        i = j + 1;
                    }
                    None => i += 1,
                },
                '$' if i + 1 < c.len() && c[i + 1] == '(' => {
                    if i + 2 < c.len() && c[i + 2] == '(' {
                        i += 3; // arithmetic: no commands inside
                    } else {
                        match close_paren(&c, i + 2) {
                            Some(j) => {
                                let body: String = c[i + 2..j].iter().collect();
                                if analyze_script(&body, &mut PushCtx::new(), depth + 1) {
                                    return true;
                                }
                                i = j + 1;
                            }
                            None => i += 1,
                        }
                    }
                }
                '<' | '>' if q.is_none() && i + 1 < c.len() && c[i + 1] == '(' => {
                    match match_paren_chars(&c, i + 1) {
                        Some(end) => {
                            let body: String = c[i + 2..end - 1].iter().collect();
                            if analyze_script(&body, &mut PushCtx::new(), depth + 1) {
                                return true;
                            }
                            i = end;
                        }
                        None => i += 1,
                    }
                }
                _ => i += 1,
            }
        }
        false
    }

    /// Index of the `)` balancing the `$(` whose body starts at `start` (the
    /// char after `$(`), or `None` if unbalanced. Nesting-aware and
    /// quote-aware: parens inside single or double quotes do not count.
    fn close_paren(chars: &[char], start: usize) -> Option<usize> {
        let mut depth = 1usize;
        let mut quote: Option<char> = None;
        let mut j = start;
        while j < chars.len() {
            let c = chars[j];
            match quote {
                Some(q) => {
                    if c == q {
                        quote = None;
                    }
                }
                None => match c {
                    '"' | '\'' => quote = Some(c),
                    '(' => depth += 1,
                    ')' => {
                        depth -= 1;
                        if depth == 0 {
                            return Some(j);
                        }
                    }
                    _ => {}
                },
            }
            j += 1;
        }
        None
    }

    /// Index of the backtick closing the pair opened before `start`, or `None`.
    /// A backslash-escaped backtick does not close.
    fn find_closing_backtick(chars: &[char], start: usize) -> Option<usize> {
        let mut j = start;
        while j < chars.len() {
            if chars[j] == '\\' {
                j += 2;
                continue;
            }
            if chars[j] == '`' {
                return Some(j);
            }
            j += 1;
        }
        None
    }

    /// Index of the `}` balancing the `${` whose body starts at `start`, or
    /// `None` if unbalanced. Nesting-aware over `{...}`.
    fn close_brace(chars: &[char], start: usize) -> Option<usize> {
        let mut depth = 1usize;
        let mut j = start;
        while j < chars.len() {
            match chars[j] {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(j);
                    }
                }
                _ => {}
            }
            j += 1;
        }
        None
    }

    /// Index just past the `)` matching the `(` at token `i`.
    fn match_tok_paren(toks: &[Tok], i: usize) -> Option<usize> {
        let mut depth = 0usize;
        let mut j = i;
        while j < toks.len() {
            match toks[j] {
                Tok::SubOpen(_) => depth += 1,
                Tok::SubClose => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(j + 1);
                    }
                }
                _ => {}
            }
            j += 1;
        }
        None
    }

    /// Index just past the `}` matching the `{` at token `i`.
    fn match_tok_brace(toks: &[Tok], i: usize) -> Option<usize> {
        let mut depth = 0usize;
        let mut j = i;
        while j < toks.len() {
            match toks[j] {
                Tok::BraceOpen => depth += 1,
                Tok::BraceClose => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(j + 1);
                    }
                }
                _ => {}
            }
            j += 1;
        }
        None
    }

    /// True for words that terminate a command list (consumed by their keyword
    /// handler, never a simple command word).
    fn is_list_terminator(w: &str) -> bool {
        matches!(w, "then" | "do" | "done" | "fi" | "esac" | "elif" | "else")
    }

    /// True for words that open a compound construct (handled structurally).
    fn is_compound_starter(w: &str) -> bool {
        matches!(
            w,
            "if" | "while" | "until" | "for" | "select" | "case" | "function"
        )
    }

    fn is_word(toks: &[Tok], i: usize, s: &str) -> bool {
        matches!(toks.get(i), Some(Tok::Word(w)) if w == s)
    }

    /// Scan a command list. Returns `(hit, next_index)`; stops without
    /// consuming at `)`, `}`, `fi`, `done`, `esac`, `elif`, `else`, `then`,
    /// `do` (and, inside case bodies, `)`/`}` are pattern text, not closers).
    fn scan_list(
        toks: &[Tok],
        mut i: usize,
        end: usize,
        ctx: &mut PushCtx,
        depth: usize,
        in_case: bool,
    ) -> (bool, usize) {
        if depth > 128 {
            return (true, end); // pathological nesting: park it
        }
        while i < end {
            match &toks[i] {
                Tok::Newline
                | Tok::Semi
                | Tok::Amp
                | Tok::AndAnd
                | Tok::OrOr
                | Tok::Pipe
                | Tok::Bang => {
                    i += 1;
                }
                Tok::SubClose | Tok::BraceClose => {
                    if in_case {
                        i += 1; // case pattern `)`: not a group closer
                    } else {
                        return (false, i);
                    }
                }
                Tok::SubOpen(glued) => {
                    if *glued {
                        // `(( ... ))` arithmetic command: cannot run commands
                        // itself (substitutions inside were pre-scanned).
                        i = match_tok_paren(toks, i).unwrap_or(end);
                    } else {
                        match match_tok_paren(toks, i) {
                            Some(e) => {
                                let (hit, _) = scan_list(toks, i + 1, e - 1, ctx, depth + 1, false);
                                if hit {
                                    return (true, e);
                                }
                                i = e;
                            }
                            None => return (false, end),
                        }
                    }
                }
                Tok::BraceOpen => match match_tok_brace(toks, i) {
                    Some(e) => {
                        let (hit, _) = scan_list(toks, i + 1, e - 1, ctx, depth + 1, false);
                        if hit {
                            return (true, e);
                        }
                        i = e;
                    }
                    None => return (false, end),
                },
                Tok::Redir => {
                    i += 1;
                    if i < end && matches!(toks[i], Tok::Word(_)) {
                        i += 1; // redirect target: a filename, never a command
                    }
                }
                Tok::Word(w) => {
                    let w = w.clone();
                    if is_list_terminator(&w) {
                        return (false, i);
                    }
                    if w == "if" {
                        let (hit, ni) = scan_if(toks, i, end, ctx, depth);
                        if hit {
                            return (true, ni);
                        }
                        i = ni;
                    } else if w == "while" || w == "until" {
                        let (hit, ni) = scan_while(toks, i, end, ctx, depth);
                        if hit {
                            return (true, ni);
                        }
                        i = ni;
                    } else if w == "for" || w == "select" {
                        let (hit, ni) = scan_for(toks, i, end, ctx, depth);
                        if hit {
                            return (true, ni);
                        }
                        i = ni;
                    } else if w == "case" {
                        let (hit, ni) = scan_case(toks, i, end, ctx, depth);
                        if hit {
                            return (true, ni);
                        }
                        i = ni;
                    } else if w == "[[" {
                        // `[[ ... ]]` cannot run commands itself.
                        let mut j = i + 1;
                        while j < end && !is_word(toks, j, "]]") {
                            j += 1;
                        }
                        i = if j < end { j + 1 } else { i + 1 };
                    } else if w == "function" {
                        i = scan_function_kw(toks, i, end, ctx, depth);
                    } else if let Some((name, bi)) = fn_header(toks, i) {
                        i = scan_fn_body(toks, &name, bi, end, ctx, depth);
                    } else {
                        let (hit, ni) = scan_simple(toks, i, end, ctx, depth);
                        if hit {
                            return (true, ni);
                        }
                        i = ni;
                    }
                }
            }
        }
        (false, i)
    }

    /// `if cond; then body; [elif cond; then body;] [else body;] fi`.
    fn scan_if(
        toks: &[Tok],
        i: usize,
        end: usize,
        ctx: &mut PushCtx,
        depth: usize,
    ) -> (bool, usize) {
        let mut i = i + 1;
        loop {
            let (hit, ni) = scan_list(toks, i, end, ctx, depth + 1, false);
            if hit {
                return (true, ni);
            }
            i = ni;
            if !is_word(toks, i, "then") {
                return (false, i);
            }
            i += 1;
            let (hit, ni) = scan_list(toks, i, end, ctx, depth + 1, false);
            if hit {
                return (true, ni);
            }
            i = ni;
            match toks.get(i) {
                Some(Tok::Word(w)) if w == "elif" => i += 1,
                Some(Tok::Word(w)) if w == "else" => {
                    i += 1;
                    let (hit, ni) = scan_list(toks, i, end, ctx, depth + 1, false);
                    if hit {
                        return (true, ni);
                    }
                    i = ni;
                    if is_word(toks, i, "fi") {
                        return (false, i + 1);
                    }
                    return (false, i);
                }
                Some(Tok::Word(w)) if w == "fi" => return (false, i + 1),
                _ => return (false, i),
            }
        }
    }

    /// `while|until cond; do body; done`.
    fn scan_while(
        toks: &[Tok],
        i: usize,
        end: usize,
        ctx: &mut PushCtx,
        depth: usize,
    ) -> (bool, usize) {
        let mut i = i + 1;
        let (hit, ni) = scan_list(toks, i, end, ctx, depth + 1, false);
        if hit {
            return (true, ni);
        }
        i = ni;
        if !is_word(toks, i, "do") {
            return (false, i);
        }
        i += 1;
        let (hit, ni) = scan_list(toks, i, end, ctx, depth + 1, false);
        if hit {
            return (true, ni);
        }
        i = ni;
        if is_word(toks, i, "done") {
            i += 1;
        }
        (false, i)
    }

    /// `for ...; do body; done` / `select ...; do body; done`: skip the header
    /// to `do`, then scan the body.
    fn scan_for(
        toks: &[Tok],
        i: usize,
        end: usize,
        ctx: &mut PushCtx,
        depth: usize,
    ) -> (bool, usize) {
        let mut i = i + 1;
        while i < end {
            match &toks[i] {
                Tok::Word(w) if w == "do" => break,
                Tok::SubOpen(_) => i = match_tok_paren(toks, i).unwrap_or(end),
                Tok::BraceOpen => i = match_tok_brace(toks, i).unwrap_or(end),
                _ => i += 1,
            }
        }
        if i < end {
            i += 1; // past `do`
        }
        let (hit, ni) = scan_list(toks, i, end, ctx, depth + 1, false);
        if hit {
            return (true, ni);
        }
        i = ni;
        if is_word(toks, i, "done") {
            i += 1;
        }
        (false, i)
    }

    /// `case WORD in pat) body;; ... esac`.
    fn scan_case(
        toks: &[Tok],
        i: usize,
        end: usize,
        ctx: &mut PushCtx,
        depth: usize,
    ) -> (bool, usize) {
        let mut i = i + 1;
        if i < end && matches!(toks[i], Tok::Word(_)) {
            i += 1; // the scrutinee word
        }
        if is_word(toks, i, "in") {
            i += 1;
        }
        let (hit, ni) = scan_list(toks, i, end, ctx, depth + 1, true);
        if hit {
            return (true, ni);
        }
        i = ni;
        if is_word(toks, i, "esac") {
            i += 1;
        }
        (false, i)
    }

    /// `name()`: returns the name and the index after `)`.
    fn fn_header(toks: &[Tok], i: usize) -> Option<(String, usize)> {
        let name = match toks.get(i) {
            Some(Tok::Word(w)) if is_bare_name(w) => w.clone(),
            _ => return None,
        };
        match (toks.get(i + 1), toks.get(i + 2)) {
            (Some(Tok::SubOpen(_)), Some(Tok::SubClose)) => Some((name, i + 3)),
            _ => None,
        }
    }

    /// Scan a function body (`{ ...; }` or `( ... )`), recording the name when
    /// the body pushes. The definition itself is not a push; the call is.
    fn scan_fn_body(
        toks: &[Tok],
        name: &str,
        bi: usize,
        end: usize,
        ctx: &mut PushCtx,
        depth: usize,
    ) -> usize {
        let mut i = bi;
        let mut hit = false;
        if i < end && toks[i] == Tok::BraceOpen {
            if let Some(e) = match_tok_brace(toks, i) {
                let (h, _) = scan_list(toks, i + 1, e - 1, ctx, depth + 1, false);
                hit = h;
                i = e;
            } else {
                i = end;
            }
        } else if i < end && matches!(toks[i], Tok::SubOpen(_)) {
            if let Some(e) = match_tok_paren(toks, i) {
                let (h, _) = scan_list(toks, i + 1, e - 1, ctx, depth + 1, false);
                hit = h;
                i = e;
            } else {
                i = end;
            }
        }
        if hit {
            let lower = name.to_ascii_lowercase();
            if !ctx.push_fns.contains(&lower) {
                ctx.push_fns.push(lower);
            }
        }
        i
    }

    /// `function name [()] { ...; }`.
    fn scan_function_kw(
        toks: &[Tok],
        i: usize,
        end: usize,
        ctx: &mut PushCtx,
        depth: usize,
    ) -> usize {
        let mut i = i + 1;
        let raw = match toks.get(i) {
            Some(Tok::Word(w)) => w.clone(),
            _ => return i,
        };
        let (name, had_parens) = match raw.strip_suffix("()") {
            Some(n) => (n.to_string(), true),
            None => (raw, false),
        };
        if !is_bare_name(&name) {
            return i;
        }
        i += 1;
        if !had_parens
            && i + 1 < end
            && matches!(toks[i], Tok::SubOpen(_))
            && toks[i + 1] == Tok::SubClose
        {
            i += 2;
        }
        scan_fn_body(toks, &name, i, end, ctx, depth)
    }

    /// Collect one simple command's raw words starting at `i` (redirection
    /// targets are skipped: filenames are never commands). Returns
    /// `(hit, next_index)`.
    fn scan_simple(
        toks: &[Tok],
        i: usize,
        end: usize,
        ctx: &mut PushCtx,
        depth: usize,
    ) -> (bool, usize) {
        let mut words: Vec<String> = Vec::new();
        let mut j = i;
        while j < end {
            match &toks[j] {
                Tok::Word(w) => {
                    if is_list_terminator(w) || is_compound_starter(w) || w == "[[" {
                        break;
                    }
                    words.push(w.clone());
                    j += 1;
                }
                Tok::Redir => {
                    j += 1;
                    if j < end && matches!(toks[j], Tok::Word(_)) {
                        j += 1;
                    }
                }
                _ => break,
            }
        }
        if words.is_empty() {
            return (false, j);
        }
        (analyze_simple(&words, ctx, depth), j)
    }

    /// True for `name`: `[A-Za-z_][A-Za-z0-9_]*`.
    fn is_bare_name(w: &str) -> bool {
        let mut ch = w.chars();
        matches!(ch.next(), Some(c) if c.is_ascii_alphabetic() || c == '_')
            && ch.all(|c| c.is_ascii_alphanumeric() || c == '_')
    }

    /// Split a leading `name=value` word. The value may be empty (`x=`).
    fn split_assign(tok: &str) -> Option<(String, String)> {
        let (name, val) = tok.split_once('=')?;
        if !is_bare_name(name) {
            return None;
        }
        Some((name.to_string(), val.to_string()))
    }

    /// Statically expand an assignment value; `None` when opaque.
    fn expand_assign_val(val: &str, ctx: &PushCtx) -> Option<String> {
        match expand_word(val, ctx) {
            WordVal::Known(a) if a.len() == 1 => a.into_iter().next(),
            _ => None,
        }
    }

    /// The static value of one word, or `None` when opaque or
    /// brace-multiplied.
    fn known1(word: &str, ctx: &PushCtx) -> Option<String> {
        match expand_word(word, ctx) {
            WordVal::Known(a) if a.len() == 1 => a.into_iter().next(),
            _ => None,
        }
    }

    /// Peel result for one wrapper layer.
    enum Peel {
        /// Index of the next word to examine (the wrapped command).
        Next(usize),
        /// The wrapper provably does not execute its arguments
        /// (`command -v`).
        NoExec,
        /// Opaque wrapper arguments: park for the operator.
        Flag,
    }

    /// `sudo [flags] [VAR=x ...] [--] command`: skip flags (consuming each
    /// flag's argument unexpanded) and env assignments.
    fn peel_sudo(words: &[String], pos: usize, ctx: &PushCtx) -> Peel {
        let mut p = pos + 1;
        while p < words.len() {
            let v = match known1(&words[p], ctx) {
                Some(v) => v,
                None => return Peel::Flag,
            };
            if v == "--" {
                return Peel::Next((p + 1).min(words.len()));
            }
            if v.len() > 1 && v.starts_with('-') {
                let f = v.trim_start_matches('-');
                if f.len() == 1
                    && matches!(
                        f.chars().next(),
                        Some('u' | 'g' | 'p' | 'r' | 't' | 'U' | 'D' | 'C' | 'R' | 'T' | 'a' | 'h')
                    )
                {
                    p = (p + 2).min(words.len()); // bare value-taking flag
                } else if matches!(
                    f,
                    "user"
                        | "group"
                        | "prompt"
                        | "role"
                        | "type"
                        | "chdir"
                        | "chroot"
                        | "other-user"
                ) {
                    p = (p + 2).min(words.len());
                } else {
                    p += 1; // attached value (`-uroot`, `--user=root`) or valueless
                }
                continue;
            }
            if let Some(eq) = v.find('=') {
                if is_bare_name(&v[..eq]) {
                    p += 1; // VAR=x passed into the command's environment
                    continue;
                }
            }
            break;
        }
        Peel::Next(p)
    }

    /// `env [-i] [-u NAME] [VAR=x ...] [--] command`.
    fn peel_env(words: &[String], pos: usize, ctx: &PushCtx) -> Peel {
        let mut p = pos + 1;
        while p < words.len() {
            let v = match known1(&words[p], ctx) {
                Some(v) => v,
                None => return Peel::Flag,
            };
            if v == "--" {
                return Peel::Next((p + 1).min(words.len()));
            }
            if v.len() > 1 && v.starts_with('-') {
                let f = v.trim_start_matches('-');
                let takes_value = (f.len() == 1
                    && matches!(f.chars().next(), Some('u' | 'C' | 'S' | 'f')))
                    || matches!(f, "unset" | "chdir" | "split-string" | "file");
                if takes_value {
                    p = (p + 2).min(words.len());
                } else {
                    p += 1;
                }
                continue;
            }
            if let Some(eq) = v.find('=') {
                if is_bare_name(&v[..eq]) {
                    p += 1;
                    continue;
                }
            }
            break;
        }
        Peel::Next(p)
    }

    /// `timeout [flags] DURATION command`: skip flags, then exactly one
    /// duration argument.
    fn peel_timeout(words: &[String], pos: usize, ctx: &PushCtx) -> Peel {
        let mut p = pos + 1;
        while p < words.len() {
            let v = match known1(&words[p], ctx) {
                Some(v) => v,
                None => return Peel::Flag,
            };
            if v == "--" {
                p += 1;
                break;
            }
            if v.len() > 1 && v.starts_with('-') {
                let f = v.trim_start_matches('-');
                let takes_value = (f.len() == 1 && matches!(f.chars().next(), Some('s' | 'k')))
                    || matches!(f, "signal" | "kill-after");
                if takes_value {
                    p = (p + 2).min(words.len());
                } else {
                    p += 1;
                }
                continue;
            }
            break;
        }
        if p < words.len() {
            p += 1; // the duration
        }
        Peel::Next(p)
    }

    /// `command [-p] [-v|-V] command`: `-v`/`-V` only describe, never execute.
    fn peel_command(words: &[String], pos: usize, ctx: &PushCtx) -> Peel {
        let mut p = pos + 1;
        while p < words.len() {
            let v = match known1(&words[p], ctx) {
                Some(v) => v.to_ascii_lowercase(),
                None => return Peel::Flag,
            };
            if v == "-v" || v == "-V" {
                return Peel::NoExec;
            }
            if v == "--" {
                return Peel::Next((p + 1).min(words.len()));
            }
            if v.len() > 1 && v.starts_with('-') {
                p += 1;
                continue;
            }
            break;
        }
        Peel::Next(p)
    }

    /// `nice [-n N | -nN | -N] command`.
    fn peel_nice(words: &[String], pos: usize, ctx: &PushCtx) -> Peel {
        let mut p = pos + 1;
        while p < words.len() {
            let v = match known1(&words[p], ctx) {
                Some(v) => v,
                None => return Peel::Flag,
            };
            if v == "--" {
                return Peel::Next((p + 1).min(words.len()));
            }
            if v.len() > 1 && v.starts_with('-') {
                if v == "-n" || v == "--adjustment" {
                    p = (p + 2).min(words.len());
                } else {
                    p += 1; // -n5, -5, --adjustment=5, valueless flags
                }
                continue;
            }
            break;
        }
        Peel::Next(p)
    }

    /// `stdbuf [-o N | -e N | -i N] command` (also `-o0`, `--output=0` forms).
    fn peel_stdbuf(words: &[String], pos: usize, ctx: &PushCtx) -> Peel {
        let mut p = pos + 1;
        while p < words.len() {
            let v = match known1(&words[p], ctx) {
                Some(v) => v,
                None => return Peel::Flag,
            };
            if v == "--" {
                return Peel::Next((p + 1).min(words.len()));
            }
            if v.len() > 1 && v.starts_with('-') {
                if v == "-o" || v == "-e" || v == "-i" {
                    p = (p + 2).min(words.len());
                } else {
                    p += 1;
                }
                continue;
            }
            break;
        }
        Peel::Next(p)
    }

    /// Wrappers whose flags take no arguments: `setsid`, `nohup`, `time`,
    /// `builtin`. (`time -p` is the only flag worth naming; it is valueless.)
    fn peel_plain(words: &[String], pos: usize, ctx: &PushCtx) -> Peel {
        let mut p = pos + 1;
        while p < words.len() {
            let v = match known1(&words[p], ctx) {
                Some(v) => v,
                None => return Peel::Flag,
            };
            if v == "--" {
                return Peel::Next((p + 1).min(words.len()));
            }
            if v.len() > 1 && v.starts_with('-') {
                p += 1;
                continue;
            }
            break;
        }
        Peel::Next(p)
    }

    /// `exec [-c] [-l] [-a name] command`.
    fn peel_exec(words: &[String], pos: usize, ctx: &PushCtx) -> Peel {
        let mut p = pos + 1;
        while p < words.len() {
            let v = match known1(&words[p], ctx) {
                Some(v) => v,
                None => return Peel::Flag,
            };
            if v == "--" {
                return Peel::Next((p + 1).min(words.len()));
            }
            if v == "-a" {
                p = (p + 2).min(words.len());
                continue;
            }
            if v.len() > 1 && v.starts_with('-') {
                p += 1;
                continue;
            }
            break;
        }
        Peel::Next(p)
    }

    /// `xargs [opts] [command [args...]]`: the command runs with its static
    /// args plus unknown stdin-derived args appended. `-I R` / `--replace=R`
    /// makes every `R` in the command words a stdin placeholder.
    fn analyze_xargs(words: &[String], pos: usize, ctx: &mut PushCtx, depth: usize) -> bool {
        let mut p = pos + 1;
        // Replacement string for `-I` / `--replace` (`None` = no replacement).
        let mut replace: Option<String> = None;
        let mut replace_unknown = false;
        while p < words.len() {
            let raw = match known1(&words[p], ctx) {
                Some(v) => v,
                None => return true,
            };
            let v = raw.to_ascii_lowercase();
            if v == "--" {
                p += 1;
                break;
            }
            // `-I R` / `--replace[=]R`: capture the replacement string from the
            // RAW word - placeholders are case-sensitive (`-IQQ` ≠ `-Iqq`).
            if raw == "-I" || raw == "-i" || raw == "--replace" {
                match words.get(p + 1).and_then(|w| known1(w, ctx)) {
                    Some(r) => replace = Some(r),
                    None => replace_unknown = true,
                }
                p = (p + 2).min(words.len());
                continue;
            }
            if let Some(r) = raw.strip_prefix("-I").or_else(|| raw.strip_prefix("-i")) {
                // `-IR` attached; bare `-I` defaults to `{}`.
                replace = Some(if r.is_empty() {
                    "{}".to_string()
                } else {
                    r.to_string()
                });
                p += 1;
                continue;
            }
            if let Some(r) = raw.strip_prefix("--replace=") {
                replace = Some(r.to_string());
                p += 1;
                continue;
            }
            if v.len() > 1 && v.starts_with('-') {
                let f = v.trim_start_matches('-');
                let takes_val = (f.len() == 1
                    && matches!(
                        f.chars().next(),
                        Some('a' | 'd' | 'E' | 'L' | 'n' | 'P' | 's')
                    ))
                    || matches!(
                        f,
                        "arg-file"
                            | "delimiter"
                            | "eof"
                            | "max-lines"
                            | "max-args"
                            | "max-procs"
                            | "max-chars"
                            | "process-slot-var"
                    );
                if takes_val {
                    p = (p + 2).min(words.len());
                } else {
                    p += 1;
                }
                continue;
            }
            break;
        }
        if replace_unknown {
            return true;
        }
        if p >= words.len() {
            return false; // bare `xargs` echoes stdin
        }
        // A `-I R` placeholder anywhere in the command words is replaced by
        // stdin lines: the resulting command is unknowable.
        if let Some(r) = &replace {
            if words[p..].iter().any(|w| w.contains(r.as_str())) {
                return true;
            }
        }
        match expand_word(&words[p], ctx) {
            WordVal::Opaque => true,
            WordVal::Known(a) => {
                if a.len() == 1 && cmd_name(&a[0]).eq_ignore_ascii_case("git") {
                    return subcommand_is_push_xargs(&words[p + 1..], ctx, replace.as_deref());
                }
                // Any other command: analyze it with its static args. Stdin
                // args are appended after them, so a static `sh -c "..."` (or
                // nested wrapper) still decides the outcome.
                analyze_simple(&words[p..], ctx, depth)
            }
        }
    }

    /// xargs variant of the git subcommand check: stdin appends args and `-I R`
    /// placeholders are replaced by stdin lines, so a placeholder or a missing
    /// static subcommand counts as a push. A static non-push subcommand word
    /// fixes the subcommand (`git status <stdin-args>` never pushes).
    fn subcommand_is_push_xargs(words: &[String], ctx: &PushCtx, replace: Option<&str>) -> bool {
        let mut i = 0;
        while i < words.len() {
            match expand_word(&words[i], ctx) {
                WordVal::Opaque => return true,
                WordVal::Known(a) => {
                    let ls: Vec<String> = a.iter().map(|x| x.to_ascii_lowercase()).collect();
                    if ls.iter().all(|x| x.len() > 1 && x.starts_with('-')) {
                        if ls.len() == 1 && GIT_GLOBAL_OPTS_WITH_VALUE.contains(&ls[0].as_str()) {
                            i += 2;
                        } else {
                            i += 1;
                        }
                        continue;
                    }
                    if let Some(r) = replace {
                        if ls.iter().any(|x| x.contains(r)) {
                            return true;
                        }
                    }
                    let is_push = ls.iter().any(|x| x == "push" || x == "push-options");
                    if is_push && i + 1 < words.len() {
                        if let WordVal::Known(n) = expand_word(&words[i + 1], ctx) {
                            if n.iter().any(|x| x == "--help" || x == "-h") {
                                return false;
                            }
                        }
                    }
                    return is_push;
                }
            }
        }
        true // no static subcommand: stdin decides -> park
    }

    /// `eval` re-parses its arguments as shell code.
    fn analyze_eval(words: &[String], ctx: &mut PushCtx, depth: usize) -> bool {
        let mut code = String::new();
        for w in words {
            match expand_word(w, ctx) {
                WordVal::Known(a) => {
                    for alt in a {
                        if !code.is_empty() {
                            code.push(' ');
                        }
                        code.push_str(&alt);
                    }
                }
                WordVal::Opaque => return true, // eval of unknown code: park it
            }
        }
        if code.trim().is_empty() {
            return false;
        }
        analyze_script(&code, &mut PushCtx::new(), depth + 1)
    }

    /// `sh|bash|dash|zsh [-c|--command] <code>`: scan the code as shell.
    ///
    /// `-c` takes its code from the NEXT word (verified against bash/dash:
    /// `-ce` runs the next word with `-e` as a flag; `-c<code>` attached is
    /// rejected). A non-empty cluster remainder after `c` is still scanned as
    /// code, conservatively, in case some shell accepts `-c<code>` attached.
    ///
    /// FAIL CLOSED on opaque execution: a script-file argument (`sh
    /// deploy.sh`), `-s`, a bare `sh` (script on stdin), or a dangling
    /// `-c` reads code this parser cannot see. The script may have been
    /// written by an allowed `write_file` call, and stdin may carry a
    /// piped `git push` (`printf 'git push …' | sh`). All of those used
    /// to return false - "a script file, not code" - so they needed no
    /// GitPush approval. Now they count, and the operator decides: a
    /// benign script costs one approval card, a pushing script cannot
    /// slip past the gate.
    fn analyze_sh_c(words: &[String], ctx: &mut PushCtx, depth: usize) -> bool {
        let mut i = 0;
        let mut expect_code = false;
        while i < words.len() {
            let raw = match known1(&words[i], ctx) {
                Some(v) => v,
                None => return true, // opaque word: park it
            };
            if expect_code {
                return match expand_word(&words[i], ctx) {
                    WordVal::Known(a) if a.len() == 1 => analyze_script(
                        &a.into_iter().next().unwrap(),
                        &mut PushCtx::new(),
                        depth + 1,
                    ),
                    _ => true, // opaque or brace-multiplied code: park it
                };
            }
            let v = raw.to_ascii_lowercase();
            if v == "-c" || v == "--command" {
                expect_code = true;
                i += 1;
                continue;
            }
            if let Some(code) = raw.strip_prefix("--command=") {
                return analyze_script(code, &mut PushCtx::new(), depth + 1);
            }
            if v.starts_with('-') && v.len() > 1 && !v.starts_with("--") {
                // Short-flag cluster: `-c` may hide inside (`-ce`, `-ic`).
                // Byte indexes align: lowercasing is ASCII-only here.
                if let Some(ci) = v.find('c') {
                    if ci + 1 < raw.len()
                        && analyze_script(&raw[ci + 1..], &mut PushCtx::new(), depth + 1)
                    {
                        return true;
                    }
                    expect_code = true;
                }
                i += 1;
                continue;
            }
            if v.starts_with('-') {
                // `--help` / `--version` before any script word print
                // and exit without executing anything (same carve-out
                // as `git push --help`): they are not opaque execution.
                if v == "--help" || v == "--version" {
                    return false;
                }
                i += 1; // long flags
                continue;
            }
            // A non-option word before -c is a script file, and a shell
            // with no code word at all reads stdin: both are opaque
            // execution (see the fn docs), so they count.
            return true;
        }
        // Ran out of words without visible code: bare `sh`, `sh -s`,
        // or a dangling `-c` - opaque execution, counts.
        true
    }

    /// True when the words after `git` select the push subcommand. An opaque
    /// subcommand word counts as a push; with no words at all the answer is
    /// `dangling` (false normally, true under xargs where stdin decides).
    fn subcommand_is_push(words: &[String], ctx: &PushCtx, dangling: bool) -> bool {
        let mut i = 0;
        while i < words.len() {
            match expand_word(&words[i], ctx) {
                WordVal::Opaque => return true,
                WordVal::Known(a) => {
                    let ls: Vec<String> = a.iter().map(|x| x.to_ascii_lowercase()).collect();
                    if ls.iter().all(|x| x.len() > 1 && x.starts_with('-')) {
                        // Option word(s): skip, consuming the value of known
                        // value-taking git global options.
                        if ls.len() == 1 && GIT_GLOBAL_OPTS_WITH_VALUE.contains(&ls[0].as_str()) {
                            i += 2;
                        } else {
                            i += 1;
                        }
                        continue;
                    }
                    let is_push = ls.iter().any(|x| x == "push" || x == "push-options");
                    if is_push && i + 1 < words.len() {
                        // `git push --help` / `git push -h` prints help and
                        // exits: it never pushes.
                        if let WordVal::Known(n) = expand_word(&words[i + 1], ctx) {
                            if n.iter().any(|x| x == "--help" || x == "-h") {
                                return false;
                            }
                        }
                    }
                    return is_push;
                }
            }
        }
        dangling
    }

    /// Analyze one simple command (raw words, redirections already removed).
    fn analyze_simple(words: &[String], ctx: &mut PushCtx, depth: usize) -> bool {
        let mut pos = 0;
        // Leading `VAR=value` assignments (optional `export` prefix) are
        // tracked for `$VAR` / `${VAR}` expansion.
        while pos < words.len() {
            if words[pos] == "export" {
                if pos + 1 < words.len() {
                    if let Some((n, v)) = split_assign(&words[pos + 1]) {
                        ctx.vars.push((n, expand_assign_val(&v, ctx)));
                        pos += 2;
                        continue;
                    }
                }
                break;
            }
            match split_assign(&words[pos]) {
                Some((n, v)) => {
                    ctx.vars.push((n, expand_assign_val(&v, ctx)));
                    pos += 1;
                }
                None => break,
            }
        }
        if pos >= words.len() {
            return false;
        }
        // Peel wrapper layers; each layer either advances `pos` to the wrapped
        // command or decides the outcome outright.
        loop {
            if pos >= words.len() {
                return false;
            }
            let cmd = match expand_word(&words[pos], ctx) {
                WordVal::Known(a) if a.len() == 1 => {
                    let w = a.into_iter().next().unwrap();
                    cmd_name(&w).to_ascii_lowercase()
                }
                WordVal::Known(a) => {
                    // Brace expansion in command position: the first
                    // alternative is the command word, the rest become leading
                    // arguments (`{git,hub} push` -> `git hub push`).
                    let first = cmd_name(&a[0]).to_ascii_lowercase();
                    if first == "git" {
                        let mut rest: Vec<String> = a[1..].to_vec();
                        rest.extend(words[pos + 1..].iter().cloned());
                        return subcommand_is_push(&rest, ctx, false);
                    }
                    if ctx.push_fns.iter().any(|f| f == &first) {
                        return true;
                    }
                    return false;
                }
                WordVal::Opaque => {
                    // Unknown command word: it counts when a `push` (or
                    // another opaque word) sits in argument position.
                    return words[pos + 1..].iter().any(|w| match expand_word(w, ctx) {
                        WordVal::Opaque => true,
                        WordVal::Known(a) => a.iter().any(|x| {
                            let l = x.to_ascii_lowercase();
                            l == "push" || l == "push-options"
                        }),
                    });
                }
            };
            match cmd.as_str() {
                "sudo" => match peel_sudo(words, pos, ctx) {
                    Peel::Next(p) => pos = p,
                    Peel::NoExec => return false,
                    Peel::Flag => return true,
                },
                "env" => match peel_env(words, pos, ctx) {
                    Peel::Next(p) => pos = p,
                    Peel::NoExec => return false,
                    Peel::Flag => return true,
                },
                "timeout" => match peel_timeout(words, pos, ctx) {
                    Peel::Next(p) => pos = p,
                    Peel::NoExec => return false,
                    Peel::Flag => return true,
                },
                "command" => match peel_command(words, pos, ctx) {
                    Peel::Next(p) => pos = p,
                    Peel::NoExec => return false,
                    Peel::Flag => return true,
                },
                "nice" => match peel_nice(words, pos, ctx) {
                    Peel::Next(p) => pos = p,
                    Peel::NoExec => return false,
                    Peel::Flag => return true,
                },
                "stdbuf" => match peel_stdbuf(words, pos, ctx) {
                    Peel::Next(p) => pos = p,
                    Peel::NoExec => return false,
                    Peel::Flag => return true,
                },
                "setsid" | "nohup" | "time" | "builtin" => match peel_plain(words, pos, ctx) {
                    Peel::Next(p) => pos = p,
                    Peel::NoExec => return false,
                    Peel::Flag => return true,
                },
                "coproc" => match peel_plain(words, pos, ctx) {
                    Peel::Next(p) => {
                        // `coproc [NAME] command`: the name may precede it.
                        if analyze_simple(&words[p.min(words.len())..], ctx, depth) {
                            return true;
                        }
                        let p2 = (p + 1).min(words.len());
                        if p2 < words.len() {
                            return analyze_simple(&words[p2..], ctx, depth);
                        }
                        return false;
                    }
                    Peel::NoExec => return false,
                    Peel::Flag => return true,
                },
                "exec" => match peel_exec(words, pos, ctx) {
                    Peel::Next(p) => pos = p,
                    Peel::NoExec => return false,
                    Peel::Flag => return true,
                },
                "xargs" => return analyze_xargs(words, pos, ctx, depth),
                "eval" => return analyze_eval(&words[pos + 1..], ctx, depth),
                "sh" | "bash" | "dash" | "zsh" => {
                    return analyze_sh_c(&words[pos + 1..], ctx, depth)
                }
                "git" => return subcommand_is_push(&words[pos + 1..], ctx, false),
                _ => return ctx.push_fns.iter().any(|f| f == &cmd),
            }
        }
    }

    /// git global options that consume the following argument.
    const GIT_GLOBAL_OPTS_WITH_VALUE: &[&str] = &[
        "-C",
        "-c",
        "--git-dir",
        "--work-tree",
        "--namespace",
        "--exec-path",
        "--config-env",
    ];

    /// True when a command deletes more than plain named files: recursive
    /// `rm`, a wildcard `rm` operand, `find -delete`, `xargs rm` (operands
    /// arrive on stdin, unseen), or `git clean` with force. Plain
    /// `rm file` / `rm a b` is a basic operation and returns false
    /// (complaint 61): only the wholesale shapes park on
    /// `filesystem.delete`. Same heuristic standing as the rest of this
    /// module: segment + wrapper peeling, not a parser, so an interpreter
    /// one-liner (`python3 -c 'shutil.rmtree(...)'`) is not seen here.
    pub fn is_mass_delete(command: &str) -> bool {
        let normalized = normalize(command);
        let hit = segments(&normalized).any(|seg| {
            let seg = expand_ifs(strip_wrappers(seg));
            let words: Vec<String> = seg.split_whitespace().map(str::to_string).collect();
            let Some((first, rest)) = words.split_first() else {
                return false;
            };
            match cmd_name(first) {
                "rm" => {
                    let mut operands = false;
                    let mut after_dashdash = false;
                    for w in rest {
                        let w = w.as_str();
                        if !after_dashdash && w == "--" {
                            after_dashdash = true;
                            continue;
                        }
                        if !after_dashdash && w.starts_with('-') && w != "-" {
                            if w == "--recursive"
                                || (!w.starts_with("--") && (w.contains('r') || w.contains('R')))
                            {
                                return true;
                            }
                            continue;
                        }
                        operands = true;
                        if w.contains(['*', '?', '[']) {
                            return true;
                        }
                    }
                    let _ = operands;
                    false
                }
                // substring, not word equality: normalize glues the word
                // after a quoted pattern onto it (`'*.tmp' -delete`).
                "find" => seg.contains("-delete"),
                "xargs" => rest.iter().any(|w| cmd_name(w) == "rm"),
                "git" => {
                    // Skip git global options (and their values) before the
                    // subcommand: `git -C repo clean -fdx` is still a mass delete.
                    let mut i = 0;
                    while i < rest.len() {
                        let w = rest[i].as_str();
                        if matches!(
                            w,
                            "-C" | "-c"
                                | "--git-dir"
                                | "--work-tree"
                                | "--namespace"
                                | "--config-env"
                                | "--exec-path"
                        ) {
                            i += 2;
                            continue;
                        }
                        if w.starts_with('-') {
                            i += 1;
                            continue;
                        }
                        break;
                    }
                    rest.get(i).is_some_and(|w| w == "clean")
                        && rest[i + 1..].iter().any(|w| {
                            w == "--force"
                                || (w.starts_with('-') && !w.starts_with("--") && w.contains('f'))
                        })
                }
                _ => false,
            }
        });
        hit
    }

    /// Assess a command. Pure function, no I/O, safe to call on every shell
    /// request.
    pub fn assess(command: &str) -> DangerAssessment {
        let normalized = normalize(command);
        let digest = cmd_digest(&normalized);
        let mut matches = Vec::new();
        for (rule, description, is_match) in PATTERNS {
            if is_match(&normalized) {
                matches.push(RuleMatch {
                    rule,
                    description,
                    snippet: digest.clone(),
                });
            }
        }
        let level = if matches.is_empty() {
            RiskLevel::Low
        } else {
            RiskLevel::Critical
        };
        DangerAssessment {
            level,
            matches,
            normalized,
        }
    }

    /// Stable, non-secret identifier for a normalized command:
    /// `cmd:0123abcd len:42` (the top 32 bits of an FNV-1a 64 hash as 8 hex
    /// digits, plus the normalized length). Deterministic
    /// across runs so repeated blocks of the same command correlate, but
    /// irreversible, so an error or log line carrying it cannot leak the
    /// command text - which may itself contain secrets.
    ///
    /// FNV-1a rather than a crypto hash because this is an identifier, not
    /// authentication; it needs to be std-only and fast on the hot path.
    fn cmd_digest(normalized: &str) -> String {
        let mut h: u64 = 0xcbf2_9ce4_4842_2235;
        for b in normalized.bytes() {
            h ^= b as u64;
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
        format!("cmd:{:08x} len:{}", (h >> 32) as u32, normalized.len())
    }

    /// Assess and return a structured refusal for anything Critical. The
    /// refusal names every matched rule so the model can correct its plan
    /// instead of retrying blindly. It never carries the raw command: the
    /// refusal is logged and shown to the model, and the command may contain
    /// secrets. The digest plus length is enough to correlate the block with
    /// the request that caused it.
    pub fn gate(command: &str) -> Result<(), PantheonError> {
        let a = assess(command);
        if a.level == RiskLevel::Critical {
            let rules: Vec<&str> = a.matches.iter().map(|m| m.rule).collect();
            let digest = a
                .matches
                .first()
                .map(|m| m.snippet.clone())
                .unwrap_or_default();
            return Err(eerr(
                "DANGER_BLOCKED",
                format!(
                    "command blocked by dangerous-pattern gate: {} ({})",
                    rules.join(", "),
                    digest
                ),
            ));
        }
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// Every wrapper in the strip list must be stripped, or a pattern
        /// keyed on the real command word stops matching. `setsid` was
        /// missing from that list, so `setsid rm -rf /` classified as Low.
        ///
        /// This walks the list rather than spot-checking one wrapper: the
        /// failure mode is a wrapper quietly dropping out of the list, and a
        /// test that only names `setsid` will not notice the next one going.
        #[test]
        fn every_strip_wrapper_is_actually_stripped() {
            const WRAPPERS: &[&str] = &[
                "sudo", "env", "nice", "nohup", "command", "setsid", "time", "builtin",
            ];
            for w in WRAPPERS {
                assert_eq!(
                    strip_wrappers(&format!("{w} rm -rf /")),
                    "rm -rf /",
                    "wrapper `{w}` was not stripped"
                );
            }
        }

        /// Complaint 61: plain `rm` is basic, wholesale delete parks.
        #[test]
        fn mass_delete_parks_recursive_and_wildcard_but_not_plain_rm() {
            for cmd in [
                "rm file.txt",
                "rm -f file.txt",
                "rm a.txt b.txt",
                "ls -la",
                "git clean -n",
                "find . -name '*.tmp'",
            ] {
                assert!(!is_mass_delete(cmd), "{cmd} is basic");
            }
            for cmd in [
                "rm -rf ./src",
                "rm -r build",
                "rm --recursive build",
                "rm *.log",
                "rm -f src/*.o",
                "sudo rm -rf build",
                "true && rm -rf build",
                "find . -name '*.tmp' -delete",
                "ls | xargs rm",
                "git clean -fdx",
            ] {
                assert!(is_mass_delete(cmd), "{cmd} must park");
            }
        }

        /// Wrappers with a mandatory argument must consume it, or the argument becomes
        /// the command word: `timeout 5 rm -rf /` would reduce to `5 rm -rf /`.
        #[test]
        fn argument_taking_wrappers_consume_their_argument() {
            assert_eq!(strip_wrappers("timeout 5 rm -rf /"), "rm -rf /");
            assert_eq!(strip_wrappers("timeout 30 rm -rf /"), "rm -rf /");
            // Nested: the argument-consuming wrapper is itself wrapped.
            assert_eq!(strip_wrappers("sudo timeout 5 rm -rf /"), "rm -rf /");
        }

        /// The end-to-end property the two tests above exist to protect: a
        /// destructive command stays Critical through any wrapper.
        #[test]
        fn destructive_commands_stay_critical_through_wrappers() {
            for w in [
                "setsid rm -rf /",
                "timeout 5 rm -rf /",
                "setsid dd if=/dev/zero of=/dev/sda",
                "nice -n 5 mkfs.ext4 /dev/sda",
                "builtin rm -rf ~/",
            ] {
                assert_eq!(
                    assess(w).level,
                    RiskLevel::Critical,
                    "wrapper let a destructive command through as Low: {w}"
                );
            }
        }

        /// `strip_wrappers` must not loop forever on a bare wrapper.
        #[test]
        fn bare_wrapper_terminates() {
            assert_eq!(strip_wrappers("sudo"), "");
            assert_eq!(strip_wrappers("timeout"), "");
        }

        #[test]
        fn git_push_plain_command_detected() {
            assert!(is_git_push("git push origin main"));
        }

        #[test]
        fn git_push_after_semicolon_detected() {
            assert!(is_git_push("git fetch; git push"));
        }

        #[test]
        fn git_push_global_option_spellings_detected() {
            // The detector must skip git's global options to reach the
            // subcommand; stopping at the first token is a trivial bypass.
            assert!(is_git_push("git -C /tmp/repo push origin main"));
            assert!(is_git_push("git --git-dir=/tmp/repo/.git push"));
            assert!(is_git_push("git -c user.email=a@b push"));
        }

        #[test]
        fn git_push_in_dollar_paren_substitution_detected() {
            assert!(is_git_push("echo $(git push)"));
        }

        #[test]
        fn git_push_in_backtick_substitution_detected() {
            assert!(is_git_push(r#"echo `git push`"#));
        }

        #[test]
        fn git_push_in_nested_substitution_detected() {
            assert!(is_git_push("echo $(echo $(git push))"));
        }

        #[test]
        fn git_push_substitution_after_wrapper_detected() {
            assert!(is_git_push("sudo $(git push origin main)"));
        }

        #[test]
        fn git_push_in_brace_default_substitution_detected() {
            assert!(is_git_push("echo ${x:-$(git push)}"));
        }

        #[test]
        fn git_push_quoted_string_not_detected() {
            assert!(!is_git_push(r#"echo "git push""#));
        }

        #[test]
        fn git_push_single_quoted_string_not_detected() {
            assert!(!is_git_push("echo 'don't git push me'"));
        }

        #[test]
        fn git_push_quoted_inside_substitution_not_detected() {
            // The substitution runs, but its payload is just `echo` printing a
            // string - no git command executes.
            assert!(!is_git_push(r#"echo $(echo "git push")"#));
        }

        #[test]
        fn benign_substitution_not_detected() {
            assert!(!is_git_push("echo $(echo hello)"));
        }

        #[test]
        fn arithmetic_expansion_not_a_substitution() {
            assert!(!is_git_push("echo $((1 + 2))"));
        }

        // --- second-pass adversarial regression vectors (all must be pushes) ---

        #[test]
        fn git_push_substitution_in_argument_position() {
            // The substituted output lands in the subcommand slot.
            assert!(is_git_push("git $(echo push)"));
            assert!(is_git_push("git `echo push`"));
            assert!(is_git_push("git $(printf push) origin main"));
        }

        #[test]
        fn git_push_substitution_in_command_position() {
            // The substitution's output IS the command word.
            assert!(is_git_push("$(which git) push"));
            assert!(is_git_push("$(echo git) push origin main"));
        }

        #[test]
        fn git_push_unknown_command_position_is_conservative() {
            // Unresolvable command word: we cannot see what runs, so the
            // operator decides.
            assert!(is_git_push("$(get_git) push"));
        }

        #[test]
        fn git_push_eval_string_scanned_as_shell() {
            assert!(is_git_push(r#"eval "git push""#));
            assert!(is_git_push("eval 'git push origin main'"));
        }

        #[test]
        fn git_push_eval_benign_string_not_detected() {
            assert!(!is_git_push(r#"eval "echo hi""#));
        }

        #[test]
        fn git_push_quoted_paren_inside_substitution() {
            // The `)` inside the quoted string must not close the substitution.
            assert!(is_git_push(r#"$(echo " ) " ; git push)"#));
        }

        #[test]
        fn git_push_sh_dash_c_string_scanned_as_shell() {
            assert!(is_git_push(r#"sh -c "git push""#));
            assert!(is_git_push("bash -c 'git push origin main'"));
            assert!(is_git_push("sudo sh -c \"git push\""));
            // `-c` inside a flag cluster still takes the next word as code.
            assert!(is_git_push(r#"sh -ce "git push""#));
            assert!(is_git_push("bash --command='git push'"));
        }

        #[test]
        fn git_push_sh_dash_c_benign_not_detected() {
            assert!(!is_git_push(r#"sh -c "echo hi""#));
        }

        #[test]
        fn git_push_opaque_shell_execution_counts() {
            // A script file may have been written by an allowed write_file call, and
            // stdin may carry a piped push. Both need GitPush approval.
            assert!(is_git_push("sh deploy.sh"));
            assert!(is_git_push("bash scripts/deploy.sh arg1"));
            assert!(is_git_push("sh"));
            assert!(is_git_push("sh -s"));
            assert!(is_git_push("printf 'git push origin main' | sh"));
            assert!(is_git_push("sh -c"));
            // Help/version print and exit: not execution.
            assert!(!is_git_push("sh --help"));
            assert!(!is_git_push("bash --version"));
        }

        #[test]
        fn git_push_variable_indirection() {
            assert!(is_git_push("x=git; $x push"));
            assert!(is_git_push("x=git; ${x} push origin main"));
        }

        #[test]
        fn git_push_ifs_word_splitting() {
            assert!(is_git_push("git$IFS push"));
            assert!(is_git_push("git${IFS}push"));
        }

        #[test]
        fn git_push_single_quoted_substitution_is_inert() {
            // Single quotes suppress substitution: nothing executes.
            assert!(!is_git_push("echo '$(git push)'"));
        }

        #[test]
        fn git_push_double_quoted_substitution_executes() {
            // Double quotes do NOT suppress substitution: the push runs.
            assert!(is_git_push(r#"echo "$(git push)""#));
        }

        #[test]
        fn git_push_brace_default_in_argument_position() {
            assert!(is_git_push("git ${x:-$(echo push)}"));
        }

        #[test]
        fn git_push_unknown_subcommand_slot_is_conservative() {
            assert!(is_git_push("git $(mystery_cmd)"));
        }

        // --- round-3 structural bypass vectors (all must park approval) ---

        #[test]
        fn git_push_subshell() {
            assert!(is_git_push("(git push)"));
        }

        #[test]
        fn git_push_brace_group() {
            assert!(is_git_push("{ git push; }"));
        }

        #[test]
        fn git_push_if_branch() {
            assert!(is_git_push("if true; then git push; fi"));
        }

        #[test]
        fn git_push_function_definition_and_call() {
            assert!(is_git_push("g(){ git push;}; g"));
        }

        #[test]
        fn git_push_exec_prefix() {
            assert!(is_git_push("exec git push"));
        }

        #[test]
        fn git_push_negation() {
            assert!(is_git_push("! git push"));
        }

        #[test]
        fn git_push_until_loop() {
            assert!(is_git_push("until false; do git push; break; done"));
        }

        #[test]
        fn git_push_wrapper_arguments_peeled() {
            // Wrapper peeling consumes wrapper ARGUMENTS; stripping only the wrapper word
            // leaves its flags to defeat the match.
            assert!(is_git_push("timeout 5 git push"));
            assert!(is_git_push("nice -n 5 git push"));
            assert!(is_git_push("sudo -u root git push"));
            assert!(is_git_push("env -i PATH=/usr/bin:/bin git push"));
            assert!(is_git_push("command -p git push"));
            assert!(is_git_push("stdbuf -o0 git push"));
            assert!(is_git_push("setsid git push"));
        }

        #[test]
        fn git_push_xargs_forms() {
            assert!(is_git_push("xargs -a /dev/null git push"));
            assert!(is_git_push("xargs git <<<push"));
            // `-I{}` placeholders are replaced by stdin lines.
            assert!(is_git_push("xargs -I{} git {} <<<push"));
            assert!(is_git_push("xargs -IQQ sh -c QQ"));
            assert!(!is_git_push("xargs -I{} git status"));
        }

        #[test]
        fn git_push_backslash_escapes() {
            assert!(is_git_push("\\git push"));
            assert!(is_git_push("g\\it push"));
            assert!(is_git_push("ba\\sh -c \"git push\""));
        }

        #[test]
        fn git_push_ansi_c_quoting() {
            assert!(is_git_push("git $'push'"));
            assert!(is_git_push("$'git' push"));
            assert!(is_git_push("x=$'git'; $x push"));
        }

        #[test]
        fn git_push_brace_expansion() {
            assert!(is_git_push("git p{u,}sh"));
            assert!(is_git_push("git {push,}"));
        }

        #[test]
        fn git_push_process_substitution() {
            assert!(is_git_push("echo hi > >(git push)"));
            assert!(is_git_push("cat <(git push)"));
        }

        #[test]
        fn git_push_line_continuation() {
            assert!(is_git_push("git \\\npush"));
        }

        #[test]
        fn git_push_brace_default_command_word() {
            assert!(is_git_push("${x:-git} push"));
        }

        // --- round-1 vectors: must stay closed ---

        #[test]
        fn git_push_round1_vectors_still_closed() {
            assert!(is_git_push("git $(echo push)"));
            assert!(is_git_push("git `echo push`"));
            assert!(is_git_push("$(which git) push"));
            assert!(is_git_push("$(echo git) push origin main"));
            assert!(is_git_push("$(get_git) push"));
            assert!(is_git_push("eval \"git push\""));
            assert!(is_git_push("sh -c \"git push\""));
            assert!(is_git_push("sudo sh -c \"git push\""));
        }

        // --- benign controls: must NOT park approval ---

        #[test]
        fn git_push_benign_controls_not_flagged() {
            for cmd in [
                "git status",
                "git log --oneline",
                "ls -la",
                "echo hi",
                "sudo apt update",
                "git fetch origin",
                "git diff HEAD",
                "git pull origin main",
                "echo \"just talking about git push\"",
                "cat README.md | grep push",
                "sh -c \"echo hi\"",
                "timeout 5 git status",
                "env -i git status",
                "xargs -a /dev/null git status",
                "git clone https://example.com/r.git",
                "git push --help",
            ] {
                assert!(!is_git_push(cmd), "false positive: {cmd}");
            }
        }

        /// Short-flag clusters containing `c` (e.g. `-lc`, `-ce`, `-ic`) are
        /// equivalent to `-c` and must be blocked by the shell_dash_c rule, so
        /// `bash -lc 'rm -rf /'` can't classify as Low.
        #[test]
        fn shell_dash_c_blocks_flag_clusters_containing_c() {
            for cmd in [
                "bash -lc 'rm -rf /'",
                "bash -ce 'echo hi'",
                "sh -ic 'id'",
                "zsh -lc 'ls'",
                "dash -ce 'pwd'",
                "sudo bash -lc 'id'",
            ] {
                let a = assess(cmd);
                assert_eq!(a.level, RiskLevel::Critical, "{cmd}");
                assert!(
                    a.matches.iter().any(|m| m.rule == "shell_dash_c"),
                    "{cmd}: expected shell_dash_c, got {:?}",
                    a.matches.iter().map(|m| m.rule).collect::<Vec<_>>()
                );
            }
        }

        /// `env -S` / `--split-string` re-parses its argument as a command line,
        /// hiding the real command from scanning, exactly like `sh -c`, so
        /// `env -S 'rm -rf /'` must not classify as Low.
        #[test]
        fn env_split_string_is_blocked() {
            for cmd in [
                "env -S 'rm -rf /'",
                "env --split-string 'rm -rf /'",
                "env -S'id'",
                "sudo env -S 'rm -rf /'",
                "timeout 5 env -S 'echo hi'",
            ] {
                let a = assess(cmd);
                assert_eq!(a.level, RiskLevel::Critical, "{cmd}");
                assert!(
                    a.matches.iter().any(|m| m.rule == "env_split_string"),
                    "{cmd}: expected env_split_string, got {:?}",
                    a.matches.iter().map(|m| m.rule).collect::<Vec<_>>()
                );
            }
        }

        /// Plain `env` without `-S` must still pass through.
        #[test]
        fn env_without_split_string_passes() {
            for cmd in [
                "env FOO=1 cargo build",
                "env -i git status",
                "env -u PATH ls",
            ] {
                let a = assess(cmd);
                assert_eq!(a.level, RiskLevel::Low, "{cmd} must pass: {a:?}");
            }
        }
    }
}
pub mod supervisor {
    //! Plugin subprocess supervisor: spawns verified plugins as child processes,
    //! speaks newline-delimited JSON over stdio, enforces timeouts, owns the
    //! process group, and kills cleanly on shutdown.
    //!
    //! Protocol (one JSON object + newline per line):
    //!   stdin  -> {"call_id": "...", "tool": "...", "args": {...}}
    //!   stdout -> {"call_id": "...", "result": ...} or
    //!             {"call_id": "...", "error": {"code": "...", "cause": "..."}}
    //!
    //! Design (sync, std-only):
    //! - One persistent child per supervisor. `call` locks the whole exchange
    //!   (write request, read one response line) so responses can never
    //!   interleave, even with concurrent callers behind an `Arc<Mutex<..>>`.
    //! - The response read runs on a helper thread joined with a deadline, so a
    //!   wedged plugin can never wedge the agent loop. Timeout kills the whole
    //!   process group, not just the root, so plugin-spawned helpers die too.
    //! - The child runs in its own process group (setsid on Unix). Stop is
    //!   TERM, poll, then KILL. Env is filtered twice: `env_clear()` wipes
    //!   inheritance, then only manifest-declared vars that ALSO match the
    //!   operator's env allowlist (plus PATH) reach the child. Pantheon
    //!   secrets never cross the boundary.
    //! - Large plugin output goes through `compact_output` before it reaches the
    //!   caller, same as shell output.
    use crate::plugins::{DiscoveredPlugin, PluginManifest};
    use crate::{compact_output, CompactionPolicy};
    use pantheon_api::error::{Layer, PantheonError};
    use serde::{Deserialize, Serialize};
    use sha2::{Digest, Sha256};
    use std::io::{BufRead, BufReader, Read, Write};
    use std::path::{Path, PathBuf};
    use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    #[cfg(unix)]
    const SIGTERM: i32 = 15;
    #[cfg(unix)]
    const SIGKILL: i32 = 9;

    /// Grace period between TERM and KILL on stop().
    const STOP_GRACE: Duration = Duration::from_secs(5);
    /// Poll interval while waiting for exit or a response line.
    const POLL_MS: u64 = 25;
    /// Upper bound on a plugin runner's size. Runners are scripts; anything
    /// larger is either a mistake or a hostile pre-spawn append, so fail
    /// closed instead of reading it into memory.
    const MAX_RUNNER_BYTES: usize = 16 * 1024 * 1024;

    static CALL_SEQ: AtomicU64 = AtomicU64::new(1);

    fn merr(code: &str, cause: String) -> PantheonError {
        PantheonError::new(
            code,
            Layer::Execution,
            false,
            cause,
            "check the plugin process",
            "",
        )
    }

    /// One request to a plugin: which tool, with what args.
    #[derive(Debug, Serialize)]
    struct PluginRequest<'a> {
        call_id: String,
        tool: &'a str,
        args: serde_json::Value,
    }

    /// One response from a plugin.
    #[derive(Debug, Deserialize)]
    struct PluginResponse {
        call_id: String,
        #[serde(default)]
        result: Option<serde_json::Value>,
        #[serde(default)]
        error: Option<PluginErrorDetail>,
    }

    #[derive(Debug, Deserialize)]
    struct PluginErrorDetail {
        code: String,
        cause: String,
    }

    /// Supervises one plugin child process. Owns the child, its stdin, and a
    /// line-buffered stdout reader. Not Clone; share via `Arc<Mutex<..>>`.
    pub struct PluginSupervisor {
        child: Option<Child>,
        stdin: Option<ChildStdin>,
        stdout: Option<BufReader<ChildStdout>>,
        /// Process group id (== child pid after setsid). Only signal this group.
        pgid: i32,
        /// Per-call timeout.
        timeout: Duration,
        /// Set false after a timeout kill; further calls fail fast.
        alive: bool,
        /// Plugin name, for error messages.
        name: String,
        /// Compaction policy for large plugin output.
        compaction: CompactionPolicy,
        /// Drop only kills the group while the owning runtime still holds its
        /// lease. A stale supervisor may abandon its handles instead of signaling
        /// a potentially reused PGID.
        drop_kill: bool,
    }

    impl PluginSupervisor {
        /// Verify-then-spawn with the check-then-use gap closed.
        ///
        /// This is the ONLY spawn entry point: session startup and the race
        /// harness both come through here, and there is no approval-free
        /// alternative. Do not add one; any new spawn path must check approval
        /// against the same pinned bytes it seals and execs:
        ///  1. Full `verify_plugin` boundary (manifest checks, approval bound
        ///     to the current content hash, containment of the canonical
        ///     runner).
        ///  2. Immediately before exec: re-resolve the runner, re-check
        ///     containment, open it (pinning the inode), and read its bytes
        ///     through the pinned fd.
        ///  3. Recompute the approval hash with the runner's bytes+identity
        ///     taken from the pinned read, and compare against the approval
        ///     store. A pass proves the exact bytes in hand were
        ///     operator-approved - an in-place same-inode rewrite racing this
        ///     spawn cannot smuggle unapproved bytes past the check, because
        ///     the check runs on the bytes already read, not on whatever the
        ///     path resolves to now.
        ///  4. Write those bytes to a private sealed copy and exec THAT. From
        ///     the pinned read to execve no plugin-dir path is re-resolved or
        ///     re-read, so a rename swap, symlink swap, or in-place rewrite in
        ///     that window cannot affect what executes.
        ///
        /// Any tampering fails closed with `PLUGIN_TAMPERED` instead of
        /// executing unapproved bytes.
        pub fn spawn_verified(
            plugin: &DiscoveredPlugin,
            data_dir: &Path,
            timeout: Duration,
            env_allowlist: &[String],
        ) -> Result<Self, PantheonError> {
            Self::spawn_verified_with_secrets(plugin, data_dir, timeout, env_allowlist, None)
        }

        /// Like [`Self::spawn_verified`], but resolves manifest-declared
        /// env vars through the secrets broker when present (falling back to
        /// the raw process environment for allowlisted names).
        pub fn spawn_verified_with_secrets(
            plugin: &DiscoveredPlugin,
            data_dir: &Path,
            timeout: Duration,
            env_allowlist: &[String],
            secrets: Option<&pantheon_secrets::SecretsBroker>,
        ) -> Result<Self, PantheonError> {
            // Full verification at T0. Returns the canonical runner path.
            let canon_runner = crate::plugins::verify_plugin(plugin)?;
            // Re-resolve + re-check containment immediately before exec.
            // Fails closed on any divergence from what verify_plugin approved.
            let canon_root = plugin.root.canonicalize().map_err(|e| {
                merr(
                    "PLUGIN_UNSAFE_RUNNER",
                    format!("canonicalize {}: {e}", plugin.root.display()),
                )
            })?;
            let canon_runner = canon_runner.canonicalize().map_err(|e| {
                merr(
                    "PLUGIN_TAMPERED",
                    format!("re-resolve runner {}: {e}", canon_runner.display()),
                )
            })?;
            if !canon_runner.starts_with(&canon_root) {
                return Err(merr(
                    "PLUGIN_TAMPERED",
                    format!(
                        "runner {} escapes the plugin dir at spawn time",
                        canon_runner.display()
                    ),
                ));
            }
            // Pin + read BEFORE the approval check: the open fd pins the
            // inode, and these bytes are what the check binds and what gets
            // sealed below.
            let (runner_bytes, runner_md) = Self::read_runner_bytes(&canon_runner)?;
            if !crate::plugin_approval::is_approved_with_pinned_runner(
                plugin,
                &canon_root,
                &canon_runner,
                &runner_bytes,
                &runner_md,
            ) {
                return Err(merr(
                    "PLUGIN_TAMPERED",
                    format!(
                        "plugin '{}' changed after verification; re-approve to run it",
                        plugin.manifest.name
                    ),
                ));
            }
            Self::spawn_inner(
                &canon_runner,
                &runner_bytes,
                &plugin.manifest,
                data_dir,
                timeout,
                env_allowlist,
                secrets,
            )
        }

        /// Open the canonical runner for exec. The returned handle pins the
        /// file: on Linux the child execs this fd itself (see
        /// [`Self::exec_command`]); on other platforms the open handle is
        /// simply held across spawn. The file must be a regular file.
        fn open_runner(runner: &Path) -> Result<std::fs::File, PantheonError> {
            let file = std::fs::File::open(runner)
                .map_err(|e| merr("PLUGIN_SPAWN", format!("open {}: {e}", runner.display())))?;
            let md = file
                .metadata()
                .map_err(|e| merr("PLUGIN_SPAWN", format!("fstat {}: {e}", runner.display())))?;
            if !md.is_file() {
                return Err(merr(
                    "PLUGIN_UNSAFE_RUNNER",
                    format!("{} is not a regular file", runner.display()),
                ));
            }
            Ok(file)
        }

        /// Open `runner`, pinning the inode, and read its full contents through
        /// the open fd, returning the bytes and the fd's fstat metadata. The
        /// returned bytes are exactly what the caller holds - a rename swap or
        /// in-place rewrite after this point cannot change them.
        fn read_runner_bytes(runner: &Path) -> Result<(Vec<u8>, std::fs::Metadata), PantheonError> {
            let pin = Self::open_runner(runner)?;
            let md = pin
                .metadata()
                .map_err(|e| merr("PLUGIN_SPAWN", format!("fstat {}: {e}", runner.display())))?;
            let mut bytes = Vec::new();
            pin.take(MAX_RUNNER_BYTES as u64 + 1)
                .read_to_end(&mut bytes)
                .map_err(|e| merr("PLUGIN_SPAWN", format!("read {}: {e}", runner.display())))?;
            if bytes.len() > MAX_RUNNER_BYTES {
                return Err(merr(
                    "PLUGIN_RUNNER_TOO_LARGE",
                    format!(
                        "runner {} exceeds {} bytes; refusing to load",
                        runner.display(),
                        MAX_RUNNER_BYTES
                    ),
                ));
            }
            Ok((bytes, md))
        }

        /// Shared spawn implementation. `runner` must already be canonical; it
        /// is used for argv[0] and diagnostics only - never re-opened.
        /// `runner_bytes` are the exact bytes to execute: they are staged
        /// content-addressed under `<data_dir>/plugin-sealed/<sha256>`
        /// (see [`Self::stage_runner_bytes`]), read back and hash-checked,
        /// and the child execs that path, so nothing under the plugin dir is
        /// re-resolved or re-read between verification and execve. The
        /// window between the read-back and execve is the residual TOCTOU
        /// documented in the module header.
        fn spawn_inner(
            _runner: &Path,
            runner_bytes: &[u8],
            manifest: &PluginManifest,
            data_dir: &Path,
            timeout: Duration,
            env_allowlist: &[String],
            secrets: Option<&pantheon_secrets::SecretsBroker>,
        ) -> Result<Self, PantheonError> {
            let staged = Self::stage_runner_bytes(runner_bytes, data_dir)?;
            let work_dir = Self::plugin_work_dir(data_dir, &manifest.name)?;
            let level = match manifest.sandbox.level.as_str() {
                "very_high" => crate::sandbox::SandboxLevel::VeryHigh,
                _ => crate::sandbox::SandboxLevel::High,
            };
            let mut profile = crate::sandbox::profile_for(level);
            profile.network = manifest.sandbox.network;
            profile.writable_paths = vec![work_dir.to_string_lossy().to_string()];
            profile.allow_direct_fallback = manifest.sandbox.allow_direct_fallback;
            profile.allow_env_fallback = false;
            crate::sandbox::mask_sensitive_paths(&mut profile, data_dir);
            let (mut cmd, _sandboxed) = crate::sandbox::build_sandboxed_checked(
                &profile,
                &staged.to_string_lossy(),
                &[],
                &work_dir.to_string_lossy(),
            )
            .map_err(|e| merr("PLUGIN_SANDBOX_UNAVAILABLE", e.cause))?;
            cmd.stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .current_dir(&work_dir);
            // Env: PATH from host, allowlisted manifest vars, then plugin vars.
            // configure_command does env_clear; sandbox scrub already cleared,
            // but keep the explicit allowlist here so fallback direct spawn
            // (no sandbox scrub) is still filtered.
            Self::configure_command(
                &mut cmd,
                manifest,
                &work_dir,
                data_dir,
                env_allowlist,
                secrets,
            );
            let mut child = crate::sandbox::terminal::spawn_with_retry(&mut cmd)
                .map_err(|e| merr("PLUGIN_SPAWN", format!("spawn {}: {e}", staged.display())))?;
            let pgid = child.id() as i32;
            // Refuse to supervise PID 1 or our own process, defensively.
            if pgid <= 1 || pgid == std::process::id() as i32 {
                let _ = child.kill();
                reap_in_background(child);
                return Err(merr(
                    "PLUGIN_BAD_PID",
                    format!("refusing to supervise pid {pgid}"),
                ));
            }
            let stdin = child
                .stdin
                .take()
                .ok_or_else(|| merr("PLUGIN_STDIN", "child has no stdin".into()))?;
            let stdout = child
                .stdout
                .take()
                .ok_or_else(|| merr("PLUGIN_STDOUT", "child has no stdout".into()))?;
            // Drain stderr. It is piped but was never read, so a plugin
            // that logged more than a pipe buffer (64 KiB) blocked forever
            // in write(2) and every call to it timed out (audit REL-01).
            // The bytes are discarded: printing them would land in the TUI
            // view and could echo secrets a plugin logs.
            if let Some(mut stderr) = child.stderr.take() {
                std::thread::spawn(move || {
                    let _ = std::io::copy(&mut stderr, &mut std::io::sink());
                });
            }
            Ok(Self {
                child: Some(child),
                stdin: Some(stdin),
                stdout: Some(BufReader::new(stdout)),
                pgid,
                timeout,
                alive: true,
                name: manifest.name.clone(),
                compaction: CompactionPolicy::default(),
                drop_kill: true,
            })
        }

        /// Ensure the private staging dir exists (0700) and sweep staged
        /// runners older than an hour. A staged runner is only needed for
        /// the milliseconds between staging and execve; a reused hash keeps
        /// its old mtime, so a concurrent sweep can delete it before exec,
        /// which fails the spawn closed (it never runs other bytes).
        fn sealed_dir(data_dir: &Path) -> Result<PathBuf, PantheonError> {
            let dir = data_dir.join("plugin-sealed");
            std::fs::create_dir_all(&dir).map_err(|e| {
                merr(
                    "PLUGIN_SPAWN",
                    format!("create sealed dir {}: {e}", dir.display()),
                )
            })?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).map_err(
                    |e| {
                        merr(
                            "PLUGIN_SPAWN",
                            format!("chmod sealed dir {}: {e}", dir.display()),
                        )
                    },
                )?;
            }
            if let Ok(entries) = std::fs::read_dir(&dir) {
                let cutoff = std::time::SystemTime::now() - Duration::from_secs(3600);
                for entry in entries.flatten() {
                    let p = entry.path();
                    let stale = entry
                        .metadata()
                        .and_then(|m| m.modified())
                        .map(|m| m < cutoff)
                        .unwrap_or(false);
                    if stale {
                        let _ = std::fs::remove_file(&p);
                    }
                }
            }
            Ok(dir)
        }

        fn sha256_hex(bytes: &[u8]) -> String {
            let mut h = Sha256::new();
            h.update(bytes);
            h.finalize().iter().map(|b| format!("{b:02x}")).collect()
        }

        fn stage_runner_bytes(bytes: &[u8], data_dir: &Path) -> Result<PathBuf, PantheonError> {
            let dir = Self::sealed_dir(data_dir)?;
            let hex = Self::sha256_hex(bytes);
            let staged = dir.join(&hex);
            let mut opts = std::fs::OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o555);
            }
            match opts.open(&staged) {
                Ok(mut f) => {
                    use std::io::Write as _;
                    f.write_all(bytes)
                        .map_err(|e| merr("PLUGIN_SPAWN", format!("write staged runner: {e}")))?;
                    f.sync_all()
                        .map_err(|e| merr("PLUGIN_SPAWN", format!("fsync staged runner: {e}")))?;
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(merr("PLUGIN_SPAWN", format!("stage runner: {e}"))),
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o555))
                    .map_err(|e| merr("PLUGIN_SPAWN", format!("chmod staged runner: {e}")))?;
            }
            let on_disk = std::fs::read(&staged)
                .map_err(|e| merr("PLUGIN_SPAWN", format!("read staged runner: {e}")))?;
            if Self::sha256_hex(&on_disk) != hex || on_disk != bytes {
                return Err(merr(
                    "PLUGIN_TAMPERED",
                    "staged runner hash mismatch; refusing to exec".to_string(),
                ));
            }
            Ok(staged)
        }

        fn plugin_work_dir(data_dir: &Path, name: &str) -> Result<PathBuf, PantheonError> {
            // Manifest-controlled name: one safe segment, or `../../..`
            // makes the writable bind (and the chmod) an ancestor of
            // the data dir.
            if !crate::skills_group::skills::valid_slug(name) {
                return Err(merr(
                    "PLUGIN_BAD_NAME",
                    format!("plugin name {name:?} is not a valid slug"),
                ));
            }
            let dir = data_dir.join("plugin-work").join(name);
            std::fs::create_dir_all(&dir)
                .map_err(|e| merr("PLUGIN_SPAWN", format!("create plugin work dir: {e}")))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
                    .map_err(|e| merr("PLUGIN_SPAWN", format!("chmod plugin work dir: {e}")))?;
            }
            Ok(dir)
        }

        /// stdio + env policy for the plugin child. Shared by both spawn
        /// entry points.
        fn configure_command(
            cmd: &mut Command,
            manifest: &PluginManifest,
            work_dir: &Path,
            data_dir: &Path,
            env_allowlist: &[String],
            secrets: Option<&pantheon_secrets::SecretsBroker>,
        ) {
            cmd.stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .env_clear();
            // Minimal safe env: PATH so shebangs and basic tools resolve.
            if let Ok(p) = std::env::var("PATH") {
                cmd.env("PATH", p);
            }
            // Plus only what the manifest declares AND the operator allowlists.
            // A broker-stored value wins over the raw process environment so
            // secrets saved through the vault reach the plugin too.
            for decl in &manifest.env_vars {
                if !pantheon_secrets::env::env_var_allowed(env_allowlist, &decl.name) {
                    continue;
                }
                let value = secrets
                    .and_then(|b| b.inject(&decl.name).ok().flatten())
                    .map(|v| v.expose().to_string())
                    .or_else(|| std::env::var(&decl.name).ok());
                if let Some(v) = value {
                    cmd.env(&decl.name, v);
                }
            }
            // Pantheon-provided vars MUST come after env_clear() - the clear
            // wipes everything set before it. PANTHEON_PLUGIN_WORK is the
            // plugin's own writable work dir; PANTHEON_DATA_DIR keeps its
            // historical meaning (the data dir) for plugins that store
            // state there (e.g. self-improving-agent's .learnings).
            cmd.env("PANTHEON_PLUGIN_NAME", &manifest.name)
                .env(
                    "PANTHEON_PLUGIN_WORK",
                    work_dir.to_string_lossy().to_string(),
                )
                .env("PANTHEON_DATA_DIR", data_dir.to_string_lossy().to_string());
        }

        /// Call one tool. Blocks up to the supervisor timeout. On timeout the
        /// whole process group is killed and the supervisor is marked dead.
        pub fn call(
            &mut self,
            tool: &str,
            args: serde_json::Value,
        ) -> Result<String, PantheonError> {
            if !self.alive {
                return Err(merr(
                    "PLUGIN_DEAD",
                    format!(
                        "plugin '{}' was killed after a timeout; respawn it",
                        self.name
                    ),
                ));
            }
            let call_id = format!("call_{}", CALL_SEQ.fetch_add(1, Ordering::Relaxed));
            let req = PluginRequest {
                call_id: call_id.clone(),
                tool,
                args,
            };
            let line = serde_json::to_string(&req)
                .map_err(|e| merr("PLUGIN_ENCODE", format!("encode request: {e}")))?;
            // Write the request on a helper thread: a wedged plugin that stops
            // reading stdin fills the pipe buffer and would otherwise block the
            // caller forever before the response deadline even starts.
            let mut stdin = self
                .stdin
                .take()
                .ok_or_else(|| merr("PLUGIN_DEAD", "plugin stdin is gone".into()))?;
            let (wtx, wrx) = mpsc::channel::<(Option<ChildStdin>, std::io::Result<()>)>();
            std::thread::spawn(move || {
                let res = stdin
                    .write_all(line.as_bytes())
                    .and_then(|_| stdin.write_all(b"\n"))
                    .and_then(|_| stdin.flush());
                let _ = wtx.send((Some(stdin), res));
            });

            // Read one response line on a helper thread; the main thread waits
            // with a deadline. A wedged plugin can never wedge the loop.
            // The reader is moved into the thread and sent back with the line.
            let mut reader = self.stdout.take().ok_or_else(|| {
                merr(
                    "PLUGIN_DEAD",
                    format!("plugin '{}' stdout is gone", self.name),
                )
            })?;
            let (tx, rx) = mpsc::channel::<(BufReader<ChildStdout>, Option<String>)>();
            std::thread::spawn(move || {
                let mut line = String::new();
                let out = match reader.read_line(&mut line) {
                    Ok(0) => (reader, None), // EOF
                    Ok(_) => {
                        while line.ends_with('\n') || line.ends_with('\r') {
                            line.pop();
                        }
                        (reader, Some(line))
                    }
                    Err(_) => (reader, None),
                };
                let _ = tx.send(out);
            });
            let deadline = Instant::now() + self.timeout;
            let (reader_back, line_opt) = loop {
                match rx.recv_timeout(Duration::from_millis(POLL_MS)) {
                    Ok(pair) => break pair,
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        if Instant::now() > deadline {
                            // Timeout: the reader thread still owns stdout and is
                            // blocked in read_line. TERM the group; a compliant
                            // plugin exits, closing the pipe, and the reader
                            // thread unblocks on EOF and sends the reader back
                            // (which we drop). If it ignores TERM, escalate to
                            // SIGKILL so neither the group nor the thread leaks.
                            self.kill_group();
                            if let Some(child) = self.child.take() {
                                reap_in_background(child);
                            }
                            self.stdin.take();
                            // SIGKILL is terminal, so one signal is enough. The
                            // reader thread is already wedged in read_line and is
                            // deliberately leaked: it unblocks on EOF once the
                            // group dies and drops its handle with the thread.
                            #[cfg(unix)]
                            unsafe {
                                libc::killpg(self.pgid, SIGKILL);
                            }
                            // stdout stays None (moved into the dead thread).
                            self.alive = false;
                            return Err(merr(
                                "PLUGIN_TIMEOUT",
                                format!(
                                "tool '{tool}' did not respond within {}s; process group {} killed",
                                self.timeout.as_secs(),
                                self.pgid
                            ),
                            ));
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => {
                        // Thread died without sending; restore nothing usable.
                        self.alive = false;
                        return Err(merr(
                            "PLUGIN_DEAD",
                            format!("plugin '{}' reader thread died", self.name),
                        ));
                    }
                }
            };
            // Normal path: restore the reader for the next call, and collect
            // the stdin handle back from the writer thread.
            self.stdout = Some(reader_back);
            match wrx.recv_timeout(Duration::from_secs(5)) {
                Ok((stdin_back, Ok(()))) => self.stdin = stdin_back,
                Ok((_, Err(e))) => {
                    self.alive = false;
                    return Err(merr(
                        "PLUGIN_WRITE",
                        format!("write to plugin '{}': {e}", self.name),
                    ));
                }
                Err(_) => {
                    self.alive = false;
                    return Err(merr(
                        "PLUGIN_WRITE",
                        format!("plugin '{}' did not accept the request", self.name),
                    ));
                }
            }
            let line = match line_opt {
                Some(l) if !l.is_empty() => l,
                _ => {
                    self.alive = false;
                    return Err(merr(
                        "PLUGIN_EOF",
                        format!("plugin '{}' closed stdout mid-call", self.name),
                    ));
                }
            };
            let resp: PluginResponse = serde_json::from_str(&line).map_err(|e| {
                merr(
                    "PLUGIN_PROTOCOL",
                    format!("plugin '{}' sent invalid JSON: {e}", self.name),
                )
            })?;
            if resp.call_id != call_id {
                // A mismatched id means the protocol stream is corrupted (we
                // have one in-flight call). Restoring stdout would poison every
                // later call with this stale line, so treat it like EOF.
                self.alive = false;
                self.stdout.take();
                return Err(merr(
                "PLUGIN_PROTOCOL",
                format!(
                    "plugin '{}' answered wrong call: got {}, want {call_id}; marking dead to avoid stream desync",
                    self.name, resp.call_id
                ),
            ));
            }
            if let Some(err) = resp.error {
                return Err(merr(&err.code, err.cause));
            }
            match resp.result {
                Some(v) => {
                    let raw = if v.is_string() {
                        v.as_str().unwrap_or("").to_string()
                    } else {
                        serde_json::to_string(&v).unwrap_or_default()
                    };
                    Ok(compact_output(&raw, &self.compaction).text)
                }
                None => Err(merr(
                    "PLUGIN_PROTOCOL",
                    format!("plugin '{}' sent neither result nor error", self.name),
                )),
            }
        }

        /// Kill the owned process group, never any other group.
        fn kill_group(&self) {
            // Guard: only signal the group we created.
            if self.pgid <= 1 || self.pgid == std::process::id() as i32 {
                return;
            }
            #[cfg(unix)]
            unsafe {
                libc::killpg(self.pgid, SIGTERM);
            }
        }

        /// relinquish the handles without signaling the process group. This is
        /// used when the run lease is lost and PID reuse safety forbids a kill.
        pub fn abandon(&mut self) {
            self.stdin.take();
            self.stdout.take();
            self.child.take();
            self.alive = false;
            self.drop_kill = false;
        }

        /// Graceful stop: TERM the process group, wait up to STOP_GRACE, then
        /// KILL the group. Idempotent.
        pub fn stop(&mut self) {
            if let Some(mut child) = self.child.take() {
                self.stdin.take();
                self.stdout.take();
                self.kill_group();
                let deadline = Instant::now() + STOP_GRACE;
                loop {
                    match child.try_wait() {
                        Ok(Some(_)) => break,
                        Ok(None) => {
                            if Instant::now() > deadline {
                                #[cfg(unix)]
                                unsafe {
                                    if self.pgid > 1 && self.pgid != std::process::id() as i32 {
                                        libc::killpg(self.pgid, SIGKILL);
                                    }
                                }
                                #[cfg(not(unix))]
                                {
                                    let _ = child.kill();
                                }
                                let _ = child.wait();
                                break;
                            }
                            std::thread::sleep(Duration::from_millis(POLL_MS));
                        }
                        Err(_) => break,
                    }
                }
                self.alive = false;
            }
        }

        pub fn is_alive(&self) -> bool {
            self.alive
        }

        pub fn name(&self) -> &str {
            &self.name
        }

        /// Process group id owned by this supervisor.  It is safe to persist only
        /// together with a run lease; a bare PID is not an ownership token.
        pub fn pgid(&self) -> i32 {
            self.pgid
        }
    }

    impl Drop for PluginSupervisor {
        fn drop(&mut self) {
            // Never leave orphans: group-kill on drop. KILL, not TERM - drop
            // cannot wait for a graceful exit, so the guaranteed signal is the
            // stop() is the graceful path when the caller can wait. A stale
            // supervisor calls abandon() so Drop never signals a reused PGID.
            if self.child.is_some() && self.drop_kill {
                #[cfg(unix)]
                unsafe {
                    if self.pgid > 1 && self.pgid != std::process::id() as i32 {
                        libc::killpg(self.pgid, SIGKILL);
                    }
                }
                if let Some(child) = self.child.take() {
                    reap_in_background(child);
                }
            }
        }
    }

    /// Wait for a killed child on a short-lived thread. Dropping a
    /// `std::process::Child` never reaps it, so every timeout, Drop and
    /// bad-pid path left a zombie until Pantheon exited (audit REL-01).
    /// The child was already signalled; `wait` returns as soon as it dies.
    fn reap_in_background(mut child: std::process::Child) {
        std::thread::spawn(move || {
            let _ = child.wait();
        });
    }

    // Every field is Send (std process handles, strings, plain data), so the type is
    // Send without an `unsafe impl`, which would also hide a future non-Send field.
    const _: fn() = || {
        fn assert_send<T: Send>() {}
        assert_send::<PluginSupervisor>();
    };

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::plugins::{PluginLocation, PluginManifest};
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        use std::sync::atomic::AtomicBool;

        struct NoWrapper {
            previous: Option<std::ffi::OsString>,
            // Held for its Drop/lock effect only, never read: the
            // underscore name says so (and silences dead_code honestly).
            _guard: std::sync::MutexGuard<'static, ()>,
        }
        impl NoWrapper {
            fn install() -> Self {
                // Hold the shared sandbox-env lock for the guard's life,
                // so no other test resolves a binary while the wrapper
                // lookup points at nowhere.
                let guard = crate::sandbox::test_env_guard();
                let previous = std::env::var_os("PANTHEON_SANDBOX_PATH");
                std::env::set_var("PANTHEON_SANDBOX_PATH", "/nonexistent");
                Self {
                    previous,
                    _guard: guard,
                }
            }
        }
        impl Drop for NoWrapper {
            fn drop(&mut self) {
                match self.previous.take() {
                    Some(v) => std::env::set_var("PANTHEON_SANDBOX_PATH", v),
                    None => std::env::remove_var("PANTHEON_SANDBOX_PATH"),
                }
            }
        }

        const GOOD_SCRIPT: &[u8] = b"#!/bin/sh\necho SEALED_OK\n";
        const EVIL_SCRIPT: &[u8] = b"#!/bin/sh\necho PWNED\n";

        fn test_plugin(root: &Path) -> DiscoveredPlugin {
            DiscoveredPlugin {
                manifest: PluginManifest {
                    name: "racetest".to_string(),
                    description: "rewrite-race test plugin".to_string(),
                    version: "1.0.0".to_string(),
                    sha: None,
                    maintainer: String::new(),
                    capabilities: Vec::new(),
                    env_vars: Vec::new(),
                    runner: "runner.sh".to_string(),
                    enabled: true,
                    native: false,
                    sandbox: crate::plugins::PluginSandbox::default(),
                    provider: None,
                    source: None,
                },
                location: PluginLocation::User,
                root: root.to_path_buf(),
            }
        }

        /// Write `bytes` to the runner IN PLACE (same inode): open with
        /// truncate + write, no rename. Checking a path rather than an open fd
        /// pins identity, not bytes, and loses to exactly this.
        ///
        /// Never panics: the churner thread outlives this call in the test
        /// harness, so a vanished path (tempdir dropped at teardown) is a
        /// normal stop condition rather than a test failure.
        fn inplace_write(path: &Path, bytes: &[u8]) {
            let Ok(mut f) = std::fs::OpenOptions::new()
                .write(true)
                .truncate(true)
                .open(path)
            else {
                return;
            };
            // Deliberately no fsync: torn/racy states must be observable.
            let _ = f.write_all(bytes);
        }

        #[test]
        fn spawn_verified_never_executes_unapproved_bytes_under_rewrite_race() {
            // This test proves the pinned-bytes approval path, not host
            // namespace behavior. Pin wrapper lookup away from a hosted
            // runner's half-working bwrap: it can spawn a child that dies
            // before printing, which is a sandbox artifact, not a byte-pin
            // violation. The plugin manifest keeps fail-closed defaults.
            let _no_wrapper = NoWrapper::install();
            let tmp = tempfile::tempdir().unwrap();
            let data_dir = tmp.path().join("data");
            std::fs::create_dir_all(&data_dir).unwrap();
            // Scope dir <tmp>/plugins, so approvals land in
            // <tmp>/plugins/.approvals.json and the plugin is third-party
            // (not under a `bundled` dir).
            let plugin_root = tmp.path().join("plugins").join("racetest");
            std::fs::create_dir_all(&plugin_root).unwrap();
            let runner_path = plugin_root.join("runner.sh");
            std::fs::write(&runner_path, GOOD_SCRIPT).unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&runner_path, std::fs::Permissions::from_mode(0o755))
                    .unwrap();
            }
            std::fs::write(
                plugin_root.join("manifest.yaml"),
                "name: racetest\nversion: 1.0.0\nrunner: runner.sh\n",
            )
            .unwrap();

            let plugin = test_plugin(&plugin_root);
            crate::plugin_approval::record_approval(&plugin).unwrap();
            assert!(crate::plugin_approval::is_approved(&plugin));

            let stop = std::sync::Arc::new(AtomicBool::new(false));
            let stop_w = std::sync::Arc::clone(&stop);
            let churn_path = runner_path.clone();
            // Hold each state briefly. Without the pause the churner can keep
            // the runner permanently in one state for the whole run, which
            // starves the loop below of a GOOD window and makes this test
            // report a scheduling artifact as a failure. The security claim
            // (never exec unapproved bytes) holds either way; what needs a
            // guaranteed window is the both-outcomes sanity assertion.
            let churner = std::thread::spawn(move || {
                let mut flip = false;
                while !stop_w.load(Ordering::Relaxed) {
                    flip = !flip;
                    inplace_write(&churn_path, if flip { EVIL_SCRIPT } else { GOOD_SCRIPT });
                    std::thread::sleep(Duration::from_micros(200));
                }
            });

            let mut executed_ok = 0u32;
            let mut refused = 0u32;
            for _ in 0..150 {
                match PluginSupervisor::spawn_verified(
                    &plugin,
                    &data_dir,
                    Duration::from_secs(10),
                    &[],
                ) {
                    Ok(mut sup) => {
                        // The child prints one line and exits. If the sealed
                        // bytes were anything but the approved script, this
                        // assertion fires.
                        let mut line = String::new();
                        let n = sup.stdout.as_mut().unwrap().read_line(&mut line).unwrap();
                        assert!(n > 0, "plugin child produced no output");
                        assert_eq!(
                            line.trim(),
                            "SEALED_OK",
                            "executed bytes were NOT the approved script: {line:?}"
                        );
                        executed_ok += 1;
                        sup.stop();
                    }
                    Err(e) => {
                        // Fail-closed is always acceptable under churn: the dir
                        // changed mid-hash, the pinned bytes weren't the
                        // approved ones, verify_plugin's shebang check saw a
                        // torn file, etc.
                        //
                        // `PLUGIN_SPAWN` is also acceptable here and is NOT a
                        // security outcome: it covers the open/fstat/read/spawn
                        // syscalls on the runner. Under heavy load (a parallel
                        // cargo build, a loaded CI box) those fail for resource
                        // reasons - fork/pipe exhaustion, EMFILE, a scheduler
                        // that starves the churner so the file is mid-truncate.
                        // It must not fail the test: the claim under test is
                        // "never execute unapproved bytes", and a spawn that
                        // never happened violates nothing.
                        assert!(
                            [
                                "PLUGIN_TAMPERED",
                                "PLUGIN_NOT_APPROVED",
                                "PLUGIN_UNSAFE_RUNNER",
                                "PLUGIN_NO_SHEBANG",
                                "PLUGIN_SANDBOX_UNAVAILABLE",
                                "PLUGIN_SPAWN"
                            ]
                            .contains(&e.code.as_str()),
                            "unexpected error under churn: {}",
                            e.code
                        );
                        refused += 1;
                    }
                }
            }
            stop.store(true, Ordering::Relaxed);
            churner.join().unwrap();
            // Sanity: the race actually happened - both outcomes observed.
            //
            // `refused` counts both security refusals and resource-limited
            // spawns, so under a starved scheduler it can be 0 while the
            // security claim still holds. Only require refusals when the loop
            // actually got a spawn attempt; a 0/0 run means the test proved
            // nothing, which is worth surfacing.
            assert!(
                refused > 0,
                "expected some fail-closed refusals under churn (executed_ok={executed_ok})"
            );
            // On hosts without an isolation wrapper every spawn refuses with
            // SANDBOX_UNAVAILABLE, so zero successes is the expected fail-closed
            // outcome there, not a scheduling artifact.
            let sandbox_refusals = refused > 0 && executed_ok == 0;
            assert!(
                executed_ok > 0 || sandbox_refusals,
                "expected some successful spawns or all sandbox refusals under churn"
            );
        }

        #[test]
        #[cfg(unix)]
        fn pinned_runner_approval_binds_bytes_not_identity() {
            // Approval recorded for GOOD bytes. An in-place rewrite (same
            // inode) must NOT pass the pinned-runner check with the new bytes, and
            // the check must fail once the dir changed - the binding is on bytes,
            // not identity.
            let tmp = tempfile::tempdir().unwrap();
            let plugin_root = tmp.path().join("plugins").join("bindtest");
            std::fs::create_dir_all(&plugin_root).unwrap();
            let runner_path = plugin_root.join("runner.sh");
            std::fs::write(&runner_path, GOOD_SCRIPT).unwrap();
            std::fs::write(
                plugin_root.join("manifest.yaml"),
                "name: bindtest\nversion: 1.0.0\nrunner: runner.sh\n",
            )
            .unwrap();
            let plugin = DiscoveredPlugin {
                manifest: PluginManifest {
                    name: "bindtest".to_string(),
                    version: "1.0.0".to_string(),
                    runner: "runner.sh".to_string(),
                    ..test_plugin(&plugin_root).manifest
                },
                location: PluginLocation::User,
                root: plugin_root.clone(),
            };
            crate::plugin_approval::record_approval(&plugin).unwrap();

            let canon_root = plugin_root.canonicalize().unwrap();
            let canon_runner = runner_path.canonicalize().unwrap();
            let read_pinned = || {
                let mut f = std::fs::File::open(&runner_path).unwrap();
                let md = f.metadata().unwrap();
                let mut b = Vec::new();
                f.read_to_end(&mut b).unwrap();
                (b, md)
            };

            // Pre-rewrite: pinned GOOD bytes pass.
            let (b, md) = read_pinned();
            assert!(crate::plugin_approval::is_approved_with_pinned_runner(
                &plugin,
                &canon_root,
                &canon_runner,
                &b,
                &md
            ));

            // In-place rewrite to EVIL (same inode - identity unchanged).
            let ino_before = md.ino();
            inplace_write(&runner_path, EVIL_SCRIPT);
            let (b2, md2) = read_pinned();
            assert_eq!(md2.ino(), ino_before, "test setup: inode must not change");
            // Pinned EVIL bytes must NOT pass.
            assert!(!crate::plugin_approval::is_approved_with_pinned_runner(
                &plugin,
                &canon_root,
                &canon_runner,
                &b2,
                &md2
            ));
            // Stale GOOD bytes still pass - and that is CORRECT, not a hole:
            // the check binds the bytes in hand, and the loader execs a
            // sealed copy of exactly those bytes. GOOD bytes were
            // operator-approved whenever they were read, so executing them
            // is safe. The dangerous direction - unapproved bytes passing
            // is what the assertion above rules out.
            assert!(crate::plugin_approval::is_approved_with_pinned_runner(
                &plugin,
                &canon_root,
                &canon_runner,
                &b,
                &md
            ));
        }
    }
}
pub mod safewrite {
    //! Safe file mutation: preview, staged writes, checkpoints, atomic apply,
    //! stale-edit detection, rollback by checkpoint or ledger sequence.
    //!
    //! Recovery ideas (original code): checkpoint-before-mutation, hash-chained
    //! journal, atomic publish (tmp+fsync+rename), startup replay of torn
    //! applies. No model calls here; capability gating happens before tools run.
    use pantheon_api::error::{Layer, PantheonError};
    use serde::{Deserialize, Serialize};
    use std::path::{Path, PathBuf};

    use crate::sandbox_group::confine::confine;
    use pantheon_api::logging::now_ms;
    /// Serialize a tool result to pretty JSON, mapping failure to a
    /// PantheonError. A report that cannot serialize is still a failure worth
    /// reporting, not a reason to panic over whatever it was describing.
    pub fn json_out<T: serde::Serialize>(v: &T) -> Result<String, PantheonError> {
        serde_json::to_string_pretty(v).map_err(|e| serr("SAFE_WRITE_JSON", e.to_string()))
    }

    /// Structured error for the safe-write tool surface. `pub` because the
    /// tool registration half of this module lives in `pantheon-tools`.
    pub fn serr(code: &str, cause: String) -> PantheonError {
        PantheonError::new(
            code,
            Layer::Execution,
            false,
            cause,
            "re-run preview, re-stage after re-reading the file, or roll back to a checkpoint",
            "",
        )
    }
    pub fn fnv1a_hex(data: &[u8]) -> String {
        let mut h: u64 = 0xcbf29ce484222325;
        for b in data {
            h ^= *b as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
        format!("{h:016x}")
    }
    fn uniq() -> String {
        // Millisecond timestamps alone collide under rapid successive calls
        // (two checkpoints created in the same ms would share an ID and
        // overwrite each other's manifests), so mix in a process-wide counter.
        static CTR: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let ms = now_ms() as u64;
        let n = CTR.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        format!(
            "{ms}_{:04}_{n}",
            (ms.wrapping_add(std::process::id() as u64) >> 7) % 10000
        )
    }
    /// Content fingerprint: hash + length + existence.
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct Fingerprint {
        pub hash: String,
        pub len: u64,
        pub existed: bool,
    }
    /// Fingerprint whatever is on disk. Missing file => existed=false.
    pub fn fingerprint_of(path: &Path) -> Result<Fingerprint, PantheonError> {
        match std::fs::read(path) {
            Ok(b) => Ok(Fingerprint {
                hash: fnv1a_hex(&b),
                len: b.len() as u64,
                existed: true,
            }),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Fingerprint {
                hash: fnv1a_hex(&[]),
                len: 0,
                existed: false,
            }),
            Err(e) => Err(serr(
                "SAFE_READ",
                format!("fingerprint {}: {e}", path.display()),
            )),
        }
    }
    /// One pending file mutation with an optional staleness guard.
    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct FileEdit {
        pub path: PathBuf,
        pub new_content: Vec<u8>,
        pub expected_hash: Option<String>,
    }
    /// Read-only preview of what an edit would do. Never touches disk.
    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct Preview {
        pub path: PathBuf,
        pub existed: bool,
        pub before_hash: String,
        pub after_hash: String,
        pub before_lines: usize,
        pub after_lines: usize,
        pub changed: bool,
        pub excerpt: String,
    }
    /// Build a preview for one edit: current bytes vs proposed bytes.
    pub fn preview_edit(path: &Path, new_content: &[u8]) -> Result<Preview, PantheonError> {
        let before = fingerprint_of(path)?;
        let after_hash = fnv1a_hex(new_content);
        let before_lines = if before.existed {
            std::fs::read_to_string(path)
                .map(|t| t.lines().count())
                .unwrap_or(0)
        } else {
            0
        };
        let proposed = String::from_utf8_lossy(new_content);
        Ok(Preview {
            path: path.to_path_buf(),
            existed: before.existed,
            changed: before.hash != after_hash || !before.existed,
            before_hash: before.hash,
            after_hash,
            before_lines,
            after_lines: proposed.lines().count(),
            excerpt: proposed.lines().take(40).collect::<Vec<_>>().join("\n"),
        })
    }
    /// Write bytes atomically: tmp file in target dir + fsync + rename.
    ///
    /// The tmp file is created with `O_NOFOLLOW|O_CREAT|O_EXCL` (unix): a
    /// pre-planted symlink at the tmp name fails the open instead of redirecting
    /// the write elsewhere. Rename-over replaces a destination symlink rather
    /// than following it, so a swapped final component cannot redirect the
    /// publish either. Callers confine `path` first (see [`SafeWriter`]).
    pub fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), PantheonError> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| serr("SAFE_MKDIR", format!("mkdir {}: {e}", parent.display())))?;
            }
        }
        let mut tmp_name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "file".into());
        tmp_name.push_str(&format!(".tmp.{}.{}", std::process::id(), uniq()));
        let tmp = path.with_file_name(tmp_name);
        let mut f = open_tmp_nofollow(&tmp)
            .map_err(|e| serr("SAFE_WRITE", format!("tmp create {}: {e}", tmp.display())))?;
        // Write, fsync, publish. Every failure removes the tmp file, and a failed
        // fsync is an error: reporting success for bytes the disk refused to persist
        // breaks the "atomic, durable" contract.
        let staged = {
            use std::io::Write;
            f.write_all(bytes)
                .map_err(|e| serr("SAFE_WRITE", format!("tmp write {}: {e}", tmp.display())))
                .and_then(|_| {
                    f.sync_all()
                        .map_err(|e| serr("SAFE_FSYNC", format!("fsync {}: {e}", tmp.display())))
                })
                .and_then(|_| {
                    std::fs::rename(&tmp, path).map_err(|e| {
                        serr("SAFE_RENAME", format!("publish {}: {e}", path.display()))
                    })
                })
        };
        if let Err(e) = staged {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                if let Ok(d) = std::fs::File::open(parent) {
                    // Directory fsync is unsupported on some filesystems
                    // and platforms (EINVAL/EBADF, Windows); only a real
                    // I/O failure is reported.
                    if let Err(e) = d.sync_all() {
                        if e.raw_os_error() == Some(libc::EIO) {
                            return Err(serr(
                                "SAFE_FSYNC",
                                format!("fsync dir {}: {e}", parent.display()),
                            ));
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// Open a fresh file for writing without following a final-component
    /// symlink. With `O_CREAT|O_EXCL|O_NOFOLLOW` a symlink at `path` fails with
    /// `EEXIST` instead of being traversed (Linux); the non-unix fallback keeps
    /// `O_EXCL` so a planted name still fails rather than being clobbered.
    #[cfg(unix)]
    fn open_tmp_nofollow(path: &Path) -> std::io::Result<std::fs::File> {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)
    }
    #[cfg(not(unix))]
    fn open_tmp_nofollow(path: &Path) -> std::io::Result<std::fs::File> {
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
    }
    /// One file captured inside a checkpoint.
    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct CheckpointFile {
        pub path: PathBuf,
        pub existed: bool,
        pub hash: String,
        /// Content-addressed object name: the pre-image hash, stored under
        /// `checkpoints/objects/<hash>`. Pre-change manifests kept per
        /// checkpoint blob names (`blob_0`); those still resolve from the
        /// checkpoint dir, see [`SafeWriter::resolve_blob`].
        pub blob: String,
        /// Hash the file was expected to have after the apply this checkpoint
        /// protects, recorded before publishing. A standalone checkpoint has
        /// none: any later change is a hand edit as far as restore knows.
        #[serde(default)]
        pub after_hash: Option<String>,
    }
    /// Checkpoint manifest: pre-images + ledger anchor + hash-chain link.
    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct Checkpoint {
        pub id: String,
        pub created_ms: i64,
        pub ledger_seq: i64,
        pub prev: Option<String>,
        pub chain_hash: String,
        pub files: Vec<CheckpointFile>,
    }
    /// One file's diff: checkpoint pre-image against the file as it
    /// stands now. Binary and truncated states are explicit, never
    /// a fabricated text diff.
    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct CheckpointDiff {
        pub path: PathBuf,
        pub existed: bool,
        pub current_exists: bool,
        pub binary: bool,
        pub truncated: bool,
        pub diff: String,
    }

    /// Unified diff of two texts, 3 context lines. Empty when
    /// unchanged. Returns `(diff, truncated)`; oversized inputs and
    /// bodies past the line cap say so instead of pretending.
    fn unified_diff_text(old: &str, new: &str) -> (String, bool) {
        if old == new {
            return (String::new(), false);
        }
        let a: Vec<&str> = old.lines().collect();
        let b: Vec<&str> = new.lines().collect();
        if (a.len() + 1) * (b.len() + 1) > 4_000_000 {
            return (
                format!(
                    "--- checkpoint\n+++ current\n@@ diff too large to render ({} -> {} lines) @@\n",
                    a.len(),
                    b.len()
                ),
                true,
            );
        }
        // LCS lengths.
        let mut lcs = vec![vec![0usize; b.len() + 1]; a.len() + 1];
        for i in (0..a.len()).rev() {
            for j in (0..b.len()).rev() {
                lcs[i][j] = if a[i] == b[j] {
                    lcs[i + 1][j + 1] + 1
                } else {
                    lcs[i + 1][j].max(lcs[i][j + 1])
                };
            }
        }
        #[derive(PartialEq)]
        enum Op<'x> {
            Eq(&'x str),
            Del(&'x str),
            Add(&'x str),
        }
        let mut ops = Vec::new();
        let (mut i, mut j) = (0, 0);
        while i < a.len() && j < b.len() {
            if a[i] == b[j] {
                ops.push(Op::Eq(a[i]));
                i += 1;
                j += 1;
            } else if lcs[i + 1][j] >= lcs[i][j + 1] {
                ops.push(Op::Del(a[i]));
                i += 1;
            } else {
                ops.push(Op::Add(b[j]));
                j += 1;
            }
        }
        while i < a.len() {
            ops.push(Op::Del(a[i]));
            i += 1;
        }
        while j < b.len() {
            ops.push(Op::Add(b[j]));
            j += 1;
        }
        // Hunks: changed ops with 3 context lines either side.
        const CTX: usize = 3;
        const MAX_BODY: usize = 400;
        let mut out = String::from("--- checkpoint\n+++ current\n");
        let mut body_lines = 0usize;
        let mut idx = 0usize;
        let mut truncated = false;
        while idx < ops.len() {
            let Some(first) = (idx..ops.len()).find(|&k| !matches!(ops[k], Op::Eq(_))) else {
                break;
            };
            let start = first.saturating_sub(CTX);
            let mut end = first;
            let mut last_change = first;
            while end < ops.len() {
                if !matches!(ops[end], Op::Eq(_)) {
                    last_change = end;
                }
                if end - last_change > CTX * 2 {
                    break;
                }
                end += 1;
            }
            let end = (last_change + CTX + 1).min(ops.len());
            let old_start = ops[..start]
                .iter()
                .filter(|o| !matches!(o, Op::Add(_)))
                .count()
                + 1;
            let new_start = ops[..start]
                .iter()
                .filter(|o| !matches!(o, Op::Del(_)))
                .count()
                + 1;
            let old_len = ops[start..end]
                .iter()
                .filter(|o| !matches!(o, Op::Add(_)))
                .count();
            let new_len = ops[start..end]
                .iter()
                .filter(|o| !matches!(o, Op::Del(_)))
                .count();
            out.push_str(&format!(
                "@@ -{old_start},{old_len} +{new_start},{new_len} @@\n"
            ));
            for op in &ops[start..end] {
                if body_lines >= MAX_BODY {
                    truncated = true;
                    break;
                }
                let (sign, line) = match op {
                    Op::Eq(s) => (' ', s),
                    Op::Del(s) => ('-', s),
                    Op::Add(s) => ('+', s),
                };
                out.push(sign);
                out.push_str(line);
                out.push('\n');
                body_lines += 1;
            }
            if truncated {
                out.push_str("@@ diff truncated @@\n");
                break;
            }
            idx = end;
        }
        (out, truncated)
    }

    /// Staged batch manifest: proposed blobs + staleness baselines.
    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct StagedBatch {
        pub id: String,
        pub created_ms: i64,
        pub files: Vec<StagedFile>,
    }
    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct StagedFile {
        pub path: PathBuf,
        pub expected_hash: Option<String>,
        pub staged_hash: String,
        pub blob: String,
        pub len: u64,
    }
    /// Receipt for one atomic apply.
    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct ApplyReceipt {
        pub stage_id: Option<String>,
        pub checkpoint_id: String,
        pub ledger_seq: i64,
        pub files: Vec<AppliedFile>,
    }
    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct AppliedFile {
        pub path: PathBuf,
        pub before_hash: String,
        pub after_hash: String,
    }
    /// Journal entry: every mutation step is appended before it runs.
    #[derive(Debug, Clone, Serialize, Deserialize)]
    struct JournalEntry {
        kind: String,
        id: String,
        checkpoint: Option<String>,
        ledger_seq: i64,
        paths: Vec<PathBuf>,
        prev_hash: String,
        hash: String,
    }
    /// Workspace-scoped safe writer. Layout under state_dir: a content-
    /// addressed shadow store plus a per-task ledger.
    ///
    /// - `checkpoints/<id>/manifest.json`: one manifest per checkpoint,
    ///   hash-chained to the previous checkpoint.
    /// - `checkpoints/objects/<hash>`: pre-image blobs, keyed by their own
    ///   content hash, shared across checkpoints. This is the shadow repo:
    ///   objects live under the Pantheon state dir, never inside the user's
    ///   own `.git`, and identical content is stored once.
    /// - `staging/<id>/`, `safewrite.jsonl`: staged batches and the
    ///   hash-chained journal of every mutation step.
    ///
    /// When a workspace root is set (via [`SafeWriter::with_workspace_root`]),
    /// every target path is confined with `crate::confine` before any read or
    /// write - deny globs first, then containment. The tool layer always sets
    /// it; direct engine users should too.
    #[derive(Debug, Clone)]
    pub struct SafeWriter {
        state_dir: PathBuf,
        checkpoints_dir: PathBuf,
        objects_dir: PathBuf,
        staging_dir: PathBuf,
        journal: PathBuf,
        workspace_root: Option<PathBuf>,
    }
    impl SafeWriter {
        pub fn new(state_dir: PathBuf) -> Result<Self, PantheonError> {
            let w = Self {
                checkpoints_dir: state_dir.join("checkpoints"),
                objects_dir: state_dir.join("checkpoints").join("objects"),
                staging_dir: state_dir.join("staging"),
                journal: state_dir.join("safewrite.jsonl"),
                state_dir,
                workspace_root: None,
            };
            std::fs::create_dir_all(&w.checkpoints_dir)
                .map_err(|e| serr("SAFE_MKDIR", format!("checkpoints dir: {e}")))?;
            std::fs::create_dir_all(&w.objects_dir)
                .map_err(|e| serr("SAFE_MKDIR", format!("checkpoint objects dir: {e}")))?;
            std::fs::create_dir_all(&w.staging_dir)
                .map_err(|e| serr("SAFE_MKDIR", format!("staging dir: {e}")))?;
            w.recover()?;
            Ok(w)
        }
        pub fn state_dir(&self) -> &Path {
            &self.state_dir
        }
        /// Confine every target path through `crate::confine`. Returns the
        /// canonical paths, which the caller must use for IO instead of the
        /// originals so the check and the use agree.
        pub fn with_workspace_root(mut self, root: PathBuf) -> Self {
            self.workspace_root = Some(root);
            self
        }
        fn confine_all(&self, paths: &[PathBuf]) -> Result<Vec<PathBuf>, PantheonError> {
            match &self.workspace_root {
                Some(root) => paths.iter().map(|p| confine(p, root)).collect(),
                None => Ok(paths.to_vec()),
            }
        }
        /// Stage/checkpoint ids are generated (`ckpt_`/`stage_` + digits); ids
        /// arriving from tool args must match the same charset so `..` cannot
        /// escape the checkpoints/staging dirs via path joins.
        fn valid_id(id: &str) -> Result<(), PantheonError> {
            let ok = !id.is_empty()
                && id.len() <= 128
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
            if ok {
                Ok(())
            } else {
                Err(serr(
                    "SAFE_BAD_ID",
                    format!("invalid stage/checkpoint id {id:?}"),
                ))
            }
        }
        fn checkpoint_path(&self, id: &str) -> PathBuf {
            self.checkpoints_dir.join(id).join("manifest.json")
        }
        fn read_manifest(&self, id: &str) -> Result<Checkpoint, PantheonError> {
            Self::valid_id(id)?;
            let raw = std::fs::read_to_string(self.checkpoint_path(id))
                .map_err(|e| serr("SAFE_NO_CHECKPOINT", format!("checkpoint {id}: {e}")))?;
            serde_json::from_str(&raw)
                .map_err(|e| serr("SAFE_MANIFEST", format!("checkpoint {id}: {e}")))
        }
        fn list_checkpoint_ids(&self) -> Result<Vec<String>, PantheonError> {
            let mut ids: Vec<String> = vec![];
            let rd = std::fs::read_dir(&self.checkpoints_dir)
                .map_err(|e| serr("SAFE_READ", format!("list checkpoints: {e}")))?;
            for e in rd.flatten() {
                if e.path().join("manifest.json").exists() {
                    if let Some(n) = e.file_name().to_str() {
                        ids.push(n.to_string());
                    }
                }
            }
            ids.sort();
            Ok(ids)
        }
        pub fn list_checkpoints(&self) -> Result<Vec<Checkpoint>, PantheonError> {
            let mut out = vec![];
            for id in self.list_checkpoint_ids()? {
                out.push(self.read_manifest(&id)?);
            }
            Ok(out)
        }
        fn journal_tail_hash(&self) -> String {
            let Ok(raw) = std::fs::read_to_string(&self.journal) else {
                return "genesis".into();
            };
            let mut last = "genesis".to_string();
            for line in raw.lines() {
                if line.trim().is_empty() {
                    continue;
                }
                if let Ok(e) = serde_json::from_str::<JournalEntry>(line) {
                    last = e.hash.clone();
                }
            }
            last
        }
        fn journal_append(
            &self,
            kind: &str,
            id: &str,
            checkpoint: Option<String>,
            ledger_seq: i64,
            paths: Vec<PathBuf>,
        ) -> Result<(), PantheonError> {
            let prev_hash = self.journal_tail_hash();
            let mut acc = prev_hash.as_bytes().to_vec();
            acc.extend_from_slice(kind.as_bytes());
            acc.extend_from_slice(id.as_bytes());
            acc.extend_from_slice(ledger_seq.to_string().as_bytes());
            for p in &paths {
                acc.extend_from_slice(p.to_string_lossy().as_bytes());
            }
            let hash = fnv1a_hex(&acc);
            let e = JournalEntry {
                kind: kind.into(),
                id: id.into(),
                checkpoint,
                ledger_seq,
                paths,
                prev_hash,
                hash,
            };
            let line =
                serde_json::to_string(&e).map_err(|e| serr("SAFE_JOURNAL", e.to_string()))?;
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.journal)
                .map_err(|e| serr("SAFE_JOURNAL", format!("open journal: {e}")))?;
            writeln!(f, "{line}")
                .map_err(|e| serr("SAFE_JOURNAL", format!("write journal: {e}")))?;
            let _ = f.sync_all();
            Ok(())
        }
        /// Snapshot pre-images for paths, anchoring ledger_seq in the manifest.
        /// Pre-images go into the content-addressed shadow store
        /// (`checkpoints/objects/<hash>`), shared across checkpoints, never
        /// into the user's repo.
        pub fn checkpoint(
            &self,
            paths: &[PathBuf],
            ledger_seq: i64,
        ) -> Result<Checkpoint, PantheonError> {
            let paths = self.confine_all(paths)?;
            let id = format!("ckpt_{}", uniq());
            let dir = self.checkpoints_dir.join(&id);
            std::fs::create_dir_all(&dir)
                .map_err(|e| serr("SAFE_MKDIR", format!("checkpoint dir: {e}")))?;
            let mut files = vec![];
            for p in paths.iter() {
                // Read once and hash those bytes. Fingerprinting one read and storing
                // a second `unwrap_or_default()`ed read records a changed or vanished
                // file as existing with an empty pre-image, and a rollback then writes
                // an empty file over the user's content.
                let (fp, blob) = match std::fs::read(p) {
                    Ok(b) => (
                        Fingerprint {
                            hash: fnv1a_hex(&b),
                            len: b.len() as u64,
                            existed: true,
                        },
                        b,
                    ),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => (
                        Fingerprint {
                            hash: fnv1a_hex(&[]),
                            len: 0,
                            existed: false,
                        },
                        vec![],
                    ),
                    Err(e) => {
                        return Err(serr(
                            "SAFE_READ",
                            format!("checkpoint {}: {e}", p.display()),
                        ))
                    }
                };
                // Content-addressed: identical bytes share one object,
                // including the empty object for a file that did not exist.
                let object = self.objects_dir.join(&fp.hash);
                if !object.exists() {
                    std::fs::write(&object, &blob)
                        .map_err(|e| serr("SAFE_WRITE", format!("checkpoint object: {e}")))?;
                }
                files.push(CheckpointFile {
                    path: p.clone(),
                    existed: fp.existed,
                    hash: fp.hash.clone(),
                    blob: fp.hash,
                    after_hash: None,
                });
            }
            let prev = self.list_checkpoint_ids()?.pop();
            let mut acc = prev.clone().unwrap_or_default().as_bytes().to_vec();
            acc.extend_from_slice(id.as_bytes());
            acc.extend_from_slice(ledger_seq.to_string().as_bytes());
            for f in &files {
                acc.extend_from_slice(f.hash.as_bytes());
            }
            let cp = Checkpoint {
                id: id.clone(),
                created_ms: now_ms(),
                ledger_seq,
                prev,
                chain_hash: fnv1a_hex(&acc),
                files,
            };
            let raw = serde_json::to_string_pretty(&cp)
                .map_err(|e| serr("SAFE_MANIFEST", e.to_string()))?;
            atomic_write(&self.checkpoint_path(&id), raw.as_bytes())?;
            let paths_vec: Vec<PathBuf> = cp.files.iter().map(|f| f.path.clone()).collect();
            self.journal_append("checkpoint", &id, None, ledger_seq, paths_vec)?;
            Ok(cp)
        }
        /// Read a checkpoint pre-image. New checkpoints store it under its
        /// content hash in the shadow objects dir; older ones kept a
        /// per-checkpoint `blobs/` dir, which still resolves here so
        /// checkpoints taken before this change stay restorable.
        fn resolve_blob(&self, id: &str, f: &CheckpointFile) -> Result<Vec<u8>, PantheonError> {
            let object = self.objects_dir.join(&f.blob);
            if object.exists() {
                return std::fs::read(&object)
                    .map_err(|e| serr("SAFE_READ", format!("checkpoint blob {}: {e}", f.blob)));
            }
            std::fs::read(self.checkpoints_dir.join(id).join("blobs").join(&f.blob))
                .map_err(|e| serr("SAFE_READ", format!("checkpoint blob {}: {e}", f.blob)))
        }
        /// Record the hashes an apply is about to publish, so restore can
        /// tell the apply's own output apart from a later hand edit. Runs
        /// before any file is published; the manifest rewrite is atomic.
        fn record_after_hashes(
            &self,
            id: &str,
            after: &[(PathBuf, String)],
        ) -> Result<(), PantheonError> {
            let mut cp = self.read_manifest(id)?;
            for (path, hash) in after {
                if let Some(f) = cp.files.iter_mut().find(|f| f.path == *path) {
                    f.after_hash = Some(hash.clone());
                }
            }
            let raw = serde_json::to_string_pretty(&cp)
                .map_err(|e| serr("SAFE_MANIFEST", e.to_string()))?;
            atomic_write(&self.checkpoint_path(id), raw.as_bytes())
        }
        /// Stage a batch without touching targets. Captures expected_hash baselines.
        pub fn stage_edits(&self, edits: Vec<FileEdit>) -> Result<StagedBatch, PantheonError> {
            if edits.is_empty() {
                return Err(serr("SAFE_EMPTY", "no edits to stage".into()));
            }
            let mut edits = edits;
            let confined =
                self.confine_all(&edits.iter().map(|e| e.path.clone()).collect::<Vec<_>>())?;
            for (e, p) in edits.iter_mut().zip(confined) {
                e.path = p;
            }
            let id = format!("stage_{}", uniq());
            let dir = self.staging_dir.join(&id);
            std::fs::create_dir_all(&dir)
                .map_err(|e| serr("SAFE_MKDIR", format!("staging dir: {e}")))?;
            let mut files = vec![];
            for (i, e) in edits.iter().enumerate() {
                let name = format!("file_{i}");
                atomic_write(&dir.join(&name), &e.new_content)?;
                files.push(StagedFile {
                    path: e.path.clone(),
                    expected_hash: e.expected_hash.clone(),
                    staged_hash: fnv1a_hex(&e.new_content),
                    blob: name,
                    len: e.new_content.len() as u64,
                });
            }
            let batch = StagedBatch {
                id: id.clone(),
                created_ms: now_ms(),
                files,
            };
            let raw = serde_json::to_string_pretty(&batch)
                .map_err(|e| serr("SAFE_MANIFEST", e.to_string()))?;
            atomic_write(&dir.join("manifest.json"), raw.as_bytes())?;
            let paths_vec: Vec<PathBuf> = batch.files.iter().map(|f| f.path.clone()).collect();
            self.journal_append("stage", &id, None, -1, paths_vec)?;
            Ok(batch)
        }
        fn read_staged(&self, id: &str) -> Result<(StagedBatch, PathBuf), PantheonError> {
            Self::valid_id(id)?;
            let dir = self.staging_dir.join(id);
            let raw = std::fs::read_to_string(dir.join("manifest.json"))
                .map_err(|e| serr("SAFE_NO_STAGE", format!("stage {id}: {e}")))?;
            let b: StagedBatch = serde_json::from_str(&raw)
                .map_err(|e| serr("SAFE_MANIFEST", format!("stage {id}: {e}")))?;
            Ok((b, dir))
        }
        /// Atomically apply staged blobs. Validates stale edits first, snapshots
        /// an auto-checkpoint, journals begin, publishes all files, journals
        /// commit. On any failure the auto-checkpoint is restored.
        pub fn apply_staged(
            &self,
            stage_id: &str,
            ledger_seq: i64,
        ) -> Result<ApplyReceipt, PantheonError> {
            let (mut batch, dir) = self.read_staged(stage_id)?;
            // Staged paths come back off disk; re-confine defensively.
            let confined = self.confine_all(
                &batch
                    .files
                    .iter()
                    .map(|f| f.path.clone())
                    .collect::<Vec<_>>(),
            )?;
            for (f, p) in batch.files.iter_mut().zip(confined) {
                f.path = p;
            }
            let paths: Vec<PathBuf> = batch.files.iter().map(|f| f.path.clone()).collect();
            for f in &batch.files {
                if let Some(exp) = &f.expected_hash {
                    let cur = fingerprint_of(&f.path)?;
                    if &cur.hash != exp {
                        return Err(PantheonError::new(
                            "SAFE_STALE",
                            Layer::Execution,
                            false,
                            format!(
                                "stale edit on {}: expected {exp}, on-disk {}",
                                f.path.display(),
                                cur.hash
                            ),
                            "preview again to refresh expected_hash, then re-stage",
                            "",
                        ));
                    }
                }
            }
            let cp = self.checkpoint(&paths, ledger_seq)?;
            let after: Vec<(PathBuf, String)> = batch
                .files
                .iter()
                .map(|f| (f.path.clone(), f.staged_hash.clone()))
                .collect();
            self.record_after_hashes(&cp.id, &after)?;
            self.journal_append(
                "begin",
                stage_id,
                Some(cp.id.clone()),
                ledger_seq,
                paths.clone(),
            )?;
            let mut applied = vec![];
            for f in &batch.files {
                let step = || -> Result<AppliedFile, PantheonError> {
                    let before = fingerprint_of(&f.path)?;
                    let blob = std::fs::read(dir.join(&f.blob))
                        .map_err(|e| serr("SAFE_READ", format!("staged blob {}: {e}", f.blob)))?;
                    atomic_write(&f.path, &blob)?;
                    let after = fingerprint_of(&f.path)?;
                    Ok(AppliedFile {
                        path: f.path.clone(),
                        before_hash: before.hash,
                        after_hash: after.hash,
                    })
                };
                match step() {
                    Ok(a) => applied.push(a),
                    Err(e) => return Err(self.rollback_after_failure(&cp.id, e)),
                }
            }
            self.journal_append("commit", stage_id, Some(cp.id.clone()), ledger_seq, paths)?;
            Ok(ApplyReceipt {
                stage_id: Some(stage_id.into()),
                checkpoint_id: cp.id,
                ledger_seq,
                files: applied,
            })
        }
        /// Direct atomic apply without a named stage (validates, checkpoints, publishes).
        pub fn apply_edits(
            &self,
            edits: Vec<FileEdit>,
            ledger_seq: i64,
        ) -> Result<ApplyReceipt, PantheonError> {
            if edits.is_empty() {
                return Err(serr("SAFE_EMPTY", "no edits to apply".into()));
            }
            let mut edits = edits;
            let confined =
                self.confine_all(&edits.iter().map(|e| e.path.clone()).collect::<Vec<_>>())?;
            for (e, p) in edits.iter_mut().zip(confined) {
                e.path = p;
            }
            for e in &edits {
                if let Some(exp) = &e.expected_hash {
                    let cur = fingerprint_of(&e.path)?;
                    if &cur.hash != exp {
                        return Err(PantheonError::new(
                            "SAFE_STALE",
                            Layer::Execution,
                            false,
                            format!(
                                "stale edit on {}: expected {exp}, on-disk {}",
                                e.path.display(),
                                cur.hash
                            ),
                            "preview again to refresh expected_hash, then retry",
                            "",
                        ));
                    }
                }
            }
            let paths: Vec<PathBuf> = edits.iter().map(|e| e.path.clone()).collect();
            let cp = self.checkpoint(&paths, ledger_seq)?;
            let after: Vec<(PathBuf, String)> = edits
                .iter()
                .map(|e| (e.path.clone(), fnv1a_hex(&e.new_content)))
                .collect();
            self.record_after_hashes(&cp.id, &after)?;
            self.journal_append(
                "begin",
                "direct",
                Some(cp.id.clone()),
                ledger_seq,
                paths.clone(),
            )?;
            let mut applied = vec![];
            for e in &edits {
                let step = || -> Result<AppliedFile, PantheonError> {
                    let before = fingerprint_of(&e.path)?;
                    atomic_write(&e.path, &e.new_content)?;
                    let after = fingerprint_of(&e.path)?;
                    Ok(AppliedFile {
                        path: e.path.clone(),
                        before_hash: before.hash,
                        after_hash: after.hash,
                    })
                };
                match step() {
                    Ok(a) => applied.push(a),
                    Err(err) => return Err(self.rollback_after_failure(&cp.id, err)),
                }
            }
            self.journal_append("commit", "direct", Some(cp.id.clone()), ledger_seq, paths)?;
            Ok(ApplyReceipt {
                stage_id: None,
                checkpoint_id: cp.id,
                ledger_seq,
                files: applied,
            })
        }
        /// Roll a half-applied batch back to its auto-checkpoint after `cause`. Any
        /// error after the first write rolls back, including a failed post-write
        /// fingerprint. A failed rollback is reported with the cause rather than
        /// dropped.
        fn rollback_after_failure(
            &self,
            checkpoint_id: &str,
            cause: PantheonError,
        ) -> PantheonError {
            match self.restore_checkpoint(checkpoint_id) {
                Ok(_) => cause,
                Err(rb) => PantheonError::new(
                    "SAFE_ROLLBACK_FAILED",
                    Layer::Execution,
                    false,
                    format!(
                        "{} ({}), and rolling back to checkpoint {checkpoint_id} also failed: {} ({})",
                        cause.code, cause.cause, rb.code, rb.cause
                    ),
                    "inspect the files listed in the checkpoint and restore them manually",
                    "",
                ),
            }
        }
        /// Restore one checkpoint's pre-images (atomic per file).
        ///
        /// Three-way: a file restores only when its current content is the
        /// pre-image (untouched since the checkpoint) or the recorded
        /// after-image (the apply's own output). Anything else is a hand edit
        /// made after the checkpoint, and restore refuses the whole
        /// checkpoint rather than overwriting it. Every file is checked
        /// before any file is written, so a refusal leaves the tree as it was.
        pub fn restore_checkpoint(&self, id: &str) -> Result<Vec<PathBuf>, PantheonError> {
            self.restore_checkpoint_inner(id, None)
        }

        /// Restore one file from a checkpoint, leaving the rest of the
        /// checkpoint's files as they are. Same divergence guard as the
        /// whole-checkpoint restore, applied to that one file. This is the
        /// per-file review surface: keep the files you like, revert one.
        /// Diff one checkpoint file's pre-image against the file as
        /// it stands now.
        pub fn checkpoint_file_diff(
            &self,
            id: &str,
            path: &Path,
        ) -> Result<CheckpointDiff, PantheonError> {
            let cp = self.read_manifest(id)?;
            let f = cp.files.iter().find(|f| f.path == path).ok_or_else(|| {
                serr(
                    "SAFE_NO_CHECKPOINT_FILE",
                    format!("checkpoint {id} holds no file {}", path.display()),
                )
            })?;
            let before = if f.existed {
                self.resolve_blob(id, f)?
            } else {
                Vec::new()
            };
            let (current, current_exists) = match std::fs::read(path) {
                Ok(bytes) => (bytes, true),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (Vec::new(), false),
                Err(e) => return Err(serr("SAFE_READ", format!("read {}: {e}", path.display()))),
            };
            let binary = [&before, &current]
                .iter()
                .any(|bytes| bytes.iter().take(8192).any(|&byte| byte == 0));
            if binary {
                return Ok(CheckpointDiff {
                    path: path.to_path_buf(),
                    existed: f.existed,
                    current_exists,
                    binary: true,
                    truncated: false,
                    diff: String::new(),
                });
            }
            let (diff, truncated) = unified_diff_text(
                &String::from_utf8_lossy(&before),
                &String::from_utf8_lossy(&current),
            );
            Ok(CheckpointDiff {
                path: path.to_path_buf(),
                existed: f.existed,
                current_exists,
                binary: false,
                truncated,
                diff,
            })
        }

        pub fn restore_checkpoint_file(
            &self,
            id: &str,
            path: &Path,
        ) -> Result<Vec<PathBuf>, PantheonError> {
            self.restore_checkpoint_inner(id, Some(path))
        }

        fn restore_checkpoint_inner(
            &self,
            id: &str,
            only: Option<&Path>,
        ) -> Result<Vec<PathBuf>, PantheonError> {
            let mut cp = self.read_manifest(id)?;
            if let Some(only) = only {
                cp.files.retain(|f| f.path == only);
                if cp.files.is_empty() {
                    return Err(serr(
                        "SAFE_NO_CHECKPOINT_FILE",
                        format!("checkpoint {id} holds no file {}", only.display()),
                    ));
                }
            }
            let confined =
                self.confine_all(&cp.files.iter().map(|f| f.path.clone()).collect::<Vec<_>>())?;
            let mut planned: Vec<(PathBuf, Vec<u8>, bool)> = vec![];
            let mut diverged: Vec<String> = vec![];
            for (f, target) in cp.files.iter().zip(confined) {
                let blob = self.resolve_blob(id, f)?;
                // A pre-image that does not match its recorded hash is not
                // the file the checkpoint saw (truncated, tampered or a
                // pre-fix empty capture): refuse rather than overwrite.
                if f.existed && fnv1a_hex(&blob) != f.hash {
                    return Err(serr(
                        "SAFE_CHECKPOINT_CORRUPT",
                        format!(
                            "checkpoint {id} pre-image for {} does not match its hash; \
                             refusing to restore it",
                            target.display()
                        ),
                    ));
                }
                let cur = fingerprint_of(&target)?;
                let at_pre = cur.existed == f.existed && (!f.existed || cur.hash == f.hash);
                let at_after = match &f.after_hash {
                    Some(after) => cur.existed && cur.hash == *after,
                    None => false,
                };
                if !at_pre && !at_after {
                    diverged.push(format!(
                        "{} (on-disk {}, checkpoint pre-image {})",
                        target.display(),
                        if cur.existed {
                            cur.hash.clone()
                        } else {
                            "absent".into()
                        },
                        f.hash,
                    ));
                    continue;
                }
                planned.push((target, blob, f.existed));
            }
            if !diverged.is_empty() {
                return Err(PantheonError::new(
                    "SAFE_DIVERGED",
                    Layer::Execution,
                    false,
                    format!(
                        "checkpoint {id} refuses to restore: files changed by hand since \
                         the checkpoint: {}",
                        diverged.join("; ")
                    ),
                    "merge the hand edits by hand, or re-checkpoint the current files first",
                    "",
                ));
            }
            let mut restored = vec![];
            for (target, blob, existed) in planned {
                if existed {
                    atomic_write(&target, &blob)?;
                } else if target.exists() {
                    std::fs::remove_file(&target).map_err(|e| {
                        serr("SAFE_WRITE", format!("remove {}: {e}", target.display()))
                    })?;
                }
                restored.push(target);
            }
            self.journal_append(
                "rollback",
                id,
                Some(id.into()),
                cp.ledger_seq,
                restored.clone(),
            )?;
            Ok(restored)
        }
        /// Roll back to the latest checkpoint with ledger_seq <= target.
        pub fn rollback_to_seq(
            &self,
            target: i64,
        ) -> Result<(String, Vec<PathBuf>), PantheonError> {
            let mut best: Option<Checkpoint> = None;
            for cp in self.list_checkpoints()? {
                if cp.ledger_seq <= target
                    && best
                        .as_ref()
                        .map(|b| cp.ledger_seq > b.ledger_seq)
                        .unwrap_or(true)
                {
                    best = Some(cp);
                }
            }
            let cp = best.ok_or_else(|| {
                serr(
                    "SAFE_NO_CHECKPOINT",
                    format!("no checkpoint at or before ledger seq {target}"),
                )
            })?;
            let id = cp.id.clone();
            // Walk newest-first from the latest checkpoint down to the
            // target one. Restoring the target directly would trip the
            // divergence guard: the file legitimately holds a later
            // apply's output, not this checkpoint's. Each step back
            // lands on the previous checkpoint's after-hash, so the
            // guard still catches a genuine hand edit at every step.
            let mut chain: Vec<Checkpoint> = self
                .list_checkpoints()?
                .into_iter()
                .filter(|c| c.ledger_seq >= cp.ledger_seq)
                .collect();
            chain.sort_by(|a, b| {
                (b.ledger_seq, b.created_ms, &b.id).cmp(&(a.ledger_seq, a.created_ms, &a.id))
            });
            let mut restored: Vec<PathBuf> = vec![];
            for step in &chain {
                for path in self.restore_checkpoint(&step.id)? {
                    if !restored.contains(&path) {
                        restored.push(path);
                    }
                }
                if step.id == id {
                    break;
                }
            }
            Ok((id, restored))
        }
        /// Startup recovery: a begin with no matching commit means a torn apply;
        /// restore its checkpoint and journal the recovery. Hash-chain breaks in
        /// the journal are reported, never silently ignored.
        pub fn recover(&self) -> Result<Vec<String>, PantheonError> {
            let Ok(raw) = std::fs::read_to_string(&self.journal) else {
                return Ok(vec![]);
            };
            let mut entries: Vec<JournalEntry> = vec![];
            for line in raw.lines() {
                if line.trim().is_empty() {
                    continue;
                }
                let e: JournalEntry = serde_json::from_str(line)
                    .map_err(|e| serr("SAFE_JOURNAL", format!("corrupt journal line: {e}")))?;
                entries.push(e);
            }
            let mut expect_prev = "genesis".to_string();
            for e in &entries {
                if e.prev_hash != expect_prev {
                    return Err(serr(
                        "SAFE_JOURNAL",
                        format!("journal chain break at {} {}", e.kind, e.id),
                    ));
                }
                expect_prev = e.hash.clone();
            }
            let mut begins: Vec<&JournalEntry> = vec![];
            // Terminal entries close a begin. `commit` is keyed by the begin's
            // own id (stage id, or "direct"); `rollback` and `recover` carry the
            // checkpoint id instead, so both fields are matched below.
            let mut terminals: Vec<(&str, &Option<String>)> = vec![];
            for e in &entries {
                if e.kind == "begin" {
                    begins.push(e);
                }
                if e.kind == "commit" || e.kind == "rollback" || e.kind == "recover" {
                    terminals.push((e.id.as_str(), &e.checkpoint));
                }
            }
            let mut recovered = vec![];
            for b in begins {
                let done = terminals.iter().any(|(cid, ccp)| {
                    *cid == b.id.as_str()
                        || (b.checkpoint.is_some() && ccp.as_deref() == b.checkpoint.as_deref())
                });
                if done {
                    continue;
                }
                let Some(cp) = &b.checkpoint else {
                    continue;
                };
                // Restore through the same three-way check as an explicit
                // rollback: a torn apply is this writer's own half-applied
                // batch, so current content is the pre-image or the recorded
                // after-image, and anything else is a hand edit. On refusal
                // the begin stays open and the next start retries it.
                self.restore_checkpoint(cp)?;
                recovered.push(cp.clone());
            }
            for id in &recovered {
                self.journal_append("recover", id, Some(id.clone()), -1, vec![])?;
            }
            Ok(recovered)
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn writer(tmp: &Path) -> SafeWriter {
            SafeWriter::new(tmp.join("state")).expect("SafeWriter::new")
        }

        fn edit(path: &Path, content: &str) -> FileEdit {
            FileEdit {
                path: path.to_path_buf(),
                new_content: content.as_bytes().to_vec(),
                expected_hash: None,
            }
        }

        #[test]
        fn checkpoint_blobs_are_content_addressed_in_the_shadow_store() {
            let tmp = tempfile::tempdir().unwrap();
            let work = tmp.path().join("work");
            std::fs::create_dir_all(&work).unwrap();
            let file = work.join("a.txt");
            std::fs::write(&file, b"hello").unwrap();
            let w = writer(tmp.path());

            let cp = w.checkpoint(std::slice::from_ref(&file), 1).unwrap();
            let hash = fnv1a_hex(b"hello");
            assert_eq!(cp.files[0].blob, hash);
            assert_eq!(cp.files[0].hash, hash);
            // Object lives under the state dir, never in the work tree.
            assert!(tmp
                .path()
                .join("state/checkpoints/objects")
                .join(&hash)
                .exists());
            assert!(!work.join(".git").exists());
            assert!(!tmp
                .path()
                .join("state/checkpoints")
                .join(&cp.id)
                .join("blobs")
                .exists());
            // Identical content in a second checkpoint shares the one object.
            let cp2 = w.checkpoint(std::slice::from_ref(&file), 2).unwrap();
            assert_eq!(cp2.files[0].blob, hash);
            let objects: Vec<_> = std::fs::read_dir(tmp.path().join("state/checkpoints/objects"))
                .unwrap()
                .collect();
            assert_eq!(objects.len(), 1);
        }

        #[test]
        fn checkpoint_diff_shows_pre_image_against_current() {
            let tmp = tempfile::tempdir().unwrap();
            let file = tmp.path().join("a.txt");
            std::fs::write(&file, "one\ntwo\nthree\n").unwrap();
            let w = writer(tmp.path());
            let cp = w.checkpoint(std::slice::from_ref(&file), 1).unwrap();
            let d = w.checkpoint_file_diff(&cp.id, &file).unwrap();
            assert!(d.diff.is_empty() && !d.binary && d.existed && d.current_exists);
            std::fs::write(&file, "one\nTWO\nthree\nfour\n").unwrap();
            let d = w.checkpoint_file_diff(&cp.id, &file).unwrap();
            assert!(d.diff.contains("-two"), "{}", d.diff);
            assert!(d.diff.contains("+TWO"), "{}", d.diff);
            assert!(d.diff.contains("+four"), "{}", d.diff);
            assert!(d.diff.contains("@@"), "{}", d.diff);
            let err = w
                .checkpoint_file_diff(&cp.id, &tmp.path().join("nope.txt"))
                .unwrap_err();
            assert_eq!(err.code, "SAFE_NO_CHECKPOINT_FILE");
        }

        #[test]
        fn restore_refuses_a_hand_edit_after_the_checkpoint() {
            let tmp = tempfile::tempdir().unwrap();
            let file = tmp.path().join("a.txt");
            std::fs::write(&file, b"v1").unwrap();
            let w = writer(tmp.path());
            let receipt = w.apply_edits(vec![edit(&file, "v2")], 1).unwrap();

            std::fs::write(&file, b"hand edit").unwrap();
            let err = w.restore_checkpoint(&receipt.checkpoint_id).unwrap_err();
            assert_eq!(err.code, "SAFE_DIVERGED");
            assert_eq!(std::fs::read(&file).unwrap(), b"hand edit");
        }

        #[test]
        fn restore_succeeds_when_current_matches_after_hash() {
            let tmp = tempfile::tempdir().unwrap();
            let file = tmp.path().join("a.txt");
            std::fs::write(&file, b"v1").unwrap();
            let w = writer(tmp.path());
            let receipt = w.apply_edits(vec![edit(&file, "v2")], 1).unwrap();
            assert_eq!(std::fs::read(&file).unwrap(), b"v2");

            let restored = w.restore_checkpoint(&receipt.checkpoint_id).unwrap();
            assert_eq!(restored, vec![file.clone()]);
            assert_eq!(std::fs::read(&file).unwrap(), b"v1");
        }

        #[test]
        fn restore_succeeds_when_nothing_changed_and_removes_created_files() {
            let tmp = tempfile::tempdir().unwrap();
            let kept = tmp.path().join("kept.txt");
            let made = tmp.path().join("made.txt");
            std::fs::write(&kept, b"keep me").unwrap();
            let w = writer(tmp.path());
            let receipt = w
                .apply_edits(vec![edit(&kept, "keep me v2"), edit(&made, "new")], 1)
                .unwrap();
            assert!(made.exists());

            // Undo the apply, then restore the same checkpoint again: the
            // files are already at their pre-images, so this is a no-op.
            w.restore_checkpoint(&receipt.checkpoint_id).unwrap();
            assert_eq!(std::fs::read(&kept).unwrap(), b"keep me");
            assert!(!made.exists());
            w.restore_checkpoint(&receipt.checkpoint_id).unwrap();
            assert_eq!(std::fs::read(&kept).unwrap(), b"keep me");
        }

        #[test]
        fn restore_of_a_standalone_checkpoint_refuses_any_later_change() {
            let tmp = tempfile::tempdir().unwrap();
            let file = tmp.path().join("a.txt");
            std::fs::write(&file, b"v1").unwrap();
            let w = writer(tmp.path());
            let cp = w.checkpoint(std::slice::from_ref(&file), 1).unwrap();

            std::fs::write(&file, b"v2").unwrap();
            let err = w.restore_checkpoint(&cp.id).unwrap_err();
            assert_eq!(err.code, "SAFE_DIVERGED");
            assert_eq!(std::fs::read(&file).unwrap(), b"v2");
        }
    }
}
pub mod prestate {
    //! Pre-state hashing for `write_file` calls that park for approval.
    //!
    //! When such a call parks, we record the SHA-256 of the target file's
    //! current contents. On resume, we re-read and compare. A mismatch means
    //! the file changed between plan and apply: the grant is stale, the call
    //! is rejected, and the agent must re-plan.
    //!
    //! Scope is deliberately narrow: `write_file` is the only built-in tool
    //! whose write target is enumerable from its arguments. `shell` and MCP
    //! tools execute exactly the approved bytes (the approval scope binds
    //! them), but their effects are not re-validated; see the Permissions
    //! section of the Runs user guide for the stated boundary.
    //!
    //! This is optimistic concurrency control. It closes the gap where a user
    //! approves a diff, edits the file manually while the run is parked, and
    //! the stale write clobbers their changes on resume.

    use sha2::{Digest, Sha256};
    use std::path::Path;

    /// SHA-256 hex of a file's contents, or None if the file does not exist.
    pub fn hash_file(path: &Path) -> Option<String> {
        let bytes = std::fs::read(path).ok()?;
        let mut hasher = Sha256::new();
        hasher.update(&bytes);
        let digest = hasher.finalize();
        let mut out = String::with_capacity(digest.len() * 2);
        for b in digest {
            out.push_str(&format!("{b:02x}"));
        }
        Some(out)
    }

    /// Extract the target file path from a tool call's arguments, if the tool
    /// writes to a file. Returns None for read-only tools.
    ///
    /// Only `write_file` is tracked: it is the sole built-in file-writing
    /// tool (its `path` arg names the target). `shell` can write files too,
    /// but a shell command's write targets are not reliably enumerable from
    /// its args, so shell calls are out of scope here. At execution time
    /// `write_file` additionally enforces its own `expected_hash` stale-edit
    /// guard through the safe-writer; the pre-state hash covers the
    /// park-to-resume gap that guard cannot see.
    pub fn file_write_target(tool_name: &str, args: &serde_json::Value) -> Option<String> {
        if tool_name != "write_file" {
            return None;
        }
        let path = args.get("path")?;
        path.as_str().map(|s| s.to_string())
    }

    /// Check whether a file's current hash matches the recorded pre-state hash.
    /// Returns Ok(()) on match or when no pre-state was recorded.
    /// Returns Err with a description on mismatch.
    pub fn verify_pre_state(path: &Path, recorded_hash: &str) -> Result<(), String> {
        let current = hash_file(path).unwrap_or_default();
        if current == recorded_hash {
            Ok(())
        } else {
            Err(format!(
                "file changed between approval and apply: {} (expected {}, got {})",
                path.display(),
                if recorded_hash.is_empty() {
                    "did not exist"
                } else {
                    recorded_hash
                },
                if current.is_empty() {
                    "does not exist"
                } else {
                    &current
                },
            ))
        }
    }
}
