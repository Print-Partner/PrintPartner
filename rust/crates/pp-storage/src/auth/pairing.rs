//! T-18 Pairing and Devices (GRE-350), schema step 56. The contract, limits
//! and revocation path are in `docs/pairing-and-devices.md`.

use super::{
    AuthFailure, Outcome, Provider, Secret, User, actor, by_id, crypto, timestamp, timestamp_at,
};
use anyhow::{Result, bail};
use rusqlite::{OptionalExtension, Transaction, params};
use serde::Serialize;
use subtle::ConstantTimeEq;

/// How long a pairing code stays redeemable.
pub const CODE_TTL_SECONDS: i64 = 5 * 60;
/// Redemption attempts one source may make per [`SOURCE_WINDOW_SECONDS`].
pub const SOURCE_LIMIT: i64 = 5;
pub const SOURCE_WINDOW_SECONDS: i64 = 10 * 60;
/// Redemption attempts all sources together may make per [`GLOBAL_WINDOW_SECONDS`].
pub const GLOBAL_LIMIT: i64 = 20;
pub const GLOBAL_WINDOW_SECONDS: i64 = 60 * 60;
/// Compared when no live code exists, so a miss does the same digest work.
const DECOY: &str = "0000000000000000000000000000000000000000000000000000000000000000";

/// Device details a redeeming client may send. Both are optional and shown
/// only to the account owner.
#[derive(Clone, Debug, Default)]
pub struct DeviceMetadata {
    pub device_name: Option<String>,
    pub user_agent: Option<String>,
}

/// One active session as Settings -> Devices lists it. `id` is derived from
/// the session digest and cannot be turned back into a credential.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Device {
    pub id: String,
    pub device_name: Option<String>,
    pub user_agent: Option<String>,
    /// `email`, `github` or `discord`, as `/auth/me` reports it.
    pub provider: String,
    pub created_at: Option<String>,
    pub last_seen_at: Option<String>,
    pub paired_at: Option<String>,
    pub expires_at: String,
    pub current: bool,
}

pub enum Redemption {
    Paired {
        user: User,
        token: Secret,
        device: Box<Device>,
    },
    /// Unknown, expired, consumed, or malformed code. One reply for all.
    Refused,
    /// The source or global window is full; nothing was compared.
    RateLimited,
}

/// The public id of the session whose stored id is `session`.
pub(super) fn device_id(session: &str) -> String {
    let mut id = crypto::digest(&format!("pp-device:{session}"));
    id.truncate(32);
    id
}

fn code_digest(code: &str) -> String {
    crypto::digest(&format!("pp-pairing:{code}"))
}

fn same(left: &str, right: &str) -> bool {
    bool::from(left.as_bytes().ct_eq(right.as_bytes()))
}

fn generate() -> Result<Secret> {
    loop {
        // 4_294_000_000 is a multiple of 10^6, so the code is uniform.
        let value = u32::from_le_bytes(crypto::random::<4>()?);
        if value < 4_294_000_000 {
            return Ok(Secret::new(format!("{:06}", value % 1_000_000)));
        }
    }
}

/// Replaces the account's unredeemed code with a fresh one.
pub(super) fn create(tx: &Transaction<'_>, session: &str) -> Result<Outcome> {
    let user = actor(tx, session)?;
    let now = timestamp(0);
    tx.execute(
        "DELETE FROM pairing_codes WHERE expires_at<=?1 OR (user_id=?2 AND consumed_at IS NULL)",
        params![now, user.user_id],
    )?;
    let code = generate()?;
    let expires_at = timestamp(CODE_TTL_SECONDS);
    tx.execute(
        "INSERT INTO pairing_codes(id,user_id,provider,code_digest,created_at,expires_at) VALUES(?1,?2,?3,?4,?5,?6)",
        params![
            hex::encode(crypto::random::<16>()?),
            user.user_id,
            user.provider.name(),
            code_digest(code.expose()),
            now,
            expires_at
        ],
    )?;
    Ok(Outcome::PairingCode { code, expires_at })
}

