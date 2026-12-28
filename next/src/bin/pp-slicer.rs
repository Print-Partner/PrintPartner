//! Optional, separate CLI service. Only the operator chooses a slicer and profile.
use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path, Request, State},
    http::{HeaderMap, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
};
use clap::Parser;
use printpartner_next::{files::unpack, profiles::Process, storage::hash};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs,
    io::Write,
    net::SocketAddr,
    path::{Path as FsPath, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::oneshot;
use uuid::Uuid;

#[derive(Parser)]
struct Config {
    #[arg(long, default_value = "127.0.0.1:0")]
    listen: SocketAddr,
    #[arg(long)]
    data: PathBuf,
    #[arg(long)]
    token_file: PathBuf,
    #[arg(long)]
    executable: PathBuf,
    #[arg(long)]
    profile: Option<PathBuf>,
    #[arg(long,default_value_t=600,value_parser=clap::value_parser!(u64).range(1..=3600))]
    timeout: u64,
}
#[derive(Serialize, Deserialize, Clone)]
struct Job {
    id: String,
    input: String,
    state: String,
    artifact: Option<String>,
    #[serde(default)]
    process: Option<Process>,
    size: u64,
}
type Jobs = Arc<Mutex<HashMap<String, (Job, Option<oneshot::Sender<()>>)>>>;
#[derive(Clone)]
struct Service {
    cfg: Arc<Config>,
    token: String,
    jobs: Jobs,
}
type Fail = StatusCode;
const INVALID: Fail = StatusCode::BAD_REQUEST;
const IO: Fail = StatusCode::INTERNAL_SERVER_ERROR;
const MAX: u64 = 64 * 1024 * 1024;

fn persist(file: &FsPath, bytes: &[u8]) -> Result<(), Fail> {
    let tmp = file.with_extension(format!("{}.tmp", Uuid::new_v4()));
    let mut f = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&tmp)
        .map_err(|_| IO)?;
    f.write_all(bytes)
        .and_then(|_| f.sync_all())
        .and_then(|_| fs::rename(tmp, file))
        .map_err(|_| IO)?;
    Ok(())
}
fn save(cfg: &Config, item: &Job) -> Result<(), Fail> {
    persist(
        &cfg.data.join(&item.id).join("job.json"),
        &serde_json::to_vec(item).map_err(|_| IO)?,
    )
}
fn inspect(raw: &[u8]) -> Result<(), Fail> {
    let files = unpack(raw, 128 * 1024 * 1024).map_err(|_| INVALID)?;
    if files.len() != 3
        || !files.contains_key("[Content_Types].xml")
        || !files.contains_key("_rels/.rels")
    {
        return Err(INVALID);
    }
    let model = files.get("3D/3dmodel.model").ok_or(INVALID)?;
    let doc = roxmltree::Document::parse(std::str::from_utf8(model).map_err(|_| INVALID)?)
        .map_err(|_| INVALID)?;
    for n in doc.descendants().filter(|n| n.is_element()) {
        if !matches!(
            n.tag_name().name(),
            "model"
                | "resources"
                | "object"
                | "mesh"
                | "vertices"
                | "vertex"
                | "triangles"
                | "triangle"
                | "build"
                | "item"
        ) {
            return Err(INVALID);
        }
    }
    if !doc.descendants().any(|n| n.has_tag_name("item")) {
        return Err(INVALID);
    }
    Ok(())
}
async fn guard(State(service): State<Service>, r: Request, next: Next) -> Response {
    if r.headers()
        .get("authorization")
        .is_none_or(|v| hash(v.as_bytes()) != service.token)
    {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    next.run(r).await
}
async fn execute(s: Service, id: String, mut abort: oneshot::Receiver<()>, has_process: bool) {
    let dir = s.cfg.data.join(&id);
    let result = dir.join("part.gcode");
    let mut cmd = tokio::process::Command::new(&s.cfg.executable);
    cmd.current_dir(&dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    cmd.env_clear().env("HOME", &dir).env("LC_ALL", "C");
    if let Some(lib) = std::env::var_os("LD_LIBRARY_PATH") {
        cmd.env("LD_LIBRARY_PATH", lib);
    }
    cmd.arg("--datadir").arg(&dir);
    if let Some(f) = &s.cfg.profile {
        cmd.arg("--load").arg(f);
    }
    if has_process {
        cmd.arg("--load").arg(dir.join("process.ini"));
    }
    cmd.args(["--export-gcode", "--dont-arrange", "--output"])
        .arg(&result)
        .arg(dir.join("input.3mf"));
    let mut status = "failed";
    let mut digest = None;
    let mut size = 0;
    if let Ok(mut child) = cmd.spawn() {
        let mut kill = true;
        tokio::select! {
            biased;
            _=&mut abort=>status="cancelled",
            _=tokio::time::sleep(Duration::from_secs(s.cfg.timeout))=>status="timed_out",
            outcome=child.wait()=>{
                kill=false;
                if outcome.is_ok_and(|o|o.success())&&fs::metadata(&result).is_ok_and(|m|m.len()>0&&m.len()<=MAX)
                    &&let Ok(raw)=fs::read(&result)&&raw.len()as u64<=MAX{
                    size=raw.len()as u64;digest=Some(hash(&raw));status="complete"
                }
            }
        }
        if kill {
            let _ = child.kill().await;
        }
    }
    if let Ok(mut jobs) = s.jobs.lock()
        && let Some((job, stop)) = jobs.get_mut(&id)
    {
        if job.state == "cancelling" {
            status = "cancelled";
            digest = None;
            size = 0
        }
        job.state = status.into();
        job.artifact = digest;
        job.size = size;
        *stop = None;
        if save(&s.cfg, job).is_err() {
            job.state = "unknown".into();
            job.artifact = None
        }
    }
}
async fn start(
    State(s): State<Service>,
    Path(id): Path<String>,
    body: Bytes,
) -> Result<Json<Job>, Fail> {
    enqueue(s, id, body, None)
}
async fn with_process(
    State(s): State<Service>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Job>, Fail> {
    let process: Process =
        serde_json::from_slice(headers.get("x-print-process").ok_or(INVALID)?.as_bytes())
            .map_err(|_| INVALID)?;
    enqueue(s, id, body, Some(process))
}
fn enqueue(
    s: Service,
    id: String,
    body: Bytes,
    process: Option<Process>,
) -> Result<Json<Job>, Fail> {
    let ini = process
        .as_ref()
        .map(Process::ini)
        .transpose()
        .map_err(|_| INVALID)?;
    if Uuid::parse_str(&id).is_err() || body.len() as u64 > MAX {
        return Err(INVALID);
    }
    let input = hash(&body);
    inspect(&body)?;
    let (cancel, rx) = oneshot::channel();
    let item = Job {
        id: id.clone(),
        input,
        state: "running".into(),
        artifact: None,
        process,
        size: 0,
    };
    {
        let mut jobs = s.jobs.lock().map_err(|_| IO)?;
        if let Some((old, _)) = jobs.get(&id) {
            return if old.input == item.input && old.process == item.process {
                Ok(Json(old.clone()))
            } else {
                Err(StatusCode::CONFLICT)
            };
        }
        if jobs.values().filter(|(_, s)| s.is_some()).count() >= 2 {
            return Err(StatusCode::TOO_MANY_REQUESTS);
        }
        let dir = s.cfg.data.join(&id);
        fs::create_dir(&dir).map_err(|_| IO)?;
        persist(&dir.join("input.3mf"), &body)?;
        if let Some(data) = &ini {
            persist(&dir.join("process.ini"), data.as_bytes())?;
        }
        save(&s.cfg, &item)?;
        jobs.insert(id.clone(), (item.clone(), Some(cancel)));
    }
    tokio::spawn(execute(s, id, rx, ini.is_some()));
    Ok(Json(item))
}
async fn status(State(s): State<Service>, Path(id): Path<String>) -> Result<Json<Job>, Fail> {
    Ok(Json(
        s.jobs
            .lock()
            .map_err(|_| IO)?
            .get(&id)
            .ok_or(StatusCode::NOT_FOUND)?
            .0
            .clone(),
    ))
}
async fn cancel(State(s): State<Service>, Path(id): Path<String>) -> Result<Json<Job>, Fail> {
    let mut jobs = s.jobs.lock().map_err(|_| IO)?;
    let (item, stop) = jobs.get_mut(&id).ok_or(StatusCode::NOT_FOUND)?;
    if let Some(cancel) = stop.take() {
        item.state = "cancelling".into();
        save(&s.cfg, item)?;
        let _ = cancel.send(());
    }
    Ok(Json(item.clone()))
}
async fn artifact(State(s): State<Service>, Path(id): Path<String>) -> Result<Response, Fail> {
    let Json(job) = status(State(s.clone()), Path(id.clone())).await?;
    if job.state != "complete" {
        return Err(StatusCode::CONFLICT);
    }
    let path = s.cfg.data.join(id).join("part.gcode");
    if fs::metadata(&path).map_err(|_| IO)?.len() != job.size || job.size > MAX {
        return Err(IO);
    }
    let bytes = tokio::fs::read(path).await.map_err(|_| IO)?;
    let digest = hash(&bytes);
    if Some(&digest) != job.artifact.as_ref() {
        return Err(IO);
    }
    let mut headers = HeaderMap::new();
    headers.insert("x-content-sha256", digest.parse().map_err(|_| IO)?);
    Ok((headers, bytes).into_response())
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut cfg = Config::parse();
    if !cfg.listen.ip().is_loopback() {
        return Err("Use a loopback address for the slicer service.".into());
    }
    cfg.executable = cfg.executable.canonicalize()?;
    if !cfg.executable.is_file()
        || cfg.executable.file_name().is_none_or(|p| {
            p != "prusa-slicer" && p != "PrusaSlicer" && p != "prusa-slicer-console.exe"
        })
    {
        return Err("Set an absolute PrusaSlicer executable.".into());
    }
    cfg.profile = cfg.profile.map(fs::canonicalize).transpose()?;
    let secret = fs::read_to_string(&cfg.token_file)?;
    if secret.trim().len() < 32 {
        return Err("Use a separate private token of at least 32 characters.".into());
    }
    let token = hash(format!("Bearer {}", secret.trim()).as_bytes());
    fs::create_dir_all(&cfg.data)?;
    cfg.data = cfg.data.canonicalize()?;
    let lock = fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(cfg.data.join("jobs.lock"))?;
    lock.try_lock()?;
    let mut existing = HashMap::new();
    for entry in fs::read_dir(&cfg.data)? {
        let dir = entry?.path();
        let path = dir.join("job.json");
        if !path.is_file() {
            continue;
        }
        let mut job: Job = serde_json::from_slice(&fs::read(path)?)?;
        if Uuid::parse_str(&job.id).is_err() || dir != cfg.data.join(&job.id) {
            return Err("Unexpected job identity".into());
        }
        if matches!(job.state.as_str(), "running" | "cancelling") {
            job.state = "interrupted".into();
            save(&cfg, &job).map_err(|_| "Cannot mark interrupted job.")?;
        }
        existing.insert(job.id.clone(), (job, None));
    }
    let tcp = tokio::net::TcpListener::bind(cfg.listen).await?;
    let state = Service {
        cfg: Arc::new(cfg),
        token,
        jobs: Arc::new(Mutex::new(existing)),
    };
    let app = Router::new()
        .route("/jobs/{id}", get(status).post(start).delete(cancel))
        .route("/jobs/{id}/process", axum::routing::post(with_process))
        .route("/jobs/{id}/result", get(artifact))
        .layer(DefaultBodyLimit::max(MAX as usize))
        .layer(middleware::from_fn_with_state(state.clone(), guard))
        .with_state(state);
    println!("Slicer http://{}", tcp.local_addr()?);
    axum::serve(tcp, app).await?;
    Ok(())
}
