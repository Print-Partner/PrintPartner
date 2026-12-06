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
    filaments::{Outcome as FilamentOutcome, Request as FilamentRequest},
    jobs::{Credential as JobCred, JobKind, Payload, UserOperation, WorkerAdmission},
    notifications::{
        ClaimedTarget, DeliveryEnd, EnqueueResult, NewWebhook, Settings as NotificationSettings,
    },
    ownership_marker::WriterGate,
    printer_hosts,
    printer_setup::{IntegrationPatch, NewIntegration, ServiceKind},
    read_model::Credential,
    restore::CONFIRMATION,
    secret_store::{SECRETS_DIR, SECRETS_FILE, SecretMigrationReport},
    source_sync::NextSyncTarget,
    spoolman_deductions::SendWork,
};
use pp_testkit::{Installation, MarkerState, Spec};
use rusqlite::Connection;
use serde_json::json;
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

fn sec(owner: &WriterOwner, key: &str) -> Option<String> {
    owner.secret_store().get("default", key).unwrap()
}

#[test]
fn slice2b_migrates_all_integrations_and_webhook_secrets_idempotently() {
    let (_install, root) = marked_install();
    let cancel = Arc::new(AtomicBool::new(false));
    let owner = open_marked(&root);
    let _ = auth(&owner, true, &cancel);
    let _ = owner.spoolman_deductions(POLICY).unwrap();
    owner.shutdown().unwrap();

    let ts = "2026-01-01T00:00:00.000Z";
    let hook = "https://discord.com/api/webhooks/778/2B_HOOK";
    let ints = json!([
        {"id": "moon-1", "type": "moonraker", "name": "V", "created_at": ts, "updated_at": ts, "config": {"base_url": "http://moon.invalid:7125", "enabled": true, "api_key": "2B_MOON"}},
        {"id": "spool-1", "type": "spoolman", "name": "S", "created_at": ts, "updated_at": ts, "config": {"base_url": "http://spool.invalid:7912", "enabled": true, "apiKey": "2B_SPOOL"}},
        {"id": "prusa-1", "type": "prusalink", "name": "M", "created_at": ts, "updated_at": ts, "config": {"base_url": "http://prusa.invalid", "enabled": true, "username": "m", "password": "2B_PRUSA"}},
        {"id": "bambu-1", "type": "bambu", "name": "H", "config": {"host": "10.0.0.9", "serial": "FX01", "access_code": "2B_BAMBU", "enabled": true}},
        {"id": "ha-1", "type": "home_assistant", "name": "HA", "config": {"base_url": "http://ha.invalid:8123", "token": "2B_HA", "webhook_id": "pp_kept_wh", "enabled": true}},
        {"id": "legacy-1", "type": "moonraker", "name": "L", "created_at": ts, "updated_at": ts, "config": {"base_url": "http://u:2B_URLPW@192.168.1.5:7125/?api_key=2B_URLQK#x", "enabled": false, "legacy": {"token": "2B_NEST"}}},
        {"id": "empty-1", "type": "moonraker", "name": "E", "created_at": ts, "updated_at": ts, "config": {"base_url": "http://e.invalid:7125", "enabled": false, "api_key": "   "}}
    ]).to_string();
    let settings = [
        ("default", "github_pat", "2B_PAT"),
        ("default", "discord_notify_webhook_url", hook),
        ("default", "discord_notify_on_sync", "1"),
        ("default", "integrations", &ints),
        ("default", "default_spoolman_integration_id", "spool-1"),
        ("default", "feature_toggles", "{\"spoolman\":true}"),
    ];
    seed_app_settings(&root, &settings);
    let db = Connection::open(root.join(archive::DATABASE_FILE)).unwrap();
    let sql = format!(
        "INSERT INTO notification_webhooks(id,tenant_id,url,events_json,secret,enabled,created_at,updated_at) VALUES \
         ('wh-1','default','https://hook.invalid/e','[\"job.done\"]','2B_WH',1,'{ts}','{ts}'),\
         ('wh-empty','default','https://hook.invalid/empty','[\"job.done\"]','',1,'{ts}','{ts}'),\
         ('wh-null','default','https://hook.invalid/null','[\"job.done\"]',NULL,1,'{ts}','{ts}');\
         INSERT INTO build_profiles(id,tenant_id,name) VALUES(1,'default','Kit');\
         INSERT INTO spoolman_deductions(id,tenant_id,burst,link_id,profile_id,state,units,integration_id,spool_id,grams,grams_basis,created_at,updated_at) \
         VALUES(10,'default','b1','link-1',1,'pending',1,'spool-1',42,12.5,'measured','{ts}','{ts}');"
    );
    db.execute_batch(&sql).unwrap();

    let owner = open_marked(&root);
    assert!(!root.join(SECRETS_DIR).exists());
    let r1 = report_tuple(owner.migrate_stored_secrets().unwrap());
    let r2 = report_tuple(owner.migrate_stored_secrets().unwrap());
    assert_eq!((r1, r2), ((10, 0, 2), (0, 0, 0)));
    assert_private_modes(&root);
    let secs = "2B_PAT,2B_MOON,2B_SPOOL,2B_PRUSA,2B_BAMBU,2B_HA,2B_URLPW,2B_URLQK,2B_NEST,2B_WH";
    let mut all: Vec<&str> = secs.split(',').collect();
    all.push(hook);
    assert_no_sqlite_secrets(&root, &all);
    let q1 = "SELECT COUNT(*) FROM notification_webhooks WHERE secret IS NOT NULL";
    let q2 = "SELECT value FROM app_settings WHERE tenant_id='default' AND key='integrations'";
    let n: i64 = db.query_row(q1, [], |r| r.get(0)).unwrap();
    let raw: String = db.query_row(q2, [], |r| r.get(0)).unwrap();
    assert!(n == 0 && raw.contains("pp_kept_wh") && raw.contains("http://192.168.1.5:7125/"));
    drop(db);

    owner.shutdown().unwrap();
    let owner = open_marked(&root);
    let sess = auth(&owner, false, &cancel);
    for (k, exp) in [
        ("integration:moon-1:api_key", "2B_MOON"),
        ("integration:spool-1:api_key", "2B_SPOOL"),
        ("integration:prusa-1:password", "2B_PRUSA"),
        ("integration:bambu-1:access_code", "2B_BAMBU"),
        ("integration:ha-1:token", "2B_HA"),
        ("integration:legacy-1:path:legacy:token", "2B_NEST"),
        ("notification_webhook:wh-1:secret", "2B_WH"),
    ] {
        assert_eq!(sec(&owner, k).as_deref(), Some(exp), "{k}");
    }
    let u = sec(&owner, "integration:legacy-1:url:base_url").unwrap();
    assert!(u.contains("2B_URLPW") && u.contains("2B_URLQK"));

    let ps = owner.printer_setup(POLICY).unwrap();
    let listed = ps.list_integrations(cred(&sess), &cancel, WAIT).unwrap();
    let row = |id: &str| listed.iter().find(|i| i.id == id).unwrap();
    assert!(row("moon-1").has_api_key && !row("moon-1").has_password);
    assert!(row("spool-1").has_api_key && row("prusa-1").has_password);
    assert_eq!(
        row("legacy-1").base_url.as_deref(),
        Some("http://192.168.1.5:7125/")
    );
    let cl = owner.client();
    let w = printer_hosts::read(&cl, WAIT).unwrap().unwrap();
    let bc = printer_hosts::integration_config(&cl, WAIT, "bambu-1")
        .unwrap()
        .unwrap();
    let (mk, pk) = (
        w.moonraker
            .iter()
            .find(|h| h.id == "moon-1")
            .unwrap()
            .api_key
            .as_deref(),
        w.prusalink[0].password.as_deref(),
    );
    assert!(mk == Some("2B_MOON") && pk == Some("2B_PRUSA"));
    assert!(bc["access_code"] == "2B_BAMBU" && w.bambu[0].config["access_code"] == "2B_BAMBU");

    let c = || cred(&sess);
    let sw = owner
        .spoolman_deductions(POLICY)
        .unwrap()
        .next_send(&cancel, WAIT)
        .unwrap();
    let ok_sw = matches!(sw, SendWork::Ready { integration: s, .. } if s.api_key.as_deref() == Some("2B_SPOOL"));
    let fil = owner.filaments_with_policy(POLICY).unwrap();
    let fo = fil
        .submit(c(), FilamentRequest::Catalog(Default::default()), WAIT)
        .unwrap();
    let ok_fo = matches!(fo, FilamentOutcome::Catalog { integration: Some(v), .. } if v["config"]["api_key"] == "2B_SPOOL");
    assert!(ok_sw && ok_fo);

    let notif = owner.notifications(POLICY).unwrap();
    let (ev, ty, py) = ("e2b".into(), "job.done".into(), "{}".into());
    notif
        .set_settings(
            c(),
            NotificationSettings {
                enabled: true,
                allow_private_targets: true,
            },
            &cancel,
            WAIT,
        )
        .unwrap();
    let hooks = notif.list_webhooks(c(), &cancel, WAIT).unwrap();
    assert!(hooks.len() == 3 && hooks.iter().all(|h| h.has_secret == (h.id == "wh-1")));
    let enq = notif.enqueue_event(c(), ev, ty, py, &cancel, WAIT).unwrap();
    assert!(matches!(enq, EnqueueResult::Enqueued { created } if created >= 4));
    let mut got = Vec::new();
    while let Some(d) = notif.claim_next_pending(&cancel, WAIT).unwrap() {
        got.push(d.target);
        notif
            .finish_delivery(d.id, DeliveryEnd::Delivered, &cancel, WAIT)
            .unwrap();
    }
    let has_wh = got.iter().any(
        |t| matches!(t, ClaimedTarget::Webhook { secret: Some(s), .. } if s.expose() == "2B_WH"),
    );
    let has_ha = got.iter().any(
        |t| matches!(t, ClaimedTarget::HomeAssistant { webhook_id: w, .. } if w == "pp_kept_wh"),
    );
    assert!(has_wh && has_ha);
    owner.shutdown().unwrap();
}

