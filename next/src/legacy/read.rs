use super::*;
use crate::{
    farm::{Action, Driver, Printer},
    files::{catalog, path_ok},
};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use sha2::{Digest, Sha256};

pub(super) fn exists(db: &Connection, name: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?)",
        [name],
        |r| r.get(0),
    )?)
}
fn column(db: &Connection, table: &str, field: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info(?) WHERE name=?)",
        [table, field],
        |r| r.get(0),
    )?)
}
// Only constant schema names from this reader may enter a projection.
fn optional(db: &Connection, table: &str, field: &'static str) -> Result<&'static str> {
    Ok(if column(db, table, field)? {
        field
    } else {
        "NULL"
    })
}
fn when(s: &str) -> i64 {
    chrono::DateTime::parse_from_rfc3339(s)
        .map(|x| x.timestamp_millis())
        .unwrap_or_default()
}
fn setting(db: &Connection, k: &str) -> Result<Option<String>> {
    Ok(db
        .query_row(
            "SELECT value FROM app_settings WHERE tenant_id='default' AND key=?",
            [k],
            |r| r.get(0),
        )
        .optional()?)
}
pub(super) fn workshop(mut input: Blobs) -> Result<Transfer> {
    // SQLite can create its own WAL index here without ever opening the original.
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("print-partner.db");
    let mut digest = Sha256::new();
    for (name, bytes) in &input {
        digest.update((name.len() as u64).to_le_bytes());
        digest.update(name);
        digest.update((bytes.len() as u64).to_le_bytes());
        digest.update(bytes);
    }
    std::fs::write(
        &path,
        input
            .remove("print-partner.db")
            .ok_or_else(|| Error::Invalid("Backup has no print-partner.db.".into()))?,
    )?;
    if let Some(wal) = input.remove("print-partner.db-wal") {
        std::fs::write(tmp.path().join("print-partner.db-wal"), wal)?
    }
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    db.execute_batch("PRAGMA query_only=ON;PRAGMA trusted_schema=OFF;PRAGMA temp_store=MEMORY;")?;
    require(
        db.query_row("PRAGMA integrity_check(1)", [], |r| r.get::<_, String>(0))? == "ok",
        "The copied database failed its integrity check.",
    )?;
    let mut t = Transfer::default();
    t.report.digest = hex::encode(digest.finalize());
    require(
        exists(&db, "app_settings")?,
        "Not a Print Partner database.",
    )?;
    t.report.schema = setting(&db, "schema_version")?
        .and_then(|s| s.parse().ok())
        .unwrap_or_default();
    require(
        (31..=58).contains(&t.report.schema),
        "Only Print Partner schemas 31 through 58 are supported.",
    )?;
    for name in ["projects", "build_profiles", "parts", "print_progress"] {
        require(
            exists(&db, name)?,
            "A required Print Partner table is missing.",
        )?;
        let sql = format!("SELECT EXISTS(SELECT 1 FROM {name} WHERE tenant_id!='default')");
        require(
            !db.query_row(&sql, [], |r| r.get::<_, bool>(0))?,
            "Use a single-owner workshop copy.",
        )?;
    }
    t.colours = serde_json::from_str(include_str!("colours.json"))?;
    if let Some(bytes) = input.remove("custom_filaments.json") {
        #[derive(Deserialize)]
        struct Swatch {
            id: String,
            hex: String,
        }
        #[derive(Deserialize)]
        struct Catalogue {
            filaments: Vec<Swatch>,
        }
        match serde_json::from_slice::<Catalogue>(&bytes) {
            Ok(c)=>for swatch in c.filaments{t.colours.insert(swatch.id,swatch.hex.trim().to_owned());},
            Err(_)=>t.report.warnings.push("Could not read the previous custom filament palette. Check the material assignments.".into())
        }
    }
    let sources = t.sources(&db, &mut input)?;
    t.printers(&db)?;
    t.builds(&db, &sources)?;
    t.history(&db)?;
    t.report.builds = t.state.builds.len();
    t.report.files = t.blobs.len();
    t.report.sources = t.state.sources.len();
    t.report.printers = t.state.farm.printers.len();
    require(
        !t.events.is_empty(),
        "The earlier workshop contains no importable records.",
    )?;
    let refs = t
        .state
        .sources
        .values()
        .flat_map(|s| &s.versions)
        .map(|v| v.files.len())
        .sum::<usize>();
    if refs != t.blobs.len() {
        t.report.warnings.push(format!(
            "{refs} source files share {} distinct contents.",
            t.blobs.len()
        ))
    }
    if input
        .keys()
        .any(|k| k.starts_with("repos/") && !k.ends_with(".printpartner-source-snapshot.json"))
    {
        t.report
            .warnings
            .push("Unreferenced repository files were left in the original copy.".into())
    }
    t.report.warnings.push("Passwords, service connections, queued sends, device keys and automation stay behind. Check printer dimensions and material assignments before use.".into());
    t.report.warnings.push("Named presets, catalog rules, unmatched prints, spool and slot links, slicer settings, exports and notes without a build stay in the original. Keep the original for these records.".into());
    let mut unique = BTreeSet::new();
    t.report.warnings.retain(|s| unique.insert(s.clone()));
    Ok(t)
}

#[derive(Deserialize)]
struct Snapshot {
    version: u32,
    files: Vec<SnapshotFile>,
    #[serde(rename = "manifestDigest")]
    digest: String,
    #[serde(rename = "upstreamRevisionKey")]
    reference: String,
}
#[derive(Deserialize)]
struct SnapshotFile {
    #[serde(alias = "relativePath", alias = "relative_path")]
    path: String,
    #[serde(alias = "sha256", alias = "contentHash")]
    hash: String,
    #[serde(alias = "sizeBytes", alias = "size")]
    bytes: u64,
}
type Versions = std::collections::BTreeMap<i64, Layer>;
impl Transfer {
    fn sources(&mut self, db: &Connection, input: &mut Blobs) -> Result<Versions> {
        let mut versions = Versions::new();
        let columns = [
            "current_source_revision_id",
            "local_path",
            "url",
            "branch",
            "tag",
            "metadata_json",
        ]
        .into_iter()
        .map(|f| optional(db, "projects", f))
        .collect::<Result<Vec<_>>>()?
        .join(",");
        let mut sources = db.prepare(&format!(
            "SELECT id,name,{columns} FROM projects ORDER BY id"
        ))?;
        let mut projects = sources.query([])?;
        while let Some(row) = projects.next()? {
            let (pid, name, head) = (
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<i64>>(2)?,
            );
            require(pid > 0, "Invalid source identity.")?;
            let local = row
                .get::<_, Option<String>>(3)?
                .unwrap_or_default()
                .replace('\\', "/");
            let url = row.get::<_, Option<String>>(4)?.unwrap_or_default();
            let repository = if url.starts_with("https://github.com/") {
                crate::sources::repository(&url)
                    .unwrap_or_default()
                    .to_owned()
            } else {
                String::new()
            };
            let pin = if repository.is_empty() {
                String::new()
            } else {
                row.get::<_, Option<String>>(6)?
                    .filter(|s| !s.is_empty())
                    .or(row.get::<_, Option<String>>(5)?)
                    .filter(|v| crate::sources::validate_ref(v).is_ok())
                    .unwrap_or_else(|| "HEAD".into())
            };
            let category = row
                .get::<_, Option<String>>(7)?
                .and_then(|v| serde_json::from_str::<serde_json::Value>(&v).ok())
                .and_then(|v| v["category"].as_str().map(str::to_owned))
                .filter(|s| text(s, 96, "category").is_ok())
                .unwrap_or_else(|| "Imported".into());
            let mut rows = vec![];
            if exists(db, "source_revisions")? {
                let mut q=db.prepare("SELECT id,snapshot_locator,upstream_revision_key,manifest_digest,synced_at FROM source_revisions WHERE project_id=? ORDER BY id")?;
                let mut revs = q.query([pid])?;
                while let Some(r) = revs.next()? {
                    let revision = r.get::<_, i64>(0)?;
                    require(revision > 0, "Invalid source revision identity.")?;
                    rows.push((
                        revision,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        when(&r.get::<_, String>(4)?),
                    ));
                }
            }
            if let Some(want) = head {
                require(
                    rows.iter().any(|r| r.0 == want),
                    "A source points to a missing revision.",
                )?;
                rows.sort_by_key(|r| r.0 == want)
            }
            if rows.is_empty() {
                rows.push((
                    -pid,
                    match local.split_once("/repos/") {
                        Some((base, sub)) if !base.split('/').any(|s| matches!(s, ".." | ".")) => {
                            path_ok(sub)?;
                            sub.to_owned()
                        }
                        _ => pid.to_string(),
                    },
                    "Imported snapshot".into(),
                    String::new(),
                    0,
                ))
            }
            let source = format!("source-{pid}");
            for (i, (rid, locator, reference, manifest, at)) in rows.into_iter().enumerate() {
                path_ok(&locator)?;
                require(
                    rid < 0 || locator.split('/').next() == Some(&pid.to_string()),
                    "A source snapshot points outside its repository.",
                )?;
                let prefix = format!("repos/{locator}/");
                let mut promised = BTreeSet::new();
                let index = input.remove(&format!("{prefix}.printpartner-source-snapshot.json"));
                let indexed = index.is_some();
                if rid > 0 && !indexed {
                    self.report.warnings.push(format!("Source {pid}, revision {rid} has no snapshot index. Check its files before production."));
                }
                if let Some(data) = index {
                    let snapshot: Snapshot = serde_json::from_slice(&data)?;
                    require(
                        snapshot.version == 1
                            && snapshot.digest == manifest
                            && snapshot.reference == reference,
                        "Snapshot identity mismatch.",
                    )?;
                    for f in snapshot.files {
                        path_ok(&f.path)?;
                        require(promised.insert(f.path.clone()), "Repeated snapshot entry.")?;
                        let bytes = input.get(&format!("{prefix}{}", f.path)).ok_or_else(|| {
                            Error::Invalid(format!(
                                "Source {pid} revision {rid} is missing a promised file."
                            ))
                        })?;
                        ensure(
                            f.bytes == bytes.len() as u64
                                && f.hash.trim_start_matches("sha256:") == hash(bytes),
                            "Snapshot file checksum or size mismatch.",
                        )?;
                    }
                }
                let names: Vec<_> = input
                    .range(prefix.clone()..)
                    .map(|(k, _)| k)
                    .take_while(|k| k.starts_with(&prefix))
                    .cloned()
                    .collect();
                let mut raw = Blobs::new();
                for path in names {
                    let relative = &path[prefix.len()..];
                    if indexed && !promised.contains(relative)
                        || relative.split('/').any(|s| s == ".git" || s == ".env")
                    {
                        continue;
                    }
                    let bytes = input.remove(&path).ok_or(Error::Interrupted)?;
                    raw.insert(relative.to_owned(), bytes);
                }
                if raw.is_empty() && rid < 0 {
                    self.report.warnings.push(format!("Source {pid} has no local files. Unused sources without files stay in the original."));
                    continue;
                }
                let (files, assets) = catalog(raw)?;
                self.blobs.extend(assets);
                require(
                    !files.is_empty(),
                    format!(
                        "Source {pid} revision {rid} has no files. Recover the missing repository before importing."
                    ),
                )?;
                let version = if i == 0 {
                    source.clone()
                } else {
                    format!("source-rev-{rid}")
                };
                self.push(
                    version.clone(),
                    at,
                    Command::Publish {
                        source: (i > 0).then_some(source.clone()),
                        name: name.clone(),
                        category: category.clone(),
                        repository: repository.clone(),
                        pin: pin.clone(),
                        reference: format!("{rid} · {reference}"),
                        files,
                    },
                )?;
                let layer = Layer {
                    source: source.clone(),
                    version,
                    role: "base".into(),
                    exclude: vec![],
                };
                versions.insert(rid, layer.clone());
                versions.insert(-pid, layer);
            }
        }
        Ok(versions)
    }
    fn printers(&mut self, db: &Connection) -> Result<()> {
        let Some(data) = setting(db, "printer.fleet")? else {
            return Ok(());
        };
        if data.trim().is_empty() {
            return Ok(());
        }
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Number {
            N(f64),
            Text(String),
            Flag(bool),
        }
        fn num(v: Option<Number>, default: u32) -> u32 {
            match v {
                Some(Number::N(n)) => n as u32,
                Some(Number::Text(s)) => {
                    s.trim().parse::<f64>().map(|n| n as u32).unwrap_or(default)
                }
                _ => default,
            }
        }
        #[derive(Deserialize)]
        struct Row {
            id: Number,
            name: Option<String>,
            model: Option<String>,
            bed_width_mm: Option<Number>,
            bed_depth_mm: Option<Number>,
            bed_height_mm: Option<Number>,
        }
        for row in serde_json::from_str::<Vec<Row>>(&data)? {
            let k = match row.id {
                Number::N(n) => n.to_string(),
                Number::Text(s) => s,
                Number::Flag(b) => b.to_string(),
            };
            let id = printer_id(&k);
            require(
                !self.state.farm.printers.contains_key(&id),
                "Two previous printers share an ID. Resolve the duplicate before import.",
            )?;
            let name = row
                .name
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "Printer".into());
            let printer = Printer {
                model: row
                    .model
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| name.clone()),
                name,
                width: num(row.bed_width_mm, 250),
                depth: num(row.bed_depth_mm, 210),
                height: num(row.bed_height_mm, 200),
                nozzle: 0.4,
                driver: Driver::Manual,
                slots: Map::new(),
                maintenance: false,
                notes: "Imported profile. Verify bed and nozzle.".into(),
                offline: true,
            };
            self.push(
                id,
                0,
                Command::Farm {
                    action: Action::Printer { id: None, printer },
                },
            )?;
        }
        Ok(())
    }
}

