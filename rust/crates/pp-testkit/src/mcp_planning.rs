//! Controlled edits and durable-state observations for disposable MCP fixtures.
use rusqlite::{Connection, params};
use serde_json::Value;
use std::path::Path;

/// Seed SQL for disposable MCP build-planning tests (`<data-dir>` is replaced by the test root).
pub const SEED: &str = concat!(
    "INSERT OR IGNORE INTO build_profiles(id,tenant_id,name) VALUES(1,'default','Fixture Build'),(2,'foreign','Foreign Build');\n",
    "INSERT OR IGNORE INTO projects(id,tenant_id,name,url,source_type,branch) VALUES(1,'default','Base','','local','main');\n",
    "UPDATE projects SET name='Base' WHERE id=1;\n",
    "INSERT INTO projects(id,tenant_id,name,url,source_type,branch,local_path,last_synced_at) VALUES(2,'default','Addon','','local','main','<data-dir>/repos/2','2026-11-01T00:00:00.000Z'),(3,'foreign','Secret','','local','main','<data-dir>/repos/3','2026-11-01T00:00:00.000Z');\n",
    "INSERT OR IGNORE INTO profile_layers(id,tenant_id,profile_id,layer_order,layer_type,project_id) VALUES(1,'default',1,0,'base',1);\n",
    "INSERT INTO app_settings(tenant_id,key,value) VALUES('default','build_planning.v1.1','{\"version\":1,\"build_id\":1,\"special_request\":\"Fixture\",\"requirements\":[],\"evidence\":[],\"contributions\":[],\"compatibility_findings\":[],\"differences\":[],\"resolutions\":{},\"role_filaments\":[],\"checklist_items\":[],\"draft_review_blockers\":[],\"created_at\":\"2026-11-01T00:00:00.000Z\",\"updated_at\":\"2026-11-01T00:00:00.000Z\"}');\n",
);

pub fn edit(path: &Path, sql: &str) -> rusqlite::Result<()> {
    Connection::open(path)?.execute_batch(sql)
}
pub fn setting(path: &Path, key: &str) -> Result<Value, Box<dyn std::error::Error>> {
    let raw: String = Connection::open(path)?.query_row(
        "SELECT value FROM app_settings WHERE tenant_id='default' AND key=?1",
        [key],
        |r| r.get(0),
    )?;
    Ok(serde_json::from_str(&raw)?)
}
pub fn save(path: &Path, key: &str, value: &Value) -> rusqlite::Result<()> {
    Connection::open(path)?.execute(
        "INSERT OR REPLACE INTO app_settings(tenant_id,key,value) VALUES('default',?1,?2)",
        params![key, value.to_string()],
    )?;
    Ok(())
}
// API-key last-used bookkeeping is outside the proposed Build operation.
pub fn state(path: &Path) -> rusqlite::Result<Vec<Vec<Vec<String>>>> {
    let db = Connection::open(path)?;
    [
        "SELECT * FROM profile_layers ORDER BY id",
        "SELECT * FROM app_settings WHERE key <> 'api_keys_v1' ORDER BY tenant_id,key",
        "SELECT * FROM plan_decisions ORDER BY id",
    ]
    .into_iter()
    .map(|sql| {
        let mut query = db.prepare(sql)?;
        let columns = query.column_count();
        query
            .query_map([], |row| {
                (0..columns)
                    .map(|i| Ok(format!("{:?}", row.get_ref(i)?)))
                    .collect::<rusqlite::Result<Vec<_>>>()
            })?
            .collect::<rusqlite::Result<Vec<_>>>()
    })
    .collect()
}
/// A draft's Parts as `(id, included, quantity_override)`, in id order.
pub fn draft_parts(path: &Path, draft_id: i64) -> rusqlite::Result<Vec<(i64, bool, Option<i64>)>> {
    let db = Connection::open(path)?;
    let mut query = db.prepare(
        "SELECT id,included,quantity_override FROM plan_draft_parts WHERE draft_id=?1 ORDER BY id",
    )?;
    query
        .query_map([draft_id], |row| {
            Ok((row.get(0)?, row.get::<_, i64>(1)? != 0, row.get(2)?))
        })?
        .collect()
}
/// A Build's layers as `(layer_type, project_id)`, in layer order.
pub fn layers(path: &Path, build: i64) -> rusqlite::Result<Vec<(String, i64)>> {
    let db = Connection::open(path)?;
    let mut query = db.prepare(
        "SELECT layer_type,project_id FROM profile_layers WHERE profile_id=?1 ORDER BY layer_order,id",
    )?;
    query
        .query_map([build], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect()
}
/// A Build's drafts as `(id, state)`, in id order.
pub fn drafts(path: &Path, build: i64) -> rusqlite::Result<Vec<(i64, String)>> {
    let db = Connection::open(path)?;
    let mut query =
        db.prepare("SELECT id,state FROM plan_drafts WHERE profile_id=?1 ORDER BY id")?;
    query
        .query_map([build], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect()
}
