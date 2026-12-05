//! GRE-2165 (`desktop_rebuild`): end-to-end `InstallationClient::export_backup`
//! secret scrubbing and restore verification into a fresh Rust-owned installation.

use flate2::read::GzDecoder;
use pp_storage::{
    Limits, SettingSnapshot, WriterFailure, WriterOwner, archive,
    auth::{
        AuthFailure, AuthPolicy, FirstUserTenant, Outcome as AuthOutcome, RegistrationPolicy,
        Request as AuthRequest, Secret, SessionTenantPolicy,
    },
    ownership_marker::WriterGate,
    printer_setup::{PrinterSetupError, ServiceKind},
    read_model::Credential,
    restore::CONFIRMATION,
};
use pp_testkit::{Installation, MarkerState, Spec};
use rusqlite::Connection;
use serde_json::json;
use std::{
    io::Read,
    path::Path,
    sync::{Arc, atomic::AtomicBool},
    time::Duration,
};

const WAIT: Duration = Duration::from_secs(5);
const OWNER_EMAIL: &str = "owner@example.test";
const OWNER_PASSWORD: &str = "SecretOwnerPassword!123";

const DESKTOP_POLICY: AuthPolicy = AuthPolicy {
    registration: RegistrationPolicy::FirstAccountOnly,
    first_user: FirstUserTenant::NewUser,
    session_tenant: SessionTenantPolicy::SingleAccountDefault,
};

const SENTINELS: &[&str] = &[
    "SENTINEL_RESTORE_GITHUB_PAT",
    "SENTINEL_RESTORE_DISCORD_WEBHOOK",
    "SENTINEL_RESTORE_INT_WH_URL",
    "SENTINEL_RESTORE_INT_WH_SECRET",
    "SENTINEL_RESTORE_LEGACY_KEY",
    "SENTINEL_RESTORE_MOON_URL_PASS",
    "SENTINEL_RESTORE_MOON_URL_QUERY",
    "SENTINEL_RESTORE_MOON_KEY",
    "SENTINEL_RESTORE_PRUSA_PW",
    "SENTINEL_RESTORE_SPOOLMAN_KEY",
    "SENTINEL_RESTORE_BAMBU_PASS",
    "SENTINEL_RESTORE_BAMBU_ACCESS",
    "SENTINEL_RESTORE_HA_TOKEN",
    "SENTINEL_RESTORE_HA_WH_ID",
    "SENTINEL_RESTORE_AI_KEY",
    "SENTINEL_RESTORE_AI_SEARCH_KEY",
    "SENTINEL_RESTORE_SLICER_TOKEN",
    "SENTINEL_RESTORE_NOTIF_WH_URL",
    "SENTINEL_RESTORE_NOTIF_WH_SECRET",
    "SENTINEL_RESTORE_PLAN_SHARE_TOKEN",
];

fn open_marked(root: &Path) -> WriterOwner {
    WriterOwner::open_with_gate(root, Limits::default(), WriterGate::SwitchOn)
        .unwrap()
        .0
}

fn decompress_tar_and_db(archive_path: &Path) -> (Vec<u8>, Vec<u8>) {
    let mut decoder = GzDecoder::new(std::fs::File::open(archive_path).unwrap());
    let mut tar_bytes = Vec::new();
    decoder.read_to_end(&mut tar_bytes).unwrap();

    let mut reader = tar::Archive::new(std::io::Cursor::new(tar_bytes.as_slice()));
    let mut db_bytes = None;
    for entry in reader.entries().unwrap() {
        let mut entry = entry.unwrap();
        if entry.path_bytes().as_ref() == archive::DATABASE_FILE.as_bytes() {
            let mut buf = Vec::new();
            entry.read_to_end(&mut buf).unwrap();
            db_bytes = Some(buf);
            break;
        }
    }
    (tar_bytes, db_bytes.expect("print-partner.db in archive"))
}