pub(super) fn redeem(
    tx: &Transaction<'_>,
    code: &Secret,
    source: &str,
    metadata: DeviceMetadata,
    open_session: impl FnOnce(&Transaction<'_>, User, Provider) -> Result<Outcome>,
) -> Result<Outcome> {
    let now = time::OffsetDateTime::now_utc();
    let current = timestamp_at(now);
    let before = |seconds| timestamp_at(now - time::Duration::seconds(seconds));
    tx.execute(
        "DELETE FROM pairing_attempts WHERE attempted_at<=?1",
        [before(GLOBAL_WINDOW_SECONDS)],
    )?;
    tx.execute("DELETE FROM pairing_codes WHERE expires_at<=?1", [&current])?;
    let from_source: i64 = tx.query_row(
        "SELECT COUNT(*) FROM pairing_attempts WHERE source=?1 AND attempted_at>?2",
        params![source, before(SOURCE_WINDOW_SECONDS)],
        |row| row.get(0),
    )?;
    let overall: i64 = tx.query_row("SELECT COUNT(*) FROM pairing_attempts", [], |row| {
        row.get(0)
    })?;
    let presented = code_digest(code.expose());
    let live: Vec<(String, String, String, String)> = tx
        .prepare("SELECT id,user_id,provider,code_digest FROM pairing_codes WHERE consumed_at IS NULL AND expires_at>?1")?
        .query_map([&current], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    // Every path compares: no early exit on a hit, a decoy when nothing is live.
    let mut winner = None;
    for candidate in &live {
        if same(&presented, &candidate.3) && winner.is_none() {
            winner = Some(candidate);
        }
    }
    if live.is_empty() {
        std::hint::black_box(same(&presented, DECOY));
    }
    if from_source >= SOURCE_LIMIT || overall >= GLOBAL_LIMIT {
        return Ok(Outcome::Redeemed(Redemption::RateLimited));
    }
    tx.execute(
        "INSERT INTO pairing_attempts(source,attempted_at) VALUES(?1,?2)",
        params![source, current],
    )?;
    let well_formed = code.expose().len() == 6 && code.expose().bytes().all(|b| b.is_ascii_digit());
    let Some((id, user_id, provider, _)) = winner.filter(|_| well_formed) else {
        return Ok(Outcome::Redeemed(Redemption::Refused));
    };
    let claimed = tx.execute(
        "UPDATE pairing_codes SET consumed_at=?1 WHERE id=?2 AND consumed_at IS NULL AND expires_at>?1",
        params![current, id],
    )?;
    let Some(owner) = by_id(tx, user_id)?.filter(|_| claimed == 1) else {
        return Ok(Outcome::Redeemed(Redemption::Refused));
    };
    let Outcome::Session { user, token } =
        open_session(tx, owner.user, Provider::from_name(provider)?)?
    else {
        bail!(AuthFailure::Storage);
    };
    let session = crypto::digest(token.expose());
    let device = device_id(&session);
    tx.execute(
        "UPDATE sessions SET device_name=?1,user_agent=?2,paired_at=?3,pairing_metadata=?4 WHERE id=?5",
        params![
            metadata.device_name,
            metadata.user_agent,
            current,
            serde_json::json!({"method": "pairing_code", "source": source}).to_string(),
            session
        ],
    )?;
    tx.execute(
        "UPDATE pairing_codes SET device_id=?1 WHERE id=?2",
        params![device, id],
    )?;
    let device =
        load(tx, &session, &session)?.ok_or_else(|| anyhow::anyhow!(AuthFailure::Storage))?;
    Ok(Outcome::Redeemed(Redemption::Paired {
        user,
        token,
        device: Box::new(device),
    }))
}

const DEVICE_COLUMNS: &str =
    "id,provider,expires_at,device_name,user_agent,created_at,last_seen_at,paired_at";

fn read_device(row: &rusqlite::Row<'_>, current: &str) -> rusqlite::Result<Device> {
    let id: String = row.get(0)?;
    Ok(Device {
        id: device_id(&id),
        current: same(&id, current),
        provider: row.get(1)?,
        expires_at: row.get(2)?,
        device_name: row.get(3)?,
        user_agent: row.get(4)?,
        created_at: row.get(5)?,
        last_seen_at: row.get(6)?,
        paired_at: row.get(7)?,
    })
}

fn load(tx: &Transaction<'_>, session: &str, current: &str) -> Result<Option<Device>> {
    Ok(tx
        .query_row(
            &format!("SELECT {DEVICE_COLUMNS} FROM sessions WHERE id=?1"),
            [session],
            |row| read_device(row, current),
        )
        .optional()?)
}

/// The caller's unexpired sessions, newest first, with the caller's own marked.
pub(super) fn list(tx: &Transaction<'_>, session: &str) -> Result<Outcome> {
    let user = actor(tx, session)?;
    let rows = tx
        .prepare(&format!(
            "SELECT {DEVICE_COLUMNS} FROM sessions WHERE user_id=?1 AND expires_at>?2 ORDER BY created_at IS NULL, created_at DESC, expires_at DESC"
        ))?
        .query_map(params![user.user_id, timestamp(0)], |row| {
            read_device(row, session)
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(Outcome::Devices(rows))
}

/// Deletes one of the caller's sessions. The commit runs through the auth
/// writer, which rechecks live job streams and wakes event streams at once.
pub(super) fn revoke(tx: &Transaction<'_>, session: &str, device: &str) -> Result<Outcome> {
    let user = actor(tx, session)?;
    let ids = tx
        .prepare("SELECT id FROM sessions WHERE user_id=?1")?
        .query_map([&user.user_id], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let Some(target) = ids.into_iter().find(|id| same(&device_id(id), device)) else {
        return Ok(Outcome::Changed(false));
    };
    Ok(Outcome::Changed(
        tx.execute(
            "DELETE FROM sessions WHERE id=?1 AND user_id=?2",
            params![target, user.user_id],
        )? == 1,
    ))
}
