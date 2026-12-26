use anyhow::{Context, Result, bail, ensure};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, types::Value};
use serde::Deserialize;
use std::{
    collections::HashMap,
    fs::File,
    path::{Path, PathBuf},
    time::Duration,
};

pub(crate) mod working_copy;
pub use working_copy::InsufficientSpace;
pub(crate) use working_copy::sweep as sweep_preflight_leftovers;

pub(crate) const CURRENT_VERSION: u64 = 58;
/// The newest step that writes its own `pre-schema{N}.db` copy. Every step
/// from 38 does.
///
/// An interrupted upgrade can leave more step copies than retention keeps, so
/// every upgrade names its rollback copy in the run marker
/// (`backup_retention::RUN_MARKER`) before its first step, and a restart keeps
/// that copy. A restart from 41 may come from a release before the marker,
/// whose run left `pre-schema38.db` to `pre-schema41.db` and no marker, so an
/// open from 41 without a marker skips retention.
pub(crate) const LAST_COPIED_STEP: u64 = 58;
const _: () = assert!(CURRENT_VERSION == LAST_COPIED_STEP);
/// The last step a release without the run marker installs. Its interrupted
/// runs can stop at most at 41 with four step copies.
const UNMARKED_RESTART: u64 = 41;
/// The step that installs the draft header tables.
pub(crate) const DRAFT_HEADER_STEP: u64 = 43;
/// The step that installs the Build header Accept saved before it replaced it.
pub(crate) const SNAPSHOT_HEADER_STEP: u64 = 45;
const REVISION_SPOOLMAN_COLOR_STEP: u64 = 52;

pub(crate) const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Deserialize)]
struct SchemaData {
    migrations: Vec<String>,
    repair: Vec<String>,
    stranded: String,
    extras: Vec<String>,
    seeds: Vec<SeedGroup>,
}
#[derive(Deserialize)]
struct SeedGroup {
    table: String,
    columns: Vec<String>,
    rows: Vec<Vec<serde_json::Value>>,
}
#[derive(Debug, serde::Serialize)]
pub struct SchemaReady {
    pub version: u64,
    pub previous_version: u64,
    pub backup: Option<PathBuf>,
    /// Older verified pre-upgrade copies removed after this upgrade committed.
    pub pruned_backups: Vec<PathBuf>,
    /// Retention problems, such as an unverified copy that was kept. They
    /// never fail startup.
    pub backup_warnings: Vec<String>,
}

#[cfg(test)]
thread_local! {
    static PREFLIGHT_COPIES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(crate) static PREFLIGHT_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Reads the schema version of the database `open_file` opens, after checking
/// a copy of it. The copy is made in a private folder inside `work`, the
/// checked directory (handle and path), never in the system temporary
/// directory; [`InsufficientSpace`] refuses before anything is created.
/// SQLite opens only the copy.
pub(crate) fn preflight(
    #[cfg(test)] path: &Path,
    #[cfg(test)] owned: bool,
    work: (&pp_os::Dir, &Path),
    open_file: impl Fn(&str) -> std::io::Result<File>,
    validate_directory: impl Fn() -> Result<()>,
) -> Result<u64> {
    #[cfg(test)]
    PREFLIGHT_CALLS.update(|calls| calls + 1);
    crate::versions::record_preflight_version(None);
    validate_directory()?;
    #[cfg(test)]
    if owned {
        capture_tests::arm_owned_swap();
    }
    #[cfg(test)]
    capture_tests::transient_swap(path, 0, false)?;
    let metadata = open_file("print-partner.db").and_then(|file| {
        file.metadata().map_err(|error| {
            std::io::Error::new(
                error.kind(),
                format!("schema::preflight: fstat print-partner.db: {error}"),
            )
        })
    });
    #[cfg(test)]
    capture_tests::transient_swap(path, 0, true)?;
    #[cfg(test)]
    capture_tests::capture_checkpoint(path, 0)?;
    validate_directory()?;
    let database_len = match metadata {
        Ok(metadata) if metadata.len() == 0 => return Ok(0),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        result => result?.len(),
    };
    // The copy needs room for every file it captures.
    let mut needed = database_len;
    for suffix in ["-wal", "-journal"] {
        let name = format!("print-partner.db{suffix}");
        needed += match open_file(&name).and_then(|file| file.metadata()) {
            Ok(metadata) => metadata.len(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => 0,
            Err(error) => return Err(error.into()),
        };
    }
    let copy = working_copy::WorkingCopy::create(work.0, work.1, needed)?;
    #[cfg(test)]
    PREFLIGHT_COPIES.update(|copies| copies + 1);
    // Each file hashed, and streamed into the copy when `into` is given, so
    // no file is held in memory.
    let capture = |into: Option<&working_copy::WorkingCopy<'_>>| -> Result<Vec<(String, working_copy::Captured)>> {
        ["", "-wal", "-journal"]
            .into_iter()
            .map(|suffix| {
                let name = format!("print-partner.db{suffix}");
                validate_directory()?;
                #[cfg(test)]
                let checkpoint = match suffix {
                    "" => 1,
                    "-wal" => 2,
                    _ => 3,
                };
                #[cfg(test)]
                capture_tests::transient_swap(path, checkpoint, false)?;
                #[cfg(test)]
                if into.is_some() {
                    capture_tests::swap_during_copy(path, checkpoint)?;
                }
                let read = open_file(&name).and_then(|mut file| {
                    let mut sink = into.map(|copy| copy.create_file(&name)).transpose()?;
                    working_copy::stream(&mut file, sink.as_mut()).map_err(|error| {
                        std::io::Error::new(
                            error.kind(),
                            format!("schema::preflight: read {name}: {error}"),
                        )
                    })
                });
                #[cfg(test)]
                capture_tests::transient_swap(path, checkpoint, true)?;
                #[cfg(test)]
                capture_tests::capture_checkpoint(
                    path,
                    match suffix {
                        "" => 1,
                        "-wal" => 2,
                        _ => 3,
                    },
                )?;
                validate_directory()?;
                let digest = match read {
                    Ok(digest) => Some(digest),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                    Err(error) => return Err(error.into()),
                };
                Ok((suffix.to_owned(), digest))
            })
            .collect()
    };
    // Read 1 copies and hashes each file.
    let source = capture(Some(&copy))?;
    #[cfg(test)]
    capture_tests::capture_checkpoint(path, 4)?;
    validate_directory()?;
    // Read 2 hashes every file again once the whole copy exists, so a file
    // replaced after its own copy, while a later one was still copying, is
    // refused too.
    ensure!(
        source == capture(None)?,
        "Database changed during preflight capture"
    );
    validate_directory()?;
    #[cfg(all(test, unix))]
    capture_tests::before_preflight_open(path);
    let conn = crate::dir_vfs::open_in_dir(copy.folder(), OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    let has_settings: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='app_settings')",
        [],
        |r| r.get(0),
    )?;
    let value: Option<String> = if has_settings {
        conn.query_row(
            "SELECT value FROM app_settings WHERE tenant_id='default' AND key='schema_version'",
            [],
            |r| r.get(0),
        )
        .optional()?
    } else {
        None
    };
    let version = match value {
        None => 0,
        Some(value) => {
            ensure!(
                !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()),
                "Invalid database schema version"
            );
            // All digits, so the only parse failure is a version above u64::MAX.
            value.parse::<u64>().unwrap_or(u64::MAX)
        }
    };
    crate::versions::record_preflight_version(Some(version));
    crate::versions::classify(version, CURRENT_VERSION)?;
    // After the version check, so an unsupported version is refused as such
    // whatever the integrity of the rest of the file.
    let integrity: String = conn.query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
    ensure!(
        integrity == "ok",
        "SQLite integrity_check failed: {integrity}"
    );
    crate::jobs::validate_schema(&conn, version)?;
    crate::plan_publication::validate_schema(&conn, version)?;
    crate::uploads::validate_schema(&conn, version)?;
    crate::source_scan::validate_schema(&conn, version)?;
    crate::source_sync::validate_schema(&conn, version)?;
    validate_side_schemas(&conn, version)?;
    Ok(version)
}

/// Prepared statements each connection keeps. `read_model::graph::rows`
/// prepares two statements per table and condition, and one Build's read uses
/// a few dozen; rusqlite's default of 16 would evict them before their next
/// use.
const STATEMENT_CACHE: usize = 256;

