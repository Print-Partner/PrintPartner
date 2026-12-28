use crate::{
    domain::{Id, text},
    error::*,
    storage::{Store, hash},
};
use argon2::{
    Argon2, PasswordHash, PasswordHasher, PasswordVerifier,
    password_hash::{SaltString, rand_core::OsRng},
};
use axum::http::HeaderMap;
use rand::Rng;
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Access {
    Owner,
    Viewer,
    Assistant,
}
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct Device {
    pub id: Id,
    pub name: String,
    pub expires: i64,
    pub access: Access,
    pub created: i64,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignIn {
    pub name: String,
    pub password: Option<String>,
    pub setup: Option<String>,
    pub pair: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PasswordChange {
    current: String,
    replacement: String,
}
fn verify_password(value: &str, digest: &str) -> Result<()> {
    if value.len() > 512 {
        return Err(Error::Unauthorized);
    }
    let parsed = PasswordHash::new(digest).map_err(|_| Error::Interrupted)?;
    Argon2::default()
        .verify_password(value.as_bytes(), &parsed)
        .map_err(|_| Error::Unauthorized)
}
pub fn now() -> i64 {
    chrono::Utc::now().timestamp()
}
pub fn random_key() -> String {
    hex::encode(rand::random::<[u8; 32]>())
}
pub fn password_hash(value: &str) -> Result<String> {
    require(
        (12..=512).contains(&value.len()),
        "Choose a password of 12 to 512 bytes.",
    )?;
    let salt = SaltString::generate(&mut OsRng);
    Argon2::default()
        .hash_password(value.as_bytes(), &salt)
        .map(|v| v.to_string())
        .map_err(|_| Error::Interrupted)
}
impl Store {
    pub(crate) fn private(&self, k: &str) -> Result<Option<String>> {
        Ok(self
            .db
            .query_row("SELECT value FROM private WHERE key=?", [k], |r| r.get(0))
            .optional()?)
    }
    pub(crate) fn set_private(&self, k: &str, v: &str) -> Result<()> {
        self.db.execute(
            "INSERT INTO private VALUES(?,?) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            params![k, v],
        )?;
        Ok(())
    }
    pub fn start_login(&self, initial: Option<&str>) -> Result<Option<String>> {
        if self.private("password")?.is_some() {
            return Ok(None);
        }
        if let Some(value) = initial {
            self.set_private("password", &password_hash(value)?)?;
            return Ok(None);
        }
        let token = random_key();
        self.set_private("start", &hash(token.as_bytes()))?;
        Ok(Some(token))
    }
    pub fn devices(&self) -> Result<Vec<Device>> {
        let mut stmt = self
            .db
            .prepare("SELECT value FROM private WHERE key LIKE 'session/%'")?;
        let mut out = vec![];
        for row in stmt.query_map([], |r| r.get::<_, String>(0))? {
            let d: Device = serde_json::from_str(&row?)?;
            if d.expires > now() {
                out.push(d)
            }
        }
        Ok(out)
    }
    pub fn revoke(&self, device: &str) -> Result<()> {
        let n = self.db.execute(
            "DELETE FROM private WHERE key LIKE 'session/%' AND json_extract(value,'$.id')=?",
            [device],
        )?;
        require(n == 1, "Choose an active device.")
    }
    pub fn issue(&self, name: &str, access: Access) -> Result<String> {
        text(name, 64, "a device name")?;
        let secret = random_key();
        let id = uuid::Uuid::new_v4().to_string();
        let created = now();
        let d = Device {
            id,
            name: name.into(),
            expires: created + 86400 * 14,
            created,
            access,
        };
        self.db.execute(
            "DELETE FROM private WHERE key LIKE 'session/%' AND json_extract(value,'$.expires')<=?",
            [created],
        )?;
        require(
            self.devices()?.len() < 128,
            "Revoke an unused device first.",
        )?;
        self.set_private(
            &format!("session/{}", hash(secret.as_bytes())),
            &serde_json::to_string(&d)?,
        )?;
        Ok(secret)
    }
    pub fn pair_code(&self, write: bool) -> Result<String> {
        let code = format!("{:06}", rand::thread_rng().gen_range(0..1_000_000u32));
        self.set_private(
            "pending_pair",
            &serde_json::to_string(&(
                hash(format!("pp-pairing:{code}").as_bytes()),
                now() + 300,
                write,
            ))?,
        )?;
        Ok(code)
    }
    fn begin_attempt(&self, current: i64, counter: &str) -> Result<()> {
        let (since, attempts): (i64, i64) = self
            .private(counter)?
            .and_then(|v| serde_json::from_str(&v).ok())
            .unwrap_or((current, 0));
        let (start, count) = if current - since >= 60 {
            (current, 0)
        } else {
            (since, attempts)
        };
        ensure(count < 8, "Too many attempts. Wait one minute.")?;
        self.set_private(counter, &serde_json::to_string(&(start, count + 1))?)
    }
    pub fn change_password(&mut self, h: &HeaderMap, change: PasswordChange) -> Result<()> {
        if self.device(h)?.access != Access::Owner {
            return Err(Error::Forbidden);
        }
        self.begin_attempt(now(), "password_attempts")?;
        let digest = self.private("password")?.ok_or(Error::Unauthorized)?;
        verify_password(&change.current, &digest).map_err(|e| match e {
            Error::Unauthorized => Error::Invalid("Check your current password.".into()),
            other => other,
        })?;
        require(
            change.current != change.replacement,
            "Choose a different new password.",
        )?;
        let new_digest = password_hash(&change.replacement)?;
        let tx = self.db.transaction()?;
        tx.execute(
            "UPDATE private SET value=? WHERE key='password'",
            [new_digest],
        )?;
        tx.execute("DELETE FROM private WHERE key LIKE 'session/%' OR key IN ('attempts','desktop_attempts','password_attempts','pending_pair','start','browser_open')", [])?;
        tx.commit()?;
        Ok(())
    }
    pub fn login(&self, input: SignIn, desktop: bool) -> Result<String> {
        text(&input.name, 64, "a device name")?;
        let current = now();
        let counter = if desktop {
            "desktop_attempts"
        } else {
            "attempts"
        };
        self.begin_attempt(current, counter)?;
        let access = match self.private("password")? {
            None => {
                let setup = input.setup.ok_or(Error::Unauthorized)?;
                if self.private("start")? != Some(hash(setup.as_bytes())) {
                    return Err(Error::Unauthorized);
                }
                let password = input.password.ok_or(Error::Unauthorized)?;
                self.set_private("password", &password_hash(&password)?)?;
                self.db
                    .execute("DELETE FROM private WHERE key='start'", [])?;
                Access::Owner
            }
            Some(_) if input.pair.is_some() => {
                let pair = input.pair.ok_or(Error::Unauthorized)?;
                let raw = self.private("pending_pair")?.ok_or(Error::Unauthorized)?;
                let (digest, expires, write): (String, i64, bool) = serde_json::from_str(&raw)?;
                if digest != hash(format!("pp-pairing:{pair}").as_bytes()) || expires <= current {
                    return Err(Error::Unauthorized);
                }
                self.db
                    .execute("DELETE FROM private WHERE key='pending_pair'", [])?;
                if write { Access::Owner } else { Access::Viewer }
            }
            Some(digest) => {
                let pwd = input.password.ok_or(Error::Unauthorized)?;
                verify_password(&pwd, &digest)?;
                Access::Owner
            }
        };
        self.db
            .execute("DELETE FROM private WHERE key=?", [counter])?;
        self.issue(&input.name, access)
    }
    pub fn device(&self, headers: &HeaderMap) -> Result<Device> {
        let cookie = headers
            .get("cookie")
            .and_then(|h| h.to_str().ok())
            .and_then(|c| c.split(';').find_map(|s| s.trim().strip_prefix("pp_next=")));
        let bearer = headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "));
        let secret = bearer.or(cookie).ok_or(Error::Unauthorized)?;
        let record = self
            .private(&format!("session/{}", hash(secret.as_bytes())))?
            .ok_or(Error::Unauthorized)?;
        let device: Device = serde_json::from_str(&record)?;
        if device.expires <= now() {
            return Err(Error::Unauthorized);
        }
        Ok(device)
    }
}
