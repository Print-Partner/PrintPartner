//! T-18 Pairing and Devices (GRE-2171): schema 56, single-use codes,
//! rate limits, and device revocation against the rebuild auth client.

use super::*;
use crate::auth::pairing::{Device, DeviceMetadata, GLOBAL_LIMIT, Redemption, SOURCE_LIMIT};
use std::path::PathBuf;

struct Store {
    directory: PathBuf,
    owner: Option<WriterOwner>,
    client: RebuildAuthClient,
}

impl Store {
    fn open(label: &str) -> Self {
        let directory = std::env::temp_dir().join(format!(
            "pp-t18-{label}-{}",
            hex::encode(rand::random::<[u8; 16]>())
        ));
        let (owner, _) = WriterOwner::open(&directory, Limits::default()).unwrap();
        let client = open_client(&owner);
        Self {
            directory,
            owner: Some(owner),
            client,
        }
    }

    fn db(&self) -> Connection {
        Connection::open(self.directory.join("print-partner.db")).unwrap()
    }

    fn run(&self, request: Request) -> Outcome {
        run(&self.client, request).unwrap()
    }

    fn register(&self, email: &str) -> String {
        let Outcome::Session { token, .. } = self.run(Request::Register {
            email: email.into(),
            display_name: "Owner".into(),
            password: Secret::new("ordinary-password".into()),
        }) else {
            panic!("session expected")
        };
        token.expose().to_owned()
    }

    fn code(&self, session: &str) -> String {
        let Outcome::PairingCode { code, expires_at } = self.run(Request::CreatePairingCode {
            session: Secret::new(session.into()),
        }) else {
            panic!("pairing code expected")
        };
        assert!(expires_at > timestamp(290) && expires_at <= timestamp(300));
        code.expose().to_owned()
    }

    fn redeem(&self, code: &str, source: &str) -> Redemption {
        let Outcome::Redeemed(redemption) = self.run(redeem_request(code, source)) else {
            panic!("redemption expected")
        };
        redemption
    }

    fn devices(&self, session: &str) -> Vec<Device> {
        let Outcome::Devices(devices) = self.run(Request::ListDevices {
            session: Secret::new(session.into()),
        }) else {
            panic!("devices expected")
        };
        devices
    }

