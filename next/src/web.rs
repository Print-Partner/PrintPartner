use crate::{auth::*, command::*, domain::*, error::*, files::*, planning::Resolution, storage::*};
use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Multipart, Path, Request as HttpRequest, State as App},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{
        Html, IntoResponse, Response, Sse,
        sse::{Event as Notice, KeepAlive},
    },
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    convert::Infallible,
    sync::{Arc, Mutex, MutexGuard},
};
use tokio::sync::watch;
use tokio_stream::{StreamExt, wrappers::WatchStream};

#[derive(Clone)]
pub struct Host {
    db: Arc<Mutex<Store>>,
    changes: watch::Sender<u64>,
    pub origin: String,
    pub(crate) alias: Option<String>,
    pub(crate) instance: uuid::Uuid,
    pub desktop: Option<Arc<crate::sharing::Desktop>>,
    pub folders: crate::folders::Folders,
    pub cad: Option<std::path::PathBuf>,
    pub rendering: Arc<tokio::sync::Semaphore>,
    pub native: Option<Arc<Vec<crate::slicing::Native>>>,
    pub profiles: crate::profiles::Library,
    pub printer_dns: Option<crate::devices::PrinterDns>,
    pub printer_names: Arc<[crate::devices::PrinterName]>,
    pub sending: Arc<Mutex<std::collections::BTreeSet<Id>>>,
}
impl Host {
    pub fn new(db: Store, origin: String) -> Self {
        let (changes, _) = watch::channel(db.read().version);
        Self {
            instance: uuid::Uuid::new_v4(),
            db: Arc::new(Mutex::new(db)),
            changes,
            origin,
            alias: None,
            cad: None,
            desktop: None,
            folders: Default::default(),
            rendering: Arc::new(tokio::sync::Semaphore::new(1)),
            native: None,
            profiles: Default::default(),
            printer_dns: None,
            printer_names: Default::default(),
            sending: Default::default(),
        }
    }
    pub fn store(&self) -> Result<MutexGuard<'_, Store>> {
        self.db.lock().map_err(|_| Error::Interrupted)
    }
    pub fn reader(&self, h: &HeaderMap) -> Result<Device> {
        let device = self.store()?.device(h)?;
        if device.access == Access::Assistant {
            return Err(Error::Forbidden);
        }
        Ok(device)
    }
    pub fn owner(&self, h: &HeaderMap) -> Result<Device> {
        let d = self.reader(h)?;
        if d.access != Access::Owner {
            return Err(Error::Forbidden);
        }
        Ok(d)
    }
    pub fn signal(&self, version: u64) {
        self.changes.send_replace(version);
    }
    pub fn change(&self, h: &HeaderMap, req: Request, files: &Blobs) -> Result<History> {
        let mut s = self.store()?;
        if s.device(h)?.access != Access::Owner {
            return Err(Error::Forbidden);
        }
        let history = s.commit(req, "owner", files)?;
        self.signal(s.read().version);
        Ok(history)
    }
}

