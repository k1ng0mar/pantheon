//! IPC for Settings → Cloud: the deploy connections of `cloud/deploy.rs`.
use serde::Serialize;
use serde_json::Value;
use std::time::Duration;
use tauri::{AppHandle, Emitter};

use super::aws::Aws;
use super::http::block;
use crate::Result;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Connection {
    pub provider: &'static str,
    pub connected: bool,
    /// Non-secret details shown in Settings, such as an API URL or account.
    pub detail: Option<String>,
}

pub fn connections() -> Vec<Connection> {
    let settings = super::settings();
    vec![
        Connection {
            provider: "cloudflare",
            connected: super::secret("cloudflare_token").is_some()
                && settings.cloudflare_account.is_some(),
            detail: settings.cloudflare_account.clone(),
        },
        Connection {
            provider: "aws",
            connected: settings.aws_region.is_some(),
            detail: settings.aws_region.map(|region| {
                format!(
                    "{} · {region}",
                    settings
                        .aws_profile
                        .unwrap_or_else(|| "default profile".into())
                )
            }),
        },
        Connection {
            provider: "vercel",
            connected: super::secret("vercel_token").is_some(),
            detail: settings.vercel_team,
        },
        Connection {
            provider: "railway",
            connected: super::secret("railway_token").is_some(),
            detail: settings.railway_workspace,
        },
        Connection {
            provider: "gcloud",
            connected: settings.gcloud_project.is_some(),
            detail: settings
                .gcloud_project
                .map(|project| match settings.gcloud_region {
                    Some(region) => format!("{project} · {region}"),
                    None => project,
                }),
        },
    ]
}

#[tauri::command]
pub async fn cloud_connections() -> Result<Vec<Connection>> {
    crate::blocking(|| Ok(connections())).await
}

/// Check the credentials with a real request before saving them.
#[tauri::command]
pub async fn cloud_connect(
    app: AppHandle,
    provider: String,
    key: String,
    options: Value,
) -> Result<Vec<Connection>> {
    crate::blocking(move || {
        let text = |name: &str| options[name].as_str().map(str::trim).filter(|v| !v.is_empty()).map(str::to_string);
        match provider.as_str() {
            "cloudflare" => {
                let account = text("account").ok_or("Enter your Cloudflare account ID.")?;
                if !account.bytes().all(|b| b.is_ascii_hexdigit()) || account.len() != 32 {
                    return Err("A Cloudflare account ID is 32 hexadecimal characters (Workers & Pages → Account details).".into());
                }
                block(super::cloudflare::verify_token(key.trim(), &account))?;
                super::set_secret("cloudflare_token", key.trim())?;
                let mut settings = super::settings();
                settings.cloudflare_account = Some(account);
                super::save_settings(&settings)?;
            }
            "vercel" => {
                let team = text("team");
                block(verify_vercel(key.trim(), team.as_deref()))?;
                super::set_secret("vercel_token", key.trim())?;
                let mut settings = super::settings();
                settings.vercel_team = team;
                super::save_settings(&settings)?;
            }
            "railway" => {
                let workspace = text("workspace");
                block(verify_railway(RAILWAY_API, key.trim(), workspace.as_deref()))?;
                super::set_secret("railway_token", key.trim())?;
                let mut settings = super::settings();
                settings.railway_workspace = workspace;
                super::save_settings(&settings)?;
            }
            // Google Cloud uses gcloud's own login; Pantheon stores only the project and region.
            "gcloud" => {
                let project = text("project").ok_or("Enter your Google Cloud project ID.")?;
                if project.len() > 100 || project.starts_with('-') || !project.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-.:".contains(&b)) {
                    return Err("That does not look like a Google Cloud project ID (for example my-app-123456).".into());
                }
                let region = text("region");
                if region.as_deref().is_some_and(|r| r.len() > 32 || !r.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')) {
                    return Err("That does not look like a Google Cloud region (for example us-central1).".into());
                }
                super::deploy::gcloud_verify(&project, region.as_deref())?;
                let mut settings = super::settings();
                settings.gcloud_project = Some(project);
                settings.gcloud_region = region;
                super::save_settings(&settings)?;
            }
            // AWS uses the CLI's own login; Pantheon stores only the profile and region.
            "aws" => {
                let region = text("region").ok_or("Choose an AWS region, such as us-east-1.")?;
                if !region.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-') || region.len() > 32 {
                    return Err("That does not look like an AWS region (for example us-east-1).".into());
                }
                let profile = text("profile");
                if profile.as_deref().is_some_and(|p| p.len() > 128 || p.starts_with('-') || p.chars().any(char::is_whitespace)) {
                    return Err("That does not look like an AWS CLI profile name.".into());
                }
                Aws { profile: profile.clone(), region: region.clone() }.identity()?;
                let mut settings = super::settings();
                settings.aws_profile = profile;
                settings.aws_region = Some(region);
                super::save_settings(&settings)?;
            }
            _ => return Err("Unknown cloud provider.".into()),
        }
        let _ = app.emit("vm-changed", serde_json::json!({}));
        Ok(connections())
    })
    .await
}

