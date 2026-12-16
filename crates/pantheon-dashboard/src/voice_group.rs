//! Voice provider surface for the mobile voice page.
//!
//! Two read endpoints, both behind the dashboard token like every
//! `/api/*` route:
//!
//! - `GET /api/voice/providers` - what this install already has: the
//!   configured `[stt]`/`[tts]` backends (the "Server" option: use
//!   whatever the host Pantheon is connected to, no key re-entry),
//!   whether each backend constructs, whether its key is configured
//!   (name only, never a value), plus the full STT/TTS provider
//!   catalog with the same key-presence flag and how each TTS
//!   provider's voices can be listed.
//! - `GET /api/voice/voices/:provider` - that provider's voices:
//!   fetched live with the server-stored key where the provider has a
//!   list API (ElevenLabs, Deepgram, FishAudio), the documented fixed
//!   set where it does not (OpenAI, Gemini), and an honest
//!   manual-entry note for local/custom backends.
//!
//! Keys are resolved exactly like synthesis resolves them
//! ([`pantheon_providers::voice_api_key`]: secrets broker, then
//! process env), plus a direct `<data_dir>/.env` read so a key just
//! saved through `PUT /api/env` works for the fetch immediately
//! instead of only after the next restart loads `.env` into the
//! process. Key material never leaves the server and is never logged;
//! responses carry env var names and booleans only.
//!
//! Writing stays on the existing surfaces: `PUT /api/env` stores a
//! key in `.env`, `PUT /api/config` writes `[stt]`/`[tts]`/`[voice]`.
//! The voice edge and live-voice config are built at serve startup,
//! so a changed provider/voice/key takes effect on gateway restart;
//! the providers payload says so (`restart_required_to_apply`) and
//! clients surface it instead of pretending the change is live.

use crate::{err_json, json_ok, App};
use pantheon_api::config::{Config, ToolGroup, VoiceSection};
use pantheon_gateway::http::Response;
use pantheon_providers::voice::{
    list_voices, stt_backends, stt_from_config, tts_backends, tts_from_config, voice_api_key,
    voice_key_env, voice_list_source, AuthRequirement, VoiceBackendInfo,
};
use pantheon_secrets::{SecretValue, SecretsBroker};
use std::collections::HashMap;

/// Broker for key resolution, mirroring the secrets routes: durable
/// vaults (keychain when usable, else the encrypted file vault).
/// Tests pin the file vault so they never touch a real keyring.
fn broker_for(app: &App) -> SecretsBroker {
    let broker = if cfg!(test) || std::env::var_os("PANTHEON_SECRETS_FILE_VAULT").is_some() {
        SecretsBroker::durable_with(&app.data_dir, false)
    } else {
        SecretsBroker::durable(&app.data_dir)
    };
    // A broker that will not open must not take the whole page down:
    // key presence then falls back to `.env`/process env, which is
    // where voice keys normally live anyway.
    broker.unwrap_or_else(|_| SecretsBroker::new())
}

fn load_config(app: &App) -> Result<Config, Response> {
    match Config::load(&app.data_dir) {
        Ok(cfg) => Ok(cfg),
        // No config.toml yet is a fresh install, not an error.
        Err(e) if e.code == "CONFIG_OPEN" => Ok(Config::default()),
        Err(e) => Err(err_json(500, &e.code, &e.cause)),
    }
}

/// Resolve a provider's key the way synthesis does, plus the `.env`
/// file directly (a key saved seconds ago via `PUT /api/env` is in
/// the file but not yet in this process's environment). `options` is
/// the configured section's options when the provider is the
/// configured backend, so an `api_key_env` override is honored.
fn resolve_key(
    app: &App,
    broker: &SecretsBroker,
    provider: &str,
    options: &HashMap<String, String>,
) -> Option<SecretValue> {
    if let Ok(Some(key)) = voice_api_key(broker, provider, options) {
        return Some(key);
    }
    let name = options
        .get("api_key_env")
        .map(String::as_str)
        .or_else(|| voice_key_env(provider))?;
    pantheon_api::dotenv::read_dotenv_value(&app.data_dir, name)
        .map(|v| SecretValue::new(v.trim().to_string()))
        .filter(|v| !v.expose().is_empty())
}

