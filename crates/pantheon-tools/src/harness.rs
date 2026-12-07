//! deterministic CLI tool harness: one JSON-speaking wrapper per outside app,
//! instead of an MCP server per app.
//!
//! the pattern is borrowed from CLI-Anything (HKUDS): a generated CLI drives
//! the real application through its own binary, every command speaks JSON, a
//! session file holds state between calls, each harness ships a HARNESS.md and
//! a SKILL.md, and a registry lists the ready-made harnesses. nothing here is
//! copied from that project. this is Rust, it plugs into Pantheon's own tool
//! registry, and a harness is a data file plus a subprocess, not a server.
//!
//! a harness is a JSON def: name, app, binary, and one tool per operation.
//! each tool is an argv template. `{target}` is the session target (for the
//! sqlite proof, the database file), `{input}` is the caller's input string.
//! no shell is ever involved: argv goes to the binary as a list, so a registry
//! string can never smuggle a pipe or a subshell in.
//!
//! sessions are handles, not processes. open one against a target, run tools
//! against it, close it. the target file on disk is the durable state, the
//! store only remembers which handle points where.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// one operation a harness offers. argv entries are literal except for the
/// `{target}` and `{input}` placeholders.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HarnessTool {
    pub name: String,
    pub description: String,
    pub argv: Vec<String>,
    /// stdout must parse as JSON. false means stdout is returned as text.
    pub json: bool,
    /// write tools need FilesystemWrite on top of ShellExecute; read tools do
    /// not. a read-only tool also rejects non-read input before it spawns.
    pub read_only: bool,
}

/// a harness definition, as stored in `<dir>/<name>/harness.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Harness {
    pub name: String,
    pub app: String,
    pub binary: String,
    pub description: String,
    pub install_hint: String,
    pub probe_args: Vec<String>,
    pub tools: Vec<HarnessTool>,
}

impl Harness {
    pub fn find_tool(&self, name: &str) -> Option<&HarnessTool> {
        self.tools.iter().find(|t| t.name == name)
    }

    /// the binary is on PATH and answers. fails loudly when it is not: a
    /// harness without its app is useless, and a fallback would only hide it.
    pub fn probe(&self) -> Result<(), HarnessError> {
        let out = std::process::Command::new(&self.binary)
            .args(&self.probe_args)
            .output()
            .map_err(|e| {
                HarnessError::new(
                    format!("{} binary '{}' not found: {e}", self.app, self.binary),
                    self.install_hint.clone(),
                )
            })?;
        if out.status.success() {
            Ok(())
        } else {
            Err(HarnessError::new(
                format!(
                    "{} binary '{}' failed its probe: {}",
                    self.app,
                    self.binary,
                    String::from_utf8_lossy(&out.stderr).trim()
                ),
                self.install_hint.clone(),
            ))
        }
    }
}

/// a failed harness call: what happened, and what fixes it.
#[derive(Debug, Clone)]
pub struct HarnessError {
    pub message: String,
    pub hint: String,
}

impl HarnessError {
    pub fn new(message: impl Into<String>, hint: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            hint: hint.into(),
        }
    }
}

impl fmt::Display for HarnessError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for HarnessError {}

/// words a read-only tool accepts as the first word of its input. this is a
/// statement-start check, not a SQL parser: `WITH ... DELETE` and friends
/// still get through, so it is a guard against mistakes, not a sandbox.
const READ_STATEMENTS: &[&str] = &["select", "with", "explain", "pragma"];

fn check_read_only(input: Option<&str>) -> Result<(), HarnessError> {
    let Some(input) = input else {
        return Ok(());
    };
    let first = input.split_whitespace().next().unwrap_or("").to_lowercase();
    if READ_STATEMENTS.contains(&first.as_str()) {
        Ok(())
    } else {
        Err(HarnessError::new(
            format!("read-only tool refuses input starting with '{first}'"),
            "use the exec tool for statements that change the database".to_string(),
        ))
    }
}

