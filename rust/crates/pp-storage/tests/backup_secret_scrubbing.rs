//! GRE-2165: backup archives scrub all plaintext secrets, credentialed URL parts,
//! and ephemeral auth/webhook/share tables without mutating the live database.
//! Compiles and runs identically under default features (`desktop_rebuild`) and
//! `--no-default-features`.

use flate2::read::GzDecoder;
use pp_storage::{
    Limits, SettingSnapshot, WriterOwner,
    archive::{self, MetadataScope, Request, Scope},
};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::{io::Read, path::Path, time::Duration};

#[path = "common/scratch.rs"]
mod scratch;
use scratch::Scratch;

const SENTINELS: &[&str] = &[
    "SENTINEL_GITHUB_PAT_012345",
    "SENTINEL_DISCORD_WEBHOOK_URL_999",
    "SENTINEL_INT_WEBHOOK_URL_ABC",
    "SENTINEL_INT_WEBHOOK_SECRET_DEF",
    "SENTINEL_API_KEY_HASHED_DIGEST",
    "SENTINEL_LEGACY_RAW_API_KEY",
    "SENTINEL_MOON_URL_PASS",
    "SENTINEL_MOON_QUERY_API_KEY",
    "SENTINEL_MOON_FRAGMENT_SECRET",
    "SENTINEL_MOON_API_KEY",
    "SENTINEL_PRUSA_PASSWORD",
    "SENTINEL_SPOOLMAN_API_KEY",
    "SENTINEL_BAMBU_MQTT_PASS",
    "SENTINEL_BAMBU_QUERY_TOKEN",
    "SENTINEL_BAMBU_FRAG",
    "SENTINEL_BAMBU_ACCESS_CODE",
    "SENTINEL_HA_TOKEN",
    "SENTINEL_HA_WEBHOOK_ID",
    "SENTINEL_AI_API_KEY",
    "SENTINEL_AI_SEARCH_KEY",
    "SENTINEL_SLICER_URL_PW",
    "SENTINEL_SLICER_QUERY_SECRET",
    "SENTINEL_SLICER_WEBHOOK_SECRET",
    "SENTINEL_SLICER_CLIENT_SECRET",
    "SENTINEL_SLICER_REFRESH_TOKEN",
    "SENTINEL_SLICER_PRIVATE_KEY",
    "SENTINEL_SLICER_AUTH",
    "SENTINEL_SLICER_COOKIE",
    "SENTINEL_SLICER_PAT",
    "SENTINEL_SLICER_BEARER",
    "SENTINEL_SLICER_CREDENTIAL",
    "SENTINEL_SLICER_CREDENTIALS",
    "SENTINEL_SLICER_PASSWD",
    "SENTINEL_SLICER_WEBHOOK_URL",
    "SENTINEL_ALT_TENANT_API_KEY",
    "SENTINEL_NOTIF_WEBHOOK_URL",
    "SENTINEL_NOTIF_WEBHOOK_SECRET",
    "SENTINEL_SESSION_ID_TOKEN",
    "SENTINEL_PASSWORD_RESET_TOKEN",
    "SENTINEL_PLAN_SHARE_TOKEN",
    "SENTINEL_PLAN_SHARE_BUNDLE",
];

