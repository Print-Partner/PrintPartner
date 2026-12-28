use crate::{
    auth::now,
    devices::local_url,
    domain::*,
    error::*,
    exports::{Options, collect, generate},
    profiles::{Choice, Process},
    sources::{client, limited},
    storage::{Store, hash},
    web::{Host, download},
};
use axum::{
    Json,
    extract::{Path, State as App},
    http::HeaderMap,
    response::Response,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    path::{Path as Disk, PathBuf},
};
use uuid::Uuid;

pub struct Native {
    path: PathBuf,
    digest: String,
    staging: PathBuf,
}
fn executable(path: &Disk) -> Result<String> {
    let meta = fs::symlink_metadata(path)?;
    require(
        path.is_absolute() && meta.is_file(),
        "Use the absolute path of a regular slicer executable.",
    )?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let bits = meta.permissions().mode();
        require(
            bits & 0o111 != 0 && bits & 0o022 == 0,
            "Choose an executable that only its owner can change.",
        )?;
    }
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .trim_end_matches(".exe");
    require(
        matches!(
            name,
            "OrcaSlicer"
                | "orca-slicer"
                | "BambuStudio"
                | "Bambu Studio"
                | "bambu-studio"
                | "PrusaSlicer"
                | "prusa-slicer"
        ),
        "Choose OrcaSlicer, Bambu Studio or PrusaSlicer.",
    )?;
    Ok(hash(&fs::read(path)?))
}
impl Native {
    pub fn open(path: &Disk, root: &Disk) -> Result<Self> {
        let digest = executable(path)?;
        let staging = root.join("slicer-plates");
        let builder = &mut fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        if !staging.exists() {
            builder.create(&staging)?
        }
        ensure(
            staging.canonicalize()? == staging && staging.is_dir(),
            "Use a private native handoff directory.",
        )?;
        Ok(Self {
            path: path.into(),
            digest,
            staging,
        })
    }
    fn id(&self) -> Id {
        hash(self.path.as_os_str().as_encoded_bytes())
    }
    fn label(&self) -> String {
        self.path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned()
    }
    fn accepts_process(&self) -> bool {
        self.label().to_ascii_lowercase().starts_with("prusa")
    }
    fn send(&self, id: &str, bytes: &[u8], process: Option<&Process>) -> Result<()> {
        let file = self.staging.join(format!("plate-{id}-{}.3mf", hash(bytes)));
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut handle = opts.open(&file)?;
        handle.write_all(bytes)?;
        handle.sync_all()?;
        ensure(
            file.canonicalize()? == file
                && hash(&fs::read(&file)?) == hash(bytes)
                && executable(&self.path)? == self.digest,
            "Slicer or staged plate changed before opening.",
        )?;
        let mut cmd = std::process::Command::new(&self.path);
        if let Some(process) = process {
            require(
                self.accepts_process(),
                "Choose the settings in the native slicer.",
            )?;
            let ini = process.ini()?;
            let settings = self.staging.join(format!("print-{id}.ini"));
            let mut f = opts.open(&settings)?;
            f.write_all(ini.as_bytes())?;
            f.sync_all()?;
            ensure(
                settings.canonicalize()? == settings && fs::read_to_string(&settings)? == ini,
                "Print settings changed before handoff.",
            )?;
            cmd.arg("--load").arg(settings);
        }
        cmd.arg(file).env_clear();
        for name in [
            "HOME",
            "PATH",
            "DISPLAY",
            "WAYLAND_DISPLAY",
            "XDG_RUNTIME_DIR",
            "DBUS_SESSION_BUS_ADDRESS",
            "USERPROFILE",
            "SYSTEMROOT",
            "LANG",
        ] {
            if let Some(v) = std::env::var_os(name) {
                cmd.env(name, v);
            }
        }
        let mut child = cmd.spawn()?;
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        Ok(())
    }
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    enabled: bool,
    endpoint: String,
    token: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Start {
    base: u64,
    build: Id,
    plate: Id,
    id: Id,
    app: Option<Id>,
    profile: Option<Choice>,
}
#[derive(Serialize, Deserialize, Clone)]
struct Slice {
    id: Id,
    build: Id,
    plate: Id,
    plan: Id,
    layout: Id,
    input: String,
    endpoint_id: String,
    #[serde(default)]
    app: Option<Id>,
    #[serde(default)]
    profile: Option<Choice>,
    #[serde(default)]
    profile_name: Option<String>,
    #[serde(default)]
    process: Option<Process>,
    at: i64,
    state: String,
    artifact: Option<String>,
    size: u64,
}
fn config(db: &Store) -> Result<Config> {
    let cfg: Config =
        serde_json::from_str(&db.local_secret("slicer")?.ok_or_else(|| {
            Error::Conflict("Configure the optional slicing service first.".into())
        })?)?;
    ensure(cfg.enabled, "External slicing is disabled.")?;
    Ok(cfg)
}
fn job(db: &Store, id: &str) -> Result<Slice> {
    key(id)?;
    Ok(serde_json::from_str(
        &db.private(&format!("slice/{id}"))?
            .ok_or_else(|| Error::Missing("Unknown slicing job.".into()))?,
    )?)
}
fn save(db: &Store, j: &Slice) -> Result<()> {
    db.set_private(&format!("slice/{}", j.id), &serde_json::to_string(j)?)
}
fn check(state: &State, j: &Slice) -> Result<()> {
    let b = state.build(&j.build)?;
    ensure(
        !b.archived
            && b.revisions.last().is_some_and(|r| r.id == j.plan)
            && b.production.revision == j.layout
            && b.production.plates.iter().any(|p| p.id == j.plate),
        "The accepted plan or layout changed. Slice the current plate.",
    )
}
fn endpoint(cfg: &Config, j: &Slice) -> Result<String> {
    ensure(
        j.endpoint_id == hash(cfg.endpoint.as_bytes()),
        "This job belongs to a different slicer.",
    )?;
    Ok(format!("{}/jobs/{}", cfg.endpoint, j.id))
}
pub async fn configure(
    App(host): App<Host>,
    h: HeaderMap,
    Json(mut cfg): Json<Config>,
) -> Result<Json<Value>> {
    host.owner(&h)?;
    if cfg.enabled {
        cfg.endpoint = local_url(&cfg.endpoint)?.origin().ascii_serialization();
        require(
            (32..=512).contains(&cfg.token.len()),
            "Use the separate slicing service token.",
        )?
    } else {
        cfg.token.clear();
        cfg.endpoint.clear()
    }
    host.store()?
        .set_local_secret("slicer", &serde_json::to_string(&cfg)?)?;
    Ok(Json(json!({"enabled":cfg.enabled})))
}
pub async fn list(App(host): App<Host>, h: HeaderMap) -> Result<Json<Value>> {
    host.owner(&h)?;
    let db = host.store()?;
    let mut stmt=db.db.prepare("SELECT value FROM private WHERE key LIKE 'slice/%' ORDER BY json_extract(value,'$.at') DESC LIMIT 150")?;
    let mut jobs = vec![];
    for raw in stmt.query_map([], |r| r.get::<_, String>(0))? {
        jobs.push(serde_json::from_str::<Slice>(&raw?)?)
    }
    let apps: Vec<_> = host
        .native
        .iter()
        .flat_map(|v| v.iter())
        .map(|app| json!({"id":app.id(),"label":app.label(),"process":app.accepts_process()}))
        .collect();
    Ok(Json(
        json!({"jobs":jobs,"apps":apps,"native":host.native.is_some(),"external":config(&db).is_ok()}),
    ))
}
async fn reserve(
    host: Host,
    h: HeaderMap,
    s: Start,
    native: bool,
) -> Result<(Slice, Option<Vec<u8>>)> {
    require(Uuid::parse_str(&s.id).is_ok(), "Use a unique slicing ID.")?;
    tokio::task::spawn_blocking(move || {
        require(
            native || s.app.is_none(),
            "Choose a desktop slicer only for handoff.",
        )?;
        let (profile_name, process) = s
            .profile
            .as_ref()
            .map(|choice| choice.resolve(&host))
            .transpose()?
            .unzip();
        let options = Options {
            version: s.base,
            plate: Some(s.plate.clone()),
            ..Options::default()
        };
        let (state, files) = {
            let db = host.store()?;
            (db.read(), collect(&db, &s.build, &options, "plate")?)
        };
        let b = state.build(&s.build)?;
        ensure(!b.archived, "Reopen this build first.")?;
        let bytes = generate(b, &options, "plate", &files)?.bytes;
        require(
            bytes.len() <= 64 * 1024 * 1024,
            "Choose a plate smaller than 64 MiB.",
        )?;
        let db = host.store()?;
        if db.device(&h)?.access != crate::auth::Access::Owner {
            return Err(Error::Forbidden);
        }
        ensure(
            db.read().version == s.base,
            "The workshop changed during preparation.",
        )?;
        let endpoint_id = if native {
            "native".into()
        } else {
            hash(config(&db)?.endpoint.as_bytes())
        };
        let j = Slice {
            id: s.id,
            plate: s.plate,
            build: s.build,
            plan: b.revisions.last().ok_or(Error::Interrupted)?.id.clone(),
            layout: b.production.revision.clone(),
            input: hash(&bytes),
            endpoint_id,
            app: s.app,
            profile: s.profile,
            profile_name,
            process,
            at: now(),
            state: "unknown".into(),
            artifact: None,
            size: 0,
        };
        if db.private(&format!("slice/{}", j.id))?.is_some() {
            let old = job(&db, &j.id)?;
            ensure(
                old.input == j.input
                    && old.build == j.build
                    && old.endpoint_id == j.endpoint_id
                    && old.app == j.app
                    && old.profile == j.profile
                    && old.plate == j.plate
                    && old.plan == j.plan
                    && old.layout == j.layout,
                "This slicing ID was already used.",
            )?;
            return Ok((old, None));
        }
        save(&db, &j)?;
        Ok((j, Some(bytes)))
    })
    .await
    .map_err(|_| Error::Interrupted)?
}
pub async fn handoff(
    App(host): App<Host>,
    h: HeaderMap,
    Json(mut s): Json<Start>,
) -> Result<Json<Value>> {
    host.owner(&h)?;
    let native = host.native.clone().ok_or_else(|| {
        Error::Conflict("Start this desktop host with --slicer to enable native handoff.".into())
    })?;
    let index = native
        .iter()
        .position(|app| {
            s.app
                .as_ref()
                .map_or(native.len() == 1, |id| *id == app.id())
        })
        .ok_or_else(|| Error::Conflict("Choose an available desktop slicer.".into()))?;
    require(
        s.profile.is_none() || native[index].accepts_process(),
        "Choose print settings in this desktop application.",
    )?;
    s.app = Some(native[index].id());
    let (mut j, bytes) = reserve(host.clone(), h, s, true).await?;
    if let Some(input) = bytes {
        let id = j.id.clone();
        let process = j.process.clone();
        tokio::task::spawn_blocking(move || native[index].send(&id, &input, process.as_ref()))
            .await
            .map_err(|_| Error::Interrupted)??;
        j.state = "launched".into();
        let db = host.store()?;
        save(&db, &j)?;
    }
    Ok(Json(json!(j)))
}
async fn update(host: Host, mut j: Slice, request: reqwest::RequestBuilder) -> Result<Json<Value>> {
    let data: Value = serde_json::from_slice(&limited(request.send().await?, 32768).await?)?;
    ensure(
        data["id"] == j.id && data["input"] == j.input && data["process"] == json!(j.process),
        "Slicer returned an unrelated result.",
    )?;
    let db = host.store()?;
    let current = job(&db, &j.id)?;
    if [
        "complete",
        "cancelled",
        "failed",
        "timed_out",
        "interrupted",
    ]
    .contains(&current.state.as_str())
    {
        return Ok(Json(json!(current)));
    }
    let state = data["state"].as_str().unwrap_or_default();
    require(
        matches!(
            state,
            "running"
                | "cancelling"
                | "cancelled"
                | "complete"
                | "failed"
                | "timed_out"
                | "interrupted"
                | "unknown"
        ),
        "Unknown slicer job status.",
    )?;
    if state == "complete" {
        let digest = data["artifact"].as_str().unwrap_or_default();
        j.size = data["size"].as_u64().unwrap_or_default();
        require(
            (1..=64 * 1024 * 1024).contains(&j.size)
                && digest.len() == 64
                && digest.bytes().all(|n| n.is_ascii_hexdigit()),
            "Check the size and digest of the sliced toolpath.",
        )?;
        j.artifact = Some(digest.into())
    }
    j.state = state.into();
    save(&db, &j)?;
    Ok(Json(json!(j)))
}
pub async fn start(
    App(host): App<Host>,
    h: HeaderMap,
    Json(q): Json<Start>,
) -> Result<Json<Value>> {
    host.owner(&h)?;
    let (j, file) = reserve(host.clone(), h, q, false).await?;
    let Some(bytes) = file else {
        return Ok(Json(json!(j)));
    };
    let c = {
        let db = host.store()?;
        config(&db)?
    };
    let url = endpoint(&c, &j)?;
    let client = client(60)?;
    let req = if let Some(process) = &j.process {
        client
            .post(format!("{url}/process"))
            .header("x-print-process", serde_json::to_string(process)?)
    } else {
        client.post(url)
    };
    let req = req.bearer_auth(c.token).body(bytes);
    update(host, j, req).await
}
pub async fn control(
    App(host): App<Host>,
    h: HeaderMap,
    Path((mode, id)): Path<(String, Id)>,
) -> Result<Json<Value>> {
    host.owner(&h)?;
    let (c, mut j) = {
        let db = host.store()?;
        (config(&db)?, job(&db, &id)?)
    };
    let url = endpoint(&c, &j)?;
    let req = match mode.as_str() {
        "status" => client(12)?.get(url),
        "cancel" => {
            ensure(
                matches!(j.state.as_str(), "running" | "unknown"),
                "Refresh this job before cancelling.",
            )?;
            j.state = "cancel_pending".into();
            {
                let db = host.store()?;
                save(&db, &j)?
            }
            client(12)?.delete(url)
        }
        _ => return Err(Error::Invalid("Choose status or cancel.".into())),
    };
    update(host, j, req.bearer_auth(c.token)).await
}
pub async fn result(App(host): App<Host>, h: HeaderMap, Path(id): Path<Id>) -> Result<Response> {
    host.owner(&h)?;
    let (c, j) = {
        let db = host.store()?;
        (config(&db)?, job(&db, &id)?)
    };
    check(&host.store()?.read(), &j)?;
    ensure(j.state == "complete", "Wait for a complete result.")?;
    let data = limited(
        client(60)?
            .get(format!("{}/result", endpoint(&c, &j)?))
            .bearer_auth(c.token)
            .send()
            .await?,
        j.size,
    )
    .await?;
    ensure(
        data.len() as u64 == j.size && j.artifact.as_ref() == Some(&hash(&data)),
        "The returned G-code does not match its digest.",
    )?;
    host.owner(&h)?;
    check(&host.store()?.read(), &j)?;
    Ok(download("plate.gcode", "application/octet-stream", data))
}