/// run one harness tool against a session target. returns the JSON envelope:
/// `{"ok": true, "harness", "tool", "output"}` where output is parsed JSON
/// for json tools and raw stdout otherwise. errors are failures, never
/// empty output dressed up as success.
pub fn run_tool(
    harness: &Harness,
    tool: &HarnessTool,
    target: &Path,
    input: Option<&str>,
) -> Result<serde_json::Value, HarnessError> {
    if tool.read_only {
        check_read_only(input)?;
    }
    if tool.argv.iter().any(|a| a.contains("{input}")) && input.is_none() {
        return Err(HarnessError::new(
            format!("tool '{}' needs input", tool.name),
            "pass the statement in the input argument".to_string(),
        ));
    }
    let argv: Vec<String> = tool
        .argv
        .iter()
        .map(|a| {
            a.replace("{target}", &target.to_string_lossy())
                .replace("{input}", input.unwrap_or(""))
        })
        .collect();
    let out = std::process::Command::new(&harness.binary)
        .args(&argv)
        .output()
        .map_err(|e| {
            HarnessError::new(
                format!("{} binary '{}' not found: {e}", harness.app, harness.binary),
                harness.install_hint.clone(),
            )
        })?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let stderr = stderr.trim();
        let stderr = if stderr.len() > 500 {
            &stderr[..500]
        } else {
            stderr
        };
        return Err(HarnessError::new(
            format!("{} tool '{}' failed: {stderr}", harness.name, tool.name),
            "read the error, fix the input, run it again".to_string(),
        ));
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let output = if tool.json {
        serde_json::from_str(&stdout).map_err(|e| {
            HarnessError::new(
                format!(
                    "{} tool '{}' did not return JSON: {e}",
                    harness.name, tool.name
                ),
                "the harness binary changed its output shape; check its version".to_string(),
            )
        })?
    } else {
        serde_json::Value::String(stdout.into_owned())
    };
    Ok(serde_json::json!({
        "ok": true,
        "harness": harness.name,
        "tool": tool.name,
        "output": output,
    }))
}

/// an open session: a handle on a target file for one harness.
#[derive(Debug, Clone, Serialize)]
pub struct HarnessSession {
    pub id: String,
    pub harness: String,
    pub target: PathBuf,
}

#[derive(Default)]
struct SessionStore {
    next: u64,
    sessions: HashMap<String, HarnessSession>,
}

/// the registry: harness defs plus the live sessions. defs come from the
/// bundled set and from `<data_dir>/harnesses/`, one subdir per harness with
/// a `harness.json` inside. a def in the dir wins over a bundled one of the
/// same name. defs that fail to parse are counted in `skipped` and left out
/// rather than breaking every harness.
pub struct HarnessRegistry {
    harnesses: HashMap<String, Harness>,
    sessions: Mutex<SessionStore>,
    pub skipped: usize,
}

impl HarnessRegistry {
    pub fn bundled() -> Self {
        let def: Harness =
            serde_json::from_str(include_str!("../bundled-harnesses/sqlite/harness.json"))
                .expect("bundled sqlite harness.json parses");
        let mut harnesses = HashMap::new();
        harnesses.insert(def.name.clone(), def);
        Self {
            harnesses,
            sessions: Mutex::new(SessionStore::default()),
            skipped: 0,
        }
    }

    pub fn from_dir(dir: &Path) -> Self {
        let mut reg = Self::bundled();
        let Ok(entries) = std::fs::read_dir(dir) else {
            return reg;
        };
        for entry in entries.flatten() {
            let def_path = entry.path().join("harness.json");
            let Ok(text) = std::fs::read_to_string(&def_path) else {
                continue;
            };
            match serde_json::from_str::<Harness>(&text) {
                Ok(def) => {
                    reg.harnesses.insert(def.name.clone(), def);
                }
                Err(_) => reg.skipped += 1,
            }
        }
        reg
    }

