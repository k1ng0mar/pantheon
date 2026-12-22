//! Session-persistent holder behind `pantheon browser invoke`.
//!
//! One detached holder process per (data dir, session name) owns the
//! configured browser backend, so repeated `browser invoke` processes
//! reuse the same browser, page and cookies instead of starting fresh
//! on the in-process backends (chromiumoxide, camofox, steel,
//! browserbase). Daemon-backed backends (gsd, playwright-cli) already
//! persisted; they now also get one owner that stops them on close or
//! idle expiry.
//!
//! Transport is loopback TCP, one JSON line per request. The holder
//! mints a 256-bit token and records `{backend, port, token, pid}` in
//! `<data_dir>/browser-bridge/<session>.json` (dir `0700`, file
//! `0600` on unix). A client only talks to a holder whose recorded
//! backend matches the currently configured one: a mismatch is an
//! error, never a silent switch to a different browser. The holder
//! exits after `[browser] idle_timeout_secs` without an authenticated
//! request, or on the bridge-level `close` command, calling
//! `stop_daemon` and removing its state file either way.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

/// Cap on one request line (canonical argv; `eval` scripts included).
const MAX_REQUEST_BYTES: u64 = 8 * 1024 * 1024;
/// Cap on concurrent bridge connections; excess clients are dropped
/// immediately so a local flood cannot exhaust threads.
const MAX_CONNECTIONS: usize = 32;
/// Read slice for one request line: short enough that a closing holder
/// notices a slow client quickly, long enough to avoid busy-waiting.
const READ_SLICE: Duration = Duration::from_millis(200);
/// Total time a connection may take to send its request line.
const REQUEST_DEADLINE: Duration = Duration::from_secs(10);
/// Cap on one response line (snapshots and page source can be large).
const MAX_RESPONSE_BYTES: u64 = 64 * 1024 * 1024;
/// How long a client waits for the spawn lock before giving up.
const LOCK_WAIT: Duration = Duration::from_secs(30);
/// A lock older than this is from a dead client and may be stolen.
/// The lock is only held while checking state and spawning a holder,
/// which takes well under a second when it works.
const LOCK_STALE: Duration = Duration::from_secs(60);
/// How long a client waits for a spawned holder to publish its state.
const SPAWN_WAIT: Duration = Duration::from_secs(15);

/// Session names become state-file names and are passed to backend
/// CLIs as `--session <name>`, so accept only a conservative charset:
/// 1-64 chars of `[A-Za-z0-9_-]`, not starting with `-` (which a CLI
/// could read as a flag). Reject rather than sanitize: silently
/// renaming would let two distinct names collide on one session.
pub fn validate_session_name(name: &str) -> Result<(), String> {
    let ok = !name.is_empty()
        && name.len() <= 64
        && !name.starts_with('-')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if ok {
        Ok(())
    } else {
        Err(format!(
            "invalid browser session name {name:?}: use 1-64 chars of [A-Za-z0-9_-], not starting with '-'"
        ))
    }
}

/// What a live holder publishes for clients. The token is the only
/// credential; it never leaves this file and the loopback socket.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HolderState {
    pub backend: String,
    pub port: u16,
    pub token: String,
    pub pid: u32,
}

fn bridge_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("browser-bridge")
}

fn state_path(data_dir: &Path, session: &str) -> PathBuf {
    bridge_dir(data_dir).join(format!("{session}.json"))
}

