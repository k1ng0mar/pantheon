//! Push relay: FCM (HTTP v1) and APNs dispatch to registered devices.
//!
//! Credentials come from `[push]` in config.toml, secrets by env name
//! (process env, then `<data_dir>/.env`), the same convention as
//! `api_key_env`. Without them this module reports `registered_only`
//! and sends nothing; it never claims delivery it did not make. A
//! device whose token is a local install id (`token_kind: "local"`)
//! is likewise skipped by name in every dispatch result.
//!
//! FCM covers Android and iOS apps carrying an FCM token. APNs is the
//! direct path for a raw APNs device token and needs HTTP/2, which is
//! the one place reqwest earns its keep in this crate.

use crate::mobile_group;
use crate::{bad_json, body_json, json_ok, App};
use pantheon_api::config::{Config, PushSection};
use pantheon_gateway::http::{Request, Response};

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Secret by env name: process env wins, then `<data_dir>/.env`.
fn resolve_secret(app: &App, env_name: &str) -> Option<String> {
    std::env::var(env_name)
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| {
            pantheon_api::dotenv::read_dotenv_value(&app.data_dir, env_name)
                .filter(|v| !v.trim().is_empty())
        })
}

/// A secret value is either the material itself or `file:<path>` naming a
/// file that holds it (a service-account JSON / .p8 dropped on disk). The
/// explicit prefix keeps an arbitrary secret string from being read as a path.
fn materialize(value: &str) -> String {
    let v = value.trim();
    if let Some(path) = v.strip_prefix("file:") {
        if let Ok(text) = std::fs::read_to_string(path.trim()) {
            return text;
        }
    }
    v.replace("\\n", "\n")
}

pub struct FcmCreds {
    project_id: String,
    client_email: String,
    private_key_pem: String,
    token_uri: String,
}

pub struct ApnsCreds {
    key_pem: String,
    key_id: String,
    team_id: String,
    topic: String,
    sandbox: bool,
}

pub struct PushState {
    pub fcm: Option<FcmCreds>,
    pub fcm_missing: Vec<String>,
    pub apns: Option<ApnsCreds>,
    pub apns_missing: Vec<String>,
}

impl PushState {
    pub fn ready_for(&self, token_kind: &str) -> bool {
        match token_kind {
            "fcm" => self.fcm.is_some(),
            "apns" => self.apns.is_some(),
            _ => false,
        }
    }
}

pub fn load_state(app: &App) -> PushState {
    let section: PushSection = Config::load(&app.data_dir)
        .ok()
        .and_then(|c| c.push)
        .unwrap_or_default();
    let mut fcm_missing = Vec::new();
    let fcm = match resolve_secret(app, section.fcm_env()) {
        None => {
            fcm_missing.push(format!("{} is not set", section.fcm_env()));
            None
        }
        Some(raw) => {
            let text = materialize(&raw);
            match serde_json::from_str::<serde_json::Value>(&text) {
                Ok(j) => {
                    let get = |k: &str| j[k].as_str().unwrap_or("").to_string();
                    let creds = FcmCreds {
                        project_id: get("project_id"),
                        client_email: get("client_email"),
                        private_key_pem: get("private_key"),
                        token_uri: {
                            let t = get("token_uri");
                            if t.is_empty() {
                                "https://oauth2.googleapis.com/token".into()
                            } else {
                                t
                            }
                        },
                    };
                    if creds.project_id.is_empty()
                        || creds.client_email.is_empty()
                        || creds.private_key_pem.is_empty()
                    {
                        fcm_missing.push(
                            "service account JSON lacks project_id/client_email/private_key".into(),
                        );
                        None
                    } else {
                        Some(creds)
                    }
                }
                Err(e) => {
                    fcm_missing.push(format!("service account is not valid JSON: {e}"));
                    None
                }
            }
        }
    };
    let mut apns_missing = Vec::new();
    let key = resolve_secret(app, section.apns_env());
    if key.is_none() {
        apns_missing.push(format!("{} is not set", section.apns_env()));
    }
    for (value, name) in [
        (&section.apns_key_id, "[push] apns_key_id"),
        (&section.apns_team_id, "[push] apns_team_id"),
        (&section.apns_topic, "[push] apns_topic"),
    ] {
        if value.as_deref().unwrap_or("").trim().is_empty() {
            apns_missing.push(format!("{name} is not set"));
        }
    }
    let apns = if apns_missing.is_empty() {
        Some(ApnsCreds {
            key_pem: materialize(&key.unwrap_or_default()),
            key_id: section.apns_key_id.clone().unwrap_or_default(),
            team_id: section.apns_team_id.clone().unwrap_or_default(),
            topic: section.apns_topic.clone().unwrap_or_default(),
            sandbox: section.apns_sandbox,
        })
    } else {
        None
    };
    PushState {
        fcm,
        fcm_missing,
        apns,
        apns_missing,
    }
}

