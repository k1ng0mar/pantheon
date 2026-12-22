pub mod agui {
    //! AG-UI wire: JSON-RPC commands + SSE frames on one seam. Commands mutate
    //! runs (send/grant/deny); frames come back keyed by run_id/thread_id.
    //! Signed generative-UI refs ride inside the frames.
    use crate::rpc::{Dispatcher, MethodHandler, RpcError};
    use pantheon_gateway::{valid_task_id, GenUiSigner};
    use serde_json::{json, Value};
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    /// AG-UI dispatcher, bound to a data dir. Registers agui.send/grant/deny/
    /// cancel/frames/sign/serve_hint + artifact.put.
    pub fn dispatcher_for(data_dir: PathBuf) -> Dispatcher {
        dispatcher_for_with_hint(data_dir, pantheon_api::config::DEFAULT_SERVE_PORT)
    }

    /// Use the real serving port: embedders get the default serve port, but a
    /// live server must pass its own or `agui.serve_hint` points clients at
    /// the dev port.
    pub fn dispatcher_for_with_hint(data_dir: PathBuf, port: u16) -> Dispatcher {
        dispatcher_for_with_hint_and_base(
            data_dir,
            port,
            format!(
                "http://{}:{port}/agui/blob",
                pantheon_api::config::DEFAULT_SERVE_HOST
            ),
        )
    }

    pub fn dispatcher_for_with_hint_and_base(
        data_dir: PathBuf,
        port: u16,
        genui_base: String,
    ) -> Dispatcher {
        dispatcher_for_with_hint_and_host(data_dir, port, genui_base, "127.0.0.1")
    }

    pub fn dispatcher_for_with_hint_and_host(
        data_dir: PathBuf,
        port: u16,
        genui_base: String,
        host: &str,
    ) -> Dispatcher {
        let d = Dispatcher::with_builtins();
        d.register(
            "agui.send",
            SendMsg {
                data_dir: data_dir.clone(),
            },
        );
        d.register(
            "agui.grant",
            Grant {
                data_dir: data_dir.clone(),
            },
        );
        d.register(
            "agui.deny",
            Deny {
                data_dir: data_dir.clone(),
            },
        );
        d.register(
            "agui.cancel",
            Cancel {
                data_dir: data_dir.clone(),
            },
        );
        d.register(
            "agui.artifact.put",
            PutArtifact {
                data_dir: data_dir.clone(),
                default_base: genui_base.clone(),
            },
        );
        d.register(
            "agui.frames",
            Frames {
                data_dir: data_dir.clone(),
            },
        );
        d.register(
            "agui.sign",
            Sign {
                data_dir: data_dir.clone(),
                default_base: genui_base.clone(),
            },
        );
        d.register(
            "agui.serve_hint",
            ServeHint {
                data_dir,
                port,
                host: host.to_string(),
            },
        );
        d
    }
    fn sup_for(dir: &Path) -> Result<crate::Supervisor, RpcError> {
        // Fresh Supervisor per RPC: 3 SQLite connections + migrations, then drop.
        // Fine for local single-user (milliseconds). Multi-user needs a pool.
        // Do NOT cache across threads as-is: ledger uses immediate txns + a Mutex.
        crate::Supervisor::open(dir.to_path_buf())
            .map_err(|e| RpcError::internal(format!("open runtime: {e}")))
    }
    /// How a turn opens its Session. `pantheon serve` sets this once so the
    /// AG-UI path gets the same provider/secrets/models as the CLI, instead of
    /// bare env vars.
    static SESSION_FACTORY: std::sync::OnceLock<crate::agui_serve::SessionFactory> =
        std::sync::OnceLock::new();

    /// Process-wide factory, installed by the CLI before the server starts.
    /// Second call is ignored, so an embedder's factory isn't overwritten.
    pub fn set_session_factory(f: crate::agui_serve::SessionFactory) {
        let _ = SESSION_FACTORY.set(f);
    }

    /// One turn at a time per run. Entries drop when nobody holds/waits, so
    /// finished runs don't pile up here.
    static TURN_LOCKS: std::sync::LazyLock<
        std::sync::Mutex<HashMap<String, Arc<std::sync::Mutex<()>>>>,
    > = std::sync::LazyLock::new(|| std::sync::Mutex::new(HashMap::new()));

    fn turn_lock_for(run_id: &str) -> Arc<std::sync::Mutex<()>> {
        let mut map = TURN_LOCKS.lock().unwrap_or_else(|e| e.into_inner());
        map.entry(run_id.to_string())
            .or_insert_with(|| Arc::new(std::sync::Mutex::new(())))
            .clone()
    }

    fn release_turn_lock(run_id: &str, lock: &Arc<std::sync::Mutex<()>>) {
        let mut map = TURN_LOCKS.lock().unwrap_or_else(|e| e.into_inner());
        // only the map + this clone left: nobody holds or waits on the lock
        if Arc::strong_count(lock) <= 2 {
            map.remove(run_id);
        }
    }

    /// Installed factory, or the env-only default for embedders/tests.
    fn session_factory_for(_dir: &PathBuf) -> Result<crate::agui_serve::SessionFactory, RpcError> {
        if let Some(f) = SESSION_FACTORY.get() {
            return Ok(Arc::clone(f));
        }
        Ok(Arc::new(|dir: &PathBuf| {
            crate::session::Session::from_env(dir.clone())
        }))
    }

    /// Declared parameter shapes for the `/agui/rpc` methods.
    ///
    /// They were hand-read with `p.get("x")`, which made every method's wire
    /// contract invisible: no single place said which fields exist, which are
    /// required, or what types they are. The structs are the contract; the
    /// caller still gets the same `field "x" is required` style message.
    ///
    /// Fields are optional unless the method cannot work without them, and
    /// unknown fields are ignored on purpose: an older client that still sends
    /// a field we dropped must keep working (forward compatibility beats a
    /// strict schema we would have to version).
    pub(crate) mod params {
        use serde::Deserialize;

        #[derive(Debug, Deserialize, Default)]
        pub struct Send {
            /// Empty is checked by the handler (same message as a missing
            /// field), so parsing "no params" must not fail first.
            #[serde(default)]
            pub text: String,
            #[serde(default)]
            pub run_id: Option<String>,
            #[serde(default)]
            pub thread_id: Option<String>,
        }

        #[derive(Debug, Deserialize)]
        pub struct Decision {
            pub run_id: String,
            pub scope: String,
        }

        #[derive(Debug, Deserialize)]
        pub struct Frames {
            pub run_id: String,
            #[serde(default)]
            pub thread_id: Option<String>,
            /// Resume cursor: only frames newer than this ledger row id.
            #[serde(default)]
            pub after: Option<i64>,
        }

        #[derive(Debug, Deserialize)]
        pub struct PutArtifact {
            pub task_id: String,
            #[serde(default)]
            pub mime: Option<String>,
            #[serde(default)]
            pub text: Option<String>,
            #[serde(default)]
            pub bytes: Option<Vec<u8>>,
        }

        #[derive(Debug, Deserialize)]
        pub struct Sign {
            pub task_id: String,
            #[serde(default)]
            pub mime: Option<String>,
            #[serde(default)]
            pub ttl_ms: Option<i64>,
        }
    }

    /// Deserialize a method's params, turning serde's wording into the message
    /// clients already parse (`field "run_id" is required`).
    pub(crate) fn typed<T: serde::de::DeserializeOwned>(p: &Value) -> Result<T, RpcError> {
        // A JSON-RPC call with omitted params arrives as `null`; treat it as an
        // empty object so "no params" and "{}" mean the same thing.
        let empty;
        let p = if p.is_null() {
            empty = Value::Object(serde_json::Map::new());
            &empty
        } else {
            p
        };
        serde_json::from_value::<T>(p.clone()).map_err(|e| {
            let msg = e.to_string();
            if let Some(field) = msg
                .strip_prefix("missing field `")
                .and_then(|rest| rest.split('`').next())
            {
                return RpcError::invalid_params(format!("field \"{field}\" is required"));
            }
            RpcError::invalid_params(msg)
        })
    }

    struct SendMsg {
        data_dir: PathBuf,
    }
    impl MethodHandler for SendMsg {
        fn call(&self, params: Option<Value>) -> Result<Value, RpcError> {
            let p = params.unwrap_or(Value::Null);
            let p: params::Send = typed(&p)?;
            let text = p.text.as_str();
            if text.is_empty() {
                return Err(RpcError::invalid_params("field \"text\" is required"));
            }
            let dir = self.data_dir.clone();
            let run_id = p.run_id.clone().unwrap_or_else(crate::new_run_id);
            let thread_id = p
                .thread_id
                .clone()
                .unwrap_or_else(|| format!("cli:{run_id}"));
            let sup = sup_for(&dir)?;
            if let Some(status) = sup
                .ledger_status(&run_id)
                .map_err(|e| RpcError::internal(e.to_string()))?
                .as_deref()
            {
                if status == "awaiting_approval" {
                    return Err(RpcError::invalid_params(format!(
                        "run {run_id} is parked on approval; grant/deny first"
                    )));
                }
                if status == "awaiting_input" {
                    let summary = sup
                        .recovery_summary(&run_id)
                        .ok()
                        .flatten()
                        .unwrap_or_else(|| "recovered after restart".into());
                    return Err(RpcError::invalid_params(format!(
                        "run {run_id} is parked after crash recovery ({summary}); resume it explicitly with `pantheon run --taskID {run_id} --resume-recovered` or discard it with `--discard-recovered`"
                    )));
                }
            }
            let factory = session_factory_for(&dir)?;
            let session =
                factory(&dir).map_err(|e| RpcError::internal(format!("open session: {e}")))?;
            crate::agui_serve::remember_thread(&dir, &run_id, &thread_id);
            let turn_id = crate::new_turn_id();
            let worker_run = run_id.clone();
            let worker_turn = turn_id.clone();
            let worker_text = text.to_string();
            let worker_lock = turn_lock_for(&worker_run);
            let worker_sup = sup.clone();
            std::thread::spawn(move || {
                // RPC already returned; this just orders the workers.
                let result = {
                    let _guard = worker_lock.lock().unwrap_or_else(|e| e.into_inner());
                    // Drain the FIFO head (same as dashboard): a message queued
                    // while the run was busy rides this turn instead of waiting
                    // for a TUI client. Peek first, pop only after the turn
                    // starts, so a failed start doesn't eat the message. The
                    // lock keeps two workers from draining the same head.
                    let drained = worker_sup
                        .queued_messages(&worker_run)
                        .unwrap_or_default()
                        .into_iter()
                        .next();
                    let turn_text = compose_turn_text(drained.as_deref(), &worker_text);
                    let outcome = session.chat_turn(&worker_run, &worker_turn, &turn_text);
                    if outcome.is_ok() && drained.is_some() {
                        let _ = worker_sup.take_queued_message(&worker_run);
                    }
                    outcome
                };
                release_turn_lock(&worker_run, &worker_lock);
                if let Err(error) = result {
                    log_warn!("agui turn {worker_turn} failed: {error}");
                }
            });
            // Admission is durable before the reply. Small bounded wait for an
            // initial replay cursor; don't couple this to model/tool completion.
            let deadline = std::time::Instant::now() + std::time::Duration::from_millis(250);
            loop {
                let entries = sup
                    .replay(&run_id)
                    .map_err(|e| RpcError::internal(e.to_string()))?;
                if entries.iter().any(|entry| {
                    matches!(
                        &entry.event,
                        pantheon_api::events::Event::TurnStarted { turn_id: id, .. } if id == &turn_id
                    )
                }) {
                    break;
                }
                if std::time::Instant::now() >= deadline {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            let entries = sup
                .replay(&run_id)
                .map_err(|e| RpcError::internal(e.to_string()))?;
            let frames = pantheon_gateway::frames_for_entries(&entries, &thread_id);
            Ok(json!({
                "run_id": run_id,
                "turn_id": turn_id,
                "thread_id": thread_id,
                "accepted": true,
                "frames": frames
            }))
        }
    }

    /// Queued head first; skip it if the client already echoed the same text
    /// (the app does that when a run looks idle). Same rule as dashboard send.
    fn compose_turn_text(drained: Option<&str>, message: &str) -> String {
        match drained {
            Some(queued) if queued != message => format!("{queued}\n\n{message}"),
            _ => message.to_string(),
        }
    }

    struct Grant {
        data_dir: PathBuf,
    }
    impl MethodHandler for Grant {
        fn call(&self, params: Option<Value>) -> Result<Value, RpcError> {
            let p = params.unwrap_or(Value::Null);
            let de: params::Decision = typed(&p)?;
            let (run_id, scope) = (de.run_id.as_str(), de.scope.as_str());
            let dir = self.data_dir.clone();
            let sup = sup_for(&dir)?;
            sup.grant(run_id, scope)
                .map_err(|e| RpcError::invalid_params(e.to_string()))?;
            Ok(json!({"run_id": run_id, "scope": scope, "granted": true}))
        }
    }
    struct Deny {
        data_dir: PathBuf,
    }
    impl MethodHandler for Deny {
        fn call(&self, params: Option<Value>) -> Result<Value, RpcError> {
            let p = params.unwrap_or(Value::Null);
            let de: params::Decision = typed(&p)?;
            let (run_id, scope) = (de.run_id.as_str(), de.scope.as_str());
            let dir = self.data_dir.clone();
            let sup = sup_for(&dir)?;
            sup.deny(run_id, scope)
                .map_err(|e| RpcError::invalid_params(e.to_string()))?;
            let run_status = sup
                .ledger_status(run_id)
                .map_err(|e| RpcError::internal(e.to_string()))?
                .unwrap_or_else(|| "unknown".into());
            Ok(json!({"run_id": run_id, "scope": scope, "denied": true, "run_status": run_status}))
        }
    }
    struct Cancel {
        data_dir: PathBuf,
    }
    impl MethodHandler for Cancel {
        fn call(&self, params: Option<Value>) -> Result<Value, RpcError> {
            let p = params.unwrap_or(Value::Null);
            let run_id = p
                .get("run_id")
                .and_then(|x| x.as_str())
                .ok_or_else(|| RpcError::invalid_params("field \"run_id\" is required"))?
                .to_string();
            let reason = p
                .get("reason")
                .and_then(|x| x.as_str())
                .unwrap_or("user requested cancel")
                .to_string();
            let dir = self.data_dir.clone();
            let sup = sup_for(&dir)?;
            // Write cancellation intent synchronously: run stops taking work.
            // Cheap ledger write.
            sup.cancel_run_intent(&run_id, &reason)
                .map_err(|e| RpcError::internal(e.to_string()))?;
            // TERM/KILL can block for the grace period per process group, so
            // do it off the HTTP thread. The lease heartbeat also watches for
            // the canceled status.
            let worker_run = run_id.clone();
            let worker_reason = reason.clone();
            let (done_tx, done_rx) = std::sync::mpsc::channel();
            let worker = std::thread::spawn(move || {
                let _ = sup.finish_cancel(&worker_run, &worker_reason);
                let _ = done_tx.send(());
            });
            // Don't wait for termination; reply as soon as intent is durable.
            // A stuck TERM escalates to KILL. Give the worker a short bounded
            // window, then hand the handle to a reaper thread that joins it
            // instead of leaking a detached thread.
            if done_rx
                .recv_timeout(std::time::Duration::from_millis(250))
                .is_ok()
            {
                let _ = worker.join();
            } else {
                let _ = std::thread::Builder::new()
                    .name("agui-cancel-reaper".into())
                    .spawn(move || {
                        let _ = worker.join();
                    });
            }
            Ok(json!({
                "run_id": run_id,
                "canceled": true,
                "terminating": true
            }))
        }
    }

    /// Upper bound on a signed `/agui/blob` URL lifetime: a day.
    const MAX_BLOB_TTL_MS: i64 = 24 * 60 * 60 * 1000;

    struct PutArtifact {
        data_dir: PathBuf,
        default_base: String,
    }
    impl MethodHandler for PutArtifact {
        fn call(&self, params: Option<Value>) -> Result<Value, RpcError> {
            let p = params.unwrap_or(Value::Null);
            let pa: params::PutArtifact = typed(&p)?;
            let task = pa.task_id.as_str();
            if !valid_task_id(task) {
                return Err(RpcError::invalid_params("bad task_id"));
            }
            let mime = pa.mime.as_deref().unwrap_or("application/octet-stream");
            let bytes = if let Some(text) = pa.text.as_deref() {
                text.as_bytes().to_vec()
            } else if let Some(array) = pa.bytes.as_deref() {
                array.to_vec()
            } else {
                return Err(RpcError::invalid_params(
                    "field \"text\" or \"bytes\" is required",
                ));
            };
            let dir = self.data_dir.clone();
            sup_for(&dir)?
                .put_artifact(task, mime, &bytes)
                .map_err(|e| RpcError::internal(e.to_string()))?;
            let Some(secret) = crate::agui_serve::genui_secret_for(&dir) else {
                return Err(RpcError::internal(
                    "genui signing not configured: set PANTHEON_GENUI_SECRET",
                ));
            };
            let base = &self.default_base;
            let r = GenUiSigner::new(base, secret).sign(task, mime, 3_600_000);
            Ok(
                json!({"task_id": r.task_id, "url": r.url, "expires_ms": r.expires_ms, "mime": r.mime}),
            )
        }
    }

    struct Frames {
        data_dir: PathBuf,
    }
    impl MethodHandler for Frames {
        fn call(&self, params: Option<Value>) -> Result<Value, RpcError> {
            let p = params.unwrap_or(Value::Null);
            let fr: params::Frames = typed(&p)?;
            let run_id = fr.run_id.as_str();
            let dir = self.data_dir.clone();
            let thread_id = fr
                .thread_id
                .clone()
                .unwrap_or_else(|| format!("cli:{run_id}"));
            let after = fr.after.unwrap_or(0);
            let sup = sup_for(&dir)?;
            let entries = sup
                .replay(run_id)
                .map_err(|e| RpcError::internal(e.to_string()))?;
            let mut frames = pantheon_gateway::frames_for_entries(&entries, &thread_id);
            frames.retain(|f| f.id > after || f.id == 0);
            let sse = pantheon_gateway::SseEncoder.frames(&frames);
            Ok(json!({"run_id": run_id, "thread_id": thread_id, "frames": frames, "sse": sse}))
        }
    }
    struct Sign {
        data_dir: PathBuf,
        default_base: String,
    }
    impl MethodHandler for Sign {
        fn call(&self, params: Option<Value>) -> Result<Value, RpcError> {
            let p = params.unwrap_or(Value::Null);
            let sg: params::Sign = typed(&p)?;
            let task = sg.task_id.as_str();
            if !valid_task_id(task) {
                return Err(RpcError::invalid_params("bad task_id"));
            }
            let mime = sg.mime.as_deref().unwrap_or("application/octet-stream");
            let ttl = sg.ttl_ms.unwrap_or(3_600_000);
            if ttl <= 0 {
                return Err(RpcError::invalid_params("ttl_ms must be positive"));
            }
            if ttl > MAX_BLOB_TTL_MS {
                return Err(RpcError::invalid_params(
                    "ttl_ms must not exceed 86400000 (24h)",
                ));
            }
            let base = self.default_base.clone();
            let Some(secret) = crate::agui_serve::genui_secret_for(&self.data_dir) else {
                return Err(RpcError::internal(
                    "genui signing not configured: set PANTHEON_GENUI_SECRET",
                ));
            };
            let signer = pantheon_gateway::GenUiSigner::new(base, secret);
            let r = signer.sign(task, mime, ttl);
            Ok(
                json!({"task_id": r.task_id, "url": r.url, "expires_ms": r.expires_ms, "mime": r.mime}),
            )
        }
    }
    struct ServeHint {
        data_dir: PathBuf,
        port: u16,
        host: String,
    }
    impl MethodHandler for ServeHint {
        fn call(&self, _params: Option<Value>) -> Result<Value, RpcError> {
            let port = self.port;
            let host = match self.host.as_str() {
                "0.0.0.0" | "" => "127.0.0.1",
                "[::]" | "::" => "[::1]",
                "::1" => "[::1]",
                host => host,
            };
            let _ = &self.data_dir;
            Ok(json!({
                "sse": format!("http://{host}:{port}/agui/stream"),
                "rpc": format!("http://{host}:{port}/agui/rpc"),
            }))
        }
    }

    #[cfg(test)]
    mod agui_queue_tests {
        use super::compose_turn_text;

        #[test]
        fn queue_head_rides_first() {
            assert_eq!(
                compose_turn_text(Some("first"), "second"),
                "first\n\nsecond"
            );
        }

        #[test]
        fn echoed_head_is_not_duplicated() {
            assert_eq!(compose_turn_text(Some("same"), "same"), "same");
        }

        #[test]
        fn empty_queue_leaves_message_alone() {
            assert_eq!(compose_turn_text(None, "hello"), "hello");
        }
    }
}

pub mod agui_serve {
    //! AG-UI routes, mounted on the gateway's single HTTP serve surface.
    //!
    //! This module owns the pure AG-UI handler logic; the gateway's
    //! `pantheon_gateway::http` server owns the socket, the accept loop, and
    //! the auth/origin layer. Routes:
    //! - `GET /`, `/agui`, `/agui/` - the token-injected web client
    //! - `GET /agui/stream` - SSE replay + 25 s long-poll, connection-close
    //!   terminated (non-chunked), delivered as `Response::RawStream`
    //! - `POST /agui/rpc` - JSON-RPC
    //! - `GET /agui/blob/<task>` - signed generative-UI bytes
    //! - `GET /agui/health` - `{"ok":true}`
    //! - `POST /agui/voice/transcribe`, `POST /agui/voice/speak` - speech edge
    //! - `GET /agui/voice/live` - websocket takeover into live-voice mode
    //!
    //! Operating notes:
    //! - Every RPC method opens a fresh `Supervisor` (3 SQLite connections +
    //!   migrations) and drops it. Milliseconds for a local single-user
    //!   server; a multi-user server needs a SupervisorPool (not built).
    //! - SSE streams poll the ledger every 500 ms for 25 s max, then close.
    //!   Terminal runs (completed/failed/canceled) close early; an
    //!   awaiting_approval run stays open for the window and the WEB CLIENT
    //!   is expected to reconnect (Last-Event-ID / ?after= supported).
    use pantheon_gateway::http::{AuthGroup, HttpMount, Request, Response};
    use pantheon_gateway::{
        frames_for_entries, live_voice, parse_last_event_id, valid_task_id,
        voice::{VoiceEdge, SPEAK_PATH, TRANSCRIBE_PATH},
        GenUiSigner, SseEncoder, UiFrame, UiFrameKind,
    };
    use std::collections::HashMap;
    use std::io::Write;
    use std::net::TcpStream;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    #[derive(Debug, Clone)]
    pub struct AguiServeConfig {
        pub data_dir: PathBuf,
        pub host: String,
        pub port: u16,
        pub genui_base: String,
        /// Bearer token for every /agui route except /agui/health. Enforced by
        /// the gateway's auth layer (`AuthGroup::Agui`): `Authorization: Bearer`,
        /// `X-Pantheon-Token`, or the session cookie (EventSource and
        /// WebSocket clients cannot set headers, but the browser sends the
        /// cookie automatically). `None` means the embedder authenticates some
        /// other way; the gateway mints the token.
        pub auth_token: Option<String>,
        /// Speech edge for the mobile app (`/agui/voice/*`), built from the
        /// `[tools]` voice toggle and the `[stt]` / `[tts]` config sections.
        /// Disabled or unset sections make the routes 400 with
        /// `voice_not_configured` rather than failing silently.
        pub voice: VoiceEdge,
        /// Live voice mode (`GET /agui/voice/live`): `[voice]` limits plus the
        /// VoicePipes double-gated STT/TTS backends. The per-session gate
        /// (`LiveVoiceConfig::gate`) decides refusal - a disabled config
        /// refuses every session with an `error` + `end` frame pair, never a
        /// silent hang.
        pub live_voice: Arc<live_voice::LiveVoiceConfig>,
    }

    /// Opens a Session for one turn. Installed by `pantheon serve` through
    /// `agui::set_session_factory` rather than threaded through every
    /// constructor, so this crate does not depend on pantheon-tui, which owns
    /// config.toml and the key-name conventions.
    pub type SessionFactory = std::sync::Arc<
        dyn Fn(&PathBuf) -> Result<crate::session::Session, pantheon_api::error::PantheonError>
            + Send
            + Sync,
    >;

    impl AguiServeConfig {
        fn effective_genui_base(&self) -> String {
            self.genui_base
                .replace("http://0.0.0.0", "http://127.0.0.1")
                .replace("http://[::]", "http://[::1]")
        }
        pub fn signer(&self) -> Option<GenUiSigner> {
            genui_secret_for(&self.data_dir)
                .map(|secret| GenUiSigner::new(self.effective_genui_base(), secret))
        }
        pub fn dispatcher(&self) -> crate::rpc::Dispatcher {
            crate::agui::dispatcher_for_with_hint_and_host(
                self.data_dir.clone(),
                self.port,
                self.effective_genui_base(),
                &self.host,
            )
        }
    }
    pub const WEB_UI: &str = r##"<!doctype html>
    <meta charset="utf-8">
    <title>Pantheon AG-UI</title>
    <style>
    body{font:16px system-ui,sans-serif;max-width:900px;margin:2rem auto;padding:0 1rem}#log{white-space:pre-wrap;border:1px solid #ddd;padding:1rem;min-height:18rem}button{padding:.45rem .8rem;margin:.2rem}
    #voice{position:fixed;inset:0;background:rgba(0,0,0,.88);display:flex;align-items:center;justify-content:center;z-index:10}
    #voice[hidden]{display:none}
    #voice-card{display:flex;flex-direction:column;align-items:center;gap:.75rem;background:#1e1e1e;color:#eee;padding:1.5rem;border-radius:1rem;width:min(92vw,420px)}
    #voice-status{font-size:.95rem;color:#bbb;min-height:1.4em;text-align:center}
    #voice-meter{width:100%;height:24px;background:#121212;border-radius:.4rem}
    #voice-transcript{width:100%;max-height:28vh;overflow:auto;font-size:.9rem;white-space:pre-wrap;border-top:1px solid #333;padding-top:.5rem;min-height:4rem}
    #voice-transcript .who{color:#888}
    #voice-mic{width:96px;height:96px;border-radius:50%;font-size:2.5rem;background:#2a2a2a;border:2px solid #555;cursor:pointer;color:#fff}
    #voice-mic:disabled{opacity:.35;cursor:default}
    #voice-mic.on{background:#a31621;border-color:#ff6b6b}
    #voice-miclabel{font-size:.85rem;color:#bbb}
    #voice-end{background:#333;color:#fff;border:1px solid #555;border-radius:.5rem}
    </style>
    <h1>Pantheon</h1>
    <form id="send"><input id="text" required placeholder="Ask something" style="width:70%"><button>Send</button></form>
    <button id="cancel" disabled>Cancel run</button><button id="live">Live</button><div id="actions"></div><pre id="log"></pre>
    <div id="voice" hidden>
    <div id="voice-card">
    <div id="voice-status">Connecting...</div>
    <canvas id="voice-meter" width="280" height="24"></canvas>
    <div id="voice-transcript"></div>
    <button id="voice-mic" disabled>🎤</button>
    <div id="voice-miclabel">Tap to talk</div>
    <button id="voice-end">End</button>
    </div>
    </div>
    <script>
    const $=s=>document.querySelector(s), log=s=>{$('#log').textContent+=s+'\n'};
    let rpcId=1, run='', thread='', cursor=0, es;
    const TOKEN=__PANTHEON_TOKEN__;
    async function rpc(method,params={}){let r=await fetch('/agui/rpc',{method:'POST',headers:{'content-type':'application/json','x-pantheon-token':TOKEN},body:JSON.stringify({jsonrpc:'2.0',id:rpcId++,method,params})});let j=await r.json();if(j.error)throw Error(j.error.message);return j.result}
    function showActions(f){if(f.name!=='requested')return;const actions=$('#actions');actions.innerHTML='';for(const [label,answer] of [['Grant','grant'],['Deny','deny']]){const b=document.createElement('button');b.textContent=label;b.onclick=async()=>{try{await rpc('agui.'+answer,{run_id:run,scope:f.text});actions.innerHTML=''}catch(e){log(e.message)}};actions.appendChild(b)}}
    function openStream(){if(es)es.close();es=new EventSource('/agui/stream?run='+encodeURIComponent(run)+'&thread='+encodeURIComponent(thread)+'&after='+cursor);for(const kind of ['run','text','tool','state','genui'])es.addEventListener(kind,e=>{const f=JSON.parse(e.data);cursor=Math.max(cursor,f.id||0);log(kind+': '+f.text)});es.addEventListener('approval',e=>showActions(JSON.parse(e.data)))}
    $('#cancel').onclick=async()=>{if(!run)return;try{await rpc('agui.cancel',{run_id:run});$('#cancel').disabled=true;log('run canceled')}catch(e){log(e.message)}};
    $('#send').onsubmit=async e=>{e.preventDefault();const text=$('#text').value;$('#text').value='';try{const r=await rpc('agui.send',run?{run_id:run,text}:{text});run=r.run_id;thread=r.thread_id;$('#cancel').disabled=false;openStream()}catch(e){log(e.message)}};
    /* Live voice mode: WS /agui/voice/live. Client -> server: text {start,end,stop}
       frames and binary 16 kHz mono 16-bit PCM chunks (~100 ms). Server -> client:
       ready, transcript, reply_text, binary PCM reply, audio_end, busy,
       approval_needed, error, end, interrupted, call_ended. Reply audio is
       buffered and played on audio_end (simpler and more reliable than gapless
       chunk chaining). Barge-in: tapping the mic during a reply sends start,
       the server aborts the turn and answers interrupted. */
    let lv={ws:null,ctx:null,stream:null,analyser:null,proc:null,zero:null,recording:false,busy:false,pending:null,playbackChunks:[],meterTimer:null,closed:false};
    const lvEl=s=>document.querySelector(s);
    function lvMsg(who,text){const t=lvEl('#voice-transcript');const d=document.createElement('div');const w=document.createElement('span');w.className='who';w.textContent=who+': ';d.appendChild(w);d.appendChild(document.createTextNode(text));t.appendChild(d);t.scrollTop=t.scrollHeight}
    function lvStatus(s){lvEl('#voice-status').textContent=s}
    function lvSend(o){if(lv.ws&&lv.ws.readyState===1)lv.ws.send(JSON.stringify(o))}
    function lvSetBusy(b){lv.busy=b;const m=lvEl('#voice-mic');if(!lv.closed)m.disabled=false;if(lv.recording===false)lvStatus(b?'Agent is replying - tap the mic to interrupt':'Tap the mic to talk')}
    function lvEmitPCM(samples){
      let buf;
      if(lv.pending.length){const m=new Float32Array(lv.pending.length+samples.length);m.set(lv.pending);m.set(samples,lv.pending.length);buf=m}else buf=samples;
      const CH=1600;let off=0;
      while(buf.length-off>=CH){
        const pcm=new Int16Array(CH);
        for(let i=0;i<CH;i++){let v=buf[off+i];v=v>1?1:v<-1?-1:v;pcm[i]=v<0?v*32768:v*32767}
        if(lv.ws&&lv.ws.readyState===1)lv.ws.send(pcm.buffer);
        off+=CH;
      }
      lv.pending=off?buf.slice(off):buf;
    }
    function lvMeterLoop(){
      const c=lvEl('#voice-meter'),g=c.getContext('2d');
      const data=new Uint8Array(lv.analyser.fftSize);
      (function tick(){
        if(lv.closed)return;
        lv.analyser.getByteTimeDomainData(data);
        let peak=0;
        for(let i=0;i<data.length;i+=4){const v=Math.abs(data[i]-128)/128;if(v>peak)peak=v}
        g.clearRect(0,0,c.width,c.height);
        g.fillStyle=peak>0.6?'#e5484d':'#3fb950';
        g.fillRect(0,0,c.width*Math.min(1,peak*1.5),c.height);
        lv.meterTimer=requestAnimationFrame(tick);
      })();
    }
    function lvPlayQueued(){
      const chunks=lv.playbackChunks;lv.playbackChunks=[];
      if(!chunks.length||!lv.ctx)return;
      let total=0;for(const c of chunks)total+=c.length;
      const buf=lv.ctx.createBuffer(1,total,16000),ch=buf.getChannelData(0);
      let off=0;
      for(const c of chunks){for(let i=0;i<c.length;i++)ch[off+i]=c[i]/32768;off+=c.length}
      const src=lv.ctx.createBufferSource();src.buffer=buf;src.connect(lv.ctx.destination);src.start();
    }
    function lvClose(msg){
      if(lv.closed)return;lv.closed=true;
      if(msg)lvStatus(msg);
      if(lv.recording){lv.recording=false;try{lvSend({type:'end'})}catch(e){}}
      try{lvSend({type:'stop'})}catch(e){}
      try{if(lv.ws)lv.ws.close()}catch(e){}
      if(lv.meterTimer)cancelAnimationFrame(lv.meterTimer);
      try{if(lv.proc)lv.proc.disconnect()}catch(e){}
      try{if(lv.zero)lv.zero.disconnect()}catch(e){}
      try{if(lv.analyser)lv.analyser.disconnect()}catch(e){}
      if(lv.stream)lv.stream.getTracks().forEach(t=>t.stop());
      if(lv.ctx)lv.ctx.close().catch(()=>{});
      lv={ws:null,ctx:null,stream:null,analyser:null,proc:null,zero:null,recording:false,busy:false,pending:null,playbackChunks:[],meterTimer:null,closed:true};
      setTimeout(()=>{lvEl('#voice').hidden=true},msg?1800:0);
    }
    function lvOnMsg(e){
      if(typeof e.data!=='string'){if(e.data instanceof ArrayBuffer)lv.playbackChunks.push(new Int16Array(e.data));return}
      let f;try{f=JSON.parse(e.data)}catch(err){return}
      const m=lvEl('#voice-mic');
      switch(f.type){
        case 'ready':lvStatus('Ready - tap the mic to talk');if(!lv.closed)m.disabled=false;break;
        case 'transcript':if(f.final&&f.text)lvMsg('You',f.text);break;
        case 'reply_text':if(f.text)lvMsg('Agent',f.text);break;
        case 'audio_end':lvPlayQueued();lvSetBusy(false);break;
        case 'busy':lvSetBusy(true);break;
        case 'interrupted':lv.playbackChunks=[];lvSetBusy(false);lvStatus('Listening...');break;
        case 'call_ended':lvStatus('Call ended');break;
        case 'approval_needed':lvMsg('System','Approval needed - answer it in the text chat, then End this call.');m.disabled=true;lvStatus('Paused for approval');break;
        case 'error':lvClose('Error: '+(f.code||'unknown'));break;
        case 'end':lvClose('Session ended by server');break;
      }
    }
    async function lvStart(){
      if(lv.ws&&lv.ws.readyState<2)return; // a session is already up or connecting
      lv.closed=false;lv.recording=false;lv.busy=false;lv.pending=new Float32Array(0);lv.playbackChunks=[];
      lvEl('#voice-transcript').innerHTML='';
      const m=lvEl('#voice-mic');m.disabled=true;m.classList.remove('on');
      lvEl('#voice-miclabel').textContent='Tap to talk';
      lvEl('#voice').hidden=false;lvStatus('Connecting...');
      const proto=location.protocol==='https:'?'wss:':'ws:';
      const ws=new WebSocket(proto+'//'+location.host+'/agui/voice/live');
      lv.ws=ws;ws.binaryType='arraybuffer';
      ws.onerror=()=>{if(!lv.closed)lvClose('Connection failed')};
      ws.onclose=()=>{if(!lv.closed)lvClose('Connection closed')};
      ws.onmessage=e=>lvOnMsg(e);
      try{
        lv.stream=await navigator.mediaDevices.getUserMedia({audio:true});
      }catch(e){lvClose('Microphone unavailable');return}
      if(lv.closed)return;
      const ctx=new (window.AudioContext||window.webkitAudioContext)();
      lv.ctx=ctx;ctx.resume().catch(()=>{});
      const src=ctx.createMediaStreamSource(lv.stream);
      lv.analyser=ctx.createAnalyser();lv.analyser.fftSize=2048;src.connect(lv.analyser);
      lv.proc=ctx.createScriptProcessor(4096,1,1);
      lv.zero=ctx.createGain();lv.zero.gain.value=0; // keep the ScriptProcessor alive without feedback
      lv.proc.connect(lv.zero);lv.zero.connect(ctx.destination);
      const ratio=ctx.sampleRate/16000;
      lv.proc.onaudioprocess=ev=>{
        if(lv.recording&&!lv.closed){
          const inb=ev.inputBuffer.getChannelData(0),n=Math.floor(inb.length/ratio);
          const out=new Float32Array(n);
          for(let i=0;i<n;i++){
            const s0=Math.floor(i*ratio),s1=Math.min(Math.floor((i+1)*ratio),inb.length);
            let acc=0;for(let j=s0;j<s1;j++)acc+=inb[j];
            out[i]=s1>s0?acc/(s1-s0):0;
          }
          lvEmitPCM(out);
        }
      };
      src.connect(lv.proc);
      lvMeterLoop();
    }
    lvEl('#live').onclick=()=>lvStart();
    lvEl('#voice-end').onclick=()=>lvClose('');
    lvEl('#voice-mic').onclick=()=>{
      if(lv.closed||!lv.ws||lv.ws.readyState!==1)return;
      const m=lvEl('#voice-mic');
      if(!lv.recording){
        lv.recording=true;lvSend({type:'start'});
        m.classList.add('on');lvEl('#voice-miclabel').textContent='Tap to stop';lvStatus('Listening...');
      }else{
        lv.recording=false;lvSend({type:'end'});
        m.classList.remove('on');lvEl('#voice-miclabel').textContent='Tap to talk';lvSetBusy(true);
      }
    };
    </script>"##;

    /// Pure: inject `token` into the served page as a JS string literal.
    /// serde_json produces the quoted literal (escaping quotes, backslashes,
    /// control chars); `<` is additionally escaped as `\u003c` so a token can
    /// never contain a literal `</script>` that would break out of the script
    /// block.
    fn inject_token(page: &str, token: Option<&str>) -> String {
        let lit = serde_json::to_string(token.unwrap_or("")).unwrap_or_else(|_| "\"\"".into());
        let lit = lit.replace('<', "\\u003c");
        page.replace("__PANTHEON_TOKEN__", &lit)
    }
    fn thread_for(data_dir: &Path, run_id: &str, fallback: &str) -> String {
        if !fallback.is_empty() {
            return fallback.to_string();
        }
        let p = data_dir.join("threads.json");
        if let Ok(raw) = std::fs::read_to_string(&p) {
            if let Ok(map) = serde_json::from_str::<HashMap<String, String>>(&raw) {
                if let Some(t) = map.get(run_id) {
                    return t.clone();
                }
            }
        }
        format!("cli:{run_id}")
    }
    /// Serializes the threads.json read-modify-write: two concurrent
    /// agui.send calls (different runs) must not lose each other's entries.
    pub static THREADS_LOCK: std::sync::LazyLock<std::sync::Mutex<()>> =
        std::sync::LazyLock::new(|| std::sync::Mutex::new(()));

    pub fn remember_thread(data_dir: &PathBuf, run_id: &str, thread_id: &str) {
        let _guard = THREADS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let p = data_dir.join("threads.json");
        let mut map: HashMap<String, String> = std::fs::read_to_string(&p)
            .ok()
            .and_then(|r| serde_json::from_str(&r).ok())
            .unwrap_or_default();
        map.insert(run_id.to_string(), thread_id.to_string());
        if let Ok(raw) = serde_json::to_string(&map) {
            let _ = std::fs::create_dir_all(data_dir);
            let _ = std::fs::write(&p, raw);
        }
    }
    pub fn snapshot_frames(
        data_dir: &Path,
        run_id: &str,
        thread: &str,
        after: i64,
    ) -> Vec<UiFrame> {
        let sup = match crate::Supervisor::open(data_dir.to_path_buf()) {
            Ok(s) => s,
            Err(_) => return vec![],
        };
        let entries = sup.replay(run_id).unwrap_or_default();
        let thread_id = thread_for(data_dir, run_id, thread);
        let mut frames = frames_for_entries(&entries, &thread_id);
        frames.retain(|f| f.id > after || f.id == 0);
        frames
    }
    fn route_is(path: &str, route: &str) -> bool {
        path == route || path.starts_with(&format!("{route}?"))
    }
    /// Case-insensitive header lookup: the gateway parser stores header names as
    /// received.
    fn header<'a>(headers: &'a HashMap<String, String>, name: &str) -> Option<&'a str> {
        headers
            .iter()
            .find_map(|(k, v)| k.eq_ignore_ascii_case(name).then_some(v.as_str()))
    }
    /// The SSE replay + 25 s long-poll, connection-close terminated. Runs as
    /// the `Response::RawStream` closure: the gateway writes the 200 head
    /// first, then calls this, then closes the connection. The wire behavior is
    /// non-chunked, with no trailing framing.
    /// Callers must reject an empty `run` query before building the stream
    /// (the 400 for a missing `?run=` is a buffered response, not a stream).
    fn handle_stream(
        stream: &TcpStream,
        cfg: &AguiServeConfig,
        query: &HashMap<String, String>,
        headers: &HashMap<String, String>,
    ) {
        let run_id = query.get("run").cloned().unwrap_or_default();
        let thread = query.get("thread").cloned().unwrap_or_default();
        let mut after: i64 = query.get("after").and_then(|v| v.parse().ok()).unwrap_or(0);
        if after == 0 {
            if let Some(h) = header(headers, "last-event-id") {
                if let Some(n) = parse_last_event_id(h) {
                    after = n;
                }
            }
        }
        let enc = SseEncoder;
        let mut s = stream;
        let _ = s.write_all(enc.head().as_bytes());
        let mut sent = after;
        for f in snapshot_frames(&cfg.data_dir, &run_id, &thread, after) {
            if f.id > sent {
                sent = f.id;
            }
            let _ = s.write_all(enc.frame(&f).as_bytes());
        }
        let _ = s.flush();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(25);
        let _ = s.set_write_timeout(Some(std::time::Duration::from_secs(5)));
        while std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(500));
            let fresh = snapshot_frames(&cfg.data_dir, &run_id, &thread, sent);
            let mut progressed = false;
            for f in fresh {
                if f.id == 0 {
                    continue;
                }
                if f.id > sent {
                    sent = f.id;
                    progressed = true;
                    if s.write_all(enc.frame(&f).as_bytes()).is_err() {
                        return;
                    }
                }
            }
            if progressed && s.flush().is_err() {
                return;
            }
            if let Ok(sup) = crate::Supervisor::open(cfg.data_dir.clone()) {
                if let Ok(Some(s)) = sup.ledger_status(&run_id) {
                    if s == "completed" || s == "failed" || s == "canceled" {
                        break;
                    }
                }
            }
        }
    }
    fn json(status: u16, body: &[u8]) -> Response {
        Response::Buffered {
            status,
            content_type: "application/json",
            body: body.to_vec(),
            extra_headers: Vec::new(),
        }
    }
    fn handle_rpc(cfg: &AguiServeConfig, body: &str, key: Option<&str>) -> Response {
        let key = key.map(str::trim).filter(|k| !k.is_empty());
        let fingerprint = key.map(|_| fingerprint_of(body));
        if let (Some(k), Some(fp)) = (key, fingerprint) {
            match idempotency::lookup(k, fp) {
                idempotency::Lookup::Replay(body) => {
                    return Response::Buffered {
                        status: 200,
                        content_type: "application/json",
                        body,
                        extra_headers: vec![("Idempotency-Replayed", "true".to_string())],
                    };
                }
                idempotency::Lookup::Mismatch => {
                    return json(
                        409,
                        br#"{"error":{"code":-32600,"message":"Idempotency-Key was already used with different parameters"}}"#,
                    );
                }
                idempotency::Lookup::Miss => {}
            }
        }
        let d = cfg.dispatcher();
        let mut out = Vec::new();
        let mut failed = false;
        for resp in d.handle_line(body.trim()) {
            if resp.error.is_some() {
                failed = true;
            }
            out.push(serde_json::to_string(&resp).unwrap_or_else(|_| "{}".into()));
        }
        let joined = out.join("\n");
        // Only a clean answer is worth replaying: caching a provider timeout
        // would make the retry fail forever with the first attempt's error.
        if let (Some(k), Some(fp)) = (key, fingerprint) {
            if !failed {
                idempotency::store(k, fp, joined.as_bytes());
            }
        }
        json(200, joined.as_bytes())
    }

    /// Stable fingerprint of one RPC body: the method plus its params, without
    /// trusting the client's JSON-RPC `id` (a retry reuses the key but may
    /// renumber). Falls back to the raw body when it is not valid JSON.
    fn fingerprint_of(body: &str) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        match serde_json::from_str::<serde_json::Value>(body) {
            Ok(v) => {
                v.get("method").map(|m| m.to_string()).hash(&mut h);
                v.get("params").map(|p| p.to_string()).hash(&mut h);
            }
            Err(_) => body.hash(&mut h),
        }
        h.finish()
    }

    /// Request idempotency for `/agui/rpc`.
    ///
    /// A client that times out and retries `agui.send` used to start a second
    /// turn: the RPC is side-effecting and had no dedupe. A caller may now send
    /// `Idempotency-Key: <opaque>`; a repeat of the same method+params within
    /// the TTL replays the recorded answer instead of running the call again,
    /// and reusing a key for different parameters is refused rather than
    /// silently answering the wrong request.
    mod idempotency {
        use std::collections::HashMap;
        use std::sync::{Mutex, OnceLock};
        use std::time::{Duration, Instant};

        pub(super) const TTL: Duration = Duration::from_secs(600);
        const MAX_ENTRIES: usize = 512;

        struct Entry {
            fingerprint: u64,
            body: Vec<u8>,
            at: Instant,
        }

        fn cache() -> &'static Mutex<HashMap<String, Entry>> {
            static CACHE: OnceLock<Mutex<HashMap<String, Entry>>> = OnceLock::new();
            CACHE.get_or_init(|| Mutex::new(HashMap::new()))
        }

        pub(super) enum Lookup {
            Miss,
            Replay(Vec<u8>),
            Mismatch,
        }

        pub(super) fn lookup(key: &str, fingerprint: u64) -> Lookup {
            let mut map = cache().lock().unwrap_or_else(|e| e.into_inner());
            match map.get(key) {
                Some(e) if e.at.elapsed() > TTL => {
                    map.remove(key);
                    Lookup::Miss
                }
                Some(e) if e.fingerprint != fingerprint => Lookup::Mismatch,
                Some(e) => Lookup::Replay(e.body.clone()),
                None => Lookup::Miss,
            }
        }

        pub(super) fn store(key: &str, fingerprint: u64, body: &[u8]) {
            let mut map = cache().lock().unwrap_or_else(|e| e.into_inner());
            if map.len() >= MAX_ENTRIES {
                // Expired entries first, then the oldest live one: bounded
                // memory matters more than a perfect eviction policy here.
                map.retain(|_, e| e.at.elapsed() <= TTL);
                if map.len() >= MAX_ENTRIES {
                    if let Some(oldest) =
                        map.iter().min_by_key(|(_, e)| e.at).map(|(k, _)| k.clone())
                    {
                        map.remove(&oldest);
                    }
                }
            }
            map.insert(
                key.to_string(),
                Entry {
                    fingerprint,
                    body: body.to_vec(),
                    at: Instant::now(),
                },
            );
        }
    }
    #[cfg(test)]
    mod typed_params_tests {
        use crate::control_group::agui::params::{Decision, Frames, PutArtifact, Send, Sign};
        use crate::control_group::agui::typed;
        use serde_json::json;

        #[test]
        fn a_missing_required_field_keeps_the_message_clients_parse() {
            let e = typed::<Decision>(&json!({"scope": "shell.execute"})).unwrap_err();
            let msg = e.message.clone();
            assert!(msg.contains("run_id"), "{msg}");
            assert!(msg.contains("is required"), "{msg}");
        }

        #[test]
        fn unknown_fields_are_ignored_so_older_clients_keep_working() {
            let p: Decision = typed(&json!({
                "run_id": "run_1", "scope": "shell", "extra_from_an_old_client": true
            }))
            .unwrap();
            assert_eq!(p.run_id, "run_1");
            let s: Send = typed(&json!({"text": "hi", "attachment": [1, 2]})).unwrap();
            assert_eq!(s.text, "hi");
            assert!(s.run_id.is_none());
        }

        #[test]
        fn a_wrong_type_is_refused_without_panicking() {
            assert!(typed::<Frames>(&json!({"run_id": 7})).is_err());
            assert!(typed::<Sign>(&json!({"task_id": ["x"]})).is_err());
            // A byte outside 0..255 cannot sneak into a Vec<u8>.
            assert!(typed::<PutArtifact>(&json!({"task_id": "t", "bytes": [1, 300]})).is_err());
        }

        #[test]
        fn absent_params_are_treated_as_an_empty_object() {
            let s: Send = typed(&serde_json::Value::Null).unwrap();
            assert!(s.text.is_empty());
            let f: Frames = typed(&json!({"run_id": "r"})).unwrap();
            assert_eq!(f.after, None);
        }
    }

    #[cfg(test)]
    mod idempotency_tests {
        use super::fingerprint_of;
        use super::idempotency::{lookup, store, Lookup, TTL};

        #[test]
        fn fingerprint_ignores_the_jsonrpc_id_but_not_the_params() {
            let a = fingerprint_of(
                r#"{"jsonrpc":"2.0","id":1,"method":"agui.send","params":{"text":"hi"}}"#,
            );
            let b = fingerprint_of(
                r#"{"jsonrpc":"2.0","id":9,"method":"agui.send","params":{"text":"hi"}}"#,
            );
            let c = fingerprint_of(
                r#"{"jsonrpc":"2.0","id":9,"method":"agui.send","params":{"text":"bye"}}"#,
            );
            assert_eq!(a, b, "a retry renumbers the id and must still match");
            assert_ne!(a, c, "different params are a different request");
        }

        #[test]
        fn same_key_and_params_replays_the_first_answer() {
            let key = "idem-test-replay";
            assert!(matches!(lookup(key, 42), Lookup::Miss));
            store(key, 42, b"{\"result\":\"ok\"}");
            match lookup(key, 42) {
                Lookup::Replay(body) => assert_eq!(body, b"{\"result\":\"ok\"}"),
                _ => panic!("a stored answer must replay"),
            }
        }

        #[test]
        fn reused_key_with_different_params_is_a_mismatch() {
            let key = "idem-test-mismatch";
            store(key, 1, b"{}");
            assert!(matches!(lookup(key, 2), Lookup::Mismatch));
        }

        #[test]
        fn unknown_key_is_a_miss_and_ttl_is_ten_minutes() {
            assert!(matches!(lookup("idem-test-absent", 1), Lookup::Miss));
            assert_eq!(TTL.as_secs(), 600);
        }
    }

    /// `Response::Buffered` needs a `&'static str` content type; artifact mimes
    /// are caller-supplied at `put_artifact` time, so map only a fixed
    /// allowlist of inert media types to static literals and fall back to
    /// octet-stream. Nothing caller-supplied is ever served as HTML/JS/SVG.
    fn blob_content_type(mime: &str) -> &'static str {
        let base = mime
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        match base.as_str() {
            "text/plain" => "text/plain",
            "text/markdown" => "text/markdown",
            "text/csv" => "text/csv",
            "application/json" => "application/json",
            "image/png" => "image/png",
            "image/jpeg" | "image/jpg" => "image/jpeg",
            "image/gif" => "image/gif",
            "image/webp" => "image/webp",
            "image/avif" => "image/avif",
            "image/bmp" => "image/bmp",
            "audio/mpeg" | "audio/mp3" => "audio/mpeg",
            "audio/wav" | "audio/x-wav" | "audio/wave" => "audio/wav",
            "audio/ogg" => "audio/ogg",
            "audio/webm" => "audio/webm",
            "audio/mp4" | "audio/m4a" | "audio/x-m4a" => "audio/mp4",
            "audio/flac" | "audio/x-flac" => "audio/flac",
            "video/mp4" => "video/mp4",
            "video/webm" => "video/webm",
            "video/quicktime" => "video/quicktime",
            "application/pdf" => "application/pdf",
            _ => "application/octet-stream",
        }
    }
    /// GenUI signing secret from the environment: `PANTHEON_GENUI_SECRET`
    /// when set and non-empty, else `None`. There is deliberately no
    /// hardcoded default: a public default let anyone holding a dashboard
    /// token forge signatures for arbitrary task ids and read other runs'
    /// artifacts. Prefer [`genui_secret_for`], which falls back to a
    /// generated, persisted secret; this env-only form exists for callers
    /// with no data dir, where the fallback cannot live.
    pub fn genui_secret() -> Option<Vec<u8>> {
        std::env::var("PANTHEON_GENUI_SECRET")
            .ok()
            .map(|s| s.into_bytes())
            .filter(|b| !b.iter().all(|c| c.is_ascii_whitespace()) && !b.is_empty())
    }

    /// File holding a generated GenUI secret inside the data dir.
    const GENUI_SECRET_FILE: &str = "genui-secret";

    /// Whether the first-run generation warning has already been emitted
    /// in this process, so a fresh install warns once, not once per call.
    static GENUI_GENERATED_WARNED: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);

    /// GenUI signing secret, resolved in order: `PANTHEON_GENUI_SECRET`
    /// when set, else the persisted secret in `<data_dir>/genui-secret`,
    /// else a freshly generated random 256-bit secret persisted there
    /// with 0600 permissions and a one-time warning. Generation failure
    /// (e.g. an unwritable data dir) returns `None` - fail closed, no
    /// signing and no verification - and callers report the env var as
    /// the remedy. The persisted secret is never a public constant: it is
    /// random per install and readable only by the owner.
    pub fn genui_secret_for(data_dir: &Path) -> Option<Vec<u8>> {
        if let Some(secret) = genui_secret() {
            return Some(secret);
        }
        let path = data_dir.join(GENUI_SECRET_FILE);
        if let Ok(bytes) = std::fs::read(&path) {
            if !bytes.is_empty() {
                return Some(bytes);
            }
        }
        if std::fs::create_dir_all(data_dir).is_err() {
            return None;
        }
        let mut secret = [0u8; 32];
        {
            use rand::Rng;
            rand::rng().fill_bytes(&mut secret);
        }
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let written = opts.open(&path).and_then(|mut f| {
            use std::io::Write;
            f.write_all(&secret).and_then(|_| f.sync_all())
        });
        if written.is_err() {
            return None;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).is_err() {
                let _ = std::fs::remove_file(&path);
                return None;
            }
        }
        if !GENUI_GENERATED_WARNED.swap(true, std::sync::atomic::Ordering::SeqCst) {
            let msg = format!(
                "WARNING: generated a random GenUI signing secret and stored it at {} (0600); set PANTHEON_GENUI_SECRET to use your own",
                path.display()
            );
            pantheon_api::logging::warn("genui", &msg);
        }
        Some(secret.to_vec())
    }

    fn handle_blob(cfg: &AguiServeConfig, path: &str, query: &HashMap<String, String>) -> Response {
        let task = path.trim_start_matches("/agui/blob/").to_string();
        let exp: i64 = query.get("exp").and_then(|v| v.parse().ok()).unwrap_or(0);
        let sig = query.get("sig").cloned().unwrap_or_default();
        if !valid_task_id(&task) {
            return json(400, br#"{"error":"bad task"}"#);
        }
        let Some(signer) = cfg.signer() else {
            return json(
                500,
                br#"{"error":"genui signing not configured: set PANTHEON_GENUI_SECRET"}"#,
            );
        };
        if !signer.verify(&task, exp, &sig) {
            return json(403, br#"{"error":"bad signature or expired"}"#);
        }
        let sup = match crate::Supervisor::open(cfg.data_dir.clone()) {
            Ok(sup) => sup,
            Err(_) => return json(500, br#"{"error":"ledger unavailable"}"#),
        };
        match sup.artifact(&task) {
            Ok(Some(artifact)) => Response::Buffered {
                status: 200,
                content_type: blob_content_type(&artifact.mime),
                body: artifact.bytes,
                extra_headers: vec![
                    ("Content-Disposition", "attachment".to_string()),
                    (
                        "Content-Security-Policy",
                        "default-src 'none'; sandbox".to_string(),
                    ),
                ],
            },
            Ok(None) => json(404, br#"{"error":"no such artifact"}"#),
            Err(_) => json(500, br#"{"error":"artifact read failed"}"#),
        }
    }

    /// How long a live-voice agent turn may run before the session gives up
    /// on it and reports `turn_timeout`.
    const LIVE_TURN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(300);

    /// Hand `GET /agui/voice/live` to the gateway's live-voice session. The
    /// request head is rebuilt verbatim (header names may arrive in any case,
    /// which tungstenite tolerates) so `tungstenite::accept` sees the
    /// handshake it expects. The runtime stays transport-blind: all voice
    /// logic lives in `pantheon_gateway::live_voice`.
    fn handle_live_voice(
        cfg: &AguiServeConfig,
        method: &str,
        path: &str,
        headers: &HashMap<String, String>,
    ) -> Response {
        let mut head = format!("{method} {path} HTTP/1.1\r\n");
        for (k, v) in headers {
            head.push_str(&format!("{k}: {v}\r\n"));
        }
        head.push_str("\r\n");
        let driver: Arc<dyn live_voice::LiveTurnDriver> = Arc::new(LiveVoiceDriver {
            data_dir: cfg.data_dir.clone(),
            port: cfg.port,
            genui_base: cfg.effective_genui_base(),
            host: cfg.host.clone(),
            // One thread per live session (not per utterance): the whole
            // call replays coherently, like one chat conversation.
            thread_id: format!("voice-live:{}", crate::new_run_id()),
        });
        let live = Arc::clone(&cfg.live_voice);
        let head = head.into_bytes();
        Response::Takeover {
            run: Box::new(move |stream| live_voice::serve_live_session(stream, head, live, driver)),
        }
    }

    /// Drives one live-voice agent turn through the exact dispatcher path
    /// `/agui/rpc` chat uses: `agui.send` admits the turn (same session
    /// factory, same per-run turn lock), then this polls the ledger for the
    /// terminal outcome - reply text, parked approval, or failure.
    struct LiveVoiceDriver {
        data_dir: PathBuf,
        port: u16,
        genui_base: String,
        host: String,
        thread_id: String,
    }

    impl live_voice::LiveTurnDriver for LiveVoiceDriver {
        fn run_turn(
            &self,
            transcript: &str,
            abort: &std::sync::atomic::AtomicBool,
        ) -> live_voice::TurnOutcome {
            use live_voice::TurnOutcome;
            let run_id = crate::new_run_id();
            // One run per utterance on the session's thread, like tapping
            // send each time in one conversation.
            let thread_id = self.thread_id.clone();
            remember_thread(&self.data_dir, &run_id, &thread_id);
            let dispatcher = crate::agui::dispatcher_for_with_hint_and_host(
                self.data_dir.clone(),
                self.port,
                self.genui_base.clone(),
                &self.host,
            );
            let line = serde_json::json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "agui.send",
                "params": {"text": transcript, "run_id": run_id, "thread_id": thread_id},
            })
            .to_string();
            match dispatcher.handle_line(&line).into_iter().next() {
                Some(r) if r.is_success() => {}
                Some(r) => {
                    let detail = r.error.map(|e| e.message).unwrap_or_default();
                    log_warn!("live voice: agui.send rejected run {run_id}: {detail}");
                    return TurnOutcome::failed("turn_rejected");
                }
                None => return TurnOutcome::failed("turn_rejected"),
            }
            let deadline = std::time::Instant::now() + LIVE_TURN_TIMEOUT;
            let mut ledger_errors = 0u32;
            loop {
                // Barge-in: cancel the run through the same dispatcher path
                // the text UI's Cancel button uses, then return; the
                // gateway discards this outcome.
                if abort.load(std::sync::atomic::Ordering::SeqCst) {
                    let line = serde_json::json!({
                        "jsonrpc": "2.0",
                        "id": 2,
                        "method": "agui.cancel",
                        "params": {"run_id": run_id},
                    })
                    .to_string();
                    let _ = dispatcher.handle_line(&line);
                    return TurnOutcome::failed("turn_canceled");
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
                if std::time::Instant::now() >= deadline {
                    return TurnOutcome::failed("turn_timeout");
                }
                let sup = match crate::Supervisor::open(self.data_dir.clone()) {
                    Ok(s) => s,
                    Err(e) => {
                        ledger_errors += 1;
                        log_warn!("live voice: supervisor open failed: {e}");
                        if ledger_errors >= 20 {
                            return TurnOutcome::failed("ledger_unavailable");
                        }
                        continue;
                    }
                };
                let status = match sup.ledger_status(&run_id) {
                    Ok(s) => {
                        ledger_errors = 0;
                        s
                    }
                    Err(e) => {
                        ledger_errors += 1;
                        log_warn!("live voice: ledger_status failed: {e}");
                        if ledger_errors >= 20 {
                            return TurnOutcome::failed("ledger_unavailable");
                        }
                        continue;
                    }
                };
                match status.as_deref() {
                    Some("awaiting_approval") => {
                        // Parked: surface the pending scope as `approval_needed`.
                        // Never auto-approved - the operator answers through
                        // the normal (text) approval path.
                        let scope = snapshot_frames(&self.data_dir, &run_id, &thread_id, 0)
                            .into_iter()
                            .rev()
                            .find(|f| f.kind == UiFrameKind::Approval && f.name == "requested")
                            .map(|f| f.text)
                            .unwrap_or_default();
                        return TurnOutcome::approval_needed(scope);
                    }
                    Some("completed") => {
                        let frames = snapshot_frames(&self.data_dir, &run_id, &thread_id, 0);
                        // The final assistant message only: earlier
                        // `message` frames include the user's own prompt
                        // echo (AssistantMessage carries Role::User too),
                        // which must never be spoken back. Streaming deltas
                        // are the fallback; tool results are never spoken.
                        let mut text = frames
                            .iter()
                            .rev()
                            .find(|f| f.kind == UiFrameKind::Text && f.name == "message")
                            .map(|f| f.text.clone())
                            .unwrap_or_default();
                        if text.is_empty() {
                            for f in &frames {
                                if f.kind == UiFrameKind::Text && f.name == "delta" {
                                    text.push_str(&f.text);
                                }
                            }
                        }
                        return TurnOutcome::answered(text);
                    }
                    Some("failed") => return TurnOutcome::failed("turn_failed"),
                    Some("canceled") => return TurnOutcome::failed("turn_canceled"),
                    _ => {}
                }
            }
        }
    }

    /// The AG-UI route group on the gateway's single listener.
    #[derive(Debug, Clone)]
    pub struct AguiMount {
        pub cfg: AguiServeConfig,
    }

    impl HttpMount for AguiMount {
        fn auth_group(&self, req: &Request) -> Option<AuthGroup> {
            if req.path == "/" || req.path.starts_with("/agui") {
                Some(AuthGroup::Agui)
            } else {
                None
            }
        }

        fn handle(&self, req: &Request) -> Response {
            let cfg = &self.cfg;
            if req.method == "GET"
                && (req.path == "/" || req.path == "/agui" || req.path == "/agui/")
            {
                // Inject the token into the served UI so its fetch calls carry it.
                // The token is encoded as a JSON string literal: raw replacement
                // would let a quote or </script> in the token break out of the
                // script block.
                let page = inject_token(WEB_UI, cfg.auth_token.as_deref());
                Response::Buffered {
                    status: 200,
                    content_type: "text/html; charset=utf-8",
                    body: page.into_bytes(),
                    extra_headers: Vec::new(),
                }
            } else if req.method == "GET" && route_is(&req.path, "/agui/stream") {
                // The 400 for a missing ?run= stays a buffered response; the
                // stream closure assumes a run id is present.
                let has_run = req.query.get("run").map(|s| !s.is_empty()).unwrap_or(false);
                if !has_run {
                    return json(400, br#"{"error":"missing ?run="}"#);
                }
                let cfg = cfg.clone();
                let query = req.query.clone();
                let headers = req.headers.clone();
                Response::RawStream {
                    content_type: "text/event-stream",
                    stream: Box::new(move |stream: &TcpStream| {
                        handle_stream(stream, &cfg, &query, &headers)
                    }),
                }
            } else if req.method == "POST" && route_is(&req.path, "/agui/rpc") {
                handle_rpc(
                    cfg,
                    req.body_str(),
                    req.headers.get("idempotency-key").map(String::as_str),
                )
            } else if req.method == "POST" && route_is(&req.path, TRANSCRIBE_PATH) {
                let r = cfg.voice.handle_transcribe(&req.body);
                Response::Buffered {
                    status: r.status,
                    content_type: r.content_type,
                    body: r.body,
                    extra_headers: Vec::new(),
                }
            } else if req.method == "POST" && route_is(&req.path, SPEAK_PATH) {
                let r = cfg.voice.handle_speak(&req.body);
                Response::Buffered {
                    status: r.status,
                    content_type: r.content_type,
                    body: r.body,
                    extra_headers: Vec::new(),
                }
            } else if req.method == "GET" && route_is(&req.path, live_voice::LIVE_VOICE_PATH) {
                // Bearer auth already ran in the gateway layer (401 before
                // upgrade on failure); this layer only rebuilds the raw request
                // head the parse consumed, so tungstenite can parse the WS
                // handshake itself.
                handle_live_voice(cfg, &req.method, &req.path, &req.headers)
            } else if req.method == "GET" && req.path.starts_with("/agui/blob/") {
                handle_blob(cfg, &req.path, &req.query)
            } else if req.method == "GET" && req.path == "/agui/health" {
                json(200, br#"{"ok":true}"#)
            } else {
                json(404, br#"{"error":"unknown agui route"}"#)
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn genui_secret_generated_persisted_0600_and_stable() {
            // Env var wins over generation, so clear it for this test and
            // restore it afterwards (no other runtime test touches it).
            let prev = std::env::var_os("PANTHEON_GENUI_SECRET");
            std::env::remove_var("PANTHEON_GENUI_SECRET");
            let dir = std::env::temp_dir().join(format!("pantheon-genui-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            let first = genui_secret_for(&dir).expect("generation must succeed");
            assert_eq!(first.len(), 32, "a 256-bit secret");
            let path = dir.join("genui-secret");
            assert_eq!(std::fs::read(&path).unwrap(), first);
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                assert_eq!(
                    std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                    0o600,
                    "persisted secret must be owner-only"
                );
            }
            assert_eq!(
                genui_secret_for(&dir).unwrap(),
                first,
                "second call reuses the persisted secret, never regenerates"
            );
            let _ = std::fs::remove_dir_all(&dir);
            if let Some(v) = prev {
                std::env::set_var("PANTHEON_GENUI_SECRET", v)
            }
        }
    }
}

pub mod computer {
    //! Desktop computer use through an MCP driver.
    //!
    //! When the ComputerUse tool group is enabled, the runtime treats a
    //! desktop-control driver as an MCP server: it speaks the Model Context
    //! Protocol over stdio, and the existing
    //! [`McpManager`](pantheon_mcp::manager::McpManager) machinery - tool
    //! projection, content-hash approval pinning, reconnect handling -
    //! carries it. MCP is the transport detail; the driver answers to the
    //! ComputerUse toggle, not the Plugins toggle, and the projected tools
    //! carry the inward `Capability::ComputerUse` (desktop control), not the
    //! outward plugin treatment.
    //!
    //! Desktop control parks for human approval under the default policy:
    //! `Capability::ComputerUse` is Approval in the baseline policy, and the
    //! driver's MCP server itself must be operator-approved before its tools
    //! register at all.

    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::time::Duration;

    use pantheon_mcp::manager::{McpAuth, McpServerSpec, McpTransport};

    /// MCP server name under which the CUA driver registers. Projected tool
    /// names are `mcp_cua-driver_<tool>` (e.g. `mcp_cua-driver_click`).
    pub const CUA_DRIVER_SERVER: &str = "cua-driver";

    /// Driver ids the runtime knows.
    pub const CUA_DRIVER_ID: &str = "cua-driver";
    pub const TAPP_DRIVER_ID: &str = "tapp";

    /// Locate a binary named `name` on PATH. `None` = not installed.
    fn find_on_path(name: &str) -> Option<PathBuf> {
        let on_path = std::env::var_os("PATH").and_then(|paths| {
            std::env::split_paths(&paths).find_map(|dir| {
                let candidate = dir.join(name);
                if candidate.is_file() {
                    Some(candidate)
                } else {
                    None
                }
            })
        });
        // The cua-driver installer drops the binary in ~/.local/bin,
        // which is not on PATH in every shell (complaint 55): present
        // there is installed, not missing.
        on_path.or_else(|| {
            let candidate = pantheon_exec::sandbox::home_dir()?
                .join(".local/bin")
                .join(name);
            candidate.is_file().then_some(candidate)
        })
    }

    /// Locate the `cua-driver` binary on PATH. `None` = not installed.
    pub fn find_cua_driver() -> Option<PathBuf> {
        find_on_path(CUA_DRIVER_ID)
    }

    /// Locate the `tapp-mcp` binary on PATH. `None` = not installed.
    pub fn find_tapp_mcp() -> Option<PathBuf> {
        find_on_path("tapp-mcp")
    }

    /// Build the MCP server spec for the selected desktop driver.
    ///
    /// `driver` names the id (`cua-driver` or `tapp`); `None` defaults to
    /// `cua-driver`. `binary` pins an explicit path (from
    /// `[computer_use].binary`); otherwise the driver's binary is resolved
    /// from PATH. Returns `None` when the driver id is unknown or no binary
    /// could be resolved. Never warns: absence of an optional driver is
    /// silent, and a misconfigured one is diagnosed by the registry
    /// builder that calls this, not printed here.
    pub fn computer_driver_spec(
        driver: Option<&str>,
        binary: Option<&str>,
    ) -> Option<McpServerSpec> {
        let id = driver.unwrap_or(CUA_DRIVER_ID);

        // Per-driver argv (the binary, plus its subcommand where it has one)
        // and the MCP server name the tools project under.
        let (binary_name, argv, server): (&str, Vec<&str>, &str) =
            if id.eq_ignore_ascii_case(CUA_DRIVER_ID) {
                (CUA_DRIVER_ID, vec!["mcp"], CUA_DRIVER_SERVER)
            } else if id.eq_ignore_ascii_case(TAPP_DRIVER_ID) {
                // tapp-mcp speaks MCP over stdio directly, no subcommand.
                ("tapp-mcp", Vec::new(), TAPP_DRIVER_ID)
            } else {
                return None;
            };

        let command = match binary {
            Some(b) => {
                let p = PathBuf::from(b);
                if !p.is_file() {
                    return None;
                }
                p
            }
            None => find_on_path(binary_name)?,
        };

        Some(McpServerSpec {
            name: server.to_string(),
            transport: McpTransport::Stdio,
            command: Some(command.to_string_lossy().into_owned()),
            args: argv.into_iter().map(String::from).collect(),
            env: HashMap::new(),
            url: None,
            enabled: true,
            timeout: Duration::from_secs(60),
            headers: HashMap::new(),
            auth: McpAuth::None,
            scopes: Vec::new(),
            client_id: None,
            writable: false,
            // Local desktop automation over stdio (screenshot, click,
            // keys via the local GUI): no URL, no env, nothing in the
            // wiring asks for host network, and a driver holding screen
            // contents is exactly what must not get egress by default.
            network: false,
        })
    }

    /// Backward-compatible alias: the CUA driver is the default.
    pub fn cua_driver_spec(driver: Option<&str>, binary: Option<&str>) -> Option<McpServerSpec> {
        computer_driver_spec(driver, binary)
    }
}

pub mod desktop_takeover {
    //! Bot Screen takeover leases: cross-process human-control state for the
    //! CUA-driven desktop.
    //!
    //! The dashboard (human viewer) and the agent loop (tool calls) may run in
    //! different processes, so takeover state lives in
    //! `<data_dir>/desktop-takeover.json`, never in memory. The agent loop
    //! consults it on every `mcp_cua-driver_*` tool call (the `PreToolCall`
    //! sites in `session.rs`); the dashboard owns the read-modify-write cycle
    //! for takeover/heartbeat/input/release.
    //!
    //! Failure policy is deliberately asymmetric:
    //! - a missing file means no takeover (free);
    //! - an unreadable or corrupt file PARKS the agent (fail closed: a human
    //!   may hold the cursor, and a corrupt file must never be read as "free");
    //! - the release summary is best-effort (fail open: a missing note must
    //!   never block a tool call).
    //!
    //! Writes are atomic (temp file + rename), so lock-free readers never see
    //! torn JSON. Mutations that read-modify-write go through
    //! [`with_takeover_locked`] (fs2 exclusive lock on a sidecar file).

    use serde::{Deserialize, Serialize};
    use std::path::{Path, PathBuf};

    /// Lease state file name inside the data dir.
    pub const TAKEOVER_FILE: &str = "desktop-takeover.json";
    /// Sidecar lock file for read-modify-write cycles.
    const TAKEOVER_LOCK_FILE: &str = "desktop-takeover.lock";
    /// How long a takeover lease lasts without a heartbeat.
    pub const LEASE_TTL_MS: i64 = 5 * 60 * 1000;
    /// A lease whose heartbeat lapsed longer than this may be claimed by a
    /// new takeover. The agent stays parked until explicit release, a fresh
    /// takeover, or hard expiry; never auto-resumed into a half-done
    /// human flow.
    pub const CLAIM_AFTER_MS: i64 = 30_000;
    /// How long a release summary survives for injection into the next
    /// computer-use tool result.
    pub const RELEASE_NOTE_TTL_MS: i64 = 10 * 60 * 1000;

    /// Wall-clock milliseconds since the Unix epoch.
    ///
    /// Public re-export of the canonical `pantheon_api::logging::now_ms`; this
    /// is part of the crate's public surface (the dashboard reads leases through
    /// it), so it stays a named re-export rather than a private copy.
    pub use pantheon_api::logging::now_ms;

    /// A fresh lease id: 128-bit randomness, hex. Single-purpose bearer for
    /// the takeover holder; never logged. (The dashboard token is the real
    /// authentication boundary; the lease id distinguishes holders.)
    pub fn new_lease_id() -> String {
        use rand::Rng;
        let mut bytes = [0u8; 16];
        rand::rng().fill_bytes(&mut bytes);
        let mut s = String::with_capacity(32);
        for b in bytes {
            s.push_str(&format!("{b:02x}"));
        }
        s
    }

    /// One human input action during a takeover, for the audit trail and the
    /// release summary. `detail` is display-safe by construction; never typed
    /// text (it may contain credentials); see the dashboard's input path.
    #[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
    pub struct TakeoverAction {
        pub action: String,
        pub detail: String,
        pub at_ms: i64,
    }

    /// A live human takeover of the desktop.
    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub struct TakeoverLease {
        pub lease_id: String,
        pub holder: String,
        pub acquired_at_ms: i64,
        pub expires_at_ms: i64,
        pub last_heartbeat_ms: i64,
        #[serde(default)]
        pub actions: Vec<TakeoverAction>,
    }

    /// What the human did, kept briefly after release so the next
    /// computer-use tool result can carry it into the run.
    #[derive(Debug, Clone, Serialize, Deserialize, Default)]
    pub struct ReleaseRecord {
        pub summary: String,
        pub at_ms: i64,
        #[serde(default)]
        pub consumed: bool,
    }

    #[derive(Debug, Clone, Serialize, Deserialize, Default)]
    pub struct TakeoverFile {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub lease: Option<TakeoverLease>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub last_release: Option<ReleaseRecord>,
    }

    /// What the agent loop should do about computer-use tools right now.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum Gate {
        /// No takeover: proceed.
        Free,
        /// A human holds (or may hold) the desktop: park computer-use tools.
        /// `since_ms` is the takeover start, or 0 when unknown (corrupt file).
        Parked { since_ms: i64 },
    }

    pub fn lease_path(data_dir: &Path) -> PathBuf {
        data_dir.join(TAKEOVER_FILE)
    }

    /// True for a desktop driver's projected MCP tools
    /// (`mcp_cua-driver_*`, `mcp_tapp_*`). Used by the agent-loop gate; the
    /// dashboard drives the same tools through its own manager and is NOT
    /// gated here.
    pub fn is_computer_use_tool(name: &str) -> bool {
        name.starts_with(&format!("mcp_{}_", crate::computer::CUA_DRIVER_SERVER))
            || name.starts_with(&format!("mcp_{}_", crate::computer::TAPP_DRIVER_ID))
    }

    /// Agent-loop gate: consult the lease file. Lock-free (reads only);
    /// atomic renames mean readers never see torn JSON.
    pub fn check_takeover(data_dir: &Path) -> Gate {
        let raw = match std::fs::read_to_string(lease_path(data_dir)) {
            Ok(r) => r,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Gate::Free,
            // Unreadable (permissions, IO): fail closed; a human may hold
            // the cursor.
            Err(_) => return Gate::Parked { since_ms: 0 },
        };
        let file: TakeoverFile = match serde_json::from_str(&raw) {
            Ok(f) => f,
            // Corrupt: fail closed, same reasoning as unreadable.
            Err(_) => return Gate::Parked { since_ms: 0 },
        };
        match file.lease {
            Some(lease) if now_ms() < lease.expires_at_ms => Gate::Parked {
                since_ms: lease.acquired_at_ms,
            },
            _ => Gate::Free,
        }
    }

    /// Take (and consume) a pending release summary for injection into the
    /// next computer-use tool result. Best-effort and fail-open: any problem
    /// yields None, never an error, and a missing summary must never block
    /// the tool call it would have annotated.
    pub fn take_release_note(data_dir: &Path) -> Option<String> {
        with_takeover_locked(data_dir, |file| {
            let rec = file.last_release.as_mut()?;
            if rec.consumed || rec.summary.trim().is_empty() {
                return None;
            }
            if now_ms() - rec.at_ms > RELEASE_NOTE_TTL_MS {
                return None;
            }
            rec.consumed = true;
            Some(rec.summary.clone())
        })
        .ok()
        .flatten()
    }

    /// True when a new takeover may replace the current lease: no lease, the
    /// lease hard-expired, or the heartbeat lapsed longer than CLAIM_AFTER_MS.
    pub fn claimable(file: &TakeoverFile) -> bool {
        match &file.lease {
            None => true,
            Some(l) => {
                let now = now_ms();
                now >= l.expires_at_ms || now - l.last_heartbeat_ms > CLAIM_AFTER_MS
            }
        }
    }

    /// Read-modify-write under an exclusive cross-process lock. A missing or
    /// corrupt file reads as default, and replacement is the recovery path (the
    /// agent gate independently fails closed on corrupt files, so a corrupt
    /// file parks the agent until a human takes over fresh).
    pub fn with_takeover_locked<T>(
        data_dir: &Path,
        f: impl FnOnce(&mut TakeoverFile) -> T,
    ) -> std::io::Result<T> {
        let lock_path = data_dir.join(TAKEOVER_LOCK_FILE);
        let lock_file = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            // Lock-only file: never read, so no truncation needed; the
            // explicit `false` documents the intent (clippy
            // suspicious_open_options).
            .truncate(false)
            .open(&lock_path)?;
        fs2::FileExt::lock_exclusive(&lock_file)?;
        let result = (|| {
            let mut file: TakeoverFile = std::fs::read_to_string(lease_path(data_dir))
                .ok()
                .and_then(|r| serde_json::from_str(&r).ok())
                .unwrap_or_default();
            let out = f(&mut file);
            write_atomic(data_dir, &file)?;
            Ok(out)
        })();
        let _ = fs2::FileExt::unlock(&lock_file);
        result
    }

    fn write_atomic(data_dir: &Path, file: &TakeoverFile) -> std::io::Result<()> {
        let json = serde_json::to_string_pretty(file).map_err(std::io::Error::other)?;
        let tmp = data_dir.join(format!(".{TAKEOVER_FILE}.tmp-{}", std::process::id()));
        std::fs::write(&tmp, json)?;
        std::fs::rename(&tmp, lease_path(data_dir))?;
        Ok(())
    }

    /// Short human duration: "45s", "2m14s", "1h3m". For refusal messages.
    pub fn fmt_duration(ms: i64) -> String {
        let s = (ms / 1000).max(0);
        if s < 60 {
            format!("{s}s")
        } else if s < 3600 {
            format!("{}m{}s", s / 60, s % 60)
        } else {
            format!("{}h{}m", s / 3600, (s % 3600) / 60)
        }
    }

    /// Human-readable release summary from a lease's action history.
    pub fn release_summary(lease: &TakeoverLease) -> String {
        let dur = fmt_duration(now_ms() - lease.acquired_at_ms);
        if lease.actions.is_empty() {
            return format!("controlled the desktop for {dur} (no input actions recorded)");
        }
        let parts: Vec<&str> = lease.actions.iter().map(|a| a.detail.as_str()).collect();
        // Cap the summary: the audit trail keeps the full history in the
        // file; the summary is for humans and tool results.
        let mut joined = parts.join(", ");
        const MAX: usize = 600;
        if joined.chars().count() > MAX {
            joined = joined.chars().take(MAX).collect();
            joined.push_str("...");
        }
        format!("controlled the desktop for {dur}: {joined}")
    }

    /// Tool-shaped refusal for a parked computer-use call. Tells the model
    /// WHY it may not proceed so it can do other work or wait instead of
    /// retrying in a tight loop.
    pub fn parked_refusal(since_ms: i64) -> String {
        if since_ms > 0 {
            format!(
                "[desktop takeover] a human has control of the desktop (for the last {}); computer-use tools are parked until they release — do other work or wait instead of retrying",
                fmt_duration(now_ms() - since_ms)
            )
        } else {
            "[desktop takeover] a human may have control of the desktop (takeover state unreadable); computer-use tools are parked until the state clears — do other work or wait instead of retrying".to_string()
        }
    }

    /// Suffix appended to the next successful computer-use tool result after
    /// a human released the desktop, so the run resumes with context.
    pub fn release_note_suffix(summary: &str) -> String {
        format!("\n[desktop takeover] a human took over the desktop and released it: {summary}")
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::time::{SystemTime, UNIX_EPOCH};

        fn scratch(tag: &str) -> PathBuf {
            let dir = std::env::temp_dir().join(format!(
                "pantheon-takeover-test-{tag}-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .expect("clock")
                    .as_nanos()
            ));
            std::fs::create_dir_all(&dir).expect("scratch dir");
            dir
        }

        fn live_lease() -> TakeoverLease {
            let now = now_ms();
            TakeoverLease {
                lease_id: new_lease_id(),
                holder: "dashboard".to_string(),
                acquired_at_ms: now - 10_000,
                expires_at_ms: now + LEASE_TTL_MS,
                last_heartbeat_ms: now,
                actions: vec![],
            }
        }

        fn write(file_dir: &Path, file: &TakeoverFile) {
            with_takeover_locked(file_dir, |f| *f = file.clone()).expect("write");
        }

        #[test]
        fn missing_file_is_free() {
            let dir = scratch("missing");
            assert_eq!(check_takeover(&dir), Gate::Free);
            assert_eq!(take_release_note(&dir), None);
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn live_lease_parks() {
            let dir = scratch("live");
            let lease = live_lease();
            let since = lease.acquired_at_ms;
            write(
                &dir,
                &TakeoverFile {
                    lease: Some(lease),
                    last_release: None,
                },
            );
            assert_eq!(check_takeover(&dir), Gate::Parked { since_ms: since });
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn expired_lease_is_free() {
            let dir = scratch("expired");
            let now = now_ms();
            let lease = TakeoverLease {
                expires_at_ms: now - 1,
                last_heartbeat_ms: now - LEASE_TTL_MS - 1,
                ..live_lease()
            };
            write(
                &dir,
                &TakeoverFile {
                    lease: Some(lease),
                    last_release: None,
                },
            );
            assert_eq!(check_takeover(&dir), Gate::Free);
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn corrupt_file_parks_fail_closed() {
            let dir = scratch("corrupt");
            std::fs::write(lease_path(&dir), b"{not json").expect("write");
            assert_eq!(check_takeover(&dir), Gate::Parked { since_ms: 0 });
            // ... but the dashboard can still recover by taking over fresh:
            // with_takeover_locked reads corrupt as default.
            with_takeover_locked(&dir, |f| {
                assert!(f.lease.is_none(), "corrupt reads as default under lock");
            })
            .expect("locked read");
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn stale_heartbeat_is_claimable_but_still_parked() {
            let dir = scratch("stale");
            let now = now_ms();
            let lease = TakeoverLease {
                last_heartbeat_ms: now - CLAIM_AFTER_MS - 1,
                ..live_lease()
            };
            let file = TakeoverFile {
                lease: Some(lease),
                last_release: None,
            };
            // Claimable by a new takeover ...
            assert!(claimable(&file));
            // ... yet the agent stays parked until that happens (never
            // auto-resumed into a half-done human flow).
            write(&dir, &file);
            assert!(matches!(check_takeover(&dir), Gate::Parked { .. }));
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn release_note_taken_once_then_consumed() {
            let dir = scratch("note");
            write(
                &dir,
                &TakeoverFile {
                    lease: None,
                    last_release: Some(ReleaseRecord {
                        summary: "did the thing".to_string(),
                        at_ms: now_ms(),
                        consumed: false,
                    }),
                },
            );
            assert_eq!(take_release_note(&dir).as_deref(), Some("did the thing"));
            assert_eq!(
                take_release_note(&dir),
                None,
                "second take must be empty (consumed)"
            );
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn stale_release_note_ignored() {
            let dir = scratch("stale-note");
            write(
                &dir,
                &TakeoverFile {
                    lease: None,
                    last_release: Some(ReleaseRecord {
                        summary: "old".to_string(),
                        at_ms: now_ms() - RELEASE_NOTE_TTL_MS - 1,
                        consumed: false,
                    }),
                },
            );
            assert_eq!(take_release_note(&dir), None);
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn computer_use_tool_names_match() {
            assert!(is_computer_use_tool("mcp_cua-driver_click"));
            assert!(is_computer_use_tool("mcp_cua-driver_screenshot"));
            assert!(!is_computer_use_tool("mcp_other-server_click"));
            assert!(!is_computer_use_tool("shell.execute"));
            assert!(!is_computer_use_tool("cua-driver_click"));
        }

        #[test]
        fn lease_ids_unique_and_hex() {
            let a = new_lease_id();
            let b = new_lease_id();
            assert_ne!(a, b);
            assert_eq!(a.len(), 32);
            assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
        }

        #[test]
        fn release_summary_mentions_duration_and_actions() {
            let mut lease = live_lease();
            lease.actions.push(TakeoverAction {
                action: "click".to_string(),
                detail: "click at (120, 340)".to_string(),
                at_ms: now_ms(),
            });
            lease.actions.push(TakeoverAction {
                action: "type".to_string(),
                detail: "typing into a field".to_string(),
                at_ms: now_ms(),
            });
            let s = release_summary(&lease);
            assert!(s.contains("click at (120, 340)"), "{s}");
            assert!(s.contains("typing into a field"), "{s}");
            assert!(!s.contains("password"), "typed text must never leak: {s}");
        }
    }
}
