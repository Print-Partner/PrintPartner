use pp_api::catalog::{CoverFetcher, CoverFuture};
use pp_net::{
    network::{CheckedDns, Policy, checked_client},
    outbound::SystemResolver,
};
use pp_services::catalog::{MAX_COVER_BYTES, MAX_COVER_PAGE_BYTES};
use reqwest::{Client, Response, Url, header};
use std::{net::IpAddr, sync::Arc, time::Duration};

const USER_AGENT: &str = "PrintPartner/2.0 (source cover)";
const MAX_URL_LEN: usize = 2_048;
const MAX_REDIRECTS: usize = 5;

#[derive(Clone)]
pub(super) struct CoverTransport {
    client: Client,
}

impl CoverTransport {
    pub(super) fn new() -> anyhow::Result<Self> {
        let client = checked_client(CheckedDns::new(
            Arc::new(SystemResolver),
            Policy::Public,
            "Source cover URL requires a public host",
        ))?
        .redirect(reqwest::redirect::Policy::none())
        .pool_max_idle_per_host(0)
        .user_agent(USER_AGENT)
        .build()?;
        Ok(Self { client })
    }
}

impl CoverFetcher for CoverTransport {
    fn fetch_page<'a>(&'a self, url: &'a str) -> CoverFuture<'a, String> {
        Box::pin(async move {
            tokio::time::timeout(Duration::from_secs(15), async {
                let response = follow(&self.client, url).await?;
                let bytes = bounded_body(response, MAX_COVER_PAGE_BYTES).await?;
                Some(String::from_utf8_lossy(&bytes).into_owned())
            })
            .await
            .ok()
            .flatten()
        })
    }

    fn download_image<'a>(&'a self, url: &'a str) -> CoverFuture<'a, Vec<u8>> {
        Box::pin(async move {
            tokio::time::timeout(Duration::from_secs(20), async {
                let response = follow(&self.client, url).await?;
                let content_type = response
                    .headers()
                    .get(header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .split(';')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .to_ascii_lowercase();
                if !content_type.starts_with("image/") {
                    return None;
                }
                let bytes = bounded_body(response, MAX_COVER_BYTES).await?;
                (!bytes.is_empty()).then_some(bytes)
            })
            .await
            .ok()
            .flatten()
        })
    }
}

fn public_url(raw: &str) -> Option<Url> {
    if raw.len() > MAX_URL_LEN {
        return None;
    }
    let url = Url::parse(raw).ok()?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    let host = url.host_str()?;
    if let Ok(ip) = host.trim_matches(['[', ']']).parse::<IpAddr>()
        && !Policy::Public.allows(ip)
    {
        return None;
    }
    Some(url)
}

fn redirect_target(from: &Url, location: &header::HeaderValue) -> Option<Url> {
    let target = from.join(location.to_str().ok()?).ok()?;
    if from.scheme() == "https" && target.scheme() != "https" {
        return None;
    }
    public_url(target.as_str())
}

async fn follow(client: &Client, raw: &str) -> Option<Response> {
    let mut url = public_url(raw)?;
    for hop in 0..=MAX_REDIRECTS {
        let response = client.get(url.clone()).send().await.ok()?;
        if !response.status().is_redirection() {
            return response.status().is_success().then_some(response);
        }
        if hop == MAX_REDIRECTS {
            return None;
        }
        url = redirect_target(&url, response.headers().get(header::LOCATION)?)?;
    }
    None
}

async fn bounded_body(mut response: Response, max_bytes: usize) -> Option<Vec<u8>> {
    if response
        .content_length()
        .is_some_and(|n| n > max_bytes as u64)
    {
        return None;
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if chunk.len() > max_bytes - body.len() {
            return None;
        }
        body.extend_from_slice(&chunk);
    }
    Some(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_private_literal_hosts_and_https_downgrades() {
        for bad in [
            "http://127.0.0.1/a.png",
            "http://10.0.0.1/a.png",
            "http://169.254.169.254/x",
            "http://[::1]/a.png",
            "file:///etc/passwd",
            "https://user:pass@example.com/a.png",
        ] {
            assert!(public_url(bad).is_none(), "{bad}");
        }
        assert!(public_url("https://opengraph.githubassets.com/1/a/b").is_some());
        let from = Url::parse("https://example.com/page").unwrap();
        assert!(
            redirect_target(
                &from,
                &header::HeaderValue::from_static("http://example.com/a.png")
            )
            .is_none()
        );
        assert!(
            redirect_target(
                &from,
                &header::HeaderValue::from_static("https://127.0.0.1/a.png")
            )
            .is_none()
        );
    }
}