fn integrations_fixture() -> String {
    json!([
        {
            "id": "moon-1",
            "type": "moonraker",
            "name": "Voron 2.4",
            "config": {
                "base_url": "http://moonuser:SENTINEL_MOON_URL_PASS@moon.invalid:7125/printer?api_key=SENTINEL_MOON_QUERY_API_KEY#SENTINEL_MOON_FRAGMENT_SECRET",
                "api_key": "SENTINEL_MOON_API_KEY",
                "enabled": true
            },
            "created_at": "2026-10-02T00:00:00.000Z",
            "updated_at": "2026-10-02T00:00:00.000Z"
        },
        {
            "id": "prusa-1",
            "type": "prusalink",
            "name": "Prusa MK4",
            "config": {
                "base_url": "https://mk4.invalid:8080/api",
                "username": "maker",
                "password": "SENTINEL_PRUSA_PASSWORD",
                "storage": "usb",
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
                "apiKey": "SENTINEL_SPOOLMAN_API_KEY",
                "enabled": true
            },
            "created_at": "2026-10-02T00:00:00.000Z",
            "updated_at": "2026-10-02T00:00:00.000Z"
        },
        {
            "id": "bambu-1",
            "type": "bambu",
            "name": "X1C",
            "config": {
                "host": "mqtts://bblp:SENTINEL_BAMBU_MQTT_PASS@10.0.0.9:8883/?token=SENTINEL_BAMBU_QUERY_TOKEN#SENTINEL_BAMBU_FRAG",
                "serial": "01P00A000000001",
                "access_code": "SENTINEL_BAMBU_ACCESS_CODE",
                "enabled": true
            }
        },
        {
            "id": "ha-1",
            "type": "home_assistant",
            "name": "Home Assistant",
            "config": {
                "base_url": "https://ha.invalid:8123",
                "token": "SENTINEL_HA_TOKEN",
                "webhook_id": "SENTINEL_HA_WEBHOOK_ID",
                "entity_id": "sensor.printer_state",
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
                "base_url": "https://api.openai.invalid/v1",
                "api_key": "SENTINEL_AI_API_KEY",
                "search_api_key": "SENTINEL_AI_SEARCH_KEY",
                "max_tokens": 4096,
                "daily_token_budget": 100_000,
                "enabled": true
            }
        },
        {
            "id": "slicer-1",
            "type": "slicer_sidecar",
            "name": "Slicer Sidecar",
            "config": {
                "base_url": "ws://u:SENTINEL_SLICER_URL_PW@slicer.invalid:9000/ws?secret=SENTINEL_SLICER_QUERY_SECRET",
                "webhook_secret": "SENTINEL_SLICER_WEBHOOK_SECRET",
                "client_secret": "SENTINEL_SLICER_CLIENT_SECRET",
                "refresh_token": "SENTINEL_SLICER_REFRESH_TOKEN",
                "private_key": "SENTINEL_SLICER_PRIVATE_KEY",
                "authorization": "Bearer SENTINEL_SLICER_AUTH",
                "cookie": "SENTINEL_SLICER_COOKIE",
                "pat": "SENTINEL_SLICER_PAT",
                "bearer": "SENTINEL_SLICER_BEARER",
                "credential": "SENTINEL_SLICER_CREDENTIAL",
                "credentials": "SENTINEL_SLICER_CREDENTIALS",
                "passwd": "SENTINEL_SLICER_PASSWD",
                "webhook_url": "https://hook.invalid/SENTINEL_SLICER_WEBHOOK_URL",
                "enabled": true
            }
        }
    ])
    .to_string()
}