/// `GET /api/push/status`: what is configured, what is missing, and
/// how many registered devices could actually receive a push today.
pub fn push_status(app: &App) -> Response {
    let state = load_state(app);
    let devices = mobile_group::device_records(app);
    let reachable = devices
        .iter()
        .filter(|d| state.ready_for(d["token_kind"].as_str().unwrap_or("local")))
        .count();
    json_ok(serde_json::json!({
        "fcm": {"configured": state.fcm.is_some(), "missing": state.fcm_missing},
        "apns": {"configured": state.apns.is_some(), "missing": state.apns_missing},
        "devices_registered": devices.len(),
        "devices_reachable": reachable,
        "delivery": if reachable > 0 { "ready" } else { "registered_only" },
    }))
}

// --- JWT plumbing (ring; no JWT crate for two fixed shapes) ---

fn b64url(data: &[u8]) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
        out.push(ALPHABET[(n >> 18) as usize & 63] as char);
        out.push(ALPHABET[(n >> 12) as usize & 63] as char);
        if chunk.len() > 1 {
            out.push(ALPHABET[(n >> 6) as usize & 63] as char);
        }
        if chunk.len() > 2 {
            out.push(ALPHABET[n as usize & 63] as char);
        }
    }
    out
}

fn pem_der(pem: &str) -> Result<Vec<u8>, String> {
    let body: String = pem
        .lines()
        .filter(|l| !l.contains("-----"))
        .collect::<Vec<_>>()
        .join("");
    let body = body.trim();
    if body.is_empty() {
        return Err("empty PEM".into());
    }
    // Standard base64 decode, small enough to hand-roll.
    let val = |c: u8| -> Option<u32> {
        match c {
            b'A'..=b'Z' => Some((c - b'A') as u32),
            b'a'..=b'z' => Some((c - b'a' + 26) as u32),
            b'0'..=b'9' => Some((c - b'0' + 52) as u32),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    };
    let bytes: Vec<u8> = body.bytes().filter(|c| !c.is_ascii_whitespace()).collect();
    let mut out = Vec::new();
    for chunk in bytes.chunks(4) {
        let mut acc: u32 = 0;
        let mut n = 0;
        for &c in chunk {
            if c == b'=' {
                break;
            }
            acc = (acc << 6) | val(c).ok_or("PEM is not base64")?;
            n += 1;
        }
        match n {
            4 => out.extend_from_slice(&[(acc >> 16) as u8, (acc >> 8) as u8, acc as u8]),
            3 => out.extend_from_slice(&[(acc >> 10) as u8, (acc >> 2) as u8]),
            2 => out.push((acc >> 4) as u8),
            _ => return Err("PEM base64 is truncated".into()),
        }
    }
    Ok(out)
}

fn jwt(
    header: serde_json::Value,
    claims: serde_json::Value,
    sign: impl Fn(&[u8]) -> Result<Vec<u8>, String>,
) -> Result<String, String> {
    let unsigned = format!(
        "{}.{}",
        b64url(header.to_string().as_bytes()),
        b64url(claims.to_string().as_bytes())
    );
    let sig = sign(unsigned.as_bytes())?;
    Ok(format!("{unsigned}.{}", b64url(&sig)))
}

fn fcm_jwt(creds: &FcmCreds) -> Result<String, String> {
    let der = pem_der(&creds.private_key_pem)?;
    let key =
        ring::signature::RsaKeyPair::from_der(&der).map_err(|e| format!("FCM private key: {e}"))?;
    let now = now_secs();
    jwt(
        serde_json::json!({"alg": "RS256", "typ": "JWT"}),
        serde_json::json!({
            "iss": creds.client_email,
            "scope": "https://www.googleapis.com/auth/firebase.messaging",
            "aud": creds.token_uri,
            "iat": now,
            "exp": now + 3600,
        }),
        |msg| {
            let mut sig = vec![0u8; key.public().modulus_len()];
            key.sign(
                &ring::signature::RSA_PKCS1_SHA256,
                &ring::rand::SystemRandom::new(),
                msg,
                &mut sig,
            )
            .map_err(|e| format!("FCM sign: {e}"))?;
            Ok(sig)
        },
    )
}

fn apns_jwt(creds: &ApnsCreds) -> Result<String, String> {
    let der = pem_der(&creds.key_pem)?;
    let key = ring::signature::EcdsaKeyPair::from_pkcs8(
        &ring::signature::ECDSA_P256_SHA256_FIXED_SIGNING,
        &der,
        &ring::rand::SystemRandom::new(),
    )
    .map_err(|e| format!("APNs key: {e}"))?;
    jwt(
        serde_json::json!({"alg": "ES256", "kid": creds.key_id}),
        serde_json::json!({"iss": creds.team_id, "iat": now_secs()}),
        |msg| {
            key.sign(&ring::rand::SystemRandom::new(), msg)
                .map(|s| s.as_ref().to_vec())
                .map_err(|e| format!("APNs sign: {e}"))
        },
    )
}

fn https_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(std::time::Duration::from_secs(15)))
        .tls_config(
            ureq::tls::TlsConfig::builder()
                .root_certs(ureq::tls::RootCerts::PlatformVerifier)
                .build(),
        )
        .build()
        .into()
}

