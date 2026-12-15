//! `/browser [connect|disconnect|status]`: attach the `browser_*` tools
//! to a local Chromium-family browser over its DevTools endpoint.
//!
//! `connect` probes the endpoint's `/json/version` for the
//! `webSocketDebuggerUrl` and hands that URL to the `chromiumoxide`
//! backend (`BrowserToolConfig::remote_cdp_url`), so the next registry
//! build drives the running browser instead of launching one. When no
//! debugger answers, it launches a Chromium-family binary headless with
//! `--remote-debugging-port` and attaches to that. `disconnect` clears
//! the attachment (and stops a browser this command launched) and the
//! tools go back to launching their own instance. Session-scoped: the
//! attachment is never written to config.toml.

use std::path::PathBuf;
use std::time::Duration;

/// Default DevTools endpoint: a browser started with
/// `--remote-debugging-port=9222`.
pub const DEFAULT_ENDPOINT: &str = "http://127.0.0.1:9222";

/// What `/browser ...` asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BrowserCommand {
    Status,
    Connect { endpoint: String },
    Disconnect,
}

/// Parse the text after `/browser`. Bare means status.
pub fn parse_browser_command(rest: &str) -> Result<BrowserCommand, String> {
    let usage = "usage: /browser [connect [endpoint]|disconnect|status]";
    let rest = rest.trim();
    if rest.is_empty() || rest == "status" {
        return Ok(BrowserCommand::Status);
    }
    if rest == "disconnect" {
        return Ok(BrowserCommand::Disconnect);
    }
    if rest == "connect" {
        return Ok(BrowserCommand::Connect {
            endpoint: DEFAULT_ENDPOINT.to_string(),
        });
    }
    if let Some(url) = rest.strip_prefix("connect ") {
        let url = url.trim();
        if url.is_empty() || url.contains(char::is_whitespace) {
            return Err(usage.to_string());
        }
        return Ok(BrowserCommand::Connect {
            endpoint: normalize_endpoint(url),
        });
    }
    Err(usage.to_string())
}

/// Accept a bare `host:port` as well as a full URL; drop a trailing `/`.
/// Anything else passes through and fails at probe time with its own
/// error, so a typo is reported, not silently rewritten.
pub fn normalize_endpoint(raw: &str) -> String {
    let raw = raw.trim().trim_end_matches('/');
    if raw.starts_with("http://") || raw.starts_with("https://") {
        raw.to_string()
    } else {
        format!("http://{raw}")
    }
}

/// Port the endpoint listens on, for the auto-launch fallback.
pub fn endpoint_port(endpoint: &str) -> u16 {
    let after_scheme = endpoint.split("://").nth(1).unwrap_or(endpoint);
    let host_port = after_scheme.split('/').next().unwrap_or(after_scheme);
    host_port
        .rsplit(':')
        .next()
        .and_then(|p| p.parse::<u16>().ok())
        .unwrap_or(9222)
}

/// What a debugger answers on `/json/version`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DebuggerInfo {
    /// e.g. `Chrome/142.0.0.0`.
    pub browser: String,
    /// `ws://...` URL the CDP driver connects to.
    pub ws_url: String,
    pub protocol_version: String,
}

/// Probe `{endpoint}/json/version` for the debugger's websocket URL.
/// A refused connection means no debugger is listening, which the
/// caller treats as "launch one" rather than an error.
pub fn probe_debugger(endpoint: &str) -> Result<DebuggerInfo, String> {
    let url = format!("{}/json/version", endpoint.trim_end_matches('/'));
    let agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(3)))
        .http_status_as_error(false)
        .build()
        .new_agent();
    let resp = agent
        .get(&url)
        .call()
        .map_err(|e| format!("no debugger at {endpoint} ({e})"))?;
    if resp.status() != 200 {
        return Err(format!(
            "no debugger at {endpoint} (HTTP {})",
            resp.status()
        ));
    }
    let text = resp
        .into_body()
        .read_to_string()
        .map_err(|e| format!("could not read {url} ({e})"))?;
    let v: serde_json::Value = serde_json::from_str(&text)
        .map_err(|e| format!("bad /json/version from {endpoint} ({e})"))?;
    let ws_url = v
        .get("webSocketDebuggerUrl")
        .and_then(|x| x.as_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("{endpoint} answered but gave no webSocketDebuggerUrl"))?
        .to_string();
    Ok(DebuggerInfo {
        browser: v
            .get("Browser")
            .and_then(|x| x.as_str())
            .unwrap_or("Chromium")
            .to_string(),
        ws_url,
        protocol_version: v
            .get("Protocol-Version")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string(),
    })
}

/// Chromium-family binaries, in the order to try. `CHROME_BIN` wins when
/// set: an operator with an unusual install names it there.
pub const BROWSER_BINARIES: &[&str] = &[
    "google-chrome-stable",
    "google-chrome",
    "chromium",
    "chromium-browser",
    "brave-browser",
    "brave",
    "microsoft-edge-stable",
    "microsoft-edge",
    "msedge",
];

