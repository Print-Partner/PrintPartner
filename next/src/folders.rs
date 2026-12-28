//! The CLI grants access to a directory. Requests can refer only to a registered
//! source ID, and publication always reads and checks the folder again.
use crate::{
    command::{Command, Request},
    domain::*,
    error::*,
    files::{self, FILE_LIMIT, SOURCE_LIMIT},
    storage::{Blobs, hash},
    web::Host,
};
use axum::{
    Json,
    extract::{Path as Param, State as App},
    http::HeaderMap,
};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

#[derive(Default, Clone)]
pub struct Folders {
    roots: Arc<Map<PathBuf>>,
    summaries: Arc<Mutex<Map<Summary>>>,
}
#[derive(Serialize, Default, Clone)]
pub struct Summary {
    at: i64,
    digest: String,
    added: Vec<String>,
    changed: Vec<String>,
    removed: Vec<String>,
    error: Option<String>,
}
struct Snapshot {
    report: Summary,
    files: Vec<Asset>,
    blobs: Blobs,
}
impl Folders {
    pub fn open(specs: &[String], workshop: &Path, state: &State) -> Result<Self> {
        let mut roots = Map::new();
        for spec in specs {
            let (source, folder) = spec
                .split_once('=')
                .ok_or_else(|| Error::Invalid("Use --watch source-id=/path/to/folder.".into()))?;
            require(
                state
                    .sources
                    .get(source)
                    .is_some_and(|s| s.repository.is_empty()),
                "Choose an active local source ID.",
            )?;
            if state.sources[source].archived {
                continue;
            }
            let path = Path::new(folder);
            require(
                path.is_absolute() && path.symlink_metadata()?.is_dir(),
                "Use an absolute folder path without a link.",
            )?;
            let path = path.canonicalize()?;
            require(
                !path.starts_with(workshop)
                    && !workshop.starts_with(&path)
                    && !path.join("print-partner.db").try_exists()?
                    && !path.join("next.sqlite3").try_exists()?
                    && roots.insert(source.into(), path).is_none(),
                "Watch each model folder once and outside the workshop.",
            )?;
        }
        Ok(Self {
            roots: Arc::new(roots),
            ..Self::default()
        })
    }
    pub async fn monitor(host: Host) {
        if host.folders.roots.is_empty() {
            return;
        }
        loop {
            for k in host.folders.roots.keys() {
                let app = host.clone();
                let id = k.clone();
                let result =
                    tokio::task::spawn_blocking(move || check(&app, &id).map(|s| s.report)).await;
                let report = result
                    .unwrap_or(Err(Error::Interrupted))
                    .unwrap_or_else(|e| Summary {
                        at: crate::auth::now(),
                        error: Some(e.to_string()),
                        ..Default::default()
                    });
                let Ok(mut map) = host.folders.summaries.lock() else {
                    return;
                };
                map.insert(k.clone(), report);
            }
            tokio::time::sleep(std::time::Duration::from_secs(60)).await
        }
    }
}