fn key_env_of(info: &VoiceBackendInfo) -> Option<&'static str> {
    match info.auth {
        AuthRequirement::ApiKey { env_var } => Some(env_var),
        AuthRequirement::None => None,
    }
}

/// One configured direction (`[stt]` or `[tts]`) as the Server option
/// presents it. `ready` means the backend constructs from config;
/// `key_configured` is reported separately because several backends
/// construct without a key and only fail at call time.
fn configured_json(
    app: &App,
    broker: &SecretsBroker,
    section: Option<&VoiceSection>,
    catalog: &[VoiceBackendInfo],
    ready: Option<Result<(), String>>,
) -> serde_json::Value {
    let Some(section) = section else {
        return serde_json::Value::Null;
    };
    let info = catalog.iter().find(|b| b.name == section.backend);
    let key_env = section
        .options
        .get("api_key_env")
        .map(String::as_str)
        .or_else(|| info.and_then(key_env_of));
    let key_configured = match key_env {
        Some(_) => resolve_key(app, broker, &section.backend, &section.options).is_some(),
        None => true,
    };
    let (ready, error_code) = match ready {
        Some(Ok(())) => (true, None),
        Some(Err(code)) => (false, Some(code)),
        None => (false, None),
    };
    serde_json::json!({
        "backend": section.backend,
        "label": info.map(|b| b.label).unwrap_or(section.backend.as_str()),
        "model": section.options.get("model"),
        "voice": section.options.get("voice"),
        "key_env": key_env,
        "key_configured": key_configured,
        "ready": ready,
        "error_code": error_code,
    })
}

fn catalog_json(
    app: &App,
    broker: &SecretsBroker,
    catalog: &[VoiceBackendInfo],
    configured: Option<&VoiceSection>,
    with_voice_source: bool,
) -> Vec<serde_json::Value> {
    catalog
        .iter()
        .map(|info| {
            let key_env = key_env_of(info);
            let options = configured
                .filter(|s| s.backend == info.name)
                .map(|s| &s.options);
            let empty = HashMap::new();
            let key_configured = match key_env {
                Some(_) => resolve_key(app, broker, info.name, options.unwrap_or(&empty)).is_some(),
                None => true,
            };
            let mut row = serde_json::json!({
                "id": info.name,
                "label": info.label,
                "recommended": info.recommended,
                "key_env": key_env,
                "key_configured": key_configured,
            });
            if with_voice_source {
                row["voice_source"] =
                    serde_json::to_value(voice_list_source(info.name)).unwrap_or_default();
            }
            row
        })
        .collect()
}

/// `GET /api/voice/providers`: the server's current voice setup (the
/// no-key-re-entry option) plus the provider catalogs.
pub fn providers(app: &App) -> Response {
    let cfg = match load_config(app) {
        Ok(cfg) => cfg,
        Err(r) => return r,
    };
    let broker = broker_for(app);
    let stt_catalog = stt_backends();
    let tts_catalog = tts_backends();
    let live = cfg.live_voice();
    let stt_ready =
        stt_from_config(cfg.stt.as_ref(), &broker).map(|r| r.map(|_| ()).map_err(|e| e.code));
    let tts_ready =
        tts_from_config(cfg.tts.as_ref(), &broker).map(|r| r.map(|_| ()).map_err(|e| e.code));
    json_ok(serde_json::json!({
        "server": {
            "voice_tools_enabled": cfg
                .tools
                .as_ref()
                .map(|t| t.is_enabled(ToolGroup::Voice))
                .unwrap_or(true),
            "live_enabled": live.live_enabled,
            "realtime_backend": live.realtime_backend,
            "realtime_voice": live.realtime_voice,
            "stt": configured_json(app, &broker, cfg.stt.as_ref(), &stt_catalog, stt_ready),
            "tts": configured_json(app, &broker, cfg.tts.as_ref(), &tts_catalog, tts_ready),
        },
        "stt_providers": catalog_json(app, &broker, &stt_catalog, cfg.stt.as_ref(), false),
        "tts_providers": catalog_json(app, &broker, &tts_catalog, cfg.tts.as_ref(), true),
        // The voice edge/live config are built once at serve startup.
        "restart_required_to_apply": true,
    }))
}

