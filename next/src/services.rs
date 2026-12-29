//! Connection details and pending network effects belong to this host alone.
//! A journal restore or offline exchange never schedules network activity.
use crate::{
    auth::Access,
    checkoff::Move,
    command::{Command, Event, Request},
    domain::*,
    error::*,
    farm::Action,
    sources::{client, limited},
    stock::{Change, Spool},
    storage::{Blobs, Store, hash},
    web::Host,
};
use axum::{
    Json,
    extract::{Path, State as App},
    http::HeaderMap,
};
use reqwest::{RequestBuilder, Url};
use rusqlite::{OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::BTreeSet, time::Duration};

const TYPES: [&str; 3] = ["spoolman", "webhook", "discord"];
#[derive(Deserialize, Serialize, Default, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct Service {
    enabled: bool,
    endpoint: String,
    token: String,
    automatic: bool,
    events: BTreeSet<String>,
}
fn provider(endpoint: &str) -> String {
    hash(endpoint.as_bytes())
}
fn slot(name: &str) -> String {
    format!("service/{name}")
}
fn config(db: &Store, name: &str) -> Result<Service> {
    let raw = db
        .local_secret(&slot(name))?
        .ok_or_else(|| Error::Conflict("Enable the service on this host first.".into()))?;
    let s: Service = serde_json::from_str(&raw)?;
    ensure(s.enabled, "This service is disabled.")?;
    Ok(s)
}
fn auth(r: RequestBuilder, c: &Service) -> RequestBuilder {
    if c.token.is_empty() {
        r
    } else {
        r.bearer_auth(&c.token)
    }
}
pub async fn configure(
    App(host): App<Host>,
    h: HeaderMap,
    Path(name): Path<String>,
    Json(mut s): Json<Service>,
) -> Result<Json<Value>> {
    host.owner(&h)?;
    require(TYPES.contains(&name.as_str()), "Unknown service.")?;
    let db = host.store()?;
    let mut meta = Value::Null;
    if s.enabled {
        require(
            s.endpoint.len() <= 2048
                && s.token.len() <= 1024
                && s.events.iter().all(|v| {
                    matches!(
                        v.as_str(),
                        "attention"
                            | "accepted"
                            | "inspected"
                            | "finished"
                            | "failed"
                            | "published"
                    )
                }),
            "Check these connection details.",
        )?;
        let url = Url::parse(&s.endpoint)
            .map_err(|_| Error::Invalid("Enter an absolute service URL.".into()))?;
        require(
            url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none(),
            "Remove login details, queries and fragments.",
        )?;
        if name == "discord" {
            let path: Vec<_> = url.path().split('/').collect();
            require(
                url.origin().ascii_serialization() == "https://discord.com"
                    && path.len() == 5
                    && path[1] == "api"
                    && path[2] == "webhooks"
                    && path[3].parse::<u64>().is_ok()
                    && !path[4].is_empty()
                    && s.token.is_empty(),
                "Enter a Discord webhook URL.",
            )?;
            key(path[4])?;
        } else {
            let origin = crate::devices::local_url(&url.origin().ascii_serialization())?;
            if name == "spoolman" {
                require(
                    url.path() == "/",
                    "Enter the Spoolman server address without a path.",
                )?;
                s.endpoint = origin.origin().ascii_serialization()
            }
        }
        if name != "spoolman" {
            require(!s.events.is_empty(), "Choose one or more events.")?
        }
        meta = json!({"account":provider(&s.endpoint),"automatic":s.automatic,"events":s.events});
    } else {
        s = Service::default()
    }
    if name == "spoolman" {
        db.invalidate_inventory(&host, "")?;
    }
    db.set_local_secret(&slot(&name), &serde_json::to_string(&s)?)?;
    db.set_private(&slot(&name), &meta.to_string())?;
    Ok(Json(json!({"enabled":s.enabled})))
}
pub async fn list(App(host): App<Host>, h: HeaderMap) -> Result<Json<Value>> {
    host.owner(&h)?;
    let db = host.store()?;
    let mut active = Map::new();
    for k in TYPES {
        if let Some(v) = db.private(&slot(k))? {
            let meta: Value = serde_json::from_str(&v)?;
            if !meta.is_null() {
                active.insert(k.to_owned(), meta);
            }
        }
    }
    let mut stmt=db.db.prepare("SELECT id,service,details,status,at FROM outbox ORDER BY status IN ('unknown','failed','pending','review') DESC,at DESC,rowid DESC LIMIT 500")?;
    let mut rows = stmt.query([])?;
    let mut history = vec![];
    while let Some(r) = rows.next()? {
        let details: Value = serde_json::from_str(&r.get::<_, String>(2)?)?;
        history.push(json!({"id":r.get::<_,String>(0)?,"service":r.get::<_,String>(1)?,"details":details,"status":r.get::<_,String>(3)?,"at":r.get::<_,i64>(4)?}))
    }
    Ok(Json(json!({"active":active,"history":history})))
}

