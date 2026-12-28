//! Only a small numeric process description may cross the slicer boundary.
//! Discovered INI and JSON files never become command arguments.
use crate::{
    domain::*,
    error::*,
    storage::{Store, hash},
    web::Host,
};
use axum::{Json, extract::State as App, http::HeaderMap};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    fs,
    io::Read,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::SystemTime,
};

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct Process {
    layer_height: Option<f64>,
    perimeters: Option<u16>,
    fill_density: Option<f64>,
    top_solid_layers: Option<u16>,
    bottom_solid_layers: Option<u16>,
}
impl Process {
    pub fn ini(&self) -> Result<String> {
        require(
            self.layer_height.is_none_or(|v| (0.04..=1.).contains(&v))
                && self.perimeters.is_none_or(|v| (1..=50).contains(&v))
                && self.fill_density.is_none_or(|v| (0.0..=100.).contains(&v))
                && [self.top_solid_layers, self.bottom_solid_layers]
                    .iter()
                    .flatten()
                    .all(|v| *v <= 100),
            "Check layer height, walls, solid layers and infill.",
        )?;
        let mut ini = String::new();
        for (name, value) in serde_json::to_value(self)?
            .as_object()
            .ok_or(Error::Interrupted)?
        {
            if value.is_number() {
                let unit = if name == "fill_density" { "%" } else { "" };
                ini.push_str(&format!("{name} = {value}{unit}\n"));
            }
        }
        require(!ini.is_empty(), "Specify at least one print setting.")?;
        Ok(ini)
    }
}
#[derive(Clone, Serialize, Deserialize)]
struct Profile {
    id: Id,
    version: Id,
    root: Id,
    app: String,
    kind: String,
    name: String,
    process: Option<Process>,
    detail: String,
    stale: bool,
}
#[derive(Clone)]
struct Root {
    id: Id,
    app: String,
    path: PathBuf,
    label: String,
}
#[derive(Default, Clone)]
pub struct Library {
    roots: Vec<Root>,
    shared: bool,
    cache: Arc<Mutex<Map<(SystemTime, u64, Profile)>>>,
}
#[derive(Default, Serialize, Deserialize)]
struct Preferences {
    disabled: BTreeSet<Id>,
    preferred: Option<Id>,
    custom: Map<Profile>,
}
#[derive(Serialize)]
struct Catalog {
    shared: bool,
    sources: Vec<Value>,
    profiles: Vec<Profile>,
    preferred: Option<Id>,
    revision: Id,
}
const PREFS: &str = "slicer-library";
fn settings(db: &Store) -> Result<Preferences> {
    Ok(db
        .private(PREFS)?
        .map(|s| serde_json::from_str(&s))
        .transpose()?
        .unwrap_or_default())
}
fn fingerprint(p: &Preferences) -> Result<Id> {
    Ok(hash(&serde_json::to_vec(p)?))
}