/// First candidate found on PATH, or `None` when this machine has no
/// Chromium-family browser to launch.
pub fn find_chromium_binary() -> Option<PathBuf> {
    if let Ok(bin) = std::env::var("CHROME_BIN") {
        let bin = bin.trim();
        if !bin.is_empty() {
            let p = PathBuf::from(bin);
            if p.exists() {
                return Some(p);
            }
        }
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    for dir in std::env::split_paths(&path) {
        for name in BROWSER_BINARIES {
            let p = dir.join(name);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

/// Launch a headless browser with remote debugging on `port`, then wait
/// (up to ~8s) for its `/json/version` to answer. The child handle is
/// returned so the caller can stop exactly the browser it launched;
/// a pre-existing browser is never killed by `disconnect`.
pub fn launch_chromium(port: u16) -> Result<(std::process::Child, PathBuf), String> {
    let bin = find_chromium_binary().ok_or_else(|| {
        format!(
            "no debugger at http://127.0.0.1:{port} and no Chromium-family browser found (looked for: {}) - start Chrome, Brave, Chromium or Edge with --remote-debugging-port={port}, or set CHROME_BIN",
            BROWSER_BINARIES.join(", ")
        )
    })?;
    let mut child = std::process::Command::new(&bin)
        .args([
            "--headless=new",
            &format!("--remote-debugging-port={port}"),
            "--no-first-run",
            "--disable-gpu",
            "about:blank",
        ])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| format!("could not launch {} ({e})", bin.display()))?;
    let endpoint = format!("http://127.0.0.1:{port}");
    for _ in 0..32 {
        match child.try_wait() {
            Ok(Some(status)) => {
                return Err(format!(
                    "launched {} but it exited ({status}) before answering on {port}",
                    bin.display()
                ));
            }
            Ok(None) => {}
            Err(e) => return Err(format!("could not watch {} ({e})", bin.display())),
        }
        if probe_debugger(&endpoint).is_ok() {
            return Ok((child, bin));
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    Err(format!(
        "launched {} but it did not answer on {endpoint} within 8s - run /browser connect again to attach, or check the browser",
        bin.display()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    #[test]
    fn parse_accepts_status_connect_disconnect() {
        assert_eq!(parse_browser_command(""), Ok(BrowserCommand::Status));
        assert_eq!(parse_browser_command("status"), Ok(BrowserCommand::Status));
        assert_eq!(
            parse_browser_command("disconnect"),
            Ok(BrowserCommand::Disconnect)
        );
        assert_eq!(
            parse_browser_command("connect"),
            Ok(BrowserCommand::Connect {
                endpoint: DEFAULT_ENDPOINT.to_string()
            })
        );
        assert_eq!(
            parse_browser_command("connect http://127.0.0.1:9333/"),
            Ok(BrowserCommand::Connect {
                endpoint: "http://127.0.0.1:9333".to_string()
            })
        );
        assert_eq!(
            parse_browser_command("connect 127.0.0.1:9223"),
            Ok(BrowserCommand::Connect {
                endpoint: "http://127.0.0.1:9223".to_string()
            })
        );
        assert!(parse_browser_command("bogus").is_err());
        assert!(parse_browser_command("connect a b").is_err());
    }

    #[test]
    fn endpoint_port_reads_the_port_or_defaults() {
        assert_eq!(endpoint_port("http://127.0.0.1:9222"), 9222);
        assert_eq!(endpoint_port("http://127.0.0.1:9333/"), 9333);
        assert_eq!(endpoint_port("http://127.0.0.1"), 9222);
    }

    /// Serve one canned `/json/version` reply, then return the port.
    fn serve_version_once() -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        std::thread::spawn(move || {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let mut buf = Vec::new();
            let mut byte = [0u8; 1];
            while !buf.ends_with(b"\r\n\r\n") {
                match stream.read(&mut byte) {
                    Ok(0) | Err(_) => return,
                    Ok(_) => buf.push(byte[0]),
                }
            }
            let body = format!(
                r#"{{"Browser":"Chrome/142.0.0.0","Protocol-Version":"1.3","webSocketDebuggerUrl":"ws://127.0.0.1:{port}/devtools/browser/abc"}}"#
            );
            let _ = stream.write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            );
            let _ = stream.flush();
        });
        port
    }

    #[test]
    fn probe_reads_the_websocket_url() {
        let port = serve_version_once();
        let info = probe_debugger(&format!("http://127.0.0.1:{port}")).expect("probe");
        assert_eq!(info.browser, "Chrome/142.0.0.0");
        assert_eq!(
            info.ws_url,
            format!("ws://127.0.0.1:{port}/devtools/browser/abc")
        );
        assert_eq!(info.protocol_version, "1.3");
    }

    #[test]
    fn probe_reports_no_debugger_plainly() {
        // Port 1 is unconnectable: the error must say so, not panic.
        let err = probe_debugger("http://127.0.0.1:1").expect_err("port 1 must refuse");
        assert!(err.contains("no debugger"), "{err}");
    }
}
