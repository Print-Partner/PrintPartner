//! Converts Node's optional `path-hints.yaml` into SQLite `path_hints`.
//! Rust never writes `path-hints.yaml` to disk.

use super::convert::Counts as Notes;
use super::{ImportError, convert::SettingsReport, io_error, open_regular};
use crate::path_hints::{MAX_PATH_HINTS_BYTES, PathHints, PathHintsError, validate_and_serialize};
use rusqlite::{Connection, params};
use std::{io::Read, path::Path};

// ast-grep-ignore: no-writer-family-literal -- Names the legacy Node file the import reads; this module writes nothing to disk.
const FILE: &str = "path-hints.yaml";

pub(super) fn convert(conn: &Connection, documents: &Path) -> Result<SettingsReport, ImportError> {
    let mut notes = Notes::new();
    let path = documents.join(FILE);
    let Some(file) = open_regular(&path)? else {
        return Ok(notes.report());
    };
    let sql = "SELECT EXISTS(SELECT 1 FROM path_hints WHERE tenant_id = 'default')";
    if conn.query_row(sql, [], |r| r.get::<_, bool>(0))? {
        notes.fault("path_hints table already holds rows");
        return Ok(notes.report());
    }
    let mut bytes = Vec::new();
    file.take(MAX_PATH_HINTS_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| io_error(&path, e))?;
    match parse_and_validate(&bytes) {
        Ok(json) => {
            let now = crate::auth::catalog_timestamp();
            let ins = "INSERT INTO path_hints (tenant_id, revision, rules_json, updated_at) VALUES ('default', 1, ?1, ?2)";
            conn.execute(ins, params![json, now])?;
        }
        Err(fault) => notes.fault(fault),
    }
    Ok(notes.report())
}

fn parse_and_validate(bytes: &[u8]) -> Result<String, &'static str> {
    if bytes.len() > MAX_PATH_HINTS_BYTES {
        return Err("path hints exceeds maximum size");
    }
    let text = std::str::from_utf8(bytes).map_err(|_| "path hints is not valid UTF-8")?;
    let value = crate::working_drafts::source_reads::parse_yaml_value(text.as_bytes())
        .ok_or("path hints is not valid YAML")?;
    if !value.is_object() {
        return Err("path hints is not an object");
    }
    let hints: PathHints =
        serde_json::from_value(value).map_err(|_| "path hints failed validation")?;
    validate_and_serialize(&hints).map_err(|e| match e {
        PathHintsError::TooLarge => "path hints exceeds maximum size",
        _ => "path hints failed validation",
    })
}
