//! Detached experiments. The writer owns the whole copy transaction.
use super::*;
use crate::schema::add_column;
use crate::working_drafts::experiment::{self, Choices};
use rusqlite::OptionalExtension as _;
use serde::Serialize;

pub(crate) const PROMOTION_STEP: u64 = 57;

pub(crate) fn install_promotion(connection: &rusqlite::Connection) -> Result<()> {
    add_column(
        connection,
        "build_experiments",
        "promoted_at",
        "ALTER TABLE build_experiments ADD COLUMN promoted_at TEXT",
    )
}

#[cfg(test)]
thread_local! {
    static FAIL_PROMOTE_AFTER_PARENT_RETIRE_FOR_TESTS: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
}

#[derive(Debug, Serialize)]
pub struct ExperimentBuild {
    pub build_id: i64,
    pub name: String,
}

/// The 201 answer to duplicating a Build. `draft_id` is null when the parent
/// had no Accepted revision to copy.
#[derive(Debug, Serialize)]
#[cfg_attr(feature = "codegen", derive(schemars::JsonSchema))]
pub struct ExperimentCopy {
    pub build_id: i64,
    pub parent_build_id: i64,
    #[cfg_attr(
        feature = "codegen",
        schemars(with = "pp_contracts::RequiredNullable<i64>")
    )]
    pub draft_id: Option<i64>,
}

pub(crate) fn children(tx: &Transaction<'_>, build: i64) -> Result<Vec<ExperimentBuild>> {
    Ok(tx.prepare(
        "SELECT b.id,b.name FROM build_experiments e JOIN build_profiles b ON b.id=e.build_id WHERE e.parent_build_id=?1 ORDER BY b.id",
    )?.query_map([build], |r| Ok(ExperimentBuild { build_id:r.get(0)?, name:r.get(1)? }))?
      .collect::<rusqlite::Result<_>>()?)
}

pub(crate) fn duplicate(
    tx: &Transaction<'_>,
    tenant: &str,
    build: PositiveId,
    name: &BuildName,
) -> Result<BuildOutcome> {
    let parent = build.get() as i64;
    if !build_exists(tx, tenant, parent)? {
        return Ok(BuildOutcome::MissingBuild);
    }
    if header::name_taken(tx, tenant, name.as_str(), -1)? {
        return Ok(BuildOutcome::RenameTaken {
            name: name.as_str().to_owned(),
        });
    }
    if at_build_limit(tx, tenant)? {
        return Ok(BuildOutcome::BuildLimitReached);
    }
    let accepted = match experiment::choices(tx, tenant, parent)? {
        Choices::InputsChanged => return Ok(BuildOutcome::ExperimentInputsChanged),
        Choices::NoAcceptedPlan => None,
        Choices::Accepted { revision, inputs } => Some((revision, inputs)),
    };
    // No accepted pointers, order number, Checkoff, Plate or send state is copied.
    tx.execute(
        "INSERT INTO build_profiles(tenant_id,name,special_request,config_modified_at,last_used_at) SELECT tenant_id,?1,special_request,?2,?2 FROM build_profiles WHERE tenant_id=?3 AND id=?4",
        params![name.as_str(), auth::catalog_timestamp(), tenant, parent])?;
    let build = tx.last_insert_rowid();
    tx.execute(
        "INSERT INTO build_experiments(build_id,parent_build_id) VALUES(?1,?2)",
        params![build, parent],
    )?;
    tx.execute(
        "INSERT INTO profile_layers(tenant_id,profile_id,layer_order,layer_type,project_id) SELECT tenant_id,?1,layer_order,layer_type,project_id FROM profile_layers WHERE tenant_id=?2 AND profile_id=?3 ORDER BY layer_order,id",
        params![build,tenant,parent])?;
    tx.execute(
        "INSERT INTO build_profile_details(profile_id,tenant_id,customer,due_date,updated_at) SELECT ?1,tenant_id,customer,due_date,?2 FROM build_profile_details WHERE tenant_id=?3 AND profile_id=?4",
        params![build,auth::catalog_timestamp(),tenant,parent])?;
    for prefix in ["kit_manifest_", "feature_toggles:plan:", "role_filaments_"] {
        tx.execute(
            "INSERT INTO app_settings(tenant_id,key,value) SELECT tenant_id,?1,value FROM app_settings WHERE tenant_id=?2 AND key=?3",
            params![format!("{prefix}{build}"),tenant,format!("{prefix}{parent}")])?;
    }
    let draft_id = accepted
        .map(|(revision, inputs)| experiment::copy(tx, tenant, parent, build, revision, &inputs))
        .transpose()?;
    Ok(BuildOutcome::Duplicated(ExperimentCopy {
        build_id: build,
        parent_build_id: parent,
        draft_id,
    }))
}