pub fn router(host: Host) -> Router {
    Router::new()
        .route(
            "/",
            get(|| async { Html(include_str!("../ui/index.html")) }),
        )
        .route(
            "/site.css",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/css")],
                    include_str!("../ui/site.css"),
                )
            }),
        )
        .route(
            "/models.js",
            get(|| async { script(include_str!("../ui/models.js")) }),
        )
        .route(
            "/app.js",
            get(|| async {
                script(concat!(
                    include_str!("../ui/app.js"),
                    "\n",
                    include_str!("../ui/builds.js"),
                    "\n",
                    include_str!("../ui/plan.js"),
                    "\n",
                    include_str!("../ui/parts-list.js"),
                    "\n",
                    include_str!("../ui/library.js"),
                    "\n",
                    include_str!("../ui/bench.js"),
                    "\n",
                    include_str!("../ui/stock.js"),
                    "\n",
                    include_str!("../ui/production.js"),
                    "\n",
                    include_str!("../ui/filename.js"),
                    "\n",
                    include_str!("../ui/connections.js"),
                    "\n",
                    include_str!("../ui/farm-tools.js"),
                    "\n",
                    include_str!("../ui/activity.js"),
                    "\n",
                    include_str!("../ui/cameras.js"),
                    "\n",
                    include_str!("../ui/printer-setup.js"),
                    "\n",
                    include_str!("../ui/workshop.js"),
                    "\n",
                    include_str!("../ui/recognition.js"),
                    "\n",
                    include_str!("../ui/settings.js"),
                    "\n",
                    include_str!("../ui/integrations.js"),
                    "\n",
                    include_str!("../ui/profiles.js"),
                    "\n",
                    include_str!("../ui/brief.js"),
                    "\nstart().catch(fail);"
                ))
            }),
        )
        .route("/api/folders", get(crate::folders::list))
        .route(
            "/api/folders/{id}",
            get(crate::folders::inspect).post(crate::folders::accept),
        )
        .route(
            "/api/legacy/{action}",
            post(crate::legacy::import).layer(DefaultBodyLimit::max(1024 * 1024 * 1024)),
        )
        .route(
            "/health/version",
            get(|| async { Json(crate::release::identity()) }),
        )
        .route("/health", get(|| async { "Print Partner ready" }))
        .route("/api/login", post(login))
        .route("/api/session", get(session))
        .route(
            "/api/sharing",
            get(crate::sharing::status).post(crate::sharing::change),
        )
        .route(
            "/api/desktop",
            get(crate::launcher::info).post(crate::launcher::update),
        )
        .route("/api/window", get(window_events).post(window_reply))
        .route("/api/browser", post(crate::launcher::open))
        .route("/api/redeem", post(redeem))
        .route("/api/sharing/check", post(crate::sharing::check))
        .route("/api/logout", post(logout))
        .route("/api/password", post(change_password))
        .route("/api/devices", get(devices))
        .route("/api/revoke/{id}", post(revoke))
        .route("/api/pair", post(pair))
        .route("/api/assistant-key", post(assistant_key))
        .route(
            "/api/codex",
            get(crate::codex::status).post(crate::codex::change),
        )
        .route("/api/state", get(state))
        .route("/api/changes", get(stream))
        .route(
            "/api/command",
            post(command).layer(DefaultBodyLimit::max(8 * 1024 * 1024)),
        )
        .route(
            "/api/kit/{build}/{source}/{digest}/{mode}",
            get(crate::kit::suggest),
        )
        .route("/api/machine/{id}/{kind}", get(crate::machine::mesh))
        .route("/api/machine/{id}", get(crate::machine::display))
        .route(
            "/mcp",
            post(crate::assistant::rpc).layer(DefaultBodyLimit::max(8 * 1024 * 1024)),
        )
        .route("/api/proposals", get(crate::assistant::pending))
        .route(
            "/api/proposals/{id}/{decision}",
            post(crate::assistant::respond),
        )
        .route(
            "/api/slicer",
            get(crate::slicing::list).post(crate::slicing::configure),
        )
        .route(
            "/api/profiles",
            get(crate::profiles::list).post(crate::profiles::edit),
        )
        .route("/api/slicer/start", post(crate::slicing::start))
        .route("/api/slicer/handoff", post(crate::slicing::handoff))
        .route("/api/slicer/result/{id}", get(crate::slicing::result))
        .route("/api/slicer/{action}/{id}", post(crate::slicing::control))
        .route("/api/services", get(crate::services::list))
        .route("/api/services/{name}", post(crate::services::configure))
        .route(
            "/api/deliveries/{id}/{decision}",
            post(crate::services::answer),
        )
        .route("/api/spoolman", post(crate::services::refresh))
        .route(
            "/api/watch/{printer}",
            get(crate::monitor::review).post(crate::monitor::save),
        )
        .route("/api/watch/{printer}/{alert}", post(crate::monitor::seen))
        .route("/api/photo/{printer}", post(crate::monitor::photo))
        .route("/api/targets/{job}", get(crate::devices::targets))
        .route("/api/farm", get(crate::devices::info))
        .route("/api/activity", get(crate::devices::activity))
        .route("/api/observations/{id}", post(crate::recognition::review))
        .route("/api/printer-address", post(crate::devices::review_address))
        .route("/api/nearby/{printer}", post(crate::devices::nearby))
        .route(
            "/api/nearby/by-driver/{driver}",
            post(crate::devices::nearby),
        )
        .route("/api/identify/{printer}", post(crate::devices::identify))
        .route(
            "/api/identify/by-driver/{driver}",
            post(crate::devices::identify),
        )
        .route(
            "/api/connect/{printer}",
            get(crate::devices::connection_info).post(crate::devices::configure),
        )
        .route("/api/status/{printer}", post(crate::devices::status))
        .route("/api/bed/{printer}", post(crate::devices::bed))
        .route(
            "/api/toolpath/{mode}",
            post(crate::devices::stage).layer(DefaultBodyLimit::max(65 * 1024 * 1024)),
        )
        .route("/api/inspections", post(crate::devices::inspections))
        .route("/api/dispatch", post(crate::devices::dispatch))
        .route("/api/reconcile", post(crate::devices::reconcile))
        .route(
            "/api/github",
            get(crate::sources::jobs).post(crate::sources::github),
        )
        .route("/api/github/token", post(crate::sources::token))
        .route("/api/github/refs", post(crate::sources::refs))
        .route(
            "/api/monitor",
            get(crate::sources::updates).post(crate::sources::schedule),
        )
        .route(
            "/api/export/{build}/{kind}",
            post(crate::exports::export).layer(DefaultBodyLimit::max(8 * 1024 * 1024)),
        )
        .route(
            "/api/export-preview/{build}",
            post(crate::grouping::preview).layer(DefaultBodyLimit::max(8 * 1024 * 1024)),
        )
        .route("/api/bom", post(bom))
        .route(
            "/api/parts-list/{build}",
            post(crate::parts_list::preview).layer(DefaultBodyLimit::max(1024 * 1024)),
        )
        .route("/api/preset-preview", post(preset_preview))
        .route(
            "/api/review",
            post(preview).layer(DefaultBodyLimit::max(8 * 1024 * 1024)),
        )
        .route(
            "/api/source",
            post(upload).layer(DefaultBodyLimit::max(SOURCE_LIMIT as usize + 65536)),
        )
        .route(
            "/api/knowledge/{source}/{version}",
            get(crate::exports::knowledge),
        )
        .route("/api/file/{id}", get(asset))
        .route("/api/document/{id}", get(read_doc))
        .route("/api/backup/{kind}", get(backup))
        .route(
            "/api/sync",
            post(crate::sync::review).layer(DefaultBodyLimit::max(1024 * 1024 * 1024)),
        )
        .route(
            "/api/preflight",
            post(preflight).layer(DefaultBodyLimit::max(1024 * 1024 * 1024)),
        )
        .route(
            "/api/restore/{digest}",
            post(restore).layer(DefaultBodyLimit::max(1024 * 1024 * 1024)),
        )
        .layer(middleware::from_fn_with_state(host.clone(), boundary))
        .with_state(host)
}
fn script(data: &'static str) -> impl IntoResponse {
    ([(header::CONTENT_TYPE, "text/javascript")], data)
}
async fn boundary(App(host): App<Host>, req: HttpRequest, next: Next) -> Result<Response> {
    let h = req.headers();
    let authority = h
        .get("host")
        .and_then(|v| v.to_str().ok())
        .ok_or(Error::Forbidden)?;
    let expected = std::iter::once(host.origin.as_str())
        .chain(host.alias.as_deref())
        .find(|v| v.split_once("://").is_some_and(|(_, a)| a == authority))
        .ok_or(Error::Forbidden)?;
    let entry = req.method() == "GET" && req.uri().path() == "/";
    if !entry && h.get("origin").is_some_and(|v| v != expected)
        || !entry && h.get("sec-fetch-site").is_some_and(|v| v == "cross-site")
    {
        return Err(Error::Forbidden);
    }
    if req.method() == "POST" && h.get("x-print-partner").is_none() && req.uri().path() != "/mcp" {
        return Err(Error::Forbidden);
    }
    let mut r = next.run(req).await;
    for (k, v) in [
        ("cache-control", "no-store"),
        ("referrer-policy", "no-referrer"),
        ("x-content-type-options", "nosniff"),
        (
            "content-security-policy",
            "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' blob: data:; object-src 'none'; form-action 'self'; frame-ancestors 'none'; base-uri 'none'",
        ),
    ] {
        r.headers_mut().insert(k, HeaderValue::from_static(v));
    }
    Ok(r)
}
fn session_cookie(secret: &str, https: bool) -> String {
    format!(
        "pp_next={secret}; Path=/; HttpOnly; SameSite=Strict; Max-Age={}{}",
        if secret.is_empty() { 0 } else { 1209600 },
        if https { "; Secure" } else { "" }
    )
}
async fn login(App(host): App<Host>, Json(input): Json<SignIn>) -> Result<Response> {
    let tls = host.origin.starts_with("https:");
    let secret =
        tokio::task::spawn_blocking(move || host.store()?.login(input, host.desktop.is_some()))
            .await
            .map_err(|_| Error::Interrupted)??;
    Ok((
        [(header::SET_COOKIE, session_cookie(&secret, tls))],
        Json(json!({"ok":true})),
    )
        .into_response())
}
async fn redeem(App(host): App<Host>, Json(ticket): Json<String>) -> Result<Response> {
    let secret = crate::launcher::redeem(&host, &ticket)?;
    Ok((
        [(header::SET_COOKIE, session_cookie(&secret, false))],
        Json(json!({"ok":true})),
    )
        .into_response())
}
async fn window_reply(
    App(host): App<Host>,
    h: HeaderMap,
    Json((ticket, ready)): Json<(String, bool)>,
) -> Result<Json<bool>> {
    host.owner(&h)?;
    let d = host.desktop.as_ref().ok_or(Error::Forbidden)?;
    let accepted = d.window.send_if_modified(|current| {
        if current != &ticket || !ticket.starts_with("close-") {
            return false;
        }
        *current = if ready { "approved" } else { "blocked" }.into();
        true
    });
    ensure(accepted, "The window request expired. Try again.")?;
    Ok(Json(ready))
}
async fn window_events(App(host): App<Host>, h: HeaderMap) -> Result<Response> {
    host.owner(&h)?;
    let rx = host
        .desktop
        .as_ref()
        .ok_or(Error::Forbidden)?
        .window
        .subscribe();
    let stream = WatchStream::from_changes(rx)
        .take_while(move |_| host.reader(&h).is_ok())
        .map(|v| Ok::<_, Infallible>(Notice::default().data(v)));
    Ok(Sse::new(stream)
        .keep_alive(KeepAlive::default())
        .into_response())
}
async fn session(App(host): App<Host>, h: HeaderMap) -> Result<Json<Value>> {
    let setup = host.store()?.private("password")?.is_none();
    let device = match host.reader(&h) {
        Ok(d) => Some(d),
        Err(Error::Unauthorized) => None,
        Err(e) => return Err(e),
    };
    Ok(Json(
        json!({"setup":setup,"device":device,"desktop":host.desktop.is_some(),"version":env!("CARGO_PKG_VERSION"),"release":crate::release::identity()}),
    ))
}
async fn change_password(
    App(host): App<Host>,
    h: HeaderMap,
    Json(change): Json<PasswordChange>,
) -> Result<Response> {
    let db = host.clone();
    tokio::task::spawn_blocking(move || db.store()?.change_password(&h, change))
        .await
        .map_err(|_| Error::Interrupted)??;
    crate::codex::signed_out(&host)?;
    Ok(signed_out(&host))
}
async fn logout(App(host): App<Host>, h: HeaderMap) -> Result<Response> {
    let me = host.reader(&h)?;
    host.store()?.revoke(&me.id)?;
    crate::codex::signed_out(&host)?;
    Ok(signed_out(&host))
}
fn signed_out(host: &Host) -> Response {
    host.changes.send_modify(|_| {});
    (
        [(
            header::SET_COOKIE,
            session_cookie("", host.origin.starts_with("https:")),
        )],
        Json(json!({"ok":true})),
    )
        .into_response()
}
async fn devices(App(host): App<Host>, h: HeaderMap) -> Result<Json<Vec<Device>>> {
    host.owner(&h)?;
    Ok(Json(host.store()?.devices()?))
}
async fn revoke(App(host): App<Host>, h: HeaderMap, Path(id): Path<String>) -> Result<StatusCode> {
    host.owner(&h)?;
    host.store()?.revoke(&id)?;
    crate::codex::signed_out(&host)?;
    host.changes.send_modify(|_| {});
    Ok(StatusCode::NO_CONTENT)
}
#[derive(Deserialize)]
struct Permission {
    #[serde(default)]
    write: bool,
}
async fn pair(
    App(host): App<Host>,
    h: HeaderMap,
    Json(p): Json<Permission>,
) -> Result<Json<Value>> {
    host.owner(&h)?;
    let origin = crate::sharing::pairing_origin(&host).await;
    Ok(Json(
        json!({"code":host.store()?.pair_code(p.write)?,"origin":origin,"qr":crate::sharing::qr(&origin)?}),
    ))
}
async fn assistant_key(App(host): App<Host>, h: HeaderMap) -> Result<Json<Value>> {
    host.owner(&h)?;
    Ok(Json(
        json!({"key":host.store()?.issue("Assistant",Access::Assistant)?}),
    ))
}