    /// bundled defs plus the dir, when it exists. a missing dir is fine.
    pub fn load(dir: Option<PathBuf>) -> Self {
        match dir {
            Some(d) if d.is_dir() => Self::from_dir(&d),
            _ => Self::bundled(),
        }
    }

    pub fn get(&self, name: &str) -> Option<&Harness> {
        self.harnesses.get(name)
    }

    pub fn list(&self) -> Vec<&Harness> {
        let mut out: Vec<&Harness> = self.harnesses.values().collect();
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out
    }

    /// open a session against a target. probes the binary first, and refuses
    /// a target whose parent directory does not exist.
    pub fn open_session(
        &self,
        harness_name: &str,
        target: &Path,
    ) -> Result<HarnessSession, HarnessError> {
        let harness = self.get(harness_name).ok_or_else(|| {
            HarnessError::new(
                format!("no harness named '{harness_name}'"),
                "list harnesses with harness_list first".to_string(),
            )
        })?;
        harness.probe()?;
        if let Some(parent) = target.parent() {
            if !parent.as_os_str().is_empty() && !parent.is_dir() {
                return Err(HarnessError::new(
                    format!("target directory '{}' does not exist", parent.display()),
                    "create the directory first, or point at one that exists".to_string(),
                ));
            }
        }
        let mut store = self.sessions.lock().expect("session store lock");
        store.next += 1;
        let session = HarnessSession {
            id: format!("{}-{}", harness_name, store.next),
            harness: harness_name.to_string(),
            target: target.to_path_buf(),
        };
        store.sessions.insert(session.id.clone(), session.clone());
        Ok(session)
    }

    pub fn list_sessions(&self) -> Vec<HarnessSession> {
        let store = self.sessions.lock().expect("session store lock");
        let mut out: Vec<HarnessSession> = store.sessions.values().cloned().collect();
        out.sort_by(|a, b| a.id.cmp(&b.id));
        out
    }

    pub fn get_session(&self, id: &str) -> Option<HarnessSession> {
        let store = self.sessions.lock().expect("session store lock");
        store.sessions.get(id).cloned()
    }

    pub fn close_session(&self, id: &str) -> Result<HarnessSession, HarnessError> {
        let mut store = self.sessions.lock().expect("session store lock");
        store.sessions.remove(id).ok_or_else(|| {
            HarnessError::new(
                format!("no open session '{id}'"),
                "list sessions with harness_session first".to_string(),
            )
        })
    }
}

/// HARNESS.md for one harness: what it drives, the tools, the session shape,
/// the output shape, and the rules. generated from the def, so the doc can
/// never drift from the tools it describes.
pub fn render_harness_md(harness: &Harness) -> String {
    let mut out = String::new();
    out.push_str(&format!("# Harness: {}\n\n", harness.name));
    out.push_str(&format!(
        "Drives {} through its own `{}` binary. The binary is a hard \
         requirement: this harness calls the real application, it never \
         reimplements it, and when the binary is missing every call fails \
         with install instructions instead of falling back to something else.\n\n",
        harness.app, harness.binary
    ));
    out.push_str("## Sessions\n\n");
    out.push_str(
        "Open a session against a target first, run tools against it, close \
         it when done. The target file on disk holds the state; the session \
         is only the handle that points at it. Session ids look like \
         `sqlite-1`.\n\n",
    );
    out.push_str("## Tools\n\n");
    for tool in &harness.tools {
        out.push_str(&format!(
            "- `{}` ({}): {}\n",
            tool.name,
            if tool.read_only {
                "read-only"
            } else {
                "writes"
            },
            tool.description
        ));
    }
    out.push_str("\n## Output\n\n");
    out.push_str(
        "Every call returns one JSON object: `{\"ok\": true, \"harness\", \
         \"tool\", \"output\"}`. Tools marked JSON return parsed JSON in \
         `output`; the rest return raw stdout as a string. A failed call is \
         an error with the backend's own message, never an empty success.\n\n",
    );
    out.push_str("## Rules\n\n");
    out.push_str(
        "- Run the probe command first. If the app is not installed, stop \
         and say how to install it.\n\
         - Inspect before changing: run a read tool before a write tool.\n\
         - Verify the result by reading it back. An exit code of zero does \
         not prove the output is right.\n\
         - The read-only guard checks the first word of the input only. It \
         catches mistakes, it is not a parser and not a sandbox.\n\
         - Session targets are not confined to the workspace in this \
         version. The capability gate is the boundary: a write tool needs \
         FilesystemWrite, every run needs ShellExecute.\n",
    );
    out
}