fn fcm_access_token(creds: &FcmCreds) -> Result<String, String> {
    let assertion = fcm_jwt(creds)?;
    let mut resp = https_agent()
        .post(&creds.token_uri)
        .send_form([
            ("grant_type", "urn:ietf:params:oauth:grant-type:jwt-bearer"),
            ("assertion", assertion.as_str()),
        ])
        .map_err(|e| format!("FCM token exchange: {e}"))?;
    let body: serde_json::Value = resp
        .body_mut()
        .read_json()
        .map_err(|e| format!("FCM token response: {e}"))?;
    body["access_token"]
        .as_str()
        .map(str::to_string)
        .ok_or_else(|| format!("FCM token exchange refused: {body}"))
}

pub fn fcm_payload(
    token: &str,
    title: &str,
    body: &str,
    data: &serde_json::Value,
) -> serde_json::Value {
    let mut message = serde_json::json!({
        "token": token,
        "notification": {"title": title, "body": body},
    });
    if let Some(obj) = data.as_object() {
        if !obj.is_empty() {
            // FCM data values must be strings.
            message["data"] = serde_json::json!(obj
                .iter()
                .map(|(k, v)| (
                    k.clone(),
                    serde_json::json!(v
                        .as_str()
                        .map(str::to_string)
                        .unwrap_or_else(|| v.to_string()))
                ))
                .collect::<serde_json::Map<_, _>>());
        }
    }
    serde_json::json!({"message": message})
}

pub fn apns_payload(title: &str, body: &str, data: &serde_json::Value) -> serde_json::Value {
    let mut payload = serde_json::json!({
        "aps": {"alert": {"title": title, "body": body}, "sound": "default"},
    });
    if let Some(obj) = data.as_object() {
        for (k, v) in obj {
            if k != "aps" {
                payload[k] = v.clone();
            }
        }
    }
    payload
}

