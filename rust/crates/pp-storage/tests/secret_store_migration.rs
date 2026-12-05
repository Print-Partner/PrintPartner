//! GRE-2166 (`GRE-1006` Slice 2A): `SecretStore` migration, non-backup exclusion,
//! overwrite protection across restore, and consumer verification across
//! `AppSettingsClient`, `NotificationsClient`, and `source_sync`.

use flate2::read::GzDecoder;
use pp_storage::{
    Limits, SettingSnapshot, WriterOwner,
    app_settings::{Key, Outcome as AppOutcome, Write as AppWrite},
    archive,
    auth::{
        AuthPolicy, FirstUserTenant, Outcome as AuthOutcome, RegistrationPolicy,
        Request as AuthRequest, Secret, SessionTenantPolicy,
    },
    catalog,
    jobs::{Credential as JobCred, JobKind, Payload, UserOperation, WorkerAdmission},
    notifications::{ClaimedTarget, EnqueueResult, Settings as NotificationSettings},
    ownership_marker::WriterGate,
    read_model::Credential,
    restore::CONFIRMATION,
    secret_store::{SECRETS_DIR, SECRETS_FILE, SecretMigrationReport},
    source_sync::NextSyncTarget,
};
use pp_testkit::{Installation, MarkerState, Spec};
use rusqlite::Connection;
use std::{io::Read, path::Path, sync::Arc, sync::atomic::AtomicBool, time::Duration};

const WAIT: Duration = Duration::from_secs(5);
const POLICY: AuthPolicy = AuthPolicy {
    registration: RegistrationPolicy::FirstAccountOnly,
    first_user: FirstUserTenant::NewUser,
    session_tenant: SessionTenantPolicy::SingleAccountDefault,
};

fn marked_install() -> (Installation, std::path::PathBuf) {
    let spec = Spec {
        marker: MarkerState::Valid,
        ..Spec::default()
    };
    let install = Installation::create(spec).unwrap();
    let root = install.path().canonicalize().unwrap();
    (install, root)
}

fn open_marked(root: &Path) -> WriterOwner {
    WriterOwner::open_with_gate(root, Limits::default(), WriterGate::SwitchOn)
        .unwrap()
        .0
}

fn cred(session: &str) -> Credential {
    Credential::Session(Secret::new(session.to_owned()))
}

fn report_tuple(r: SecretMigrationReport) -> (u64, u64, u64) {
    (r.migrated, r.retained_existing, r.cleared_empty)
}

fn auth(owner: &WriterOwner, register: bool, cancel: &Arc<AtomicBool>) -> String {
    let email: String = "owner@example.test".into();
    let password = Secret::new("SecretOwnerPassword!123".into());
    let req = if register {
        AuthRequest::Register {
            email,
            display_name: "Owner".into(),
            password,
        }
    } else {
        AuthRequest::Login { email, password }
    };
    let client = owner.auth_with_policy(POLICY).unwrap();
    let resp = client
        .submit(req, cancel.clone(), WAIT)
        .unwrap()
        .recv()
        .unwrap()
        .unwrap();
    let AuthOutcome::Session { token, .. } = resp else {
        panic!("expected auth session");
    };
    token.expose().to_owned()
}

fn seed_app_settings(root: &Path, rows: &[(&str, &str, &str)]) {
    let db = Connection::open(root.join(archive::DATABASE_FILE)).unwrap();
    let sql = "INSERT INTO app_settings(tenant_id, key, value) VALUES(?1, ?2, ?3)";
    for (tenant, key, value) in rows {
        db.execute(sql, [tenant, key, value]).unwrap();
    }
}

fn assert_no_sqlite_secrets(root: &Path, needles: &[&str]) {
    let db = Connection::open(root.join(archive::DATABASE_FILE)).unwrap();
    let sql = "SELECT COUNT(*) FROM app_settings WHERE key IN ('github_pat', 'discord_notify_webhook_url')";
    assert_eq!(db.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap(), 0);
    let mut stmt = db.prepare("SELECT value FROM app_settings").unwrap();
    let mut rows = stmt.query([]).unwrap();
    while let Some(row) = rows.next().unwrap() {
        let value = row.get::<_, String>(0).unwrap();
        for needle in needles {
            assert!(
                !value.contains(needle),
                "secret bytes leaked into app_settings"
            );
        }
    }
}

