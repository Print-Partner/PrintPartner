use crate::{
    command::{Command, Request},
    domain::*,
    error::*,
    files::{SOURCE_LIMIT, catalog, unpack},
    storage::Blobs,
    web::Host,
};
use axum::{Json, extract::State as App, http::HeaderMap};
use reqwest::{Client, Url};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::time::Duration;

pub fn repository(input: &str) -> Result<&str> {
    let name = input
        .trim()
        .trim_start_matches("https://github.com/")
        .trim_end_matches('/')
        .trim_end_matches(".git");
    let (org, repo) = name.split_once('/').ok_or_else(|| {
        Error::Invalid("Use a GitHub owner/repository or a GitHub repository URL.".into())
    })?;
    key(org)?;
    key(repo)?;
    Ok(name)
}
pub(crate) fn validate_ref(pin: &str) -> Result<()> {
    require(
        pin.len() <= 200 && pin.split('/').all(|s| key(s).is_ok()),
        "Use a branch name, release tag or commit.",
    )
}
pub fn model_page(input: &str) -> Result<()> {
    if input.is_empty() {
        return Ok(());
    }
    let error = || {
        Error::Invalid(
            "Enter a public Printables, MakerWorld or Thangs model URL without login details."
                .into(),
        )
    };
    let url = Url::parse(input).map_err(|_| error())?;
    let host = url.host_str().ok_or_else(error)?.trim_start_matches("www.");
    require(
        url.scheme() == "https"
            && matches!(host, "printables.com" | "makerworld.com" | "thangs.com")
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
            && url.port().is_none(),
        error().to_string(),
    )
}
pub fn client(seconds: u64) -> Result<Client> {
    Ok(Client::builder()
        .retry(reqwest::retry::never())
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .user_agent("PrintPartner-Next")
        .timeout(Duration::from_secs(seconds))
        .build()?)
}
pub async fn limited(response: reqwest::Response, limit: u64) -> Result<Vec<u8>> {
    let mut r = response.error_for_status()?;
    require(
        r.status().is_success() && r.content_length().is_none_or(|n| n <= limit),
        "The provider returned a redirect or an oversized file.",
    )?;
    let mut bytes = vec![];
    while let Some(chunk) = r.chunk().await? {
        require(
            (bytes.len() + chunk.len()) as u64 <= limit,
            "The provider response exceeded its limit.",
        )?;
        bytes.extend(chunk);
    }
    Ok(bytes)
}
fn github_get(host: &Host, url: String, seconds: u64) -> Result<reqwest::RequestBuilder> {
    let req = client(seconds)?.get(url);
    let token = host.store()?.local_secret("github")?.unwrap_or_default();
    Ok(if token.is_empty() {
        req
    } else {
        req.bearer_auth(token)
    })
}
async fn revision(host: &Host, repo: &str, pin: &str) -> Result<String> {
    let repo = repository(repo)?;
    validate_ref(pin)?;
    let path = format!("https://api.github.com/repos/{repo}/commits");
    let bytes = limited(
        github_get(host, path, 18)?
            .query(&[("sha", pin), ("per_page", "1")])
            .send()
            .await?,
        1024 * 1024,
    )
    .await?;
    let data: Value = serde_json::from_slice(&bytes)?;
    let sha = data[0]["sha"].as_str().unwrap_or("");
    require(
        sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit()),
        "GitHub did not return this revision.",
    )?;
    Ok(sha.into())
}
pub fn snapshot(raw: &[u8]) -> Result<(Vec<Asset>, Blobs)> {
    let data = unpack(raw, SOURCE_LIMIT)?;
    let mut files = Blobs::new();
    for (path, body) in data {
        let (_, relative) = path
            .split_once('/')
            .ok_or_else(|| Error::Invalid("The repository has no archive root.".into()))?;
        if relative.starts_with(".git/") {
            continue;
        }
        require(
            files.insert(relative.to_string(), body).is_none(),
            "Duplicate repository file.",
        )?
    }
    catalog(files)
}
#[derive(Deserialize, Serialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct Remote {
    pub source: Option<Id>,
    pub repository: String,
    pub pin: String,
    pub name: String,
    pub category: String,
    pub request: Id,
    pub base: u64,
    #[serde(default)]
    pub inspect: bool,
}
pub async fn github(
    App(host): App<Host>,
    h: HeaderMap,
    Json(input): Json<Remote>,
) -> Result<Json<Value>> {
    host.owner(&h)?;
    let repo = repository(&input.repository)?.to_string();
    key(&input.request)?;
    text(&input.name, 128, "a source name")?;
    require(input.request.len() <= 64, "Use a shorter request ID.")?;
    let sha = revision(&host, &repo, &input.pin).await?;
    if input.inspect {
        return Ok(Json(json!({"sha":sha})));
    }
    if let Some(id) = &input.source {
        let state = host.store()?.read();
        let s = state
            .sources
            .get(id)
            .ok_or_else(|| Error::Missing("Unknown repository.".into()))?;
        ensure(
            s.pin == input.pin && s.repository == repo,
            "Review the saved repository and branch.",
        )?;
        if s.versions.last().is_some_and(|v| v.reference == sha) {
            return Ok(Json(json!({"current":true})));
        }
    }
    let db = host.store()?;
    ensure(
        db.read().version == input.base,
        "The workshop changed. Review the source first.",
    )?;
    let marker = format!("sync/{}", input.request);
    let receipt = input.request.clone();
    let queue = Job {
        input: Remote {
            repository: repo,
            ..input
        },
        sha,
        at: crate::auth::now(),
        phase: Phase::Waiting,
    };
    ensure(
        db.private(&marker)?.is_none(),
        "The revision has already been requested.",
    )?;
    db.set_private(&marker, &serde_json::to_string(&queue)?)?;
    Ok(Json(json!({"job":receipt})))
}
#[derive(Deserialize)]
pub struct Schedule {
    hours: u64,
}
pub async fn schedule(
    App(host): App<Host>,
    h: HeaderMap,
    Json(q): Json<Schedule>,
) -> Result<Json<Value>> {
    host.owner(&h)?;
    require(
        matches!(q.hours, 0 | 1 | 6 | 24),
        "Choose off, hourly, every six hours or daily.",
    )?;
    host.store()?
        .set_private("source_hours", &q.hours.to_string())?;
    Ok(Json(json!({"hours":q.hours})))
}
pub async fn updates(App(host): App<Host>, h: HeaderMap) -> Result<Json<Value>> {
    host.reader(&h)?;
    let s = host.store()?;
    let mut versions = Map::new();
    for k in s.read().sources.keys() {
        if let Some(raw) = s.private(&format!("watch/{k}"))? {
            versions.insert(k.clone(), serde_json::from_str::<Value>(&raw)?);
        }
    }
    Ok(Json(
        json!({"hours":s.private("source_hours")?.unwrap_or_default(),"versions":versions}),
    ))
}
fn hours(host: &Host) -> Result<i64> {
    Ok(host
        .store()?
        .private("source_hours")?
        .as_deref()
        .and_then(|s| s.parse::<i64>().ok())
        .filter(|v| matches!(v, 1 | 6 | 24))
        .unwrap_or(0))
}
async fn check(host: &Host, first: bool) -> Result<()> {
    let interval = hours(host)?;
    if interval == 0 {
        return Ok(());
    }
    let state = host.store()?.read();
    for (id, s) in &state.sources {
        if s.repository.is_empty() || s.archived || !s.watch {
            continue;
        }
        let key = format!("watch/{id}");
        if !first && let Some(last) = host.store()?.private(&key)? {
            let previous: Value = serde_json::from_str(&last)?;
            if previous["pin"] == s.pin
                && crate::auth::now() - previous["at"].as_i64().unwrap_or_default()
                    < 3600 * interval
            {
                continue;
            }
        }
        if hours(host)? != interval {
            break;
        }
        let result = revision(host, &s.repository, &s.pin).await;
        let store = host.store()?;
        if store
            .read()
            .sources
            .get(id)
            .is_some_and(|now| now.watch && !now.archived && now.pin == s.pin)
        {
            store.set_private(
                &key,
                &json!({"at":crate::auth::now(),"pin":s.pin,"sha":result.ok()}).to_string(),
            )?
        }
    }
    Ok(())
}
pub async fn monitor(host: Host) {
    let mut first = true;
    loop {
        if check(&host, first).await.is_err() {
            eprintln!("Unable to check watched sources. Check the workshop data directory.")
        }
        first = false;
        tokio::time::sleep(Duration::from_secs(60)).await;
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Phase {
    Waiting,
    Downloading,
    Reading,
    Complete,
    Failed,
    Changed,
}
#[derive(Serialize, Deserialize)]
struct Job {
    input: Remote,
    sha: String,
    at: i64,
    phase: Phase,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Token {
    token: String,
}
pub async fn token(
    App(host): App<Host>,
    h: HeaderMap,
    Json(t): Json<Token>,
) -> Result<Json<Value>> {
    host.owner(&h)?;
    require(
        t.token.len() <= 1024 && t.token.bytes().all(|v| v.is_ascii_graphic()),
        "Check the GitHub token.",
    )?;
    let db = host.store()?;
    db.set_local_secret("github", &t.token)?;
    db.set_private("github_enabled", if t.token.is_empty() { "0" } else { "1" })?;
    Ok(Json(json!({"enabled":!t.token.is_empty()})))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Browse {
    repository: String,
}
pub async fn refs(
    App(host): App<Host>,
    h: HeaderMap,
    Json(body): Json<Browse>,
) -> Result<Json<Value>> {
    host.owner(&h)?;
    let repo = repository(&body.repository)?;
    let mut result = Map::new();
    for kind in ["branches", "tags"] {
        let mut items = vec![];
        for page in 1..=10 {
            let r = github_get(
                &host,
                format!("https://api.github.com/repos/{repo}/{kind}?per_page=100&page={page}"),
                18,
            )?;
            let response: Vec<Value> =
                serde_json::from_slice(&limited(r.send().await?, 2 * 1024 * 1024).await?)?;
            let names: Vec<_> = response
                .iter()
                .filter_map(|v| v["name"].as_str())
                .filter(|name| validate_ref(name).is_ok())
                .map(str::to_owned)
                .collect();
            items.extend(names);
            if response.len() < 100 {
                break;
            }
        }
        result.insert(kind.into(), items);
    }
    Ok(Json(json!(result)))
}
pub async fn jobs(App(host): App<Host>, h: HeaderMap) -> Result<Json<Value>> {
    host.owner(&h)?;
    let db = host.store()?;
    let mut stmt=db.db.prepare("SELECT value FROM private WHERE key LIKE 'sync/%' ORDER BY json_extract(value,'$.at') DESC, rowid DESC LIMIT 100")?;
    let mut out = vec![];
    for row in stmt.query_map([], |r| r.get::<_, String>(0))? {
        out.push(serde_json::from_str::<Job>(&row?)?)
    }
    Ok(Json(
        json!({"token":db.private("github_enabled")?.as_deref()==Some("1"),"jobs":out}),
    ))
}
fn save(host: &Host, job: &mut Job, phase: Phase) -> Result<()> {
    job.phase = phase;
    host.store()?.set_private(
        &format!("sync/{}", job.input.request),
        &serde_json::to_string(job)?,
    )
}
fn next(host: &Host) -> Result<Option<Job>> {
    use rusqlite::OptionalExtension;
    let db = host.store()?;
    let raw:Option<String>=db.db.query_row("SELECT value FROM private WHERE key LIKE 'sync/%' AND json_extract(value,'$.phase') IN ('waiting','downloading','reading') ORDER BY rowid LIMIT 1",[],|r|r.get(0)).optional()?;
    Ok(raw.map(|s| serde_json::from_str(&s)).transpose()?)
}
async fn retrieve(host: &Host, job: &mut Job, api: &str) -> Result<Phase> {
    let s = host.store()?.read();
    if s.history.iter().any(|e| e.id == job.input.request) {
        ensure(
            s.sources.values().any(|s| {
                s.versions
                    .iter()
                    .any(|v| v.id == job.input.request && v.reference == job.sha)
            }),
            "A different request used this identity.",
        )?;
        return Ok(Phase::Complete);
    }
    if s.version != job.input.base {
        return Ok(Phase::Changed);
    }
    let repo = repository(&job.input.repository)?.to_owned();
    save(host, job, Phase::Downloading)?;
    let r = github_get(host, format!("{api}/repos/{repo}/zipball/{}", job.sha), 150)?
        .send()
        .await?;
    // GitHub returns a short-lived archive URL. Never forward the API header.
    let r = if r.status().is_redirection() {
        let url = r
            .headers()
            .get("location")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| Url::parse(v).ok())
            .ok_or(Error::Interrupted)?;
        require(
            url.origin().ascii_serialization() == "https://codeload.github.com"
                && url.username().is_empty()
                && url.password().is_none(),
            "Unexpected archive host.",
        )?;
        client(150)?.get(url).send().await?
    } else {
        r
    };
    let body = limited(r, SOURCE_LIMIT).await?;
    save(host, job, Phase::Reading)?;
    let (files, blobs) = tokio::task::spawn_blocking(move || snapshot(&body))
        .await
        .map_err(|_| Error::Interrupted)??;
    let m = job.input.clone();
    let command = Command::Publish {
        source: m.source,
        name: m.name,
        category: m.category,
        repository: repo,
        pin: m.pin,
        reference: job.sha.clone(),
        files,
    };
    let mut db = host.store()?;
    if db.read().version != m.base {
        return Ok(Phase::Changed);
    }
    db.commit(
        Request {
            base: m.base,
            request: m.request,
            command,
        },
        "owner",
        &blobs,
    )?;
    host.signal(db.read().version);
    Ok(Phase::Complete)
}
pub async fn worker(host: Host) {
    loop {
        match next(&host) {
            Ok(Some(mut job)) => {
                let result = retrieve(&host, &mut job, "https://api.github.com")
                    .await
                    .unwrap_or(Phase::Failed);
                if save(&host, &mut job, result).is_err() {
                    eprintln!("Unable to save source import results.");
                    return;
                }
            }
            Ok(None) => tokio::time::sleep(Duration::from_secs(1)).await,
            Err(_) => {
                eprintln!("Unable to read the local source queue.");
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{files::archive, storage::Store};
    #[tokio::test]
    async fn restart_finishes_the_reviewed_revision_once() {
        let dir = tempfile::tempdir().unwrap();
        let open = || Host::new(Store::open(dir.path()).unwrap(), "http://localhost".into());
        let host = open();
        let mut job = Job {
            at: 0,
            phase: Phase::Waiting,
            sha: "c".repeat(40),
            input: Remote {
                repository: "sample/kit".into(),
                pin: "main".into(),
                source: None,
                base: 0,
                request: "one".into(),
                inspect: false,
                category: "Bench".into(),
                name: "Original".into(),
            },
        };
        save(&host, &mut job, Phase::Downloading).unwrap();
        drop(host);
        let host = open();
        let mut job = next(&host).unwrap().unwrap();
        let bytes=archive(Blobs::from([("kit-a/parts/screw.stl".into(),b"solid t\nfacet normal 0 0 1\nouter loop\nvertex 0 0 0\nvertex 1 0 0\nvertex 0 1 1\nendloop\nendfacet\nendsolid t\n".to_vec())])).unwrap();
        let path = format!("/repos/sample/kit/zipball/{}", job.sha);
        let app =
            axum::Router::new().route(&path, axum::routing::get(move || async move { bytes }));
        let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let api = format!("http://{}", tcp.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(tcp, app).await.unwrap() });
        assert!(matches!(
            retrieve(&host, &mut job, &api).await.unwrap(),
            Phase::Complete
        ));
        server.abort();
        drop(host);
        let host = open();
        let mut job = next(&host).unwrap().unwrap();
        let phase = retrieve(&host, &mut job, &api).await.unwrap();
        assert!(matches!(phase, Phase::Complete));
        save(&host, &mut job, phase).unwrap();
        assert!(next(&host).unwrap().is_none());
        let s = host.store().unwrap().read();
        assert_eq!(s.version, 1);
        let version = &s.sources["one"].versions[0];
        assert_eq!(version.files[0].path, "parts/screw.stl");
        assert_eq!(version.reference, "c".repeat(40));
    }
}