fn send_fcm(
    creds: &FcmCreds,
    access_token: &str,
    token: &str,
    title: &str,
    body: &str,
    data: &serde_json::Value,
) -> Result<String, String> {
    let mut url = url::Url::parse("https://fcm.googleapis.com/v1/projects/")
        .map_err(|e| format!("FCM url: {e}"))?;
    url.path_segments_mut()
        .map_err(|_| "FCM url: cannot-be-a-base".to_string())?
        .push(&creds.project_id)
        .push("messages:send");
    let url = url.to_string();
    let mut resp = https_agent()
        .post(&url)
        .header("Authorization", &format!("Bearer {access_token}"))
        .send_json(fcm_payload(token, title, body, data))
        .map_err(|e| format!("FCM send: {e}"))?;
    let status = resp.status().as_u16();
    let text = resp.body_mut().read_to_string().unwrap_or_default();
    if (200..300).contains(&status) {
        let name = serde_json::from_str::<serde_json::Value>(&text)
            .ok()
            .and_then(|j| j["name"].as_str().map(str::to_string))
            .unwrap_or_default();
        Ok(name)
    } else {
        Err(format!(
            "FCM refused ({status}): {}",
            text.chars().take(300).collect::<String>()
        ))
    }
}

fn send_apns(
    creds: &ApnsCreds,
    token: &str,
    title: &str,
    body: &str,
    data: &serde_json::Value,
) -> Result<String, String> {
    let host = if creds.sandbox {
        "api.sandbox.push.apple.com"
    } else {
        "api.push.apple.com"
    };
    let mut url = url::Url::parse(&format!("https://{host}/3/device/"))
        .map_err(|e| format!("APNs url: {e}"))?;
    url.path_segments_mut()
        .map_err(|_| "APNs url: cannot-be-a-base".to_string())?
        .push(token);
    let client = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .map_err(|e| format!("APNs client: {e}"))?;
    let resp = client
        .post(url)
        .header("authorization", format!("bearer {}", apns_jwt(creds)?))
        .header("apns-topic", &creds.topic)
        .header("apns-push-type", "alert")
        .json(&apns_payload(title, body, data))
        .send()
        .map_err(|e| format!("APNs send: {e}"))?;
    let status = resp.status().as_u16();
    let apns_id = resp
        .headers()
        .get("apns-id")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    if (200..300).contains(&status) {
        Ok(apns_id)
    } else {
        let text = resp.text().unwrap_or_default();
        Err(format!(
            "APNs refused ({status}): {}",
            text.chars().take(300).collect::<String>()
        ))
    }
}

/// Dispatch to every registered device (or one, by id). Each result
/// says exactly what happened to that device: sent (with the
/// provider's message id), not_configured, no_push_token, or failed.
pub fn dispatch(
    app: &App,
    title: &str,
    body: &str,
    data: &serde_json::Value,
    only_device: Option<&str>,
) -> Vec<serde_json::Value> {
    let state = load_state(app);
    let devices = mobile_group::device_records(app);
    // One token exchange per dispatch, only if an FCM device needs it.
    let mut fcm_token: Option<Result<String, String>> = None;
    let mut results = Vec::new();
    for device in &devices {
        let id = device["id"].as_str().unwrap_or("");
        if only_device.is_some_and(|only| only != id) {
            continue;
        }
        let kind = device["token_kind"].as_str().unwrap_or("local");
        let token = device["push_token"].as_str().unwrap_or("");
        let base = serde_json::json!({
            "device_id": id,
            "name": device["name"],
            "platform": device["platform"],
            "token_kind": kind,
        });
        let mut result = base;
        match kind {
            "fcm" => match &state.fcm {
                None => {
                    result["status"] = "not_configured".into();
                    result["detail"] = serde_json::json!(state.fcm_missing.join("; "));
                }
                Some(creds) => {
                    let access = fcm_token.get_or_insert_with(|| fcm_access_token(creds));
                    match access {
                        Err(e) => {
                            result["status"] = "failed".into();
                            result["detail"] = serde_json::json!(e);
                        }
                        Ok(access) => match send_fcm(creds, access, token, title, body, data) {
                            Ok(name) => {
                                result["status"] = "sent".into();
                                result["provider_id"] = serde_json::json!(name);
                            }
                            Err(e) => {
                                result["status"] = "failed".into();
                                result["detail"] = serde_json::json!(e);
                            }
                        },
                    }
                }
            },
            "apns" => match &state.apns {
                None => {
                    result["status"] = "not_configured".into();
                    result["detail"] = serde_json::json!(state.apns_missing.join("; "));
                }
                Some(creds) => match send_apns(creds, token, title, body, data) {
                    Ok(apns_id) => {
                        result["status"] = "sent".into();
                        result["provider_id"] = serde_json::json!(apns_id);
                    }
                    Err(e) => {
                        result["status"] = "failed".into();
                        result["detail"] = serde_json::json!(e);
                    }
                },
            },
            _ => {
                result["status"] = "no_push_token".into();
                result["detail"] = "registered with a local install id, not a push token".into();
            }
        }
        results.push(result);
    }
    results
}