fn read(root: &Path, prefix: &str, prior: &std::collections::BTreeSet<&str>) -> Result<Blobs> {
    let mut raw = Map::new();
    let mut dirs = vec![root.to_owned()];
    let mut left = SOURCE_LIMIT;
    let mut entries = 0;
    while let Some(dir) = dirs.pop() {
        require(dir.canonicalize()? == dir, "The watched directory changed.")?;
        for item in fs::read_dir(&dir)? {
            let item = item?;
            entries += 1;
            require(entries <= 10000, "Choose a folder with fewer entries.")?;
            let p = item.path();
            if item.file_name().to_string_lossy().starts_with('.') {
                continue;
            }
            let ty = item.file_type()?;
            require(
                !ty.is_symlink() && p.canonicalize()?.starts_with(root),
                "Remove links from the watched folder.",
            )?;
            if ty.is_dir() {
                dirs.push(p);
                continue;
            }
            require(
                ty.is_file(),
                "Unexpected special file in the watched folder.",
            )?;
            let extension = p
                .extension()
                .unwrap_or_default()
                .to_string_lossy()
                .to_ascii_lowercase();
            let rel = p
                .strip_prefix(root)
                .map_err(|_| Error::Interrupted)?
                .to_str()
                .ok_or_else(|| Error::Invalid("Use UTF-8 filenames.".into()))?
                .replace(std::path::MAIN_SEPARATOR, "/");
            let name = format!("{prefix}{rel}");
            if !prior.contains(name.as_str())
                && !matches!(
                    extension.as_str(),
                    "stl"
                        | "3mf"
                        | "step"
                        | "stp"
                        | "md"
                        | "txt"
                        | "pdf"
                        | "csv"
                        | "json"
                        | "yaml"
                        | "yml"
                        | "ini"
                        | "png"
                        | "jpg"
                        | "jpeg"
                        | "obj"
                        | "scad"
                        | "svg"
                        | "webp"
                        | "gcode"
                        | "gco"
                        | "bgcode"
                )
            {
                continue;
            }
            files::path_ok(&name)?;
            let file = fs::File::open(&p)?;
            let meta = file.metadata()?;
            require(
                meta.is_file() && meta.len() <= left.min(FILE_LIMIT) && raw.len() < 5000,
                "The watched source exceeds the size limit.",
            )?;
            let mut bytes = vec![];
            file.take(meta.len() + 1).read_to_end(&mut bytes)?;
            ensure(
                bytes.len() as u64 == meta.len() && meta.modified()? == p.metadata()?.modified()?,
                "A file is changing. Check the folder again.",
            )?;
            left -= meta.len();
            raw.insert(name, bytes);
        }
    }
    require(
        !raw.is_empty(),
        "The folder contains no supported models or documents.",
    )?;
    Ok(raw)
}
fn check(host: &Host, id: &str) -> Result<Snapshot> {
    let state = host.store()?.read();
    let s = state
        .sources
        .get(id)
        .filter(|s| !s.archived && s.repository.is_empty())
        .ok_or_else(|| Error::Invalid("Choose an active local source.".into()))?;
    let root = host
        .folders
        .roots
        .get(id)
        .ok_or_else(|| Error::Missing("This folder is not registered on this host.".into()))?;
    let previous = s.versions.last().ok_or(Error::Interrupted)?;
    let prefix = format!(
        "{}/",
        root.file_name().unwrap_or_default().to_string_lossy()
    );
    let prefix = if previous.files.iter().all(|a| a.path.starts_with(&prefix)) {
        &prefix
    } else {
        ""
    };
    let prior = previous.files.iter().map(|a| a.path.as_str()).collect();
    let (files, blobs) = files::catalog(read(root, prefix, &prior)?)?;
    let mut old: Map<&str> = previous
        .files
        .iter()
        .map(|a| (a.path.clone(), a.hash.as_str()))
        .collect();
    let mut report = Summary {
        at: crate::auth::now(),
        digest: hash(&serde_json::to_vec(&(id, &previous.id, &files))?),
        ..Default::default()
    };
    for a in &files {
        match old.remove(&a.path) {
            None => report.added.push(a.path.clone()),
            Some(v) if v != a.hash => report.changed.push(a.path.clone()),
            _ => {}
        }
    }
    report.removed = old.into_keys().collect();
    Ok(Snapshot {
        report,
        files,
        blobs,
    })
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Decision {
    base: u64,
    digest: String,
    request: Id,
}

pub async fn list(App(host): App<Host>, h: HeaderMap) -> Result<Json<Map<Summary>>> {
    host.owner(&h)?;
    let mut map = host
        .folders
        .summaries
        .lock()
        .map_err(|_| Error::Interrupted)?
        .clone();
    for id in host.folders.roots.keys() {
        map.entry(id.clone()).or_default();
    }
    Ok(Json(map))
}
pub async fn inspect(
    App(host): App<Host>,
    h: HeaderMap,
    Param(id): Param<Id>,
) -> Result<Json<Summary>> {
    host.owner(&h)?;
    tokio::task::spawn_blocking(move || {
        let report = check(&host, &id)?.report;
        host.folders
            .summaries
            .lock()
            .map_err(|_| Error::Interrupted)?
            .insert(id, report.clone());
        Ok(Json(report))
    })
    .await
    .map_err(|_| Error::Interrupted)?
}
pub async fn accept(
    App(host): App<Host>,
    h: HeaderMap,
    Param(id): Param<Id>,
    Json(q): Json<Decision>,
) -> Result<Json<History>> {
    host.owner(&h)?;
    tokio::task::spawn_blocking(move || {
        let Snapshot {
            report,
            files,
            blobs,
        } = check(&host, &id)?;
        ensure(
            report.digest == q.digest,
            "The folder changed. Inspect it again.",
        )?;
        ensure(
            !report.added.is_empty() || !report.removed.is_empty() || !report.changed.is_empty(),
            "The source is already current.",
        )?;
        let state = host.store()?.read();
        let source = state.sources.get(&id).ok_or(Error::Interrupted)?;
        let command = Command::Publish {
            source: Some(id.clone()),
            name: source.name.clone(),
            category: source.category.clone(),
            repository: String::new(),
            pin: String::new(),
            reference: format!("Local folder · {}", &q.digest[..12]),
            files,
        };
        let receipt = host.change(
            &h,
            Request {
                base: q.base,
                request: q.request,
                command,
            },
            &blobs,
        )?;
        host.folders
            .summaries
            .lock()
            .map_err(|_| Error::Interrupted)?
            .remove(&id);
        Ok(Json(receipt))
    })
    .await
    .map_err(|_| Error::Interrupted)?
}