pub(crate) fn configure(conn: &Connection, read_only: bool) -> Result<()> {
    if !read_only {
        conn.pragma_update(None, "journal_mode", "WAL")?;
    }
    conn.execute_batch("PRAGMA synchronous=FULL; PRAGMA foreign_keys=ON;")?;
    conn.busy_timeout(BUSY_TIMEOUT)?;
    conn.set_prepared_statement_cache_capacity(STATEMENT_CACHE);
    conn.pragma_update(None, "query_only", i64::from(read_only))?;
    let journal: String = conn.query_row("PRAGMA journal_mode", [], |r| r.get(0))?;
    ensure!(journal == "wal", "WAL required");
    for (name, expected) in [
        ("synchronous", 2),
        ("foreign_keys", 1),
        ("busy_timeout", 5000),
        ("query_only", i64::from(read_only)),
    ] {
        let actual: i64 = conn.pragma_query_value(None, name, |r| r.get(0))?;
        ensure!(actual == expected, "SQLite {name} invariant failed");
    }
    Ok(())
}

pub(crate) fn backup(conn: &Connection, path: &Path, replace: bool) -> Result<()> {
    if path.exists()
        && let Some(source) = conn.path()
    {
        ensure!(
            path.canonicalize()
                .context("schema::backup: canonicalize destination")?
                != Path::new(source)
                    .canonicalize()
                    .context("schema::backup: canonicalize source")?,
            "Backup cannot replace the open database"
        );
    }
    let parent = path
        .parent()
        .ok_or_else(|| anyhow::anyhow!("Backup parent missing"))?;
    std::fs::create_dir_all(parent).with_context(|| {
        format!(
            "schema::backup: create parent directory {}",
            parent.display()
        )
    })?;
    let temp = parent.join(format!(
        ".backup-{}.db",
        hex::encode(rand::random::<[u8; 16]>())
    ));
    let result = (|| -> Result<()> {
        conn.backup("main", &temp, rusqlite::backup::NO_PROGRESS)?;
        let check = Connection::open_with_flags(&temp, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let integrity: String = check.query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
        ensure!(integrity == "ok", "Backup integrity failed");
        drop(check);
        pp_os::sync_file(&temp).context("schema::backup: sync temporary backup")?;
        if replace {
            pp_os::publish_rename(&temp, path)
                .context("schema::backup: rename temporary backup")?;
        } else {
            pp_os::publish_new(&temp, path).context("schema::backup: publish temporary backup")?;
        }
        pp_os::sync_directory(parent).context("schema::backup: sync parent directory")?;
        Ok(())
    })();
    for suffix in ["", "-wal", "-shm"] {
        let mut member = temp.clone().into_os_string();
        member.push(suffix);
        let _ = std::fs::remove_file(member);
    }
    result
}

pub(crate) fn initialize(
    path: &Path,
    version: u64,
    now: &str,
) -> Result<(Connection, SchemaReady)> {
    initialize_with(path, version, now, true)
}

/// [`initialize`], with or without the rollback copies under `backups/`. An
/// import upgrades a staged copy that is discarded whole when a step fails,
/// so it keeps none.
pub(crate) fn initialize_with(
    path: &Path,
    version: u64,
    now: &str,
    rollback_copies: bool,
) -> Result<(Connection, SchemaReady)> {
    let mut conn = Connection::open(path)?;
    let populated = rollback_copies
        && path
            .metadata()
            .with_context(|| {
                format!(
                    "schema::initialize: stat {} after SQLite open",
                    path.display()
                )
            })?
            .len()
            > 0;
    let legacy_version = 37;
    // The first backup is the database exactly as opened, before configure
    // or any repair, seed, or step write. A legacy upgrade keeps an earlier
    // copy because its pass is not one transaction. That copy is named for its from and to versions, as Node's upgrade guard
    // names its backups, so a database restored at another version gets its
    // own copy instead of reporting an unrelated older one.
    let first_step = if version < legacy_version {
        legacy_version
    } else {
        version + 1
    };
    let backup_path = if version < CURRENT_VERSION && populated {
        let name = if version < legacy_version {
            format!("backups/pre-schema{version}-to-{CURRENT_VERSION}.db")
        } else {
            format!("backups/pre-schema{first_step}.db")
        };
        let target = path.parent().unwrap().join(name);
        if version >= legacy_version || !target.exists() {
            backup(&conn, &target, true)?;
        }
        Some(target)
    } else {
        None
    };
    // The rollback copies of the run this open continues, named by its marker,
    // or this run's own copy, named in a new marker before any step writes.
    // A restart from 41 without a marker may continue an older release's
    // upgrade, whose copies 38 to 41 hold its untouched input, so the new
    // marker names those too and a later restart keeps them all.
    let pinned = match &backup_path {
        Some(rollback) => {
            let inherited: Vec<PathBuf> = if version == UNMARKED_RESTART {
                (38..=UNMARKED_RESTART)
                    .map(|step| rollback.with_file_name(format!("pre-schema{step}.db")))
                    .filter(|copy| copy.exists())
                    .collect()
            } else {
                Vec::new()
            };
            crate::backup_retention::begin_run(rollback, &inherited)?
        }
        None => {
            crate::backup_retention::end_run(&path.with_file_name("backups"))?;
            None
        }
    };
    configure(&conn, false)?;
    let data: SchemaData = serde_json::from_str(include_str!("../data/schema.json"))?;
    for sql in &data.migrations {
        execute_migration(&conn, sql)?;
    }
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    for sql in &data.repair {
        tx.execute_batch(sql)?;
    }
    let stranded: Option<i64> = tx.query_row(&data.stranded, [], |r| r.get(0)).optional()?;
    if let Some(id) = stranded {
        bail!(
            "Active Source revision {id} cannot be moved without conflicting with protected history; manual recovery is required"
        );
    }
    tx.commit()?;
    // Historical Node client.ts rebuilt this table when source_revision_id was NOT NULL,
    // before stamping the current version. Schema 34 already publishes the repaired
    // shape, so this stays inside version 34 instead of allocating a new version.
    rebuild_legacy_plan_revision_inputs(&mut conn, &data.migrations)?;
    realign_equivalent_indexes_and_triggers(&mut conn, &data.migrations)?;
    add_column(
        &conn,
        "parts",
        "spoolman_spool_id",
        "ALTER TABLE parts ADD COLUMN spoolman_spool_id TEXT",
    )?;
    conn.execute_batch(&data.extras[0])?;
    add_column(
        &conn,
        "print_progress",
        "assembled",
        "ALTER TABLE print_progress ADD COLUMN assembled INTEGER NOT NULL DEFAULT 0",
    )?;
    conn.execute_batch(&data.extras[1])?;
    if version < 34 {
        conn.execute("INSERT INTO app_settings(tenant_id,key,value) VALUES('default','schema_version','34') ON CONFLICT(tenant_id,key) DO UPDATE SET value=excluded.value",[])?;
    }
    {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if version < 35 {
            tx.execute_batch(include_str!("jobs/schema.sql"))?;
        }
        tx.execute_batch(include_str!("jobs/printer-start-indexes.sql"))?;
        if version < 35 {
            tx.execute(
                "UPDATE app_settings SET value='35' WHERE tenant_id='default' AND key='schema_version'",
                [],
            )?;
        }
        tx.commit()?;
    }
    // Steps run after the common restoration and tenant repair, whose writes
    // their triggers would refuse, and before starter seeding.
    let (backup_path, step_copies) = {
        if version < legacy_version {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute_batch(include_str!("plan_publication/schema.sql"))?;
            tx.execute("UPDATE app_settings SET value='37' WHERE tenant_id='default' AND key='schema_version'", [])?;
            tx.commit()?;
        }
        install_steps(&mut conn, path, version, populated, backup_path)?
    };
    {
        crate::plan_publication::validate_schema(&conn, CURRENT_VERSION)?;
        crate::uploads::validate_schema(&conn, CURRENT_VERSION)?;
        crate::source_scan::validate_schema(&conn, CURRENT_VERSION)?;
        crate::source_sync::validate_schema(&conn, CURRENT_VERSION)?;
        validate_side_schemas(&conn, CURRENT_VERSION)?;
        // Before seeding and before job recovery. A `sending` row left by a
        // crash becomes `unknown` and is not sent again.
        crate::spoolman_deductions::interrupt_sending(&mut conn)
            .context("spoolman deduction startup")?;
        crate::pending_actions::interrupt_applying(&mut conn).context("pending action startup")?;
        crate::notifications::interrupt_sending(&mut conn).context("notification startup")?;
    }
    // Node's fixture builder connects once to create the input and again to
    // create the expected database. The first Rust open must repeat that
    // INSERT OR IGNORE pass, including the sequence bump for rows that
    // already exist. user_version is unused by Node and is not part of the
    // schema graph, so it records that this one pass already happened.
    // Later opens only insert a missing starter. Another ignore pass would
    // allocate rowids for rows that are already there.
    let replayed: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    let groups = data.seeds;
    let last = groups.len().saturating_sub(1);
    for (index, group) in groups.into_iter().enumerate() {
        let tx = conn.transaction()?;
        let sql = if replayed >= STARTER_SEED_REPLAY {
            starter_seed_insert_sql(&group.table, &group.columns)?
        } else {
            format!(
                "INSERT OR IGNORE INTO {}({}) VALUES({})",
                group.table,
                group.columns.join(","),
                vec!["?"; group.columns.len()].join(",")
            )
        };
        for row in group.rows {
            let values = row
                .into_iter()
                .zip(&group.columns)
                .map(|(value, column)| {
                    if column == "imported_at" {
                        return Ok(Value::Text(now.into()));
                    }
                    match value {
                        serde_json::Value::Null => Ok(Value::Null),
                        serde_json::Value::String(s) => Ok(Value::Text(s)),
                        serde_json::Value::Number(n) => n
                            .as_i64()
                            .map(Value::Integer)
                            .ok_or_else(|| anyhow::anyhow!("Invalid seed integer")),
                        _ => bail!("Invalid seed scalar"),
                    }
                })
                .collect::<Result<Vec<_>>>()?;
            tx.execute(&sql, rusqlite::params_from_iter(values))?;
        }
        if replayed < STARTER_SEED_REPLAY && index == last {
            tx.execute_batch(&format!("PRAGMA user_version = {STARTER_SEED_REPLAY}"))?;
        }
        tx.commit()?;
    }
    // The upgrade has committed, so retention may now drop copies left by
    // earlier upgrades. This upgrade's copies all stay, including the
    // from-version copy, the only one the previous release opens.
    let (retains, kept) = (
        version != UNMARKED_RESTART || pinned.is_some(),
        step_copies
            .iter()
            .cloned()
            .chain(pinned.into_iter().flatten())
            .collect::<Vec<_>>(),
    );
    let pruned = match &backup_path {
        Some(rollback) if retains => crate::backup_retention::prune(rollback, &kept),
        _ => Default::default(),
    };
    if backup_path.is_some() {
        crate::backup_retention::end_run(&path.with_file_name("backups"))?;
    }
    Ok((
        conn,
        SchemaReady {
            version: CURRENT_VERSION,
            previous_version: version,
            backup: backup_path,
            pruned_backups: pruned.removed,
            backup_warnings: pruned.warnings,
        },
    ))
}

// Each step validates and commits with its version stamp, so a refused or
// interrupted step leaves the from-version intact and a fresh copy is always
// current. `first` is the backup already taken at open, if any.
fn install_steps(
    conn: &mut Connection,
    path: &Path,
    version: u64,
    populated: bool,
    first: Option<PathBuf>,
) -> Result<(Option<PathBuf>, Vec<PathBuf>)> {
    let mut first = first;
    let mut written = Vec::new();
    let install_scan: fn(&Connection) -> Result<()> =
        |connection| Ok(connection.execute_batch(include_str!("source_scan/schema.sql"))?);
    let install_sync: fn(&Connection) -> Result<()> =
        |connection| Ok(connection.execute_batch(include_str!("source_sync/schema.sql"))?);
    let install_events: fn(&Connection) -> Result<()> =
        |connection| Ok(connection.execute_batch(include_str!("domain_events/schema.sql"))?);
    let install_headers: fn(&Connection) -> Result<()> = |connection| {
        Ok(connection.execute_batch(include_str!("working_drafts/header_schema.sql"))?)
    };
    let install_send_queue: fn(&Connection) -> Result<()> =
        |connection| Ok(connection.execute_batch(include_str!("send_queue/schema.sql"))?);
    let install_snapshot_headers: fn(&Connection) -> Result<()> =
        |connection| {
            Ok(connection
                .execute_batch(include_str!("plan_publication/snapshot_header_schema.sql"))?)
        };
    let install_print_grams: fn(&Connection) -> Result<()> =
        |connection| Ok(connection.execute_batch(include_str!("print_grams/schema.sql"))?);
    let install_tls_pins: fn(&Connection) -> Result<()> =
        |connection| Ok(connection.execute_batch(include_str!("tls_pins/schema.sql"))?);
    let install_experiments: fn(&Connection) -> Result<()> = |connection| {
        Ok(connection.execute_batch(include_str!("build_graph/experiments_schema.sql"))?)
    };
    let install_deductions: fn(&Connection) -> Result<()> =
        |connection| Ok(connection.execute_batch(include_str!("spoolman_deductions/schema.sql"))?);
    let install_send_states: fn(&Connection) -> Result<()> =
        crate::spoolman_deductions::install_send_states;
    let install_pending_actions: fn(&Connection) -> Result<()> =
        |connection| Ok(connection.execute_batch(include_str!("pending_actions/schema.sql"))?);
    let install_revision_colors: fn(&Connection) -> Result<()> = |connection| {
        Ok(connection.execute_batch(include_str!("plan_publication/spoolman_color_schema.sql"))?)
    };
    let install_notifications: fn(&Connection) -> Result<()> =
        |connection| Ok(connection.execute_batch(include_str!("notifications/schema.sql"))?);
    let install_kit_catalogs: fn(&Connection) -> Result<()> =
        |connection| Ok(connection.execute_batch(include_str!("kit_catalog/schema.sql"))?);
    let install_path_hints: fn(&Connection) -> Result<()> =
        |connection| Ok(connection.execute_batch(include_str!("path_hints/schema.sql"))?);
    // Step 56 (T-18 pairing): nullable device columns keep every existing
    // session row, and the trigger stamps `created_at` on new ones.
    let install_pairing: fn(&Connection) -> Result<()> = |connection| {
        let (columns, trigger): (Vec<&str>, Vec<&str>) = include_str!("auth/sessions56.sql")
            .lines()
            .partition(|line| line.starts_with("ALTER TABLE "));
        for statement in columns {
            let column = statement.split_whitespace().nth(5).unwrap_or_default();
            add_column(connection, "sessions", column, statement)?;
        }
        connection.execute_batch(&trigger.join("\n"))?;
        Ok(connection.execute_batch(include_str!("auth/pairing_schema.sql"))?)
    };
    // Step 58 (GRE-2227): nullable columns only, so every stored row keeps
    // its values.
    let install_schedule_columns: fn(&Connection) -> Result<()> = |connection| {
        crate::send_queue::install_schedule_columns(connection, "printer_send_queue")?;
        crate::send_queue::install_schedule_columns(connection, "print_link_grams")
    };
    for (step, install) in crate::uploads::SCHEMA_STEPS.into_iter().chain([
        (40, install_scan),
        (41, install_sync),
        (crate::domain_events::SCHEMA_STEP, install_events),
        (DRAFT_HEADER_STEP, install_headers),
        (crate::send_queue::SCHEMA_STEP, install_send_queue),
        (SNAPSHOT_HEADER_STEP, install_snapshot_headers),
        (crate::print_grams::SCHEMA_STEP, install_print_grams),
        (crate::tls_pins::SCHEMA_STEP, install_tls_pins),
        (crate::build_graph::SCHEMA_STEP, install_experiments),
        (crate::spoolman_deductions::SCHEMA_STEP, install_deductions),
        (
            crate::spoolman_deductions::SEND_STATE_STEP,
            install_send_states,
        ),
        (crate::pending_actions::SCHEMA_STEP, install_pending_actions),
        (REVISION_SPOOLMAN_COLOR_STEP, install_revision_colors),
        (crate::notifications::SCHEMA_STEP, install_notifications),
        (crate::kit_catalog::SCHEMA_STEP, install_kit_catalogs),
        (crate::path_hints::SCHEMA_STEP, install_path_hints),
        (56, install_pairing),
        (
            crate::build_graph::PROMOTION_STEP,
            crate::build_graph::install_promotion,
        ),
        (crate::send_queue::SCHEDULE_STEP, install_schedule_columns),
    ]) {
        if version < step {
            let target = (populated && step <= LAST_COPIED_STEP)
                .then(|| path.with_file_name(format!("backups/pre-schema{step}.db")));
            if let Some(target) = &target
                && first.as_ref() != Some(target)
            {
                backup(conn, target, true)?;
                written.push(target.clone());
            }
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            install(&tx)?;
            crate::uploads::validate_schema(&tx, step)?;
            crate::source_scan::validate_schema(&tx, step)?;
            crate::source_sync::validate_schema(&tx, step)?;
            validate_side_schemas(&tx, step)?;
            tx.execute(
                "UPDATE app_settings SET value=?1 WHERE tenant_id='default' AND key='schema_version'",
                [step.to_string()],
            )?;
            tx.commit()?;
            first = first.or(target);
        }
    }
    Ok((first, written))
}

/// Rust-only side tables: each step's objects must match its reference SQL
/// from that step on and be absent before it.
const SIDE_SCHEMAS: [(u64, &str, &str, &str, &str); 14] = [
    (
        crate::domain_events::SCHEMA_STEP,
        "name LIKE 'domain_event%'",
        include_str!("domain_events/schema.sql"),
        "Unexpected domain event schema",
        "Domain event schema mismatch",
    ),
    (
        DRAFT_HEADER_STEP,
        "tbl_name IN ('plan_draft_headers','build_profile_details','plan_draft_header_receipts')",
        include_str!("working_drafts/header_schema.sql"),
        "Unexpected draft header schema",
        "Draft header schema mismatch",
    ),
    (
        crate::send_queue::SCHEMA_STEP,
        "tbl_name='printer_send_queue'",
        include_str!("send_queue/schema.sql"),
        "Unexpected send queue schema",
        "Send queue schema mismatch",
    ),
    (
        SNAPSHOT_HEADER_STEP,
        "tbl_name = 'plan_snapshot_headers'",
        include_str!("plan_publication/snapshot_header_schema.sql"),
        "Unexpected snapshot header schema",
        "Snapshot header schema mismatch",
    ),
    (
        crate::print_grams::SCHEMA_STEP,
        "tbl_name = 'print_link_grams'",
        include_str!("print_grams/schema.sql"),
        "Unexpected print grams schema",
        "Print grams schema mismatch",
    ),
    (
        crate::tls_pins::SCHEMA_STEP,
        "tbl_name = 'printer_tls_pins'",
        include_str!("tls_pins/schema.sql"),
        "Unexpected TLS pin schema",
        "TLS pin schema mismatch",
    ),
    (
        crate::build_graph::SCHEMA_STEP,
        "tbl_name = 'build_experiments'",
        include_str!("build_graph/experiments_schema.sql"),
        "Unexpected experiment schema",
        "Experiment schema mismatch",
    ),
    (
        crate::spoolman_deductions::SCHEMA_STEP,
        "tbl_name IN ('spoolman_deductions', 'spoolman_deduction_units')",
        include_str!("spoolman_deductions/schema.sql"),
        "Unexpected Spoolman deduction schema",
        "Spoolman deduction schema mismatch",
    ),
    (
        crate::pending_actions::SCHEMA_STEP,
        "tbl_name = 'pending_actions'",
        include_str!("pending_actions/schema.sql"),
        "Unexpected pending action schema",
        "Pending action schema mismatch",
    ),
    (
        REVISION_SPOOLMAN_COLOR_STEP,
        "tbl_name = 'plan_revision_spoolman_colors'",
        include_str!("plan_publication/spoolman_color_schema.sql"),
        "Unexpected Plan revision Spoolman color schema",
        "Plan revision Spoolman color schema mismatch",
    ),
    (
        crate::notifications::SCHEMA_STEP,
        "tbl_name IN ('notification_webhooks', 'notification_deliveries')",
        include_str!("notifications/schema.sql"),
        "Unexpected notifications schema",
        "Notifications schema mismatch",
    ),
    (
        crate::kit_catalog::SCHEMA_STEP,
        "tbl_name = 'kit_catalogs'",
        include_str!("kit_catalog/schema.sql"),
        "Unexpected kit catalog schema",
        "Kit catalog schema mismatch",
    ),
    (
        crate::path_hints::SCHEMA_STEP,
        "tbl_name = 'path_hints'",
        include_str!("path_hints/schema.sql"),
        "Unexpected path hints schema",
        "Path hints schema mismatch",
    ),
    (
        56,
        "tbl_name IN ('pairing_codes', 'pairing_attempts')",
        include_str!("auth/pairing_schema.sql"),
        "Unexpected pairing schema",
        "Pairing schema mismatch",
    ),
];

fn validate_side_schemas(connection: &Connection, version: u64) -> Result<()> {
    for (step, filter, reference, unexpected, mismatch) in SIDE_SCHEMAS {
        let catalog = |connection: &Connection| -> rusqlite::Result<Vec<(String, Option<String>)>> {
            connection
                .prepare(&format!(
                    "SELECT name,sql FROM sqlite_master WHERE {filter} ORDER BY name"
                ))?
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect()
        };
        let actual = catalog(connection)?;
        if version < step {
            ensure!(actual.is_empty(), unexpected);
            continue;
        }
        let expected = Connection::open_in_memory()?;
        expected.execute_batch(reference)?;
        // Step 50 appends columns. SQLite rewrites the CREATE in sqlite_master,
        // so the expected catalog runs the same ALTER on the step 49 SQL.
        if step == crate::spoolman_deductions::SCHEMA_STEP
            && version >= crate::spoolman_deductions::SEND_STATE_STEP
        {
            crate::spoolman_deductions::install_send_states(&expected)?;
        }
        if step == crate::build_graph::SCHEMA_STEP && version >= crate::build_graph::PROMOTION_STEP
        {
            crate::build_graph::install_promotion(&expected)?;
        }
        let scheduled = match step {
            crate::send_queue::SCHEMA_STEP => Some("printer_send_queue"),
            crate::print_grams::SCHEMA_STEP => Some("print_link_grams"),
            _ => None,
        };
        if let Some(table) = scheduled
            && version >= crate::send_queue::SCHEDULE_STEP
        {
            crate::send_queue::install_schedule_columns(&expected, table)?;
        }
        ensure!(actual == catalog(&expected)?, mismatch);
    }
    Ok(())
}

pub(crate) fn sql_identity(sql: &str) -> String {
    let mut tokens: Vec<&str> = sql.split_whitespace().collect();
    let mut index = 1;
    if matches!(tokens.get(index), Some(&"UNIQUE" | &"TEMP" | &"TEMPORARY")) {
        index += 1;
    }
    if matches!(
        tokens.get(index),
        Some(&"TABLE" | &"INDEX" | &"TRIGGER" | &"VIEW")
    ) {
        index += 1;
        if tokens.get(index) == Some(&"IF")
            && tokens.get(index + 1) == Some(&"NOT")
            && tokens.get(index + 2) == Some(&"EXISTS")
        {
            tokens.drain(index..index + 3);
        }
    }
    tokens.join(" ")
}

/// SQL text SQLite records in `sqlite_master` for a `CREATE` statement.
///
/// The catalog drops one leading `IF NOT EXISTS` and any whitespace before
/// `CREATE`. Indentation and later `NOT EXISTS` predicates stay as written.
fn sqlite_catalog_sql(sql: &str) -> String {
    let bytes = sql.as_bytes();
    let mut index = 0;
    while index < bytes.len() && bytes[index].is_ascii_whitespace() {
        index += 1;
    }
    let start = index;
    let mut words = Vec::new();
    while words.len() < 6 && index < bytes.len() {
        while index < bytes.len() && bytes[index].is_ascii_whitespace() {
            index += 1;
        }
        if index >= bytes.len() {
            break;
        }
        let word_start = index;
        while index < bytes.len() && !bytes[index].is_ascii_whitespace() {
            index += 1;
        }
        words.push((word_start, index));
    }
    let word = |position: usize| words.get(position).map(|(from, to)| &sql[*from..*to]);
    let mut kind_at = 1;
    if matches!(word(kind_at), Some("UNIQUE" | "TEMP" | "TEMPORARY")) {
        kind_at += 1;
    }
    if word(0) == Some("CREATE")
        && matches!(word(kind_at), Some("TABLE" | "INDEX" | "TRIGGER" | "VIEW"))
        && word(kind_at + 1) == Some("IF")
        && word(kind_at + 2) == Some("NOT")
        && word(kind_at + 3) == Some("EXISTS")
    {
        let kind_end = words[kind_at].1;
        let exists_end = words[kind_at + 3].1;
        return format!("{}{}", &sql[start..kind_end], &sql[exists_end..]);
    }
    sql[start..].to_owned()
}

fn canonical_migration<'a>(migrations: &'a [String], needle: &str) -> Result<&'a str> {
    let mut matches = migrations.iter().filter(|sql| sql.contains(needle));
    let found = matches
        .next()
        .ok_or_else(|| anyhow::anyhow!("Missing migration containing {needle}"))?;
    ensure!(
        matches.next().is_none(),
        "Multiple migrations contain {needle}"
    );
    Ok(found)
}