#[derive(Deserialize)]
struct SpoolInfo {
    id: u64,
    filament: Filament,
    remaining_weight: Option<f64>,
    #[serde(default)]
    archived: bool,
}
#[derive(Deserialize)]
struct Filament {
    name: Option<String>,
    material: Option<String>,
    color_hex: Option<String>,
}
impl Store {
    fn invalidate_inventory(&self, host: &Host, reading: &str) -> Result<()> {
        self.set_private("spool-reading", reading)?;
        host.signal(self.read().version);
        Ok(())
    }
    pub(crate) fn stock_account(&self) -> Result<String> {
        Ok(self
            .private("spool-reading")?
            .and_then(|s| s.strip_prefix("current/").map(str::to_owned))
            .unwrap_or_default())
    }
    /// Keep recorded balances in the workshop, even when this host has no current reading.
    pub(crate) fn planning_stock(&self) -> Result<(std::sync::Arc<State>, String)> {
        let mut state = self.read();
        let account = self.stock_account()?;
        let stale =
            |s: &Spool| !s.provider.is_empty() && s.provider != account && s.grams.is_some();
        if state.stock.spools.values().any(stale) {
            for spool in std::sync::Arc::make_mut(&mut state)
                .stock
                .spools
                .values_mut()
                .filter(|s| stale(s))
            {
                spool.grams = None;
            }
        }
        Ok((state, account))
    }
}
impl State {
    pub fn inventory(&mut self, account: &str, spools: &[Spool]) -> Result<String> {
        key(account)?;
        require(
            spools.len() <= 5000 && account.len() == 64,
            "Check the Spoolman inventory.",
        )?;
        let mut seen = BTreeSet::new();
        for s in spools {
            require(
                s.provider == account
                    && s.remote.parse::<u64>().is_ok()
                    && seen.insert(s.remote.as_str()),
                "A provider spool has conflicting identities.",
            )?;
            let id = format!("sm-{account}-{}", s.remote);
            let prior = self.stock.spools.contains_key(&id).then(|| id.clone());
            self.record_stock(
                &Change::Spool {
                    spool: s.clone(),
                    id: prior,
                },
                &id,
            )?;
        }
        for s in self
            .stock
            .spools
            .values_mut()
            .filter(|s| s.provider == account && !seen.contains(s.remote.as_str()))
        {
            s.grams = None
        }
        Ok(format!("Updated {} Spoolman spools", spools.len()))
    }
}
pub async fn refresh(App(host): App<Host>, h: HeaderMap) -> Result<Json<Value>> {
    host.owner(&h)?;
    let request_id = uuid::Uuid::new_v4().to_string();
    let (c, base) = {
        let db = host.store()?;
        let c = config(&db, "spoolman")?;
        ensure(
            !db.db.query_row(
                "SELECT EXISTS(SELECT 1 FROM outbox WHERE service='spoolman' AND status='sending')",
                [],
                |row| row.get::<_, bool>(0),
            )?,
            "Finish the current deduction before refreshing.",
        )?;
        // A failed read must not leave the previous balance available for routing.
        db.invalidate_inventory(&host, &request_id)?;
        (c, db.read().version)
    };
    let request = auth(client(8)?.get(format!("{}/api/v1/spool", c.endpoint)), &c);
    let raw = limited(request.send().await?, 8 * 1024 * 1024).await?;
    let items: Vec<SpoolInfo> = serde_json::from_slice(&raw)?;
    let account = provider(&c.endpoint);
    let mut spools = Vec::new();
    let mut skipped = 0;
    for s in items.into_iter().filter(|s| !s.archived) {
        let (Some(material), Some(rgb)) = (s.filament.material, s.filament.color_hex) else {
            skipped += 1;
            continue;
        };
        let rgb = rgb.trim_start_matches('#');
        if ![6, 8].contains(&rgb.len())
            || !rgb.bytes().all(|b| b.is_ascii_hexdigit())
            || material.trim().is_empty()
        {
            skipped += 1;
            continue;
        }
        spools.push(Spool {
            remote: s.id.to_string(),
            provider: account.clone(),
            grams: s.remaining_weight,
            color: format!("#{}", &rgb[..6]),
            label: format!(
                "{} #{}",
                s.filament.name.unwrap_or_else(|| material.clone()),
                s.id
            ),
            material,
        })
    }
    let mut db = host.store()?;
    if db.device(&h)?.access != Access::Owner {
        return Err(Error::Forbidden);
    }
    ensure(
        c == config(&db, "spoolman")? && db.private("spool-reading")?.as_ref() == Some(&request_id),
        "The service changed while reading inventory.",
    )?;
    let n = spools.len();
    let result = db.commit(
        Request {
            base,
            request: request_id,
            command: Command::Inventory {
                provider: account,
                spools,
            },
        },
        "owner",
        &Blobs::new(),
    )?;
    host.signal(db.read().version);
    Ok(Json(json!({"receipt":result,"count":n,"skipped":skipped})))
}