pub(crate) fn promote(
    tx: &Transaction<'_>,
    tenant: &str,
    build: PositiveId,
    order_number: Option<&str>,
    expected_parent_version: Option<i64>,
    repos: &std::path::Path,
) -> Result<BuildOutcome> {
    let child_id = build.get() as i64;
    let Some(child_archived_at): Option<Option<String>> = tx
        .query_row(
            "SELECT archived_at FROM build_profiles WHERE tenant_id=?1 AND id=?2",
            params![tenant, child_id],
            |row| row.get(0),
        )
        .optional()?
    else {
        return Ok(BuildOutcome::MissingBuild);
    };
    let Some((parent_id, promoted_at)): Option<(i64, Option<String>)> = tx
        .query_row(
            "SELECT parent_build_id, promoted_at FROM build_experiments WHERE build_id=?1",
            [child_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?
    else {
        return Ok(BuildOutcome::NotAnExperiment);
    };
    if promoted_at.is_some() {
        return Ok(BuildOutcome::AlreadyPromoted);
    }
    if child_archived_at.is_some() {
        return Ok(BuildOutcome::BuildArchived);
    }
    let Some((parent_archived_at, parent_version, parent_order)): Option<(
        Option<String>,
        i64,
        Option<String>,
    )> = tx
        .query_row(
            "SELECT archived_at, accepted_plan_version, order_number FROM build_profiles WHERE tenant_id=?1 AND id=?2",
            params![tenant, parent_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?
    else {
        return Ok(BuildOutcome::MissingBuild);
    };
    if parent_archived_at.is_some() {
        return Ok(BuildOutcome::ParentAlreadyArchived);
    }
    if expected_parent_version.is_some_and(|expected| expected != parent_version) {
        return Ok(BuildOutcome::StaleParentAuthority);
    }
    let final_order: Option<String> = match order_number {
        Some(raw) => {
            let trimmed = pp_domain::build_identity::trim_js(raw);
            if trimmed.is_empty()
                || trimmed.chars().count() > crate::working_drafts::header::MAX_HEADER_TEXT
                || crate::order_authority::normalize(trimmed).is_none()
            {
                return Ok(BuildOutcome::OrderInvalid);
            }
            Some(trimmed.to_owned())
        }
        None => parent_order,
    };
    if let Some(target) = final_order.as_deref()
        && let Some(normalized) = crate::order_authority::normalize(target)
    {
        let conflicts = crate::order_authority::holders_except(
            tx,
            tenant,
            &normalized,
            &[parent_id, child_id],
        )?;
        if !conflicts.is_empty() {
            return Ok(BuildOutcome::OrderConflict {
                order_number: target.to_owned(),
                builds: conflicts,
            });
        }
    }
    let now = auth::catalog_timestamp();
    ensure!(
        tx.execute(
            "UPDATE build_profiles SET order_number=NULL, archived_at=?3 WHERE tenant_id=?1 AND id=?2 AND archived_at IS NULL",
            params![tenant, parent_id, now],
        )? == 1,
        "Parent build changed concurrently"
    );
    #[cfg(test)]
    if FAIL_PROMOTE_AFTER_PARENT_RETIRE_FOR_TESTS.take() {
        anyhow::bail!("injected promotion failure after parent retire");
    }
    ensure!(
        tx.execute(
            "UPDATE build_profiles SET order_number=?3 WHERE tenant_id=?1 AND id=?2 AND archived_at IS NULL",
            params![tenant, child_id, final_order],
        )? == 1,
        "Experiment build changed concurrently"
    );
    ensure!(
        tx.execute(
            "UPDATE build_experiments SET promoted_at=?2 WHERE build_id=?1 AND promoted_at IS NULL",
            params![child_id, now],
        )? == 1,
        "Experiment promotion state changed concurrently"
    );
    let profile = header::summary(tx, tenant, child_id, repos)?
        .ok_or_else(|| anyhow!("Promoted experiment missing"))?;
    let parent = header::summary(tx, tenant, parent_id, repos)?
        .ok_or_else(|| anyhow!("Retired parent missing"))?;
    Ok(BuildOutcome::Promoted {
        profile: Box::new(profile),
        parent: Box::new(parent),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::writer_admission::Deadline;

    fn setup_store(label: &str) -> (std::path::PathBuf, Connection) {
        let root = crate::tests::directory(label);
        let db_path = root.join("print-partner.db");
        std::fs::write(
            &db_path,
            include_bytes!("../../tests/fixtures/accepted-plan-node.db"),
        )
        .unwrap();
        let (conn, _) =
            crate::schema::initialize(&db_path, 34, &auth::catalog_timestamp()).unwrap();
        conn.execute_batch(
            "INSERT INTO sessions(id,user_id,expires_at) VALUES('read-fixture-secret','user-1','2099-01-01T00:00:00Z');
             INSERT OR IGNORE INTO users(id,email,display_name,is_admin,created_at) VALUES('user-1','u@example.com','User',1,'2026-01-01T00:00:00Z');",
        )
        .ok();
        (root, conn)
    }

    fn seed_session(conn: &Connection) {
        conn.execute_batch(
            "INSERT OR IGNORE INTO users(id,email,display_name,is_admin,created_at) VALUES('user-1','u@example.com','User',1,'2026-01-01T00:00:00Z');
             INSERT OR IGNORE INTO sessions(id,user_id,expires_at) VALUES('read-fixture-secret','user-1','2099-01-01T00:00:00Z');",
        )
        .unwrap();
    }

    fn run_cmd(
        conn: &mut Connection,
        repos: &std::path::Path,
        cmd: BuildCommand,
    ) -> Result<BuildOutcome> {
        execute(
            conn,
            Command {
                prepared_manifest: None,
                credential: read_model::Credential::Session(auth::Secret::new(
                    "read-fixture-secret".into(),
                )),
                policy: auth::AuthPolicy {
                    registration: auth::RegistrationPolicy::Open,
                    first_user: auth::FirstUserTenant::NewUser,
                    session_tenant: auth::SessionTenantPolicy::AccountTenant,
                },
                command: cmd,
                cancelled: Arc::new(AtomicBool::new(false)),
                repos: repos.to_path_buf(),
            },
            Deadline::at_dequeue(),
        )
    }

    #[test]
    fn promote_failure_injection_rolls_back_atomically_with_zero_partial_writes() {
        let (root, mut conn) = setup_store("promote-rollback");
        seed_session(&conn);
        conn.execute(
            "UPDATE build_profiles SET order_number='ORD-100' WHERE id=1",
            [],
        )
        .unwrap();
        let outcome = run_cmd(
            &mut conn,
            &root.join("repos"),
            BuildCommand::Duplicate {
                build: PositiveId::new(1).unwrap(),
                name: BuildName::parse("Child Experiment".into()).unwrap(),
            },
        )
        .unwrap();
        let BuildOutcome::Duplicated(copy) = outcome else {
            panic!("expected duplicated, got {outcome:?}");
        };
        let child_id = copy.build_id;
        assert_eq!(copy.parent_build_id, 1);

        let snapshot = |c: &Connection| {
            let parent: (Option<String>, Option<String>) = c
                .query_row(
                    "SELECT order_number, archived_at FROM build_profiles WHERE id=1",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap();
            let child: (Option<String>, Option<String>) = c
                .query_row(
                    "SELECT order_number, archived_at FROM build_profiles WHERE id=?1",
                    [child_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap();
            let exp: (i64, Option<String>) = c
                .query_row(
                    "SELECT parent_build_id, promoted_at FROM build_experiments WHERE build_id=?1",
                    [child_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap();
            (parent, child, exp)
        };

        let before = snapshot(&conn);
        assert_eq!(before.0, (Some("ORD-100".into()), None));
        assert_eq!(before.1, (None, None));
        assert_eq!(before.2, (1, None));

        FAIL_PROMOTE_AFTER_PARENT_RETIRE_FOR_TESTS.set(true);
        let err = run_cmd(
            &mut conn,
            &root.join("repos"),
            BuildCommand::Promote {
                build: PositiveId::new(child_id as u64).unwrap(),
                order_number: None,
                expected_parent_version: None,
            },
        )
        .unwrap_err();
        FAIL_PROMOTE_AFTER_PARENT_RETIRE_FOR_TESTS.set(false);
        assert!(
            err.to_string().contains("injected promotion failure"),
            "{err:#}"
        );
        assert!(conn.is_autocommit());
        assert_eq!(snapshot(&conn), before, "partial writes leaked on rollback");

        // Now promote cleanly without failure injection and verify atomic transfer.
        let promoted = run_cmd(
            &mut conn,
            &root.join("repos"),
            BuildCommand::Promote {
                build: PositiveId::new(child_id as u64).unwrap(),
                order_number: None,
                expected_parent_version: Some(1),
            },
        )
        .unwrap();
        let BuildOutcome::Promoted { profile, parent } = promoted else {
            panic!("expected promoted, got {promoted:?}");
        };
        assert_eq!(profile.id, child_id);
        assert_eq!(profile.order_number.as_deref(), Some("ORD-100"));
        assert!(profile.archived_at.is_none());
        assert_eq!(parent.id, 1);
        assert!(parent.order_number.is_none());
        assert!(parent.archived_at.is_some());

        let after = snapshot(&conn);
        assert_eq!(after.0.0, None);
        assert!(after.0.1.is_some());
        assert_eq!(after.1, (Some("ORD-100".into()), None));
        assert_eq!(after.2.0, 1);
        assert!(after.2.1.is_some());

        drop(conn);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn promote_allows_order_free_parent_and_rejects_third_party_conflict() {
        let (root, mut conn) = setup_store("promote-order-free");
        seed_session(&conn);
        let outcome = run_cmd(
            &mut conn,
            &root.join("repos"),
            BuildCommand::Duplicate {
                build: PositiveId::new(1).unwrap(),
                name: BuildName::parse("Order-free child".into()).unwrap(),
            },
        )
        .unwrap();
        let BuildOutcome::Duplicated(copy) = outcome else {
            panic!("expected duplicated, got {outcome:?}");
        };
        // Insert a third active Build holding ORD-999.
        conn.execute(
            "INSERT INTO build_profiles(tenant_id,name,order_number) VALUES('default','Third','ORD-999')",
            [],
        )
        .unwrap();
        let third_id = conn.last_insert_rowid();

        let conflict = run_cmd(
            &mut conn,
            &root.join("repos"),
            BuildCommand::Promote {
                build: PositiveId::new(copy.build_id as u64).unwrap(),
                order_number: Some("  ord-999 ".into()),
                expected_parent_version: None,
            },
        )
        .unwrap();
        assert!(
            matches!(conflict, BuildOutcome::OrderConflict { ref builds, .. } if builds.len() == 1 && builds[0].profile_id == third_id),
            "{conflict:?}"
        );

        // Order-free promotion succeeds with None -> None.
        let ok = run_cmd(
            &mut conn,
            &root.join("repos"),
            BuildCommand::Promote {
                build: PositiveId::new(copy.build_id as u64).unwrap(),
                order_number: None,
                expected_parent_version: None,
            },
        )
        .unwrap();
        let BuildOutcome::Promoted { profile, parent } = ok else {
            panic!("expected promoted, got {ok:?}");
        };
        assert_eq!(profile.order_number, None);
        assert_eq!(parent.order_number, None);
        assert!(parent.archived_at.is_some());

        drop(conn);
        std::fs::remove_dir_all(root).unwrap();
    }
}
