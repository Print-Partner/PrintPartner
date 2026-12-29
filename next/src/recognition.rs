//! Device observations are local. Only review by the owner creates journal evidence.
use crate::{
    auth::Access,
    command::{Command, Request},
    domain::*,
    error::*,
    farm::{Action, Phase},
    storage::{Blobs, Store},
    web::Host,
};
use axum::{
    Json,
    extract::{Path, State as App},
    http::HeaderMap,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

#[derive(Serialize, Deserialize, Default)]
struct Cursor {
    destination: Id,
    active: Option<Run>,
    ended: Option<String>,
}
#[derive(Serialize, Deserialize)]
struct Run {
    id: Id,
    printer: Id,
    file: String,
    started: Option<i64>,
    jobs: Vec<Id>,
}
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug)]
#[serde(rename_all = "snake_case")]
enum Outcome {
    Complete,
    Failed,
    Uncertain,
}

#[derive(Serialize, Deserialize)]
struct Hint {
    build: Id,
    plan: Id,
    unit: Option<Id>,
}
#[derive(Serialize, Deserialize)]
struct Review {
    run: Run,
    outcome: Outcome,
    at: i64,
    hint: Option<Hint>,
}

fn filename(s: &str) -> String {
    s.rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(240)
        .collect()
}
fn suggest(state: &State, file: &str) -> Option<Hint> {
    let name = file
        .rsplit_once('.')
        .filter(|(_, ext)| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "gcode" | "bgcode" | "gco" | "3mf"
            )
        })
        .map_or(file, |(n, _)| n);
    let unit = name.rsplit_once("__").map(|(_, id)| id);
    let stem = crate::toolpath::stem(name);
    if stem.is_empty() {
        return None;
    }
    let mut matches = state.builds.iter().filter_map(|(k, b)| {
        let rev = b.revisions.last()?;
        if b.archived {
            return None;
        }
        let found = if let Some(id) = unit {
            b.pieces.iter().any(|u| u.id == id && !u.mark.verified())
        } else {
            rev.plan.parts.iter().any(|p| {
                (crate::toolpath::stem(&p.name) == stem || crate::toolpath::stem(&p.path) == stem)
                    && b.pieces
                        .iter()
                        .any(|u| u.part == p.key && !u.mark.verified())
            })
        };
        found.then(|| Hint {
            build: k.clone(),
            plan: rev.id.clone(),
            unit: unit.map(str::to_owned),
        })
    });
    let first = matches.next()?;
    matches.next().is_none().then_some(first)
}
impl Run {
    fn new(db: &Store, k: &str, destination: &str, file: &str, started: Option<i64>) -> Self {
        // Freeze eligible sends. A later upload of the same name cannot claim an old observation.
        let jobs = db
            .read()
            .farm
            .queue
            .jobs
            .iter()
            .filter(|(_, j)| {
                j.printer == k
                    && j.host.as_deref() == Some(destination)
                    && matches!(j.phase, Phase::Sent | Phase::Unknown)
            })
            .map(|(id, _)| id.clone())
            .collect();
        Self {
            id: Uuid::new_v4().to_string(),
            printer: k.into(),
            file: file.into(),
            started,
            jobs,
        }
    }
    fn end(mut self, db: &Store, outcome: Outcome, at: i64) -> Result<()> {
        let state = db.read();
        self.jobs.retain(|id| {
            state
                .job(id)
                .is_ok_and(|j| !self.file.is_empty() && clean(&j.file.path) == clean(&self.file))
        });
        let hint = if self.jobs.is_empty() {
            suggest(&state, &self.file)
        } else {
            None
        };
        let key = format!("print-review/{}", self.id);
        db.set_private(
            &key,
            &serde_json::to_string(&Review {
                run: self,
                outcome,
                at,
                hint,
            })?,
        )
    }
}