const STARTER_SEED_REPLAY: i64 = 1;

fn quote_sql_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn starter_seed_insert_sql(table: &str, columns: &[String]) -> Result<String> {
    let tenant = columns
        .iter()
        .position(|column| column == "tenant_id")
        .ok_or_else(|| anyhow::anyhow!("Starter seed {table} has no tenant_id"))?;
    let name = columns
        .iter()
        .position(|column| column == "name")
        .ok_or_else(|| anyhow::anyhow!("Starter seed {table} has no name"))?;
    let quoted_table = quote_sql_ident(table);
    let column_list = columns
        .iter()
        .map(|column| quote_sql_ident(column))
        .collect::<Vec<_>>()
        .join(",");
    let placeholders = (1..=columns.len())
        .map(|index| format!("?{index}"))
        .collect::<Vec<_>>()
        .join(",");
    Ok(format!(
        "INSERT INTO {quoted_table} ({column_list}) SELECT {placeholders} WHERE NOT EXISTS (SELECT 1 FROM {quoted_table} WHERE {} = ?{} AND {} = ?{})",
        quote_sql_ident("tenant_id"),
        tenant + 1,
        quote_sql_ident("name"),
        name + 1,
    ))
}

fn rebuild_legacy_plan_revision_inputs(conn: &mut Connection, migrations: &[String]) -> Result<()> {
    let notnull: Option<i64> = conn
        .query_row(
            "SELECT \"notnull\" FROM pragma_table_info('plan_revision_inputs') WHERE name = 'source_revision_id'",
            [],
            |row| row.get(0),
        )
        .optional()?;
    if notnull != Some(1) {
        return Ok(());
    }
    let orphan: Option<i64> = conn
        .query_row(
            "SELECT input.id
               FROM plan_revision_inputs input
               LEFT JOIN source_revisions revision ON revision.id = input.source_revision_id
              WHERE revision.id IS NULL
              LIMIT 1",
            [],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(id) = orphan {
        bail!("Cannot migrate Plan revision input {id}: Source revision is missing");
    }
    let create = canonical_migration(
        migrations,
        "CREATE TABLE IF NOT EXISTS plan_revision_inputs",
    )?;
    let tenant_index = canonical_migration(migrations, "idx_plan_revision_inputs_tenant_set")?;
    let unique_index = canonical_migration(migrations, "uq_plan_revision_inputs_v2_set_source")?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    // Historical schemaMigrations filled these columns before the client rebuild.
    // Current schema.json publishes the repaired CREATE instead of that UPDATE,
    // so a legacy NOT NULL table still needs the fill before the NOT NULL copy.
    tx.execute_batch(
        "UPDATE plan_revision_inputs
            SET source_id = (
                  SELECT project_id FROM source_revisions
                   WHERE source_revisions.id = plan_revision_inputs.source_revision_id
                ),
                source_layer = 'legacy:' || COALESCE((
                  SELECT project_id FROM source_revisions
                   WHERE source_revisions.id = plan_revision_inputs.source_revision_id
                ), 0)
          WHERE source_id IS NULL OR source_layer IS NULL",
    )?;
    tx.execute_batch("ALTER TABLE plan_revision_inputs RENAME TO plan_revision_inputs_v17")?;
    tx.execute_batch(create)?;
    tx.execute_batch(
        "INSERT INTO plan_revision_inputs (
            id, tenant_id, input_set_id, source_id, source_layer, layer_order,
            tracking_kind, source_revision_id, manifest_digest, effective_naming_digest
         )
         SELECT
            id, tenant_id, input_set_id, source_id, source_layer, layer_order,
            tracking_kind, source_revision_id, manifest_digest, effective_naming_digest
           FROM plan_revision_inputs_v17",
    )?;
    tx.execute_batch("DROP TABLE plan_revision_inputs_v17")?;
    tx.execute_batch(unique_index)?;
    tx.execute_batch(tenant_index)?;
    // Historical Node's empty rebuild records sqlite_sequence.seq = 0. Current
    // fresh initialization never inserts that row. The next AUTOINCREMENT id is
    // 1 either way, so drop only the empty marker and leave a real sequence.
    let has_sequence: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name = 'sqlite_sequence')",
        [],
        |row| row.get(0),
    )?;
    if has_sequence {
        tx.execute_batch(
            "DELETE FROM sqlite_sequence
              WHERE name = 'plan_revision_inputs'
                AND seq = 0
                AND NOT EXISTS (SELECT 1 FROM plan_revision_inputs)",
        )?;
    }
    tx.commit()?;
    Ok(())
}

