//! Converts Node's optional `kit-catalog.{json,yaml}` or `manifests/kit-catalog.{json,yaml}`
//! into SQLite `kit_catalogs`. Rust never writes `kit-catalog.yaml` or `kit-catalog.json` to disk.

use super::convert::Counts as Notes;
use super::{ImportError, convert::SettingsReport, io_error, open_regular};
use crate::kit_catalog::{KitCatalog, KitCatalogError, MAX_CATALOG_BYTES, validate_and_serialize};
use rusqlite::{Connection, params};
use serde_json::{Map, Value};
use std::{io::Read, path::Path};

const CANDIDATES: [&str; 4] = [
    // ast-grep-ignore: no-writer-family-literal -- Names the legacy Node file the import reads; this module writes nothing to disk.
    "kit-catalog.json",
    // ast-grep-ignore: no-writer-family-literal -- Names the legacy Node file the import reads; this module writes nothing to disk.
    "kit-catalog.yaml",
    // ast-grep-ignore: no-writer-family-literal -- Names the legacy Node file the import reads; this module writes nothing to disk.
    "manifests/kit-catalog.json",
    // ast-grep-ignore: no-writer-family-literal -- Names the legacy Node file the import reads; this module writes nothing to disk.
    "manifests/kit-catalog.yaml",
];

pub(crate) fn is_archive_document(path: &str) -> bool {
    CANDIDATES[2..].contains(&path)
}

pub(super) fn convert(conn: &Connection, documents: &Path) -> Result<SettingsReport, ImportError> {
    let mut notes = Notes::new();
    let Some((candidate, bytes)) = read_first_candidate(documents)? else {
        return Ok(notes.report());
    };
    let sql = "SELECT EXISTS(SELECT 1 FROM kit_catalogs WHERE tenant_id = 'default')";
    if conn.query_row(sql, [], |r| r.get::<_, bool>(0))? {
        notes.fault("kit_catalogs table already holds rows");
        return Ok(notes.report());
    }
    match parse_and_validate(candidate, &bytes, &mut notes) {
        Ok(json) => {
            let now = crate::auth::catalog_timestamp();
            let ins = "INSERT INTO kit_catalogs (tenant_id, revision, catalog_json, updated_at) VALUES ('default', 1, ?1, ?2)";
            conn.execute(ins, params![json, now])?;
        }
        Err(fault) => notes.fault(fault),
    }
    Ok(notes.report())
}

fn parse_and_validate(
    candidate: &str,
    bytes: &[u8],
    notes: &mut Notes,
) -> Result<String, &'static str> {
    if bytes.len() > MAX_CATALOG_BYTES {
        return Err("kit catalog exceeds maximum size");
    }
    let text = std::str::from_utf8(bytes).map_err(|_| "kit catalog is not valid UTF-8")?;
    let is_json = candidate.ends_with(".json");
    let mut value = if is_json {
        serde_json::from_str::<Value>(text).ok()
    } else {
        crate::working_drafts::source_reads::parse_yaml_value(text.as_bytes())
    }
    .ok_or(if is_json {
        "kit catalog is not valid JSON"
    } else {
        "kit catalog is not valid YAML"
    })?;
    let root = value
        .as_object_mut()
        .ok_or("kit catalog is not an object")?;
    strip_unknown_catalog(root, notes);
    let catalog: KitCatalog =
        serde_json::from_value(value).map_err(|_| "kit catalog failed validation")?;
    validate_and_serialize(&catalog).map_err(|e| match e {
        KitCatalogError::TooLarge => "kit catalog exceeds maximum size",
        _ => "kit catalog failed validation",
    })
}

fn read_first_candidate(documents: &Path) -> Result<Option<(&'static str, Vec<u8>)>, ImportError> {
    for candidate in CANDIDATES {
        if let Some((dir, _)) = candidate.split_once('/') {
            let parent = documents.join(dir);
            if parent
                .symlink_metadata()
                .is_ok_and(|m| m.file_type().is_symlink())
            {
                let err = std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "not a directory; the import follows no link",
                );
                return Err(io_error(&parent, err));
            }
        }
        let path = documents.join(candidate);
        let Some(file) = open_regular(&path)? else {
            continue;
        };
        let mut bytes = Vec::new();
        file.take(MAX_CATALOG_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| io_error(&path, e))?;
        return Ok(Some((candidate, bytes)));
    }
    Ok(None)
}

fn drop_unknown(map: &mut Map<String, Value>, allowed: &str, scope: &str, notes: &mut Notes) {
    let extras: Vec<String> = map
        .keys()
        .filter(|k| !allowed.split_ascii_whitespace().any(|a| a == k.as_str()))
        .cloned()
        .collect();
    for key in extras {
        map.remove(&key);
        notes.note(&format!("dropped {scope} {key}"));
    }
}

fn strip_unknown_catalog(root: &mut Map<String, Value>, notes: &mut Notes) {
    drop_unknown(
        root,
        "version bases addon_categories stack_presets",
        "kit_catalog",
        notes,
    );
    for (sec, keys, scope) in [
        (
            "bases",
            "label source_name printer_family default_addons compatible_addons",
            "kit_catalog base",
        ),
        (
            "addon_categories",
            "label rule replaces_slot sources",
            "kit_catalog addon_category",
        ),
        (
            "stack_presets",
            "label base base_tag base_branch addon_sources default_selections",
            "kit_catalog stack_preset",
        ),
    ] {
        let Some(map) = root.get_mut(sec).and_then(Value::as_object_mut) else {
            continue;
        };
        for entry in map.values_mut().filter_map(Value::as_object_mut) {
            drop_unknown(entry, keys, scope, notes);
        }
    }
    if let Some(cats) = root
        .get_mut("addon_categories")
        .and_then(Value::as_object_mut)
    {
        for src in cats
            .values_mut()
            .filter_map(|c| c.get_mut("sources")?.as_array_mut())
            .flatten()
            .filter_map(Value::as_object_mut)
        {
            drop_unknown(
                src,
                "name variant_id label compatible_bases",
                "kit_catalog addon_source",
                notes,
            );
        }
    }
}