fn assert_secrets_readable(
    owner: &WriterOwner,
    session: &str,
    pat: &str,
    hook: &str,
    cancel: &Arc<AtomicBool>,
) {
    let store = owner.secret_store();
    assert_eq!(
        store.get("default", "github_pat").unwrap().as_deref(),
        Some(pat)
    );
    let got_hook = store.get("default", "discord_notify_webhook_url").unwrap();
    assert_eq!(got_hook.as_deref(), Some(hook));
    let app = owner.app_settings_with_policy(POLICY).unwrap();
    let pat_out = app
        .read(cred(session), Key::GithubPat, cancel, WAIT)
        .unwrap();
    assert_eq!(pat_out, AppOutcome::Value(Some(pat.into())));
    let notif = owner.notifications(POLICY).unwrap();
    let url = notif
        .discord_webhook_url(cred(session), cancel, WAIT)
        .unwrap();
    assert_eq!(url.as_deref(), Some(hook));
}

#[cfg(unix)]
fn assert_private_modes(root: &Path) {
    use std::os::unix::fs::MetadataExt;
    let dir = root.join(SECRETS_DIR);
    let dmode = std::fs::symlink_metadata(&dir).unwrap().mode() & 0o777;
    let fmode = std::fs::symlink_metadata(dir.join(SECRETS_FILE))
        .unwrap()
        .mode()
        & 0o777;
    assert_eq!((dmode, fmode), (0o700, 0o600));
}

#[cfg(not(unix))]
fn assert_private_modes(_root: &Path) {}

#[test]
fn migrate_stored_secrets_moves_sqlite_rows_idempotently_and_preserves_consumers() {
    let (_install, root) = marked_install();
    let cancel = Arc::new(AtomicBool::new(false));
    let owner = open_marked(&root);
    assert!(!root.join(SECRETS_DIR).exists());
    let session = auth(&owner, true, &cancel);
    owner.shutdown().unwrap();

    let pat = "SYNTHETIC_MIGRATE_GITHUB_PAT_01";
    let hook = "https://discord.com/api/webhooks/777/SYNTHETIC_MIGRATE_DISCORD_01";
    seed_app_settings(
        &root,
        &[
            ("default", "github_pat", pat),
            ("default", "discord_notify_webhook_url", hook),
            ("default", "discord_notify_on_sync", "1"),
            ("empty-tenant", "github_pat", ""),
        ],
    );

    let owner = open_marked(&root);
    assert!(!root.join(SECRETS_DIR).exists());
    assert_eq!(
        report_tuple(owner.migrate_stored_secrets().unwrap()),
        (2, 0, 1)
    );
    assert_eq!(
        report_tuple(owner.migrate_stored_secrets().unwrap()),
        (0, 0, 0)
    );
    assert_private_modes(&root);
    assert_no_sqlite_secrets(&root, &[pat, hook]);
    assert_eq!(
        owner
            .secret_store()
            .get("empty-tenant", "github_pat")
            .unwrap(),
        None
    );
    assert_secrets_readable(&owner, &session, pat, hook, &cancel);

    let app = owner.app_settings_with_policy(POLICY).unwrap();
    assert_eq!(
        app.read(cred(&session), Key::DiscordNotify, &cancel, WAIT)
            .unwrap(),
        AppOutcome::DiscordNotify([Some(hook.into()), None, Some("1".into()), None])
    );

    let notif = owner.notifications(POLICY).unwrap();
    let nset = NotificationSettings {
        enabled: true,
        allow_private_targets: false,
    };
    notif
        .set_settings(cred(&session), nset, &cancel, WAIT)
        .unwrap();
    let enq = notif
        .enqueue_event(
            cred(&session),
            "evt-1".into(),
            "source.synced".into(),
            "{}".into(),
            &cancel,
            WAIT,
        )
        .unwrap();
    assert_eq!(enq, EnqueueResult::Enqueued { created: 1 });
    let claimed = notif.claim_next_pending(&cancel, WAIT).unwrap().unwrap();
    assert!(matches!(claimed.target, ClaimedTarget::Discord { ref url } if url == hook));

    let cat_cred = catalog::Credentials::Session(Secret::new(session.clone()));
    let cat = owner.source_catalog_with_policy(cat_cred, POLICY).unwrap();
    let src = catalog::CreateSource {
        name: "MigratedKit".into(),
        url: Some("https://github.com/example/kit".into()),
        source_kind: Some("github".into()),
        ..Default::default()
    };
    let catalog::Outcome::Source(Some(source)) = cat
        .execute(catalog::Request::Create { source: src })
        .unwrap()
    else {
        panic!("expected github source");
    };
    let payload = Payload::Sync {
        project_ids: Some(vec![source.id as u64]),
    };
    let op = UserOperation::Enqueue {
        key: "sync-kit".into(),
        payload_version: 1,
        payload,
    };
    let jobs = owner.jobs(POLICY).unwrap();
    jobs.submit(JobCred::Session(Secret::new(session)), op, &cancel, WAIT)
        .unwrap()
        .receive()
        .unwrap();
    let adm = WorkerAdmission {
        kinds: vec![(JobKind::Sync, 1)],
        total: 1,
        per_resource: 1,
        lease_seconds: 60,
    };
    let worker = owner.job_worker_with_policy(POLICY, adm).unwrap();
    let mut lease = worker.claim_kind(JobKind::Sync).unwrap().unwrap().lease;
    worker.open_source_sync(&lease).unwrap();
    let NextSyncTarget::Github(target) = worker.claim_next_source_sync_target(&mut lease).unwrap()
    else {
        panic!("expected github sync target");
    };
    assert_eq!(target.token(), Some(pat));
    drop(target);
    owner.shutdown().unwrap();
}