async fn stream(App(host): App<Host>, h: HeaderMap) -> Result<Response> {
    host.reader(&h)?;
    let stream = WatchStream::new(host.changes.subscribe())
        .map(move |v| -> Result<Notice> {
            host.reader(&h)?;
            // Inventory freshness can change without advancing the workshop journal.
            let account = host.store()?.stock_account()?;
            Ok(Notice::default()
                .id(format!("stock/{account}"))
                .data(v.to_string()))
        })
        .take_while(Result::is_ok);
    Ok(Sse::new(stream)
        .keep_alive(KeepAlive::default())
        .into_response())
}
#[derive(Deserialize)]
struct Cursor {
    stock: Option<String>,
    since: Option<u64>,
    instance: Option<String>,
}
#[derive(serde::Serialize)]
struct Snapshot<'a> {
    stock_account: String,
    state: &'a State,
    next_steps: Map<NextStep>,
    estimates: Map<crate::stock::Estimate>,
    instance: String,
}
#[derive(serde::Serialize)]
struct ChangeSet<'a> {
    version: u64,
    key: &'a str,
    build: &'a Build,
    next_step: NextStep,
    estimate: Option<crate::stock::Estimate>,
    history: &'a History,
    farm: Option<&'a crate::farm::Farm>,
}
async fn state(
    App(host): App<Host>,
    h: HeaderMap,
    axum::extract::Query(cursor): axum::extract::Query<Cursor>,
) -> Result<Response> {
    host.reader(&h)?;
    let (state, planning, stock_account) = {
        let db = host.store()?;
        let (planning, account) = db.planning_stock()?;
        (db.read(), planning, account)
    };
    let instance = host.instance.to_string();
    if cursor.stock.as_deref().unwrap_or_default() == stock_account
        && cursor.instance.as_ref() == Some(&instance)
        && cursor.since.and_then(|v| v.checked_add(1)) == Some(state.version)
        && let Some((name, include_farm)) = &state.changed
    {
        let b = state.build(name)?;
        return Ok(Json(ChangeSet {
            version: state.version,
            key: name,
            build: b,
            next_step: b.next_step(state.settings.orders),
            estimate: b.accepted().ok().map(|p| planning.estimate(p, &b.pieces)),
            history: state.history.last().ok_or(Error::Interrupted)?,
            farm: include_farm.then_some(&state.farm),
        })
        .into_response());
    }
    let estimates: Map<_> = state
        .builds
        .iter()
        .filter_map(|(k, b)| {
            b.accepted()
                .ok()
                .map(|p| (k.clone(), planning.estimate(p, &b.pieces)))
        })
        .collect();
    Ok(Json(Snapshot {
        stock_account,
        state: &state,
        next_steps: state
            .builds
            .iter()
            .map(|(k, b)| (k.clone(), b.next_step(state.settings.orders)))
            .collect(),
        estimates,
        instance,
    })
    .into_response())
}
async fn command(
    App(host): App<Host>,
    h: HeaderMap,
    Json(input): Json<Request>,
) -> Result<Json<History>> {
    if input.command.internal() {
        return Err(Error::Forbidden);
    }
    Ok(Json(host.change(&h, input, &Blobs::new())?))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Review {
    build: Id,
    #[serde(default)]
    resolve: Map<Resolution>,
    plan: Option<Plan>,
}
async fn preset_preview(
    App(host): App<Host>,
    h: HeaderMap,
    Json(input): Json<Request>,
) -> Result<Json<Value>> {
    host.owner(&h)?;
    let mut state = (*host.store()?.read()).clone();
    let id = match &input.command {
        Command::SavePreset { preset, .. } => preset.as_ref().unwrap_or(&input.request).clone(),
        Command::EditPreset { preset, .. } => preset.clone(),
        _ => return Err(Error::Forbidden),
    };
    state.apply(&crate::command::Event {
        input,
        actor: "owner".into(),
        at: 0,
    })?;
    Ok(Json(json!(state.presets[&id])))
}
async fn preview(App(host): App<Host>, h: HeaderMap, Json(q): Json<Review>) -> Result<Json<Value>> {
    host.reader(&h)?;
    let (state, _) = host.store()?.planning_stock()?;
    let b = state.build(&q.build)?;
    let p = q
        .plan
        .as_ref()
        .or(b.draft.as_ref())
        .ok_or_else(|| Error::Missing("Create a draft first.".into()))?;
    let diff = state.preview(&q.build, p, &q.resolve, "preview")?;
    let estimate = state.estimate(p, &diff.units);
    Ok(Json(
        json!({"base":state.version,"diff":diff,"estimate":estimate}),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Upload {
    base: u64,
    request: Id,
    name: String,
    source: Option<Id>,
    #[serde(default)]
    category: String,
    #[serde(default)]
    paths: Vec<String>,
    #[serde(default)]
    origin: String,
}
async fn upload(App(host): App<Host>, h: HeaderMap, mut data: Multipart) -> Result<Json<History>> {
    host.owner(&h)?;
    let mut meta = None;
    let mut entries = vec![];
    let bad = || Error::Invalid("Choose a complete folder, ZIP or individual files.".into());
    while let Some(part) = data.next_field().await.map_err(|_| bad())? {
        if part.name() == Some("meta") {
            require(meta.is_none(), "Duplicate metadata.")?;
            let raw = part.bytes().await.map_err(|_| bad())?;
            meta = Some(serde_json::from_slice::<Upload>(&raw)?);
        } else {
            let name = part.file_name().ok_or_else(bad)?.to_owned();
            let bytes = part.bytes().await.map_err(|_| bad())?;
            require(
                entries.len() < 5000 && bytes.len() as u64 <= FILE_LIMIT,
                "Choose up to 5,000 files, each up to 256 MiB.",
            )?;
            entries.push((name, bytes.to_vec()));
        }
    }
    let m = meta.ok_or_else(bad)?;
    tokio::task::spawn_blocking(move || {
        let mut raw = Blobs::new();
        let mut total = 0;
        for (i, (name, data)) in entries.into_iter().enumerate() {
            let path = m.paths.get(i).cloned().unwrap_or(name);
            path_ok(&path)?;
            let input = if path.to_ascii_lowercase().ends_with(".zip") {
                unpack(&data, SOURCE_LIMIT - total)?
            } else {
                Blobs::from([(path, data)])
            };
            for (k, v) in input {
                total += v.len() as u64;
                require(
                    total <= SOURCE_LIMIT && raw.insert(k, v).is_none(),
                    "A file occurs twice or the source exceeds the limit.",
                )?
            }
        }
        let (files, blobs) = catalog(raw)?;
        crate::sources::model_page(&m.origin)?;
        let reference = if m.origin.is_empty() {
            "Local files".into()
        } else {
            m.origin
        };
        let command = Command::Publish {
            source: m.source,
            name: m.name,
            category: m.category,
            repository: String::new(),
            pin: String::new(),
            reference,
            files,
        };
        Ok(Json(host.change(
            &h,
            Request {
                base: m.base,
                request: m.request,
                command,
            },
            &blobs,
        )?))
    })
    .await
    .map_err(|_| Error::Interrupted)?
}

pub fn download(name: &str, mime: &str, b: Vec<u8>) -> Response {
    (
        [
            (header::CONTENT_TYPE, mime.to_owned()),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{name}\""),
            ),
        ],
        b,
    )
        .into_response()
}
async fn asset(App(host): App<Host>, h: HeaderMap, Path(id): Path<String>) -> Result<Response> {
    host.reader(&h)?;
    Ok(download(
        "file",
        "application/octet-stream",
        host.store()?.file(&id)?,
    ))
}
async fn read_doc(
    App(host): App<Host>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<Value>> {
    host.reader(&h)?;
    tokio::task::spawn_blocking(move || {
        let state = host.store()?.read();
        let file = state
            .sources
            .values()
            .flat_map(|s| &s.versions)
            .flat_map(|v| &v.files)
            .find(|f| f.hash == id)
            .ok_or_else(|| Error::Missing("Document missing.".into()))?;
        if file.path.to_ascii_lowercase().ends_with(".pdf") {
            let cache = format!("pdf/v2/{id}");
            let pages: Vec<String> = if let Some(saved) = host.store()?.private(&cache)? {
                serde_json::from_str(&saved)?
            } else {
                let data = host.store()?.file(&id)?;
                let pages = pdf_pages(&data)?;
                host.store()?
                    .set_private(&cache, &serde_json::to_string(&pages)?)?;
                pages
            };
            return Ok(Json(json!({"pages":pages})));
        }
        let cache = format!("document/v1/{}/{}", file.kind, id);
        if let Some(text) = host.store()?.private(&cache)? {
            return Ok(Json(json!({"text":text})));
        }
        let data = host.store()?.file(&id)?;
        let text = document(file, &data)?;
        host.store()?.set_private(&cache, &text)?;
        Ok(Json(json!({"text":text})))
    })
    .await
    .map_err(|_| Error::Interrupted)?
}
async fn backup(App(host): App<Host>, h: HeaderMap, Path(kind): Path<String>) -> Result<Response> {
    host.owner(&h)?;
    require(
        matches!(kind.as_str(), "full" | "light"),
        "Choose a full or light backup.",
    )?;
    let file = tokio::task::spawn_blocking(move || -> Result<_> {
        use std::io::Seek;
        let mut file = tempfile::tempfile()?;
        host.store()?.write_backup(kind == "full", &mut file)?;
        file.rewind()?;
        Ok(file)
    })
    .await
    .map_err(|_| Error::Interrupted)??;
    let size = file.metadata()?.len();
    let body = tokio_util::io::ReaderStream::new(tokio::fs::File::from_std(file));
    Ok((
        [
            (header::CONTENT_TYPE, "application/zip".to_owned()),
            (header::CONTENT_LENGTH, size.to_string()),
            (
                header::CONTENT_DISPOSITION,
                "attachment; filename=\"PrintPartner.ppnext\"".to_owned(),
            ),
        ],
        axum::body::Body::from_stream(body),
    )
        .into_response())
}
async fn preflight(
    App(host): App<Host>,
    h: HeaderMap,
    body: Bytes,
) -> Result<Json<crate::backup::Overview>> {
    host.owner(&h)?;
    tokio::task::spawn_blocking(move || host.store()?.preflight(&body).map(Json))
        .await
        .map_err(|_| Error::Interrupted)?
}
async fn restore(
    App(host): App<Host>,
    h: HeaderMap,
    Path(digest): Path<String>,
    body: Bytes,
) -> Result<Json<crate::backup::Overview>> {
    host.owner(&h)?;
    let _permit = host
        .rendering
        .clone()
        .try_acquire_owned()
        .map_err(|_| Error::Conflict("Another file operation is running.".into()))?;
    tokio::task::spawn_blocking(move || {
        let mut store = host.store()?;
        if store.device(&h)?.access != crate::auth::Access::Owner {
            return Err(Error::Forbidden);
        }
        let result = store.restore(&body, &digest)?;
        host.signal(result.events);
        Ok(Json(result))
    })
    .await
    .map_err(|_| Error::Interrupted)?
}

async fn bom(App(host): App<Host>, h: HeaderMap, data: Bytes) -> Result<Json<Value>> {
    host.owner(&h)?;
    let lines = crate::stock::read_bom(&data)?;
    let state = host.store()?.read();
    let matched: Vec<_> = lines.iter().map(|line| state.match_bom(line)).collect();
    Ok(Json(
        json!({"lines":lines,"matched":matched,"base":state.version}),
    ))
}