/// A Vercel team slug or `team_…` id; it becomes a URL path segment.
fn valid_vercel_team(team: &str) -> bool {
    !team.is_empty()
        && team.len() <= 100
        && team != "."
        && team != ".."
        && team
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

async fn verify_vercel(token: &str, team: Option<&str>) -> Result<()> {
    if team.is_some_and(|team| !valid_vercel_team(team)) {
        return Err("That does not look like a Vercel team slug or team ID.".into());
    }
    let client = super::http::client(Duration::from_secs(30))?;
    let url = match team {
        Some(team) => format!("https://api.vercel.com/v2/teams/{team}"),
        None => "https://api.vercel.com/v2/user".into(),
    };
    super::http::send("Vercel", client.get(url).bearer_auth(token))
        .await
        .map(|_| ())
}

const RAILWAY_API: &str = "https://backboard.railway.com/graphql/v2";

/// An account token can read `me`; a workspace token only its own workspace.
async fn verify_railway(api: &str, token: &str, workspace: Option<&str>) -> Result<()> {
    let client = super::http::client(Duration::from_secs(30))?;
    let body = match workspace {
        Some(id) => {
            serde_json::json!({"query": "query($id: String!) { workspace(workspaceId: $id) { id } }", "variables": {"id": id}})
        }
        None => serde_json::json!({"query": "{ me { id } }"}),
    };
    let reply =
        super::http::send("Railway", client.post(api).bearer_auth(token).json(&body)).await?;
    if reply["data"]["me"]["id"].is_string() || reply["data"]["workspace"]["id"].is_string() {
        return Ok(());
    }
    // GraphQL reports a bad token or an unknown workspace with HTTP 200 and an errors list.
    Err(match (workspace, reply["errors"][0]["message"].as_str()) {
        (Some(_), Some(message)) if !message.to_ascii_lowercase().contains("not authorized") => format!("Railway: {}", message.chars().take(200).collect::<String>()),
        (None, _) => "Railway refused the token. Use an account token, or a workspace token with its workspace ID.".into(),
        _ => "Railway refused the token for that workspace. Check the token and the workspace ID.".into(),
    })
}

#[tauri::command]
pub async fn cloud_disconnect(app: AppHandle, provider: String) -> Result<Vec<Connection>> {
    crate::blocking(move || {
        match provider.as_str() {
            "cloudflare" => {
                super::remove_secret("cloudflare_token");
                let mut settings = super::settings();
                settings.cloudflare_account = None;
                super::save_settings(&settings)?;
            }
            "vercel" => {
                super::remove_secret("vercel_token");
                let mut settings = super::settings();
                settings.vercel_team = None;
                super::save_settings(&settings)?;
            }
            "railway" => {
                super::remove_secret("railway_token");
                let mut settings = super::settings();
                settings.railway_workspace = None;
                super::save_settings(&settings)?;
            }
            "gcloud" => {
                let mut settings = super::settings();
                settings.gcloud_project = None;
                settings.gcloud_region = None;
                super::save_settings(&settings)?;
            }
            "aws" => {
                let mut settings = super::settings();
                settings.aws_profile = None;
                settings.aws_region = None;
                super::save_settings(&settings)?;
            }
            _ => return Err("Unknown cloud provider.".into()),
        }
        let _ = app.emit("vm-changed", serde_json::json!({}));
        Ok(connections())
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cloud::http::mock;

    #[tokio::test]
    async fn vercel_team_is_a_safe_url_segment() {
        for bad in ["", "a/b", "team?x=1", "team#frag", "team%2F", "a b"] {
            assert!(verify_vercel("tok", Some(bad)).await.is_err(), "{bad}");
        }
        let long = "x".repeat(101);
        assert!(verify_vercel("tok", Some(&long)).await.is_err());
        assert!(valid_vercel_team("team_Ab12"));
        assert!(valid_vercel_team("my-team"));
        assert!(!valid_vercel_team("a/b"));
        assert!(!valid_vercel_team("."));
        assert!(!valid_vercel_team(".."));
    }

    #[tokio::test]
    async fn verifies_railway_account_and_workspace_tokens() {
        let (base, seen) = mock::serve(|request, _| match request.authorization.as_deref() {
            Some("Bearer account") if request.body.contains("me {") => {
                (200, r#"{"data":{"me":{"id":"u1"}}}"#)
            }
            Some("Bearer workspace") if request.body.contains(r#""id":"ws-1""#) => {
                (200, r#"{"data":{"workspace":{"id":"ws-1"}}}"#)
            }
            Some("Bearer workspace") => (
                200,
                r#"{"data":{"workspace":null},"errors":[{"message":"Workspace not found"}]}"#,
            ),
            _ => (
                200,
                r#"{"data":null,"errors":[{"message":"Not Authorized"}]}"#,
            ),
        });
        let api = format!("{base}/graphql/v2");
        verify_railway(&api, "account", None).await.unwrap();
        verify_railway(&api, "workspace", Some("ws-1"))
            .await
            .unwrap();
        assert!(verify_railway(&api, "workspace", None)
            .await
            .unwrap_err()
            .contains("workspace token with its workspace ID"));
        assert_eq!(
            verify_railway(&api, "workspace", Some("ws-2"))
                .await
                .unwrap_err(),
            "Railway: Workspace not found"
        );
        assert!(verify_railway(&api, "bad", Some("ws-1"))
            .await
            .unwrap_err()
            .contains("refused the token"));
        let seen = seen.lock().unwrap();
        assert!(seen
            .iter()
            .all(|r| r.method == "POST" && r.path == "/graphql/v2"));
    }
}
