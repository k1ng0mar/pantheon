//! Cloudflare account connection for deployments: the API token's account ID is
//! stored with it, and Wrangler (cloud/deploy.rs) runs with both in its
//! environment. No Pantheon code runs in the account.
use std::time::Duration;

use super::http;

const SERVICE: &str = "Cloudflare";

/// Check an API token against the account: account-owned tokens verify under the
/// account, user tokens under the user.
pub async fn verify_token(token: &str, account: &str) -> Result<(), String> {
    let client = http::client(Duration::from_secs(30))?;
    let account_check = http::send(
        SERVICE,
        client
            .get(format!(
                "https://api.cloudflare.com/client/v4/accounts/{account}/tokens/verify"
            ))
            .bearer_auth(token),
    )
    .await;
    if account_check.is_ok() {
        return Ok(());
    }
    http::send(
        SERVICE,
        client
            .get("https://api.cloudflare.com/client/v4/user/tokens/verify")
            .bearer_auth(token),
    )
    .await
    .map(|_| ())
}
