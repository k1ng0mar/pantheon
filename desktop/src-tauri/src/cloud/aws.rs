//! The user's AWS CLI login (profiles, SSO or `aws login`) for deployments: the
//! approval-gated `pantheon_cloud_cli` tool (cloud/deploy.rs) runs the CLI in a
//! task's checkout with the connected profile and region in its environment.
use serde_json::Value;
use std::{process::Command, time::Duration};

use crate::workspace::run_process;

const QUICK: Duration = Duration::from_secs(90);

#[derive(Clone, Debug, PartialEq)]
pub struct Aws {
    pub profile: Option<String>,
    pub region: String,
}

/// The first line of an AWS CLI error, without the "An error occurred" boilerplate.
pub fn cli_error(stderr: &str) -> String {
    let line = stderr
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("The AWS CLI failed.");
    let line = line.trim_start_matches("aws: [ERROR]: ");
    if line.contains("Unable to locate credentials")
        || line.contains("Token has expired")
        || line.contains("ExpiredToken")
        || line.contains("SSO session")
    {
        return "AWS credentials are missing or expired. Run `aws login` (or `aws sso login`) in a terminal, then try again.".into();
    }
    match line
        .split_once(" operation: ")
        .or_else(|| line.split_once("): "))
    {
        Some((_, message)) => format!("AWS: {message}"),
        None => format!("AWS: {line}"),
    }
}

impl Aws {
    pub fn connected() -> Result<Self, String> {
        let settings = super::settings();
        let region = settings
            .aws_region
            .ok_or("Connect AWS in Settings → Cloud first.")?;
        Ok(Aws {
            profile: settings.aws_profile,
            region,
        })
    }
    pub fn command(&self, args: &[&str]) -> Result<Command, String> {
        let aws = crate::token_saver::find_tool("aws").ok_or("The AWS CLI is not installed. Install it (brew install awscli), sign in with `aws login`, then connect again.")?;
        let mut command = Command::new(aws);
        command
            .args(args)
            .args([
                "--region",
                &self.region,
                "--output",
                "json",
                "--no-cli-pager",
            ])
            .env("AWS_PAGER", "");
        if let Some(profile) = &self.profile {
            command.args(["--profile", profile]);
        }
        Ok(command)
    }
    pub fn call(&self, args: &[&str], timeout: Duration) -> Result<Value, String> {
        let out = run_process(self.command(args)?, "AWS", 4 << 20, timeout)?;
        if !out.status.success() {
            return Err(cli_error(&String::from_utf8_lossy(&out.stderr.bytes)));
        }
        let text = String::from_utf8_lossy(&out.stdout.bytes);
        if text.trim().is_empty() {
            Ok(Value::Null)
        } else {
            serde_json::from_str(&text)
                .map_err(|_| "The AWS CLI returned unreadable output.".into())
        }
    }

    pub fn identity(&self) -> Result<String, String> {
        let who = self.call(&["sts", "get-caller-identity"], QUICK)?;
        Ok(format!(
            "{} in {}",
            who["Arn"]
                .as_str()
                .unwrap_or("unknown")
                .rsplit('/')
                .next()
                .unwrap_or("unknown"),
            self.region
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explains_cli_errors_and_expired_logins() {
        assert_eq!(cli_error("\nAn error occurred (UnauthorizedOperation) when calling the RunInstances operation: You are not authorized.\n"), "AWS: You are not authorized.");
        assert!(cli_error(
            "Unable to locate credentials. You can configure credentials by running \"aws login\"."
        )
        .contains("aws login"));
        assert!(
            cli_error("aws: [ERROR]: Token has expired and refresh failed").contains("expired")
        );
    }
    #[test]
    fn the_cli_uses_the_chosen_profile_and_region() {
        if crate::token_saver::find_tool("aws").is_none() {
            return;
        }
        let command = Aws {
            profile: Some("work".into()),
            region: "eu-west-1".into(),
        }
        .command(&["sts", "get-caller-identity"])
        .unwrap();
        let args: Vec<String> = command
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            args,
            [
                "sts",
                "get-caller-identity",
                "--region",
                "eu-west-1",
                "--output",
                "json",
                "--no-cli-pager",
                "--profile",
                "work"
            ]
        );
    }
}
