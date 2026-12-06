//! Imported slicer profiles: the printer, process and filament settings a
//! slicer applies, as defined by the **Slicer profile** entry in the
//! [glossary](https://github.com/Print-Partner/PrintPartner/blob/main/GLOSSARY.md)
//! (`GLOSSARY.md` at the repository root). A slicer profile is not a Plan;
//! "profile" in this module never means a Build's requirements.
//! [`ProfilesClient`] owns the GRE-437 profile-sync rows; rules are in
//! `docs/gre-437-profile-sync.md`.
use crate::{
    SettingsClient, Shared, WriterFailure, WriterOwner,
    auth::AuthPolicy,
    read_model::Credential,
    write::{authorize, runtime_installation},
};
use rusqlite::{Transaction, params};
use serde::Serialize;
use serde_json::value::RawValue;
use std::{
    path::Path,
    sync::{Arc, atomic::AtomicBool},
    time::Duration,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ProfileKind {
    Printer,
    Process,
    Filament,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SlicerKind {
    Orca,
    Prusa,
    Bambu,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct JsText {
    utf16: Vec<u16>,
}

impl JsText {
    pub fn from_utf16(utf16: Vec<u16>) -> Self {
        Self { utf16 }
    }

    pub fn from_string(value: impl AsRef<str>) -> Self {
        Self {
            utf16: value.as_ref().encode_utf16().collect(),
        }
    }

    pub fn as_utf16(&self) -> &[u16] {
        &self.utf16
    }

    pub fn to_string_lossy(&self) -> String {
        String::from_utf16_lossy(&self.utf16)
    }

    pub fn to_node_json_string(&self) -> String {
        let mut output = String::from("\"");
        for decoded in char::decode_utf16(self.utf16.iter().copied()) {
            match decoded {
                Ok('\u{0008}') => output.push_str("\\b"),
                Ok('\u{0009}') => output.push_str("\\t"),
                Ok('\u{000a}') => output.push_str("\\n"),
                Ok('\u{000c}') => output.push_str("\\f"),
                Ok('\u{000d}') => output.push_str("\\r"),
                Ok('"') => output.push_str("\\\""),
                Ok('\\') => output.push_str("\\\\"),
                Ok(control @ '\u{0000}'..='\u{001f}') => {
                    output.push_str(&format!("\\u{:04x}", u32::from(control)));
                }
                Ok(scalar) => output.push(scalar),
                Err(error) => {
                    output.push_str(&format!("\\u{:04x}", error.unpaired_surrogate()));
                }
            }
        }
        output.push('"');
        output
    }

    pub fn is_empty(&self) -> bool {
        self.utf16.is_empty()
    }
}

impl Serialize for JsText {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        RawValue::from_string(self.to_node_json_string())
            .map_err(serde::ser::Error::custom)?
            .serialize(serializer)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct JsInteger(f64);

impl JsInteger {
    pub fn new(value: f64) -> Result<Self, ImportShapeError> {
        if !value.is_finite() || value.fract() != 0.0 {
            return Err(ImportShapeError::NonIntegralNumber);
        }
        Ok(Self(if value == 0.0 { 0.0 } else { value }))
    }

    pub fn value(self) -> f64 {
        self.0
    }
}

impl Serialize for JsInteger {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_f64(self.0)
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct ImportProvenance {
    pub name: JsText,
    pub slicer_version: Option<JsText>,
    pub resolved_flat_config: JsText,
    pub source_path: JsText,
}

#[derive(Clone, Debug, Serialize)]
pub struct PrinterImportInput {
    pub provenance: ImportProvenance,
    pub slicer_format: SlicerKind,
    pub nozzle_diameter_mm: Option<JsText>,
    pub extruder_count: Option<JsInteger>,
    pub raw_json: Option<JsText>,
}

#[derive(Clone, Debug, Serialize)]
pub struct ProcessImportInput {
    pub provenance: ImportProvenance,
    pub slicer_format: SlicerKind,
    pub compatible_printers: Option<JsText>,
}

#[derive(Clone, Debug, Serialize)]
pub struct FilamentImportInput {
    pub provenance: ImportProvenance,
    pub material_type: JsText,
    pub nozzle_temp_c: Option<JsInteger>,
    pub bed_temp_c: Option<JsInteger>,
    pub fan_pct: Option<JsInteger>,
    pub extrusion_multiplier: Option<JsText>,
    pub pressure_advance: Option<JsText>,
    pub retraction: Option<JsText>,
    pub raw: RawFilamentSource,
}

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "format", content = "value", rename_all = "lowercase")]
pub enum RawFilamentSource {
    Json(JsText),
    Ini(JsText),
}

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
enum ProfileImportInner {
    Printer(PrinterImportInput),
    Process(ProcessImportInput),
    Filament(FilamentImportInput),
}

#[derive(Clone, Debug, Serialize)]
pub struct ProfileImport(ProfileImportInner);

impl ProfileImport {
    pub fn printer(input: PrinterImportInput) -> Result<Self, ImportShapeError> {
        validate_provenance(&input.provenance)?;
        Ok(Self(ProfileImportInner::Printer(input)))
    }

    pub fn process(input: ProcessImportInput) -> Result<Self, ImportShapeError> {
        validate_provenance(&input.provenance)?;
        Ok(Self(ProfileImportInner::Process(input)))
    }

    pub fn filament(input: FilamentImportInput) -> Result<Self, ImportShapeError> {
        validate_provenance(&input.provenance)?;
        Ok(Self(ProfileImportInner::Filament(input)))
    }

    pub fn kind(&self) -> ProfileKind {
        match self.0 {
            ProfileImportInner::Printer(_) => ProfileKind::Printer,
            ProfileImportInner::Process(_) => ProfileKind::Process,
            ProfileImportInner::Filament(_) => ProfileKind::Filament,
        }
    }
}

fn validate_provenance(provenance: &ImportProvenance) -> Result<(), ImportShapeError> {
    if provenance.name.is_empty() {
        return Err(ImportShapeError::EmptyName);
    }
    if provenance.source_path.is_empty() {
        return Err(ImportShapeError::EmptySourcePath);
    }
    let resolved = String::from_utf16(provenance.resolved_flat_config.as_utf16())
        .map_err(|_| ImportShapeError::InvalidResolvedJson)?;
    RawValue::from_string(resolved).map_err(|_| ImportShapeError::InvalidResolvedJson)?;
    Ok(())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ImportShapeError {
    EmptyName,
    EmptySourcePath,
    InvalidResolvedJson,
    NonIntegralNumber,
}

const TABLES: [&str; 3] = ["printer_profiles", "process_profiles", "filament_profiles"];
const NOW: &str = "strftime('%Y-%m-%dT%H:%M:%fZ','now')";

/// One `slicer_instances` row as profile sync reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SlicerInstanceRoot {
    pub enabled: bool,
    pub dialect: String,
    pub watch_path: String,
}

/// The runtime installation and its slicer instances, by name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyncScope {
    pub tenant: String,
    pub instances: Vec<SlicerInstanceRoot>,
}

/// A root rescanned in full: synced rows under one of `dirs` whose source
/// path is not in `keep` are deleted.
#[derive(Clone, Debug, Default)]
pub struct RootRescan {
    pub dirs: Vec<String>,
    pub keep: Vec<String>,
}

/// Changes one watcher pass found, applied in one transaction: upserts
/// first, so a renamed file keeps its row, then removals, then rescans.
#[derive(Clone, Debug, Default)]
pub struct SyncChanges {
    pub upserts: Vec<ProfileImport>,
    pub removed: Vec<String>,
    pub rescans: Vec<RootRescan>,
}

/// One `/profile-library` entry, in Node's JSON shape.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LibraryProfile {
    pub id: i64,
    pub kind: ProfileKind,
    pub name: String,
    pub slicer_format: Option<String>,
    pub material_type: Option<String>,
    pub synced_from_slicer_version: Option<String>,
    pub last_synced_at: Option<String>,
    pub imported_at: String,
}

#[derive(Clone)]
pub struct ProfilesClient {
    shared: Arc<Shared>,
    readers: SettingsClient,
    policy: AuthPolicy,
}

impl WriterOwner {
    pub fn profiles(&self, policy: AuthPolicy) -> anyhow::Result<ProfilesClient> {
        crate::auth::validate_policy(policy)?;
        Ok(ProfilesClient {
            shared: self.client.shared.clone(),
            readers: self.client(),
            policy,
        })
    }
}

impl ProfilesClient {
    /// The runtime installation and its slicer instances.
    pub fn sync_scope(&self, c: &AtomicBool, w: Duration) -> Result<SyncScope, WriterFailure> {
        let policy = self.policy;
        self.readers.read("profiles.sync_scope", c, w, |tx| {
            let tenant = runtime_installation(tx, policy)?.id().to_owned();
            let mut statement = tx.prepare(
                "SELECT enabled, dialect, watch_path FROM slicer_instances WHERE tenant_id=?1 ORDER BY name",
            )?;
            let instances = statement
                .query_map([&tenant], |row| {
                    Ok(SlicerInstanceRoot {
                        enabled: row.get::<_, i64>(0)? != 0,
                        dialect: row.get(1)?,
                        watch_path: row.get(2)?,
                    })
                })?
                .collect::<rusqlite::Result<_>>()?;
            Ok(SyncScope { tenant, instances })
        })?
    }

    /// Stores one pass for the runtime installation. Returns, per upsert,
    /// whether it was stored; `false` means a non-synced row holds the name.
    pub fn apply_sync(
        &self,
        changes: SyncChanges,
        c: &AtomicBool,
        w: Duration,
    ) -> Result<Vec<bool>, WriterFailure> {
        let policy = self.policy;
        self.shared
            .write("profiles.apply_sync", c, w, move |tx, _| {
                let tenant = runtime_installation(tx, policy)?.id().to_owned();
                let stored = changes
                    .upserts
                    .iter()
                    .map(|profile| upsert(tx, &tenant, profile))
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                for table in TABLES {
                    for path in &changes.removed {
                        let sql =
                            format!("DELETE FROM {table} WHERE tenant_id=?1 AND source_path=?2");
                        tx.execute(&sql, params![tenant, path])?;
                    }
                    for rescan in &changes.rescans {
                        prune(tx, table, &tenant, rescan)?;
                    }
                }
                Ok::<_, WriterFailure>(stored)
            })?
    }

    /// Every slicer profile of the caller's installation, by name.
    pub fn library(
        &self,
        credential: Credential,
        c: &AtomicBool,
        w: Duration,
    ) -> Result<Vec<LibraryProfile>, WriterFailure> {
        let policy = self.policy;
        self.readers.read("profiles.library", c, w, |tx| {
            let tenant = authorize(tx, &credential, policy)?.id().to_owned();
            let mut out = Vec::new();
            for (table, kind, format, material) in [
                (TABLES[0], ProfileKind::Printer, "slicer_format", "NULL"),
                (TABLES[1], ProfileKind::Process, "slicer_format", "NULL"),
                (TABLES[2], ProfileKind::Filament, "NULL", "material_type"),
            ] {
                let sql = format!(
                    "SELECT id, name, {format}, {material}, synced_from_slicer_version, last_synced_at, imported_at FROM {table} WHERE tenant_id=?1"
                );
                let mut statement = tx.prepare(&sql)?;
                let rows = statement.query_map([&tenant], |row| {
                    Ok(LibraryProfile {
                        id: row.get(0)?,
                        kind,
                        name: row.get(1)?,
                        slicer_format: row.get(2)?,
                        material_type: row.get(3)?,
                        synced_from_slicer_version: row.get(4)?,
                        last_synced_at: row.get(5)?,
                        imported_at: row.get(6)?,
                    })
                })?;
                out.extend(rows.collect::<rusqlite::Result<Vec<_>>>()?);
            }
            out.sort_by(|a, b| {
                (a.name.to_lowercase(), &a.name).cmp(&(b.name.to_lowercase(), &b.name))
            });
            Ok(out)
        })?
    }

    /// The installation `credential` proves, for scoping a live stream.
    pub fn installation(
        &self,
        credential: Credential,
        c: &AtomicBool,
        w: Duration,
    ) -> Result<String, WriterFailure> {
        let policy = self.policy;
        self.readers.read("profiles.installation", c, w, |tx| {
            Ok::<_, WriterFailure>(authorize(tx, &credential, policy)?.id().to_owned())
        })?
    }
}

fn text(value: &JsText) -> String {
    value.to_string_lossy()
}

/// Node's upsert by `(tenant_id, name)`, skipping rows without a source path.
fn upsert(tx: &Transaction<'_>, tenant: &str, profile: &ProfileImport) -> rusqlite::Result<bool> {
    use rusqlite::types::Value as V;
    let o = |v: Option<&JsText>| V::from(v.map(text));
    let i = |v: Option<JsInteger>| V::from(v.map(|v| v.value() as i64));
    let (table, columns, provenance, mut values) = match &profile.0 {
        ProfileImportInner::Printer(p) => {
            let columns =
                "slicer_format,slicer_version_at_import,nozzle_diameter_mm,extruder_count,raw_json";
            let format = V::from(slicer_name(p.slicer_format).to_owned());
            let count = V::from(p.extruder_count.map_or(1, |v| v.value() as i64));
            let version = o(p.provenance.slicer_version.as_ref());
            let values = vec![
                format,
                version,
                o(p.nozzle_diameter_mm.as_ref()),
                count,
                o(p.raw_json.as_ref()),
            ];
            (TABLES[0], columns, &p.provenance, values)
        }
        ProfileImportInner::Process(p) => {
            let format = V::from(slicer_name(p.slicer_format).to_owned());
            let values = vec![format, o(p.compatible_printers.as_ref())];
            (
                TABLES[1],
                "slicer_format,compatible_printers",
                &p.provenance,
                values,
            )
        }
        ProfileImportInner::Filament(f) => {
            let columns = "material_type,material_tier,nozzle_temp_c,bed_temp_c,fan_pct,extrusion_multiplier,pressure_advance,retraction,raw_json,raw_ini";
            let (json, ini) = match &f.raw {
                RawFilamentSource::Json(raw) => (Some(raw), None),
                RawFilamentSource::Ini(raw) => (None, Some(raw)),
            };
            let mut values = vec![V::from(text(&f.material_type)), V::from(1_i64)];
            values.extend([i(f.nozzle_temp_c), i(f.bed_temp_c), i(f.fan_pct)]);
            values.extend(
                [
                    f.extrusion_multiplier.as_ref(),
                    f.pressure_advance.as_ref(),
                    f.retraction.as_ref(),
                    json,
                    ini,
                ]
                .map(o),
            );
            (TABLES[2], columns, &f.provenance, values)
        }
    };
    let names: Vec<&str> = columns
        .split(',')
        .chain([
            "resolved_flat_config",
            "source_path",
            "synced_from_slicer_version",
        ])
        .collect();
    values.extend([
        V::from(text(&provenance.resolved_flat_config)),
        V::from(text(&provenance.source_path)),
        o(provenance.slicer_version.as_ref()),
    ]);
    let placeholders: Vec<String> = (0..names.len()).map(|i| format!("?{}", i + 3)).collect();
    let updates: Vec<String> = names.iter().map(|n| format!("{n}=excluded.{n}")).collect();
    let sql = format!(
        "INSERT INTO {table} (tenant_id, name, {cols}, imported_at, last_synced_at) VALUES (?1, ?2, {vals}, {NOW}, {NOW}) \
         ON CONFLICT(tenant_id, name) DO UPDATE SET {sets}, last_synced_at=excluded.last_synced_at \
         WHERE {table}.source_path IS NOT NULL",
        cols = names.join(", "),
        vals = placeholders.join(", "),
        sets = updates.join(", "),
    );
    let head = [V::from(tenant.to_owned()), V::from(text(&provenance.name))];
    let bound = head.into_iter().chain(values);
    Ok(tx.execute(&sql, rusqlite::params_from_iter(bound))? == 1)
}

fn slicer_name(kind: SlicerKind) -> &'static str {
    match kind {
        SlicerKind::Orca => "orca",
        SlicerKind::Prusa => "prusa",
        SlicerKind::Bambu => "bambu",
    }
}

fn prune(
    tx: &Transaction<'_>,
    table: &str,
    tenant: &str,
    rescan: &RootRescan,
) -> rusqlite::Result<()> {
    let sql = format!(
        "SELECT id, source_path FROM {table} WHERE tenant_id=?1 AND source_path IS NOT NULL"
    );
    let rows: Vec<(i64, String)> = tx
        .prepare(&sql)?
        .query_map([tenant], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (id, path) in rows {
        let under = rescan
            .dirs
            .iter()
            .any(|dir| Path::new(&path).starts_with(dir));
        if under && !rescan.keep.contains(&path) {
            tx.execute(&format!("DELETE FROM {table} WHERE id=?1"), [id])?;
        }
    }
    Ok(())
}
