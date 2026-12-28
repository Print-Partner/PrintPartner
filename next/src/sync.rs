use crate::{
    command::{Command, Event, Request},
    domain::*,
    error::*,
    farm::Action,
    storage::{Store, hash},
    web::Host,
};
use axum::{
    Json,
    extract::{Multipart, State as App},
    http::HeaderMap,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeSet;

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Choices {
    pub base: u64,
    pub digest: String,
    pub take: Map<bool>,
}
#[derive(Serialize)]
pub struct Difference {
    pub base: u64,
    pub digest: String,
    pub common: usize,
    pub local: usize,
    pub incoming: Vec<Value>,
    pub applied: usize,
    pub kept: usize,
}
fn canonical(e: &Event) -> Result<String> {
    Ok(serde_json::to_string(&(
        &e.actor,
        e.at,
        &e.input.request,
        &e.input.command,
    ))?)
}
fn scopes(event: &Event) -> Vec<String> {
    use Command::*;
    let op = &event.input.command;
    let mut names = vec![];
    if let Some(k) = op.build_id(&event.input.request) {
        names.push(format!("build/{k}"))
    }
    match op {
        Stock { .. } | Inventory { .. } | Bom { .. } => names.push("stock".to_string()),
        Settings { .. } => names.push("settings".to_string()),
        Source { source, .. }
        | Publish {
            source: Some(source),
            ..
        } => names.push(format!("source/{source}")),
        SavePreset {
            preset: Some(k), ..
        }
        | EditPreset { preset: k, .. } => names.push(format!("kit/{k}")),
        Archive { builds, .. } => names.extend(builds.iter().map(|k| format!("build/{k}"))),
        Farm { .. } => names.push("farm".to_string()),
        Category { .. } => names.push("categories".to_string()),
        _ => {}
    }
    names
}
fn split(events: &[Event]) -> Result<Map<String>> {
    let mut out = Map::new();
    for e in events {
        out.insert(e.input.request.clone(), hash(canonical(e)?.as_bytes()));
        if let Command::KeepLocal { change, digest, .. } = &e.input.command {
            out.entry(change.clone()).or_insert_with(|| digest.clone());
        }
    }
    Ok(out)
}
fn local_only(e: &Event, state: &State) -> bool {
    match &e.input.command {
        Command::Farm {
            action: Action::Claim { .. } | Action::Outcome { .. } | Action::Reconcile { .. },
        } => true,
        Command::Settings { settings } => settings.integrations != state.settings.integrations,
        _ => false,
    }
}
impl Store {
    pub fn sync(&mut self, data: &[u8], choices: Option<&Choices>) -> Result<Difference> {
        let package = self.package(data)?;
        ensure(
            self.library_id()? == package.overview.library,
            "This is a different workshop. Start from a full backup of this library.",
        )?;
        ensure(
            package.overview.missing.is_empty(),
            "New geometry is missing. Use a full transfer.",
        )?;
        let local = self.events()?;
        let known = split(&local)?;
        let remote = split(&package.events)?;
        for (id, digest) in &remote {
            ensure(
                known.get(id).is_none_or(|d| d == digest),
                "A receipt was reused with different contents. Keep both originals.",
            )?
        }
        let common = package
            .events
            .iter()
            .filter(|e| known.contains_key(&e.input.request))
            .count();
        ensure(
            common > 0 || local.is_empty() && package.events.is_empty(),
            "The copies have no shared verified history.",
        )?;
        let ours: Vec<_> = local
            .iter()
            .filter(|e| !remote.contains_key(&e.input.request))
            .collect();
        let mut changed = Map::<Vec<_>>::new();
        for e in &ours {
            for k in scopes(e) {
                changed.entry(k).or_default().push(&e.input.command)
            }
        }
        let mut report = Difference {
            base: self.state.version,
            digest: package.overview.digest,
            common,
            local: ours.len(),
            incoming: vec![],
            applied: 0,
            kept: 0,
        };
        let mut incoming = vec![];
        let mut next = (*self.state).clone();
        let mut origin = State::default();
        let mut seen = BTreeSet::new();
        for e in &package.events {
            origin.apply(e)?;
            let id = &e.input.request;
            if known.contains_key(id) {
                continue;
            }
            let mut candidate = e.clone();
            candidate.input.base = next.version;
            let fields = scopes(e);
            let conflicts = fields
                .iter()
                .filter_map(|k| changed.get(k))
                .flatten()
                .collect::<Vec<_>>();
            let external = local_only(e, &next);
            let mut trial = next.clone();
            let err = if external {
                Some("Keep local service settings and printer attempts. No external operation is replayed.".to_string())
            } else if let Err(error) = trial.apply(&candidate) {
                Some(error.to_string())
            } else if let Command::Accept { build, .. } = &e.input.command {
                let intended = origin
                    .build(build)?
                    .revisions
                    .last()
                    .ok_or(Error::Interrupted)?;
                let simulated = trial
                    .build(build)?
                    .revisions
                    .last()
                    .ok_or(Error::Interrupted)?;
                (intended.ids != simulated.ids || intended.plan != simulated.plan).then_some(
                    "This would accept a different draft. Review your local plan separately."
                        .to_string(),
                )
            } else {
                None
            };
            let conflict = !conflicts.is_empty() || err.is_some();
            if choices.is_none() {
                report.incoming.push(json!({"id":id,"message":origin.history.last().ok_or(Error::Interrupted)?.message,"command":e.input.command,"local":conflicts,"reason":err,"conflict":conflict}));
            }
            let apply = if let Some(decision) = choices {
                seen.insert(id);
                *decision
                    .take
                    .get(id)
                    .ok_or_else(|| Error::Conflict("Review every incoming change.".into()))?
            } else {
                err.is_none()
            };
            if apply {
                if let Some(message) = err {
                    return Err(Error::Conflict(message));
                }
                next = trial;
                incoming.push(candidate);
                report.applied += 1
            } else {
                let other = canonical(e)?;
                let decision = Event {
                    at: chrono::Utc::now().timestamp_millis(),
                    actor: "owner".into(),
                    input: Request {
                        request: uuid::Uuid::new_v4().to_string(),
                        base: next.version,
                        command: Command::KeepLocal {
                            change: id.clone(),
                            digest: hash(other.as_bytes()),
                            other,
                        },
                    },
                };
                next.apply(&decision)?;
                incoming.push(decision);
                report.kept += 1;
            }
        }
        if let Some(decision) = choices {
            ensure(
                report.digest == decision.digest,
                "The archive differs from the one you reviewed.",
            )?;
            if !incoming.is_empty() {
                ensure(
                    report.base == decision.base && seen.len() == decision.take.len(),
                    "The local library changed. Compare the files again.",
                )?;
                self.append_all(&incoming, &package.blobs, crate::backup::Append::Sync)?;
            }
        }
        Ok(report)
    }
}
pub async fn review(
    App(host): App<Host>,
    h: HeaderMap,
    mut body: Multipart,
) -> Result<Json<Difference>> {
    host.owner(&h)?;
    let mut file = None;
    let mut choices = None;
    let bad = || Error::Invalid("Choose one Print Partner transfer.".into());
    while let Some(field) = body.next_field().await.map_err(|_| bad())? {
        match field.name() {
            Some("file") if file.is_none() => file = Some(field.bytes().await.map_err(|_| bad())?),
            Some("choices") if choices.is_none() => {
                choices = Some(serde_json::from_slice::<Choices>(
                    &field.bytes().await.map_err(|_| bad())?,
                )?)
            }
            _ => return Err(bad()),
        }
    }
    let data = file.ok_or_else(bad)?;
    tokio::task::spawn_blocking(move || {
        let mut db = host.store()?;
        if db.device(&h)?.access != crate::auth::Access::Owner {
            return Err(Error::Forbidden);
        }
        let result = db.sync(&data, choices.as_ref())?;
        if choices.is_some() {
            host.signal(db.read().version)
        }
        Ok(Json(result))
    })
    .await
    .map_err(|_| Error::Interrupted)?
}