pub(super) fn printer_id(keyname: &str) -> Id {
    if keyname.len() <= 56 && key(keyname).is_ok() {
        format!("printer-{keyname}")
    } else {
        format!("device-{}", &hash(keyname.as_bytes())[..40])
    }
}
enum Selection {
    Accepted(i64, Option<i64>),
    Draft(i64),
    Flat,
}
impl Transfer {
    fn builds(&mut self, db: &Connection, versions: &Versions) -> Result<()> {
        let accepted = column(db, "build_profiles", "accepted_plan_revision_id")?;
        let sql = if accepted {
            "SELECT id,name,order_number,special_request,archived_at,accepted_plan_revision_id FROM build_profiles ORDER BY id"
        } else {
            "SELECT id,name,order_number,special_request,archived_at,NULL FROM build_profiles ORDER BY id"
        };
        let mut q = db.prepare(sql)?;
        let mut rows = q.query([])?;
        while let Some(r) = rows.next()? {
            let pid = r.get::<_, i64>(0)?;
            let head = r.get::<_, Option<i64>>(5)?;
            let archived = r.get::<_, Option<String>>(4)?.is_some();
            let header = Plan {
                name: r.get(1)?,
                order: Order {
                    number: r.get::<_, Option<String>>(2)?.unwrap_or_default(),
                    request: r.get::<_, Option<String>>(3)?.unwrap_or_default(),
                    ..Order::default()
                },
                ..Plan::default()
            };
            let mut prior = PlanHistory {
                revisions: vec![],
                draft: None,
                marks: Map::new(),
                layouts: vec![],
                archived,
            };
            if header.order != Order::default() && !self.state.settings.orders {
                let mut settings = self.state.settings.clone();
                settings.orders = true;
                self.push("import-orders".into(), 0, Command::Settings { settings })?;
                self.report.warnings.push(
                    "Orders will be visible so you can review imported order details.".into(),
                );
            }
            if exists(db, "plan_revisions")? {
                let mut q=db.prepare("SELECT id,input_set_id,accepted_at FROM plan_revisions WHERE profile_id=? ORDER BY revision_number")?;
                let mut revs = q.query([pid])?;
                while let Some(row) = revs.next()? {
                    let id = row.get::<_, i64>(0)?;
                    let (mut revision, marks) = self.plan(
                        db,
                        versions,
                        pid,
                        Selection::Accepted(id, row.get(1)?),
                        &header,
                        Some(id) == head,
                    )?;
                    revision.at = when(&row.get::<_, String>(2)?);
                    prior.revisions.push(revision);
                    if Some(id) == head {
                        prior.marks = marks
                    }
                }
                require(
                    head.is_none_or(|h| {
                        prior
                            .revisions
                            .last()
                            .is_some_and(|r| r.id == h.to_string())
                    }),
                    "The accepted revision is not the last saved revision.",
                )?;
                prior.layouts = super::layout::layouts(db, pid, &self.state, &prior.revisions)?;
            } else {
                require(head.is_none(), "The accepted plan history is missing.")?;
            }
            if exists(db, "plan_drafts")? {
                let mut q =
                    db.prepare("SELECT id FROM plan_drafts WHERE profile_id=? AND state='open'")?;
                let mut drafts = q.query([pid])?;
                if let Some(row) = drafts.next()? {
                    prior.draft = Some(
                        self.plan(
                            db,
                            versions,
                            pid,
                            Selection::Draft(row.get(0)?),
                            &header,
                            false,
                        )?
                        .0
                        .plan,
                    );
                    ensure(
                        drafts.next()?.is_none(),
                        "Multiple open drafts need review before import.",
                    )?;
                }
            }
            if head.is_none() {
                let (mut rev, marks) =
                    self.plan(db, versions, pid, Selection::Flat, &header, true)?;
                if !prior.revisions.is_empty() {
                    rev.id = format!("projection-{pid}");
                    self.report.warnings.push(format!("Build {pid} has no current revision. Saved earlier plans separately and kept its current parts."));
                }
                if rev.plan.parts.is_empty() && prior.revisions.is_empty() {
                    if prior.draft.is_none() {
                        prior.draft = Some(rev.plan)
                    }
                } else {
                    prior.revisions.push(rev);
                    prior.marks = marks
                }
            }
            self.report.revisions += prior.revisions.len();
            self.report.drafts += usize::from(prior.draft.is_some());
            self.report.plates += prior.layouts.last().map_or(0, |l| l.plates.len());
            self.report.copies += prior.revisions.last().map_or(0, |r| r.ids.len());
            self.report.verified += prior.marks.values().filter(|m| m.verified()).count();
            self.report.fitted += prior.marks.values().filter(|m| **m == Mark::Fitted).count();
            let started = prior.revisions.first().map_or(0, |r| r.at);
            self.push(
                pid.to_string(),
                started,
                Command::BringBuild {
                    record: Box::new(prior),
                },
            )?;
        }
        Ok(())
    }
    fn plan(
        &mut self,
        db: &Connection,
        versions: &Versions,
        pid: i64,
        selection: Selection,
        header: &Plan,
        progress: bool,
    ) -> Result<(Revision, Map<Mark>)> {
        let mut plan = header.clone();
        let (id, sql) = match selection {
            Selection::Accepted(id, _) => (
                id,
                "SELECT id,projection_part_id,part_key,relative_path,filename,source_layer,coalesce(role_override,role_inferred),filament_custom_hex,quantity_effective,included FROM plan_revision_parts WHERE revision_id=? ORDER BY id",
            ),
            Selection::Draft(id) => (
                id,
                "SELECT id,NULL,part_key,relative_path,filename,source_layer,coalesce(role_override,role_inferred),filament_custom_hex,quantity_effective,included FROM plan_draft_parts WHERE draft_id=? AND included=1 ORDER BY id",
            ),
            Selection::Flat => (
                pid,
                "SELECT id,id,match_key,relative_path,filename,source_layer,role,filament_custom_hex,quantity_effective,included FROM parts WHERE profile_id=? AND included=1 ORDER BY id",
            ),
        };
        let table = match selection {
            Selection::Accepted(..) => "plan_revision_parts",
            Selection::Flat => "parts",
            Selection::Draft(..) => "plan_draft_parts",
        };
        let extras = [
            "artifact_digest",
            "filament_color_id",
            "notes",
            "spoolman_spool_id",
        ]
        .into_iter()
        .map(|f| optional(db, table, f))
        .collect::<Result<Vec<_>>>()?
        .join(",");
        let sql = sql.replacen(" FROM ", &format!(",{extras} FROM "), 1);
        let mut live=db.prepare(&format!("SELECT filament_custom_hex,filament_color_id,{},{} FROM parts WHERE id=? AND profile_id=?",optional(db,"parts","notes")?,optional(db,"parts","spoolman_spool_id")?))?;
        let mut layers = vec![];
        let (param, query) = match selection {
            Selection::Accepted(_, Some(set)) => (
                set,
                "SELECT source_revision_id,coalesce(source_layer,''),source_id FROM plan_revision_inputs WHERE input_set_id=? ORDER BY layer_order",
            ),
            Selection::Draft(d) => (
                d,
                "SELECT source_revision_id,coalesce(source_layer,''),source_id FROM plan_draft_inputs WHERE draft_id=? ORDER BY layer_order",
            ),
            _ => (
                pid,
                "SELECT NULL,layer_type || ':' || projects.name,project_id FROM profile_layers JOIN projects ON projects.id=profile_layers.project_id WHERE profile_id=? ORDER BY layer_order",
            ),
        };
        let mut input = db.prepare(query)?;
        let mut inputs = input.query([param])?;
        while let Some(r) = inputs.next()? {
            let revision = r.get::<_, Option<i64>>(0)?;
            let source = r.get::<_, i64>(2)?;
            require(
                source > 0 && revision.is_none_or(|id| id > 0),
                "Invalid plan source identity.",
            )?;
            let mut l = versions
                .get(&revision.unwrap_or(-source))
                .cloned()
                .ok_or_else(|| Error::Invalid("Unresolved source layer.".into()))?;
            require(
                l.source == format!("source-{source}"),
                "A plan revision belongs to a different source.",
            )?;
            let needs_hash = revision.is_none()
                && !matches!(selection, Selection::Flat)
                && versions
                    .iter()
                    .any(|(&id, v)| id > 0 && v.source == l.source);
            if !layers.is_empty() {
                l.role = "layer".into()
            }
            layers.push((l, r.get::<_, String>(1)?, needs_hash));
        }
        let mut ids = vec![];
        let mut marks = Map::new();
        let mut projections = BTreeSet::new();
        let mut query = db.prepare(&sql)?;
        let mut parts = query.query([id])?;
        let tokens = matches!(selection, Selection::Accepted(..))
            && exists(db, "plan_revision_required_units")?;
        let promised = if tokens && exists(db, "plan_revision_required_unit_sets")? {
            db.query_row("SELECT expected_unit_count FROM plan_revision_required_unit_sets WHERE revision_id=?",[id],|r|r.get::<_,u32>(0)).optional()?
        } else {
            None
        };
        let mut mapped = std::collections::BTreeMap::new();
        let mut identities = BTreeSet::new();
        if tokens {
            let mut q=db.prepare("SELECT revision_part_id,unit_index,required_unit_token FROM plan_revision_required_units WHERE revision_id=?")?;
            let mut units = q.query([id])?;
            while let Some(u) = units.next()? {
                let k = (u.get::<_, i64>(0)?, u.get::<_, u32>(1)?);
                let token = u.get::<_, String>(2)?;
                ensure(
                    token.len() == 36
                        && token.starts_with("ppu_")
                        && token[4..]
                            .bytes()
                            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
                        && identities.insert(token.clone()),
                    "Invalid or repeated saved copy token.",
                )?;
                ensure(mapped.insert(k, token).is_none(), "Duplicate copy mapping.")?;
            }
        }
        require(
            promised.is_none_or(|n| n as usize == mapped.len()),
            "The promised copy count disagrees with the saved map.",
        )?;
        let require_token = promised.is_some() || !mapped.is_empty();
        let assembled = column(db, "print_progress", "assembled")?;
        let mut read_progress = db.prepare(if assembled {
            "SELECT unit_index,completed,assembled FROM print_progress WHERE part_id=?"
        } else {
            "SELECT unit_index,completed,0 FROM print_progress WHERE part_id=?"
        })?;
        while let Some(p) = parts.next()? {
            let pk = p.get::<_, i64>(0)?;
            let path = p.get::<_, String>(3)?.replace('\\', "/");
            let filename = p.get::<_, String>(4)?;
            let layer = p.get::<_, String>(5)?;
            let amount = p.get::<_, u32>(8)?;
            require(
                amount > 0 && amount <= 10000 && ids.len() + amount as usize <= 50000,
                "Invalid part quantity in previous workshop.",
            )?;
            if matches!(selection, Selection::Accepted(..)) && !p.get::<_, bool>(9)? {
                if require_token {
                    for n in 0..amount {
                        ensure(
                            mapped.remove(&(pk, n)).is_some(),
                            "Missing excluded copy token.",
                        )?;
                    }
                }
                continue;
            }
            let artifact = p.get::<_, Option<String>>(10)?;
            let mut candidates = vec![];
            let mut selected = vec![];
            for (l, label, needs_hash) in &layers {
                let src = self.state.version(&l.source, &l.version)?;
                for a in &src.files {
                    if a.dimensions.is_some()
                        && (a.path == path
                            || (path.is_empty() && a.path == filename)
                            || a.path == format!("{path}/{filename}"))
                    {
                        candidates.push((l, a, *needs_hash));
                        if label == &layer {
                            selected.push((l, a, *needs_hash))
                        }
                    }
                }
            }
            let options = if selected.is_empty() {
                candidates
            } else {
                selected
            };
            require(
                options.len() == 1,
                format!(
                    "Build {pid}, part {pk} has missing or ambiguous geometry. Check its source revision."
                ),
            )?;
            let (l, a, needs_hash) = options[0];
            if let Some(digest) = artifact {
                ensure(
                    digest.trim_start_matches("sha256:") == a.hash,
                    "A part differs from its saved geometry. Restore the correct source revision.",
                )?;
            } else if needs_hash {
                return Err(Error::Invalid(format!(
                    "Build {pid}, part {pk} has no pinned source or geometry hash. Recover its original files before import."
                )));
            } else if self.state.sources[&l.source].versions.len() > 1
                && matches!(selection, Selection::Flat)
            {
                self.report.warnings.push(format!("Build {pid} has parts without a recorded source hash. Check its geometry against the original."));
            }
            let slot = p.get::<_, String>(2)?;
            let key = format!("old-{}", &hash(slot.as_bytes())[..32]);
            let (mut custom, mut catalog_id, mut note, mut spool) = (
                p.get::<_, Option<String>>(7)?,
                p.get::<_, Option<String>>(11)?,
                p.get::<_, Option<String>>(12)?,
                p.get::<_, Option<String>>(13)?,
            );
            if progress && let Some(projected) = p.get::<_, Option<i64>>(1)? {
                let mut values = live.query([projected, pid])?;
                let actual = values.next()?.ok_or_else(|| {
                    Error::Invalid("A progress link points outside this build.".into())
                })?;
                custom = actual.get(0)?;
                catalog_id = actual.get(1)?;
                note = actual.get(2)?;
                spool = actual.get(3)?;
            }
            let resolved = custom.filter(|s| !s.trim().is_empty()).or_else(|| {
                catalog_id
                    .as_ref()
                    .and_then(|id| self.colours.get(id))
                    .cloned()
            });
            let paint = format!(
                "#{}",
                resolved
                    .as_deref()
                    .unwrap_or_default()
                    .trim()
                    .trim_start_matches('#')
            );
            if !color(&paint) && (catalog_id.is_some() || resolved.is_some()) {
                self.report.warnings.push(format!("Build {pid}, part {pk} has an unknown filament color. Review the gray placeholder."));
            }
            if let Some(n) = note.filter(|s| !s.is_empty()) {
                plan.brief.push_str(&format!("{filename} · {n}\n"));
            }
            if let Some(number) = spool {
                plan.brief
                    .push_str(&format!("{filename} · Previous spool {number}\n"));
            }
            let name = std::path::Path::new(&a.path)
                .file_stem()
                .and_then(|x| x.to_str())
                .unwrap_or("Model")
                .to_owned();
            plan.parts.push(Part {
                key,
                slot,
                name,
                source: l.source.clone(),
                path: a.path.clone(),
                hash: a.hash.clone(),
                quantity: amount,
                role: p.get::<_, Option<String>>(6)?.unwrap_or_default(),
                color: if color(&paint) {
                    paint
                } else {
                    "#718096".into()
                },
                ..Part::default()
            });
            let mut done = std::collections::BTreeMap::new();
            if progress && let Some(projected) = p.get::<_, Option<i64>>(1)? {
                ensure(projections.insert(projected), "Ambiguous progress mapping.")?;
                let mut rows = read_progress.query([projected])?;
                while let Some(r) = rows.next()? {
                    let index = r.get::<_, u32>(0)?;
                    let good = r.get::<_, bool>(1)?;
                    let fitted = r.get::<_, bool>(2)?;
                    require(!fitted || good, "An assembled copy was not checked off.")?;
                    if good {
                        if index >= amount {
                            self.report.warnings.push(format!("Build {pid}, part {pk} has an older checkoff beyond its current quantity. No extra credit applied."));
                            continue;
                        }
                        ensure(
                            done.insert(index, if fitted { Mark::Fitted } else { Mark::Verified })
                                .is_none(),
                            "Repeated checkoff record.",
                        )?;
                    }
                }
            }
            for i in 0..amount {
                let token = if require_token {
                    mapped
                        .remove(&(pk, i))
                        .ok_or_else(|| Error::Invalid("A saved copy identity is missing.".into()))?
                } else {
                    format!("old-{pid}-{pk}-{i}")
                };
                if let Some(mark) = done.get(&i) {
                    marks.insert(token.clone(), *mark);
                }
                ids.push(token);
            }
        }
        ensure(mapped.is_empty(), "Unassigned historical copy identities.")?;
        if !require_token && !ids.is_empty() && !matches!(selection, Selection::Draft(_)) {
            self.report.warnings.push(format!(
                "Build {pid} revision {id} has no recorded copy tokens. Assigned stable local IDs."
            ));
        }
        plan.layers = layers.into_iter().map(|(l, _, _)| l).collect();
        Ok((
            Revision {
                id: id.to_string(),
                plan,
                at: 0,
                ids,
            },
            marks,
        ))
    }
    fn history(&mut self, db: &Connection) -> Result<()> {
        for (table, sql) in [
            (
                "source_notes",
                "SELECT id,profile_id,created_at,coalesce(title,'') || char(10) || coalesce(body_markdown,'') FROM source_notes WHERE profile_id IS NOT NULL ORDER BY id",
            ),
            (
                "plan_decisions",
                "SELECT id,profile_id,created_at,label || ' · ' || coalesce(summary,'') FROM plan_decisions ORDER BY id",
            ),
            (
                "print_jobs",
                "SELECT rowid,profile_id,at,'Previous print · ' || coalesce(filename,'Unnamed job') FROM print_jobs WHERE profile_id IS NOT NULL ORDER BY rowid",
            ),
            (
                "print_job_parts",
                "SELECT rowid,profile_id,at,'Checkoff · ' || coalesce(match_key,'Copy ' || (unit_index+1),'Unnamed part') || ' · ' || coalesce(result,'unknown') FROM print_job_parts WHERE profile_id IS NOT NULL ORDER BY rowid",
            ),
        ] {
            if !exists(db, table)? {
                continue;
            }
            let mut q = db.prepare(sql)?;
            let mut rows = q.query([])?;
            while let Some(r) = rows.next()? {
                let k = r.get::<_, i64>(1)?.to_string();
                let message = r.get::<_, String>(3)?;
                if message.trim().is_empty() {
                    continue;
                }
                if !self.state.builds.contains_key(&k) {
                    self.report.warnings.push(format!(
                        "History for a removed build ({k}) stays in the original."
                    ));
                    continue;
                }
                let mut remaining = message.as_str();
                let mut part = 0;
                while !remaining.trim().is_empty() {
                    let (chunk, rest) = remaining
                        .split_at(remaining.floor_char_boundary(16000.min(remaining.len())));
                    remaining = rest;
                    if chunk.trim().is_empty() {
                        continue;
                    }
                    part += 1;
                    self.push(
                        format!("{table}-{}-{part}", r.get::<_, i64>(0)?),
                        when(&r.get::<_, String>(2)?),
                        Command::BringNote {
                            build: k.clone(),
                            text: chunk.to_owned(),
                        },
                    )?;
                    self.report.history += 1;
                }
            }
        }
        Ok(())
    }
}
