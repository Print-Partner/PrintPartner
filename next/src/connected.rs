//! A connected window has neither a workshop store nor a native command router.
use super::{Done, browser};
use axum::{
    Json, Router,
    http::{HeaderMap, StatusCode},
    response::Html,
    routing::{get, post},
};
use printpartner_next::{
    sources::{client, limited},
    storage::hash,
};
use reqwest::Url;
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Saved {
    version: u8,
    address: Option<String>,
}

fn save(root: &Path, address: Option<&str>) -> Done<()> {
    let mut tmp = tempfile::NamedTempFile::new_in(root)?;
    tmp.write_all(&serde_json::to_vec(&Saved {
        version: 1,
        address: address.map(str::to_owned),
    })?)?;
    tmp.as_file().sync_all()?;
    tmp.persist(root.join("connected-app.json"))?;
    Ok(())
}
fn target(remote: &str) -> Option<Url> {
    let url = Url::parse(remote).ok()?;
    let loopback = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    (matches!(url.scheme(), "https") || url.scheme() == "http" && loopback)
        .then_some(url)
        .filter(|u| remote.trim_end_matches('/') == u.origin().ascii_serialization())
}
async fn ready(url: &Url) -> bool {
    async {
        let response = client(4)?
            .get(
                url.join("/health")
                    .map_err(|_| printpartner_next::error::Error::Interrupted)?,
            )
            .send()
            .await?;
        Ok::<_, printpartner_next::error::Error>(
            limited(response, 1024).await? == b"Print Partner ready",
        )
    }
    .await
    .unwrap_or(false)
}
fn profile(root: &Path, url: &Url) -> PathBuf {
    root.join("connected")
        .join(hash(url.origin().ascii_serialization().as_bytes()))
}
pub async fn launch(
    root: &Path,
    requested: Option<&str>,
    local: bool,
    chooser: bool,
    program: Option<PathBuf>,
) -> Done<bool> {
    let file = root.join("connected-app.json");
    if local {
        if file.try_exists()? {
            save(root, None)?
        }
        return Ok(false);
    }
    let mut broken = false;
    let saved = if file.try_exists()? {
        let s = fs::read(&file)
            .ok()
            .filter(|v| v.len() < 4096)
            .and_then(|v| serde_json::from_slice::<Saved>(&v).ok());
        match s {
            Some(Saved {
                version: 1,
                address,
            }) => address,
            _ => {
                broken = true;
                None
            }
        }
    } else {
        None
    };
    let remote = requested.or(saved.as_deref());
    if !broken && !chooser && remote.is_none() {
        return Ok(false);
    }
    let url = remote.and_then(target);
    if !chooser
        && let Some(url) = url.as_ref()
        && ready(url).await
    {
        let origin = url.origin().ascii_serialization();
        if requested.is_some() {
            save(root, Some(&origin))?
        }
        let folder = profile(root, url);
        fs::create_dir_all(&folder)?;
        let mut window = browser(&folder, url, program)?;
        if !window.wait()?.success() {
            return Err("The connected window stopped unexpectedly.".into());
        }
        return Ok(true);
    }
    // Only the origin is remembered. No credentials or browser commands cross this boundary.
    let folder = url
        .as_ref()
        .map(|u| profile(root, u))
        .unwrap_or_else(|| root.join("connected/choose"));
    fs::create_dir_all(&folder)?;
    let addr = url
        .map(|u| u.origin().ascii_serialization())
        .unwrap_or_default();
    let info = if chooser {
        "Choose your workshop.".into()
    } else if addr.is_empty() {
        "The saved address could not be read. Enter an HTTPS or loopback address.".into()
    } else {
        format!("Nothing answered at {addr}. Check the host and try again.")
    };
    let html = include_str!("../ui/offline.html")
        .replace("@message", &info)
        .replace("@address", &addr);
    let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let expected = tcp.local_addr()?.to_string();
    let entry = Url::parse(&format!("http://{expected}"))?;
    let dir = root.to_path_buf();
    let (send, mut choice) = tokio::sync::watch::channel::<Option<Url>>(None);
    let from = addr.clone();
    let app = Router::new()
        .route("/", get(move || async move { Html(html) }))
        .route(
            "/choose",
            post(move |h: HeaderMap, Json(value): Json<String>| {
                let send = send.clone();
                let from = from.clone();
                let dir = dir.clone();
                let expected = expected.clone();
                async move {
                    if h.get("host").and_then(|v| v.to_str().ok()) != Some(&expected)
                        || h.get("origin").and_then(|v| v.to_str().ok())
                            != Some(&format!("http://{expected}"))
                        || !h.contains_key("x-print-partner")
                    {
                        return Err(StatusCode::FORBIDDEN);
                    }
                    let next = target(&value).ok_or(StatusCode::BAD_REQUEST)?;
                    if !ready(&next).await {
                        return Err(StatusCode::SERVICE_UNAVAILABLE);
                    }
                    let origin = next.origin().ascii_serialization();
                    save(&dir, Some(&origin)).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
                    let same = from == origin;
                    send.send(Some(next)).map_err(|_| StatusCode::GONE)?;
                    Ok(Json(if same { Some(origin) } else { None }))
                }
            }),
        );
    let mut window = browser(&folder, &entry, program.clone())?;
    let (stop, wait) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        axum::serve(tcp, app)
            .with_graceful_shutdown(async move {
                let _ = wait.await;
            })
            .await
    });
    loop {
        tokio::select! {
            result=choice.changed()=>{result?;break;}
            _=tokio::time::sleep(std::time::Duration::from_millis(150))=>{if window.try_wait()?.is_some(){break;}}
            _=tokio::signal::ctrl_c()=>{window.kill()?;window.wait()?;break;}
        }
    }
    let _ = stop.send(());
    server.await??;
    let Some(chosen) = choice.borrow().clone() else {
        return Ok(true);
    };
    let destination = profile(root, &chosen);
    if destination != folder {
        if window.try_wait()?.is_none() {
            window.kill()?;
        }
        window.wait()?;
        fs::create_dir_all(&destination)?;
        window = browser(&destination, &chosen, program)?;
    }
    if !window.wait()?.success() {
        return Err("The connected window stopped unexpectedly.".into());
    }
    Ok(true)
}
