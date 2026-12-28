//! Local observations never produce a print record, stock movement or completion.
use crate::{
    auth::now,
    devices::local_url,
    domain::*,
    error::*,
    sources::{client, limited},
    storage::Store,
    web::Host,
};
use axum::{
    Json,
    extract::{Path, State as App},
    http::HeaderMap,
};
use chrono::Timelike;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::VecDeque;

#[derive(Default, Serialize, Deserialize, PartialEq, Debug, Clone, Copy)]
#[serde(rename_all = "snake_case")]
enum Condition {
    Busy,
    Available,
    Occupied,
    Paused,
    Fault,
    #[default]
    Unknown,
}
pub(crate) fn idle(s: &Value) -> bool {
    matches!(
        Condition::read(s),
        Condition::Occupied | Condition::Available
    )
}
impl Condition {
    fn read(s: &Value) -> Self {
        match s["state"]
            .as_str()
            .unwrap_or_default()
            .to_ascii_lowercase()
            .as_str()
        {
            "running" | "printing" | "busy" | "preparing" | "prepare" | "processing" => Self::Busy,
            "paused" | "pause" | "pausing" | "attention" | "filament_change" => Self::Paused,
            "error" | "stopped" | "failed" | "fault" | "aborted" | "cancelled" => Self::Fault,
            "ready" | "idle" | "standby" | "complete" | "completed" | "finished" | "finish"
                if s["clear"] == true =>
            {
                Self::Available
            }
            "ready" | "idle" | "standby" | "complete" | "completed" | "finished" | "finish" => {
                Self::Occupied
            }
            _ => Self::Unknown,
        }
    }
    fn label(self) -> &'static str {
        match self {
            Self::Busy => "Printing",
            Self::Available => "Available",
            Self::Occupied => "Check the bed",
            Self::Paused => "Paused",
            Self::Fault => "Needs attention",
            Self::Unknown => "Status unavailable",
        }
    }
}
#[derive(Default, Serialize, Deserialize)]
struct Watch {
    sample: i64,
    session: String,
    condition: Condition,
    last_known: Option<Condition>,
    day: VecDeque<Interval>,
    alerts: VecDeque<Alert>,
}
#[derive(Serialize, Deserialize)]
struct Interval {
    start: i64,
    end: i64,
    state: Condition,
}
#[derive(Serialize, Deserialize)]
struct Alert {
    id: uuid::Uuid,
    at: i64,
    message: String,
    seen: bool,
    quiet: bool,
}
#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Options {
    pub quiet: Option<[u32; 2]>,
    pub camera: String,
}

