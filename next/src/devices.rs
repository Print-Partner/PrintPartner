use crate::{
    auth::now,
    command::{Command, Request},
    domain::*,
    error::*,
    farm::{Action, Driver, Phase, Printer},
    files::inspect,
    sources::{client, limited},
    storage::{Blobs, Store, hash},
    toolpath::preview,
    web::Host,
};
use axum::{
    Json,
    extract::{Multipart, Path, State as App},
    http::HeaderMap,
};
use reqwest::{
    RequestBuilder, Url,
    multipart::{Form, Part},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{net::IpAddr, time::Duration};

use crate::monitor::{
    idle,
    signals::{self, Source},
};
#[derive(Serialize, Deserialize, Default, Clone, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct Connection {
    enabled: bool,
    endpoint: String,
    user: String,
    secret: String,
    serial: String,
    certificate: String,
}
pub fn local_url(endpoint: &str) -> Result<Url> {
    let url = Url::parse(endpoint).map_err(|_| {
        Error::Invalid("Enter an HTTP or HTTPS address with a local IP and port.".into())
    })?;
    let address = url
        .host_str()
        .unwrap_or("")
        .trim_matches(['[', ']'])
        .parse::<IpAddr>();
    let local = match address {
        Ok(IpAddr::V4(v)) => v.is_private() || v.is_loopback(),
        Ok(IpAddr::V6(v)) => v.is_unique_local() || v.is_loopback(),
        Err(_) => false,
    };
    require(
        local
            && matches!(url.scheme(), "http" | "https")
            && url.port() != Some(0)
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
            && url.path() == "/",
        "Use a private LAN or loopback IP with no path or credentials.",
    )?;
    Ok(url)
}
fn enabled(db: &Store) -> Result<()> {
    ensure(
        db.read().settings.integrations.contains("farm"),
        "Enable Farm communication in Settings first.",
    )
}
fn get(db: &Store, k: &str) -> Result<Connection> {
    let value = db.local_secret(&format!("printer/{k}"))?;
    Ok(value
        .map(|v| serde_json::from_str(&v))
        .transpose()?
        .unwrap_or_default())
}
fn binding(k: &str, c: &Connection, driver: Driver) -> Result<String> {
    Ok(hash(&serde_json::to_vec(&(
        k,
        &c.endpoint,
        &c.serial,
        driver,
    ))?))
}
fn live(db: &Store, k: &str) -> Result<(Printer, Connection)> {
    enabled(db)?;
    let printer = db.read().printer(k)?.clone();
    let c = get(db, k)?;
    ensure(
        c.enabled && printer.driver != Driver::Manual,
        "Enable the printer connection first.",
    )?;
    local_url(&c.endpoint)?;
    Ok((printer, c))
}
fn valid_ca(pem: &str) -> bool {
    let Some(body) = pem
        .trim()
        .strip_prefix("-----BEGIN CERTIFICATE-----")
        .and_then(|s| s.strip_suffix("-----END CERTIFICATE-----"))
    else {
        return false;
    };
    if !body
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b.is_ascii_whitespace() || b"+/=".contains(&b))
    {
        return false;
    }
    let mut data = pem.trim().as_bytes();
    let Some(Ok(cert)) = rustls_pemfile::certs(&mut data).next() else {
        return false;
    };
    tokio_rustls::rustls::RootCertStore::empty()
        .add(cert)
        .is_ok()
}
pub async fn connection_info(
    App(host): App<Host>,
    h: HeaderMap,
    Path(k): Path<Id>,
) -> Result<Json<Value>> {
    host.owner(&h)?;
    let db = host.store()?;
    let driver = db.read().printer(&k)?.driver;
    let (c, unavailable) = match get(&db, &k) {
        Ok(c) => (c, false),
        Err(_) => (Connection::default(), true),
    };
    let certificate = if driver == Driver::Bambu && valid_ca(&c.certificate) {
        c.certificate
    } else {
        String::new()
    };
    Ok(Json(
        json!({"endpoint":c.endpoint,"user":c.user,"serial":c.serial,"certificate":certificate,"unavailable":unavailable}),
    ))
}
pub async fn configure(
    App(host): App<Host>,
    h: HeaderMap,
    Path(k): Path<Id>,
    Json(mut c): Json<Connection>,
) -> Result<Json<Value>> {
    host.owner(&h)?;
    let db = host.store()?;
    let state = db.read();
    let p = state.printer(&k)?;
    let address_only = !c.enabled
        && !c.endpoint.is_empty()
        && c.user.is_empty()
        && c.secret.is_empty()
        && c.serial.is_empty()
        && c.certificate.is_empty();
    let old = match get(&db, &k) {
        Ok(value) => value,
        Err(_) if (!c.enabled && !address_only) || !c.secret.is_empty() => Connection::default(),
        Err(e) => return Err(e),
    };
    if c.endpoint.is_empty() && !c.enabled {
        c = Connection {
            enabled: false,
            ..old
        }
    } else {
        if c.enabled {
            enabled(&db)?
        }
        let url = local_url(&c.endpoint)?;
        c.endpoint = url.origin().ascii_serialization();
        require(
            p.driver != Driver::Manual
                && c.user.len() <= 128
                && c.secret.len() <= 1024
                && c.certificate.len() <= 32768,
            "Check driver and connection details.",
        )?;
        if address_only {
            enabled(&db)?;
            ensure(
                old.endpoint.is_empty(),
                "The connection changed. Reopen it before saving.",
            )?;
        }
        if p.driver == Driver::Bambu && !address_only {
            key(&c.serial)?;
            require(
                valid_ca(&c.certificate),
                "Provide one public LAN printer CA certificate in PEM format.",
            )?
        } else {
            c.certificate.clear();
        }
        if c.endpoint == old.endpoint && c.secret.is_empty() {
            c.secret = old.secret
        }
        if p.driver == Driver::Bambu && c.enabled {
            require(!c.secret.is_empty(), "Enter the LAN access code.")?;
        }
        if p.driver == Driver::HomeAssistant {
            key(&c.serial)?;
            require(
                c.serial.contains('.') && !c.secret.is_empty(),
                "Enter a Home Assistant entity and access token.",
            )?
        }
        ensure(
            !state
                .farm
                .queue
                .jobs
                .values()
                .any(|j| j.printer == k && j.phase == Phase::Unknown),
            "Reconcile outstanding sends before changing the destination.",
        )?;
    }
    db.set_local_secret(&format!("printer/{k}"), &serde_json::to_string(&c)?)?;
    crate::monitor::Watch::load(&db, &k)?.record(&db, &k, &Value::Null)?;
    Ok(Json(json!({"enabled":c.enabled})))
}
pub async fn targets(
    App(host): App<Host>,
    h: HeaderMap,
    Path(job): Path<Id>,
) -> Result<Json<Value>> {
    host.reader(&h)?;
    let db = host.store()?;
    let (state, _) = db.planning_stock()?;
    let j = state.job(&job)?;
    let mut candidates = vec![];
    for (k, reason) in state.candidates(j) {
        let p = state.printer(&k)?;
        let status = cached_status(&db, &host, &k)?;
        let available =
            live(&db, &k).is_ok() && matches!(p.driver, Driver::Moonraker | Driver::PrusaLink);
        let (priority, readiness) = if !available {
            (3, "Manual handoff or disabled")
        } else if let Some(s) = status {
            if !idle(&s) {
                (2, "Busy or unavailable")
            } else if s["clear"] == true {
                (0, "Confirmed clear")
            } else {
                (1, "Check bed")
            }
        } else {
            (2, "Status unknown")
        };
        let rank = if reason.starts_with("Matched") {
            priority
        } else {
            4
        };
        candidates.push(json!({"printer":k,"reason":reason,"readiness":readiness,"rank":rank,"selected":j.printer==k}))
    }
    candidates.sort_by_key(|a| a["rank"].as_u64());
    Ok(Json(json!({"targets":candidates,"base":state.version})))
}
pub async fn info(App(host): App<Host>, h: HeaderMap) -> Result<Json<Value>> {
    let owner = host.reader(&h)?.access == crate::auth::Access::Owner;
    let db = host.store()?;
    let (state, _) = db.planning_stock()?;
    let mut devices = Map::new();
    for (k, p) in &state.farm.printers {
        let c = match get(&db, k) {
            Ok(c) => c,
            Err(_) => {
                devices.insert(k.clone(),json!({"enabled":false,"configured":true,"unavailable":true,"status":null,"watch":crate::monitor::summary(&db,k,None)?}));
                continue;
            }
        };
        let status = cached_status(&db, &host, k)?;
        devices.insert(k.clone(),json!({"enabled":c.enabled&&enabled(&db).is_ok(),"binding":binding(k,&c,p.driver)?,"configured":!c.endpoint.is_empty(),"status":status,"watch":crate::monitor::summary(&db,k,status.as_ref())?}));
    }
    let stored = db.read();
    let saved = (!std::sync::Arc::ptr_eq(&state, &stored)).then(|| stored.suggestions());
    let suggestions = state.route_suggestions(saved.as_ref());
    Ok(Json(
        json!({"devices":devices,"base":state.version,"suggestions":suggestions,"reviews":if owner {crate::recognition::pending(&db)?}else{vec![]}}),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActivityQuery {
    range: crate::monitor::Period,
}
pub async fn activity(
    App(host): App<Host>,
    h: HeaderMap,
    axum::extract::Query(q): axum::extract::Query<ActivityQuery>,
) -> Result<Json<Value>> {
    host.reader(&h)?;
    let db = host.store()?;
    let (state, _) = db.planning_stock()?;
    let t = now();
    let mut rows = Map::new();
    for (k, p) in &state.farm.printers {
        let ready = !p.offline
            && !p.maintenance
            && matches!(p.driver, Driver::Moonraker | Driver::PrusaLink)
            && confirmed_ready(&db, &host, k)?;
        let waiting = ready
            && state.farm.queue.jobs.values().any(|j| {
                j.phase == Phase::Queued
                    && (!j.locked || j.printer == *k)
                    && state.builds.get(&j.build).is_some_and(|b| {
                        b.draft.is_none()
                            && b.accepted()
                                .is_ok_and(|plan| !(state.settings.orders && plan.order.hold))
                    })
                    && state.demand(j, k, &Map::new()).is_ok()
            });
        let seconds = crate::monitor::activity(&db, k, t, q.range)?;
        rows.insert(
            k.clone(),
            json!({"seconds":seconds,"ready":ready,"waiting":waiting}),
        );
    }
    Ok(Json(
        json!({"base":state.version,"at":t,"duration":q.range.seconds(),"devices":rows}),
    ))
}
fn confirmed_ready(db: &Store, host: &Host, k: &str) -> Result<bool> {
    let Ok((p, c)) = live(db, k) else {
        return Ok(false);
    };
    let binding = binding(k, &c, p.driver)?;
    Ok(cached_status(db, host, k)?
        .is_some_and(|s| s["binding"] == binding && s["clear"] == true && idle(&s)))
}

fn auth(builder: RequestBuilder, c: &Connection) -> RequestBuilder {
    if c.secret.is_empty() {
        builder
    } else {
        builder.header("x-api-key", &c.secret)
    }
}
async fn prusa(
    builder: RequestBuilder,
    c: &Connection,
    route: &str,
    body: Option<&[u8]>,
) -> Result<RequestBuilder> {
    if c.user.is_empty() {
        return Ok(auth(builder, c));
    }
    let answer = client(5)?
        .get(format!("{}/api/v1/status", c.endpoint))
        .send()
        .await?;
    if answer.status().is_success() {
        return Ok(builder);
    }
    let error = || Error::Invalid("Check the PrusaLink digest challenge and user.".into());
    let raw = answer
        .headers()
        .get("www-authenticate")
        .and_then(|v| v.to_str().ok())
        .ok_or_else(error)?;
    let mut prompt = digest_auth::parse(raw).map_err(|_| error())?;
    let method = if body.is_some() {
        digest_auth::HttpMethod::PUT
    } else {
        digest_auth::HttpMethod::GET
    };
    let context = digest_auth::AuthContext::new_with_method(
        c.user.as_str(),
        c.secret.as_str(),
        route,
        body,
        method,
    );
    let value = prompt.respond(&context).map_err(|_| error())?.to_string();
    Ok(builder.header("authorization", value))
}
const BAMBU_PORT: u16 = 8883;

impl Connection {
    // Bambu always uses MQTT over TLS. An omitted port has the same
    // destination as the explicit port in an announcement.
    fn bambu_target(&self) -> Result<(String, u16)> {
        let url = local_url(&self.endpoint)?;
        Ok((
            url.host_str().ok_or(Error::Interrupted)?.to_owned(),
            url.port().unwrap_or(BAMBU_PORT),
        ))
    }
}

async fn bambu(c: &Connection) -> Result<Value> {
    use rumqttc::{AsyncClient, Event, MqttOptions, Packet, QoS, Transport};
    let (host, port) = c.bambu_target()?;
    let mut options = MqttOptions::new(format!("pp-{}", uuid::Uuid::new_v4().simple()), host, port);
    options.set_transport(Transport::tls(
        c.certificate.as_bytes().to_vec(),
        None,
        None,
    ));
    options.set_credentials("bblp", &c.secret);
    let (client, mut events) = AsyncClient::new(options, 8);
    let bad = || {
        Error::Conflict(
            "Bambu LAN status unavailable. Check the reported serial, CA and access code.".into(),
        )
    };
    client
        .subscribe(format!("device/{}/report", c.serial), QoS::AtMostOnce)
        .await
        .map_err(|_| bad())?;
    tokio::time::timeout(Duration::from_secs(12),async{
        loop{
            if let Event::Incoming(Packet::Publish(message))=events.poll().await.map_err(|_|bad())?{
                let data:Value=serde_json::from_slice(&message.payload)?;
                let p=&data["print"];
                if let Some(state)=p["gcode_state"].as_str(){
                    let mut slots=Vec::new();
                    if let Some(ams)=p["ams"]["ams"].as_array(){
                        for a in ams.iter().take(16){
                            for s in a["tray"].as_array().into_iter().flatten().take(8){
                                slots.push(json!({"module":a["id"],"slot":s["id"],"material":s["tray_type"],"color":s["tray_color"]}))
                            }
                        }
                    }
                    return Ok(json!({"state":state,"percent":p["mc_percent"],"file":p["subtask_name"],"slots":slots,"signals":signals::bambu(p),"hms_reported":p["hms"].is_array(),"error_reported":!p["print_error"].is_null()}))
                }
            }
        }
    }).await.map_err(|_|bad())?
}
fn prusa_file(job: &Value) -> Option<&str> {
    [
        &job["file"]["display_name"],
        &job["file"]["name"],
        &job["filename"],
        &job["file"]["path"],
    ]
    .into_iter()
    .filter_map(Value::as_str)
    .find(|name| !name.trim().is_empty())
}

async fn prusa_job(c: &Connection, status: &Value) -> Result<Value> {
    let path = "/api/v1/job";
    let req = client(5)?.get(format!("{}{path}", c.endpoint));
    let reply = prusa(req, c, path, None).await?.send().await?;
    // We only ask when status implies a job. A missing or empty response
    // cannot confirm that a previous alert cleared or a print finished.
    let detail: Value = serde_json::from_slice(&limited(reply, 512 * 1024).await?)?;
    ensure(
        status["job"]["id"].is_null()
            || detail["id"].is_null()
            || status["job"]["id"] == detail["id"],
        "The printer changed jobs during the status check.",
    )?;
    Ok(detail)
}
async fn read_status(p: &Printer, c: &Connection) -> Result<Value> {
    if p.driver == Driver::Bambu {
        return bambu(c).await;
    }
    if p.driver == Driver::HomeAssistant {
        let query = client(8)?
            .get(format!("{}/api/states/{}", c.endpoint, c.serial))
            .bearer_auth(&c.secret);
        let v: Value = serde_json::from_slice(&limited(query.send().await?, 1024 * 1024).await?)?;
        require(
            v["entity_id"] == c.serial && v["state"].is_string(),
            "Check the configured Home Assistant entity.",
        )?;
        let a = &v["attributes"];
        let pct = a
            .get("progress")
            .or_else(|| a.get("percent"))
            .and_then(|v| {
                v.as_f64()
                    .or_else(|| v.as_str()?.trim_end_matches('%').parse().ok())
            })
            .filter(|v| (0.0..=100.0).contains(v));
        return Ok(
            json!({"state":v["state"],"signals":signals::state(Source::HomeAssistant,&v["state"],&Value::Null),"percent":pct,"file":a["filename"].as_str().or(a["file"].as_str())}),
        );
    }
    let moon = p.driver == Driver::Moonraker;
    let path = if moon {
        "/printer/objects/query?print_stats&display_status&extruder&heater_bed"
    } else {
        "/api/v1/status"
    };
    let query = client(8)?.get(format!("{}{path}", c.endpoint));
    let query = if moon {
        auth(query, c)
    } else {
        prusa(query, c, path, None).await?
    };
    let raw: Value = serde_json::from_slice(&limited(query.send().await?, 2 * 1024 * 1024).await?)?;
    let value = if moon {
        let v = &raw["result"]["status"];
        json!({"state":v["print_stats"]["state"],"signals":signals::state(Source::Moonraker,&v["print_stats"]["state"],&v["print_stats"]["message"]),"file":v["print_stats"]["filename"],"percent":v["display_status"]["progress"].as_f64().map(|v|v*100.),"nozzle":v["extruder"]["temperature"],"bed":v["heater_bed"]["temperature"]})
    } else {
        let state = &raw["printer"]["state"];
        let mut file = prusa_file(&raw["job"]).map(str::to_owned);
        let mut unavailable = false;
        let mut job_state = raw["job"]["state"].clone();
        let has_state = |v: &Value| v.as_str().is_some_and(|s| !s.trim().is_empty());
        if (file.is_none() || !has_state(&job_state))
            && (raw["job"].is_object()
                || matches!(
                    state
                        .as_str()
                        .unwrap_or_default()
                        .to_ascii_lowercase()
                        .as_str(),
                    "printing" | "paused" | "finished"
                ))
        {
            match prusa_job(c, &raw).await {
                Ok(job) => {
                    if has_state(&job["state"]) {
                        job_state = job["state"].clone();
                    }
                    if file.is_none() {
                        file = prusa_file(&job).map(str::to_owned);
                    }
                    unavailable = file.is_none() || !has_state(&job_state);
                }
                Err(Error::Conflict(message)) => return Err(Error::Conflict(message)),
                Err(_) => unavailable = true,
            }
        }
        let mut signals = signals::state(Source::PrusaLink, state, &Value::Null);
        let detail = signals::state(Source::PrusaLink, &job_state, &Value::Null);
        if !detail.is_empty()
            && !job_state
                .as_str()
                .unwrap_or_default()
                .eq_ignore_ascii_case(state.as_str().unwrap_or_default())
        {
            signals.extend(detail);
        }
        json!({"state":state,"file":file,"job_detail_unavailable":unavailable,"signals":signals,"percent":raw["job"]["progress"],"nozzle":raw["printer"]["temp_nozzle"],"bed":raw["printer"]["temp_bed"]})
    };
    require(
        value["state"].is_string(),
        "The printer returned an unrecognized state.",
    )?;
    Ok(value)
}
fn cached_status(db: &Store, host: &Host, k: &str) -> Result<Option<Value>> {
    let status = db
        .private(&format!("status/{k}"))?
        .map(|raw| serde_json::from_str::<Value>(&raw))
        .transpose()?;
    Ok(status.filter(|s| {
        s["instance"] == host.instance.to_string()
            && s["at"]
                .as_i64()
                .is_some_and(|at| (0..90).contains(&(now() - at)))
    }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BedReview {
    observed: uuid::Uuid,
    clear: bool,
}

pub async fn bed(
    App(host): App<Host>,
    h: HeaderMap,
    Path(k): Path<Id>,
    Json(review): Json<BedReview>,
) -> Result<Json<Value>> {
    let db = host.store()?;
    if db.device(&h)?.access != crate::auth::Access::Owner {
        return Err(Error::Forbidden);
    }
    live(&db, &k)?;
    let changed =
        || Error::Conflict("Printer status changed. Refresh and check the bed again.".into());
    let mut status = cached_status(&db, &host, &k)?.ok_or_else(changed)?;
    if !idle(&status) || status["observed"] != review.observed.to_string() {
        return Err(changed());
    }
    status["clear"] = json!(review.clear);
    status["checked_at"] = json!(now());
    status["observed"] = json!(uuid::Uuid::new_v4());
    crate::monitor::Watch::load(&db, &k)?.record(&db, &k, &status)?;
    Ok(Json(status))
}
async fn refresh(host: &Host, k: &str) -> Result<Value> {
    let (p, c, prior) = {
        let db = host.store()?;
        let (p, c) = live(&db, k)?;
        (p, c, db.private(&format!("status/{k}"))?)
    };
    let result = read_status(&p, &c).await;
    let db = host.store()?;
    let (target, current) = live(&db, k)?;
    ensure(
        prior == db.private(&format!("status/{k}"))?,
        "A newer status was recorded. Refresh the printer.",
    )?;
    ensure(
        p.driver == target.driver && c == current,
        "Printer settings changed.",
    )?;
    let mut status = result
        .as_ref()
        .cloned()
        .unwrap_or_else(|_| json!({"state":"unreachable"}));
    let watch = crate::monitor::Watch::load(&db, k)?;
    watch.resolve(&mut status)?;
    let previous = cached_status(&db, host, k)?;
    // A different job, a failed read or an interruption invalidates physical confirmation.
    let same = previous.filter(|prev| {
        idle(&status) && prev["state"] == status["state"] && prev["file"] == status["file"]
    });
    status["clear"] = json!(same.as_ref().is_some_and(|prev| prev["clear"] == true));
    status["checked_at"] = same
        .as_ref()
        .map(|prev| prev["checked_at"].clone())
        .unwrap_or_default();
    status["can_check"] = json!(idle(&status));
    status["binding"] = json!(binding(k, &c, p.driver)?);
    status["instance"] = json!(host.instance);
    status["observed"] = same
        .map(|prev| prev["observed"].clone())
        .unwrap_or_else(|| json!(uuid::Uuid::new_v4()));
    status["at"] = json!(now());
    watch.record(&db, k, &status)?;
    result?;
    Ok(status)
}
pub async fn status(App(host): App<Host>, h: HeaderMap, Path(k): Path<Id>) -> Result<Json<Value>> {
    host.owner(&h)?;
    Ok(Json(refresh(&host, &k).await?))
}
pub async fn poll(host: Host) {
    loop {
        let printers = if let Ok(s) = host.store() {
            let state = s.read();
            state
                .farm
                .printers
                .keys()
                .filter(|k| live(&s, k).is_ok())
                .cloned()
                .collect::<Vec<_>>()
        } else {
            return;
        };
        let mut pending = tokio::task::JoinSet::new();
        for id in printers {
            if pending.len() >= 12 {
                pending.join_next().await;
            }
            let host = host.clone();
            pending.spawn(async move { refresh(&host, &id).await });
        }
        while pending.join_next().await.is_some() {}
        tokio::time::sleep(Duration::from_secs(30)).await
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Stage {
    build: Id,
    base: u64,
    request: Id,
    printer: Id,
    minutes: u32,
    #[serde(default)]
    start: bool,
    binding: Option<Id>,
}
pub async fn stage(
    App(host): App<Host>,
    h: HeaderMap,
    Path(mode): Path<String>,
    mut form: Multipart,
) -> Result<Json<Value>> {
    host.owner(&h)?;
    let bad =
        || Error::Invalid("Attach one .gcode, .gco or .bgcode toolpath and queue details.".into());
    let mut meta = None;
    let mut file = None;
    while let Some(field) = form.next_field().await.map_err(|_| bad())? {
        if field.name() == Some("meta") && meta.is_none() {
            meta = Some(serde_json::from_slice::<Stage>(
                &field.bytes().await.map_err(|_| bad())?,
            )?)
        } else if field.name() == Some("file") && file.is_none() {
            let name = field.file_name().ok_or_else(bad)?.to_owned();
            let data = field.bytes().await.map_err(|_| bad())?;
            require(
                data.len() <= 64 * 1024 * 1024
                    && !data.is_empty()
                    && name.len() <= 180
                    && !name.contains('/'),
                "Use a plain filename and a file up to 64 MiB.",
            )?;
            file = Some((name, data))
        } else {
            return Err(bad());
        }
    }
    let m = meta.ok_or_else(bad)?;
    let (name, data) = file.ok_or_else(bad)?;
    tokio::task::spawn_blocking(move || {
        let state = host.store()?.read();
        let lower = name.to_ascii_lowercase();
        require(
            [".gcode", ".gco", ".bgcode"]
                .iter()
                .any(|ext| lower.ends_with(ext)),
            bad().to_string(),
        )?;
        let info = inspect(&name, &data)?;
        let report = preview(state.build(&m.build)?, &data)?;
        if mode == "preview" {
            return Ok(Json(json!({"report":report,"version":state.version})));
        }
        require(mode == "stage", "Select preview or stage.")?;
        ensure(
            m.binding.as_ref() == Some(&report.binding),
            "The toolpath or linked copies changed. Preview again.",
        )?;
        let files = Blobs::from([(info.hash.clone(), data.to_vec())]);
        let action = Action::Stage {
            build: m.build,
            printer: m.printer,
            file: info,
            units: report.units,
            grams: report.grams,
            minutes: m.minutes,
            start: m.start,
        };
        let result = host.change(
            &h,
            Request {
                request: m.request,
                base: m.base,
                command: Command::Farm { action },
            },
            &files,
        )?;
        Ok(Json(json!(result)))
    })
    .await
    .map_err(|_| Error::Interrupted)?
}
async fn request(
    p: &Printer,
    c: &Connection,
    name: &str,
    bytes: Vec<u8>,
    start: bool,
) -> Result<RequestBuilder> {
    let http = client(120)?;
    if p.driver == Driver::Moonraker {
        let file = Part::bytes(bytes).file_name(name.to_string());
        let form = Form::new()
            .part("file", file)
            .text("root", "gcodes")
            .text("print", start.to_string());
        Ok(auth(
            http.post(format!("{}/server/files/upload", c.endpoint))
                .multipart(form),
            c,
        ))
    } else if p.driver == Driver::PrusaLink {
        let mut url = local_url(&c.endpoint)?;
        url.path_segments_mut()
            .map_err(|_| Error::Interrupted)?
            .extend(["api", "v1", "files", "usb", name]);
        let builder = http
            .put(url.clone())
            .header("content-type", "application/octet-stream")
            .header("print-after-upload", if start { "?1" } else { "?0" })
            .header("overwrite", "?0");
        Ok(prusa(builder, c, url.path(), Some(&bytes))
            .await?
            .body(bytes))
    } else {
        Err(Error::Forbidden)
    }
}
// Unknown is the durable state before the only request with an external effect.
async fn send_once(
    req: RequestBuilder,
    driver: Driver,
    start: bool,
) -> Option<(bool, &'static str)> {
    let r = req.send().await.ok()?;
    if r.status() == reqwest::StatusCode::REQUEST_TIMEOUT {
        return None;
    }
    if r.status().is_client_error() {
        return Some((false, "Printer refused upload"));
    }
    if !r.status().is_success() {
        return None;
    }
    let raw = limited(r, 1024 * 1024).await.ok()?;
    if driver == Driver::Moonraker {
        let data = serde_json::from_slice::<Value>(&raw).ok()?;
        data["item"]["path"].as_str()?;
        if start && data["print_started"] != true {
            return None;
        }
    } else if !raw.is_empty() {
        let data: Value = serde_json::from_slice(&raw).ok()?;
        if !data.is_object() || data.get("error").is_some() {
            return None;
        }
    }
    Some((true, "Printer acknowledged the request"))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Dispatch {
    job: Id,
    base: u64,
    observed: Option<uuid::Uuid>,
    binding: Id,
    start: bool,
    confirm: bool,
}
pub async fn dispatch(
    App(host): App<Host>,
    h: HeaderMap,
    Json(q): Json<Dispatch>,
) -> Result<Json<Value>> {
    host.owner(&h)?;
    require(q.confirm, "Confirm this specific upload.")?;
    let (p, c, job, bytes) = {
        let db = host.store()?;
        let state = db.read();
        let j = state.job(&q.job)?;
        state.ready(j)?;
        let (p, c) = live(&db, &j.printer)?;
        ensure(
            q.base == state.version
                && q.start == j.start
                && binding(&j.printer, &c, p.driver)? == q.binding,
            "Review the file, target and start choice.",
        )?;
        require(
            matches!(p.driver, Driver::PrusaLink | Driver::Moonraker),
            "This driver supports status or manual handoff only.",
        )?;
        (p, c, j.clone(), db.file(&j.file.hash)?)
    };
    let status = refresh(&host, &job.printer).await?;
    ensure(
        idle(&status),
        "Printer is busy or its readiness is unknown.",
    )?;
    let send = request(&p, &c, &job.file.path, bytes, job.start).await?;
    let attempt = uuid::Uuid::new_v4().to_string();
    {
        let mut db = host.store()?;
        if db.device(&h)?.access != crate::auth::Access::Owner {
            return Err(Error::Forbidden);
        }
        let (printer, latest) = live(&db, &job.printer)?;
        ensure(
            binding(&job.printer, &latest, printer.driver)? == q.binding
                && c.secret == latest.secret
                && c.user == latest.user,
            "The connection changed before admission.",
        )?;
        if job.start {
            let checked = cached_status(&db, &host, &job.printer)?;
            ensure(
                checked.as_ref().is_some_and(|v| {
                    v["clear"] == true
                        && idle(v)
                        && q.observed.is_some_and(|id| v["observed"] == id.to_string())
                }),
                "Confirm the clear bed on this printer before starting.",
            )?;
            crate::monitor::Watch::load(&db, &job.printer)?.record(
                &db,
                &job.printer,
                &Value::Null,
            )?;
        }
        let action = Action::Claim {
            job: q.job.clone(),
            host: q.binding,
        };
        let mut active = host.sending.lock().map_err(|_| Error::Interrupted)?;
        db.commit(
            Request {
                base: q.base,
                request: attempt.clone(),
                command: Command::Farm { action },
            },
            "owner",
            &Blobs::new(),
        )?;
        active.insert(attempt.clone());
        host.signal(db.read().version);
    }
    // A closed browser must not abandon a known reply. A killed process leaves
    // only the durable unknown outcome. No startup path runs this function.
    tokio::spawn(async move{
        let result=send_once(send,p.driver,job.start).await;
        let mut db=host.store()?;
        host.sending.lock().map_err(|_|Error::Interrupted)?.remove(&attempt);
        if let Some((sent,reason))=result{
            let action=Action::Outcome{job:q.job,attempt,sent,reason:reason.into()};
            let base=db.read().version;
            db.commit(Request{base,request:uuid::Uuid::new_v4().to_string(),command:Command::Farm{action}},"printer",&Blobs::new())?;
            host.signal(base+1);
        }
        Ok(Json(json!({"outcome":result.map(|r|r.1).unwrap_or("Outcome unknown. Check the printer before reconciling.")})))
    }).await.map_err(|_|Error::Interrupted)?
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reconcile {
    base: u64,
    job: Id,
    attempt: Id,
    sent: bool,
}
pub async fn reconcile(
    App(host): App<Host>,
    h: HeaderMap,
    Json(q): Json<Reconcile>,
) -> Result<Json<History>> {
    host.owner(&h)?;
    ensure(
        !host
            .sending
            .lock()
            .map_err(|_| Error::Interrupted)?
            .contains(&q.attempt),
        "Wait for the in-flight request to finish.",
    )?;
    let action = Action::Reconcile {
        job: q.job,
        attempt: q.attempt,
        sent: q.sent,
    };
    Ok(Json(host.change(
        &h,
        Request {
            base: q.base,
            request: uuid::Uuid::new_v4().to_string(),
            command: Command::Farm { action },
        },
        &Blobs::new(),
    )?))
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Group {
    request: Id,
    base: u64,
    prints: Vec<Id>,
    confirm: bool,
}
pub async fn inspections(
    App(host): App<Host>,
    h: HeaderMap,
    Json(q): Json<Group>,
) -> Result<Json<Value>> {
    use crate::{backup::Append, checkoff::Move, command::Event};
    host.owner(&h)?;
    key(&q.request)?;
    require(
        q.confirm && distinct(&q.prints) && (1..=100).contains(&q.prints.len()),
        "Confirm 1 to 100 distinct print records.",
    )?;
    let mut db = host.store()?;
    let marker = format!("inspection/{}", q.request);
    let digest = hash(&serde_json::to_vec(&q)?);
    if let Some(prior) = db.private(&marker)? {
        ensure(
            prior == digest,
            "This inspection receipt has already been used.",
        )?;
    } else {
        let s = db.read();
        ensure(q.base == s.version, "Review the latest outstanding pieces.")?;
        let at = chrono::Utc::now().timestamp_millis();
        let mut changes = vec![];
        let mut count = Map::<usize>::new();
        for u in s
            .farm
            .evidence
            .values()
            .filter(|r| r.dismissed.is_none() && r.verified.is_none())
            .flat_map(|r| &r.units)
        {
            *count.entry(u.clone()).or_default() += 1
        }
        for id in &q.prints {
            let e = s
                .farm
                .evidence
                .get(id)
                .ok_or_else(|| Error::Missing("This print is missing.".into()))?;
            ensure(
                !e.failed && !e.units.is_empty() && e.build.is_some(),
                "Inspect failed or unmatched prints individually.",
            )?;
            ensure(
                e.units.iter().all(|u| count.get(u) == Some(&1)),
                "Two prints claim the same copy. Review them individually.",
            )?;
            let change = Move::Inspect {
                evidence: Some(id.clone()),
                good: e.units.clone(),
                retry: vec![],
                plate: None,
                batch: None,
            };
            let command = Command::Check {
                build: e.build.clone().ok_or(Error::Interrupted)?,
                change,
            };
            let input = Request {
                request: hash(format!("inspection/{}/{id}", q.request).as_bytes()),
                base: q.base + changes.len() as u64,
                command,
            };
            changes.push(Event {
                actor: "owner".into(),
                at,
                input,
            });
        }
        db.append_all(
            &changes,
            &Blobs::new(),
            Append::Inspection {
                key: &marker,
                digest: &digest,
            },
        )?;
        host.signal(db.read().version);
    }
    Ok(Json(json!({"confirmed":q.prints.len()})))
}

// Never send credentials during discovery or address checks. Check the
// current owner and Farm permission again after the network wait.
#[derive(Deserialize)]
pub struct Lookup {
    printer: Option<Id>,
    driver: Option<Driver>,
}

impl Lookup {
    fn driver(&self, db: &Store, headers: &HeaderMap) -> Result<Driver> {
        if db.device(headers)?.access != crate::auth::Access::Owner {
            return Err(Error::Forbidden);
        }
        enabled(db)?;
        match (&self.printer, self.driver) {
            (Some(id), None) => Ok(db.read().printer(id)?.driver),
            (None, Some(driver)) => Ok(driver),
            _ => Err(Error::Invalid(
                "Choose a printer or connection type.".into(),
            )),
        }
    }
}

mod probe;
pub use probe::{identify, review_address};
mod discovery;
pub use discovery::{PrinterDns, PrinterName, nearby};