fn realign_equivalent_indexes_and_triggers(
    conn: &mut Connection,
    migrations: &[String],
) -> Result<()> {
    let mut statement = conn.prepare(
        "SELECT type, name, sql FROM sqlite_master
          WHERE sql IS NOT NULL AND type IN ('index', 'trigger')
            AND name NOT LIKE 'sqlite_%'",
    )?;
    let rows = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(statement);
    // Normalize each migration once per open. A second match makes the
    // identity ambiguous, even if both statements have identical text.
    let mut by_identity = HashMap::with_capacity(migrations.len());
    for migration in migrations {
        by_identity
            .entry(sql_identity(migration))
            .and_modify(|entry| *entry = None)
            .or_insert(Some(migration.as_str()));
    }
    let mut replacements = Vec::new();
    for (kind, name, sql) in rows {
        let Some(&Some(canonical)) = by_identity.get(&sql_identity(&sql)) else {
            continue;
        };
        // sqlite_master omits the leading IF NOT EXISTS that schema.json keeps.
        // A raw compare is therefore false for every matching object and this
        // path drops and recreates it on every open. Compare the stored form.
        if sqlite_catalog_sql(canonical) == sqlite_catalog_sql(&sql) {
            continue;
        }
        replacements.push((kind, name, canonical));
    }
    if replacements.is_empty() {
        return Ok(());
    }
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    for (kind, name, statement) in &replacements {
        let drop_sql = match kind.as_str() {
            "index" => format!("DROP INDEX {}", quote_sql_ident(name)),
            "trigger" => format!("DROP TRIGGER {}", quote_sql_ident(name)),
            other => bail!("Refusing to realign {other} {name}"),
        };
        tx.execute_batch(&drop_sql)?;
        tx.execute_batch(statement)?;
    }
    tx.commit()?;
    Ok(())
}

