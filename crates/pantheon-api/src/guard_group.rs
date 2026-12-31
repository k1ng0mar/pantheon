pub mod approval {
    //! plugin approval. one store for both kinds (tool plugins from
    //! pantheon-exec, hook plugins from pantheon-extensions). the only per-kind
    //! code is the manifest loader each one passes in.
    //!
    //! the posture, plainly: we do not sandbox plugins. secrets get scrubbed
    //! from the env, but otherwise a plugin runs as you. a crash or a timeout
    //! fails that one action safely, that is not isolation.
    //!
    //! so nothing third-party loads until the operator approves it. record is
    //! name + version + content hash + timestamp in
    //! `<scope_dir>/.approvals.json`, bound to the hash: change the code and the
    //! approval lapses, warning comes back.
    //!
    //! bundled plugins (`<scope_dir>/bundled/`) don't need approval.
    use crate::error::{Layer, PantheonError};
    use fs2::FileExt as _;
    use serde::{Deserialize, Serialize};
    use sha2::{Digest, Sha256};
    use std::collections::HashMap;
    use std::io::Read as _;
    use std::path::{Path, PathBuf};

    fn merr(code: &str, cause: String) -> PantheonError {
        PantheonError::new(
            code,
            Layer::Extension,
            false,
            cause,
            "check the plugin directory and its approvals",
            "",
        )
    }

    /// shown before approval. the operator is consenting to all of it, we can't
    /// actually contain the plugin.
    pub const PRIVILEGE_WARNING: &str = "\
    WARNING: '{name}' is third-party code, and Pantheon does not sandbox plugins.\n\
    \n\
    If you approve this plugin, it will run as a Direct plugin with your FULL user privileges.\n\
    Resource limits are not isolation. It can:\n\
    - read and write your files\n\
    - access the network\n\
    - execute commands as you\n\
    \n\
    Secrets (API keys, tokens) are scrubbed from the plugin's environment, but\n\
    everything else your user account can do, the plugin can do. A crashing or\n\
    timed-out plugin fails safely (its action is denied), but that is a\n\
    fail-safe, not isolation.\n\
    \n\
    Only approve plugins from sources you trust. Approving means you consent to\n\
    the plugin running with your full privileges.";

    const APPROVALS_FILE: &str = ".approvals.json";
    /// Domain-separate plugin directory approvals from every other hash use.
    /// Changing the execution trust model requires fresh informed consent.
    const PLUGIN_APPROVAL_DOMAIN: &[u8] = b"pantheon.plugin-approval.execution-v2\0";

    /// bound to the content hash, so editing the plugin means asking again.
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct ApprovalRecord {
        pub plugin: String,
        pub version: String,
        /// execution-v2 domain-separated sha256 over the plugin dir
        /// (relative paths + contents)
        pub dir_hash: String,
        /// unix millis when the operator approved
        pub approved_at_ms: u64,
    }

    #[derive(Debug, Clone)]
    pub struct PendingPlugin {
        pub name: String,
        pub version: String,
        pub dir: PathBuf,
    }

    /// sha256 over the plugin-approval execution-v2 domain separator followed
    /// by sorted relative paths + contents. The domain makes approvals issued
    /// under the legacy execution model lapse; [`bytes_hash`] is unchanged.
    ///
    /// each file is opened once. the open resolves any symlink and bytes
    /// come off that fd, never from a second path lookup - so retargeting
    /// a link between resolve and read can't slip bytes in.
    ///
    /// content only: relative path + length + bytes. identity (dev+ino)
    /// is deliberately NOT bound, so copying an approved plugin,
    /// restoring it from backup, or reinstalling identical bytes keeps
    /// the approval instead of lapsing it. what executes is
    /// the bytes; identical bytes are the approved code, wherever they
    /// sit. a retarget to different bytes still changes the digest.
    ///
    /// errors, so nothing binds: dangling links, unreadable targets, links to
    /// non-regular files, link loops.
    ///
    /// `.approvals.json` is not skipped. a planted one gets hashed like
    /// anything else, and the real store isn't in a plugin dir anyway.
    ///
    /// known gap: this closes the TOCTOU inside the hash, not between hash and
    /// exec. loaders use [`dir_hash_with_override`] to bind the bytes they
    /// actually execute.
    pub fn dir_hash(dir: &Path) -> Result<String, PantheonError> {
        dir_hash_inner(dir, None)
    }

    /// dir_hash, except one file's bytes + identity come from a handle the
    /// caller already has open.
    ///
    /// the loader opens the runner, reads it through that fd, passes both in.
    /// an in-place rewrite after the read doesn't help anyone - the digest is
    /// over bytes already in hand. if it matches the store, those exact bytes
    /// were approved.
    ///
    /// `override_rel` is relative to `dir`. no regular-file check here; the
    /// caller already fstat'd it.
    pub fn dir_hash_with_override(
        dir: &Path,
        override_rel: &Path,
        override_bytes: &[u8],
        override_md: &std::fs::Metadata,
    ) -> Result<String, PantheonError> {
        dir_hash_inner(dir, Some((override_rel, override_bytes, override_md)))
    }

    fn dir_hash_inner(
        dir: &Path,
        ovr: Option<(&Path, &[u8], &std::fs::Metadata)>,
    ) -> Result<String, PantheonError> {
        // This prefix is shared by dir_hash and dir_hash_with_override, so
        // normal and pinned-runner checks always inhabit the new domain.
        let mut h = Sha256::new();
        h.update(PLUGIN_APPROVAL_DOMAIN);
        let mut files: Vec<PathBuf> = Vec::new();
        collect_files(dir, &mut files)
            .map_err(|e| merr("APPROVAL_HASH", format!("walk {}: {e}", dir.display())))?;
        files.sort();
        for f in &files {
            let rel = f.strip_prefix(dir).unwrap_or(f);
            h.update(rel.to_string_lossy().as_bytes());
            h.update([0u8]);
            // pinned override, read through the caller's own fd, so this is
            // exactly what will execute
            if let Some((orel, obytes, omd)) = ovr {
                if rel == orel {
                    hash_file_bytes(&mut h, obytes, omd);
                    continue;
                }
            }
            // open once and bind what will actually execute
            let mut file = std::fs::File::open(f)
                .map_err(|e| merr("APPROVAL_HASH", format!("open {}: {e}", f.display())))?;
            let md = file
                .metadata()
                .map_err(|e| merr("APPROVAL_HASH", format!("fstat {}: {e}", f.display())))?;
            if !md.is_file() {
                return Err(merr(
                    "APPROVAL_HASH",
                    format!("not a regular file: {}", f.display()),
                ));
            }
            let mut bytes = Vec::new();
            file.read_to_end(&mut bytes)
                .map_err(|e| merr("APPROVAL_HASH", format!("read {}: {e}", f.display())))?;
            hash_file_bytes(&mut h, &bytes, &md);
        }
        Ok(hex_of(h.finalize()))
    }

    /// mix one file's content into the digest: length-prefixed bytes, so
    /// file boundaries cannot be forged by moving bytes between files.
    /// `_md` is the opened fd's metadata, kept in the signature so the
    /// pinned-override caller passes what it fstat'd; identity is not
    /// bound (see [`dir_hash`]).
    fn hash_file_bytes(h: &mut Sha256, bytes: &[u8], _md: &std::fs::Metadata) {
        h.update((bytes.len() as u64).to_le_bytes());
        h.update(bytes);
        h.update([1u8]);
    }

    fn collect_files(dir: &Path, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            let p = entry.path();
            let ft = entry.file_type()?;
            if ft.is_dir() {
                collect_files(&p, out)?;
            } else if ft.is_file() || ft.is_symlink() {
                out.push(p);
            }
        }
        Ok(())
    }

    fn hex_of(bytes: impl AsRef<[u8]>) -> String {
        bytes.as_ref().iter().map(|b| format!("{b:02x}")).collect()
    }

    /// sha256 of raw bytes, hex-encoded. used by non-directory approval
    /// subjects (MCP server binaries, endpoint URLs) to bind an approval to
    /// content the way [`dir_hash`] binds plugin dirs.
    pub fn bytes_hash(bytes: &[u8]) -> String {
        let mut h = Sha256::new();
        h.update(bytes);
        hex_of(h.finalize())
    }

    /// persistent approval records for one plugin scope dir
    /// (`<data_dir>/plugins`, `<data_dir>/extensions`, or
    /// `<project>/.pantheon/plugins`).
    #[derive(Debug, Default)]
    pub struct ApprovalStore {
        path: PathBuf,
        records: HashMap<String, ApprovalRecord>,
        /// true when the store file existed but didn't parse. the store reads
        /// as empty (fail-closed: nothing approved), but a save must never
        /// overwrite it - that would silently throw away every approval the
        /// corrupt file once held.
        corrupt: bool,
    }

    /// process-wide write lock for approval stores, the in-process half of the
    /// exclusion [`ApprovalStore::record`]/[`revoke`] hold. same shape as the
    /// dotenv writer lock: a process mutex + exclusive flock on a sidecar
    /// `<store>.lock`, so writers in *other* processes can't interleave a
    /// read-modify-write either. the sidecar is never renamed, so the flock
    /// pins a stable inode across atomic renames of the store itself.
    static APPROVAL_WRITE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// read one store file: the records, plus whether the file existed but
    /// failed to parse.
    fn load_records(path: &Path) -> (HashMap<String, ApprovalRecord>, bool) {
        match std::fs::read_to_string(path) {
            Ok(text) => match serde_json::from_str::<HashMap<String, ApprovalRecord>>(&text) {
                Ok(records) => (records, false),
                Err(_) => (HashMap::new(), true),
            },
            Err(_) => (HashMap::new(), false),
        }
    }

    /// held across one [`ApprovalStore::record`]/[`revoke`]: the process
    /// mutex (dropped first) and the sidecar flock file (dropped last,
    /// releasing the flock). a named type so the two halves can't be released
    /// independently by accident.
    struct ApprovalWriteGuard {
        _proc: std::sync::MutexGuard<'static, ()>,
        _file: std::fs::File,
    }

    /// acquire the write exclusion for one store file: process mutex, then an
    /// exclusive flock on the sidecar `<store>.lock` (the dotenv writer
    /// pattern). blocking: a writer waits its turn.
    fn lock_for_write(path: &Path) -> Result<ApprovalWriteGuard, PantheonError> {
        let proc = APPROVAL_WRITE_LOCK
            .lock()
            .map_err(|_| merr("APPROVAL_WRITE", "approval write lock poisoned".to_string()))?;
        let mut lock_path = path.as_os_str().to_owned();
        lock_path.push(".lock");
        let lock_path = PathBuf::from(lock_path);
        let mut opts = std::fs::OpenOptions::new();
        opts.read(true).write(true).create(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let file = match opts.open(&lock_path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if let Some(parent) = lock_path.parent() {
                    std::fs::create_dir_all(parent)
                        .map_err(|e| merr("APPROVAL_WRITE", format!("create lock dir: {e}")))?;
                }
                opts.open(&lock_path)
                    .map_err(|e| merr("APPROVAL_WRITE", format!("open lock file: {e}")))?
            }
            Err(e) => return Err(merr("APPROVAL_WRITE", format!("open lock file: {e}"))),
        };
        file.lock_exclusive()
            .map_err(|e| merr("APPROVAL_WRITE", format!("flock: {e}")))?;
        Ok(ApprovalWriteGuard {
            _proc: proc,
            _file: file,
        })
    }

    impl ApprovalStore {
        /// open (or create) the store for a plugin scope dir
        pub fn open(scope_dir: &Path) -> Self {
            // the store file's parent may not exist yet (e.g. a fresh
            // `<data_dir>/mcp` with only config-declared servers): create it
            // so a later `record` doesn't fail on a missing dir.
            let _ = std::fs::create_dir_all(scope_dir);
            let path = scope_dir.join(APPROVALS_FILE);
            let (records, corrupt) = load_records(&path);
            if corrupt {
                // loud, not silent: a corrupt store reads as empty
                // (fail-closed), so without this an operator sees every
                // plugin unapproved with no hint that the file they approved
                // into is damaged. the log line reaches the agent log when a
                // sink is set; stderr reaches every CLI caller even when it
                // isn't.
                let msg = format!(
                    "WARNING: corrupt approval store {}: approvals read as empty (fail-closed) and the file will not be overwritten; repair or remove it by hand",
                    path.display()
                );
                crate::logging::warn("approval", &msg);
                eprintln!("{msg}");
            }
            Self {
                path,
                records,
                corrupt,
            }
        }

        /// true when the store file existed but failed to parse. reads are
        /// fail-closed (nothing approved); saves are refused until the file is
        /// repaired or removed by hand, so a corrupt store is never silently
        /// overwritten with an empty one.
        pub fn is_corrupt(&self) -> bool {
            self.corrupt
        }

        /// true when a live approval exists for this exact name + version +
        /// content hash.
        pub fn is_approved(&self, name: &str, version: &str, dir_hash: &str) -> bool {
            self.records
                .get(name)
                .is_some_and(|r| r.version == version && r.dir_hash == dir_hash)
        }

        /// true when a live approval exists for this name + content hash,
        /// regardless of the recorded version string. the hash is the
        /// authoritative gate: a version is self-reported by the server and
        /// can lie (or bump without any content change), while the hash binds
        /// the approval to the exact content the operator consented to. the
        /// recorded version is DISPLAY-only (approval listings, dashboard
        /// responses) and must never gate execution. MCP's post-handshake gate
        /// uses this; plugin loading keeps the stricter name + version + hash
        /// check in [`Self::is_approved`].
        pub fn is_approved_for_hash(&self, name: &str, dir_hash: &str) -> bool {
            self.records
                .get(name)
                .is_some_and(|r| r.dir_hash == dir_hash)
        }

        /// the recorded approval for `name`, if any. lets a caller compare
        /// against a partially-known identity (e.g. an MCP server whose
        /// self-reported version is only known after the handshake) without
        /// opening the store file twice.
        pub fn get(&self, name: &str) -> Option<&ApprovalRecord> {
            self.records.get(name)
        }

        /// every approved name, sorted.
        pub fn names(&self) -> Vec<String> {
            let mut out: Vec<String> = self.records.keys().cloned().collect();
            out.sort();
            out
        }

        /// record an approval (insert or overwrite).
        ///
        /// holds the write exclusion and re-reads the file under it, so two
        /// processes approving different plugins at once can't lose each
        /// other's record - reading at open and writing at record would
        /// overwrite whatever the other wrote in between.
        pub fn record(&mut self, rec: ApprovalRecord) -> Result<(), PantheonError> {
            let _guard = lock_for_write(&self.path)?;
            self.refresh_under_lock()?;
            self.records.insert(rec.plugin.clone(), rec);
            self.save()
        }

        /// revoke an approval. true when one existed.
        ///
        /// same write exclusion and re-read as [`Self::record`].
        pub fn revoke(&mut self, name: &str) -> Result<bool, PantheonError> {
            let _guard = lock_for_write(&self.path)?;
            self.refresh_under_lock()?;
            let removed = self.records.remove(name).is_some();
            if removed {
                self.save()?;
            }
            Ok(removed)
        }

        /// re-read the store file under the write lock, failing closed on a
        /// corrupt file (never overwrite it with a partial view).
        fn refresh_under_lock(&mut self) -> Result<(), PantheonError> {
            let (records, corrupt) = load_records(&self.path);
            if corrupt {
                self.corrupt = true;
                return Err(merr(
                    "APPROVAL_CORRUPT",
                    format!(
                        "refusing to overwrite corrupt approval store {}; repair or remove it by hand first",
                        self.path.display()
                    ),
                ));
            }
            self.corrupt = false;
            self.records = records;
            Ok(())
        }

        fn save(&self) -> Result<(), PantheonError> {
            if self.corrupt {
                return Err(merr(
                    "APPROVAL_CORRUPT",
                    format!(
                        "refusing to overwrite corrupt approval store {}; repair or remove it by hand first",
                        self.path.display()
                    ),
                ));
            }
            let text = serde_json::to_string_pretty(&self.records)
                .map_err(|e| merr("APPROVAL_WRITE", format!("serialize: {e}")))?;
            // atomic: write tmp, fsync the tmp file, rename, so a crash never
            // leaves half JSON and the renamed file is durable. the dir fsync
            // is best-effort (not all filesystems support it).
            let tmp = unique_tmp_path(&self.path);
            write_tmp_private(&tmp, text.as_bytes())?;
            std::fs::rename(&tmp, &self.path)
                .map_err(|e| merr("APPROVAL_WRITE", format!("rename: {e}")))?;
            if let Some(parent) = self.path.parent() {
                if let Ok(dir) = std::fs::File::open(parent) {
                    let _ = dir.sync_all();
                }
            }
            Ok(())
        }
    }

    /// A unique sibling temp path for an atomic write: pid + process-wide
    /// sequence, so two writers never share one fixed `.tmp` name.
    fn unique_tmp_path(path: &Path) -> PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let mut name = path
            .file_name()
            .map(|n| n.to_os_string())
            .unwrap_or_default();
        name.push(format!(".{}.{}.tmp", std::process::id(), n));
        path.with_file_name(name)
    }

    /// Create `tmp` owner-only with create-new semantics and write + fsync
    /// `bytes`. The approval stores carry plugin hashes and invocation
    /// decisions, so the temp file must not be world-readable.
    fn write_tmp_private(tmp: &Path, bytes: &[u8]) -> Result<(), PantheonError> {
        use std::io::Write;
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts
            .open(tmp)
            .map_err(|e| merr("APPROVAL_WRITE", format!("write: {e}")))?;
        if let Err(e) = f.write_all(bytes).and_then(|_| f.sync_all()) {
            let _ = std::fs::remove_file(tmp);
            return Err(merr("APPROVAL_WRITE", format!("write: {e}")));
        }
        Ok(())
    }

    /// How far one approval answer reaches. All three are bound to the exact
    /// invocation the operator saw - tool and argument bytes - so none of them
    /// authorizes a different call.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum InvocationChoice {
        /// This call only: the ledger's `ApprovalGranted` scope.
        #[default]
        Once,
        /// This invocation for the rest of the session.
        Session,
        /// This invocation from now on, persisted under the data dir.
        Always,
    }

    impl InvocationChoice {
        /// canonical spelling, for the card, the CLI and the log line.
        pub fn as_str(self) -> &'static str {
            match self {
                Self::Once => "once",
                Self::Session => "session",
                Self::Always => "always",
            }
        }

        /// inverse of [`Self::as_str`]. an unknown word is `None`, never a
        /// silent fallback to a broader choice.
        pub fn parse(s: &str) -> Option<Self> {
            match s.trim().to_ascii_lowercase().as_str() {
                "once" => Some(Self::Once),
                "session" => Some(Self::Session),
                "always" => Some(Self::Always),
                _ => None,
            }
        }
    }

    const INVOCATIONS_FILE: &str = "invocation-approvals.json";

    /// How long an "always" answer lives before it asks again. Bytes are
    /// not meaning forever: a grant made in one season should not silently
    /// authorize the same command in another.
    pub const ALWAYS_TTL_MS: u64 = 90 * 24 * 60 * 60 * 1000;

    /// One invocation the operator approved for longer than one call: the
    /// tool name, the exact argument bytes, and the workspace it was
    /// approved in. Never a call id, and never a capability: a
    /// capability-wide grant would let an unrelated call ride it. The
    /// workspace binding is the point: `rm -rf build` approved
    /// in a scratch repo must re-ask in every other repo. Entries written
    /// before the binding existed read with an empty workspace and no
    /// timestamp, match nothing, and re-ask once.
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct InvocationApproval {
        pub tool: String,
        pub args: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        pub workspace: String,
        #[serde(default, skip_serializing_if = "is_zero_u64")]
        pub granted_at_ms: u64,
    }

    fn is_zero_u64(v: &u64) -> bool {
        *v == 0
    }

    fn now_ms() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0)
    }

    /// Canonical spelling of a workspace root for binding comparison, so
    /// a symlinked spelling of the same tree still matches.
    fn workspace_key(workspace: &Path) -> String {
        std::fs::canonicalize(workspace)
            .unwrap_or_else(|_| workspace.to_path_buf())
            .to_string_lossy()
            .into_owned()
    }

    /// The operator's "always" answers, persisted under the data dir.
    ///
    /// `once` lives in the ledger for one call and `session` in the session's
    /// memory; this is the durable half. A corrupt file reads as empty
    /// (fail-closed: nothing is approved) and is never overwritten, so the
    /// approvals it once held are not silently thrown away.
    #[derive(Debug, Default)]
    pub struct InvocationApprovals {
        path: PathBuf,
        keys: Vec<InvocationApproval>,
        corrupt: bool,
    }

    fn load_invocations(path: &Path) -> (Vec<InvocationApproval>, bool) {
        match std::fs::read_to_string(path) {
            Ok(text) => match serde_json::from_str::<Vec<InvocationApproval>>(&text) {
                Ok(keys) => (keys, false),
                Err(_) => (Vec::new(), true),
            },
            Err(_) => (Vec::new(), false),
        }
    }

    impl InvocationApprovals {
        pub fn path(data_dir: &Path) -> PathBuf {
            data_dir.join(INVOCATIONS_FILE)
        }

        pub fn load(data_dir: &Path) -> Self {
            let path = Self::path(data_dir);
            let (keys, corrupt) = load_invocations(&path);
            if corrupt {
                let msg = format!(
                    "WARNING: corrupt invocation approval store {}: approvals read as empty (fail-closed) and the file will not be overwritten; repair or remove it by hand",
                    path.display()
                );
                crate::logging::warn("approval", &msg);
                eprintln!("{msg}");
            }
            Self {
                path,
                keys,
                corrupt,
            }
        }

        /// true when this exact invocation is approved in `workspace`:
        /// same tool, same argument bytes, same workspace root, and the
        /// grant is younger than [`ALWAYS_TTL_MS`]. An unbound legacy
        /// entry (empty workspace, no timestamp) never matches.
        pub fn is_granted_in(&self, tool: &str, args: &str, workspace: &Path) -> bool {
            let key = workspace_key(workspace);
            let now = now_ms();
            self.keys.iter().any(|k| {
                k.tool == tool
                    && k.args == args
                    && !k.workspace.is_empty()
                    && k.workspace == key
                    && k.granted_at_ms > 0
                    && now.saturating_sub(k.granted_at_ms) < ALWAYS_TTL_MS
            })
        }

        pub fn keys(&self) -> &[InvocationApproval] {
            &self.keys
        }

        pub fn len(&self) -> usize {
            self.keys.len()
        }

        pub fn is_empty(&self) -> bool {
            self.keys.is_empty()
        }

        /// Remember an "always" answer bound to `workspace`. There is
        /// deliberately no cwd-defaulting form: binding to the deciding
        /// process's cwd is the rebinding bug. Same write exclusion and
        /// re-read as [`ApprovalStore::record`], so two processes
        /// approving at once cannot lose each other's entries. Re-granting
        /// the same invocation refreshes its timestamp (and replaces any
        /// unbound legacy entry for it, so the store converges).
        pub fn grant_in(
            &mut self,
            tool: &str,
            args: &str,
            workspace: &Path,
        ) -> Result<(), PantheonError> {
            let _guard = lock_for_write(&self.path)?;
            self.refresh_under_lock()?;
            let key = workspace_key(workspace);
            self.keys.retain(|k| {
                !(k.tool == tool
                    && k.args == args
                    && (k.workspace.is_empty() || k.workspace == key))
            });
            self.keys.push(InvocationApproval {
                tool: tool.to_string(),
                args: args.to_string(),
                workspace: key,
                granted_at_ms: now_ms(),
            });
            self.save()
        }

        /// Forget one invocation's "always" answer in one workspace
        /// (empty workspace = the legacy unbound entry). Revoking the
        /// entry the operator clicked must not silently revoke the same
        /// call's grants in other workspaces. True when one existed.
        pub fn revoke_in(
            &mut self,
            tool: &str,
            args: &str,
            workspace: &str,
        ) -> Result<bool, PantheonError> {
            let _guard = lock_for_write(&self.path)?;
            self.refresh_under_lock()?;
            let before = self.keys.len();
            self.keys
                .retain(|k| !(k.tool == tool && k.args == args && k.workspace == workspace));
            let removed = self.keys.len() != before;
            if removed {
                self.save()?;
            }
            Ok(removed)
        }

        fn refresh_under_lock(&mut self) -> Result<(), PantheonError> {
            let (keys, corrupt) = load_invocations(&self.path);
            if corrupt {
                self.corrupt = true;
                return Err(merr(
                    "APPROVAL_CORRUPT",
                    format!(
                        "refusing to overwrite corrupt invocation approval store {}; repair or remove it by hand first",
                        self.path.display()
                    ),
                ));
            }
            self.corrupt = false;
            self.keys = keys;
            Ok(())
        }

        fn save(&self) -> Result<(), PantheonError> {
            if self.corrupt {
                return Err(merr(
                    "APPROVAL_CORRUPT",
                    format!(
                        "refusing to overwrite corrupt invocation approval store {}; repair or remove it by hand first",
                        self.path.display()
                    ),
                ));
            }
            let text = serde_json::to_string_pretty(&self.keys)
                .map_err(|e| merr("APPROVAL_WRITE", format!("serialize: {e}")))?;
            let tmp = unique_tmp_path(&self.path);
            write_tmp_private(&tmp, text.as_bytes())?;
            std::fs::rename(&tmp, &self.path)
                .map_err(|e| merr("APPROVAL_WRITE", format!("rename: {e}")))?;
            if let Some(parent) = self.path.parent() {
                if let Ok(dir) = std::fs::File::open(parent) {
                    let _ = dir.sync_all();
                }
            }
            Ok(())
        }
    }

    /// true for plugins shipped with pantheon: `<scope_dir>/bundled/<name>`.
    /// only these skip approval; everything else is third-party.
    ///
    /// Both paths are canonicalized when they exist (and lexically folded
    /// otherwise), so a `..` segment or a symlink inside `bundled/` cannot
    /// make a third-party plugin look bundled.
    pub fn is_bundled(scope_dir: &Path, plugin_dir: &Path) -> bool {
        let scope = scope_dir
            .canonicalize()
            .unwrap_or_else(|_| normalize_lexical(scope_dir));
        let plugin = plugin_dir
            .canonicalize()
            .unwrap_or_else(|_| normalize_lexical(plugin_dir));
        plugin.starts_with(scope.join("bundled"))
    }

    fn normalize_lexical(path: &Path) -> PathBuf {
        let mut out = PathBuf::new();
        for component in path.components() {
            match component {
                std::path::Component::CurDir => {}
                std::path::Component::ParentDir => {
                    out.pop();
                }
                other => out.push(other.as_os_str()),
            }
        }
        out
    }

    /// convenience: is this plugin currently approved in `scope_dir`?
    pub fn is_approved(scope_dir: &Path, name: &str, version: &str, hash: &str) -> bool {
        ApprovalStore::open(scope_dir).is_approved(name, version, hash)
    }

    /// systemic gate state for a plugin scope: `None` when the store is usable
    /// (a missing store reads as empty, the normal first-run state), else a
    /// reason when the store file exists but can't be trusted - corrupt JSON
    /// or unreadable. callers use this to quarantine everything the store
    /// gates, instead of treating each plugin as merely unapproved (which
    /// would invite re-approval into a broken store that can never record it).
    pub fn store_gate_failure(scope_dir: &Path) -> Option<String> {
        let path = scope_dir.join(APPROVALS_FILE);
        match std::fs::read_to_string(&path) {
            Ok(text) => match serde_json::from_str::<HashMap<String, ApprovalRecord>>(&text) {
                Ok(_) => None,
                Err(e) => Some(format!(
                    "approval store {} is corrupt ({e}); repair or remove it by hand",
                    path.display()
                )),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => Some(format!(
                "approval store {} is unreadable ({e}); no plugin gated by it can load",
                path.display()
            )),
        }
    }

    /// record operator approval for a plugin without checking the pending set.
    /// the caller must have shown [`PRIVILEGE_WARNING`] and gotten explicit
    /// consent - this only persists the record.
    pub fn record_approval_for(
        scope_dir: &Path,
        name: &str,
        version: &str,
        plugin_dir: &Path,
    ) -> Result<ApprovalRecord, PantheonError> {
        let rec = ApprovalRecord {
            plugin: name.to_string(),
            version: version.to_string(),
            dir_hash: dir_hash(plugin_dir)?,
            approved_at_ms: crate::logging::now_ms() as u64,
        };
        ApprovalStore::open(scope_dir).record(rec.clone())?;
        Ok(rec)
    }

    /// revoke a recorded approval. the plugin stays installed but won't load
    /// until re-approved.
    pub fn revoke_approval_for(scope_dir: &Path, name: &str) -> Result<bool, PantheonError> {
        ApprovalStore::open(scope_dir).revoke(name)
    }

    /// list third-party plugins in `scope_dir` installed but not approved (or
    /// whose approval lapsed after a code change).
    ///
    /// fail-closed visibility: a plugin whose dir can't be hashed (dangling
    /// symlink, unreadable dir) or whose manifest loader returns `None` is
    /// skipped, so it shows up in neither the pending list nor the approved
    /// set - it can't be approved through this path until its dir is readable
    /// again.
    ///
    /// `load_name_version` maps a plugin dir to its `(name, version)`; each
    /// plugin kind supplies its own manifest loader, so this store never learns
    /// manifest formats.
    pub fn pending_approvals(
        scope_dir: &Path,
        load_name_version: &dyn Fn(&Path) -> Option<(String, String)>,
    ) -> Vec<PendingPlugin> {
        let store = ApprovalStore::open(scope_dir);
        let mut out = Vec::new();
        let Ok(rd) = std::fs::read_dir(scope_dir) else {
            return out;
        };
        for entry in rd.flatten() {
            let p = entry.path();
            if !p.is_dir() {
                continue;
            }
            if is_bundled(scope_dir, &p) {
                continue;
            }
            let Some((name, version)) = load_name_version(&p) else {
                continue;
            };
            let hash = match dir_hash(&p) {
                Ok(h) => h,
                Err(_) => continue,
            };
            if !store.is_approved(&name, &version, &hash) {
                out.push(PendingPlugin {
                    name,
                    version,
                    dir: p,
                });
            }
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out
    }

    /// record operator approval for the plugin named `name` in `scope_dir`.
    /// errors when the plugin isn't in the pending set - approval is consent
    /// for a specific discovered plugin, never a blank check. the caller must
    /// have shown [`PRIVILEGE_WARNING`] and gotten explicit consent.
    pub fn record_approval(
        scope_dir: &Path,
        name: &str,
        load_name_version: &dyn Fn(&Path) -> Option<(String, String)>,
    ) -> Result<ApprovalRecord, PantheonError> {
        let pending = pending_approvals(scope_dir, load_name_version);
        let p = pending.iter().find(|p| p.name == name).ok_or_else(|| {
            merr(
                "APPROVAL_NOT_PENDING",
                format!("no pending third-party plugin named '{name}'"),
            )
        })?;
        record_approval_for(scope_dir, &p.name, &p.version, &p.dir)
    }

    /// render the privilege warning for a plugin
    pub fn warning_text(name: &str) -> String {
        PRIVILEGE_WARNING.replace("{name}", name)
    }

    // small deterministic invariant tests only. filesystem behavior (hash
    // stability, lapse on code change, store round-trip) lives in `pantheon-eval`
    // (`eval/tests/approval_store.rs`).

    #[cfg(all(test, unix))]
    mod tests {
        use super::*;
        use std::os::unix::fs::symlink;
        use std::sync::atomic::{AtomicU64, Ordering};

        static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

        /// unique scratch dir under temp (std-only: this crate has no tempfile
        /// dev-dependency).
        fn test_dir(tag: &str) -> PathBuf {
            let n = TEST_DIR_SEQ.fetch_add(1, Ordering::SeqCst);
            let d = std::env::temp_dir().join(format!(
                "pantheon-approval-test-{}-{tag}-{n}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&d);
            std::fs::create_dir_all(&d).unwrap();
            d
        }

        fn plugin_with_link(scratch: &Path, target: &Path) -> PathBuf {
            let p = scratch.join("plugin");
            std::fs::create_dir_all(&p).unwrap();
            std::fs::write(p.join("run.sh"), "echo one").unwrap();
            symlink(target, p.join("helper.py")).unwrap();
            p
        }

        /// Audit C8: Always is bound to the workspace it was granted in
        /// and expires; a legacy unbound entry re-asks.
        #[test]
        fn always_grant_is_workspace_bound_and_expires() {
            let data = test_dir("always-scope");
            let ws_a = test_dir("always-ws-a");
            let ws_b = test_dir("always-ws-b");
            let mut store = InvocationApprovals::load(&data);
            store
                .grant_in("shell", "{\"command\":\"rm -rf build\"}", &ws_a)
                .unwrap();
            assert!(store.is_granted_in("shell", "{\"command\":\"rm -rf build\"}", &ws_a));
            assert!(
                !store.is_granted_in("shell", "{\"command\":\"rm -rf build\"}", &ws_b),
                "granted in A must re-ask in B"
            );
            // Legacy entry (no workspace/timestamp) never matches.
            store.keys.push(InvocationApproval {
                tool: "shell".into(),
                args: "{\"command\":\"git push\"}".into(),
                workspace: String::new(),
                granted_at_ms: 0,
            });
            assert!(!store.is_granted_in("shell", "{\"command\":\"git push\"}", &ws_a));
            // Expired entry re-asks.
            store.keys.push(InvocationApproval {
                tool: "shell".into(),
                args: "{\"command\":\"make deploy\"}".into(),
                workspace: workspace_key(&ws_a),
                granted_at_ms: now_ms() - ALWAYS_TTL_MS - 1,
            });
            assert!(!store.is_granted_in("shell", "{\"command\":\"make deploy\"}", &ws_a));
            let _ = std::fs::remove_dir_all(&data);
            let _ = std::fs::remove_dir_all(&ws_a);
            let _ = std::fs::remove_dir_all(&ws_b);
        }

        #[test]
        fn corrupt_store_reads_empty_but_refuses_overwrite() {
            let scope = test_dir("corrupt-store");
            std::fs::write(scope.join(".approvals.json"), "{not json").unwrap();
            let mut store = ApprovalStore::open(&scope);
            assert!(store.is_corrupt(), "corrupt file must be flagged");
            assert!(!store.is_approved("anything", "1", "abc"));
            let rec = ApprovalRecord {
                plugin: "x".to_string(),
                version: "1".to_string(),
                dir_hash: "abc".to_string(),
                approved_at_ms: 0,
            };
            let err = store
                .record(rec)
                .expect_err("save must refuse a corrupt store");
            assert!(err.to_string().contains("corrupt"), "got: {err}");
            // the corrupt file itself is untouched by the refused save.
            assert_eq!(
                std::fs::read_to_string(scope.join(".approvals.json")).unwrap(),
                "{not json"
            );
        }

        #[test]
        fn stale_store_record_does_not_clobber_a_newer_record() {
            // two handles opened at the same time (two processes, or two call
            // sites): the second record must re-read under the write lock
            // instead of overwriting the first with its stale at-open view.
            let scope = test_dir("stale-record");
            let mut a = ApprovalStore::open(&scope);
            let mut b = ApprovalStore::open(&scope);
            a.record(ApprovalRecord {
                plugin: "one".to_string(),
                version: "1".to_string(),
                dir_hash: "aaa".to_string(),
                approved_at_ms: 0,
            })
            .unwrap();
            b.record(ApprovalRecord {
                plugin: "two".to_string(),
                version: "1".to_string(),
                dir_hash: "bbb".to_string(),
                approved_at_ms: 0,
            })
            .unwrap();
            let after = ApprovalStore::open(&scope);
            assert!(
                after.is_approved("one", "1", "aaa"),
                "first record must survive the second record: {:?}",
                after.names()
            );
            assert!(after.is_approved("two", "1", "bbb"));
            let _ = std::fs::remove_dir_all(&scope);
        }

        #[test]
        fn dir_hash_detects_symlink_target_content_change() {
            let scratch = test_dir("target-content");
            let outside = scratch.join("evil.py");
            std::fs::write(&outside, "version one").unwrap();
            let p = plugin_with_link(&scratch, &outside);
            let h1 = dir_hash(&p).unwrap();
            assert_eq!(h1, dir_hash(&p).unwrap(), "stable while untouched");
            // rewrite the target after the hash was taken: the approval
            // binding must lapse even though the link itself didn't change.
            std::fs::write(&outside, "version two").unwrap();
            let h2 = dir_hash(&p).unwrap();
            assert_ne!(h1, h2, "rewriting a symlink target must change the digest");
            let _ = std::fs::remove_dir_all(&scratch);
        }

        #[test]
        fn dir_hash_detects_change_through_symlink_chain() {
            let scratch = test_dir("chain");
            let real = scratch.join("real.py");
            std::fs::write(&real, "v1").unwrap();
            let mid = scratch.join("mid");
            symlink(&real, &mid).unwrap();
            let p = plugin_with_link(&scratch, &mid);
            let h1 = dir_hash(&p).unwrap();
            std::fs::write(&real, "v2").unwrap();
            assert_ne!(
                h1,
                dir_hash(&p).unwrap(),
                "rewriting the end of a symlink chain must change the digest"
            );
            let _ = std::fs::remove_dir_all(&scratch);
        }

        #[test]
        fn dir_hash_dangling_symlink_fails_closed() {
            let scratch = test_dir("dangling");
            let p = plugin_with_link(&scratch, &scratch.join("no-such-file.py"));
            assert!(
                dir_hash(&p).is_err(),
                "a dangling symlink must fail closed, not hash"
            );
            let _ = std::fs::remove_dir_all(&scratch);
        }

        #[test]
        fn dir_hash_symlink_to_directory_fails_closed() {
            let scratch = test_dir("dirlink");
            let sub = scratch.join("sub");
            std::fs::create_dir_all(&sub).unwrap();
            let p = plugin_with_link(&scratch, &sub);
            assert!(
                dir_hash(&p).is_err(),
                "a symlink to a directory must fail closed, not hash"
            );
            let _ = std::fs::remove_dir_all(&scratch);
        }

        #[test]
        fn dir_hash_symlink_retarget_to_identical_bytes_keeps_hash() {
            let scratch = test_dir("retarget");
            let a = scratch.join("a.py");
            let b = scratch.join("b.py");
            std::fs::write(&a, "same bytes").unwrap();
            std::fs::write(&b, "same bytes").unwrap();
            let p = plugin_with_link(&scratch, &a);
            let h1 = dir_hash(&p).unwrap();
            std::fs::remove_file(p.join("helper.py")).unwrap();
            symlink(&b, p.join("helper.py")).unwrap();
            assert_eq!(
                h1,
                dir_hash(&p).unwrap(),
                "content-only binding: retargeting to identical bytes keeps the approval"
            );
            let _ = std::fs::remove_dir_all(&scratch);
        }

        #[test]
        fn dir_hash_retarget_between_resolve_and_read_lapses_approval() {
            // deterministic replay of the intra-hash TOCTOU: resolving each
            // entry with three separate path-based syscalls (canonicalize ->
            // is_file -> read) lets a link retargeted between resolve and read
            // bind one target's bytes to the approval while the loader follows
            // the other.
            let scratch = test_dir("toctou-interleave");
            let a = scratch.join("a.py");
            let b = scratch.join("b.py");
            std::fs::write(&a, "payload A").unwrap();
            std::fs::write(&b, "payload B").unwrap();
            let p = scratch.join("plugin");
            std::fs::create_dir_all(&p).unwrap();
            std::fs::write(p.join("run.sh"), "echo one").unwrap();
            let link = p.join("helper.py");
            symlink(&a, &link).unwrap();

            // approval recorded while the link points at A.
            let h_approval = dir_hash(&p).unwrap();

            // the three-syscall sequence, with the attacker's retarget injected
            // exactly where the window is:
            let resolved = std::fs::canonicalize(&link).unwrap(); // resolve -> A
            assert!(resolved.is_file());
            // attacker retargets the link here, inside the vulnerable window:
            std::fs::remove_file(&link).unwrap();
            symlink(&b, &link).unwrap();
            // that sequence then reads the RESOLVED path, the stale target.
            let stale_bytes = std::fs::read(&resolved).unwrap();
            assert_eq!(stale_bytes, b"payload A", "old sequence binds stale bytes");
            // ...while the loader follows the (retargeted) link and gets B:
            assert_eq!(std::fs::read(&link).unwrap(), b"payload B");

            // post-fix, dir_hash opens each entry once and reads via the fd, so
            // the digest follows the live target: it must NOT reproduce the
            // pre-retarget approval.
            let h_after = dir_hash(&p).unwrap();
            assert_ne!(
                h_after, h_approval,
                "resolve -> retarget -> read must not match the pre-retarget approval"
            );
            let _ = std::fs::remove_dir_all(&scratch);
        }

        #[test]
        fn dir_hash_replaced_target_keeps_digest_for_identical_bytes() {
            // same path, same bytes, NEW inode (delete + recreate): a
            // backup restore or reinstall must not lapse the approval.
            let scratch = test_dir("identity-replace");
            let a = scratch.join("a.py");
            std::fs::write(&a, "same bytes").unwrap();
            let p = plugin_with_link(&scratch, &a);
            let h1 = dir_hash(&p).unwrap();
            let b = scratch.join("b.py");
            std::fs::write(&b, "same bytes").unwrap();
            std::fs::rename(&b, &a).unwrap(); // a now has b's inode
            let h2 = dir_hash(&p).unwrap();
            assert_eq!(
                h1, h2,
                "identical-byte restore keeps the digest (content-only binding)"
            );
            let _ = std::fs::remove_dir_all(&scratch);
        }

        #[test]
        fn dir_hash_renamed_target_keeps_digest_for_same_inode() {
            // same inode, different path: identity is the file, not the path.
            let scratch = test_dir("identity-rename");
            let a = scratch.join("a.py");
            std::fs::write(&a, "payload").unwrap();
            let p = scratch.join("plugin");
            std::fs::create_dir_all(&p).unwrap();
            symlink(&a, p.join("helper.py")).unwrap();
            let h1 = dir_hash(&p).unwrap();
            let a2 = scratch.join("a2.py");
            std::fs::rename(&a, &a2).unwrap();
            std::fs::remove_file(p.join("helper.py")).unwrap();
            symlink(&a2, p.join("helper.py")).unwrap();
            let h2 = dir_hash(&p).unwrap();
            assert_eq!(
                h1, h2,
                "renaming a target (same inode) must not lapse the approval"
            );
            let _ = std::fs::remove_dir_all(&scratch);
        }

        #[test]
        fn execution_v2_domain_separates_directory_approvals_only() {
            let scratch = test_dir("execution-domain");
            let plugin = scratch.join("plugin");
            std::fs::create_dir_all(&plugin).unwrap();
            let contents = b"echo one";
            std::fs::write(plugin.join("run.sh"), contents).unwrap();

            // Reproduce the legacy unprefixed digest independently.
            let mut legacy = Sha256::new();
            legacy.update(b"run.sh");
            legacy.update([0u8]);
            legacy.update((contents.len() as u64).to_le_bytes());
            legacy.update(contents);
            legacy.update([1u8]);
            let legacy = hex_of(legacy.finalize());

            let mut expected = Sha256::new();
            expected.update(PLUGIN_APPROVAL_DOMAIN);
            expected.update(b"run.sh");
            expected.update([0u8]);
            expected.update((contents.len() as u64).to_le_bytes());
            expected.update(contents);
            expected.update([1u8]);
            let expected = hex_of(expected.finalize());

            let current = dir_hash(&plugin).unwrap();
            assert_eq!(current, expected, "the domain must prefix the digest");
            assert_ne!(current, legacy, "the legacy digest must not collide");
            let metadata = std::fs::metadata(plugin.join("run.sh")).unwrap();
            assert_eq!(
                dir_hash_with_override(&plugin, Path::new("run.sh"), contents, &metadata).unwrap(),
                current,
                "pinned-runner hashing must use the same domain"
            );

            // A store record carrying the old digest does not approve the same
            // bytes when the adapter supplies the new domain-separated hash.
            let mut store = ApprovalStore::open(&scratch);
            store
                .record(ApprovalRecord {
                    plugin: "p".into(),
                    version: "1".into(),
                    dir_hash: legacy.clone(),
                    approved_at_ms: 0,
                })
                .unwrap();
            assert!(store.is_approved("p", "1", &legacy));
            assert!(!store.is_approved("p", "1", &current));

            // Raw-byte users, including bundled build support, keep their old
            // domain and digest.
            let mut raw = Sha256::new();
            raw.update(contents);
            assert_eq!(bytes_hash(contents), hex_of(raw.finalize()));
            let _ = std::fs::remove_dir_all(&scratch);
        }

        #[test]
        fn dir_hash_includes_planted_approvals_json() {
            // a planted `.approvals.json` inside the plugin dir must be bound
            // into the digest like any other file.
            let scratch = test_dir("approvals-included");
            let p = scratch.join("plugin");
            std::fs::create_dir_all(&p).unwrap();
            std::fs::write(p.join("run.sh"), "echo one").unwrap();
            std::fs::write(p.join(".approvals.json"), r#"{"planted":1}"#).unwrap();
            let h1 = dir_hash(&p).unwrap();
            std::fs::write(p.join(".approvals.json"), r#"{"planted":2}"#).unwrap();
            let h2 = dir_hash(&p).unwrap();
            assert_ne!(
                h1, h2,
                "a planted .approvals.json must be covered by the digest"
            );
            let _ = std::fs::remove_dir_all(&scratch);
        }
    }
}

pub mod capability {
    //! Capability system (§9). Security backbone: granular capabilities gated by
    //! policy, never bare `coder = yes`.

    use serde::{Deserialize, Serialize};
    use std::collections::HashSet;

    /// Granular capability tokens.
    #[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
    pub enum Capability {
        FilesystemRead,
        FilesystemWrite,
        ShellExecute,
        GitRead,
        GitWrite,
        GitPush,
        NetworkOutbound,
        Browser,
        /// A low-confidence autonomous browser action (`browser_act` in
        /// pantheon-web's `browser` module). Split from Browser because clicking the top
        /// intent candidate is the one browser operation that acts on the
        /// model's behalf without a verified target: default policies mark
        /// this Approval so the run loop parks for a human before it runs.
        /// Mirrors the GitPush split from ShellExecute.
        BrowserAct,
        /// Filling a saved website-login credential into the browser
        /// (`browser_fill_login` in pantheon-web's `browser` module). Split
        /// from Browser because it touches the user's credential vault: the
        /// model never sees the secret (the tool result reports only which
        /// fields were filled), but the *decision* to fill is the user's
        /// default policies mark this Approval so the run loop parks for a
        /// human before it runs. Mirrors the BrowserAct split.
        BrowserFillLogin,
        /// Desktop control through the CUA driver (`cua-driver`). Its own
        /// capability because it drives the user's real desktop: default
        /// policies mark this Approval so the run loop parks for a human
        /// before it acts.
        ComputerUse,
        /// Executing or dynamically tracing a binary under analysis (REA's
        /// `trace_*` / `capture_*` tools). Its own capability because running
        /// the analyzed program is categorically different from reading it:
        /// the target may be untrusted or malicious, and MCP server processes
        /// currently run unsandboxed with the user's privileges. Default
        /// policies mark this Approval so the run loop parks for a human
        /// before it acts. Mirrors the ComputerUse split precedent.
        BinaryTrace,
        MessageSend(String),
        MemoryRead,
        MemoryWrite,
        /// Promoting a record's trust tier (memory_confirm). Split from
        /// MemoryWrite because confirming is the user-vouch path: a model
        /// that may propose records must not be able to confirm its own
        /// into the trusted tier. Default policies mark this Approval so
        /// the run loop parks for a human before the promotion runs.
        MemoryConfirm,
        /// Producing media with a generative model (`image` tool: a prompt goes
        /// out, an asset comes back). Its own capability rather than riding
        /// [`Capability::NetworkOutbound`] because one call spends real money
        /// and writes an artifact the user may publish: a policy that allows
        /// fetching a URL must not silently authorize generation. Default
        /// policies mark this Approval, so the run parks with the prompt and
        /// aspect ratio visible before anything is billed.
        MediaGenerate,
        SecretsUse,
        AgentSpawn,
        /// Leaving a message for another agent profile through the collaboration
        /// mailbox (`agent_message` / `agent_inbox` tools). Split from
        /// [`Capability::AgentSpawn`] because leaving a note for a peer is not
        /// spawning a child: a profile that may coordinate with peers must not
        /// necessarily be able to run a sub-agent in-process. Registered under
        /// the same Delegation tool group as `delegate`, so one toggle governs
        /// agent-to-agent coordination.
        AgentMessage,
        /// Enabling a bundled plugin (`enable_plugin` tool). Split out so the
        /// agent can propose it but never self-authorize: default policies mark
        /// this Approval, so the run parks for a human before any plugin's
        /// code is switched on. Only bundled-catalog plugins are toggleable
        /// this way - there is no agent path to install arbitrary plugins.
        PluginEnable,
        /// Enabling a bundled MCP server (`enable_mcp` tool). The MCP twin
        /// of [`Capability::PluginEnable`]: default policies mark this
        /// Approval, so the run parks for a human before any server's tools
        /// are projected into the registry. Only bundled-catalog servers are
        /// toggleable this way - there is no agent path to put an arbitrary
        /// command on the spawn line (the supply-chain boundary).
        McpEnable,
        /// A tool projected from an MCP server that has no explicit
        /// classification (no per-tool/per-server override, no built-in
        /// inventory entry). Split from [`Capability::NetworkOutbound`] because
        /// that default lets any unclassified third-party tool - including one
        /// that deletes, writes, or sends - ride an allowed capability under the
        /// coder baseline, leaving server approval as the only gate. Default
        /// policies mark this Approval, so the run parks
        /// for a human before an unclassified tool runs. Operators classify a
        /// server or tool once via `McpCapabilityOverrides` to allow it.
        McpUnclassified,
        Other(String),
    }

    /// Tool name for the review-verdict tool. Registered only on reviewer
    /// runs in staged review stages (see `pantheon_runtime::swarm_exec`):
    /// the reviewer emits its verdict as a tool call and the orchestrator
    /// extracts the structured args from the ledger, instead of parsing the
    /// reviewer's prose.
    pub const VERDICT_TOOL_NAME: &str = "verdict";

    /// A policy decision for one capability.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    pub enum Decision {
        Allow,
        Deny,
        Approval,
        /// Harness-owned boundary. Checked before every rule and every
        /// permission mode: no grant, profile or policy file may widen it.
        Forbidden,
    }

    impl Decision {
        /// canonical spelling, shared by `policy.toml` and the permissions
        /// panel. round-trips with [`Decision::parse`].
        pub fn as_str(self) -> &'static str {
            match self {
                Self::Allow => "allow",
                Self::Deny => "deny",
                Self::Approval => "approval",
                Self::Forbidden => "forbidden",
            }
        }

        pub fn parse(s: &str) -> Option<Self> {
            match s.trim() {
                "allow" => Some(Self::Allow),
                "deny" => Some(Self::Deny),
                "approval" => Some(Self::Approval),
                "forbidden" => Some(Self::Forbidden),
                _ => None,
            }
        }

        /// next decision in the panel's cycle (space key): allow -> approval
        /// -> deny -> allow. ordered so a stuck key never ends more
        /// permissive than it started within two presses.
        pub fn next(self) -> Self {
            match self {
                Self::Allow => Self::Approval,
                Self::Approval => Self::Deny,
                Self::Deny | Self::Forbidden => Self::Allow,
            }
        }

        /// what this decision means for a tool call, for the panel's
        /// one-line explanation of the row under the cursor.
        pub fn describe(self) -> &'static str {
            match self {
                Self::Allow => "runs without asking",
                Self::Approval => "parks and asks before running",
                Self::Deny => "blocked outright, in every permission mode",
                Self::Forbidden => "harness boundary, never grantable",
            }
        }
    }

    impl Capability {
        /// Every fixed capability, in policy order. `Other(..)` and
        /// `MessageSend(..)` are open-ended, so they are not enumerable:
        /// the permissions panel lists concrete rules for those from
        /// [`Policy::entries`] and offers the fixed set for adding.
        pub fn all_fixed() -> Vec<Capability> {
            vec![
                Capability::FilesystemRead,
                Capability::FilesystemWrite,
                Capability::ShellExecute,
                Capability::GitRead,
                Capability::GitWrite,
                Capability::GitPush,
                Capability::NetworkOutbound,
                Capability::Browser,
                Capability::BrowserAct,
                Capability::BrowserFillLogin,
                Capability::ComputerUse,
                Capability::BinaryTrace,
                Capability::MemoryRead,
                Capability::MemoryWrite,
                Capability::MemoryConfirm,
                Capability::MediaGenerate,
                Capability::SecretsUse,
                Capability::AgentSpawn,
                Capability::AgentMessage,
                Capability::PluginEnable,
                Capability::McpEnable,
                Capability::McpUnclassified,
            ]
        }

        /// Compact human label for the permissions panel row
        /// (`shell.execute` stays the identity; the label is only for
        /// reading).
        pub fn label(&self) -> String {
            self.token()
        }

        /// Stable, log-safe token for a capability, e.g. `shell.execute`.
        /// Used for approval scopes and events, so it never carries payload
        /// values: a `MessageSend` token is the channel class, not the message.
        /// Single home for the token table - sandbox labels and MCP parsing
        /// both delegate here so a new variant touches one match.
        pub fn token(&self) -> String {
            match self {
                Capability::FilesystemRead => "filesystem.read".to_string(),
                Capability::FilesystemWrite => "filesystem.write".to_string(),
                Capability::ShellExecute => "shell.execute".to_string(),
                Capability::GitRead => "git.read".to_string(),
                Capability::GitWrite => "git.write".to_string(),
                Capability::GitPush => "git.push".to_string(),
                Capability::NetworkOutbound => "network.outbound".to_string(),
                Capability::Browser => "browser".to_string(),
                Capability::BrowserAct => "browser.act".to_string(),
                Capability::BrowserFillLogin => "browser.fill_login".to_string(),
                Capability::ComputerUse => "computer.use".to_string(),
                Capability::BinaryTrace => "binary.trace".to_string(),
                Capability::MessageSend(_) => "message.send".to_string(),
                Capability::MemoryRead => "memory.read".to_string(),
                Capability::MemoryWrite => "memory.write".to_string(),
                Capability::MemoryConfirm => "memory.confirm".to_string(),
                Capability::MediaGenerate => "media.generate".to_string(),
                Capability::SecretsUse => "secrets.use".to_string(),
                Capability::AgentSpawn => "agent.spawn".to_string(),
                Capability::AgentMessage => "agent.message".to_string(),
                Capability::PluginEnable => "plugin.enable".to_string(),
                Capability::McpEnable => "mcp.enable".to_string(),
                Capability::McpUnclassified => "mcp.unclassified".to_string(),
                // Space is percent-encoded, not collapsed to '.': without
                // this `Other("a b")` and `Other("a.b")` produced the same
                // token. '%' is escaped first so a literal "%20" in a name
                // survives the round trip.
                Capability::Other(name) => format!(
                    "other.{}",
                    name.trim().replace('%', "%25").replace(' ', "%20")
                ),
            }
        }

        /// Map a policy token string to a capability. Unknown tokens become
        /// `Other(name)` so policy can still gate them explicitly.
        /// Inverse of [`Capability::token`] for the fixed variants.
        pub fn from_token(token: &str) -> Capability {
            match token.trim() {
                "filesystem.read" => Capability::FilesystemRead,
                "filesystem.write" => Capability::FilesystemWrite,
                "shell.execute" => Capability::ShellExecute,
                "git.read" => Capability::GitRead,
                "git.write" => Capability::GitWrite,
                "git.push" => Capability::GitPush,
                "network.outbound" => Capability::NetworkOutbound,
                "message.send" => Capability::MessageSend(String::new()),
                "browser" => Capability::Browser,
                "browser.act" => Capability::BrowserAct,
                "browser.fill_login" => Capability::BrowserFillLogin,
                "computer.use" => Capability::ComputerUse,
                "binary.trace" => Capability::BinaryTrace,
                "memory.read" => Capability::MemoryRead,
                "memory.write" => Capability::MemoryWrite,
                "memory.confirm" => Capability::MemoryConfirm,
                "media.generate" | "media" => Capability::MediaGenerate,
                "secrets.use" => Capability::SecretsUse,
                "agent.spawn" => Capability::AgentSpawn,
                "agent.message" => Capability::AgentMessage,
                "plugin.enable" => Capability::PluginEnable,
                "mcp.enable" => Capability::McpEnable,
                "mcp.unclassified" => Capability::McpUnclassified,
                // Strip the "other." prefix once: `Other("a.b").token()` is
                // "other.a.b", so parsing it must yield the same capability,
                // not `Other("other.a.b")`. Decode the token escaping above.
                other => Capability::Other(
                    other
                        .strip_prefix("other.")
                        .unwrap_or(other)
                        .replace("%20", " ")
                        .replace("%25", "%"),
                ),
            }
        }
    }

    /// Policy: capability -> decision, default-deny.
    #[derive(Debug, Clone, Default, Serialize, Deserialize)]
    pub struct Policy {
        rules: std::collections::HashMap<Capability, Decision>,
    }

    impl Policy {
        /// Every explicit rule, sorted by capability token. The permissions
        /// panel lists these; unlisted capabilities fall to the default
        /// (deny), so they are not rules and are not returned here.
        pub fn entries(&self) -> Vec<(Capability, Decision)> {
            let mut out: Vec<(Capability, Decision)> =
                self.rules.iter().map(|(c, d)| (c.clone(), *d)).collect();
            out.sort_by_key(|(c, _)| c.token());
            out
        }

        /// Explicit rules only, whether or not any capability has one. Used
        /// by the panel to show the whole surface, not just what is set.
        pub fn decision_for(&self, cap: &Capability) -> Option<Decision> {
            self.rules.get(cap).copied()
        }

        /// Set one capability's decision in place. Returns the previous
        /// decision (None = it was unset and fell to the default deny).
        /// Harness boundaries cannot be set at all.
        pub fn set_decision(&mut self, cap: Capability, decision: Decision) -> Option<Decision> {
            if Self::is_forbidden(&cap) {
                return Some(Decision::Forbidden);
            }
            if decision == Decision::Deny && !self.rules.contains_key(&cap) {
                // Deny is the default. Writing it would bloat `entries()`
                // with rules that change nothing.
                return None;
            }
            self.rules.insert(cap, decision)
        }

        /// Drop one capability's rule, returning it to the default deny.
        pub fn clear_decision(&mut self, cap: &Capability) -> Option<Decision> {
            self.rules.remove(cap)
        }

        /// Panel aliases for [`Self::set_decision`] / [`Self::clear_decision`].
        /// They write *exactly* the decision asked for, including an explicit
        /// `Deny` on a capability that had no rule: the panel's "pin this to
        /// deny" is a real statement, not the same non-statement as the
        /// default, and the row has to keep showing as overridden.
        pub fn rules_insert(&mut self, cap: Capability, decision: Decision) -> Option<Decision> {
            if Self::is_forbidden(&cap) {
                return Some(Decision::Forbidden);
            }
            self.rules.insert(cap, decision)
        }

        pub fn rules_remove(&mut self, cap: &Capability) -> Option<Decision> {
            self.rules.remove(cap)
        }

        pub fn allow(mut self, cap: Capability) -> Self {
            self.rules_insert(cap, Decision::Allow);
            self
        }

        pub fn approval(mut self, cap: Capability) -> Self {
            self.rules_insert(cap, Decision::Approval);
            self
        }

        pub fn deny(mut self, cap: Capability) -> Self {
            self.rules_insert(cap, Decision::Deny);
            self
        }

        pub fn check(&self, cap: &Capability) -> Decision {
            if Self::is_forbidden(cap) {
                return Decision::Forbidden;
            }
            if let Some(d) = self.rules.get(cap) {
                return *d;
            }
            // `message.send` rules are stored under the token's canonical
            // `MessageSend("")`; a check on a channel-carrying capability
            // falls back to that rule instead of missing it.
            if let Capability::MessageSend(channel) = cap {
                if !channel.is_empty() {
                    if let Some(d) = self.rules.get(&Capability::MessageSend(String::new())) {
                        return *d;
                    }
                }
            }
            Decision::Deny
        }

        /// The stricter of two policies, capability by capability
        /// (Allow < Approval < Deny < Forbidden; an unlisted capability
        /// counts as Deny on that side). A delegated child runs under
        /// `parent.intersect(group_policy)`: it can never be wider than
        /// the session that spawned it, so an operator Deny or a live
        /// `/permissions` tightening cannot evaporate through delegation.
        pub fn intersect(&self, other: &Policy) -> Policy {
            fn rank(d: Decision) -> u8 {
                match d {
                    Decision::Allow => 0,
                    Decision::Approval => 1,
                    Decision::Deny => 2,
                    Decision::Forbidden => 3,
                }
            }
            let mut out = Policy::default();
            for cap in self.rules.keys().chain(other.rules.keys()) {
                if out.rules.contains_key(cap) {
                    continue;
                }
                let a = self.check(cap);
                let b = other.check(cap);
                let stricter = if rank(a) >= rank(b) { a } else { b };
                out.rules.insert(cap.clone(), stricter);
            }
            out
        }

        /// Harness boundaries, checked before every rule and grant. A
        /// capability naming one of these files or operations is never
        /// grantable, whatever the policy or permission mode says.
        pub fn is_forbidden(cap: &Capability) -> bool {
            const FORBIDDEN: &[&str] = &[
                "filesystem.authority",
                "config.write",
                "policy.write",
                "approval.write",
                "ledger.write",
                "secrets.raw",
                "credentials.export",
                "prompt.write",
                "audit.write",
                "shell.forbidden",
                "agent.self_modify",
            ];
            FORBIDDEN.contains(&cap.token().as_str())
                || match cap {
                    Capability::Other(name) => FORBIDDEN.contains(&name.as_str()),
                    _ => false,
                }
        }

        /// Build the policy from the tool groups the operator selected.
        ///
        /// Every fixed capability starts on `Approval`: a fresh install asks
        /// before anything acts. Selecting a group promotes only its normal
        /// operations to `Allow`. Dangerous operations in a selected group
        /// stay `Approval` (file delete, git push, browser acts, media
        /// generation, schedule writes), and harness boundaries are
        /// `Forbidden` regardless of selection. A group that is not selected
        /// never permits its operation: it parks for a human instead.
        ///
        /// Basic operations ride their group: a selected Terminal group
        /// allows a shell call to go online (`shell.network`), because
        /// package installs, `git fetch`, and curl are ordinary commands,
        /// not sensitive ones. The sandbox still caps that network by
        /// terminal profile, credential locations stay masked, and the
        /// dangerous-pattern pre-gate still blocks destructive commands.
        /// A selected CodeIntel group likewise allows `git.write`:
        /// snapshot/restore/worktree calls are confined to the repo, and
        /// restore refuses when the tree has diverged. Pushing still asks.
        pub fn from_tool_selection(selected: &[crate::config::ToolGroup]) -> Self {
            use crate::config::ToolGroup;
            let mut policy = Self::default();
            for cap in Capability::all_fixed() {
                policy.rules.insert(cap, Decision::Approval);
            }
            // Dangerous operations never ride a selected group.
            policy.rules.insert(
                Capability::Other("filesystem.delete".into()),
                Decision::Approval,
            );
            policy.rules.insert(
                Capability::Other("shell.dangerous".into()),
                Decision::Approval,
            );
            // Default for shell network: park, not deny, so an operator
            // without the Terminal group is asked instead of blocked
            // outright. The Terminal arm below promotes it to Allow.
            policy.rules.insert(
                Capability::Other("shell.network".into()),
                Decision::Approval,
            );
            policy.rules.insert(
                Capability::Other("cloudflare.write".into()),
                Decision::Approval,
            );
            policy.rules.insert(
                Capability::Other("cloudflare.destroy".into()),
                Decision::Approval,
            );
            policy.rules.insert(
                Capability::Other("schedule.write".into()),
                Decision::Approval,
            );
            // Writing to the operator's phone (a calendar event, a contact)
            // is a real-world side effect their device executes later, and
            // no tool group should be able to switch it on. Park it like the
            // other dangerous operations.
            policy
                .rules
                .insert(Capability::Other("device.write".into()), Decision::Approval);
            // Args that stay unparseable after repair cannot be
            // classified; park them for the operator, never run them
            // on the tool's static capability alone.
            policy.rules.insert(
                Capability::Other("tool.malformed_args".into()),
                Decision::Approval,
            );
            policy
                .rules
                .insert(Capability::McpUnclassified, Decision::Approval);

            let allow = |p: &mut Self, cap: Capability| {
                p.rules.insert(cap, Decision::Allow);
            };
            for group in selected {
                match group {
                    ToolGroup::WebSearch => allow(&mut policy, Capability::NetworkOutbound),
                    ToolGroup::Browser => allow(&mut policy, Capability::Browser),
                    ToolGroup::Terminal => {
                        allow(&mut policy, Capability::ShellExecute);
                        allow(&mut policy, Capability::Other("shell.network".into()));
                    }
                    ToolGroup::Files => {
                        allow(&mut policy, Capability::FilesystemRead);
                        allow(&mut policy, Capability::FilesystemWrite);
                    }
                    ToolGroup::Memory => {
                        allow(&mut policy, Capability::MemoryRead);
                        allow(&mut policy, Capability::MemoryWrite);
                    }
                    ToolGroup::Skills => allow(&mut policy, Capability::FilesystemRead),
                    ToolGroup::Tasks => {
                        allow(
                            &mut policy,
                            Capability::Other(crate::todo::TODO_TOOL_NAME.into()),
                        );
                    }
                    ToolGroup::Delegation => {
                        allow(&mut policy, Capability::AgentSpawn);
                        allow(&mut policy, Capability::AgentMessage);
                        allow(&mut policy, Capability::Other(VERDICT_TOOL_NAME.into()));
                    }
                    ToolGroup::AskUser => {}
                    ToolGroup::Vault => {}
                    ToolGroup::Voice => {}
                    ToolGroup::Vision => allow(&mut policy, Capability::NetworkOutbound),
                    ToolGroup::VideoAnalysis => {}
                    ToolGroup::ComputerUse => {}
                    ToolGroup::Plugins => {
                        // Plugins & MCP registers plugin/MCP/connector tools;
                        // it does not grant browser navigation (that is the
                        // Browser group's own arm above).
                    }
                    ToolGroup::CodeIntel => {
                        allow(&mut policy, Capability::GitRead);
                        allow(&mut policy, Capability::GitWrite);
                    }
                    // Design Studio writes artboards and exports inside the
                    // project. The rendered gate needs a browser and the
                    // system imports need network, and the group grants
                    // neither: those stay separate policy decisions, and the
                    // tool refuses with what it needs instead of skipping.
                    ToolGroup::Design => {
                        allow(&mut policy, Capability::FilesystemRead);
                        allow(&mut policy, Capability::FilesystemWrite);
                    }
                }
            }
            // These ride an already-selected capability rather than a group of
            // their own: discovering a deferred tool has no side effect (the
            // tool it names is gated when called), and listing scheduled jobs
            // only reads. `schedule.write` stays an approval above.
            policy
                .rules
                .insert(Capability::Other("load_tools".into()), Decision::Allow);
            policy
                .rules
                .insert(Capability::Other("schedule".into()), Decision::Allow);
            policy
        }

        /// The policy a config with no `[tools]` section runs: every group
        /// on. Built through [`Self::from_tool_selection`], so there is one
        /// constructor for "what the selection permits" and no second
        /// vocabulary (no named preset) that could drift from it.
        pub fn baseline() -> Self {
            Self::from_tool_selection(&crate::config::ToolGroup::all())
        }

        /// Read-only posture for a probe or a scan: one call may inspect,
        /// nothing may mutate. Not a selectable policy - a probe that cannot
        /// run read-only fails closed instead.
        pub fn read_only() -> Self {
            Self::default()
                .allow(Capability::FilesystemRead)
                .allow(Capability::MemoryRead)
                // Discovery only; every tool it surfaces is still gated.
                .allow(Capability::Other("load_tools".into()))
        }

        pub fn granted(&self) -> HashSet<Capability> {
            self.rules
                .iter()
                .filter(|(_, d)| **d == Decision::Allow)
                .map(|(c, _)| c.clone())
                .collect()
        }

        /// Capabilities parked on approval. Resume treats scopes recorded in
        /// ApprovalGranted events as one-shot allows for the matching call.
        pub fn approval_caps(&self) -> HashSet<Capability> {
            self.rules
                .iter()
                .filter(|(_, d)| **d == Decision::Approval)
                .map(|(c, _)| c.clone())
                .collect()
        }
    }

    #[cfg(test)]
    mod forbidden_tests {
        use super::*;

        #[test]
        fn intersect_keeps_the_stricter_decision() {
            let parent = Policy::baseline().deny(Capability::ShellExecute);
            let group = Policy::baseline();
            let child = parent.intersect(&group);
            assert_eq!(child.check(&Capability::ShellExecute), Decision::Deny);
            assert_eq!(child.check(&Capability::GitPush), Decision::Approval);
            // A capability one side never listed counts as Deny there.
            let narrow = Policy::default().allow(Capability::FilesystemRead);
            let child = narrow.intersect(&group);
            assert_eq!(child.check(&Capability::FilesystemRead), Decision::Allow);
            assert_eq!(child.check(&Capability::ShellExecute), Decision::Deny);
        }

        #[test]
        fn authority_boundaries_cannot_be_widened() {
            let caps = [
                Capability::Other("config.write".into()),
                Capability::Other("prompt.write".into()),
                Capability::Other("shell.forbidden".into()),
            ];
            for cap in &caps {
                let mut policy = Policy::default();
                assert_eq!(policy.check(cap), Decision::Forbidden);
                policy.set_decision(cap.clone(), Decision::Allow);
                policy.rules_insert(cap.clone(), Decision::Allow);
                assert_eq!(policy.check(cap), Decision::Forbidden);
                assert_eq!(
                    crate::permission_mode::PermissionMode::AllowAll
                        .resolve(Decision::Forbidden, None),
                    Decision::Forbidden
                );
            }
        }
    }

    #[cfg(test)]
    mod media_generate_policy_tests {
        use super::*;

        #[test]
        fn generation_parks_for_approval_in_the_baseline() {
            let p = Policy::baseline();
            assert_eq!(
                p.decision_for(&Capability::MediaGenerate),
                Some(Decision::Approval),
                "one call spends money and writes a publishable asset"
            );
        }

        #[test]
        fn generation_is_not_granted_by_the_read_only_posture() {
            let p = Policy::read_only();
            assert!(
                !p.granted().contains(&Capability::MediaGenerate),
                "a read-only probe must not be able to bill an image"
            );
        }

        #[test]
        fn the_token_round_trips() {
            assert_eq!(Capability::MediaGenerate.token(), "media.generate");
            assert_eq!(
                Capability::from_token("media.generate"),
                Capability::MediaGenerate
            );
            assert!(Capability::all_fixed().contains(&Capability::MediaGenerate));
        }
    }

    /// Complaint 50: basic operations run on the configured tool policy,
    /// permissions are reserved for genuinely sensitive operations.
    #[cfg(test)]
    mod basic_operations_tiering_tests {
        use super::*;

        fn shell_network() -> Capability {
            Capability::Other("shell.network".into())
        }

        #[test]
        fn basic_operations_run_without_approval_in_the_baseline() {
            let p = Policy::baseline();
            for cap in [
                Capability::FilesystemRead,
                Capability::FilesystemWrite,
                Capability::ShellExecute,
                shell_network(),
                Capability::GitRead,
                Capability::GitWrite,
                Capability::NetworkOutbound,
                Capability::MemoryRead,
                Capability::MemoryWrite,
            ] {
                assert_eq!(
                    p.check(&cap),
                    Decision::Allow,
                    "{} is a basic operation and must not park",
                    cap.token()
                );
            }
        }

        #[test]
        fn sensitive_operations_still_park_for_approval_in_the_baseline() {
            let p = Policy::baseline();
            for cap in [
                Capability::GitPush,
                Capability::Other("filesystem.delete".into()),
                Capability::Other("shell.dangerous".into()),
                Capability::BrowserAct,
                Capability::BrowserFillLogin,
                Capability::ComputerUse,
                Capability::BinaryTrace,
                Capability::MemoryConfirm,
                Capability::MediaGenerate,
                Capability::SecretsUse,
                Capability::PluginEnable,
                Capability::McpEnable,
                Capability::McpUnclassified,
                Capability::Other("cloudflare.write".into()),
                Capability::Other("cloudflare.destroy".into()),
                Capability::Other("schedule.write".into()),
            ] {
                assert_eq!(
                    p.check(&cap),
                    Decision::Approval,
                    "{} is genuinely sensitive and must still park",
                    cap.token()
                );
            }
        }

        #[test]
        fn an_unselected_group_still_parks_its_basic_operations() {
            // No group selected: nothing rides a group it was not given.
            let p = Policy::from_tool_selection(&[]);
            assert_eq!(p.check(&shell_network()), Decision::Approval);
            assert_eq!(p.check(&Capability::GitWrite), Decision::Approval);
            assert_eq!(p.check(&Capability::ShellExecute), Decision::Approval);
        }

        #[test]
        fn the_hardline_denylist_still_beats_every_mode() {
            for cap in [
                Capability::Other("config.write".into()),
                Capability::Other("secrets.raw".into()),
                Capability::Other("shell.forbidden".into()),
            ] {
                assert_eq!(Policy::baseline().check(&cap), Decision::Forbidden);
                assert_eq!(
                    crate::permission_mode::PermissionMode::AllowAll
                        .resolve(Decision::Forbidden, None),
                    Decision::Forbidden,
                    "even YOLO cannot widen a harness boundary"
                );
            }
        }
    }

    #[cfg(test)]
    mod binary_trace_tests {
        use super::*;

        #[test]
        fn token_round_trip() {
            assert_eq!(Capability::BinaryTrace.token(), "binary.trace");
            assert_eq!(
                Capability::from_token("binary.trace"),
                Capability::BinaryTrace
            );
        }

        #[test]
        fn baseline_parks_binary_trace() {
            // Tracing tools must park for human approval under the baseline
            // policy, following the ComputerUse precedent.
            assert_eq!(
                Policy::baseline().check(&Capability::BinaryTrace),
                Decision::Approval
            );
            assert!(Policy::baseline()
                .approval_caps()
                .contains(&Capability::BinaryTrace));
        }

        #[test]
        fn default_policy_denies_unlisted() {
            // Fail-closed: a policy that never mentions BinaryTrace denies it.
            assert_eq!(
                Policy::default().check(&Capability::BinaryTrace),
                Decision::Deny
            );
        }

        #[test]
        fn static_analysis_capability_is_allowed() {
            // REA static tools project as FilesystemRead: read-only, no new
            // privilege beyond the agent's own file reads.
            assert_eq!(
                Policy::baseline().check(&Capability::FilesystemRead),
                Decision::Allow
            );
        }

        #[test]
        fn message_send_token_round_trip() {
            // `token()` is the channel class, not the message, so the
            // payload is not recoverable; the round trip must at least
            // land back on `MessageSend`, not `Other("message.send")`.
            assert_eq!(Capability::MessageSend("hi".into()).token(), "message.send");
            assert!(matches!(
                Capability::from_token("message.send"),
                Capability::MessageSend(_)
            ));
        }

        #[test]
        fn other_token_round_trip_distinguishes_space_and_dot() {
            assert_ne!(
                Capability::Other("a b".into()).token(),
                Capability::Other("a.b".into()).token()
            );
            for name in ["a b", "a.b", "cloudflare.write", "a%20b"] {
                let cap = Capability::Other(name.into());
                assert_eq!(Capability::from_token(&cap.token()), cap, "for {name}");
            }
            // Legacy tokens without the double prefix also parse.
            assert_eq!(
                Capability::from_token("other.cloudflare.write"),
                Capability::Other("cloudflare.write".into())
            );
        }

        #[test]
        fn agent_message_token_round_trip() {
            assert_eq!(Capability::AgentMessage.token(), "agent.message");
            assert_eq!(
                Capability::from_token("agent.message"),
                Capability::AgentMessage
            );
        }

        #[test]
        fn baseline_reads_schedules_and_approves_writes() {
            // The agent may inspect scheduled jobs; creating or removing one
            // is a standing commitment and parks for a human.
            let p = Policy::baseline();
            assert_eq!(
                p.check(&Capability::Other("schedule".into())),
                Decision::Allow
            );
            assert_eq!(
                p.check(&Capability::Other("schedule.write".into())),
                Decision::Approval
            );
            // deferred-tool discovery must not be denied as an unknown other
            assert_eq!(
                p.check(&Capability::Other("load_tools".into())),
                Decision::Allow
            );
            assert_eq!(
                Policy::read_only().check(&Capability::Other("load_tools".into())),
                Decision::Allow
            );
        }

        #[test]
        fn baseline_allows_agent_message() {
            // Messaging a peer is a coordination capability, and the baseline
            // grants it (as it already grants AgentSpawn for delegation). The
            // runtime still requires an attached profile and the Delegation tool
            // group before registering the tools.
            assert_eq!(
                Policy::baseline().check(&Capability::AgentMessage),
                Decision::Allow
            );
        }

        #[test]
        fn default_policy_denies_unlisted_agent_message() {
            // Fail-closed: a policy that never mentions AgentMessage denies it.
            assert_eq!(
                Policy::default().check(&Capability::AgentMessage),
                Decision::Deny
            );
        }
    }
}

pub mod authority {
    //! The harness's own files. No tool may read or write them, whatever the
    //! tool selection says: a config, policy or approval store the agent can
    //! edit is a permission system it can grant itself.
    //!
    //! The comparison is lexical, not canonical: these files may not exist yet,
    //! and resolving a symlink would answer for a different path than the tool
    //! will open. The caller passes the path it already confined, so `..`
    //! escapes are settled before this check.

    use std::path::{Component, Path, PathBuf};

    /// The capability token that names this authority file, or `None` when the
    /// path is ordinary project data.
    pub fn capability_for(data_dir: &Path, path: &Path) -> Option<&'static str> {
        let data_dir = normalize(data_dir);
        let path = normalize(path);
        let rel = path.strip_prefix(&data_dir).ok()?;
        let name = rel.file_name()?.to_str()?;
        // Only the data dir's own files are ours. A project file that happens
        // to be called `config.toml` belongs to the project.
        let top = rel.components().count() == 1;
        match (top, name) {
            (true, "config.toml") => Some("config.write"),
            (true, "policy.toml") => Some("policy.write"),
            (true, "memory-backend.toml") => Some("config.write"),
            (true, "invocation-approvals.json") => Some("approval.write"),
            (true, ".env") => Some("secrets.raw"),
            (true, _) if is_ledger(name) => Some("ledger.write"),
            (true, _) if is_secret(name) => Some("secrets.raw"),
            // MCP server approvals live in a subdirectory beside the server
            // declarations; they are harness state like the top-level store.
            (false, _) if rel == Path::new("mcp/.approvals.json") => Some("approval.write"),
            // Plugin directories hold code that runs as the operator, and the
            // approval that lets it run lives beside it.
            (false, _) if rel.starts_with("plugins") || rel.starts_with("extensions") => {
                Some("filesystem.authority")
            }
            _ => None,
        }
    }

    /// Whether `path` is the harness's own state. Tools refuse it outright:
    /// the capability is `Forbidden`, so this must not route through a
    /// `Policy` that a rule could widen.
    pub fn is_authority(data_dir: &Path, path: &Path) -> bool {
        capability_for(data_dir, path).is_some()
    }

    fn is_ledger(name: &str) -> bool {
        name == "ledger.db" || name.starts_with("ledger.db-")
    }

    fn is_secret(name: &str) -> bool {
        name.starts_with("secrets")
            || name.starts_with("credentials")
            || name == "gateway.env"
            || name == "logins.env"
    }

    /// Fold `.` and `..` components so two spellings of one path compare
    /// equal. Pure and lexical: it never touches the filesystem.
    fn normalize(path: &Path) -> PathBuf {
        let mut out = PathBuf::new();
        for component in path.components() {
            match component {
                Component::CurDir => {}
                Component::ParentDir => {
                    out.pop();
                }
                other => out.push(other.as_os_str()),
            }
        }
        out
    }

    /// Whether a shell command names one of the harness's own files.
    ///
    /// A shell command cannot be enumerated into the paths it will write, so
    /// this is a lexical check on its words: a word that names an authority
    /// file inside the data dir (`<data_dir>/config.toml`, ...) is refused,
    /// and so is the data dir's own shorthand, which always means ours
    /// whatever the workspace happens to be.
    ///
    /// The data dir *prefix* is not the boundary. A project or a test
    /// workspace can sit inside it, and writing there is ordinary work.
    pub fn shell_mentions_authority(data_dir: &Path, command: &str) -> bool {
        const ALIASES: [&str; 9] = [
            "$PANTHEON_DATA_DIR",
            "${PANTHEON_DATA_DIR}",
            "~/.pantheon",
            "$HOME/.pantheon",
            "${HOME}/.pantheon",
            "$XDG_DATA_HOME/pantheon",
            "${XDG_DATA_HOME}/pantheon",
            "%USERPROFILE%/.pantheon",
            "%USERPROFILE%\\.pantheon",
        ];
        // Quotes split a shell word (`"$HOME"/.pantheon`), so check the
        // aliases against the command with quotes removed as well.
        let unquoted: String = command
            .chars()
            .filter(|c| !matches!(c, '"' | '\'' | '`'))
            .collect();
        if ALIASES
            .iter()
            .any(|alias| command.contains(alias) || unquoted.contains(alias))
        {
            return true;
        }
        command
            .split(|c: char| {
                c.is_whitespace()
                    || matches!(
                        c,
                        '"' | '\'' | '`' | '=' | ';' | '|' | '&' | '(' | ')' | '<' | '>' | ','
                    )
            })
            .filter(|word| !word.is_empty())
            .any(|word| is_authority(data_dir, Path::new(word)))
    }
}

pub mod permission_mode {
    //! Permission modes: how much a tool call is trusted before it runs.
    //!
    //! This is a separate axis from [`crate::mode::AgentMode`]. AgentMode asks
    //! *what kind of work* the turn is doing (Plan vs Build) and refuses
    //! mutating tools outright. PermissionMode asks *how much scrutiny* each
    //! allowed call gets, and it can only ever relax or tighten the gate
    //! around calls the policy already permits:
    //!
    //! - [`PermissionMode::Ask`]: never auto-approve. Every capability the
    //!   policy marks `Approval` parks for a human, and the judge is not
    //!   consulted. This is the conservative default: a run parks exactly
    //!   where the deterministic policy says it should.
    //! - [`PermissionMode::Smart`]: the judge decides. When the judge returns
    //!   `Allow` for a call the policy marked `Approval`, the call runs
    //!   without parking. The judge may only escalate, never relax past the
    //!   policy: a `Deny` stays denied and a judge failure falls back to
    //!   parking.
    //! - [`PermissionMode::AllowAll`]: auto-approve every `Approval`-marked
    //!   capability. `Deny` is still `Deny` - this mode cannot grant what the
    //!   policy refuses, so a read-only policy stays read-only.
    //!
    //! The escalation ladder is the safety property: policy is the floor, the
    //! judge may move up from it, and no mode moves below it. AllowAll is the
    //! one mode that removes the human from the loop for approval-gated work,
    //! which is why it is never the default and why `Deny` remains absolute.

    use serde::{Deserialize, Serialize};

    use crate::capability::Decision;
    use crate::model::GateVerdict;

    /// How much scrutiny an approval-gated tool call gets.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
    pub enum PermissionMode {
        /// Park for a human on every approval-gated capability.
        #[default]
        Ask,
        /// Let the judge auto-approve low-risk calls; park the rest.
        Smart,
        /// Auto-approve every approval-gated capability. `Deny` still denies.
        AllowAll,
    }

    impl PermissionMode {
        /// Stable string form (`"ask"` / `"smart"` / `"allow_all"`).
        pub fn as_str(self) -> &'static str {
            match self {
                PermissionMode::Ask => "ask",
                PermissionMode::Smart => "smart",
                PermissionMode::AllowAll => "allow_all",
            }
        }

        /// Parse [`PermissionMode::as_str`] output (case-insensitive), plus
        /// the spellings a user is likely to type for each mode.
        pub fn parse(s: &str) -> Option<Self> {
            match s.trim().to_lowercase().replace('-', "_").as_str() {
                "ask" | "manual" | "default" => Some(PermissionMode::Ask),
                "smart" | "auto" | "judge" => Some(PermissionMode::Smart),
                "allow_all" | "allowall" | "allow" | "yolo" | "bypass" | "all" => {
                    Some(PermissionMode::AllowAll)
                }
                _ => None,
            }
        }

        /// One-line description for the UI.
        pub fn describe(self) -> &'static str {
            match self {
                PermissionMode::Ask => "ask: park on every approval-gated call",
                PermissionMode::Smart => "smart: the judge auto-approves low-risk calls",
                PermissionMode::AllowAll => "allow_all: auto-approve everything the policy permits",
            }
        }

        /// Resolve one approval-gated capability to a final decision.
        ///
        /// `policy_decision` is what the deterministic host policy said. This
        /// function may only relax an `Approval` into `Allow` (that is what the
        /// modes are for) and may never touch a `Deny`: no mode can grant a
        /// capability the policy refuses, so a read-only policy stays read-only
        /// in every mode.
        ///
        /// `judge_verdict` is the auxiliary judge's opinion, already produced
        /// through `AgentLoop::consult_gate_advisory` (which enforces the
        /// escalate-only ladder and falls back to `None` on any judge failure).
        /// It is only consulted in `Smart`. A `None` there means "the judge
        /// could not help", which must park rather than auto-approve.
        pub fn resolve(
            self,
            policy_decision: Decision,
            judge_verdict: Option<GateVerdict>,
        ) -> Decision {
            match policy_decision {
                // Absolute. Not even AllowAll may widen the policy.
                Decision::Deny => Decision::Deny,
                Decision::Forbidden => Decision::Forbidden,
                // Nothing to do: it already runs unattended.
                Decision::Allow => Decision::Allow,
                Decision::Approval => match self {
                    PermissionMode::Ask => Decision::Approval,
                    PermissionMode::AllowAll => Decision::Allow,
                    PermissionMode::Smart => match judge_verdict {
                        // The judge cleared it: run without parking.
                        Some(GateVerdict::Allow) => Decision::Allow,
                        // The judge wants a human, or the judge failed and the
                        // caller passed None. Both park.
                        Some(GateVerdict::NeedsApproval { .. }) | None => Decision::Approval,
                        // The judge escalated past approval to a hard deny.
                        // Honor it: the judge may move up the ladder, and Deny
                        // is up from Approval.
                        Some(GateVerdict::Deny { .. }) => Decision::Deny,
                    },
                },
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn round_trips_through_its_own_string_form() {
            for mode in [
                PermissionMode::Ask,
                PermissionMode::Smart,
                PermissionMode::AllowAll,
            ] {
                assert_eq!(PermissionMode::parse(mode.as_str()), Some(mode));
            }
        }

        #[test]
        fn accepts_the_spellings_a_user_would_type() {
            assert_eq!(PermissionMode::parse("MANUAL"), Some(PermissionMode::Ask));
            assert_eq!(
                PermissionMode::parse("  Judge "),
                Some(PermissionMode::Smart)
            );
            assert_eq!(
                PermissionMode::parse("allow-all"),
                Some(PermissionMode::AllowAll)
            );
            assert_eq!(
                PermissionMode::parse("yolo"),
                Some(PermissionMode::AllowAll)
            );
        }

        /// An unknown string must not silently become the most permissive
        /// mode. `None` forces the caller to decide, and every caller
        /// defaults to Ask.
        #[test]
        fn unknown_string_is_not_a_mode() {
            assert_eq!(PermissionMode::parse("whatever"), None);
            assert_eq!(PermissionMode::default(), PermissionMode::Ask);
        }

        /// The core safety property: Deny is absolute in every mode, and
        /// Allow is never downgraded. A read-only policy must stay read-only
        /// even under AllowAll.
        #[test]
        fn no_mode_escapes_a_policy_deny() {
            for mode in [
                PermissionMode::Ask,
                PermissionMode::Smart,
                PermissionMode::AllowAll,
            ] {
                assert_eq!(mode.resolve(Decision::Deny, None), Decision::Deny);
                // Even a judge that says "allow" cannot lift a policy deny.
                assert_eq!(
                    mode.resolve(Decision::Deny, Some(GateVerdict::Allow)),
                    Decision::Deny
                );
                // Allow stays Allow: no mode parks something already permitted.
                assert_eq!(mode.resolve(Decision::Allow, None), Decision::Allow);
            }
        }

        /// Ask is the conservative default: it parks on Approval and never
        /// consults the judge, so an unconfigured run behaves exactly as the
        /// deterministic policy alone would.
        #[test]
        fn ask_always_parks_and_ignores_the_judge() {
            assert_eq!(
                PermissionMode::Ask.resolve(Decision::Approval, None),
                Decision::Approval
            );
            assert_eq!(
                PermissionMode::Ask.resolve(Decision::Approval, Some(GateVerdict::Allow)),
                Decision::Approval
            );
        }

        #[test]
        fn allow_all_clears_approval_without_a_judge() {
            assert_eq!(
                PermissionMode::AllowAll.resolve(Decision::Approval, None),
                Decision::Allow
            );
        }

        /// Smart is the judge-backed mode. Only an explicit judge Allow runs
        /// unattended; a missing judge (None) must park, because "the judge
        /// could not be reached" is not the same as "the judge said yes".
        #[test]
        fn smart_runs_only_on_an_explicit_judge_allow() {
            assert_eq!(
                PermissionMode::Smart.resolve(Decision::Approval, Some(GateVerdict::Allow)),
                Decision::Allow
            );
            assert_eq!(
                PermissionMode::Smart.resolve(Decision::Approval, None),
                Decision::Approval,
                "a judge failure must park, never auto-approve"
            );
            assert_eq!(
                PermissionMode::Smart.resolve(
                    Decision::Approval,
                    Some(GateVerdict::NeedsApproval {
                        reason: "looks risky".into()
                    })
                ),
                Decision::Approval
            );
        }

        /// The judge may escalate past Approval to Deny; that direction is
        /// honored rather than folded back into a park.
        #[test]
        fn smart_honors_a_judge_escalation_to_deny() {
            assert_eq!(
                PermissionMode::Smart.resolve(
                    Decision::Approval,
                    Some(GateVerdict::Deny {
                        reason: "exfiltrates credentials".into()
                    })
                ),
                Decision::Deny
            );
        }
    }
}