fn options(db: &Store, k: &str) -> Result<Options> {
    Ok(db
        .private(&format!("observer/{k}"))?
        .map(|s| serde_json::from_str(&s))
        .transpose()?
        .unwrap_or_default())
}
fn silent(period: Option<[u32; 2]>, hour: u32) -> bool {
    period.is_some_and(|[a, b]| {
        if a < b {
            (a..b).contains(&hour)
        } else {
            hour >= a || hour < b
        }
    })
}
impl Watch {
    fn load(db: &Store, k: &str) -> Result<Self> {
        Ok(db
            .private(&format!("observations/{k}"))?
            .map(|s| serde_json::from_str(&s))
            .transpose()?
            .unwrap_or_default())
    }
    fn sample(
        &mut self,
        t: i64,
        session: &str,
        condition: Condition,
        quiet: bool,
    ) -> Option<&Alert> {
        if t < self.sample {
            self.day.clear()
        }
        let from = self.sample.max(t - 86400);
        if from < t && self.sample != 0 {
            let state = if condition != Condition::Unknown
                && session == self.session
                && t - self.sample <= 90
            {
                self.condition
            } else {
                Condition::Unknown
            };
            if let Some(i) = self
                .day
                .back_mut()
                .filter(|i| i.state == state && i.end == from)
            {
                i.end = t
            } else {
                self.day.push_back(Interval {
                    start: from,
                    end: t,
                    state,
                })
            }
        }
        while self.day.front().is_some_and(|i| i.end <= t - 86400) || self.day.len() > 4096 {
            self.day.pop_front();
        }
        self.session = session.into();
        self.sample = t;
        self.condition = condition;
        if condition == Condition::Unknown {
            return None;
        }
        let prior = self.last_known.replace(condition);
        if prior == Some(condition) {
            return None;
        }
        if matches!(condition, Condition::Fault | Condition::Paused)
            || (condition == Condition::Occupied
                && matches!(prior, Some(Condition::Busy | Condition::Paused)))
        {
            self.alerts.push_front(Alert {
                id: uuid::Uuid::new_v4(),
                at: t,
                message: condition.label().into(),
                seen: false,
                quiet,
            });
            self.alerts.truncate(80);
            return self.alerts.front();
        }
        None
    }
    fn totals(&self, t: i64) -> Map<i64> {
        let mut result = Map::new();
        let mut unknown = 86400;
        for i in &self.day {
            if i.state != Condition::Unknown {
                let seconds = (i.end.min(t) - i.start.max(t - 86400)).max(0);
                unknown -= seconds;
                *result.entry(i.state.label().into()).or_default() += seconds;
            }
        }
        result.insert("Unknown".into(), unknown);
        result
    }
}
pub fn observe(db: &Store, k: &str, status: &Value) -> Result<()> {
    let mut w = Watch::load(db, k)?;
    let quiet = silent(options(db, k)?.quiet, chrono::Local::now().hour());
    let t = now();
    let tx = db.db.unchecked_transaction()?;
    crate::recognition::observe(db, k, status)?;
    if let Some(alert) = w.sample(
        t,
        status["instance"].as_str().unwrap_or_default(),
        Condition::read(status),
        quiet,
    ) && !quiet
    {
        crate::services::notify(
            &tx,
            "attention",
            &alert.id.to_string(),
            db.read().version,
            t * 1000,
        )?;
    }
    db.set_private(&format!("observations/{k}"), &serde_json::to_string(&w)?)?;
    db.set_private(&format!("status/{k}"), &serde_json::to_string(status)?)?;
    tx.commit()?;
    Ok(())
}
pub fn summary(db: &Store, k: &str, s: Option<&Value>) -> Result<Value> {
    let w = Watch::load(db, k)?;
    let o = options(db, k)?;
    Ok(
        json!({"condition":s.map(Condition::read).unwrap_or_default(),"recent":w.alerts.front(),
        "unread":w.alerts.iter().filter(|a|!a.seen).count(),"camera":!o.camera.is_empty()}),
    )
}
pub async fn review(App(host): App<Host>, h: HeaderMap, Path(k): Path<Id>) -> Result<Json<Value>> {
    host.owner(&h)?;
    let db = host.store()?;
    db.read().printer(&k)?;
    let w = Watch::load(&db, &k)?;
    Ok(Json(
        json!({"options":options(&db,&k)?,"alerts":w.alerts,"seconds":w.totals(now())}),
    ))
}
pub async fn save(
    App(host): App<Host>,
    h: HeaderMap,
    Path(k): Path<Id>,
    Json(o): Json<Options>,
) -> Result<Json<Value>> {
    host.owner(&h)?;
    let db = host.store()?;
    db.read().printer(&k)?;
    require(
        o.quiet.is_none_or(|[a, b]| a != b && a < 24 && b < 24),
        "Choose different start and end hours.",
    )?;
    if !o.camera.is_empty() {
        let u = reqwest::Url::parse(&o.camera)
            .map_err(|_| Error::Invalid("Enter a local snapshot URL.".into()))?;
        require(
            o.camera.len() <= 1024
                && u.username().is_empty()
                && u.password().is_none()
                && u.query().is_none()
                && u.fragment().is_none(),
            "Use a local camera path without credentials, queries or fragments.",
        )?;
        local_url(&u.origin().ascii_serialization())?;
    }
    db.set_private(&format!("observer/{k}"), &serde_json::to_string(&o)?)?;
    Ok(Json(json!({"saved":true})))
}
pub async fn seen(
    App(host): App<Host>,
    h: HeaderMap,
    Path((k, id)): Path<(Id, uuid::Uuid)>,
) -> Result<Json<Value>> {
    host.owner(&h)?;
    let db = host.store()?;
    let mut w = Watch::load(&db, &k)?;
    let a = w
        .alerts
        .iter_mut()
        .find(|a| a.id == id)
        .ok_or_else(|| Error::Missing("This alert expired.".into()))?;
    a.seen = true;
    db.set_private(&format!("observations/{k}"), &serde_json::to_string(&w)?)?;
    Ok(Json(json!({"seen":true})))
}
pub async fn photo(
    App(host): App<Host>,
    h: HeaderMap,
    Path(k): Path<Id>,
) -> Result<([(&'static str, &'static str); 2], Vec<u8>)> {
    host.owner(&h)?;
    let address = enabled_camera(&host, &k)?;
    let data = limited(client(5)?.get(&address).send().await?, 5 * 1024 * 1024).await?;
    let mime = if data.starts_with(b"\xff\xd8\xff") && data.ends_with(b"\xff\xd9") {
        "image/jpeg"
    } else if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        "image/png"
    } else {
        return Err(Error::Invalid("Expected a PNG or JPEG snapshot.".into()));
    };
    host.owner(&h)?;
    ensure(address == enabled_camera(&host, &k)?, "The camera changed.")?;
    Ok((
        [("content-type", mime), ("cache-control", "no-store")],
        data,
    ))
}
fn enabled_camera(host: &Host, k: &str) -> Result<String> {
    let db = host.store()?;
    let state = db.read();
    let p = state.printer(k)?;
    let o = options(&db, k)?;
    ensure(
        state.settings.integrations.iter().any(|s| s == "farm")
            && !p.offline
            && !o.camera.is_empty(),
        "Enable Farm, the printer and a snapshot URL first.",
    )?;
    Ok(o.camera)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_confirmable_states_are_eligible_for_start() {
        for state in [
            "stopped",
            "cancelled",
            "paused",
            "printing",
            "unreachable",
            "unexpected",
        ] {
            assert!(!idle(&json!({"state":state,"clear":true})));
        }
        for state in ["finish", "finished", "IDLE", "standby", "complete"] {
            assert!(idle(&json!({"state":state})));
        }
    }
    #[test]
    fn gaps_restarts_quiet_hours_and_deduplication() {
        use Condition::*;
        let mut w = Watch::default();
        assert!(silent(Some([22, 6]), 23) && silent(Some([22, 6]), 5) && !silent(Some([22, 6]), 6));
        assert!(w.sample(100, "a", Busy, false).is_none());
        assert_eq!(w.sample(130, "a", Paused, true).unwrap().message, "Paused");
        assert!(w.sample(160, "a", Unknown, false).is_none());
        assert!(w.sample(400, "b", Paused, false).is_none());
        assert_eq!(
            w.sample(430, "b", Occupied, false).unwrap().message,
            "Check the bed"
        );
        w.sample(450, "b", Available, false);
        assert_eq!(
            w.totals(500),
            Map::from([
                ("Printing".into(), 30),
                ("Paused".into(), 30),
                ("Check the bed".into(), 20),
                ("Unknown".into(), 86320)
            ])
        );
        assert_eq!(w.totals(90000)["Unknown"], 86400);
        assert_eq!(w.alerts.len(), 2)
    }
}