/// SKILL.md for one harness, in the shape agents discover: frontmatter for
/// discovery, then the tools, the session flow, examples, and the JSON rules.
pub fn render_skill_md(harness: &Harness) -> String {
    let mut out = String::new();
    out.push_str("---\n");
    out.push_str(&format!("name: pantheon-harness-{}\n", harness.name));
    out.push_str(&format!(
        "description: \"Use {} through the {} harness: open a session, run its tools, read JSON back.\"\n",
        harness.app, harness.name
    ));
    out.push_str("---\n\n");
    out.push_str(&format!("# {} harness\n\n", harness.app));
    out.push_str(&format!(
        "Drives {} through the `{}` binary. The binary must be installed \
         ({}). Every tool returns JSON: \
         `{{\"ok\": true, \"harness\", \"tool\", \"output\"}}`.\n\n",
        harness.app, harness.binary, harness.install_hint
    ));
    out.push_str("## Session first\n\n");
    out.push_str(
        "Open a session before running any tool, and pass its id to every \
         run:\n\n```\n",
    );
    out.push_str(&format!(
        "harness_session {{\"action\": \"open\", \"harness\": \"{}\", \
         \"target\": \"/path/to/target\"}}\n\
         harness_run {{\"harness\": \"{}\", \"tool\": \"{}\", \
         \"session\": \"{}-1\", \"input\": \"...\"}}\n\
         harness_session {{\"action\": \"close\", \"session\": \"{}-1\"}}\n```\n\n",
        harness.name,
        harness.name,
        harness.tools.first().map(|t| t.name.as_str()).unwrap_or(""),
        harness.name,
        harness.name,
    ));
    out.push_str("## Tools\n\n");
    for tool in &harness.tools {
        out.push_str(&format!(
            "- `{}` ({}): {}\n",
            tool.name,
            if tool.read_only {
                "read-only"
            } else {
                "writes"
            },
            tool.description
        ));
    }
    out.push_str("\n## Rules\n\n");
    out.push_str(
        "- Read before writing. Run a read tool and look at what came back \
         before any write tool.\n\
         - The read-only tools refuse input that does not start with a read \
         statement. Use the write tool for the rest.\n\
         - Check the result by reading it back. A call that returns without \
         an error has not necessarily done what you asked.\n\
         - Close the session when done.\n",
    );
    out
}

/// write the generated HARNESS.md and SKILL.md next to a harness def.
pub fn write_docs(dir: &Path, harness: &Harness) -> std::io::Result<()> {
    std::fs::write(dir.join("HARNESS.md"), render_harness_md(harness))?;
    std::fs::write(dir.join("SKILL.md"), render_skill_md(harness))?;
    Ok(())
}

fn harness_err(e: HarnessError) -> pantheon_api::error::PantheonError {
    crate::tools::tool_err(
        "HARNESS_RUN",
        pantheon_api::error::Layer::Execution,
        false,
        e.message,
        &e.hint,
    )
}

fn opt_str(v: &serde_json::Value, key: &str) -> Option<String> {
    v.get(key).and_then(|x| x.as_str()).map(|s| s.to_string())
}