fn meta(tx: &Transaction, name: &str) -> Result<Value> {
    let raw: Option<String> = tx
        .query_row("SELECT value FROM private WHERE key=?", [slot(name)], |r| {
            r.get(0)
        })
        .optional()?;
    Ok(raw
        .map(|raw| serde_json::from_str(&raw))
        .transpose()?
        .unwrap_or_default())
}
pub(crate) fn record(tx: &Transaction, state: &State, e: &Event) -> Result<()> {
    let burst = &e.input.request;
    let kind = match &e.input.command {
        Command::Inventory { provider, .. } => {
            tx.execute(
                "INSERT OR REPLACE INTO private VALUES('spool-reading',?)",
                [format!("current/{provider}")],
            )?;
            return Ok(());
        }
        Command::Accept { .. } => "accepted",
        Command::Publish { .. } => "published",
        Command::Farm {
            action: Action::Finish { failed, .. },
        } => {
            if *failed {
                "failed"
            } else {
                "finished"
            }
        }
        Command::Check {
            change: Move::Undo { burst },
            ..
        } => {
            tx.execute("DELETE FROM outbox WHERE service='spoolman' AND burst=? AND status IN ('review','pending','skipped')",[burst])?;
            return Ok(());
        }
        Command::Check {
            change: Move::Inspect { evidence, good, .. },
            build,
        } => {
            let cfg = meta(tx, "spoolman")?;
            if let (Some(account), Some(ev)) = (cfg["account"].as_str(), evidence) {
                let record = &state.farm.evidence[ev];
                let b = state.build(build)?;
                let parts: Map<_> = b
                    .accepted()?
                    .parts
                    .iter()
                    .map(|p| (p.key.clone(), p.spool.as_deref()))
                    .collect();
                let mut counts = Map::<usize>::new();
                let selected: BTreeSet<_> = good.iter().collect();
                for u in b.pieces.iter().filter(|u| selected.contains(&u.id)) {
                    *counts
                        .entry(parts[&u.part].unwrap_or_default().to_owned())
                        .or_default() += 1;
                }
                for (k, n) in counts {
                    let spool = state.stock.spools.get(&k).filter(|s| s.provider == account);
                    let grams = record
                        .grams
                        .filter(|g| *g > 0.0 && !record.units.is_empty())
                        .map(|g| g * n as f64 / record.units.len() as f64);
                    let id = hash(&serde_json::to_vec(&(ev, &k))?);
                    let detail = json!({"build":build,"event":"inspected","spool":k,"remote":spool.map(|s|&s.remote),"grams":grams,"units":n,"evidence":ev});
                    let status = if spool.is_none() || grams.is_none() {
                        "skipped"
                    } else if cfg["automatic"] == true {
                        "pending"
                    } else {
                        "review"
                    };
                    tx.execute(
                        "INSERT OR IGNORE INTO outbox VALUES(?,'spoolman',?,?,?,?,?)",
                        params![id, account, burst, detail.to_string(), status, e.at],
                    )?;
                }
            }
            "inspected"
        }
        _ => return Ok(()),
    };
    notify(tx, kind, burst, state.version, e.at)
}
pub(crate) fn notify(
    tx: &Transaction,
    kind: &str,
    burst: &str,
    version: u64,
    at: i64,
) -> Result<()> {
    for name in ["webhook", "discord"] {
        let cfg = meta(tx, name)?;
        if let Some(account) = cfg["account"].as_str()
            && cfg["events"]
                .as_array()
                .is_some_and(|l| l.iter().any(|v| v == kind))
        {
            let id = hash(format!("{name}/{burst}").as_bytes());
            let content = json!({"event":kind,"version":version,"at":at});
            tx.execute(
                "INSERT INTO outbox VALUES(?,?,?,?,?,'pending',?)",
                params![id, name, account, burst, content.to_string(), at],
            )?;
        }
    }
    Ok(())
}