#[test]
fn empty_only_migration_does_not_create_secret_directory() {
    let (_install, root) = marked_install();
    open_marked(&root).shutdown().unwrap();
    seed_app_settings(&root, &[("default", "github_pat", "")]);

    let owner = open_marked(&root);
    assert_eq!(
        report_tuple(owner.migrate_stored_secrets().unwrap()),
        (0, 0, 1)
    );
    assert!(!root.join(SECRETS_DIR).exists());
    assert_no_sqlite_secrets(&root, &[]);
    owner.shutdown().unwrap();
}

#[test]
fn app_settings_secrets_stay_out_of_sqlite_and_backups_and_survive_restore_without_overwrite() {
    let (_install, root) = marked_install();
    let cancel = Arc::new(AtomicBool::new(false));
    let owner = open_marked(&root);
    let session = auth(&owner, true, &cancel);
    let settings = owner.app_settings_with_policy(POLICY).unwrap();

    let pat = "SYNTHETIC_APP_WRITE_GITHUB_PAT_02";
    let hook = "https://discord.com/api/webhooks/888/SYNTHETIC_APP_WRITE_DISCORD_02";
    settings
        .write(
            cred(&session),
            AppWrite::GithubPat(pat.into()),
            &cancel,
            WAIT,
        )
        .unwrap();
    let vals = [
        Some(hook.into()),
        Some("0".into()),
        Some("1".into()),
        Some("1".into()),
    ];
    settings
        .write(cred(&session), AppWrite::DiscordNotify(vals), &cancel, WAIT)
        .unwrap();

    assert_no_sqlite_secrets(&root, &[pat, hook]);
    let reader = owner.client().reader(WAIT).unwrap();
    assert_eq!(
        reader.snapshot("default", "github_pat").unwrap(),
        SettingSnapshot::Missing
    );
    assert_eq!(
        reader
            .snapshot("default", "discord_notify_webhook_url")
            .unwrap(),
        SettingSnapshot::Missing
    );
    drop(reader);

    let backup = owner
        .installation()
        .unwrap()
        .export_backup("3.9.0")
        .unwrap();
    let mut tar_bytes = Vec::new();
    GzDecoder::new(std::fs::File::open(&backup.path).unwrap())
        .read_to_end(&mut tar_bytes)
        .unwrap();
    for entry in tar::Archive::new(std::io::Cursor::new(tar_bytes.as_slice()))
        .entries()
        .unwrap()
    {
        let p = String::from_utf8_lossy(entry.unwrap().path_bytes().as_ref()).into_owned();
        assert!(
            !p.contains(SECRETS_DIR) && !p.contains(SECRETS_FILE),
            "unexpected entry {p}"
        );
    }
    for secret in [pat, hook] {
        assert!(
            !tar_bytes
                .windows(secret.len())
                .any(|w| w == secret.as_bytes())
        );
    }

    let archive_bytes = std::fs::read(&backup.path).unwrap();
    let installation = owner.installation().unwrap();
    let mut upload = installation
        .begin_upload(archive_bytes.len() as u64)
        .unwrap();
    upload.write(&archive_bytes).unwrap();
    let staged = installation.stage(upload).unwrap();
    installation
        .activate(&staged.restore_id, CONFIRMATION)
        .unwrap();
    drop(backup);

    let restored_session = auth(&owner, false, &cancel);
    assert_secrets_readable(&owner, &restored_session, pat, hook, &cancel);
    assert_private_modes(&root);

    owner.shutdown().unwrap();
    seed_app_settings(
        &root,
        &[
            ("default", "github_pat", "STALE_BACKUP_PAT"),
            (
                "default",
                "discord_notify_webhook_url",
                "https://discord.com/api/webhooks/1/STALE_HOOK",
            ),
            ("tenant-b", "github_pat", ""),
        ],
    );

    let owner = open_marked(&root);
    assert_eq!(
        report_tuple(owner.migrate_stored_secrets().unwrap()),
        (0, 2, 1)
    );
    assert_no_sqlite_secrets(&root, &[pat, hook, "STALE_BACKUP_PAT", "STALE_HOOK"]);
    let session_after = auth(&owner, false, &cancel);
    assert_secrets_readable(&owner, &session_after, pat, hook, &cancel);
    owner.shutdown().unwrap();
}