fn seed_all_secrets_and_data(data: &Path) -> WriterOwner {
    let owner = WriterOwner::open(data, Limits::default()).unwrap().0;
    owner.shutdown().unwrap();

    let db = Connection::open(data.join(archive::DATABASE_FILE)).unwrap();
    db.execute_batch(include_str!("../src/notifications/schema.sql"))
        .unwrap();

    let integrations = integrations_fixture();
    let alt_integrations = json!([{
        "id": "alt-moon",
        "type": "moonraker",
        "name": "Alt Moonraker",
        "config": {
            "base_url": "http://alt.invalid:7125",
            "api_key": "SENTINEL_ALT_TENANT_API_KEY",
            "enabled": true
        }
    }])
    .to_string();
    let webhooks_v1 = json!([{
        "id": "wh-1",
        "url": "https://hooks.invalid/SENTINEL_INT_WEBHOOK_URL_ABC",
        "secret": "SENTINEL_INT_WEBHOOK_SECRET_DEF",
        "events": ["job.done"],
        "created_at": "2026-10-02T00:00:00.000Z"
    }])
    .to_string();
    let api_keys_v1 = json!([
        {
            "id": "key_hashed",
            "keyHash": "SENTINEL_API_KEY_HASHED_DIGEST",
            "createdAt": "2026-10-02T00:00:00.000Z",
            "lastUsedAt": null,
            "expiresAt": null,
            "isActive": true
        },
        {
            "id": "key_legacy_raw",
            "keyHash": "SENTINEL_LEGACY_RAW_API_KEY",
            "createdAt": "2026-10-02T00:00:00.000Z",
            "lastUsedAt": null,
            "expiresAt": null,
            "isActive": true
        }
    ])
    .to_string();

    db.execute(
        "INSERT INTO users(id, email, display_name, password_hash, is_admin, created_at)
         VALUES('user-owner', 'owner@example.test', 'Owner', 'PRESERVED_PASSWORD_HASH_ARGON2', 1, '2026-10-02T00:00:00.000Z')",
        [],
    )
    .unwrap();
    db.execute(
        "INSERT INTO build_profiles(id, tenant_id, name)
         VALUES(101, 'default', 'Preserved Build Profile')",
        [],
    )
    .unwrap();
    db.execute(
        "INSERT INTO projects(id, tenant_id, name, url, source_type, local_path, imported_paths)
         VALUES(202, 'default', 'Preserved Source Project', 'https://example.invalid/repo', 'local', 'repos/preserved', '[]')",
        [],
    )
    .unwrap();

    for (tenant, key, value) in [
        ("default", "github_pat", "SENTINEL_GITHUB_PAT_012345"),
        (
            "default",
            "discord_notify_webhook_url",
            "https://discord.com/api/webhooks/1/SENTINEL_DISCORD_WEBHOOK_URL_999",
        ),
        ("default", "integration_webhooks_v1", webhooks_v1.as_str()),
        ("default", "api_keys_v1", api_keys_v1.as_str()),
        ("default", "integrations", integrations.as_str()),
        ("alt-tenant", "integrations", alt_integrations.as_str()),
        (
            "default",
            "printer.fleet",
            r#"[{"id":"p1","name":"Preserved Printer"}]"#,
        ),
        (
            "default",
            "assistant_chat_history",
            r#"[{"role":"user","content":"Preserved chat"}]"#,
        ),
        (
            "default",
            "assistant_feedback",
            r#"[{"id":"fb1","rating":"up"}]"#,
        ),
        ("default", "printer.checkoff_links", r#"[]"#),
        ("default", "date_format", "iso"),
    ] {
        db.execute(
            "INSERT INTO app_settings(tenant_id, key, value) VALUES(?1, ?2, ?3)
             ON CONFLICT(tenant_id, key) DO UPDATE SET value = excluded.value",
            [tenant, key, value],
        )
        .unwrap();
    }

    db.execute(
        "INSERT INTO notification_webhooks(id, tenant_id, url, events_json, secret, enabled, created_at, updated_at)
         VALUES('nwh-1', 'default', 'https://notify.invalid/SENTINEL_NOTIF_WEBHOOK_URL', '[\"job.done\"]', 'SENTINEL_NOTIF_WEBHOOK_SECRET', 1, '2026-10-02T00:00:00.000Z', '2026-10-02T00:00:00.000Z')",
        [],
    )
    .unwrap();
    db.execute(
        "INSERT INTO sessions(id, user_id, expires_at)
         VALUES('SENTINEL_SESSION_ID_TOKEN', 'user-owner', '2099-01-01T00:00:00.000Z')",
        [],
    )
    .unwrap();
    db.execute(
        "INSERT INTO password_reset_tokens(id, user_id, expires_at, created_at)
         VALUES('SENTINEL_PASSWORD_RESET_TOKEN', 'user-owner', '2099-01-01T00:00:00.000Z', '2026-10-02T00:00:00.000Z')",
        [],
    )
    .unwrap();
    db.execute(
        "INSERT INTO plan_shares(id, token, from_user_id, plan_id, plan_name, recipient_email, bundle_json, status, created_at)
         VALUES('share-1', 'SENTINEL_PLAN_SHARE_TOKEN', 'user-owner', 101, 'Preserved Build Profile', 'other@example.test', '{\"secret_note\":\"SENTINEL_PLAN_SHARE_BUNDLE\"}', 'pending', '2026-10-02T00:00:00.000Z')",
        [],
    )
    .unwrap();
    drop(db);

    WriterOwner::open(data, Limits::default()).unwrap().0
}

fn decompress_tar_and_extract_db(archive_path: &Path) -> (Vec<u8>, Vec<u8>) {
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

fn assert_no_sentinels(bytes: &[u8], label: &str) {
    for sentinel in SENTINELS {
        let needle = sentinel.as_bytes();
        assert!(
            !bytes.windows(needle.len()).any(|window| window == needle),
            "secret sentinel {sentinel} leaked in {label}"
        );
    }
}

#[test]
fn backup_archive_scrubs_all_secrets_and_preserves_non_secret_data() {
    let data = Scratch::new("pp-scrub-data");
    let out = Scratch::new("pp-scrub-out");
    let owner = seed_all_secrets_and_data(&data);

    let archive_path = out.join("scrubbed.tar.gz");
    let metadata = owner
        .create_archive(&archive_path, Request::new("3.9.0", Scope::Full))
        .unwrap();
    assert_eq!(metadata.scope, MetadataScope::Full);
    assert_eq!(
        archive::validate(&archive_path, archive::Limits::backup()).unwrap(),
        metadata
    );

    let (tar_bytes, db_bytes) = decompress_tar_and_extract_db(&archive_path);
    assert_no_sentinels(&tar_bytes, "decompressed tar stream");
    assert_no_sentinels(&db_bytes, "extracted print-partner.db");

    let extracted_db = out.join("extracted.db");
    std::fs::write(&extracted_db, &db_bytes).unwrap();
    let db = Connection::open_with_flags(&extracted_db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();

    let integrity: String = db
        .query_row("PRAGMA integrity_check", [], |row| row.get(0))
        .unwrap();
    assert_eq!(integrity, "ok");
    let journal: String = db
        .query_row("PRAGMA journal_mode", [], |row| row.get(0))
        .unwrap();
    assert_eq!(journal, "delete");
    let freelist: i64 = db
        .query_row("PRAGMA freelist_count", [], |row| row.get(0))
        .unwrap();
    assert_eq!(freelist, 0);

    // Non-secret user account & domain tables/settings preserved intact.
    let (email, password_hash): (String, String) = db
        .query_row(
            "SELECT email, password_hash FROM users WHERE id = 'user-owner'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(email, "owner@example.test");
    assert_eq!(password_hash, "PRESERVED_PASSWORD_HASH_ARGON2");

    let profile_name: String = db
        .query_row(
            "SELECT name FROM build_profiles WHERE id = 101",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(profile_name, "Preserved Build Profile");

    let project_name: String = db
        .query_row("SELECT name FROM projects WHERE id = 202", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(project_name, "Preserved Source Project");

    for (key, expected) in [
        (
            "printer.fleet",
            r#"[{"id":"p1","name":"Preserved Printer"}]"#,
        ),
        (
            "assistant_chat_history",
            r#"[{"role":"user","content":"Preserved chat"}]"#,
        ),
        ("assistant_feedback", r#"[{"id":"fb1","rating":"up"}]"#),
        ("printer.checkoff_links", r#"[]"#),
        ("date_format", "iso"),
    ] {
        let actual: String = db
            .query_row(
                "SELECT value FROM app_settings WHERE tenant_id='default' AND key=?1",
                [key],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(actual, expected, "preserved setting {key}");
    }

    // Secret app_settings keys removed.
    let secret_setting_count: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM app_settings WHERE key IN ('github_pat', 'discord_notify_webhook_url', 'integration_webhooks_v1', 'api_keys_v1')",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(secret_setting_count, 0);

    // Integrations preserved across all tenants with sanitized URLs and zero secrets.
    let default_integrations: String = db
        .query_row(
            "SELECT value FROM app_settings WHERE tenant_id='default' AND key='integrations'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let parsed: Value = serde_json::from_str(&default_integrations).unwrap();
    let items = parsed.as_array().unwrap();
    let ids: Vec<&str> = items
        .iter()
        .map(|item| item["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids,
        [
            "moon-1", "prusa-1", "spool-1", "bambu-1", "ha-1", "ai-1", "slicer-1"
        ]
    );
    assert_eq!(
        items[0]["config"]["base_url"],
        "http://moon.invalid:7125/printer"
    );
    assert!(items[0]["config"].get("api_key").is_none());
    assert_eq!(items[1]["config"]["username"], "maker");
    assert_eq!(items[1]["config"]["storage"], "usb");
    assert!(items[1]["config"].get("password").is_none());
    assert_eq!(items[2]["config"]["base_url"], "http://spool.invalid:7912");
    assert!(items[2]["config"].get("apiKey").is_none());
    assert_eq!(items[3]["config"]["host"], "mqtts://10.0.0.9:8883/");
    assert_eq!(items[3]["config"]["serial"], "01P00A000000001");
    assert!(items[3]["config"].get("access_code").is_none());
    assert_eq!(items[4]["config"]["entity_id"], "sensor.printer_state");
    assert!(items[4]["config"].get("token").is_none());
    assert!(items[4]["config"].get("webhook_id").is_none());
    assert_eq!(items[5]["config"]["provider"], "openai");
    assert_eq!(items[5]["config"]["model"], "gpt-4o");
    assert_eq!(items[5]["config"]["max_tokens"], 4096);
    assert_eq!(items[5]["config"]["daily_token_budget"], 100_000);
    assert!(items[5]["config"].get("api_key").is_none());
    assert!(items[5]["config"].get("search_api_key").is_none());
    assert_eq!(
        items[6]["config"]["base_url"],
        "ws://slicer.invalid:9000/ws"
    );
    assert_eq!(items[6]["config"]["enabled"], true);

    let alt_integrations: String = db
        .query_row(
            "SELECT value FROM app_settings WHERE tenant_id='alt-tenant' AND key='integrations'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let alt_parsed: Value = serde_json::from_str(&alt_integrations).unwrap();
    assert_eq!(alt_parsed[0]["id"], "alt-moon");
    assert!(alt_parsed[0]["config"].get("api_key").is_none());

    // Secret tables emptied.
    for table in [
        "notification_webhooks",
        "sessions",
        "password_reset_tokens",
        "plan_shares",
    ] {
        let count: i64 = db
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(count, 0, "table {table} must be empty in archive");
    }

    // Live source database must still hold every seeded secret untouched.
    let reader = owner.client().reader(Duration::from_secs(5)).unwrap();
    for (tenant, key, expected_needle) in [
        ("default", "github_pat", "SENTINEL_GITHUB_PAT_012345"),
        (
            "default",
            "discord_notify_webhook_url",
            "SENTINEL_DISCORD_WEBHOOK_URL_999",
        ),
        (
            "default",
            "integration_webhooks_v1",
            "SENTINEL_INT_WEBHOOK_SECRET_DEF",
        ),
        ("default", "api_keys_v1", "SENTINEL_LEGACY_RAW_API_KEY"),
        ("default", "integrations", "SENTINEL_MOON_API_KEY"),
        ("alt-tenant", "integrations", "SENTINEL_ALT_TENANT_API_KEY"),
    ] {
        let SettingSnapshot::Stored { value } = reader.snapshot(tenant, key).unwrap() else {
            panic!("live source missing {tenant}/{key}");
        };
        assert!(
            value.contains(expected_needle),
            "live source lost {expected_needle} in {tenant}/{key}"
        );
    }
    drop(reader);
    owner.shutdown().unwrap();

    let live_db = Connection::open(data.join(archive::DATABASE_FILE)).unwrap();
    for (table, expected_count) in [
        ("notification_webhooks", 1i64),
        ("sessions", 1),
        ("password_reset_tokens", 1),
        ("plan_shares", 1),
    ] {
        let count: i64 = live_db
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(count, expected_count, "live table {table} changed");
    }
}

#[test]
fn backup_archive_fails_closed_on_corrupt_integrations_json() {
    let data = Scratch::new("pp-scrub-corrupt-data");
    let out = Scratch::new("pp-scrub-corrupt-out");
    let owner = WriterOwner::open(&data, Limits::default()).unwrap().0;
    owner.shutdown().unwrap();

    for (idx, corrupt) in [
        "{not-valid-json-SENTINEL_CORRUPT_SECRET",
        "\"SENTINEL_RAW_STRING_SECRET\"",
    ]
    .into_iter()
    .enumerate()
    {
        let db = Connection::open(data.join(archive::DATABASE_FILE)).unwrap();
        db.execute(
            "INSERT INTO app_settings(tenant_id, key, value) VALUES('default', 'integrations', ?1)
             ON CONFLICT(tenant_id, key) DO UPDATE SET value = excluded.value",
            [corrupt],
        )
        .unwrap();
        drop(db);

        let owner = WriterOwner::open(&data, Limits::default()).unwrap().0;
        let archive_path = out.join(format!("corrupt-{idx}.tar.gz"));
        let err = owner
            .create_archive(&archive_path, Request::new("3.9.0", Scope::Full))
            .unwrap_err();
        assert!(
            !err.to_string().contains("SENTINEL_"),
            "error leaked corrupt value: {err}"
        );
        assert!(!archive_path.exists(), "no archive published on failure");
        assert_eq!(
            std::fs::read_dir(&out).unwrap().count(),
            0,
            "no temporary files left after fail-closed abort"
        );
        let reader = owner.client().reader(Duration::from_secs(5)).unwrap();
        assert_eq!(
            reader.snapshot("default", "integrations").unwrap(),
            SettingSnapshot::Stored {
                value: corrupt.into()
            }
        );
        drop(reader);
        owner.shutdown().unwrap();
    }
}