#[test]
fn slice2b_crud_backup_and_restore_preserve_local_secrets_without_overwrite() {
    use ServiceKind::{Moonraker, Prusalink};
    let (_install, root) = marked_install();
    let cancel = Arc::new(AtomicBool::new(false));
    let owner = open_marked(&root);
    let sess = auth(&owner, true, &cancel);
    let c = || cred(&sess);
    let setup = owner.printer_setup(POLICY).unwrap();
    let add = |k, u: &str, a: Option<&str>, p: Option<&str>| {
        let s = |v: &str| Secret::new(v.into());
        let u_name = p.map(|_| "m".into());
        let r = NewIntegration {
            kind: k,
            name: "H".into(),
            base_url: u.into(),
            enabled: true,
            username: u_name,
            api_key: a.map(s),
            password: p.map(s),
        };
        setup.create_integration(c(), r, &cancel, WAIT).unwrap()
    };
    let moon = add(Moonraker, "http://m.invalid:7125", Some("LOC_MOON_1"), None);
    let prusa = add(Prusalink, "http://p.invalid", None, Some("BK_PRUSA_PW"));
    let notif = owner.notifications(POLICY).unwrap();
    let hook = |u: &str, s: &str| {
        let sec_val = Some(Secret::new(s.into()));
        let r = NewWebhook {
            url: u.into(),
            events: vec!["job.done".into()],
            secret: sec_val,
        };
        notif.create_webhook(c(), r, &cancel, WAIT).unwrap()
    };
    let wh = hook("https://h.invalid/live", "LOC_WH_1");
    assert!(moon.has_api_key && prusa.has_password && wh.has_secret);
    assert_no_sqlite_secrets(&root, &["LOC_MOON_1", "BK_PRUSA_PW", "LOC_WH_1"]);
    let tmp = hook("https://h.invalid/tmp", "TMP_WH");
    let tk = format!("notification_webhook:{}:secret", tmp.id);
    notif.delete_webhook(c(), tmp.id, &cancel, WAIT).unwrap();
    assert_eq!(sec(&owner, &tk), None);

    let inst = owner.installation().unwrap();
    let bk = inst.export_backup("3.9.0").unwrap();
    let bytes = std::fs::read(&bk.path).unwrap();
    let mut tar = Vec::new();
    GzDecoder::new(bytes.as_slice())
        .read_to_end(&mut tar)
        .unwrap();
    for s in ["LOC_MOON_1", "BK_PRUSA_PW", "LOC_WH_1"] {
        assert!(!tar.windows(s.len()).any(|w| w == s.as_bytes()));
    }
    drop(bk);
    let key = Some(Some(Secret::new("NEW_MOON_2".into())));
    let patch = IntegrationPatch {
        api_key: key,
        ..Default::default()
    };
    setup
        .update_integration(c(), moon.id.clone(), patch, &cancel, WAIT)
        .unwrap();
    let mk = format!("integration:{}:api_key", moon.id);
    let pk = format!("integration:{}:password", prusa.id);
    let wk = format!("notification_webhook:{}:secret", wh.id);
    owner.secret_store().delete("default", &pk).unwrap();
    let mut up = inst.begin_upload(bytes.len() as u64).unwrap();
    up.write(&bytes).unwrap();
    let staged = inst.stage(up).unwrap();
    inst.activate(&staged.restore_id, CONFIRMATION).unwrap();

    let sess2 = auth(&owner, false, &cancel);
    let c2 = || cred(&sess2);
    let listed = setup.list_integrations(c2(), &cancel, WAIT).unwrap();
    let has = |id: &str| listed.iter().find(|i| i.id == id).unwrap();
    assert!(has(&moon.id).has_api_key && !has(&prusa.id).has_password);
    assert_eq!(sec(&owner, &mk).as_deref(), Some("NEW_MOON_2"));
    assert!(notif.list_webhooks(c2(), &cancel, WAIT).unwrap().is_empty());
    assert_eq!(sec(&owner, &wk).as_deref(), Some("LOC_WH_1"));

    setup
        .delete_integration(c2(), moon.id, &cancel, WAIT)
        .unwrap();
    assert_eq!(sec(&owner, &mk), None);
    owner.secret_store().set("default", &pk, "KEEP_PW").unwrap();
    owner.shutdown().unwrap();
    let cfg = json!({"base_url": "http://p.invalid", "enabled": true, "username": "m", "password": "STALE_PW"});
    let stale =
        json!([{"id": prusa.id, "type": "prusalink", "name": "H", "config": cfg}]).to_string();
    let q = "UPDATE app_settings SET value=?1 WHERE tenant_id='default' AND key='integrations'";
    Connection::open(root.join(archive::DATABASE_FILE))
        .unwrap()
        .execute(q, [stale])
        .unwrap();
    let owner = open_marked(&root);
    let r = report_tuple(owner.migrate_stored_secrets().unwrap());
    assert_eq!(r, (0, 1, 0));
    assert_no_sqlite_secrets(&root, &["STALE_PW"]);
    assert_eq!(sec(&owner, &pk).as_deref(), Some("KEEP_PW"));
    owner.shutdown().unwrap();
}