/// Create the bridge dir owner-only. `ensure_private_at` only tightens
/// a loose dir; a fresh one is created under the process umask first,
/// so tighten unconditionally here (the token file lives inside).
fn ensure_bridge_dir(data_dir: &Path) -> Result<PathBuf, String> {
    let dir = bridge_dir(data_dir);
    std::fs::create_dir_all(&dir)
        .map_err(|e| format!("create browser bridge dir {}: {e}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("tighten browser bridge dir {}: {e}", dir.display()))?;
    }
    Ok(dir)
}

fn read_state(data_dir: &Path, session: &str) -> Option<HolderState> {
    let text = std::fs::read_to_string(state_path(data_dir, session)).ok()?;
    let v: serde_json::Value = serde_json::from_str(&text).ok()?;
    Some(HolderState {
        backend: v.get("backend")?.as_str()?.to_string(),
        port: u16::try_from(v.get("port")?.as_u64()?).ok()?,
        token: v.get("token")?.as_str()?.to_string(),
        pid: u32::try_from(v.get("pid")?.as_u64()?).unwrap_or(0),
    })
}

/// Publish state atomically: write a pid-unique temp file owner-only,
/// then rename over the state path so a client never reads a torn file.
fn write_state(data_dir: &Path, session: &str, state: &HolderState) -> Result<(), String> {
    let dir = ensure_bridge_dir(data_dir)?;
    let tmp = dir.join(format!(".{session}.{}.tmp", std::process::id()));
    let body = serde_json::json!({
        "backend": state.backend,
        "port": state.port,
        "token": state.token,
        "pid": state.pid,
    })
    .to_string();
    let write = (|| -> std::io::Result<()> {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&tmp)?;
        // A pre-existing temp file keeps its old mode; force owner-only.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        f.write_all(body.as_bytes())?;
        f.sync_all()
    })();
    if let Err(e) = write {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("write browser bridge state: {e}"));
    }
    let dest = state_path(data_dir, session);
    // `rename` replaces the destination on both Unix and Windows
    // (`MoveFileExW` with `MOVEFILE_REPLACE_EXISTING`), so readers never
    // observe a missing state file.
    std::fs::rename(&tmp, &dest).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("publish browser bridge state {}: {e}", dest.display())
    })
}

/// Remove the state file only if it still describes this holder, so an
/// expiring holder never deletes its successor's record.
fn remove_state_if_ours(data_dir: &Path, session: &str, token: &str) {
    if let Some(state) = read_state(data_dir, session) {
        if pantheon_gateway::http::token_eq(&state.token, token) {
            let _ = std::fs::remove_file(state_path(data_dir, session));
        }
    }
}