// Called inside the same SQLite transaction as the status sample and watch alerts.
pub fn observe(db: &Store, k: &str, status: &Value) -> Result<()> {
    let Some(destination) = status["binding"].as_str() else {
        return Ok(());
    };
    let state = status["state"]
        .as_str()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let outcome = match state.as_str() {
        "printing" | "running" | "processing" | "paused" | "pause" | "pausing"
        | "filament_change" => None,
        "complete" | "completed" | "finished" | "finish" => Some(Outcome::Complete),
        "error" | "failed" | "aborted" | "stopped" | "fault" | "cancelled" | "canceled" => {
            Some(Outcome::Failed)
        }
        "ready" | "idle" | "standby" => Some(Outcome::Uncertain),
        _ => return Ok(()), // A failed read says nothing about the job.
    };
    if matches!(outcome, Some(Outcome::Complete | Outcome::Uncertain))
        && !crate::monitor::idle(status)
    {
        return Ok(());
    }
    let key = format!("print-cursor/{k}");
    let mut c: Cursor = db
        .private(&key)?
        .map(|s| serde_json::from_str(&s))
        .transpose()?
        .unwrap_or_default();
    let at = status["at"].as_i64().ok_or(Error::Interrupted)?;
    let file = filename(status["file"].as_str().unwrap_or_default());
    if c.destination != destination {
        if let Some(old) = c.active.take() {
            old.end(db, Outcome::Uncertain, at)?
        }
        c = Cursor {
            destination: destination.into(),
            ..Default::default()
        };
        // A printer may still be displaying yesterday's job when we connect.
        if outcome.is_some_and(|o| o != Outcome::Uncertain) {
            c.ended = Some(clean(&file));
            return db.set_private(&key, &serde_json::to_string(&c)?);
        }
    }
    let changed = outcome != Some(Outcome::Uncertain)
        && c.active.as_ref().is_some_and(|run| {
            !run.file.is_empty() && !file.is_empty() && clean(&run.file) != clean(&file)
        });
    if changed && let Some(old) = c.active.take() {
        old.end(db, Outcome::Uncertain, at)?
    }
    if let Some(outcome) = outcome {
        let mut run = match c.active.take() {
            Some(run) => run,
            None if outcome == Outcome::Uncertain
                || file.is_empty()
                || c.ended
                    .as_ref()
                    .is_some_and(|s| s.is_empty() || *s == clean(&file)) =>
            {
                return db.set_private(&key, &serde_json::to_string(&c)?);
            }
            None => Run::new(db, k, destination, &file, None),
        };
        if run.file.is_empty() {
            run.file = file
        }
        c.ended = Some(clean(&run.file));
        run.end(db, outcome, at)?;
    } else {
        c.ended = None;
        let run = c
            .active
            .get_or_insert_with(|| Run::new(db, k, destination, &file, Some(at)));
        if run.file.is_empty() {
            run.file = file
        }
    }
    db.set_private(&key, &serde_json::to_string(&c)?)
}

