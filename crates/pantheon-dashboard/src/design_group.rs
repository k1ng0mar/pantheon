pub mod design {
    //! Design Studio, read-only: the studios the subsystem recorded, the
    //! artboards under each, the versions behind them, and what the gate last
    //! said.
    //!
    //! `design.db` belongs to `pantheon_design::store_group`. The agent's
    //! `design_*` tools, the terminal's `/design` and the desktop studio all
    //! write it through `pantheon_design::tools_group::dispatch`; this module
    //! only reads. A write route here would be a second way to change a studio
    //! that skips the version ladder and the gate, so every `/api/design/*`
    //! route is GET and the rest 404 like any unknown path.
    //!
    //! The overview spans checkouts: studios are keyed by a digest of the
    //! checkout they belong to, and the dashboard cannot turn that digest back
    //! into a path, so it reports the key as `root` and leaves naming projects
    //! to the surface that knows them.

    use crate::{err_json, json_ok, App};
    use pantheon_design::store_group::{DesignStore, GateRecord};
    use pantheon_gateway::http::Response;
    use serde_json::{json, Value};

    /// Versions shown for one artboard on the studio page.
    const HISTORY: i64 = 5;

    /// What the page says about one artboard: a verdict that covers its newest
    /// version, or the reason there is none.
    fn gate_state(gate: Option<&GateRecord>, latest: i64) -> &'static str {
        match gate {
            None => "ungated",
            // The gate ran against an older version, so the document the
            // artboard holds now has never been through it.
            Some(gate) if gate.version < latest => "stale",
            Some(gate) if gate.verdict == "fail" => "failing",
            Some(_) => "pass",
        }
    }

    fn gate_json(gate: Option<&GateRecord>) -> Value {
        match gate {
            Some(gate) => json!({
                "verdict": gate.verdict.as_str(),
                "must": gate.must_count,
                "version": gate.version,
                "ts_ms": gate.ts_ms,
            }),
            None => Value::Null,
        }
    }

    fn totals(studios: u64, artboards: u64, ungated: u64, stale: u64, failing: u64) -> Value {
        json!({
            "studios": studios,
            "artboards": artboards,
            "ungated": ungated,
            "stale": stale,
            "failing": failing,
            "outstanding": ungated + stale + failing,
        })
    }

    /// The store, or the reason it could not be read. A data dir that never
    /// ran a design tool has no `design.db`, and opening the store would
    /// create one: report no history rather than make a file by looking.
    fn open(app: &App) -> Result<Option<DesignStore>, String> {
        let path = app.data_dir.join("design.db");
        if !path.exists() {
            return Ok(None);
        }
        DesignStore::open(&path)
            .map(Some)
            .map_err(|e| e.to_string())
    }

    /// `GET /api/design`: every studio with its artboards, the newest version
    /// behind each one, the gate's last word, and what still needs a run.
    pub fn overview(app: &App) -> Response {
        let store = match open(app) {
            Ok(Some(store)) => store,
            Ok(None) => return json_ok(json!({"studios": [], "totals": totals(0, 0, 0, 0, 0)})),
            Err(e) => return err_json(500, "DESIGN_DB", &format!("open design.db: {e}")),
        };
        let studios = match store.all_studios() {
            Ok(studios) => studios,
            Err(e) => return err_json(500, "DESIGN_DB", &format!("list studios: {e}")),
        };
        let mut rows = Vec::new();
        let (mut artboards, mut ungated, mut stale, mut failing) = (0u64, 0u64, 0u64, 0u64);
        for studio in &studios {
            let boards = match store.artboards(studio.id) {
                Ok(boards) => boards,
                Err(e) => return err_json(500, "DESIGN_DB", &format!("list artboards: {e}")),
            };
            let mut out = Vec::new();
            let (mut u, mut s, mut f) = (0u64, 0u64, 0u64);
            for board in &boards {
                let gate = match store.last_gate(studio.id, &board.name) {
                    Ok(gate) => gate,
                    Err(e) => return err_json(500, "DESIGN_DB", &format!("read gate: {e}")),
                };
                let state = gate_state(gate.as_ref(), board.latest);
                match state {
                    "ungated" => u += 1,
                    "stale" => s += 1,
                    "failing" => f += 1,
                    _ => {}
                }
                out.push(json!({
                    "name": board.name.as_str(),
                    "versions": board.versions,
                    "latest": board.latest,
                    "updated_ms": board.updated_ms,
                    "gate": gate_json(gate.as_ref()),
                    "state": state,
                }));
            }
            artboards += boards.len() as u64;
            ungated += u;
            stale += s;
            failing += f;
            rows.push(json!({
                "id": studio.id,
                "root": studio.root_id.as_str(),
                "name": studio.name.as_str(),
                "artifact_type": studio.artifact_type.as_str(),
                "brief": studio.brief.as_str(),
                "system": studio.system.as_str(),
                "artboards": out,
                "outstanding": u + s + f,
            }));
        }
        json_ok(json!({
            "studios": rows,
            "totals": totals(studios.len() as u64, artboards, ungated, stale, failing),
        }))
    }

    /// `GET /api/design/studios/:id`: one studio with the versions behind each
    /// of its artboards.
    pub fn studio(app: &App, id: &str) -> Response {
        let wanted = match id.parse::<i64>() {
            Ok(id) => id,
            Err(_) => return err_json(404, "DESIGN_NO_STUDIO", &format!("no studio {id}")),
        };
        let store = match open(app) {
            Ok(Some(store)) => store,
            Ok(None) => {
                return err_json(404, "DESIGN_NO_STUDIO", &format!("no studio {wanted}"))
            }
            Err(e) => return err_json(500, "DESIGN_DB", &format!("open design.db: {e}")),
        };
        let studios = match store.all_studios() {
            Ok(studios) => studios,
            Err(e) => return err_json(500, "DESIGN_DB", &format!("list studios: {e}")),
        };
        let Some(found) = studios.iter().find(|studio| studio.id == wanted) else {
            return err_json(404, "DESIGN_NO_STUDIO", &format!("no studio {wanted}"));
        };
        let boards = match store.artboards(found.id) {
            Ok(boards) => boards,
            Err(e) => return err_json(500, "DESIGN_DB", &format!("list artboards: {e}")),
        };
        let mut rows = Vec::new();
        for board in &boards {
            let gate = match store.last_gate(found.id, &board.name) {
                Ok(gate) => gate,
                Err(e) => return err_json(500, "DESIGN_DB", &format!("read gate: {e}")),
            };
            let history = match store.versions(found.id, &board.name, HISTORY) {
                Ok(history) => history,
                Err(e) => return err_json(500, "DESIGN_DB", &format!("list versions: {e}")),
            };
            rows.push(json!({
                "name": board.name.as_str(),
                "versions": board.versions,
                "latest": board.latest,
                "updated_ms": board.updated_ms,
                "gate": gate_json(gate.as_ref()),
                "state": gate_state(gate.as_ref(), board.latest),
                "history": history
                    .iter()
                    .map(|version| json!({
                        "v": version.v,
                        "kind": version.kind.as_str(),
                        "note": version.note.as_str(),
                        "ts_ms": version.ts_ms,
                    }))
                    .collect::<Vec<_>>(),
            }));
        }
        json_ok(json!({
            "studio": {
                "id": found.id,
                "root": found.root_id.as_str(),
                "name": found.name.as_str(),
                "artifact_type": found.artifact_type.as_str(),
                "brief": found.brief.as_str(),
                "system": found.system.as_str(),
            },
            "artboards": rows,
        }))
    }
}
