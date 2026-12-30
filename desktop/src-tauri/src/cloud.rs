//! Cloud accounts for deployments: the approval-gated `pantheon_cloud_cli` tool
//! (cloud/deploy.rs) runs the Vercel, Wrangler, Railway, AWS and Google Cloud
//! CLIs in a task's checkout, signed in with the connected account. Keys live in
//! the OS secure store; settings that are not secret (accounts, regions, teams)
//! are kept beside them as one JSON value.
pub mod aws;
pub mod cloudflare;
pub mod commands;
pub mod deploy;
pub mod http;

use serde::{Deserialize, Serialize};

use crate::secret_store;

const SERVICE: &str = "app.pantheon.cloud";

/// Non-secret connection settings, stored as one JSON value in the secure store.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    pub cloudflare_account: Option<String>,
    /// AWS CLI profile (none: the default credential chain) and region.
    pub aws_profile: Option<String>,
    pub aws_region: Option<String>,
    /// Vercel team slug for deploys, when not the personal account.
    pub vercel_team: Option<String>,
    /// Railway workspace for new projects, when the token reaches more than one.
    pub railway_workspace: Option<String>,
    /// Google Cloud uses the gcloud CLI's own login; Pantheon stores the project and region.
    pub gcloud_project: Option<String>,
    pub gcloud_region: Option<String>,
}
pub fn settings() -> Settings {
    secret_store::get(SERVICE, "settings")
        .and_then(|json| serde_json::from_str(&json).ok())
        .unwrap_or_default()
}
pub fn save_settings(settings: &Settings) -> crate::Result<()> {
    secret_store::set(
        SERVICE,
        "settings",
        &serde_json::to_string(settings).map_err(|e| e.to_string())?,
    )
}
pub fn secret(name: &str) -> Option<String> {
    secret_store::get(SERVICE, name)
}
pub fn set_secret(name: &str, value: &str) -> crate::Result<()> {
    secret_store::set(SERVICE, name, value)
}
pub fn remove_secret(name: &str) {
    secret_store::remove(SERVICE, name);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_round_trip_through_the_secure_store() {
        let saved = Settings {
            cloudflare_account: Some("0123456789abcdef0123456789abcdef".into()),
            aws_region: Some("us-east-1".into()),
            ..Settings::default()
        };
        save_settings(&saved).unwrap();
        assert_eq!(settings(), saved);
    }

    #[test]
    fn settings_from_an_older_build_still_load() {
        let legacy = r#"{"daytonaApiUrl":"https://example.test","cloudflareSandboxes":["a"],"providers":{"vercel":{"projectId":"prj_x"}},"awsRegion":"eu-west-1"}"#;
        let settings: Settings = serde_json::from_str(legacy).unwrap();
        assert_eq!(settings.aws_region.as_deref(), Some("eu-west-1"));
        assert_eq!(settings.cloudflare_account, None);
    }
}