impl Review {
    fn choices(&self, db: &Store, state: &State) -> Result<(Vec<Id>, Option<Id>, bool)> {
        let mut choices = Vec::new();
        let mut unknown = None;
        let mut recorded = false;
        for id in &self.run.jobs {
            if let Ok(j) = state.job(id) {
                if j.phase == Phase::Unknown {
                    unknown = Some(id.clone())
                }
                // One upload can be run several times before the owner reviews any reports.
                // A job closed manually has no distinct run identity, so keep it blocked.
                let repeat = j.finished.is_some()
                    && self.run.started.is_some()
                    && db
                        .private(&format!("finished-run/{id}"))?
                        .is_some_and(|receipt| receipt != self.run.id);
                if j.finished.is_some() && !repeat {
                    recorded = true
                }
                if (j.phase == Phase::Sent || repeat)
                    && state
                        .valid_units(&j.build, &j.units)
                        .is_ok_and(|plan| plan == j.plan)
                {
                    choices.push(id.clone())
                }
            }
        }
        Ok((choices, unknown, recorded))
    }
    fn current_hint(&self, state: &State) -> Option<&Hint> {
        self.hint.as_ref().filter(|hint| {
            state
                .valid_units(&hint.build, hint.unit.as_slice())
                .is_ok_and(|plan| plan == hint.plan)
        })
    }
}
pub fn pending(db: &Store) -> Result<Vec<Value>> {
    let mut query = db.db.prepare(
        "SELECT value FROM private WHERE key GLOB 'print-review/*' ORDER BY rowid LIMIT 51",
    )?;
    let state = db.read();
    let mut results = vec![];
    for row in query.query_map([], |r| r.get::<_, String>(0))? {
        let item: Review = serde_json::from_str(&row?)?;
        let (jobs, unknown, recorded) = item.choices(db, &state)?;
        let hint = item.current_hint(&state);
        results.push(json!({"id":item.run.id,"printer":item.run.printer,"file":item.run.file,
            "started":item.run.started,"at":item.at,"outcome":item.outcome,"jobs":jobs,
            "unknown":unknown,"recorded":recorded,"hint":hint,"stale":!item.run.jobs.is_empty()&&jobs.is_empty()}))
    }
    Ok(results)
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Decision {
    Dismiss,
    Record {
        base: u64,
        failed: bool,
        job: Option<Id>,
        build: Option<Id>,
        measured: Option<f64>,
    },
}
pub async fn review(
    App(host): App<Host>,
    h: HeaderMap,
    Path(id): Path<Uuid>,
    Json(d): Json<Decision>,
) -> Result<Json<Value>> {
    let mut db = host.store()?;
    if db.device(&h)?.access != Access::Owner {
        return Err(Error::Forbidden);
    }
    let key = format!("print-review/{id}");
    let raw = db.private(&key)?.ok_or_else(|| {
        Error::Conflict(
            "This observation has already been reviewed. Refresh the printer list.".into(),
        )
    })?;
    let item: Review = serde_json::from_str(&raw)?;
    ensure(
        item.run.id == id.to_string(),
        "This observation has changed.",
    )?;
    let Decision::Record {
        base,
        failed,
        job,
        build,
        measured,
    } = d
    else {
        db.db.execute("DELETE FROM private WHERE key=?", [key])?;
        return Ok(Json(json!({"dismissed":true})));
    };
    let state = db.read();
    let (choices, unknown, recorded) = item.choices(&db, &state)?;
    ensure(
        unknown.is_none(),
        "Reconcile this send before recording a print.",
    )?;
    let action = if let Some(job) = job {
        ensure(
            build.is_none() && choices.contains(&job),
            "The matching send changed. Check this job first.",
        )?;
        let j = state.job(&job)?;
        if j.finished.is_some() {
            Action::Evidence {
                name: j.file.path.clone(),
                printer: Some(j.printer.clone()),
                build: Some(j.build.clone()),
                units: j.units.clone(),
                grams: measured.or(j.grams),
                failed,
            }
        } else {
            Action::Finish {
                job,
                failed,
                measured,
            }
        }
    } else {
        ensure(
            !recorded,
            "An outcome is already recorded for this file. Check the job log.",
        )?;
        let units = item
            .current_hint(&state)
            .filter(|hint| Some(&hint.build) == build.as_ref())
            .and_then(|hint| hint.unit.clone())
            .into_iter()
            .collect();
        Action::Evidence {
            name: if item.run.file.is_empty() {
                "Unnamed print".into()
            } else {
                item.run.file
            },
            printer: Some(item.run.printer),
            build,
            units,
            grams: measured,
            failed,
        }
    };
    let receipt = db.commit(
        Request {
            request: id.to_string(),
            base,
            command: Command::Farm { action },
        },
        "owner",
        &Blobs::new(),
    )?;
    host.signal(db.read().version);
    Ok(Json(json!({"receipt":receipt})))
}
