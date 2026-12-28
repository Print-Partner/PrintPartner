use super::*;
use crate::{
    farm::{Action, Driver, Printer},
    files::{inspect, path_ok},
    production::{Bed, Placement, Plate},
};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use sha2::{Digest, Sha256};

fn exists(db: &Connection, name: &str) -> Result<bool> {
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
    Ok(t)
}

#[derive(Deserialize)]
struct Snapshot {
    #[serde(default)]
    files: Vec<SnapshotFile>,
    #[serde(rename = "manifestDigest")]
    digest: Option<String>,
    #[serde(rename = "upstreamRevisionKey")]
    reference: Option<String>,
}
#[derive(Deserialize)]
struct SnapshotFile {
    #[serde(alias = "relativePath", alias = "relative_path")]
    path: String,
    #[serde(alias = "sha256", alias = "contentHash")]
    hash: Option<String>,
    #[serde(alias = "sizeBytes", alias = "size")]
    bytes: Option<u64>,
}
type Versions = std::collections::BTreeMap<i64, Layer>;
impl Transfer {
    fn sources(&mut self, db: &Connection, input: &mut Blobs) -> Result<Versions> {
        let mut versions = Versions::new();
        let current = column(db, "projects", "current_source_revision_id")?;
        let select = if current {
            "SELECT id,name,current_source_revision_id FROM projects ORDER BY id"
        } else {
            "SELECT id,name,NULL FROM projects ORDER BY id"
        };
        let mut sources = db.prepare(select)?;
        let mut projects = sources.query([])?;
        while let Some(row) = projects.next()? {
            let (pid, name, head) = (
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<i64>>(2)?,
            );
            let mut rows = vec![];
            if exists(db, "source_revisions")? {
                let mut q=db.prepare("SELECT id,snapshot_locator,upstream_revision_key,manifest_digest,synced_at FROM source_revisions WHERE project_id=? ORDER BY id")?;
                let mut revs = q.query([pid])?;
                while let Some(r) = revs.next()? {
                    rows.push((
                        r.get::<_, i64>(0)?,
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
                    pid.to_string(),
                    "Imported snapshot".into(),
                    String::new(),
                    0,
                ))
            }
            let source = format!("source-{pid}");
            for (i, (rid, locator, reference, manifest, at)) in rows.into_iter().enumerate() {
                path_ok(&locator)?;
                require(
                    locator.split('/').next() == Some(&pid.to_string()),
                    "A source snapshot points outside its repository.",
                )?;
                let prefix = format!("repos/{locator}/");
                let mut promised = BTreeSet::new();
                let index = input.remove(&format!("{prefix}.printpartner-source-snapshot.json"));
                if let Some(data) = index {
                    let snapshot: Snapshot = serde_json::from_slice(&data)?;
                    require(
                        snapshot.digest.is_none_or(|h| h == manifest)
                            && snapshot.reference.is_none_or(|s| s == reference),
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
                            f.bytes.is_none_or(|s| s == bytes.len() as u64)
                                && f.hash
                                    .is_none_or(|h| h.trim_start_matches("sha256:") == hash(bytes)),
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
                let mut files = vec![];
                for path in names {
                    let relative = &path[prefix.len()..];
                    if !promised.is_empty() && !promised.contains(relative)
                        || relative.split('/').any(|s| s == ".git" || s == ".env")
                    {
                        continue;
                    }
                    let bytes = input.remove(&path).ok_or(Error::Interrupted)?;
                    let asset = inspect(relative, &bytes)?;
                    self.blobs.entry(asset.hash.clone()).or_insert(bytes);
                    files.push(asset);
                }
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
                        category: "Imported".into(),
                        repository: String::new(),
                        pin: String::new(),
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
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Number {
            N(f64),
            Text(String),
        }
        fn num(v: Option<Number>, default: u32) -> u32 {
            match v {
                Some(Number::N(n)) => n as u32,
                Some(Number::Text(s)) => s.parse().unwrap_or(default),
                None => default,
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
            };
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
                format!("printer-{k}"),
                0,
                Command::Farm {
                    action: Action::Printer { id: None, printer },
                },
            )?;
        }
        Ok(())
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
            if let Some(head) = head {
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
                        id == head,
                    )?;
                    revision.at = when(&row.get::<_, String>(2)?);
                    prior.revisions.push(revision);
                    if id == head {
                        prior.marks = marks
                    }
                }
                require(
                    prior
                        .revisions
                        .last()
                        .is_some_and(|r| r.id == head.to_string()),
                    "The accepted revision is not the last saved revision.",
                )?;
                prior.layouts = layouts(db, pid)?;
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
                let (rev, marks) = self.plan(db, versions, pid, Selection::Flat, &header, true)?;
                if rev.plan.parts.is_empty() {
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
                "SELECT id,projection_part_id,part_key,relative_path,filename,source_layer,coalesce(role_override,role_inferred),filament_custom_hex,quantity_effective FROM plan_revision_parts WHERE revision_id=? AND included=1 ORDER BY id",
            ),
            Selection::Draft(id) => (
                id,
                "SELECT id,NULL,part_key,relative_path,filename,source_layer,coalesce(role_override,role_inferred),filament_custom_hex,quantity_effective FROM plan_draft_parts WHERE draft_id=? AND included=1 ORDER BY id",
            ),
            Selection::Flat => (
                pid,
                "SELECT id,id,match_key,relative_path,filename,source_layer,role,filament_custom_hex,quantity_effective FROM parts WHERE profile_id=? AND included=1 ORDER BY id",
            ),
        };
        let mut layers = vec![];
        let (param, query) = match selection {
            Selection::Accepted(_, Some(set)) => (
                set,
                "SELECT coalesce(source_revision_id,-source_id),coalesce(source_layer,'') FROM plan_revision_inputs WHERE input_set_id=? ORDER BY layer_order",
            ),
            Selection::Draft(d) => (
                d,
                "SELECT coalesce(source_revision_id,-source_id),coalesce(source_layer,'') FROM plan_draft_inputs WHERE draft_id=? ORDER BY layer_order",
            ),
            _ => (
                pid,
                "SELECT -project_id,layer_type FROM profile_layers WHERE profile_id=? AND project_id IS NOT NULL ORDER BY layer_order",
            ),
        };
        let mut input = db.prepare(query)?;
        let mut inputs = input.query([param])?;
        while let Some(r) = inputs.next()? {
            let mut l = versions
                .get(&r.get::<_, i64>(0)?)
                .cloned()
                .ok_or_else(|| Error::Invalid("Unresolved source layer.".into()))?;
            if !layers.is_empty() {
                l.role = "layer".into()
            }
            layers.push((l, r.get::<_, String>(1)?));
        }
        let mut ids = vec![];
        let mut marks = Map::new();
        let mut projections = BTreeSet::new();
        let mut query = db.prepare(sql)?;
        let mut parts = query.query([id])?;
        let tokens = matches!(selection, Selection::Accepted(..))
            && exists(db, "plan_revision_required_units")?;
        let promised = if tokens && exists(db, "plan_revision_required_unit_sets")? {
            db.query_row("SELECT expected_unit_count FROM plan_revision_required_unit_sets WHERE revision_id=?",[id],|r|r.get::<_,u32>(0)).optional()?
        } else {
            None
        };
        let mut mapped = std::collections::BTreeMap::new();
        if tokens {
            let mut q=db.prepare("SELECT revision_part_id,unit_index,required_unit_token FROM plan_revision_required_units WHERE revision_id=?")?;
            let mut units = q.query([id])?;
            while let Some(u) = units.next()? {
                let k = (u.get::<_, i64>(0)?, u.get::<_, u32>(1)?);
                ensure(
                    mapped.insert(k, u.get::<_, String>(2)?).is_none(),
                    "Duplicate copy mapping.",
                )?;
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
            let mut candidates = vec![];
            let mut selected = vec![];
            for (l, label) in &layers {
                let src = self.state.version(&l.source, &l.version)?;
                for a in &src.files {
                    if a.dimensions.is_some()
                        && (a.path == path
                            || (path.is_empty() && a.path == filename)
                            || a.path == format!("{path}/{filename}"))
                    {
                        candidates.push((l, a));
                        if label == &layer {
                            selected.push((l, a))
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
            let (l, a) = options[0];
            let slot = p.get::<_, String>(2)?;
            let key = format!("old-{}", &hash(slot.as_bytes())[..32]);
            let hex = p.get::<_, Option<String>>(7)?.unwrap_or_default();
            let paint = format!("#{}", hex.trim_start_matches('#'));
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
                role: p.get(6)?,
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
                        require(index < amount, "Progress exceeds the accepted quantity.")?;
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
        plan.layers = layers.into_iter().map(|(l, _)| l).collect();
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
                "SELECT id,profile_id,created_at,title || char(10) || body_markdown FROM source_notes WHERE profile_id IS NOT NULL ORDER BY id",
            ),
            (
                "plan_decisions",
                "SELECT id,profile_id,created_at,label || ' · ' || coalesce(summary,'') FROM plan_decisions ORDER BY id",
            ),
            (
                "print_jobs",
                "SELECT rowid,profile_id,at,'Previous print · ' || filename FROM print_jobs WHERE profile_id IS NOT NULL ORDER BY rowid",
            ),
            (
                "print_job_parts",
                "SELECT rowid,profile_id,at,'Checkoff · ' || match_key || ' · ' || result FROM print_job_parts WHERE profile_id IS NOT NULL ORDER BY rowid",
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
                self.push(
                    format!("{table}-{}", r.get::<_, i64>(0)?),
                    when(&r.get::<_, String>(2)?),
                    Command::BringNote {
                        build: k,
                        text: message,
                    },
                )?;
                self.report.history += 1;
            }
        }
        Ok(())
    }
}

fn layouts(db: &Connection, pid: i64) -> Result<Vec<Prior>> {
    let mut records = Vec::new();
    if !exists(db, "accepted_plate_heads")? {
        return Ok(records);
    }
    let Some(head) = db
        .query_row(
            "SELECT current_revision_id FROM accepted_plate_heads WHERE profile_id=?",
            [pid],
            |r| r.get::<_, i64>(0),
        )
        .optional()?
    else {
        return Ok(records);
    };
    let mut q=db.prepare("SELECT id,plan_revision_id FROM accepted_plate_revisions WHERE profile_id=? ORDER BY id=?2,revision_number")?;
    let mut revisions = q.query([pid, head])?;
    while let Some(r) = revisions.next()? {
        let layout = r.get::<_, i64>(0)?;
        let mut plates = vec![];
        let mut sq=db.prepare("SELECT plate_id,printer_name,printer_model,bed_width_um,bed_depth_um,margin_um,ordinal FROM accepted_plates WHERE revision_id=? ORDER BY ordinal")?;
        let mut rows = sq.query([layout])?;
        while let Some(item) = rows.next()? {
            let plate = item.get::<_, String>(0)?;
            let bed = Bed {
                name: item.get(1)?,
                model: item.get(2)?,
                width: item.get::<_, f64>(3)? / 1000.,
                depth: item.get::<_, f64>(4)? / 1000.,
                margin: item.get::<_, f64>(5)? / 1000.,
                printer: None,
            };
            let mut positions=db.prepare("SELECT required_unit_token,x_um,y_um,pinned FROM accepted_plate_units WHERE revision_id=? AND plate_id=? AND placement!='unplaced' ORDER BY required_unit_token")?;
            let items = positions
                .query_map(rusqlite::params![layout, plate], |p| {
                    Ok(Placement {
                        unit: p.get(0)?,
                        x: p.get::<_, f64>(1)? / 1000.,
                        y: p.get::<_, f64>(2)? / 1000.,
                        angle: 0,
                        pinned: p.get(3)?,
                    })
                })?
                .collect::<rusqlite::Result<_>>()?;
            plates.push(Plate {
                id: plate,
                name: format!("Plate {}", item.get::<_, u32>(6)?),
                bed,
                items,
            });
        }
        records.push(Prior {
            id: format!("layout-{layout}"),
            plan: r.get::<_, i64>(1)?.to_string(),
            plates,
        });
    }
    ensure(
        records
            .last()
            .is_some_and(|l| l.id == format!("layout-{head}")),
        "Missing plate revision.",
    )?;
    Ok(records)
}
