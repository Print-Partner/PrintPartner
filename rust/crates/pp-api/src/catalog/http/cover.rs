use super::{App, Principal, reject, source_id};
use axum::{
    Extension,
    extract::{Path, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use pp_services::catalog::{
    CoverCandidate, CoverProject, MAX_COVER_BYTES, cover_media_type, extract_og_image_url,
    resolve_cover_candidates,
};
use pp_storage::{auth::Secret, catalog::cover::SourceCoverError, read_model::Credential};
use std::{
    fs::{self, File},
    future::Future,
    io::Read,
    pin::Pin,
    sync::{Arc, atomic::AtomicBool},
    time::Duration,
};

pub type CoverFuture<'a, T> = Pin<Box<dyn Future<Output = Option<T>> + Send + 'a>>;

/// Outbound HTTP fetcher for remote Source cover candidates.
pub trait CoverFetcher: Clone + Send + Sync + 'static {
    fn fetch_page<'a>(&'a self, url: &'a str) -> CoverFuture<'a, String>;
    fn download_image<'a>(&'a self, url: &'a str) -> CoverFuture<'a, Vec<u8>>;
}

pub(super) trait DynCoverFetcher: Send + Sync {
    fn fetch_page<'a>(&'a self, url: &'a str) -> CoverFuture<'a, String>;
    fn download_image<'a>(&'a self, url: &'a str) -> CoverFuture<'a, Vec<u8>>;
}

impl<T: CoverFetcher> DynCoverFetcher for T {
    fn fetch_page<'a>(&'a self, url: &'a str) -> CoverFuture<'a, String> {
        CoverFetcher::fetch_page(self, url)
    }

    fn download_image<'a>(&'a self, url: &'a str) -> CoverFuture<'a, Vec<u8>> {
        CoverFetcher::download_image(self, url)
    }
}

pub(super) async fn get_cover(
    State(app): State<App>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
) -> Response {
    let Some(id) = source_id(&id) else {
        return reject(StatusCode::NOT_FOUND, "Source not found");
    };
    let Ok(covers_client) = app
        .owner
        .lock()
        .map_err(|_| ())
        .and_then(|o| o.source_covers(app.config.policy).map_err(|_| ()))
    else {
        return reject(StatusCode::INTERNAL_SERVER_ERROR, "Catalog unavailable");
    };
    let (lookup_client, creds) = (covers_client.clone(), read_credential(principal));
    let source = match tokio::task::spawn_blocking(move || {
        lookup_client.lookup(creds, id, &AtomicBool::new(false), Duration::from_secs(5))
    })
    .await
    {
        Ok(Ok(source)) => source,
        Ok(Err(SourceCoverError::NotFound)) => {
            return reject(StatusCode::NOT_FOUND, "Source not found");
        }
        Ok(Err(SourceCoverError::Writer(failure))) => {
            return crate::problem::writer_failure(&failure);
        }
        Err(_) => return reject(StatusCode::INTERNAL_SERVER_ERROR, "Catalog unavailable"),
    };

    let (cache_client, cache_key) = (covers_client.clone(), source.cache_key.clone());
    if let Ok(Some(bytes)) =
        tokio::task::spawn_blocking(move || cache_client.read_cached(id, &cache_key)).await
    {
        return image_response(bytes);
    }

    let (url, kind, stype, local_path, meta) = (
        source.url,
        source.source_kind,
        source.source_type,
        source.local_path,
        source.metadata_json,
    );
    let Ok(candidates) = tokio::task::spawn_blocking(move || {
        resolve_cover_candidates(&CoverProject {
            id,
            url: &url,
            source_kind: kind.as_deref(),
            source_type: stype.as_deref(),
            local_path: local_path.as_deref(),
            metadata_json: meta.as_deref(),
        })
    })
    .await
    else {
        return reject(StatusCode::INTERNAL_SERVER_ERROR, "Catalog unavailable");
    };

    for candidate in candidates {
        let resolved = match &candidate {
            CoverCandidate::RepoFile(path) => {
                let path = path.clone();
                tokio::task::spawn_blocking(move || read_local_image(&path))
                    .await
                    .ok()
                    .flatten()
                    .map(|b| (candidate.resolved_from(), b))
            }
            CoverCandidate::Metadata(url) | CoverCandidate::GithubOpenGraph(url) => {
                download_remote(app.covers.as_ref(), url)
                    .await
                    .map(|b| (candidate.resolved_from(), b))
            }
            CoverCandidate::PageRefetch(page_url) => fetch_og_image(app.covers.as_ref(), page_url)
                .await
                .map(|b| ("og_image", b)),
        };
        if let Some((resolved_from, bytes)) = resolved {
            let (write_client, cache_key, write_bytes) = (
                covers_client.clone(),
                source.cache_key.clone(),
                bytes.clone(),
            );
            let _ = tokio::task::spawn_blocking(move || {
                write_client.write_cached(id, &cache_key, resolved_from, &write_bytes)
            })
            .await;
            return image_response(bytes);
        }
    }
    // 204 rather than 404: Sources commonly have no cover and the Library probes each card.
    StatusCode::NO_CONTENT.into_response()
}

fn read_credential(principal: Principal) -> Credential {
    match principal {
        Principal::Session(token) => Credential::Session(Secret::new(token)),
        Principal::ApiKey { tenant, secret } => Credential::ApiKey {
            routed_tenant: tenant,
            secret: Secret::new(secret),
        },
    }
}

fn image_response(bytes: Vec<u8>) -> Response {
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, cover_media_type(&bytes))],
        bytes,
    )
        .into_response()
}

fn read_local_image(path: &std::path::Path) -> Option<Vec<u8>> {
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.file_type().is_file() || meta.len() == 0 || meta.len() > MAX_COVER_BYTES as u64 {
        return None;
    }
    let mut bytes = Vec::new();
    File::open(path)
        .ok()?
        .take(MAX_COVER_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    (!bytes.is_empty() && bytes.len() <= MAX_COVER_BYTES).then_some(bytes)
}

async fn download_remote(fetcher: Option<&Arc<dyn DynCoverFetcher>>, url: &str) -> Option<Vec<u8>> {
    let bytes = fetcher?.download_image(url).await?;
    (!bytes.is_empty() && bytes.len() <= MAX_COVER_BYTES).then_some(bytes)
}

async fn fetch_og_image(
    fetcher: Option<&Arc<dyn DynCoverFetcher>>,
    page_url: &str,
) -> Option<Vec<u8>> {
    let fetcher = fetcher?;
    let html = fetcher.fetch_page(page_url).await?;
    let raw_image = extract_og_image_url(&html)?;
    let target = reqwest::Url::parse(page_url)
        .ok()
        .and_then(|base| base.join(&raw_image).ok())
        .map(String::from)
        .unwrap_or(raw_image);
    download_remote(Some(fetcher), &target).await
}