/// register the three harness tools on the registry. the registry is shared
/// through the Arc, so sessions opened in one turn are still there in the
/// next. write tools pick up FilesystemWrite per call, through the same
/// extra-capabilities hook the git push split uses.
pub fn register_harness_tools(
    reg: &mut crate::tools::ToolRegistry,
    registry: Arc<HarnessRegistry>,
) {
    let list_reg = registry.clone();
    reg.register(
        pantheon_api::message::ToolSchema {
            name: "harness_list".into(),
            description: "List the CLI harnesses installed in Pantheon and the tools each one offers. A harness drives one outside app through its own binary and returns JSON.".into(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {}
            }),
        },
        pantheon_api::capability::Capability::FilesystemRead,
        move |_args| {
            let harnesses: Vec<serde_json::Value> = list_reg
                .list()
                .iter()
                .map(|h| {
                    serde_json::json!({
                        "name": h.name,
                        "app": h.app,
                        "binary": h.binary,
                        "description": h.description,
                        "tools": h.tools.iter().map(|t| serde_json::json!({
                            "name": t.name,
                            "description": t.description,
                            "json": t.json,
                            "read_only": t.read_only,
                        })).collect::<Vec<_>>(),
                    })
                })
                .collect();
            Ok(serde_json::json!({
                "ok": true,
                "harnesses": harnesses,
                "skipped": list_reg.skipped,
            })
            .to_string())
        },
    );

    let session_reg = registry.clone();
    reg.register(
        pantheon_api::message::ToolSchema {
            name: "harness_session".into(),
            description: "Open, list, or close a harness session. Open needs a harness name and a target path; list needs nothing; close needs the session id.".into(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "description": "open, list, or close" },
                    "harness": { "type": "string", "description": "Harness name, for open" },
                    "target": { "type": "string", "description": "Target path the session points at, for open" },
                    "session": { "type": "string", "description": "Session id, for close" }
                },
                "required": ["action"]
            }),
        },
        pantheon_api::capability::Capability::FilesystemRead,
        move |args| {
            let v = crate::tools::parse_args(args)?;
            let action = crate::tools::arg_str(&v, "action")?;
            match action.as_str() {
                "open" => {
                    let harness = crate::tools::arg_str(&v, "harness")?;
                    let target = crate::tools::arg_str(&v, "target")?;
                    let session = session_reg
                        .open_session(&harness, Path::new(&target))
                        .map_err(harness_err)?;
                    Ok(serde_json::json!({
                        "ok": true,
                        "session": session.id,
                        "harness": session.harness,
                        "target": session.target,
                    })
                    .to_string())
                }
                "list" => {
                    let sessions: Vec<serde_json::Value> = session_reg
                        .list_sessions()
                        .iter()
                        .map(|s| {
                            serde_json::json!({
                                "id": s.id,
                                "harness": s.harness,
                                "target": s.target,
                            })
                        })
                        .collect();
                    Ok(serde_json::json!({ "ok": true, "sessions": sessions }).to_string())
                }
                "close" => {
                    let id = crate::tools::arg_str(&v, "session")?;
                    let closed = session_reg.close_session(&id).map_err(harness_err)?;
                    Ok(serde_json::json!({ "ok": true, "closed": closed.id }).to_string())
                }
                other => Err(crate::tools::tool_err(
                    "TOOL_BAD_ARGS",
                    pantheon_api::error::Layer::Execution,
                    false,
                    format!("unknown harness_session action '{other}'"),
                    "action must be open, list, or close",
                )),
            }
        },
    );

    let run_reg = registry.clone();
    let caps_reg = registry.clone();
    reg.register_with(
        pantheon_api::message::ToolSchema {
            name: "harness_run".into(),
            description: "Run one tool from a harness against an open session. Returns the JSON envelope {ok, harness, tool, output}.".into(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "harness": { "type": "string", "description": "Harness name" },
                    "tool": { "type": "string", "description": "Tool name inside the harness" },
                    "session": { "type": "string", "description": "Session id from harness_session" },
                    "input": { "type": "string", "description": "Input string for the tool, such as a SQL statement" }
                },
                "required": ["harness", "tool", "session"]
            }),
        },
        pantheon_api::capability::Capability::ShellExecute,
        move |args| {
            let v = crate::tools::parse_args(args)?;
            let harness_name = crate::tools::arg_str(&v, "harness")?;
            let tool_name = crate::tools::arg_str(&v, "tool")?;
            let session_id = crate::tools::arg_str(&v, "session")?;
            let input = opt_str(&v, "input");
            let harness = run_reg.get(&harness_name).ok_or_else(|| {
                harness_err(HarnessError::new(
                    format!("no harness named '{harness_name}'"),
                    "list harnesses with harness_list first",
                ))
            })?;
            let tool = harness.find_tool(&tool_name).ok_or_else(|| {
                harness_err(HarnessError::new(
                    format!("harness '{harness_name}' has no tool '{tool_name}'"),
                    "list harnesses with harness_list first",
                ))
            })?;
            let session = run_reg.get_session(&session_id).ok_or_else(|| {
                harness_err(HarnessError::new(
                    format!("no open session '{session_id}'"),
                    "open one with harness_session first",
                ))
            })?;
            let out = run_tool(harness, tool, &session.target, input.as_deref())
                .map_err(harness_err)?;
            Ok(out.to_string())
        },
        Some(Box::new(move |args| {
            // write tools need FilesystemWrite; read tools run on
            // ShellExecute alone. unknown harness or tool adds nothing: the
            // call itself fails with the unknown-name error.
            let Ok(v) = serde_json::from_str::<serde_json::Value>(args) else {
                return vec![];
            };
            let (Some(h), Some(t)) = (opt_str(&v, "harness"), opt_str(&v, "tool")) else {
                return vec![];
            };
            match caps_reg
                .get(&h)
                .and_then(|harness| harness.find_tool(&t))
            {
                Some(tool) if !tool.read_only => {
                    vec![pantheon_api::capability::Capability::FilesystemWrite]
                }
                _ => vec![],
            }
        })),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn sqlite() -> Harness {
        HarnessRegistry::bundled()
            .get("sqlite")
            .expect("bundled sqlite harness")
            .clone()
    }

    fn temp_db() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = dir.path().join("test.db");
        (dir, db)
    }

    fn run(harness: &Harness, tool: &str, target: &Path, input: Option<&str>) -> serde_json::Value {
        let t = harness.find_tool(tool).expect("tool exists");
        run_tool(harness, t, target, input).expect("tool runs")
    }

    #[test]
    fn query_returns_rows_as_json() {
        let (_dir, db) = temp_db();
        let h = sqlite();
        run(
            &h,
            "exec",
            &db,
            Some("CREATE TABLE t (id INTEGER, name TEXT);"),
        );
        run(
            &h,
            "exec",
            &db,
            Some("INSERT INTO t VALUES (1, 'ada'), (2, 'grace');"),
        );
        let out = run(
            &h,
            "query",
            &db,
            Some("SELECT id, name FROM t ORDER BY id;"),
        );
        assert_eq!(out["ok"], true);
        assert_eq!(out["output"][0]["name"], "ada");
        assert_eq!(out["output"][1]["id"], 2);
    }

    #[test]
    fn tables_lists_created_tables() {
        let (_dir, db) = temp_db();
        let h = sqlite();
        run(&h, "exec", &db, Some("CREATE TABLE alpha (x TEXT);"));
        let out = run(&h, "tables", &db, None);
        let names: Vec<&str> = out["output"]
            .as_array()
            .expect("tables output is an array")
            .iter()
            .map(|r| r["name"].as_str().expect("name string"))
            .collect();
        assert_eq!(names, vec!["alpha"]);
    }

    #[test]
    fn exec_changes_are_visible_to_query() {
        let (_dir, db) = temp_db();
        let h = sqlite();
        run(&h, "exec", &db, Some("CREATE TABLE t (n INTEGER);"));
        let out = run(&h, "exec", &db, Some("INSERT INTO t VALUES (7);"));
        assert_eq!(out["ok"], true);
        assert_eq!(out["output"], "");
        let back = run(&h, "query", &db, Some("SELECT n FROM t;"));
        assert_eq!(back["output"][0]["n"], 7);
    }

    #[test]
    fn query_refuses_a_write_statement() {
        let (_dir, db) = temp_db();
        let h = sqlite();
        let tool = h.find_tool("query").expect("query tool");
        let err = run_tool(&h, tool, &db, Some("DROP TABLE t;")).unwrap_err();
        assert!(err.message.contains("read-only"), "{}", err.message);
    }

    #[test]
    fn bad_sql_is_an_error_not_a_panic() {
        let (_dir, db) = temp_db();
        let h = sqlite();
        let tool = h.find_tool("query").expect("query tool");
        let err = run_tool(&h, tool, &db, Some("SELECT * FROM nope;")).unwrap_err();
        assert!(err.message.contains("no such table"), "{}", err.message);
    }

    #[test]
    fn missing_binary_fails_with_install_hint() {
        let h = Harness {
            name: "ghost".into(),
            app: "Ghost".into(),
            binary: "definitely-not-installed-xyz".into(),
            description: "no such app".into(),
            install_hint: "apt install ghost".into(),
            probe_args: vec!["--version".into()],
            tools: vec![],
        };
        let err = h.probe().unwrap_err();
        assert!(err.message.contains("not found"), "{}", err.message);
        assert_eq!(err.hint, "apt install ghost");
    }

    #[test]
    fn sessions_open_list_and_close() {
        let (_dir, db) = temp_db();
        let reg = HarnessRegistry::bundled();
        let s = reg.open_session("sqlite", &db).expect("open");
        assert_eq!(s.harness, "sqlite");
        assert_eq!(reg.list_sessions().len(), 1);
        assert!(reg.get_session(&s.id).is_some());
        let closed = reg.close_session(&s.id).expect("close");
        assert_eq!(closed.id, s.id);
        assert!(reg.list_sessions().is_empty());
        assert!(reg.close_session(&s.id).is_err());
    }

    #[test]
    fn session_open_refuses_a_missing_parent_dir() {
        let reg = HarnessRegistry::bundled();
        let err = reg
            .open_session("sqlite", Path::new("/tmp/no-such-dir-xyz/db.sqlite"))
            .unwrap_err();
        assert!(err.message.contains("does not exist"), "{}", err.message);
    }

    #[test]
    fn registry_loads_a_def_from_a_dir() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sub = dir.path().join("jq");
        std::fs::create_dir(&sub).expect("mkdir");
        let mut f = std::fs::File::create(sub.join("harness.json")).expect("create");
        f.write_all(
            serde_json::json!({
                "name": "jq",
                "app": "jq",
                "binary": "jq",
                "description": "test def",
                "install_hint": "apt install jq",
                "probe_args": ["--version"],
                "tools": []
            })
            .to_string()
            .as_bytes(),
        )
        .expect("write");
        let reg = HarnessRegistry::from_dir(dir.path());
        assert!(reg.get("jq").is_some());
        assert!(reg.get("sqlite").is_some());
        assert_eq!(reg.skipped, 0);
    }

    #[test]
    fn registry_counts_a_broken_def_instead_of_failing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sub = dir.path().join("broken");
        std::fs::create_dir(&sub).expect("mkdir");
        std::fs::write(sub.join("harness.json"), "{not json").expect("write");
        let reg = HarnessRegistry::from_dir(dir.path());
        assert_eq!(reg.skipped, 1);
        assert!(reg.get("sqlite").is_some());
    }

    #[test]
    fn rendered_docs_name_the_tools_and_the_rules() {
        let h = sqlite();
        let skill = render_skill_md(&h);
        assert!(skill.contains("name: pantheon-harness-sqlite"));
        assert!(skill.contains("query"));
        assert!(skill.contains("harness_run"));
        let harness_md = render_harness_md(&h);
        assert!(harness_md.contains("hard requirement"));
        assert!(harness_md.contains("read-only guard"));
    }

    #[test]
    fn checked_in_docs_match_what_the_generator_renders() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("bundled-harnesses/sqlite");
        let h = sqlite();
        let harness_md = std::fs::read_to_string(dir.join("HARNESS.md")).expect("HARNESS.md");
        let skill_md = std::fs::read_to_string(dir.join("SKILL.md")).expect("SKILL.md");
        assert_eq!(harness_md, render_harness_md(&h));
        assert_eq!(skill_md, render_skill_md(&h));
    }

    #[test]
    fn regen_sqlite_docs_when_asked() {
        // PANTHEON_HARNESS_REGEN=1 cargo test -p pantheon-tools harness::tests::regen_sqlite_docs
        // rewrites the checked-in docs from the generator. the golden test
        // above is what keeps them honest afterwards.
        if std::env::var("PANTHEON_HARNESS_REGEN").is_err() {
            return;
        }
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("bundled-harnesses/sqlite");
        write_docs(&dir, &sqlite()).expect("write docs");
    }

    #[test]
    fn tools_run_end_to_end_through_the_registry() {
        let (_dir, db) = temp_db();
        let mut reg = crate::tools::ToolRegistry::new();
        register_harness_tools(&mut reg, Arc::new(HarnessRegistry::bundled()));
        let call = |name: &str, args: &str| {
            let tool = reg.get(name).expect("tool is registered");
            (tool.run)(args).expect("tool call succeeds")
        };
        let list: serde_json::Value =
            serde_json::from_str(&call("harness_list", "{}")).expect("list json");
        assert_eq!(list["harnesses"][0]["name"], "sqlite");
        let opened: serde_json::Value = serde_json::from_str(&call(
            "harness_session",
            &format!(
                "{{\"action\": \"open\", \"harness\": \"sqlite\", \"target\": \"{}\"}}",
                db.display()
            ),
        ))
        .expect("open json");
        let session = opened["session"].as_str().expect("session id").to_string();
        call(
            "harness_run",
            &format!(
                "{{\"harness\": \"sqlite\", \"tool\": \"exec\", \"session\": \"{session}\", \"input\": \"CREATE TABLE t (n INTEGER); INSERT INTO t VALUES (3);\"}}"
            ),
        );
        let out: serde_json::Value = serde_json::from_str(&call(
            "harness_run",
            &format!(
                "{{\"harness\": \"sqlite\", \"tool\": \"query\", \"session\": \"{session}\", \"input\": \"SELECT n FROM t;\"}}"
            ),
        ))
        .expect("run json");
        assert_eq!(out["output"][0]["n"], 3);
        // a write through the read-only tool fails at the tool boundary.
        let err = reg
            .get("harness_run")
            .expect("harness_run")
            .run
            .as_ref()(&format!(
                "{{\"harness\": \"sqlite\", \"tool\": \"query\", \"session\": \"{session}\", \"input\": \"DELETE FROM t;\"}}"
            ));
        assert!(err.is_err());
        // write tools need FilesystemWrite on top of ShellExecute.
        let caps = reg.required_capabilities(
            "harness_run",
            &format!("{{\"harness\": \"sqlite\", \"tool\": \"exec\", \"session\": \"{session}\"}}"),
        );
        assert!(caps.contains(&pantheon_api::capability::Capability::FilesystemWrite));
        let caps = reg.required_capabilities(
            "harness_run",
            &format!(
                "{{\"harness\": \"sqlite\", \"tool\": \"query\", \"session\": \"{session}\"}}"
            ),
        );
        assert!(!caps.contains(&pantheon_api::capability::Capability::FilesystemWrite));
    }
}