/// `GET /api/voice/voices/:provider`: the provider's pickable voices.
/// Live lists fetch with the server-stored key; a missing key is a
/// 400 naming the env var to set, never a value.
pub fn voices(app: &App, provider: &str) -> Response {
    if !tts_backends().iter().any(|b| b.name == provider) {
        return err_json(
            404,
            "NOT_FOUND",
            &format!("{provider} is not a text-to-speech provider"),
        );
    }
    let cfg = match load_config(app) {
        Ok(cfg) => cfg,
        Err(r) => return r,
    };
    let broker = broker_for(app);
    let options = cfg
        .tts
        .as_ref()
        .filter(|s| s.backend == provider)
        .map(|s| s.options.clone())
        .unwrap_or_default();
    let key = resolve_key(app, &broker, provider, &options);
    let base_url = options.get("base_url").map(String::as_str);
    match list_voices(provider, key.as_ref(), base_url) {
        Ok(list) => json_ok(serde_json::to_value(list).unwrap_or_default()),
        Err(e) => {
            let status = match e.code.as_str() {
                "VOICE_CONFIG" => 400,
                "VOICES_HTTP" | "VOICES_HTTP_READ" => 502,
                _ => 500,
            };
            err_json(status, &e.code, &e.cause)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::swarm;
    use pantheon_gateway::http::{Request, Response as HttpResponse};
    use std::io::{Read, Write};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};

    static SEQ: AtomicU64 = AtomicU64::new(0);

    fn test_app() -> (App, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "pantheon-dashboard-voice-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp data dir");
        let app = App {
            data_dir: dir.clone(),
            token: "test".to_string(),
            bind: "127.0.0.1".to_string(),
            bind_all: false,
            on_approval: None,
            send_locks: Default::default(),
            ui_action_locks: Default::default(),
            turn_children: Default::default(),
            swarm: swarm::orchestrator_for(&dir),
            desktop: Default::default(),
        };
        (app, dir)
    }

    fn body_of(resp: &Response) -> (u16, String) {
        match resp {
            HttpResponse::Buffered { status, body, .. } => {
                (*status, String::from_utf8(body.clone()).expect("json body"))
            }
            _ => panic!("expected a buffered response"),
        }
    }

    /// Mock ElevenLabs: serves `GET /v1/voices` and
    /// `POST /v1/text-to-speech/<id>`, recording every request head.
    /// Returns (base_url, recorded heads).
    fn mock_elevenlabs() -> (String, Arc<Mutex<Vec<String>>>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind mock");
        let port = listener.local_addr().unwrap().port();
        let heads = Arc::new(Mutex::new(Vec::new()));
        let recorded = heads.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                // Read the head, then the body per content-length.
                let head_end = loop {
                    match stream.read(&mut chunk) {
                        Ok(0) => break None,
                        Ok(n) => {
                            buf.extend_from_slice(&chunk[..n]);
                            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                                break Some(pos + 4);
                            }
                        }
                        Err(_) => break None,
                    }
                };
                let Some(head_end) = head_end else { continue };
                let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
                let content_length = head
                    .lines()
                    .find_map(|l| {
                        l.to_ascii_lowercase()
                            .strip_prefix("content-length:")
                            .and_then(|v| v.trim().parse::<usize>().ok())
                    })
                    .unwrap_or(0);
                let mut body_len = buf.len() - head_end;
                while body_len < content_length {
                    match stream.read(&mut chunk) {
                        Ok(0) => break,
                        Ok(n) => body_len += n,
                        Err(_) => break,
                    }
                }
                recorded.lock().unwrap().push(head.clone());
                let (content_type, payload): (&str, Vec<u8>) = if head.starts_with("GET /v1/voices")
                {
                    (
                            "application/json",
                            br#"{"voices":[{"voice_id":"voice-rachel","name":"Rachel","category":"premade","labels":{"accent":"american","gender":"female"}},{"voice_id":"voice-adam","name":"Adam","category":"premade","labels":{"accent":"american","gender":"male"}}]}"#
                                .to_vec(),
                        )
                } else if head.starts_with("POST /v1/text-to-speech/") {
                    ("audio/mpeg", b"fake-audio-bytes".to_vec())
                } else {
                    ("application/json", br#"{"detail":"not found"}"#.to_vec())
                };
                let status =
                    if content_type == "application/json" && payload.starts_with(br#"{"detail""#) {
                        404
                    } else {
                        200
                    };
                let resp = format!(
                    "HTTP/1.1 {status} OK\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    payload.len()
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.write_all(&payload);
                let _ = stream.flush();
            }
        });
        (format!("http://127.0.0.1:{port}/v1"), heads)
    }

    /// The whole slice-C chain without a real key or mic: server
    /// option reports the configured providers, the voice list is
    /// fetched live from the (mock) provider with the `.env` key, the
    /// picked voice is written through `PUT /api/config`, live-voice
    /// config gates open with it, and synthesis sends that exact
    /// voice id with that exact key.
    #[test]
    fn server_option_fetch_pick_and_synthesize() {
        let (app, dir) = test_app();
        let (base_url, heads) = mock_elevenlabs();
        std::fs::write(
            dir.join("config.toml"),
            format!(
                "[stt]\nbackend = \"groq\"\n\n[tts]\nbackend = \"elevenlabs\"\n\n\
                 [tts.options]\nvoice = \"voice-old\"\nbase_url = \"{base_url}\"\n\n\
                 [voice]\nlive_enabled = true\n"
            ),
        )
        .unwrap();
        std::fs::write(
            dir.join(".env"),
            "ELEVENLABS_API_KEY=test-key-voice-c\nGROQ_API_KEY=test-groq-key\n",
        )
        .unwrap();

        // Server option: configured providers, key presence by name
        // only - the key value must not appear anywhere.
        let (status, body) = body_of(&providers(&app));
        assert_eq!(status, 200, "{body}");
        assert!(!body.contains("test-key-voice-c"), "key leaked: {body}");
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["server"]["stt"]["backend"], "groq");
        assert_eq!(v["server"]["stt"]["key_configured"], true);
        assert_eq!(v["server"]["tts"]["backend"], "elevenlabs");
        assert_eq!(v["server"]["tts"]["voice"], "voice-old");
        assert_eq!(v["server"]["tts"]["key_env"], "ELEVENLABS_API_KEY");
        assert_eq!(v["server"]["tts"]["key_configured"], true);
        assert_eq!(v["server"]["tts"]["ready"], true);
        assert_eq!(v["server"]["live_enabled"], true);
        let eleven = v["tts_providers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["id"] == "elevenlabs")
            .expect("elevenlabs in catalog");
        assert_eq!(eleven["voice_source"], "live");
        assert_eq!(eleven["key_configured"], true);
        let openai = v["tts_providers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["id"] == "openai")
            .expect("openai in catalog");
        assert_eq!(openai["voice_source"], "fixed");

        // Fetch voices live from the provider with the stored key.
        let (status, body) = body_of(&voices(&app, "elevenlabs"));
        assert_eq!(status, 200, "{body}");
        assert!(!body.contains("test-key-voice-c"), "key leaked: {body}");
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["source"], "live");
        assert_eq!(v["voices"][0]["id"], "voice-rachel");
        assert_eq!(v["voices"][0]["name"], "Rachel");
        {
            let heads = heads.lock().unwrap();
            assert_eq!(heads.len(), 1);
            assert!(heads[0].starts_with("GET /v1/voices"), "{}", heads[0]);
            assert!(
                heads[0]
                    .to_ascii_lowercase()
                    .contains("xi-api-key: test-key-voice-c"),
                "stored key must ride the fetch: {}",
                heads[0]
            );
        }

        // Pick Rachel through the same config write the app uses.
        let req = Request {
            method: "PUT".to_string(),
            path: "/api/config".to_string(),
            query: HashMap::new(),
            headers: HashMap::new(),
            body: br#"{"changes":{"tts.backend":"elevenlabs","tts.options.voice":"voice-rachel"},"confirm":true}"#
                .to_vec(),
        };
        let (status, body) = body_of(&crate::settings_group::config::put(&app, &req));
        assert_eq!(status, 200, "{body}");
        let cfg = Config::load(&dir).expect("config reloads");
        assert_eq!(
            cfg.tts.as_ref().unwrap().options.get("voice").unwrap(),
            "voice-rachel"
        );

        // Live voice gates open on this config, and synthesis uses
        // the picked voice with the stored key. The broker is seeded
        // the way the serve process resolves it after `.env` loads
        // into the process environment at startup.
        let vault = pantheon_secrets::MemoryVault::new();
        {
            use pantheon_secrets::SecretVault;
            vault
                .set("ELEVENLABS_API_KEY", SecretValue::new("test-key-voice-c"))
                .unwrap();
            vault
                .set("GROQ_API_KEY", SecretValue::new("test-groq-key"))
                .unwrap();
        }
        let broker = SecretsBroker::new().with_vault(Box::new(vault));
        let live = pantheon_gateway::live_voice::LiveVoiceConfig::from_config(
            cfg.tools.as_ref(),
            cfg.stt.as_ref(),
            cfg.tts.as_ref(),
            cfg.live_voice(),
            &broker,
        );
        assert_eq!(live.gate(), Ok(()), "live voice must gate open");

        let tts = tts_from_config(cfg.tts.as_ref(), &broker)
            .expect("tts section")
            .expect("tts constructs");
        let out = tts
            .synthesize(&pantheon_providers::voice::TtsRequest::new("hello"))
            .expect("synthesis against mock provider");
        assert!(!out.bytes.is_empty());
        let heads = heads.lock().unwrap();
        let post = heads.last().expect("synthesis request recorded");
        assert!(
            post.starts_with("POST /v1/text-to-speech/voice-rachel"),
            "picked voice must reach synthesis: {post}"
        );
        assert!(
            post.to_ascii_lowercase()
                .contains("xi-api-key: test-key-voice-c"),
            "stored key must ride synthesis: {post}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn voices_without_key_is_a_400_naming_the_env_var() {
        let (app, dir) = test_app();
        // No config, no .env: fixed lists still answer, live lists
        // name the key to set, unknown providers 404.
        let (status, body) = body_of(&voices(&app, "elevenlabs"));
        assert_eq!(status, 400, "{body}");
        assert!(body.contains("ELEVENLABS_API_KEY"), "{body}");

        let (status, body) = body_of(&voices(&app, "openai"));
        assert_eq!(status, 200, "{body}");
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["source"], "fixed");
        assert!(v["voices"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x["id"] == "alloy"));

        let (status, body) = body_of(&voices(&app, "piper-local"));
        assert_eq!(status, 200, "{body}");
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["source"], "unsupported");
        assert!(v["note"].as_str().unwrap().contains("manually"));

        let (status, _) = body_of(&voices(&app, "groq"));
        assert_eq!(status, 404, "groq is STT-only");

        let (status, body) = body_of(&providers(&app));
        assert_eq!(status, 200, "{body}");
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert!(v["server"]["stt"].is_null());
        assert!(v["server"]["tts"].is_null());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