impl Library {
    pub fn shared() -> Self {
        Self {
            shared: true,
            ..Self::default()
        }
    }
    pub fn open(overrides: &[String], desktop: bool) -> Result<Self> {
        let mut paths = Vec::new();
        for value in overrides {
            let (app, path) = value
                .split_once('=')
                .ok_or_else(|| Error::Invalid("Use prusa=DIR, orca=DIR or bambu=DIR.".into()))?;
            require(
                matches!(app, "prusa" | "orca" | "bambu"),
                "Choose prusa, orca or bambu.",
            )?;
            paths.push((app.to_owned(), PathBuf::from(path)));
        }
        for (app, name) in [
            ("prusa", "PrusaSlicer"),
            ("orca", "OrcaSlicer"),
            ("bambu", "BambuStudio"),
        ] {
            if paths.iter().any(|(a, _)| a == app) {
                continue;
            }
            if let Some(p) = std::env::var_os(format!("SLICER_{}_DIR", app.to_uppercase())) {
                paths.push((app.into(), p.into()));
                continue;
            }
            let mut defaults = vec![PathBuf::from("/slicer-profiles").join(app)];
            if desktop {
                for key in ["APPDATA", "XDG_CONFIG_HOME"] {
                    if let Some(base) = std::env::var_os(key) {
                        defaults.push(PathBuf::from(base).join(name))
                    }
                }
                if let Some(base) = std::env::var_os("HOME") {
                    let home = PathBuf::from(base);
                    for sub in [".config", "Library/Application Support"] {
                        defaults.push(home.join(sub).join(name));
                    }
                    let package = match app {
                        "prusa" => "com.prusa3d.PrusaSlicer",
                        "orca" => "io.github.softfever.OrcaSlicer",
                        _ => "com.bambulab.BambuStudio",
                    };
                    defaults.push(
                        home.join(".var/app")
                            .join(package)
                            .join("config")
                            .join(name),
                    );
                }
            }
            for dir in defaults.into_iter().filter(|p| p.is_dir()) {
                paths.push((app.into(), dir));
            }
        }
        let mut library = Self::default();
        let mut seen = BTreeSet::new();
        for (app, path) in paths {
            require(
                path.is_absolute()
                    && !path
                        .components()
                        .any(|v| v == std::path::Component::ParentDir)
                    && path.parent().is_some(),
                "Use an absolute slicer configuration folder.",
            )?;
            // Windows canonicalization adds the verbatim path prefix even to an ordinary drive path.
            #[cfg(windows)]
            let path = if fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir() && !m.is_symlink()) {
                path.canonicalize().unwrap_or(path)
            } else {
                path
            };
            if !seen.insert(path.clone()) {
                continue;
            }
            require(seen.len() <= 16, "Choose up to 16 slicer folders.")?;
            let id = hash(path.as_os_str().as_encoded_bytes());
            let label = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            library.roots.push(Root {
                id,
                app,
                path,
                label,
            });
        }
        Ok(library)
    }
    fn scan(&self, prefs: &Preferences, force: bool) -> Result<Catalog> {
        let mut cache = self.cache.lock().map_err(|_| Error::Interrupted)?;
        let mut next = Map::new();
        let mut sources = vec![];
        let mut profiles: Vec<_> = prefs.custom.values().cloned().collect();
        for root in &self.roots {
            let disabled = prefs.disabled.contains(&root.id);
            let mut scan = Scan {
                root,
                old: &cache,
                next: &mut next,
                profiles: &mut profiles,
                force,
                errors: 0,
                entries: 0,
                bytes: 0,
            };
            if !disabled {
                if root.path.is_dir() && root.path.canonicalize().is_ok_and(|p| p == root.path) {
                    scan.walk(&root.path, 0, None);
                } else {
                    scan.errors += 1;
                }
            }
            sources.push(
                json!({"id":root.id,"app":root.app,"label":root.label,"disabled":disabled,"errors":scan.errors}),
            );
        }
        *cache = next;
        profiles.sort_by_cached_key(|x| clean(&x.name));
        Ok(Catalog {
            shared: self.shared,
            sources,
            profiles,
            preferred: prefs.preferred.clone(),
            revision: fingerprint(prefs)?,
        })
    }
    pub async fn monitor(self, host: Host) {
        if self.roots.is_empty() {
            return;
        }
        loop {
            let host = host.clone();
            let Ok(Ok(_)) = tokio::task::spawn_blocking(move || catalog(&host, false)).await else {
                eprintln!("Profile sync paused. Reopen the profile library to retry.");
                return;
            };
            tokio::time::sleep(std::time::Duration::from_secs(4)).await;
        }
    }
}