/// 256-bit token from the OS RNG, hex-encoded. Fails closed: a
/// guessable token would hand the browser session to any local user.
fn generate_token() -> Result<String, String> {
    let mut bytes = [0u8; 32];
    #[cfg(unix)]
    {
        std::fs::File::open("/dev/urandom")
            .and_then(|mut f| f.read_exact(&mut bytes))
            .map_err(|e| format!("read /dev/urandom for browser bridge token: {e}"))?;
    }
    #[cfg(windows)]
    {
        // BCryptGenRandom with BCRYPT_USE_SYSTEM_PREFERRED_RNG (0x2)
        // and a null algorithm handle; linked directly so no new
        // dependency is needed for one call.
        #[link(name = "bcrypt")]
        extern "system" {
            fn BCryptGenRandom(
                alg: *mut std::ffi::c_void,
                buf: *mut u8,
                len: u32,
                flags: u32,
            ) -> i32;
        }
        let status = unsafe {
            BCryptGenRandom(
                std::ptr::null_mut(),
                bytes.as_mut_ptr(),
                bytes.len() as u32,
                0x2,
            )
        };
        if status != 0 {
            return Err(format!(
                "BCryptGenRandom failed (status {status:#x}) for browser bridge token"
            ));
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        return Err("no OS RNG path for the browser bridge token on this platform".into());
    }
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// Spawn lock serializing "check state, maybe spawn holder" across
/// client processes. Removed on drop.
struct SpawnLock(PathBuf);

impl Drop for SpawnLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn acquire_spawn_lock(data_dir: &Path, session: &str) -> Result<SpawnLock, String> {
    let dir = ensure_bridge_dir(data_dir)?;
    let path = dir.join(format!("{session}.lock"));
    let deadline = Instant::now() + LOCK_WAIT;
    loop {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        match opts.open(&path) {
            Ok(mut f) => {
                let _ = writeln!(f, "{}", std::process::id());
                return Ok(SpawnLock(path));
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                let stale = std::fs::metadata(&path)
                    .and_then(|m| m.modified())
                    .map(|t| t.elapsed().unwrap_or_default() > LOCK_STALE)
                    .unwrap_or(false);
                if stale {
                    let _ = std::fs::remove_file(&path);
                    continue;
                }
                if Instant::now() >= deadline {
                    return Err(format!(
                        "timed out waiting for another browser invoke to start session '{session}'"
                    ));
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => {
                return Err(format!(
                    "create browser bridge lock {}: {e}",
                    path.display()
                ))
            }
        }
    }
}

/// One request/response round trip with a holder. `op` is `invoke`,
/// `close`, or `ping` (liveness + idle reset, no backend call).
fn request(state: &HolderState, op: &str, argv: &[String]) -> Result<serde_json::Value, String> {
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], state.port));
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(5))
        .map_err(|e| format!("connect to browser session holder on {addr}: {e}"))?;
    let line = serde_json::json!({"token": state.token, "op": op, "argv": argv}).to_string();
    stream
        .write_all(line.as_bytes())
        .and_then(|()| stream.write_all(b"\n"))
        .map_err(|e| format!("send to browser session holder: {e}"))?;
    // No read timeout: the backend enforces its own command timeout,
    // and a request queued behind another command on the same session
    // is still legitimately running. Timing out here would report
    // failure for a command that later takes effect.
    let mut reader = BufReader::new(stream).take(MAX_RESPONSE_BYTES);
    let mut buf = Vec::new();
    reader
        .read_until(b'\n', &mut buf)
        .map_err(|e| format!("read from browser session holder: {e}"))?;
    if buf.is_empty() {
        return Err("browser session holder closed the connection without replying".into());
    }
    let v: serde_json::Value = serde_json::from_slice(&buf)
        .map_err(|e| format!("browser session holder replied non-JSON: {e}"))?;
    if v.get("ok").and_then(serde_json::Value::as_bool) == Some(true) {
        Ok(v.get("result").cloned().unwrap_or(serde_json::Value::Null))
    } else {
        Err(v
            .get("error")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("browser session holder reported failure without a message")
            .to_string())
    }
}