/// `POST /api/push/send` {title, body, data?, device_id?}
pub fn push_send(app: &App, req: &Request) -> Response {
    let body = match body_json(req) {
        Ok(b) => b,
        Err(r) => return r,
    };
    let title = body["title"].as_str().unwrap_or("").trim();
    let text = body["body"].as_str().unwrap_or("").trim();
    if title.is_empty() || text.is_empty() {
        return bad_json("a push needs a title and a body");
    }
    let data = if body["data"].is_object() {
        body["data"].clone()
    } else {
        serde_json::json!({})
    };
    let results = dispatch(app, title, text, &data, body["device_id"].as_str());
    let sent = results.iter().filter(|r| r["status"] == "sent").count();
    json_ok(serde_json::json!({"sent": sent, "results": results}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn b64url_and_pem_round_trip() {
        assert_eq!(b64url(b"hello?"), "aGVsbG8_");
        assert_eq!(
            pem_der("-----BEGIN KEY-----\naGVsbG8=\n-----END KEY-----").unwrap(),
            b"hello"
        );
        assert!(pem_der("-----BEGIN KEY-----\n!!!\n-----END KEY-----").is_err());
    }

    #[test]
    fn payloads_carry_title_body_and_data() {
        let data = serde_json::json!({"run_id": "r1", "n": 3});
        let fcm = fcm_payload("tok", "T", "B", &data);
        assert_eq!(fcm["message"]["token"], "tok");
        assert_eq!(fcm["message"]["notification"]["title"], "T");
        assert_eq!(fcm["message"]["data"]["n"], "3", "FCM data is strings");
        let apns = apns_payload("T", "B", &data);
        assert_eq!(apns["aps"]["alert"]["body"], "B");
        assert_eq!(apns["run_id"], "r1");
    }

    #[test]
    fn apns_jwt_signs_with_a_real_p256_key() {
        let rng = ring::rand::SystemRandom::new();
        let pkcs8 = ring::signature::EcdsaKeyPair::generate_pkcs8(
            &ring::signature::ECDSA_P256_SHA256_FIXED_SIGNING,
            &rng,
        )
        .unwrap();
        // PEM-encode the DER the way Apple hands over a .p8.
        let der = pkcs8.as_ref();
        let mut b64 = String::new();
        const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        for chunk in der.chunks(3) {
            let b = [
                chunk[0],
                *chunk.get(1).unwrap_or(&0),
                *chunk.get(2).unwrap_or(&0),
            ];
            let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
            b64.push(A[(n >> 18) as usize & 63] as char);
            b64.push(A[(n >> 12) as usize & 63] as char);
            b64.push(if chunk.len() > 1 {
                A[(n >> 6) as usize & 63] as char
            } else {
                '='
            });
            b64.push(if chunk.len() > 2 {
                A[n as usize & 63] as char
            } else {
                '='
            });
        }
        let creds = ApnsCreds {
            key_pem: format!("-----BEGIN PRIVATE KEY-----\n{b64}\n-----END PRIVATE KEY-----"),
            key_id: "ABC123".into(),
            team_id: "TEAM42".into(),
            topic: "dev.pantheon.app".into(),
            sandbox: true,
        };
        let token = apns_jwt(&creds).expect("jwt");
        let parts: Vec<&str> = token.split('.').collect();
        assert_eq!(parts.len(), 3);
        assert_eq!(parts[2].len(), 86, "ES256 signature is 64 bytes b64url");
    }
}