struct Scan<'a> {
    root: &'a Root,
    old: &'a Map<(SystemTime, u64, Profile)>,
    next: &'a mut Map<(SystemTime, u64, Profile)>,
    profiles: &'a mut Vec<Profile>,
    force: bool,
    errors: usize,
    entries: usize,
    bytes: u64,
}
impl Scan<'_> {
    fn walk(&mut self, path: &Path, depth: u8, kind: Option<&str>) {
        let Ok(dir) = fs::read_dir(path) else {
            self.errors += 1;
            return;
        };
        for entry in dir {
            self.entries += 1;
            if self.entries > 8192 || self.profiles.len() >= 4096 || self.bytes > 64 * 1024 * 1024 {
                self.errors += 1;
                break;
            }
            let Ok(entry) = entry else {
                self.errors += 1;
                continue;
            };
            let path = entry.path();
            let Ok(ty) = entry.file_type() else {
                self.errors += 1;
                continue;
            };
            if ty.is_symlink() {
                self.errors += 1;
                continue;
            }
            if ty.is_dir() && depth < 3 && kind.is_none() {
                let name = entry.file_name();
                let sub = match name.to_str() {
                    Some("print" | "process") => Some("process"),
                    Some("printer" | "machine") => Some("printer"),
                    Some("filament") => Some("filament"),
                    Some("user") if depth == 0 => None,
                    _ if depth == 1
                        && path.parent().and_then(Path::file_name) == Some("user".as_ref()) =>
                    {
                        None
                    }
                    _ => continue,
                };
                self.walk(&path, depth + 1, sub)
            } else if ty.is_file()
                && let Some(category) = kind
            {
                let ext = if self.root.app == "prusa" {
                    "ini"
                } else {
                    "json"
                };
                if path
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case(ext))
                {
                    self.read(&path, category)
                }
            }
        }
    }
    fn read(&mut self, path: &Path, kind: &str) {
        let id = hash(path.as_os_str().as_encoded_bytes());
        let found = (|| {
            let meta = fs::symlink_metadata(path).ok()?;
            let time = meta.modified().ok()?;
            let size = meta.len();
            if !meta.is_file() || size > 524288 {
                return None;
            }
            self.bytes += size;
            if !self.force
                && let Some((modified, bytes, profile)) = self.old.get(&id)
                && *modified == time
                && *bytes == size
                && !profile.stale
            {
                return Some((time, size, profile.clone()));
            }
            if path.canonicalize().ok()? != path {
                return None;
            }
            let mut raw = String::new();
            fs::File::open(path)
                .ok()?
                .take(524289)
                .read_to_string(&mut raw)
                .ok()?;
            if raw.len() as u64 != size {
                return None;
            }
            let label = path.file_stem()?.to_str()?;
            let profile = parse(self.root, &id, label, kind, &raw)?;
            Some((time, size, profile))
        })();
        if let Some(row) = found {
            self.profiles.push(row.2.clone());
            self.next.insert(id, row);
        } else {
            self.errors += 1;
            if let Some(mut old) = self.old.get(&id).cloned() {
                old.2.stale = true;
                self.profiles.push(old.2.clone());
                self.next.insert(id, old);
            }
        }
    }
}

fn parse(root: &Root, id: &str, label: &str, kind: &str, raw: &str) -> Option<Profile> {
    let obj = if root.app == "prusa" {
        let mut rows = serde_json::Map::new();
        for line in raw
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.starts_with(['#', ';', '[']))
        {
            let (k, v) = line.split_once('=')?;
            rows.insert(k.trim().to_owned(), Value::String(v.trim().to_owned()));
        }
        rows
    } else {
        serde_json::from_str::<Value>(raw)
            .ok()?
            .as_object()?
            .clone()
    };
    if obj.is_empty() {
        return None;
    }
    let get = |k: &str| {
        let v = obj.get(k)?;
        let v = v.as_array().and_then(|rows| rows.first()).unwrap_or(v);
        match v {
            Value::Number(n) => Some(n.to_string()),
            Value::String(s) => Some(s.trim().to_owned()),
            _ => None,
        }
    };
    let name = if root.app == "prusa" {
        label.into()
    } else {
        get("name").unwrap_or_else(|| label.into())
    };
    text(&name, 160, "a profile name").ok()?;
    let mut process = None;
    let detail = match kind {
        "process" => {
            let mut settings = serde_json::Map::new();
            for (key, alt) in [
                ("layer_height", "layer_height"),
                ("perimeters", "wall_loops"),
                ("fill_density", "sparse_infill_density"),
                ("top_solid_layers", "top_shell_layers"),
                ("bottom_solid_layers", "bottom_shell_layers"),
            ] {
                if obj.contains_key(key) || obj.contains_key(alt) {
                    let value = get(key).or_else(|| get(alt))?;
                    let n = if key == "fill_density" {
                        json!(value.trim_end_matches('%').parse::<f64>().ok()?)
                    } else if key == "layer_height" {
                        json!(value.parse::<f64>().ok()?)
                    } else {
                        json!(value.parse::<u16>().ok()?)
                    };
                    if !n.is_number() {
                        return None;
                    }
                    settings.insert(key.into(), n);
                }
            }
            if !settings.is_empty() {
                let p: Process = serde_json::from_value(Value::Object(settings)).ok()?;
                p.ini().ok()?;
                process = Some(p);
            }
            if get("inherits").is_some_and(|v| !v.is_empty()) {
                "Overrides only. Inherited settings stay in the original slicer.".into()
            } else {
                String::new()
            }
        }
        "printer" => get("nozzle_diameter")
            .and_then(|s| s.parse::<f64>().ok())
            .filter(|n| (0.1..=3.).contains(n))
            .map(|n| format!("{n} mm nozzle"))
            .unwrap_or_default(),
        _ => get("filament_type")
            .filter(|s| {
                s.len() <= 32 && s.chars().all(|c| c.is_alphanumeric() || " -_+".contains(c))
            })
            .unwrap_or_default(),
    };
    let version = hash(&serde_json::to_vec(&(&name, &process, &detail)).ok()?);
    Some(Profile {
        id: id.into(),
        version,
        root: root.id.clone(),
        app: root.app.clone(),
        kind: kind.into(),
        name,
        process,
        detail,
        stale: false,
    })
}