fn assert_no_needle(haystack: &[u8], needle: &str, label: &str) {
    let bytes = needle.as_bytes();
    assert!(
        !haystack.windows(bytes.len()).any(|w| w == bytes),
        "secret {needle} leaked in {label}"
    );
}

#[test]
fn export_backup_scrubs_secrets_and_restores_cleanly_into_fresh_installation() {
    let source = Installation::create(Spec {
        marker: MarkerState::Valid,
        ..Spec::default()
    })
    .unwrap();
    let source_root = source.path().canonicalize().unwrap();
    let owner = open_marked(&source_root);
    let cancel = Arc::new(AtomicBool::new(false));
    let auth = owner.auth_with_policy(DESKTOP_POLICY).unwrap();

    // Register owner account (creates users row + active session), create API key,
    // and create password reset token.
    let AuthOutcome::Session {
        token: session_token,
        ..
    } = auth
        .submit(
            AuthRequest::Register {
                email: OWNER_EMAIL.into(),
                display_name: "Owner".into(),
                password: Secret::new(OWNER_PASSWORD.into()),
            },
            cancel.clone(),
            WAIT,
        )
        .unwrap()
        .recv()
        .unwrap()
        .unwrap()
    else {
        panic!("expected session from register");
    };

    let AuthOutcome::KeyCreated {
        key: raw_api_key, ..
    } = auth
        .submit(
            AuthRequest::CreateKey {
                session: Secret::new(session_token.expose().to_owned()),
            },
            cancel.clone(),
            WAIT,
        )
        .unwrap()
        .recv()
        .unwrap()
        .unwrap()
    else {
        panic!("expected key from create_key");
    };

    let AuthOutcome::ResetToken(Some(reset_token)) = auth
        .submit(
            AuthRequest::RequestReset {
                email: OWNER_EMAIL.into(),
            },
            cancel.clone(),
            WAIT,
        )
        .unwrap()
        .recv()
        .unwrap()
        .unwrap()
    else {
        panic!("expected reset token");
    };

    // Seed remaining secret tables/settings + all 7 integration kinds + non-secret data.
    owner.shutdown().unwrap();
    {
        let db = Connection::open(source_root.join(archive::DATABASE_FILE)).unwrap();
        let integrations = json!([
            {
                "id": "moon-1",
                "type": "moonraker",
                "name": "Voron",
                "config": {
                    "base_url": "http://u:SENTINEL_RESTORE_MOON_URL_PASS@moon.invalid:7125/?api_key=SENTINEL_RESTORE_MOON_URL_QUERY",
                    "api_key": "SENTINEL_RESTORE_MOON_KEY",
                    "enabled": true
                },
                "created_at": "2026-10-02T00:00:00.000Z",
                "updated_at": "2026-10-02T00:00:00.000Z"
            },
            {
                "id": "prusa-1",
                "type": "prusalink",
                "name": "MK4",
                "config": {
                    "base_url": "https://mk4.invalid",
                    "username": "maker",
                    "password": "SENTINEL_RESTORE_PRUSA_PW",
                    "enabled": true
                },
                "created_at": "2026-10-02T00:00:00.000Z",
                "updated_at": "2026-10-02T00:00:00.000Z"
            },
            {
                "id": "spool-1",
                "type": "spoolman",
                "name": "Spoolman",
                "config": {
                    "base_url": "http://spool.invalid:7912",
                    "api_key": "SENTINEL_RESTORE_SPOOLMAN_KEY",
                    "enabled": true
                },
                "created_at": "2026-10-02T00:00:00.000Z",
                "updated_at": "2026-10-02T00:00:00.000Z"
            },
            {
                "id": "bambu-1",
                "type": "bambu",
                "name": "H2D",
                "config": {
                    "host": "mqtts://bblp:SENTINEL_RESTORE_BAMBU_PASS@10.0.0.9:8883",
                    "serial": "01P00A000000001",
                    "access_code": "SENTINEL_RESTORE_BAMBU_ACCESS",
                    "enabled": true
                }
            },
            {
                "id": "ha-1",
                "type": "home_assistant",
                "name": "Home Assistant",
                "config": {
                    "base_url": "https://ha.invalid:8123",
                    "token": "SENTINEL_RESTORE_HA_TOKEN",
                    "webhook_id": "SENTINEL_RESTORE_HA_WH_ID",
                    "enabled": true
                }
            },
            {
                "id": "ai-1",
                "type": "ai_assistant",
                "name": "Assistant",
                "config": {
                    "provider": "openai",
                    "model": "gpt-4o",
                    "api_key": "SENTINEL_RESTORE_AI_KEY",
                    "search_api_key": "SENTINEL_RESTORE_AI_SEARCH_KEY",
                    "enabled": true
                }
            },
            {
                "id": "slicer-1",
                "type": "slicer_sidecar",
                "name": "Slicer",
                "config": {
                    "base_url": "http://slicer.invalid:8000",
                    "token": "SENTINEL_RESTORE_SLICER_TOKEN",
                    "enabled": true
                }
            }
        ])
        .to_string();

        db.execute(
            "INSERT INTO build_profiles(id, tenant_id, name)
             VALUES(301, 'default', 'Restore Kept Build')",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO projects(id, tenant_id, name, url, source_type, local_path, imported_paths)
             VALUES(401, 'default', 'Restore Kept Source', 'https://example.invalid/repo', 'local', 'repos/kept', '[]')",
            [],
        )
        .unwrap();
        for (key, value) in [
            ("github_pat", "SENTINEL_RESTORE_GITHUB_PAT"),
            (
                "discord_notify_webhook_url",
                "https://discord.com/api/webhooks/9/SENTINEL_RESTORE_DISCORD_WEBHOOK",
            ),
            (
                "integration_webhooks_v1",
                r#"[{"id":"w1","url":"https://hooks.invalid/SENTINEL_RESTORE_INT_WH_URL","secret":"SENTINEL_RESTORE_INT_WH_SECRET"}]"#,
            ),
            ("integrations", integrations.as_str()),
            ("printer.fleet", r#"[{"id":"p1","name":"Kept Printer"}]"#),
            (
                "assistant_chat_history",
                r#"[{"role":"user","content":"Kept chat"}]"#,
            ),
            ("assistant_feedback", r#"[{"id":"fb1","rating":"up"}]"#),
            ("printer.checkoff_links", r#"[]"#),
        ] {
            db.execute(
                "INSERT INTO app_settings(tenant_id, key, value) VALUES('default', ?1, ?2)
                 ON CONFLICT(tenant_id, key) DO UPDATE SET value = excluded.value",
                [key, value],
            )
            .unwrap();
        }
        // Append legacy raw key material alongside the real key in api_keys_v1.
        let existing_keys: String = db
            .query_row(
                "SELECT value FROM app_settings WHERE tenant_id='default' AND key='api_keys_v1'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let mut keys_val: serde_json::Value = serde_json::from_str(&existing_keys).unwrap();
        keys_val.as_array_mut().unwrap().push(json!({
            "id": "legacy_key",
            "keyHash": "SENTINEL_RESTORE_LEGACY_KEY",
            "createdAt": "2026-10-02T00:00:00.000Z",
            "lastUsedAt": null,
            "expiresAt": null,
            "isActive": true
        }));
        db.execute(
            "UPDATE app_settings SET value = ?1 WHERE tenant_id='default' AND key='api_keys_v1'",
            [keys_val.to_string()],
        )
        .unwrap();
        db.execute(
            "INSERT INTO notification_webhooks(id, tenant_id, url, events_json, secret, enabled, created_at, updated_at)
             VALUES('nwh-1', 'default', 'https://notify.invalid/SENTINEL_RESTORE_NOTIF_WH_URL', '[\"job.done\"]', 'SENTINEL_RESTORE_NOTIF_WH_SECRET', 1, '2026-10-02T00:00:00.000Z', '2026-10-02T00:00:00.000Z')",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO plan_shares(id, token, from_user_id, plan_id, plan_name, recipient_email, bundle_json, status, created_at)
             SELECT 'share-1', 'SENTINEL_RESTORE_PLAN_SHARE_TOKEN', id, 301, 'Restore Kept Build', 'a@b.invalid', '{}', 'pending', '2026-10-02T00:00:00.000Z' FROM users LIMIT 1",
            [],
        )
        .unwrap();
    }

    let owner = open_marked(&source_root);
    let client = owner.installation().unwrap();
    let backup = client.export_backup("3.9.0").unwrap();
    let (tar_bytes, db_bytes) = decompress_tar_and_db(&backup.path);
    for sentinel in SENTINELS {
        assert_no_needle(&tar_bytes, sentinel, "export tar");
        assert_no_needle(&db_bytes, sentinel, "export db");
    }
    assert_no_needle(&tar_bytes, raw_api_key.expose(), "export tar (api key)");
    assert_no_needle(&db_bytes, raw_api_key.expose(), "export db (api key)");
    assert_no_needle(&tar_bytes, reset_token.expose(), "export tar (reset token)");
    assert_no_needle(&db_bytes, reset_token.expose(), "export db (reset token)");

    // Live DB must remain untouched after export.
    let live_reader = owner.client().reader(WAIT).unwrap();
    assert!(matches!(
        live_reader.snapshot("default", "github_pat").unwrap(),
        SettingSnapshot::Stored { value } if value == "SENTINEL_RESTORE_GITHUB_PAT"
    ));
    drop(live_reader);

    // Restore scrubbed archive into a fresh installation directory.
    let fresh = Installation::create(Spec {
        marker: MarkerState::Valid,
        ..Spec::default()
    })
    .unwrap();
    let fresh_root = fresh.path().canonicalize().unwrap();
    let fresh_owner = open_marked(&fresh_root);
    let fresh_install = fresh_owner.installation().unwrap();

    let archive_bytes = std::fs::read(&backup.path).unwrap();
    let mut upload = fresh_install
        .begin_upload(archive_bytes.len() as u64)
        .unwrap();
    upload.write(&archive_bytes).unwrap();
    let staged = fresh_install.stage(upload).unwrap();
    fresh_install
        .activate(&staged.restore_id, CONFIRMATION)
        .unwrap();

    // Shut down and reopen via WriterOwner to prove restart recovery on scrubbed DB.
    fresh_owner.shutdown().unwrap();
    let fresh_owner = open_marked(&fresh_root);

    // Prior session and API key must NOT survive restore.
    let setup = fresh_owner.printer_setup(DESKTOP_POLICY).unwrap();
    let old_cred = Credential::Session(Secret::new(session_token.expose().to_owned()));
    assert!(matches!(
        setup.list_integrations(old_cred, &cancel, WAIT),
        Err(PrinterSetupError::Writer(WriterFailure::Auth(
            AuthFailure::SessionRequired
        )))
    ));

    let fresh_auth = fresh_owner.auth_with_policy(DESKTOP_POLICY).unwrap();
    let key_lookup = fresh_auth
        .submit(
            AuthRequest::ResolveKey {
                tenant_id: "default".into(),
                key: Secret::new(raw_api_key.expose().to_owned()),
            },
            cancel.clone(),
            WAIT,
        )
        .unwrap()
        .recv()
        .unwrap()
        .unwrap();
    assert!(matches!(
        key_lookup,
        AuthOutcome::KeyResolved {
            principal: None,
            ..
        }
    ));

    // User account survives restore and can sign in again.
    let AuthOutcome::Session {
        token: restored_session,
        ..
    } = fresh_auth
        .submit(
            AuthRequest::Login {
                email: OWNER_EMAIL.into(),
                password: Secret::new(OWNER_PASSWORD.into()),
            },
            cancel.clone(),
            WAIT,
        )
        .unwrap()
        .recv()
        .unwrap()
        .unwrap()
    else {
        panic!("expected login session on restored DB");
    };

    let summaries = setup
        .list_integrations(
            Credential::Session(Secret::new(restored_session.expose().to_owned())),
            &cancel,
            WAIT,
        )
        .unwrap();
    let expected_kinds = [
        (
            "moon-1",
            ServiceKind::Moonraker,
            Some("http://moon.invalid:7125/"),
            None,
        ),
        (
            "prusa-1",
            ServiceKind::Prusalink,
            Some("https://mk4.invalid"),
            Some("maker"),
        ),
        (
            "spool-1",
            ServiceKind::Spoolman,
            Some("http://spool.invalid:7912"),
            None,
        ),
        ("bambu-1", ServiceKind::Bambu, None, None),
        ("ha-1", ServiceKind::HomeAssistant, None, None),
        ("ai-1", ServiceKind::AiAssistant, None, None),
        ("slicer-1", ServiceKind::SlicerSidecar, None, None),
    ];
    assert_eq!(summaries.len(), expected_kinds.len());
    for (summary, (id, kind, base_url, username)) in summaries.iter().zip(expected_kinds) {
        assert_eq!(summary.id, id);
        assert_eq!(summary.kind, kind);
        assert_eq!(summary.base_url.as_deref(), base_url);
        assert_eq!(summary.username.as_deref(), username);
        assert!(!summary.has_api_key, "{id} should have no api key");
        assert!(!summary.has_password, "{id} should have no password");
    }

    // Non-secret settings and tables survived restore intact.
    let fresh_reader = fresh_owner.client().reader(WAIT).unwrap();
    assert_eq!(
        fresh_reader.snapshot("default", "printer.fleet").unwrap(),
        SettingSnapshot::Stored {
            value: r#"[{"id":"p1","name":"Kept Printer"}]"#.into()
        }
    );
    assert_eq!(
        fresh_reader
            .snapshot("default", "assistant_chat_history")
            .unwrap(),
        SettingSnapshot::Stored {
            value: r#"[{"role":"user","content":"Kept chat"}]"#.into()
        }
    );
    drop(fresh_reader);
    fresh_owner.shutdown().unwrap();
    owner.shutdown().unwrap();

    let restored_db = Connection::open(fresh_root.join(archive::DATABASE_FILE)).unwrap();
    let build_name: String = restored_db
        .query_row(
            "SELECT name FROM build_profiles WHERE id = 301",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(build_name, "Restore Kept Build");
    let source_name: String = restored_db
        .query_row("SELECT name FROM projects WHERE id = 401", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(source_name, "Restore Kept Source");
}

#[test]
fn export_backup_fails_closed_on_corrupt_integrations_json() {
    let source = Installation::create(Spec {
        marker: MarkerState::Valid,
        ..Spec::default()
    })
    .unwrap();
    let root = source.path().canonicalize().unwrap();
    let owner = open_marked(&root);
    owner.shutdown().unwrap();

    let db = Connection::open(root.join(archive::DATABASE_FILE)).unwrap();
    db.execute(
        "INSERT INTO app_settings(tenant_id, key, value) VALUES('default', 'integrations', '{broken-json-SENTINEL_NO_PUBLISH')",
        [],
    )
    .unwrap();
    drop(db);

    let owner = open_marked(&root);
    let client = owner.installation().unwrap();
    let err = client.export_backup("3.9.0").err().unwrap();
    assert!(!err.to_string().contains("SENTINEL_NO_PUBLISH"), "{err}");

    let exports: Vec<_> = std::fs::read_dir(root.join("backups"))
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().starts_with("export-"))
        .collect();
    assert!(exports.is_empty(), "failed export left folder behind");
    owner.shutdown().unwrap();
}