fn execute_migration(conn: &Connection, sql: &str) -> Result<()> {
    match conn.execute_batch(sql) {
        Ok(()) => Ok(()),
        Err(rusqlite::Error::SqliteFailure(_, Some(message)))
            if sql.starts_with("ALTER TABLE ")
                && message.starts_with("duplicate column name: ") =>
        {
            Ok(())
        }
        Err(error) => Err(error.into()),
    }
}

pub(crate) fn add_column(conn: &Connection, table: &str, column: &str, sql: &str) -> Result<()> {
    let columns = conn
        .prepare(&format!("PRAGMA table_info({table})"))?
        .query_map([], |r| r.get::<_, String>(1))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if !columns.iter().any(|name| name == column) {
        conn.execute_batch(sql)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn realignment_repairs_only_unique_matches_and_leaves_duplicates_ambiguous() -> Result<()> {
        let mut conn = Connection::open_in_memory()?;
        conn.execute_batch(
            "CREATE TABLE items (id INTEGER);
             CREATE INDEX one ON  items(id);
             CREATE INDEX two ON  items(id);
             CREATE INDEX three ON  items(id);
             CREATE INDEX other ON  items(id);
             CREATE TRIGGER changed AFTER INSERT ON  items BEGIN SELECT 1; END;",
        )?;
        let migrations = [
            "CREATE INDEX IF NOT EXISTS one ON items(id)",
            "CREATE INDEX two ON items(id)",
            "CREATE INDEX two ON items(id)",
            "CREATE INDEX three ON items(id)",
            "CREATE INDEX IF NOT EXISTS three ON items(id)",
            "CREATE INDEX three ON items(id)",
            "CREATE TRIGGER IF NOT EXISTS changed AFTER INSERT ON items BEGIN SELECT 1; END",
        ]
        .map(String::from);
        let schema_version =
            |db: &Connection| db.query_row("PRAGMA schema_version", [], |row| row.get::<_, i64>(0));
        let before = schema_version(&conn)?;
        realign_equivalent_indexes_and_triggers(&mut conn, &migrations)?;
        let sql = conn
            .prepare(
                "SELECT sql FROM sqlite_master WHERE type IN ('index', 'trigger') ORDER BY name",
            )?
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        assert_eq!(
            sql,
            [
                "CREATE TRIGGER changed AFTER INSERT ON items BEGIN SELECT 1; END",
                "CREATE INDEX one ON items(id)",
                "CREATE INDEX other ON  items(id)",
                "CREATE INDEX three ON  items(id)",
                "CREATE INDEX two ON  items(id)",
            ]
        );
        // Only the unique index and trigger were dropped and recreated.
        assert_eq!(schema_version(&conn)?, before + 4);
        realign_equivalent_indexes_and_triggers(&mut conn, &migrations)?;
        assert_eq!(schema_version(&conn)?, before + 4);
        Ok(())
    }

    #[test]
    fn migration_ignores_only_sqlite_duplicate_column_errors() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE existing (id INTEGER)")
            .unwrap();
        let sql = "ALTER TABLE existing ADD COLUMN added TEXT";
        execute_migration(&conn, sql).unwrap();
        execute_migration(&conn, sql).unwrap();
        let error = execute_migration(
            &conn,
            "ALTER TABLE \"duplicate column name\" ADD COLUMN added TEXT",
        )
        .unwrap_err();
        assert!(error.to_string().starts_with("no such table: "));
    }
}