/// Find the live holder for `session`, spawning one via `spawn` when
/// none answers. A recorded holder for a different backend is an
/// error: reusing it would silently run on a browser the caller did
/// not configure, and replacing it would kill a session another
/// caller may still be using.
pub fn ensure_holder(
    data_dir: &Path,
    session: &str,
    backend: &str,
    spawn: &dyn Fn() -> std::io::Result<std::process::Child>,
) -> Result<HolderState, String> {
    let _lock = acquire_spawn_lock(data_dir, session)?;
    if let Some(state) = read_state(data_dir, session) {
        if state.backend != backend {
            return Err(format!(
                "browser session '{session}' is held by backend '{}' but '{}' is configured; \
                 close it first (`browser invoke --json --session {session} -- close` under the old \
                 config) or wait for it to idle-expire; refusing to switch browsers silently",
                state.backend, backend
            ));
        }
        match request(&state, "ping", &[]) {
            Ok(_) => return Ok(state),
            // Holder died without cleanup (kill, crash, reboot) or its
            // port was reused: the record is stale, replace it. The
            // ping executed nothing, so respawning cannot double-run a
            // command.
            Err(_) => {
                let _ = std::fs::remove_file(state_path(data_dir, session));
            }
        }
    }
    let mut child = spawn().map_err(|e| format!("spawn browser session holder: {e}"))?;
    let deadline = Instant::now() + SPAWN_WAIT;
    loop {
        if let Some(state) = read_state(data_dir, session) {
            if state.backend == backend && request(&state, "ping", &[]).is_ok() {
                return Ok(state);
            }
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                return Err(format!(
                    "browser session holder exited before becoming ready ({status}); \
                     check [browser] config for backend '{backend}'"
                ));
            }
            Ok(None) => {}
            Err(e) => return Err(format!("wait on browser session holder: {e}")),
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            return Err(format!(
                "browser session holder for '{session}' did not become ready in {}s",
                SPAWN_WAIT.as_secs()
            ));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Client entry: ensure a holder, then run one canonical command (or
/// the bridge-level `close`) on it.
pub fn invoke(
    data_dir: &Path,
    session: &str,
    backend: &str,
    argv: &[String],
    spawn: &dyn Fn() -> std::io::Result<std::process::Child>,
) -> Result<serde_json::Value, String> {
    let state = ensure_holder(data_dir, session, backend, spawn)?;
    if argv == ["close"] {
        request(&state, "close", &[])
    } else {
        request(&state, "invoke", argv)
    }
}

/// Holder entry: bind, publish state, serve until `close` or idle
/// expiry. `invoke_fn` runs one canonical command on the owned
/// backend; `stop_fn` tears the backend session down on exit.
pub fn hold(
    data_dir: &Path,
    session: &str,
    backend: &str,
    idle_timeout: Duration,
    invoke_fn: &(dyn Fn(&[String]) -> Result<serde_json::Value, String> + Send + Sync),
    stop_fn: &(dyn Fn() -> Result<(), String> + Send + Sync),
) -> Result<(), String> {
    let listener = TcpListener::bind(("127.0.0.1", 0))
        .map_err(|e| format!("bind browser session holder: {e}"))?;
    let port = listener
        .local_addr()
        .map_err(|e| format!("browser session holder address: {e}"))?
        .port();
    let token = generate_token()?;
    let state = HolderState {
        backend: backend.to_string(),
        port,
        token: token.clone(),
        pid: std::process::id(),
    };
    write_state(data_dir, session, &state)?;
    let result = serve(&listener, &token, idle_timeout, invoke_fn, stop_fn);
    remove_state_if_ours(data_dir, session, &token);
    result
}

fn serve(
    listener: &TcpListener,
    token: &str,
    idle_timeout: Duration,
    invoke_fn: &(dyn Fn(&[String]) -> Result<serde_json::Value, String> + Send + Sync),
    stop_fn: &(dyn Fn() -> Result<(), String> + Send + Sync),
) -> Result<(), String> {
    listener
        .set_nonblocking(true)
        .map_err(|e| format!("browser session holder listener: {e}"))?;
    let mut last_activity = Instant::now();
    let (tx, rx) = std::sync::mpsc::channel::<(bool, bool)>();
    let stop = AtomicBool::new(false);
    let active = std::sync::atomic::AtomicUsize::new(0);
    let mut close = false;
    std::thread::scope(|scope| -> Result<(), String> {
        loop {
            while let Ok((authenticated, wants_close)) = rx.try_recv() {
                if authenticated {
                    last_activity = Instant::now();
                }
                if wants_close {
                    close = true;
                }
            }
            if close {
                stop.store(true, std::sync::atomic::Ordering::Release);
                return Ok(());
            }
            match listener.accept() {
                Ok((stream, _)) => {
                    if active.load(std::sync::atomic::Ordering::Acquire) >= MAX_CONNECTIONS {
                        drop(stream);
                        continue;
                    }
                    active.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
                    // Each connection gets its own worker so a slow local
                    // client cannot stall the accept loop for everyone.
                    let tx = tx.clone();
                    let stop = &stop;
                    let active = &active;
                    scope.spawn(move || {
                        struct Active<'a>(&'a std::sync::atomic::AtomicUsize);
                        impl Drop for Active<'_> {
                            fn drop(&mut self) {
                                self.0.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
                            }
                        }
                        let _active = Active(active);
                        let (authenticated, wants_close) =
                            handle_conn(stream, token, invoke_fn, stop_fn, stop);
                        let _ = tx.send((authenticated, wants_close));
                    });
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    if last_activity.elapsed() >= idle_timeout {
                        stop.store(true, std::sync::atomic::Ordering::Release);
                        if let Err(e) = stop_fn() {
                            eprintln!("[pantheon] browser session idle expiry: stop failed: {e}");
                        }
                        return Ok(());
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
                Err(e) => {
                    stop.store(true, std::sync::atomic::Ordering::Release);
                    return Err(format!("browser session holder accept: {e}"));
                }
            }
        }
    })
}

/// Serve one connection. Returns `(authenticated, close)`: whether
/// the request carried the right token, and whether it asked the
/// holder to exit.
fn handle_conn(
    stream: TcpStream,
    token: &str,
    invoke_fn: &(dyn Fn(&[String]) -> Result<serde_json::Value, String> + Send + Sync),
    stop_fn: &(dyn Fn() -> Result<(), String> + Send + Sync),
    stop: &AtomicBool,
) -> (bool, bool) {
    let _ = stream.set_read_timeout(Some(READ_SLICE));
    let mut reader = (&stream).take(MAX_REQUEST_BYTES);
    let mut buf = Vec::new();
    let deadline = Instant::now() + REQUEST_DEADLINE;
    let mut chunk = [0u8; 4096];
    loop {
        if stop.load(std::sync::atomic::Ordering::Acquire) || Instant::now() >= deadline {
            return (false, false);
        }
        match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                if stop.load(std::sync::atomic::Ordering::Acquire) || Instant::now() >= deadline {
                    return (false, false);
                }
                buf.extend_from_slice(&chunk[..n]);
                if buf.contains(&b'\n') {
                    break;
                }
            }
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                if stop.load(std::sync::atomic::Ordering::Acquire) || Instant::now() >= deadline {
                    return (false, false);
                }
            }
            Err(_) => return (false, false),
        }
    }
    if let Some(pos) = buf.iter().position(|&b| b == b'\n') {
        buf.truncate(pos);
    }
    if buf.is_empty() {
        return (false, false);
    }
    let reply = |v: serde_json::Value| {
        let mut s = &stream;
        let _ = s.write_all(v.to_string().as_bytes());
        let _ = s.write_all(b"\n");
    };
    let req: serde_json::Value = match serde_json::from_slice(&buf) {
        Ok(v) => v,
        Err(_) => {
            reply(serde_json::json!({"ok": false, "error": "malformed request"}));
            return (false, false);
        }
    };
    let provided = req
        .get("token")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    if !pantheon_gateway::http::token_eq(provided, token) {
        reply(serde_json::json!({"ok": false, "error": "unauthorized"}));
        return (false, false);
    }
    match req.get("op").and_then(serde_json::Value::as_str) {
        Some("ping") => {
            reply(serde_json::json!({"ok": true, "result": {"pong": true}}));
            (true, false)
        }
        Some("close") => {
            let stopped = stop_fn();
            match stopped {
                Ok(()) => reply(serde_json::json!({"ok": true, "result": {"closed": true}})),
                Err(e) => reply(serde_json::json!({"ok": false, "error": e})),
            }
            (true, true)
        }
        Some("invoke") => {
            let argv: Vec<String> = req
                .get("argv")
                .and_then(serde_json::Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            // Same navigation guard as the client and the agent tools:
            // the socket must not be a way around it.
            let guarded = if argv.first().map(String::as_str) == Some("navigate") {
                match argv.get(1) {
                    Some(url) => pantheon_web::browser::tools::guard_navigate_url(url)
                        .map(|_| ())
                        .map_err(|e| e.to_string()),
                    None => Err("navigate needs a URL".to_string()),
                }
            } else {
                Ok(())
            };
            match guarded.and_then(|()| invoke_fn(&argv)) {
                Ok(result) => reply(serde_json::json!({"ok": true, "result": result})),
                Err(e) => reply(serde_json::json!({"ok": false, "error": e})),
            }
            (true, false)
        }
        _ => {
            reply(serde_json::json!({"ok": false, "error": "unknown op"}));
            (true, false)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "pantheon-browser-bridge-{tag}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn session_names_are_validated_not_sanitized() {
        for ok in ["default", "a", "A-1_b", &"x".repeat(64)] {
            assert!(validate_session_name(ok).is_ok(), "{ok:?}");
        }
        for bad in [
            "",
            "-flag",
            "../etc",
            "a/b",
            "a b",
            "a.json",
            &"x".repeat(65),
        ] {
            assert!(validate_session_name(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn tokens_are_256_bit_hex_and_distinct() {
        let a = generate_token().unwrap();
        let b = generate_token().unwrap();
        assert_eq!(a.len(), 64);
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b);
    }

    #[test]
    fn slow_client_is_released_when_the_holder_stops() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let _client = std::net::TcpStream::connect(addr).unwrap();
        let (server, _) = listener.accept().unwrap();
        let stop = AtomicBool::new(false);
        let invoke = |_: &[String]| Ok(serde_json::json!({}));
        let stop_fn = || Ok(());
        let start = Instant::now();
        std::thread::scope(|scope| {
            let stop_ref = &stop;
            let invoke_ref = &invoke;
            let stop_fn_ref = &stop_fn;
            let worker = scope
                .spawn(move || handle_conn(server, "token", invoke_ref, stop_fn_ref, stop_ref));
            std::thread::sleep(Duration::from_millis(100));
            stop.store(true, std::sync::atomic::Ordering::Release);
            let (authenticated, close) = worker.join().unwrap();
            assert!(!authenticated && !close);
        });
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "slow client held the worker past the stop flag: {:?}",
            start.elapsed()
        );
    }

    #[cfg(unix)]
    #[test]
    fn state_file_and_dir_are_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp_dir("perms");
        let state = HolderState {
            backend: "gsd".into(),
            port: 12345,
            token: "t".repeat(64),
            pid: 7,
        };
        write_state(&dir, "default", &state).unwrap();
        let dir_mode = std::fs::metadata(bridge_dir(&dir))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        let file_mode = std::fs::metadata(state_path(&dir, "default"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir_mode, 0o700, "bridge dir must be owner-only");
        assert_eq!(file_mode, 0o600, "state file must be owner-only");
        assert_eq!(read_state(&dir, "default").unwrap(), state);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Stateful fake backend: the counter is the "page state" that
    /// must survive across separate client requests.
    fn spawn_fake_holder(
        dir: &Path,
        session: &str,
        backend: &str,
        counter: Arc<AtomicUsize>,
        stops: Arc<AtomicUsize>,
        idle: Duration,
    ) -> std::thread::JoinHandle<()> {
        let dir = dir.to_path_buf();
        let session = session.to_string();
        let backend = backend.to_string();
        std::thread::spawn(move || {
            let invoke = |_argv: &[String]| {
                let n = counter.fetch_add(1, Ordering::SeqCst) + 1;
                Ok(serde_json::json!({"count": n}))
            };
            let stop = || {
                stops.fetch_add(1, Ordering::SeqCst);
                Ok(())
            };
            hold(&dir, &session, &backend, idle, &invoke, &stop).unwrap();
        })
    }

    fn wait_state(dir: &Path, session: &str) -> HolderState {
        for _ in 0..100 {
            if let Some(s) = read_state(dir, session) {
                if request(&s, "ping", &[]).is_ok() {
                    return s;
                }
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("holder state never became ready");
    }

    #[test]
    fn holder_reuses_state_across_requests_and_close_stops_it() {
        let dir = temp_dir("reuse");
        let counter = Arc::new(AtomicUsize::new(0));
        let stops = Arc::new(AtomicUsize::new(0));
        let holder = spawn_fake_holder(
            &dir,
            "s1",
            "chromiumoxide",
            counter.clone(),
            stops.clone(),
            Duration::from_secs(60),
        );
        let state = wait_state(&dir, "s1");
        // Two separate client round trips hit the same backend state.
        let a = request(&state, "invoke", &["snapshot".into()]).unwrap();
        let b = request(&state, "invoke", &["snapshot".into()]).unwrap();
        assert_eq!(a["count"], 1);
        assert_eq!(b["count"], 2);
        // Wrong token is refused and does not reach the backend.
        let forged = HolderState {
            token: "0".repeat(64),
            ..state.clone()
        };
        assert_eq!(
            request(&forged, "invoke", &["snapshot".into()]).unwrap_err(),
            "unauthorized"
        );
        assert_eq!(counter.load(Ordering::SeqCst), 2);
        // Navigate guard applies at the holder too.
        let err = request(
            &state,
            "invoke",
            &["navigate".into(), "file:///etc/passwd".into()],
        )
        .unwrap_err();
        assert!(err.contains("http"), "guard error: {err}");
        assert_eq!(counter.load(Ordering::SeqCst), 2);
        // Close stops the backend, removes state, holder exits.
        let closed = request(&state, "close", &[]).unwrap();
        assert_eq!(closed["closed"], true);
        holder.join().unwrap();
        assert_eq!(stops.load(Ordering::SeqCst), 1);
        assert!(read_state(&dir, "s1").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn holder_idle_expires_and_cleans_up() {
        let dir = temp_dir("expiry");
        let counter = Arc::new(AtomicUsize::new(0));
        let stops = Arc::new(AtomicUsize::new(0));
        let holder = spawn_fake_holder(
            &dir,
            "s2",
            "camofox",
            counter,
            stops.clone(),
            Duration::from_millis(300),
        );
        let _state = wait_state(&dir, "s2");
        holder.join().unwrap();
        assert_eq!(stops.load(Ordering::SeqCst), 1);
        assert!(read_state(&dir, "s2").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn backend_mismatch_is_refused_not_switched() {
        let dir = temp_dir("mismatch");
        write_state(
            &dir,
            "s3",
            &HolderState {
                backend: "gsd".into(),
                port: 1,
                token: "t".repeat(64),
                pid: 7,
            },
        )
        .unwrap();
        let spawn = || -> std::io::Result<std::process::Child> {
            panic!("must not spawn over a mismatched holder")
        };
        let err = ensure_holder(&dir, "s3", "chromiumoxide", &spawn).unwrap_err();
        assert!(
            err.contains("'gsd'") && err.contains("'chromiumoxide'"),
            "{err}"
        );
        // The mismatched record is left in place for its owner.
        assert!(read_state(&dir, "s3").is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stale_state_is_replaced_by_spawn() {
        let dir = temp_dir("stale");
        // Port 1 on loopback refuses: a dead holder's record.
        write_state(
            &dir,
            "s4",
            &HolderState {
                backend: "gsd".into(),
                port: 1,
                token: "t".repeat(64),
                pid: 7,
            },
        )
        .unwrap();
        let counter = Arc::new(AtomicUsize::new(0));
        let stops = Arc::new(AtomicUsize::new(0));
        let holder_dir = dir.clone();
        let spawn = move || -> std::io::Result<std::process::Child> {
            // Stand-in for the detached holder process: run the same
            // hold() in a thread and hand back a trivial child.
            let c = counter.clone();
            let s = stops.clone();
            let d = holder_dir.clone();
            std::thread::spawn(move || {
                let invoke = |_argv: &[String]| {
                    let n = c.fetch_add(1, Ordering::SeqCst) + 1;
                    Ok(serde_json::json!({"count": n}))
                };
                let stop = || {
                    s.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                };
                let _ = hold(&d, "s4", "gsd", Duration::from_secs(60), &invoke, &stop);
            });
            // The placeholder must outlive the first poll: ensure_holder
            // treats an exited child as failure, and `true` exits at once,
            // so returning before the holder publishes races thread startup.
            // CI loses that race; a local run usually wins it.
            for _ in 0..400 {
                if read_state(&holder_dir, "s4").is_some() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            std::process::Command::new("true").spawn()
        };
        let state = ensure_holder(&dir, "s4", "gsd", &spawn).unwrap();
        assert_ne!(state.port, 1);
        let v = request(&state, "invoke", &["snapshot".into()]).unwrap();
        assert_eq!(v["count"], 1);
        request(&state, "close", &[]).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
