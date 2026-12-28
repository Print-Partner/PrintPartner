//! One-way intake. Only this module knows the earlier SQLite and tar formats.
mod input;
mod layout;
mod read;
use crate::{
    backup::Append,
    command::{Command, Event, Request},
    domain::*,
    error::*,
    production::Prior,
    storage::{Blobs, Store, hash},
    web::Host,
};
use axum::{
    Json,
    body::Bytes,
    extract::{Path, State as App},
    http::HeaderMap,
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, path::Path as FsPath};

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct PlanHistory {
    pub revisions: Vec<Revision>,
    pub draft: Option<Plan>,
    pub marks: Map<Mark>,
    pub layouts: Vec<Prior>,
    pub archived: bool,
}

impl State {
    pub(crate) fn bring_build(&mut self, id: &str, from: &PlanHistory, at: i64) -> Result<String> {
        ensure(
            !self.builds.contains_key(id),
            "The build is already present.",
        )?;
        let mut build = Build {
            started: at,
            draft: from.draft.clone(),
            archived: from.archived,
            ..Build::default()
        };
        if let Some(p) = &build.draft {
            self.validate_plan(p)?
        }
        let mut revision_ids = BTreeSet::new();
        for r in &from.revisions {
            self.validate_plan(&r.plan)?;
            key(&r.id)?;
            require(
                revision_ids.insert(&r.id)
                    && distinct(&r.ids)
                    && r.ids.len()
                        == r.plan
                            .parts
                            .iter()
                            .map(|p| p.quantity as usize)
                            .sum::<usize>(),
                "The previous plan and its copy IDs disagree.",
            )?;
            for k in &r.ids {
                key(k)?
            }
            build.revisions.push(r.clone());
        }
        let name = build.working()?.name.clone();
        if let Some(r) = build.revisions.last() {
            let mut units = r.ids.iter();
            for p in &r.plan.parts {
                for number in 1..=p.quantity {
                    let token = units.next().ok_or(Error::Interrupted)?;
                    build.pieces.push(Piece {
                        id: token.clone(),
                        part: p.key.clone(),
                        number,
                        mark: from.marks.get(token).copied().unwrap_or_default(),
                        pending: false,
                        last: id.into(),
                    });
                }
            }
        }
        let current: BTreeSet<_> = build.pieces.iter().map(|u| &u.id).collect();
        ensure(
            from.marks.keys().all(|k| current.contains(k)),
            "Progress belongs to an unknown copy.",
        )?;
        let mut seen = BTreeSet::new();
        for l in &from.layouts {
            key(&l.id)?;
            require(seen.insert(&l.id), "Repeated plate revision.")?;
            let revision = build
                .revisions
                .iter()
                .find(|r| r.id == l.plan)
                .ok_or_else(|| Error::Invalid("A plate refers to an unknown plan.".into()))?;
            self.validate_saved_layout(revision, &l.plates)?;
        }
        build.production.saved = from.layouts.clone();
        if let Some(last) = build.production.saved.last()
            && build.revisions.last().is_some_and(|r| r.id == last.plan)
        {
            let prior = build.production.saved.pop().ok_or(Error::Interrupted)?;
            build.production.plan = prior.plan;
            build.production.revision = prior.id;
            build.production.plates = prior.plates;
        }
        self.builds.insert(id.to_owned(), build.into());
        Ok(format!(
            "Imported {name} · {} accepted revisions",
            from.revisions.len()
        ))
    }
}

#[derive(Default, Serialize, Debug)]
pub struct Report {
    pub digest: String,
    pub schema: u32,
    pub builds: usize,
    pub revisions: usize,
    pub drafts: usize,
    pub sources: usize,
    pub files: usize,
    pub copies: usize,
    pub verified: usize,
    pub fitted: usize,
    pub plates: usize,
    pub printers: usize,
    pub history: usize,
    pub warnings: Vec<String>,
}

#[derive(Default)]
pub struct Transfer {
    pub report: Report,
    events: Vec<Event>,
    blobs: Blobs,
    colours: Map<String>,
    state: State,
}
impl Transfer {
    fn push(&mut self, request: String, at: i64, command: Command) -> Result<()> {
        let event = Event {
            at,
            actor: "import".into(),
            input: Request {
                base: self.state.version,
                request,
                command,
            },
        };
        self.state.apply(&event)?;
        self.events.push(event);
        Ok(())
    }
    pub fn inspect_file(path: &FsPath) -> Result<Self> {
        let contents = input::copy(path)?;
        read::workshop(contents)
    }
    pub fn inspect_archive(bytes: &[u8]) -> Result<Self> {
        read::workshop(input::archive(bytes)?)
    }
    pub fn commit(self, db: &mut Store, confirm: &str) -> Result<Report> {
        ensure(db.read().version == 0, "Import needs an empty workshop.")?;
        ensure(
            confirm == self.report.digest,
            "The copy changed. Inspect it again.",
        )?;
        let library = db.library_id()?;
        db.append_all(&self.events, &self.blobs, Append::Restore(&library))?;
        Ok(self.report)
    }
}
pub async fn import(
    App(host): App<Host>,
    h: HeaderMap,
    Path(action): Path<String>,
    bytes: Bytes,
) -> Result<Json<Report>> {
    host.owner(&h)?;
    let _permit = host
        .rendering
        .clone()
        .try_acquire_owned()
        .map_err(|_| Error::Conflict("Another file operation is running.".into()))?;
    let report = tokio::task::spawn_blocking(move || {
        let transfer = Transfer::inspect_archive(&bytes)?;
        if action == "inspect" {
            return Ok(Json(transfer.report));
        }
        let mut store = host.store()?;
        if store.device(&h)?.access != crate::auth::Access::Owner {
            return Err(Error::Forbidden);
        }
        let report = transfer.commit(&mut store, &action)?;
        host.signal(store.read().version);
        Ok(Json(report))
    })
    .await
    .map_err(|_| Error::Interrupted)??;
    Ok(report)
}