/// The preflight race tests swap directories for symbolic links and plant
/// FIFOs, so they run on Unix only. Elsewhere the hooks are never armed.
#[cfg(all(test, not(unix)))]
mod capture_tests {
    use anyhow::Result;
    use std::path::Path;

    pub(super) fn arm_owned_swap() {}

    pub(super) fn transient_swap(_: &Path, _: u8, _: bool) -> Result<()> {
        Ok(())
    }

    pub(super) fn capture_checkpoint(_: &Path, _: u8) -> Result<()> {
        Ok(())
    }

    pub(super) fn swap_during_copy(_: &Path, _: u8) -> Result<()> {
        Ok(())
    }
}

#[cfg(all(test, unix))]
pub(crate) fn set_before_preflight_open(prefix: &Path, hook: impl FnOnce(&Path) + Send + 'static) {
    capture_tests::set_before_preflight_open(prefix, hook);
}

#[cfg(all(test, unix))]
mod capture_tests {
    use super::*;
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};

    type PreflightOpenHook = Box<dyn FnOnce(&Path) + Send>;
    static BEFORE_PREFLIGHT_OPEN: std::sync::Mutex<Vec<(PathBuf, PreflightOpenHook)>> =
        std::sync::Mutex::new(Vec::new());

    pub(super) fn set_before_preflight_open(
        prefix: &Path,
        hook: impl FnOnce(&Path) + Send + 'static,
    ) {
        BEFORE_PREFLIGHT_OPEN
            .lock()
            .unwrap()
            .push((prefix.to_owned(), Box::new(hook)));
    }

    pub(super) fn before_preflight_open(path: &Path) {
        let hook = {
            let mut hooks = BEFORE_PREFLIGHT_OPEN.lock().unwrap();
            hooks
                .iter()
                .position(|(prefix, _)| path.starts_with(prefix))
                .map(|idx| hooks.remove(idx).1)
        };
        if let Some(hook) = hook {
            hook(path);
        }
    }

    thread_local! {
        /// Replaces `print-partner.db` once, during the copying pass, right
        /// before the file with this checkpoint is copied.
        static SWAP_DURING_COPY: std::cell::Cell<Option<u8>> = const { std::cell::Cell::new(None) };
        static OWNED_TRANSIENT_SWAP: std::cell::Cell<Option<u8>> = const { std::cell::Cell::new(None) };
        static TRANSIENT_SWAP: std::cell::Cell<Option<(u8, bool)>> = const { std::cell::Cell::new(None) };
        static REPLACE_DURING_CAPTURE: std::cell::Cell<Option<(u8, u8)>> = const { std::cell::Cell::new(None) };
    }

    pub(super) fn swap_during_copy(database: &Path, checkpoint: u8) -> Result<()> {
        if SWAP_DURING_COPY.get() != Some(checkpoint) {
            return Ok(());
        }
        SWAP_DURING_COPY.set(None);
        // A new file renamed over the database, as a writer replacing it would.
        let mut bytes = std::fs::read(database)?;
        bytes.extend_from_slice(b"changed after its copy");
        let replacement = database.with_extension("replacing");
        std::fs::write(&replacement, bytes)?;
        std::fs::rename(replacement, database)?;
        Ok(())
    }

    /// The database replaced after its own copy finished and before the WAL's
    /// copy: passes 1 and 2 agree, so only pass 3 sees it.
    #[test]
    fn preflight_refuses_a_database_replaced_after_its_copy() {
        for checkpoint in [2, 3] {
            let path = std::env::temp_dir().join(format!(
                "pp-swap-during-copy-{}",
                hex::encode(rand::random::<[u8; 8]>())
            ));
            let (writer, _) = crate::WriterOwner::open(&path, crate::Limits::default()).unwrap();
            writer.shutdown().unwrap();
            std::fs::write(path.join("print-partner.db-wal"), b"").unwrap();
            SWAP_DURING_COPY.set(Some(checkpoint));
            let result = crate::WriterOwner::open(&path, crate::Limits::default());
            let armed = SWAP_DURING_COPY.take();
            assert_eq!(armed, None, "checkpoint {checkpoint}: the swap ran");
            let error = result.err().map(|error| format!("{error:#}"));
            assert!(
                error.as_deref().is_some_and(
                    |error| error.contains("Database changed during preflight capture")
                ),
                "checkpoint {checkpoint}: {error:?}"
            );
            let left: Vec<_> = std::fs::read_dir(&path)
                .unwrap()
                .filter_map(|entry| {
                    let name = entry.unwrap().file_name().to_string_lossy().into_owned();
                    name.starts_with(".pp-preflight-").then_some(name)
                })
                .collect();
            assert!(left.is_empty(), "checkpoint {checkpoint}: {left:?}");
            std::fs::remove_dir_all(&path).unwrap();
        }
    }

    pub(super) fn arm_owned_swap() {
        if let Some(checkpoint) = OWNED_TRANSIENT_SWAP.take() {
            TRANSIENT_SWAP.set(Some((checkpoint, false)));
        }
    }

    #[test]
    fn ticket_t_12_postlease_writer_uses_admitted_descriptor() {
        for checkpoint in 0..=3 {
            let path = std::env::temp_dir().join(format!(
                "pp-owned-writer-{}",
                hex::encode(rand::random::<[u8; 8]>())
            ));
            let admitted = crate::lease::admit_directory(&path).unwrap();
            drop(admitted);
            let conn = Connection::open(path.join("print-partner.db")).unwrap();
            conn.execute_batch("CREATE TABLE capture_fixture(value TEXT);")
                .unwrap();
            drop(conn);
            let replacement = path.with_extension("replacement");
            std::fs::create_dir(&replacement).unwrap();
            std::fs::write(replacement.join("print-partner.db"), b"decoy").unwrap();
            PREFLIGHT_COPIES.set(0);
            OWNED_TRANSIENT_SWAP.set(Some(checkpoint));
            let result = crate::WriterOwner::open(&path, crate::Limits::default());
            OWNED_TRANSIENT_SWAP.set(None);
            TRANSIENT_SWAP.set(None);
            let (writer, ready) = result.unwrap();
            assert_eq!(ready.previous_version, 0);
            assert_eq!(PREFLIGHT_COPIES.get(), 2);
            writer.shutdown().unwrap();
            assert_eq!(
                std::fs::read(replacement.join("print-partner.db")).unwrap(),
                b"decoy"
            );
            assert!(!path.join(".desktop-owner.json").exists());
            std::fs::remove_dir_all(&path).unwrap();
            std::fs::remove_dir_all(replacement).unwrap();
        }
    }

    #[test]
    fn ticket_t_12_postlease_refuses_changed_directory_before_early_returns() {
        for database in ["missing", "empty", "populated"] {
            for replacement in ["directory", "symlink", "permissions"] {
                let path = std::env::temp_dir().join(format!(
                    "pp-owned-identity-{}",
                    hex::encode(rand::random::<[u8; 8]>())
                ));
                let lease = crate::lease::StorageLease::acquire(&path).unwrap();
                let db = path.join("print-partner.db");
                match database {
                    "empty" => std::fs::write(&db, b"").unwrap(),
                    "populated" => {
                        let conn = Connection::open(&db).unwrap();
                        conn.execute_batch("CREATE TABLE capture_fixture(value TEXT);")
                            .unwrap();
                    }
                    _ => {}
                }
                let before = std::fs::read(&db).ok();
                let retired = path.with_extension("retired");
                if replacement == "permissions" {
                    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o777))
                        .unwrap();
                } else {
                    std::fs::rename(&path, &retired).unwrap();
                    if replacement == "symlink" {
                        std::os::unix::fs::symlink(&retired, &path).unwrap();
                    } else {
                        std::fs::DirBuilder::new()
                            .mode(0o700)
                            .create(&path)
                            .unwrap();
                    }
                }
                PREFLIGHT_COPIES.set(0);
                let result = lease.preflight();
                let copies = PREFLIGHT_COPIES.get();
                if replacement == "permissions" {
                    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700))
                        .unwrap();
                } else {
                    if replacement == "symlink" {
                        std::fs::remove_file(&path).unwrap();
                    } else {
                        std::fs::remove_dir(&path).unwrap();
                    }
                    std::fs::rename(retired, &path).unwrap();
                }
                assert_eq!(std::fs::read(&db).ok(), before);
                let released = lease.release();
                assert!(
                    released.lock_released && released.marker_removed && released.runtime_removed
                );
                std::fs::remove_dir_all(path).unwrap();
                let error = result.unwrap_err().to_string();
                assert!(
                    error.contains(if replacement == "permissions" {
                        "Unsafe data directory permissions"
                    } else {
                        "Data directory was replaced"
                    }),
                    "{database}/{replacement}: {error}"
                );
                assert_eq!(copies, 0);
            }
        }
    }

    pub(super) fn transient_swap(database: &Path, checkpoint: u8, restore: bool) -> Result<()> {
        if TRANSIENT_SWAP.get() != Some((checkpoint, restore)) {
            return Ok(());
        }
        let path = database.parent().unwrap();
        let retired = path.with_extension("retired");
        let replacement = path.with_extension("replacement");
        if restore {
            std::fs::remove_file(path)?;
            std::fs::rename(retired, path)?;
            TRANSIENT_SWAP.set(None);
        } else {
            std::fs::rename(path, retired)?;
            std::os::unix::fs::symlink(replacement, path)?;
            TRANSIENT_SWAP.set(Some((checkpoint, true)));
        }
        Ok(())
    }

    #[test]
    fn ticket_t_12_preflight_descriptor_ignores_transient_metadata_swap() {
        assert_transient_swap_ignored(0, false);
    }

    #[test]
    fn ticket_t_12_preflight_descriptor_ignores_transient_database_swap() {
        assert_transient_swap_ignored(1, false);
    }

    #[test]
    fn ticket_t_12_preflight_descriptor_ignores_transient_wal_swap() {
        assert_transient_swap_ignored(2, false);
    }

    #[test]
    fn ticket_t_12_preflight_descriptor_ignores_transient_journal_swap() {
        assert_transient_swap_ignored(3, false);
    }

    fn preflight_runner(
        admitted: crate::lease::AdmittedDirectory,
        owned: bool,
    ) -> Box<dyn Fn() -> Result<()> + Send> {
        if owned {
            let lease = crate::lease::StorageLease::acquire_admitted(admitted).unwrap();
            Box::new(move || lease.preflight().map(|_| ()))
        } else {
            Box::new(move || admitted.preflight())
        }
    }

    #[test]
    fn ticket_t_12_postlease_descriptor_ignores_transient_swaps() {
        for checkpoint in 0..=3 {
            assert_transient_swap_ignored(checkpoint, true);
        }
    }

    #[test]
    fn ticket_t_12_postlease_descriptor_refuses_symlink_members() {
        assert_symlink_members_refused(true);
    }

    #[test]
    fn ticket_t_12_postlease_descriptor_refuses_special_members_without_blocking() {
        assert_special_members_refused(true);
    }

    fn assert_transient_swap_ignored(checkpoint: u8, owned: bool) {
        let path = std::env::temp_dir().join(format!(
            "pp-descriptor-{}",
            hex::encode(rand::random::<[u8; 8]>())
        ));
        let admitted = crate::lease::admit_directory(&path).unwrap();
        let preflight = preflight_runner(admitted, owned);
        let conn = Connection::open(path.join("print-partner.db")).unwrap();
        conn.execute_batch("CREATE TABLE capture_fixture(value TEXT);")
            .unwrap();
        drop(conn);
        for name in ["print-partner.db-wal", "print-partner.db-journal"] {
            std::fs::write(path.join(name), b"").unwrap();
        }
        let before = std::fs::read(path.join("print-partner.db")).unwrap();
        let replacement = path.with_extension("replacement");
        std::fs::create_dir(&replacement).unwrap();
        let decoy = match checkpoint {
            0 => b"".as_slice(),
            1 => b"outside admitted store",
            _ => &before,
        };
        std::fs::write(replacement.join("print-partner.db"), decoy).unwrap();
        if checkpoint >= 2 {
            let name = if checkpoint == 2 {
                "print-partner.db-wal"
            } else {
                "print-partner.db-journal"
            };
            std::fs::create_dir(replacement.join(name)).unwrap();
        }
        PREFLIGHT_COPIES.set(0);
        TRANSIENT_SWAP.set(Some((checkpoint, false)));
        let result = preflight();
        TRANSIENT_SWAP.set(None);
        let copies = PREFLIGHT_COPIES.get();
        assert_eq!(
            std::fs::read(path.join("print-partner.db")).unwrap(),
            before
        );
        assert_eq!(
            std::fs::read(replacement.join("print-partner.db")).unwrap(),
            decoy
        );
        drop(preflight);
        std::fs::remove_dir_all(&path).unwrap();
        std::fs::remove_dir_all(replacement).unwrap();
        assert!(result.is_ok(), "checkpoint {checkpoint}: {result:?}");
        assert_eq!(
            copies, 1,
            "checkpoint {checkpoint} read replacement metadata"
        );
    }

    #[test]
    fn ticket_t_12_preflight_descriptor_refuses_symlink_members() {
        assert_symlink_members_refused(false);
    }

    fn assert_symlink_members_refused(owned: bool) {
        for name in [
            "print-partner.db",
            "print-partner.db-wal",
            "print-partner.db-journal",
        ] {
            let path = std::env::temp_dir().join(format!(
                "pp-descriptor-link-{}",
                hex::encode(rand::random::<[u8; 8]>())
            ));
            let admitted = crate::lease::admit_directory(&path).unwrap();
            let preflight = preflight_runner(admitted, owned);
            let conn = Connection::open(path.join("print-partner.db")).unwrap();
            conn.execute_batch("CREATE TABLE capture_fixture(value TEXT);")
                .unwrap();
            drop(conn);
            let external = path.with_extension("external");
            if name == "print-partner.db" {
                std::fs::rename(path.join(name), &external).unwrap();
            } else {
                std::fs::write(&external, b"").unwrap();
            }
            let before = std::fs::read(&external).unwrap();
            std::os::unix::fs::symlink(&external, path.join(name)).unwrap();
            PREFLIGHT_COPIES.set(0);
            let result = preflight();
            let copies = PREFLIGHT_COPIES.get();
            assert_eq!(std::fs::read(&external).unwrap(), before);
            drop(preflight);
            std::fs::remove_dir_all(path).unwrap();
            std::fs::remove_file(external).unwrap();
            assert!(result.is_err(), "preflight followed {name}");
            assert_eq!(copies, 0, "preflight copied symlink member {name}");
        }
    }

    #[test]
    fn ticket_t_12_preflight_descriptor_refuses_special_members_without_blocking() {
        assert_special_members_refused(false);
    }

    fn assert_special_members_refused(owned: bool) {
        use std::os::unix::fs::OpenOptionsExt;
        for name in [
            "print-partner.db",
            "print-partner.db-wal",
            "print-partner.db-journal",
        ] {
            for kind in ["dangling", "directory", "fifo"] {
                let path = std::env::temp_dir().join(format!(
                    "pp-descriptor-special-{}",
                    hex::encode(rand::random::<[u8; 8]>())
                ));
                let admitted = crate::lease::admit_directory(&path).unwrap();
                let preflight = preflight_runner(admitted, owned);
                let conn = Connection::open(path.join("print-partner.db")).unwrap();
                conn.execute_batch("CREATE TABLE capture_fixture(value TEXT);")
                    .unwrap();
                drop(conn);
                let member = path.join(name);
                if name == "print-partner.db" {
                    std::fs::remove_file(&member).unwrap();
                }
                match kind {
                    "dangling" => std::os::unix::fs::symlink(path.join("absent"), &member).unwrap(),
                    "directory" => std::fs::create_dir(&member).unwrap(),
                    _ => {
                        use std::os::unix::ffi::OsStrExt;
                        let member = std::ffi::CString::new(member.as_os_str().as_bytes()).unwrap();
                        assert_eq!(unsafe { libc::mkfifo(member.as_ptr(), 0o600) }, 0);
                    }
                }
                let (tx, rx) = std::sync::mpsc::channel();
                let worker = std::thread::spawn(move || {
                    PREFLIGHT_COPIES.set(0);
                    let result = preflight().map_err(|error| error.to_string());
                    tx.send((result, PREFLIGHT_COPIES.get())).unwrap();
                });
                let result = rx.recv_timeout(Duration::from_secs(2));
                if result.is_err() && kind == "fifo" {
                    drop(
                        std::fs::OpenOptions::new()
                            .write(true)
                            .custom_flags(libc::O_NONBLOCK)
                            .open(&member)
                            .unwrap(),
                    );
                }
                worker.join().unwrap();
                let metadata = std::fs::symlink_metadata(&member).unwrap();
                std::fs::remove_dir_all(path).unwrap();
                let (result, copies) = result.expect("preflight blocked on special member");
                assert!(result.is_err(), "preflight accepted {kind} at {name}");
                assert_eq!(copies, 0);
                use std::os::unix::fs::FileTypeExt;
                assert!(match kind {
                    "dangling" => metadata.file_type().is_symlink(),
                    "directory" => metadata.is_dir(),
                    _ => metadata.file_type().is_fifo(),
                });
            }
        }
    }

    pub(super) fn capture_checkpoint(database: &Path, checkpoint: u8) -> Result<()> {
        let Some((selected, replacement)) = REPLACE_DURING_CAPTURE.get() else {
            return Ok(());
        };
        if selected != checkpoint {
            return Ok(());
        }
        REPLACE_DURING_CAPTURE.set(None);
        let path = database.parent().unwrap();
        if replacement >= 3 {
            let mode = match replacement {
                3 => 0o777,
                4 => 0o770,
                _ => 0o500,
            };
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))?;
            return Ok(());
        }
        let retired = path.with_extension("retired");
        std::fs::rename(path, &retired)?;
        let target = if replacement == 2 {
            path.with_extension("replacement")
        } else {
            path.to_path_buf()
        };
        std::fs::DirBuilder::new().mode(0o700).create(&target)?;
        for entry in std::fs::read_dir(&retired)? {
            let entry = entry?;
            // The preflight's working folder exists during the capture; only
            // the store's files move.
            if entry.file_type()?.is_file() {
                std::fs::copy(entry.path(), target.join(entry.file_name()))?;
            }
        }
        if replacement == 2 {
            std::os::unix::fs::symlink(target, path)?;
        }
        Ok(())
    }

    #[test]
    fn ticket_t_12_preflight_capture_admitted_store_creates_one_copy() {
        let path = std::env::temp_dir().join(format!(
            "pp-capture-safe-{}",
            hex::encode(rand::random::<[u8; 8]>())
        ));
        let admitted = crate::lease::admit_directory(&path).unwrap();
        let conn = Connection::open(path.join("print-partner.db")).unwrap();
        conn.execute_batch("CREATE TABLE capture_fixture(value TEXT);")
            .unwrap();
        drop(conn);
        let before = std::fs::read(path.join("print-partner.db")).unwrap();
        PREFLIGHT_COPIES.set(0);
        admitted.preflight().unwrap();
        assert_eq!(PREFLIGHT_COPIES.get(), 1);
        assert_eq!(
            std::fs::read(path.join("print-partner.db")).unwrap(),
            before
        );
        assert_eq!(std::fs::read_dir(&path).unwrap().count(), 1);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn ticket_t_12_preflight_capture_rejects_store_replacement_before_copy() {
        for checkpoint in [1, 2, 3, 4, 0] {
            for replacement in 1..=5 {
                assert_capture_refused(checkpoint, replacement, 0);
            }
        }
    }

    #[test]
    fn ticket_t_12_preflight_capture_rejects_replacement_before_empty_return() {
        for replacement in 1..=5 {
            assert_capture_refused(0, replacement, 1);
        }
    }

    #[test]
    fn ticket_t_12_preflight_capture_rejects_replacement_before_missing_return() {
        for replacement in 1..=5 {
            assert_capture_refused(0, replacement, 2);
        }
    }

    fn assert_capture_refused(checkpoint: u8, replacement: u8, database: u8) {
        let path = std::env::temp_dir().join(format!(
            "pp-capture-{}",
            hex::encode(rand::random::<[u8; 8]>())
        ));
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&path)
            .unwrap();
        if database == 1 {
            std::fs::write(path.join("print-partner.db"), b"").unwrap();
        } else if database == 0 {
            let conn = Connection::open(path.join("print-partner.db")).unwrap();
            conn.execute_batch("CREATE TABLE capture_fixture(value TEXT);")
                .unwrap();
        }
        for (name, bytes) in [
            ("print-partner.db-wal", b"copied wal".as_slice()),
            ("print-partner.db-journal", b"copied journal".as_slice()),
            ("desktop.toml", b"port = 45678\n".as_slice()),
            (
                ".desktop-owner.json",
                br#"{"pid":2147483647,"kind":"standalone"}"#.as_slice(),
            ),
        ] {
            std::fs::write(path.join(name), bytes).unwrap();
        }
        let snapshot = |directory: &Path| -> Vec<_> {
            let mut files: Vec<_> = std::fs::read_dir(directory)
                .unwrap()
                .filter(|entry| entry.as_ref().unwrap().file_name() != ".desktop-lease")
                .map(|entry| {
                    let entry = entry.unwrap();
                    (entry.file_name(), std::fs::read(entry.path()).unwrap())
                })
                .collect();
            files.sort();
            files
        };
        if database == 0 {
            pp_testkit::write_private_file(&path.join("printpartner.lock"), b"").unwrap();
        }
        let before = snapshot(&path);
        PREFLIGHT_COPIES.set(0);
        let admitted = crate::lease::admit_directory(&path).unwrap();
        REPLACE_DURING_CAPTURE.set(Some((checkpoint, replacement)));
        let result = if database == 0 {
            crate::WriterOwner::open(&path, crate::Limits::default()).map(|_| ())
        } else {
            admitted.preflight()
        };
        REPLACE_DURING_CAPTURE.set(None);
        let error = result.err().map(|error| error.to_string());
        let copies = PREFLIGHT_COPIES.get();
        if replacement >= 3 {
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        // A directory made read-only (mode 0500) keeps the refused start
        // from removing its emptied working folder; the next start's sweep
        // removes it. Every other case leaves none.
        let leftovers = std::fs::read_dir(&path)
            .unwrap()
            .filter(|entry| {
                entry
                    .as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".pp-preflight-")
            })
            .count();
        let allowed = usize::from(replacement == 5 && checkpoint > 0);
        assert!(
            leftovers <= allowed,
            "checkpoint {checkpoint}, replacement {replacement}: {leftovers} working folders left"
        );
        super::sweep_preflight_leftovers(&pp_os::Dir::open(&path).unwrap()).unwrap();
        assert_eq!(snapshot(&path), before);
        if replacement <= 2 {
            let retired = path.with_extension("retired");
            assert_eq!(snapshot(&retired), before);
            std::fs::remove_dir_all(retired).unwrap();
        }
        if replacement == 2 {
            std::fs::remove_file(&path).unwrap();
            std::fs::remove_dir_all(path.with_extension("replacement")).unwrap();
        } else {
            std::fs::remove_dir_all(&path).unwrap();
        }
        // A replacement before the database is opened is refused before the
        // copy is created. Later ones are refused while or after it is read,
        // and the copy is removed: both snapshots above match.
        assert_eq!(
            copies,
            usize::from(checkpoint > 0),
            "checkpoint {checkpoint}, replacement {replacement}"
        );
        let expected = if replacement >= 3 {
            "Unsafe data directory permissions"
        } else {
            "Data directory was replaced"
        };
        assert_eq!(error.as_deref(), Some(expected));
    }
}