    fn resolves(&self, session: &str) -> bool {
        matches!(
            self.run(Request::ResolveSession {
                token: Secret::new(session.into()),
            }),
            Outcome::User(Some(_))
        )
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        if let Some(owner) = self.owner.take() {
            let _ = owner.shutdown();
        }
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

fn redeem_request(code: &str, source: &str) -> Request {
    Request::RedeemPairingCode {
        code: Secret::new(code.into()),
        source: source.into(),
        device: DeviceMetadata {
            device_name: Some("Shop tablet".into()),
            user_agent: Some("TestAgent/1".into()),
        },
    }
}

fn paired(redemption: Redemption) -> (String, Device) {
    match redemption {
        Redemption::Paired { token, device, .. } => (token.expose().to_owned(), *device),
        Redemption::Refused => panic!("refused"),
        Redemption::RateLimited => panic!("rate limited"),
    }
}

fn wrong(code: &str) -> String {
    format!("{:06}", (code.parse::<u32>().unwrap() + 1) % 1_000_000)
}

#[test]
fn ticket_t_18_schema_56_keeps_existing_sessions() {
    let _serial = RUNTIME_TEST.lock().unwrap_or_else(|e| e.into_inner());
    let mut store = Store::open("migrate");
    let token = store.register("migrate@example.com");
    store.owner.take().unwrap().shutdown().unwrap();
    // Rewind to schema 55: no pairing tables, trigger, or device columns.
    store
        .db()
        .execute_batch(
            "DROP TABLE pairing_codes; DROP TABLE pairing_attempts; DROP TRIGGER sessions_device_created;
             ALTER TABLE sessions DROP COLUMN pairing_metadata; ALTER TABLE sessions DROP COLUMN paired_at;
             ALTER TABLE sessions DROP COLUMN last_seen_at; ALTER TABLE sessions DROP COLUMN created_at;
             ALTER TABLE sessions DROP COLUMN user_agent; ALTER TABLE sessions DROP COLUMN device_name;
             ALTER TABLE build_experiments DROP COLUMN promoted_at; ALTER TABLE printer_send_queue DROP COLUMN estimated_duration_seconds; ALTER TABLE printer_send_queue DROP COLUMN estimated_grams; ALTER TABLE printer_send_queue DROP COLUMN filament_color_id; ALTER TABLE print_link_grams DROP COLUMN estimated_duration_seconds;
             UPDATE app_settings SET value='55' WHERE tenant_id='default' AND key='schema_version'",
        )
        .unwrap();
    let before: (String, String, String) = store
        .db()
        .query_row("SELECT id,user_id,expires_at FROM sessions", [], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
        .unwrap();
    let (owner, ready) = WriterOwner::open(&store.directory, Limits::default()).unwrap();
    assert_eq!((ready.version, ready.previous_version), (58, 55));
    assert!(store.directory.join("backups/pre-schema56.db").exists());
    store.client = open_client(&owner);
    store.owner = Some(owner);
    let after: (String, String, String, Option<String>, Option<String>) = store
        .db()
        .query_row(
            "SELECT id,user_id,expires_at,created_at,device_name FROM sessions",
            [],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )
        .unwrap();
    assert_eq!((after.0, after.1, after.2), before);
    assert_eq!((after.3, after.4), (None, None));
    let devices = store.devices(&token);
    assert_eq!(devices.len(), 1);
    assert!(devices[0].current && devices[0].created_at.is_none());
    // A resolve stamps last use; a new session gets created_at from the trigger.
    assert!(store.resolves(&token));
    assert!(store.devices(&token)[0].last_seen_at.is_some());
    let code = store.code(&token);
    let (_, device) = paired(store.redeem(&code, "10.0.0.2"));
    assert!(device.created_at.is_some() && device.paired_at.is_some());
}

#[test]
fn ticket_t_18_code_is_six_digits_stored_hashed_single_use_and_expires() {
    let _serial = RUNTIME_TEST.lock().unwrap_or_else(|e| e.into_inner());
    let store = Store::open("code");
    let owner = store.register("code@example.com");
    let code = store.code(&owner);
    assert!(code.len() == 6 && code.bytes().all(|b| b.is_ascii_digit()));
    let stored: String = store
        .db()
        .query_row(
            "SELECT group_concat(id||user_id||code_digest) FROM pairing_codes",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(!stored.contains(&code));
    let (token, device) = paired(store.redeem(&code, "10.0.0.2"));
    assert_eq!(device.device_name.as_deref(), Some("Shop tablet"));
    assert_eq!(device.user_agent.as_deref(), Some("TestAgent/1"));
    assert!(device.current && device.paired_at.is_some());
    assert!(store.resolves(&token));
    // Replay of a consumed code.
    assert!(matches!(
        store.redeem(&code, "10.0.0.3"),
        Redemption::Refused
    ));
    let code = store.code(&owner);
    store
        .db()
        .execute(
            "UPDATE pairing_codes SET expires_at='2000-01-01T00:00:00.000Z'",
            [],
        )
        .unwrap();
    assert!(matches!(
        store.redeem(&code, "10.0.0.4"),
        Redemption::Refused
    ));
    for presented in ["", "12345", "1234567", "abcdef"] {
        assert!(matches!(
            store.redeem(presented, "10.0.0.5"),
            Redemption::Refused
        ));
    }
}

#[test]
fn ticket_t_18_concurrent_redemptions_have_one_winner() {
    let _serial = RUNTIME_TEST.lock().unwrap_or_else(|e| e.into_inner());
    let store = Store::open("race");
    let owner = store.register("race@example.com");
    let code = store.code(&owner);
    let replies: Vec<_> = (0..4)
        .map(|index| {
            store
                .client
                .submit(
                    redeem_request(&code, &format!("10.0.1.{index}")),
                    Arc::new(AtomicBool::new(false)),
                    Duration::from_secs(5),
                )
                .unwrap()
        })
        .collect();
    let winners = replies
        .into_iter()
        .filter(|reply| {
            matches!(
                reply.recv_timeout(Duration::from_secs(5)).unwrap().unwrap(),
                Outcome::Redeemed(Redemption::Paired { .. })
            )
        })
        .count();
    assert_eq!(winners, 1);
    let sessions: i64 = store
        .db()
        .query_row("SELECT count(*) FROM sessions", [], |r| r.get(0))
        .unwrap();
    assert_eq!(sessions, 2);
}

#[test]
fn ticket_t_18_rate_limits_lock_out_per_source_and_globally() {
    let _serial = RUNTIME_TEST.lock().unwrap_or_else(|e| e.into_inner());
    let store = Store::open("rate");
    let owner = store.register("rate@example.com");
    let code = store.code(&owner);
    for _ in 0..SOURCE_LIMIT {
        assert!(matches!(
            store.redeem(&wrong(&code), "10.0.2.1"),
            Redemption::Refused
        ));
    }
    // Locked out: even the right code is not compared for this source.
    assert!(matches!(
        store.redeem(&code, "10.0.2.1"),
        Redemption::RateLimited
    ));
    store
        .db()
        .execute(
            "UPDATE pairing_attempts SET attempted_at='2000-01-01T00:00:00.000Z'",
            [],
        )
        .unwrap();
    assert!(matches!(
        store.redeem(&wrong(&code), "10.0.2.1"),
        Redemption::Refused
    ));
    // Fill the global hour from many sources.
    for index in 1..GLOBAL_LIMIT {
        assert!(matches!(
            store.redeem(&wrong(&code), &format!("10.0.3.{index}")),
            Redemption::Refused
        ));
    }
    assert!(matches!(
        store.redeem(&code, "10.0.4.1"),
        Redemption::RateLimited
    ));
    let attempts: i64 = store
        .db()
        .query_row("SELECT count(*) FROM pairing_attempts", [], |r| r.get(0))
        .unwrap();
    assert_eq!(attempts, GLOBAL_LIMIT);
    store
        .db()
        .execute(
            "UPDATE pairing_attempts SET attempted_at='2000-01-01T00:00:00.000Z'",
            [],
        )
        .unwrap();
    paired(store.redeem(&code, "10.0.4.1"));
}