pub async fn answer(
    App(host): App<Host>,
    h: HeaderMap,
    Path((id, decision)): Path<(String, String)>,
) -> Result<Json<Value>> {
    host.owner(&h)?;
    let db = host.store()?;
    let status = match decision.as_str() {
        "deducted" => "applied",
        "dismiss" => "dismissed",
        "send" | "retry" => "pending",
        _ => return Err(Error::Invalid("Choose a delivery action.".into())),
    };
    let n=db.db.execute("UPDATE outbox SET status=? WHERE id=? AND ((status='review' AND ?3 IN ('send','dismiss')) OR (status IN ('unknown','failed') AND ?3 IN ('retry','dismiss')) OR (status='unknown' AND service='spoolman' AND ?3='deducted'))",params![status,id,decision])?;
    ensure(
        n == 1,
        "This delivery has already changed. Refresh the log.",
    )?;
    Ok(Json(json!({"state":status})))
}

struct Delivery {
    id: Id,
    name: String,
    details: Value,
    account: String,
}
fn next(db: &Store) -> Result<Option<Delivery>> {
    let row=db.db.query_row("SELECT id,service,details,account FROM outbox WHERE status='pending' ORDER BY at,rowid LIMIT 1",[],|r|Ok((r.get(0)?,r.get(1)?,r.get::<_,String>(2)?,r.get(3)?))).optional()?;
    row.map(|(id, name, detail, account)| {
        Ok(Delivery {
            id,
            name,
            details: serde_json::from_str(&detail)?,
            account,
        })
    })
    .transpose()
}
async fn deliver(host: &Host, d: &mut Delivery) -> Result<()> {
    let c = {
        let db = host.store()?;
        let c = config(&db, &d.name)?;
        ensure(
            d.account == provider(&c.endpoint),
            "This delivery belongs to a different service.",
        )?;
        if d.name == "spoolman" {
            db.invalidate_inventory(host, "")?;
        }
        c
    };
    let http = client(8)?;
    let req=match d.name.as_str(){
        "spoolman"=>{
            let remote=d.details["remote"].as_str().and_then(|v|v.parse::<u64>().ok()).ok_or(Error::Interrupted)?;
            let url=format!("{}/api/v1/spool/{remote}",c.endpoint);
            let result=auth(http.get(&url),&c).send().await?;
            let before:SpoolInfo=serde_json::from_slice(&limited(result,512*1024).await?)?;
            ensure(before.id==remote&&!before.archived,"This spool is unavailable.")?;
            d.details["before"]=json!(before.remaining_weight);
            auth(http.put(format!("{url}/use")),&c).json(&json!({"use_weight":d.details["grams"]}))
        }
        "webhook"=>auth(http.post(&c.endpoint),&c).json(&d.details),
        "discord"=>http.post(&c.endpoint).json(&json!({"content":format!("Print Partner • {}",d.details["event"].as_str().ok_or(Error::Interrupted)?),"allowed_mentions":{"parse":[]}})),
        _=>return Err(Error::Interrupted)
    };
    {
        let db = host.store()?;
        ensure(
            config(&db, &d.name)? == c,
            "The service changed during preparation.",
        )?;
        if d.name == "spoolman" {
            // A parallel refresh may have completed during the preflight read.
            db.invalidate_inventory(host, "")?;
        }
        let n = db.db.execute(
            "UPDATE outbox SET status='sending', details=? WHERE id=? AND status='pending'",
            params![d.details.to_string(), d.id],
        )?;
        if n == 0 {
            return Ok(());
        }
    }
    let status = match req.send().await {
        Ok(r) if r.status().is_success() => "applied",
        Ok(_) => "failed",
        Err(e) if e.is_connect() || e.is_builder() => "failed",
        Err(_) => "unknown",
    };
    host.store()?.db.execute(
        "UPDATE outbox SET status=? WHERE id=? AND status='sending'",
        params![status, d.id],
    )?;
    Ok(())
}
pub async fn worker(host: Host) {
    loop {
        let item = host.store().and_then(|db| next(&db));
        match item {
            Ok(Some(mut d)) => {
                if deliver(&host, &mut d).await.is_err() {
                    let saved=host.store().and_then(|db|Ok(db.db.execute("UPDATE outbox SET status=CASE status WHEN 'sending' THEN 'unknown' ELSE 'failed' END WHERE id=? AND status IN ('pending','sending')",[d.id])?));
                    if saved.is_err() {
                        eprintln!("Unable to record delivery status. Check the data directory.");
                        return;
                    }
                }
            }
            Ok(None) => tokio::time::sleep(Duration::from_secs(1)).await,
            Err(_) => {
                eprintln!("Delivery processing paused. Check the data directory.");
                return;
            }
        }
    }
}
