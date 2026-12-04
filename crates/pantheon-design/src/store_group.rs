//! the bookkeeping around the document: studios, versions, gate runs and
//! the props/slider values a reader set.
//!
//! a document is a file in the checkout; its history is here, in SQLite
//! under the surface's own data dir. one schema, one migration path. the
//! store is opened per call rather than held: a design tool runs once, and
//! a long-lived connection in the runtime would need a lock the session
//! does not have.

use crate::gate_group::GateReport;
use crate::{DesignError, Result};
use rusqlite::{params, Connection, OptionalExtension};
use std::path::Path;

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct Studio {
    pub id: i64,
    pub root_id: String,
    pub name: String,
    pub artifact_type: String,
    pub brief: String,
    pub system: String,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct VersionRow {
    pub v: i64,
    pub kind: String,
    pub note: String,
    pub ts_ms: i64,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct GateRecord {
    pub id: i64,
    /// The version the gate ran against. Older than the artboard's newest
    /// version means that version was never gated.
    pub version: i64,
    pub verdict: String,
    pub must_count: i64,
    pub findings: serde_json::Value,
    pub ts_ms: i64,
}

/// One artboard as the version history knows it: the newest version, how many
/// the store still keeps, and when it last changed.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct ArtboardRow {
    pub name: String,
    pub versions: i64,
    pub latest: i64,
    pub updated_ms: i64,
}

/// Versions kept per artboard. A reader can raise it in `[design]`; the
/// store trims to whatever it is told.
pub const DEFAULT_VERSIONS: i64 = 20;

const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS studios (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  root_id TEXT NOT NULL,
  name TEXT NOT NULL,
  artifact_type TEXT NOT NULL DEFAULT '',
  brief TEXT NOT NULL DEFAULT '',
  system TEXT NOT NULL DEFAULT '',
  created_ms INTEGER NOT NULL,
  updated_ms INTEGER NOT NULL,
  UNIQUE(root_id, name)
);
CREATE TABLE IF NOT EXISTS versions (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  studio_id INTEGER NOT NULL,
  artboard TEXT NOT NULL,
  v INTEGER NOT NULL,
  kind TEXT NOT NULL,
  note TEXT NOT NULL DEFAULT '',
  html TEXT NOT NULL,
  digest TEXT NOT NULL,
  ts_ms INTEGER NOT NULL,
  UNIQUE(studio_id, artboard, v)
);
CREATE INDEX IF NOT EXISTS idx_versions_artboard ON versions(studio_id, artboard, v);
CREATE TABLE IF NOT EXISTS gate_runs (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  studio_id INTEGER NOT NULL,
  artboard TEXT NOT NULL,
  version INTEGER NOT NULL,
  profile TEXT NOT NULL,
  verdict TEXT NOT NULL,
  must_count INTEGER NOT NULL,
  findings_json TEXT NOT NULL,
  repairs_json TEXT NOT NULL,
  ts_ms INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS overrides (
  studio_id INTEGER NOT NULL,
  artboard TEXT NOT NULL,
  texts_json TEXT NOT NULL DEFAULT '{}',
  knobs_json TEXT NOT NULL DEFAULT '{}',
  PRIMARY KEY (studio_id, artboard)
);
CREATE TABLE IF NOT EXISTS assets (
  id TEXT PRIMARY KEY,
  studio_id INTEGER NOT NULL,
  query TEXT NOT NULL DEFAULT '',
  source TEXT NOT NULL DEFAULT '',
  title TEXT NOT NULL DEFAULT '',
  page TEXT NOT NULL DEFAULT '',
  url TEXT NOT NULL,
  credit TEXT NOT NULL DEFAULT '',
  license_name TEXT NOT NULL DEFAULT '',
  license_url TEXT NOT NULL DEFAULT '',
  state TEXT NOT NULL,
  bytes INTEGER NOT NULL DEFAULT 0,
  digest TEXT NOT NULL DEFAULT '',
  file TEXT NOT NULL DEFAULT '',
  created_ms INTEGER NOT NULL,
  updated_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_assets_studio ON assets(studio_id);";

fn db_err(e: impl std::fmt::Display) -> DesignError {
    DesignError::new("DESIGN_DB", format!("the design store failed: {e}"))
        .with_remediation("delete <data_dir>/design.db to start the history again")
}

/// One asset row, as the schema orders the columns.
fn asset_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<crate::assets_group::Asset> {
    use crate::assets_group::{Asset, AssetState, License};
    let name: String = row.get(7)?;
    let url: String = row.get(8)?;
    let license = if name.trim().is_empty() {
        None
    } else {
        Some(License { name, url })
    };
    let raw: String = row.get(9)?;
    let state = AssetState::parse(&raw).unwrap_or(AssetState::Discoverable);
    Ok(Asset {
        id: row.get(0)?,
        title: row.get(1)?,
        url: row.get(2)?,
        page: row.get(3)?,
        query: row.get(4)?,
        source: row.get(5)?,
        credit: row.get(6)?,
        license,
        // An unreadable state reads as the weakest claim, never as one
        // the operator may have licensed.
        state,
        // The column is an INTEGER, and rusqlite has no `FromSql` for u64.
        bytes: row.get::<_, i64>(10)? as u64,
        digest: row.get(11)?,
        file: row.get(12)?,
    })
}

/// One studio row, as the schema orders the columns.
fn studio_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Studio> {
    Ok(Studio {
        id: row.get(0)?,
        root_id: row.get(1)?,
        name: row.get(2)?,
        artifact_type: row.get(3)?,
        brief: row.get(4)?,
        system: row.get(5)?,
    })
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

pub struct DesignStore {
    conn: Connection,
}

impl DesignStore {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| db_err(format!("{}: {e}", parent.display())))?;
        }
        let conn = Connection::open(path).map_err(db_err)?;
        Self::init(conn)
    }

    /// A store in memory, for tests and for a host that wants no history.
    pub fn in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory().map_err(db_err)?;
        Self::init(conn)
    }

    fn init(conn: Connection) -> Result<Self> {
        conn.execute_batch(SCHEMA).map_err(db_err)?;
        Ok(Self { conn })
    }

    /// One studio per checkout folder and name. The default studio is the
    /// empty name, so a canvas with flat artboards needs no setup.
    pub fn upsert_studio(
        &self,
        root_id: &str,
        name: &str,
        artifact_type: &str,
        brief: &str,
    ) -> Result<i64> {
        let now = now_ms();
        self.conn
            .execute(
                "INSERT INTO studios (root_id, name, artifact_type, brief, created_ms, updated_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?5)
                 ON CONFLICT(root_id, name) DO UPDATE SET
                   artifact_type = CASE WHEN excluded.artifact_type = '' THEN studios.artifact_type ELSE excluded.artifact_type END,
                   brief = CASE WHEN excluded.brief = '' THEN studios.brief ELSE excluded.brief END,
                   updated_ms = excluded.updated_ms",
                params![root_id, name, artifact_type, brief, now],
            )
            .map_err(db_err)?;
        self.conn
            .query_row(
                "SELECT id FROM studios WHERE root_id = ?1 AND name = ?2",
                params![root_id, name],
                |row| row.get::<_, i64>(0),
            )
            .map_err(db_err)
    }

    pub fn studio(&self, root_id: &str, name: &str) -> Result<Option<Studio>> {
        self.conn
            .query_row(
                "SELECT id, root_id, name, artifact_type, brief, system FROM studios
                 WHERE root_id = ?1 AND name = ?2",
                params![root_id, name],
                studio_row,
            )
            .optional()
            .map_err(db_err)
    }

    pub fn studios(&self, root_id: &str) -> Result<Vec<Studio>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, root_id, name, artifact_type, brief, system FROM studios
                 WHERE root_id = ?1 ORDER BY name",
            )
            .map_err(db_err)?;
        let rows = stmt
            .query_map(params![root_id], studio_row)
            .map_err(db_err)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(db_err)?);
        }
        Ok(out)
    }

    /// Every studio in the store, whatever checkout owns it: the dashboard's
    /// overview reads the whole history, not one project's slice of it.
    pub fn all_studios(&self) -> Result<Vec<Studio>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, root_id, name, artifact_type, brief, system FROM studios
                 ORDER BY root_id, name",
            )
            .map_err(db_err)?;
        let rows = stmt.query_map([], studio_row).map_err(db_err)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(db_err)?);
        }
        Ok(out)
    }

    /// The artboards a studio holds, most recently changed first. An artboard
    /// is here once something was written through the subsystem; an HTML file
    /// with no version behind it is not one yet.
    pub fn artboards(&self, studio_id: i64) -> Result<Vec<ArtboardRow>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT artboard, COUNT(*), MAX(v), MAX(ts_ms) FROM versions
                 WHERE studio_id = ?1 GROUP BY artboard ORDER BY MAX(ts_ms) DESC, artboard",
            )
            .map_err(db_err)?;
        let rows = stmt
            .query_map(params![studio_id], |row| {
                Ok(ArtboardRow {
                    name: row.get(0)?,
                    versions: row.get(1)?,
                    latest: row.get(2)?,
                    updated_ms: row.get(3)?,
                })
            })
            .map_err(db_err)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(db_err)?);
        }
        Ok(out)
    }

    pub fn bind_system(&self, studio_id: i64, system: &str) -> Result<()> {
        self.conn
            .execute(
                "UPDATE studios SET system = ?2, updated_ms = ?3 WHERE id = ?1",
                params![studio_id, system, now_ms()],
            )
            .map_err(db_err)?;
        Ok(())
    }

    /// Append a version. The number rises and is never reused, so a
    /// restored version is a new version, not a rewrite of the past.
    pub fn push_version(
        &self,
        studio_id: i64,
        artboard: &str,
        kind: &str,
        note: &str,
        html: &str,
        keep: i64,
    ) -> Result<i64> {
        let last: Option<i64> = self
            .conn
            .query_row(
                "SELECT MAX(v) FROM versions WHERE studio_id = ?1 AND artboard = ?2",
                params![studio_id, artboard],
                |row| row.get(0),
            )
            .map_err(db_err)?;
        let v = last.unwrap_or(0) + 1;
        self.conn
            .execute(
                "INSERT INTO versions (studio_id, artboard, v, kind, note, html, digest, ts_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    studio_id,
                    artboard,
                    v,
                    kind,
                    note,
                    html,
                    crate::digest(html),
                    now_ms()
                ],
            )
            .map_err(db_err)?;
        let keep = keep.max(1);
        self.conn
            .execute(
                "DELETE FROM versions WHERE studio_id = ?1 AND artboard = ?2 AND v <= ?3 - ?4",
                params![studio_id, artboard, v, keep],
            )
            .map_err(db_err)?;
        Ok(v)
    }

    pub fn versions(&self, studio_id: i64, artboard: &str, limit: i64) -> Result<Vec<VersionRow>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT v, kind, note, ts_ms FROM versions
                 WHERE studio_id = ?1 AND artboard = ?2 ORDER BY v DESC LIMIT ?3",
            )
            .map_err(db_err)?;
        let rows = stmt
            .query_map(params![studio_id, artboard, limit.clamp(1, 100)], |row| {
                Ok(VersionRow {
                    v: row.get(0)?,
                    kind: row.get(1)?,
                    note: row.get(2)?,
                    ts_ms: row.get(3)?,
                })
            })
            .map_err(db_err)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(db_err)?);
        }
        Ok(out)
    }

    pub fn version_html(&self, studio_id: i64, artboard: &str, v: i64) -> Result<String> {
        self.conn
            .query_row(
                "SELECT html FROM versions WHERE studio_id = ?1 AND artboard = ?2 AND v = ?3",
                params![studio_id, artboard, v],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(db_err)?
            .ok_or_else(|| {
                DesignError::new("DESIGN_NO_VERSION", format!("no version {v} of {artboard}"))
                    .with_remediation("run design_versions for the versions that exist")
            })
    }

    /// Record one asset: where it came from, what the source credits, and
    /// what it states about the licence. The row keeps the state, so a
    /// second call with the same address updates it rather than forking a
    /// second record for one picture.
    pub fn save_asset(&self, studio_id: i64, asset: &crate::assets_group::Asset) -> Result<()> {
        let now = now_ms();
        let (license_name, license_url) = match &asset.license {
            Some(license) => (license.name.clone(), license.url.clone()),
            None => (String::new(), String::new()),
        };
        self.conn
            .execute(
                "INSERT INTO assets (id, studio_id, query, source, title, page, url, credit,
                   license_name, license_url, state, bytes, digest, file, created_ms, updated_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?15)
                 ON CONFLICT(id) DO UPDATE SET
                   studio_id = excluded.studio_id,
                   title = excluded.title,
                   page = excluded.page,
                   credit = excluded.credit,
                   license_name = excluded.license_name,
                   license_url = excluded.license_url,
                   query = CASE WHEN excluded.query = '' THEN assets.query ELSE excluded.query END,
                   source = CASE WHEN excluded.source = '' THEN assets.source ELSE excluded.source END,
                   -- A later claim about a licence never wipes the copy a
                   -- download made, and never downgrades the state a
                   -- picture already reached. The ladder only goes up:
                   -- discoverable, licensed, downloaded, embedded.
                   state = CASE
                     WHEN assets.state = 'embedded' OR excluded.state = 'embedded' THEN 'embedded'
                     WHEN assets.state = 'downloaded' OR excluded.state = 'downloaded' THEN 'downloaded'
                     WHEN assets.state = 'licensed' OR excluded.state = 'licensed' THEN 'licensed'
                     ELSE excluded.state END,
                   bytes = CASE WHEN excluded.bytes > 0 THEN excluded.bytes ELSE assets.bytes END,
                   digest = CASE WHEN excluded.digest = '' THEN assets.digest ELSE excluded.digest END,
                   file = CASE WHEN excluded.file = '' THEN assets.file ELSE excluded.file END,
                   updated_ms = excluded.updated_ms",
                params![
                    asset.id,
                    studio_id,
                    asset.query,
                    asset.source,
                    asset.title,
                    asset.page,
                    asset.url,
                    asset.credit,
                    license_name,
                    license_url,
                    asset.state.as_str(),
                    // rusqlite has no `ToSql` for u64: the column is an
                    // INTEGER, which is i64.
                    asset.bytes as i64,
                    asset.digest,
                    asset.file,
                    now
                ],
            )
            .map_err(db_err)?;
        Ok(())
    }

    pub fn asset(&self, studio_id: i64, id: &str) -> Result<Option<crate::assets_group::Asset>> {
        self.conn
            .query_row(
                "SELECT id, title, url, page, query, source, credit, license_name, license_url,
                   state, bytes, digest, file
                 FROM assets WHERE studio_id = ?1 AND id = ?2",
                params![studio_id, id],
                asset_row,
            )
            .optional()
            .map_err(db_err)
    }

    pub fn assets(&self, studio_id: i64) -> Result<Vec<crate::assets_group::Asset>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, title, url, page, query, source, credit, license_name, license_url,
                   state, bytes, digest, file
                 FROM assets WHERE studio_id = ?1 ORDER BY created_ms DESC, id",
            )
            .map_err(db_err)?;
        let rows = stmt
            .query_map(params![studio_id], asset_row)
            .map_err(db_err)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(db_err)?);
        }
        Ok(out)
    }

    pub fn record_gate(
        &self,
        studio_id: i64,
        artboard: &str,
        version: i64,
        report: &GateReport,
    ) -> Result<i64> {
        let findings = serde_json::to_string(&report.findings)
            .map_err(|e| DesignError::new("DESIGN_DB", e.to_string()))?;
        let repairs = serde_json::to_string(&report.repairs)
            .map_err(|e| DesignError::new("DESIGN_DB", e.to_string()))?;
        self.conn
            .execute(
                "INSERT INTO gate_runs (studio_id, artboard, version, profile, verdict, must_count, findings_json, repairs_json, ts_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    studio_id,
                    artboard,
                    version,
                    report.profile,
                    report.verdict,
                    report.must_count() as i64,
                    findings,
                    repairs,
                    now_ms()
                ],
            )
            .map_err(db_err)?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn last_gate(&self, studio_id: i64, artboard: &str) -> Result<Option<GateRecord>> {
        self.conn
            .query_row(
                "SELECT id, version, verdict, must_count, findings_json, ts_ms FROM gate_runs
                 WHERE studio_id = ?1 AND artboard = ?2 ORDER BY id DESC LIMIT 1",
                params![studio_id, artboard],
                |row| {
                    let findings: String = row.get(4)?;
                    Ok(GateRecord {
                        id: row.get(0)?,
                        version: row.get(1)?,
                        verdict: row.get(2)?,
                        must_count: row.get(3)?,
                        findings: serde_json::from_str(&findings)
                            .unwrap_or(serde_json::Value::Array(Vec::new())),
                        ts_ms: row.get(5)?,
                    })
                },
            )
            .optional()
            .map_err(db_err)
    }

    pub fn set_knob_values(
        &self,
        studio_id: i64,
        artboard: &str,
        knobs: &std::collections::BTreeMap<String, String>,
    ) -> Result<()> {
        let json = serde_json::to_string(knobs)
            .map_err(|e| DesignError::new("DESIGN_DB", e.to_string()))?;
        self.conn
            .execute(
                "INSERT INTO overrides (studio_id, artboard, knobs_json) VALUES (?1, ?2, ?3)
                 ON CONFLICT(studio_id, artboard) DO UPDATE SET knobs_json = excluded.knobs_json",
                params![studio_id, artboard, json],
            )
            .map_err(db_err)?;
        Ok(())
    }

    pub fn knob_values(
        &self,
        studio_id: i64,
        artboard: &str,
    ) -> Result<std::collections::BTreeMap<String, String>> {
        let raw: Option<String> = self
            .conn
            .query_row(
                "SELECT knobs_json FROM overrides WHERE studio_id = ?1 AND artboard = ?2",
                params![studio_id, artboard],
                |row| row.get(0),
            )
            .optional()
            .map_err(db_err)?;
        Ok(raw
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> DesignStore {
        DesignStore::in_memory().unwrap()
    }

    #[test]
    fn studios_are_one_per_checkout_and_name() {
        let store = store();
        let first = store
            .upsert_studio("root", "", "website", "a clinic")
            .unwrap();
        let again = store.upsert_studio("root", "launch", "", "").unwrap();
        assert_ne!(first, again);
        assert_eq!(store.upsert_studio("root", "", "", "").unwrap(), first);
        let studio = store.studio("root", "").unwrap().unwrap();
        assert_eq!(studio.artifact_type, "website");
        assert_eq!(studio.brief, "a clinic");
        assert_eq!(store.studios("root").unwrap().len(), 2);
        store.bind_system(first, "Ink").unwrap();
        assert_eq!(store.studio("root", "").unwrap().unwrap().system, "Ink");
    }

    #[test]
    fn versions_rise_are_kept_and_trimmed() {
        let store = store();
        let studio = store.upsert_studio("root", "", "", "").unwrap();
        let first = store
            .push_version(studio, "home.html", "generate", "first", "<h1>1</h1>", 3)
            .unwrap();
        assert_eq!(first, 1);
        for n in 2..=5 {
            store
                .push_version(
                    studio,
                    "home.html",
                    "refine",
                    "",
                    &format!("<h1>{n}</h1>"),
                    3,
                )
                .unwrap();
        }
        let rows = store.versions(studio, "home.html", 10).unwrap();
        assert_eq!(rows.len(), 3, "retention trims to three");
        assert_eq!(rows[0].v, 5);
        assert_eq!(
            store.version_html(studio, "home.html", 5).unwrap(),
            "<h1>5</h1>"
        );
        let err = store.version_html(studio, "home.html", 1).unwrap_err();
        assert_eq!(err.code, "DESIGN_NO_VERSION");
        // A second artboard numbers its own versions from one.
        assert_eq!(
            store
                .push_version(studio, "pricing.html", "generate", "", "<h1>x</h1>", 20)
                .unwrap(),
            1
        );
    }

    #[test]
    fn a_gate_run_is_recorded_and_read_back() {
        let store = store();
        let studio = store.upsert_studio("root", "", "website", "").unwrap();
        let report = crate::gate_group::GateReport {
            profile: "website".into(),
            verdict: "fail",
            findings: vec![crate::gate_group::Finding {
                rule: "doc-title",
                family: crate::gate_group::Family::Structure,
                severity: crate::gate_group::Severity::Must,
                message: "no title".into(),
            }],
            repairs: Vec::new(),
            waived: Vec::new(),
        };
        let id = store.record_gate(studio, "home.html", 3, &report).unwrap();
        let last = store.last_gate(studio, "home.html").unwrap().unwrap();
        assert_eq!(last.id, id);
        assert_eq!(last.version, 3);
        assert_eq!(last.verdict, "fail");
        assert_eq!(last.must_count, 1);
        assert_eq!(last.findings.as_array().unwrap()[0]["rule"], "doc-title");
        assert!(store.last_gate(studio, "other.html").unwrap().is_none());
    }

    #[test]
    fn every_checkout_is_in_the_overview_and_each_artboard_names_its_newest_version() {
        let store = store();
        let one = store.upsert_studio("root-a", "", "website", "").unwrap();
        let two = store
            .upsert_studio("root-b", "launch", "slides", "")
            .unwrap();
        store
            .push_version(one, "home.html", "generate", "", "<h1>1</h1>", 20)
            .unwrap();
        store
            .push_version(one, "home.html", "refine", "", "<h1>2</h1>", 20)
            .unwrap();
        store
            .push_version(one, "pricing.html", "generate", "", "<p>x</p>", 20)
            .unwrap();
        store
            .push_version(two, "deck.html", "generate", "", "<p>y</p>", 20)
            .unwrap();

        // The overview spans checkouts: one row per studio, whichever root
        // recorded it.
        let studios = store.all_studios().unwrap();
        assert_eq!(studios.len(), 2);
        assert_eq!(studios[0].root_id, "root-a");
        assert_eq!(studios[1].root_id, "root-b");

        // One row per artboard, carrying its newest version, never one row
        // per version written.
        let artboards = store.artboards(one).unwrap();
        assert_eq!(artboards.len(), 2);
        let home = artboards.iter().find(|a| a.name == "home.html").unwrap();
        assert_eq!(home.versions, 2);
        assert_eq!(home.latest, 2);
        let deck = store.artboards(two).unwrap();
        assert_eq!(deck.len(), 1);
        assert_eq!(deck[0].latest, 1);
    }

    #[test]
    fn slider_values_round_trip_per_artboard() {
        let store = store();
        let studio = store.upsert_studio("root", "", "", "").unwrap();
        assert!(store.knob_values(studio, "home.html").unwrap().is_empty());
        let values =
            std::collections::BTreeMap::from([("--hero".to_string(), "128px".to_string())]);
        store.set_knob_values(studio, "home.html", &values).unwrap();
        assert_eq!(store.knob_values(studio, "home.html").unwrap(), values);
    }

    #[test]
    fn an_asset_round_trips_and_keeps_one_row_per_address() {
        use crate::assets_group::{Asset, AssetState, License};
        let store = store();
        let studio = store.upsert_studio("root", "", "", "").unwrap();
        let mut asset = Asset {
            id: "abc".to_string(),
            title: "Hero".to_string(),
            url: "https://example.com/hero.jpg".to_string(),
            page: String::new(),
            query: "rooftop".to_string(),
            source: "stub".to_string(),
            credit: "A. Photographer".to_string(),
            license: Some(License {
                name: "Unsplash License".to_string(),
                url: String::new(),
            }),
            state: AssetState::Licensed,
            bytes: 0,
            digest: String::new(),
            file: String::new(),
        };
        store.save_asset(studio, &asset).unwrap();
        let read = store.asset(studio, "abc").unwrap().unwrap();
        assert_eq!(read.license.as_ref().unwrap().name, "Unsplash License");
        assert_eq!(read.state, AssetState::Licensed);
        // A later stage of the same picture updates its row: one picture
        // is one row, and its history is the state it passed.
        asset.state = AssetState::Embedded;
        asset.file = "abc.jpg".to_string();
        store.save_asset(studio, &asset).unwrap();
        let assets = store.assets(studio).unwrap();
        assert_eq!(assets.len(), 1, "one picture is one row");
        assert_eq!(assets[0].state, AssetState::Embedded);
        assert_eq!(assets[0].file, "abc.jpg");
        assert!(store.assets(studio + 1).unwrap().is_empty());
    }
}
