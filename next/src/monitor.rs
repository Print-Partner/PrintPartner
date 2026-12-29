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

pub(crate) mod signals;

const DAY: i64 = 86400;

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Period {
    Day,
    Week,
    Month,
}
impl Period {
    pub fn seconds(self) -> i64 {
        match self {
            Self::Day => DAY,
            Self::Week => 7 * DAY,
            Self::Month => 30 * DAY,
        }
    }
}

#[derive(Default, Serialize, Debug, PartialEq)]
pub struct Activity {
    printing: i64,
    ready: i64,
    occupied: i64,
    paused: i64,
    fault: i64,
    unknown: i64,
    longest_ready: i64,
}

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
        if let Some(signals) = s["signals"].as_array().filter(|list| !list.is_empty()) {
            return if signals.iter().any(|signal| signal["kind"] == "failure") {
                Self::Fault
            } else {
                Self::Paused
            };
        }
        if s["job_detail_unavailable"] == true {
            return Self::Unknown;
        }
        match s["state"]
            .as_str()
            .unwrap_or_default()
            .to_ascii_lowercase()
            .as_str()
        {
            "running" | "printing" | "busy" | "preparing" | "prepare" | "processing" => Self::Busy,
            "paused" | "pause" | "pausing" | "attention" | "filament_change" => Self::Paused,
            "error" | "stopped" | "failed" | "fault" | "aborted" | "cancelled" | "canceled" => {
                Self::Fault
            }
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
pub(crate) struct Watch {
    sample: i64,
    session: String,
    condition: Condition,
    last_known: Option<Condition>,
    day: VecDeque<Interval>,
    // The journal identifies the current cycle. Only confirmed intervals on this host count.
    #[serde(default)]
    meters: Map<i64>,
    #[serde(default)]
    active: Map<signals::Signal>,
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
    #[serde(default)]
    signal: Option<signals::Signal>,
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
    pub(crate) fn load(db: &Store, k: &str) -> Result<Self> {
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
            self.condition = Condition::Unknown;
            return None;
        }
        let from = self.sample.max(t - 30 * DAY);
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
        while self.day.front().is_some_and(|i| i.end <= t - 30 * DAY) || self.day.len() > 16384 {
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
        if condition == Condition::Occupied
            && matches!(prior, Some(Condition::Busy | Condition::Paused))
        {
            self.alerts.push_front(Alert {
                id: uuid::Uuid::new_v4(),
                at: t,
                signal: None,
                message: condition.label().into(),
                seen: false,
                quiet,
            });
            self.alerts.truncate(80);
            return self.alerts.front();
        }
        None
    }
    fn count_usage(&mut self, from: i64, t: i64, tasks: Option<&Map<crate::farm::Reminder>>) {
        let previous = std::mem::take(&mut self.meters);
        let printing = self
            .day
            .back()
            .is_some_and(|i| i.end == t && i.state == Condition::Busy && i.start <= from);
        for r in tasks.into_iter().flat_map(Map::values) {
            // Start with the first whole second after the service, even inside a long print.
            let elapsed = if printing {
                (t - from.max((r.since + 999) / 1000)).max(0)
            } else {
                0
            };
            self.meters.insert(
                r.cycle.clone(),
                previous.get(&r.cycle).copied().unwrap_or_default() + elapsed,
            );
        }
    }
    fn progress(&self, r: &crate::farm::Reminder, t: i64) -> Value {
        let seconds = self.meters.get(&r.cycle).copied().unwrap_or_default();
        let limit = i64::from(r.hours) * 3600;
        let date = |ms| {
            chrono::DateTime::from_timestamp_millis(ms)
                .map(|d| d.with_timezone(&chrono::Local).date_naive())
        };
        let deadline = r
            .days
            .and_then(|d| date(r.since)?.checked_add_days(chrono::Days::new(u64::from(d))));
        let calendar = deadline.zip(date(t.saturating_mul(1000)));
        json!({"seconds":seconds,"deadline":deadline.map(|d|d.to_string()),
            "due":seconds>=limit || calendar.is_some_and(|(d,today)|today>=d),
            "overdue":seconds>limit || calendar.is_some_and(|(d,today)|today>d)})
    }
    fn activity(&self, t: i64, period: Period) -> Activity {
        let duration = period.seconds();
        let mut a = Activity {
            unknown: duration,
            ..Activity::default()
        };
        for i in &self.day {
            let seconds = (i.end.min(t) - i.start.max(t - duration)).max(0);
            match i.state {
                Condition::Busy => a.printing += seconds,
                Condition::Available => {
                    a.ready += seconds;
                    a.longest_ready = a.longest_ready.max(seconds);
                }
                Condition::Occupied => a.occupied += seconds,
                Condition::Paused => a.paused += seconds,
                Condition::Fault => a.fault += seconds,
                Condition::Unknown => continue,
            };
            a.unknown -= seconds;
        }
        a
    }
    fn totals(&self, t: i64) -> Map<i64> {
        let a = self.activity(t, Period::Day);
        use Condition::*;
        let mut counts: Map<_> = [
            (Busy, a.printing),
            (Available, a.ready),
            (Occupied, a.occupied),
            (Paused, a.paused),
            (Fault, a.fault),
        ]
        .into_iter()
        .filter(|(_, n)| *n > 0)
        .map(|(c, n)| (c.label().into(), n))
        .collect();
        counts.insert("Unknown".into(), a.unknown);
        counts
    }
}
pub fn activity(db: &Store, k: &str, t: i64, period: Period) -> Result<Activity> {
    Ok(Watch::load(db, k)?.activity(t, period))
}
impl Watch {
    pub(crate) fn record(mut self, db: &Store, k: &str, status: &Value) -> Result<()> {
        // An explicit connection reset ends tracking without claiming a recovery.
        if status.is_null() {
            self.active.clear();
            self.last_known = None;
        }
        let quiet = silent(options(db, k)?.quiet, chrono::Local::now().hour());
        let t = now();
        let tx = db.db.unchecked_transaction()?;
        crate::recognition::observe(db, k, status)?;
        let from = self.sample;
        let mut events = self.transitions(t, status, quiet)?;
        if let Some(alert) = self.sample(
            t,
            status["instance"].as_str().unwrap_or_default(),
            Condition::read(status),
            quiet,
        ) {
            events.push(alert.id);
        }
        for id in events.into_iter().filter(|_| !quiet) {
            crate::services::notify(
                &tx,
                "attention",
                &id.to_string(),
                db.read().version,
                t * 1000,
            )?;
        }
        self.count_usage(from, t, db.read().farm.reminders.get(k));
        db.set_private(&format!("observations/{k}"), &serde_json::to_string(&self)?)?;
        db.set_private(&format!("status/{k}"), &serde_json::to_string(status)?)?;
        tx.commit()?;
        Ok(())
    }
}
pub fn summary(db: &Store, k: &str, s: Option<&Value>) -> Result<Value> {
    let w = Watch::load(db, k)?;
    let o = options(db, k)?;
    let t = now();
    let service: Map<_> = db
        .read()
        .farm
        .reminders
        .get(k)
        .into_iter()
        .flatten()
        .map(|(id, r)| (id.clone(), w.progress(r, t)))
        .collect();
    Ok(
        json!({"signals":w.active.values().collect::<Vec<_>>(),"service":service,"condition":s.map(Condition::read).unwrap_or_default(),"recent":w.alerts.front(),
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
    fn activity_clips_at_each_boundary_and_does_not_bridge_gaps() {
        use Condition::*;
        let mut w = Watch::default();
        let end = 40 * DAY;
        for start in [end - 30 * DAY, end - 7 * DAY, end - DAY] {
            w.sample(start - 30, "a", Available, false);
            w.sample(start + 30, "a", Busy, false);
            w.sample(start + 70, "a", Unknown, false);
            w.sample(start + 80, "a", Available, false);
            w.sample(start + 120, "b", Available, false);
            w.sample(start + 135, "b", Busy, false);
            w.sample(start + 145, "b", Occupied, false);
        }
        let w: Watch = serde_json::from_slice(&serde_json::to_vec(&w).unwrap()).unwrap();
        for (period, known, ready, printing, longest) in [
            (Period::Day, 55, 45, 10, 30),
            (Period::Week, 140, 120, 20, 60),
            (Period::Month, 225, 195, 30, 60),
        ] {
            assert_eq!(
                w.activity(end, period),
                Activity {
                    printing,
                    ready,
                    longest_ready: longest,
                    unknown: period.seconds() - known,
                    ..Default::default()
                }
            );
        }
        assert_eq!(w.totals(end)["Available"], 45);
        assert_eq!(w.activity(end + 30 * DAY, Period::Month).unknown, 30 * DAY);
    }

    #[test]
    fn service_cycles_survive_a_restart_and_reset_independently() {
        let task = crate::farm::Reminder {
            task: "Nozzle".into(),
            cycle: "first".into(),
            since: 100_050,
            hours: 1,
            days: Some(2),
        };
        let mut tasks = Map::from([
            ("a".into(), task.clone()),
            (
                "b".into(),
                crate::farm::Reminder {
                    cycle: "second".into(),
                    ..task.clone()
                },
            ),
        ]);
        let mut w = Watch::default();
        let read = |w: &mut Watch, t, session, tasks: &Map<_>| {
            let from = w.sample;
            w.sample(t, session, Condition::Busy, false);
            w.count_usage(from, t, Some(tasks));
        };
        for t in (90..=3690).step_by(60) {
            read(&mut w, t, "a", &tasks);
        }
        assert_eq!(w.progress(&task, 3690)["seconds"], 3589);
        assert_eq!(w.progress(&task, 3690)["due"], false);
        assert_eq!(w.progress(&task, 100 + DAY * 2)["due"], true);
        assert_eq!(w.progress(&task, 101 + DAY * 2)["overdue"], false);
        assert_eq!(w.progress(&task, 101 + DAY * 3)["overdue"], true);
        let mut w: Watch = serde_json::from_slice(&serde_json::to_vec(&w).unwrap()).unwrap();
        read(&mut w, 3700, "b", &tasks);
        read(&mut w, 3711, "b", &tasks);
        assert_eq!(w.progress(&task, 3711)["due"], true);
        assert_eq!(w.progress(&task, 3711)["overdue"], false);
        let a = tasks.get_mut("a").unwrap();
        a.cycle = "replacement".into();
        a.since = 3_715_000;
        assert_eq!(w.progress(a, 3715)["seconds"], 0);
        read(&mut w, 3720, "b", &tasks);
        read(&mut w, 3690, "b", &tasks);
        read(&mut w, 3730, "b", &tasks);
        read(&mut w, 4000, "b", &tasks);
        assert_eq!(
            w.meters,
            Map::from([("replacement".into(), 5), ("second".into(), 3609)])
        );
        assert_eq!(w.progress(&tasks["b"], 4000)["overdue"], true);
    }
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
        assert!(!idle(
            &json!({"state":"FINISHED","job_detail_unavailable":true,"clear":true})
        ));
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
        w.sample(130, "a", Paused, true);
        let paused = json!({"state":"paused","signals":signals::state(signals::Source::Moonraker,&json!("paused"),&Value::Null)});
        assert_eq!(w.transitions(130, &paused, true).unwrap().len(), 1);
        assert!(w.transitions(132, &paused, true).unwrap().is_empty());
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