fn catalog(host: &Host, force: bool) -> Result<Catalog> {
    let prefs = {
        let db = host.store()?;
        settings(&db)?
    };
    host.profiles.scan(&prefs, force)
}
pub async fn list(App(host): App<Host>, h: HeaderMap) -> Result<Json<Value>> {
    host.owner(&h)?;
    tokio::task::spawn_blocking(move || Ok(Json(json!(catalog(&host, false)?))))
        .await
        .map_err(|_| Error::Interrupted)?
}
#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Change {
    Sync,
    Watch {
        root: Id,
        enabled: bool,
    },
    Prefer {
        id: Option<Id>,
    },
    Save {
        id: Option<Id>,
        name: String,
        process: Process,
    },
    Remove {
        id: Id,
    },
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Edit {
    revision: Id,
    change: Change,
}
pub async fn edit(
    App(host): App<Host>,
    h: HeaderMap,
    Json(edit): Json<Edit>,
) -> Result<Json<Value>> {
    host.owner(&h)?;
    tokio::task::spawn_blocking(move || {
        let found = catalog(&host, true)?;
        {
            let db = host.store()?;
            if db.device(&h)?.access != crate::auth::Access::Owner {
                return Err(Error::Forbidden);
            }
            let mut p = settings(&db)?;
            ensure(
                fingerprint(&p)? == edit.revision && found.revision == edit.revision,
                "Slicer preferences changed. Reopen the library.",
            )?;
            match edit.change {
                Change::Sync => {}
                Change::Watch { root, enabled } => {
                    require(
                        host.profiles.roots.iter().any(|r| r.id == root),
                        "Choose a known slicer folder.",
                    )?;
                    if enabled {
                        p.disabled.remove(&root);
                    } else {
                        p.disabled.insert(root);
                    }
                }
                Change::Prefer { id } => {
                    ensure(
                        !host.profiles.shared,
                        "Change the default on the workshop host.",
                    )?;
                    if let Some(k) = &id {
                        require(
                            found
                                .profiles
                                .iter()
                                .any(|p| p.id == *k && p.process.is_some() && !p.stale),
                            "Choose a current process profile.",
                        )?
                    }
                    p.preferred = id;
                }
                Change::Save { id, name, process } => {
                    text(&name, 96, "a profile name")?;
                    let version = hash(process.ini()?.as_bytes());
                    let id = match id {
                        Some(id) => {
                            require(
                                p.custom.contains_key(&id),
                                "Choose a saved workshop profile.",
                            )?;
                            id
                        }
                        None => {
                            require(p.custom.len() < 128, "Keep up to 128 workshop profiles.")?;
                            uuid::Uuid::new_v4().to_string()
                        }
                    };
                    p.custom.insert(
                        id.clone(),
                        Profile {
                            id,
                            name,
                            version,
                            root: String::new(),
                            app: "workshop".into(),
                            kind: "process".into(),
                            process: Some(process),
                            stale: false,
                            detail: String::new(),
                        },
                    );
                }
                Change::Remove { id } => {
                    require(p.custom.remove(&id).is_some(), "Choose a workshop profile.")?;
                    if p.preferred.as_ref() == Some(&id) {
                        p.preferred = None
                    }
                }
            }
            db.set_private(PREFS, &serde_json::to_string(&p)?)?;
        }
        Ok(Json(json!(catalog(&host, true)?)))
    })
    .await
    .map_err(|_| Error::Interrupted)?
}
#[derive(Deserialize, Serialize, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Choice {
    id: Id,
    version: Id,
}
impl Choice {
    pub fn resolve(&self, host: &Host) -> Result<(String, Process)> {
        catalog(host, true)?
            .profiles
            .into_iter()
            .find(|p| p.id == self.id && p.version == self.version && !p.stale)
            .and_then(|p| Some((p.name, p.process?)))
            .ok_or_else(|| {
                Error::Conflict(
                    "This profile changed. Reopen the plate and choose it again.".into(),
                )
            })
    }
}
