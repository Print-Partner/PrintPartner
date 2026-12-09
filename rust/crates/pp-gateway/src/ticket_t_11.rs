#![cfg(test)]
//! T-11: asset methods, HEAD, content types and session guards on the
//! replacement UI snapshot.

use super::*;
use http_body_util::BodyExt;
use std::collections::BTreeMap;

const ASSETS: [(&str, &str); 7] = [
    ("app.js", "text/javascript"),
    ("app.css", "text/css"),
    ("font.woff2", "font/woff2"),
    ("image.webp", "image/webp"),
    ("favicon.ico", "image/x-icon"),
    ("module.wasm", "application/wasm"),
    ("data.json", "application/json"),
];

struct Fixture {
    gateway: Gateway,
    cookie: String,
    _status: tokio::sync::watch::Sender<RustStatus>,
}

impl Fixture {
    async fn start() -> Self {
        let mut files = BTreeMap::from([
            (
                "index.html".to_owned(),
                Arc::<[u8]>::from(&b"<html>desktop</html>"[..]),
            ),
            ("manifest.json".to_owned(), Arc::<[u8]>::from(&b"{}"[..])),
        ]);
        for (name, _) in ASSETS {
            files.insert(format!("assets/{name}"), Arc::<[u8]>::from(&b"asset"[..]));
        }
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (_status, receiver) = tokio::sync::watch::channel(RustStatus::Ready);
        let mut gateway = Gateway::start_rust_only(
            listener,
            ServedUi::Replacement(Arc::new(files)),
            |_| {
                axum::Router::new().route(
                    "/api/v1/filaments/custom",
                    axum::routing::get(|| async { "api-route" }),
                )
            },
            receiver,
            Arc::new(slice0_mount::NoHosts),
            SignOut::EndsRuntime,
        )
        .unwrap();
        let cookie = gateway.test_session().await;
        Self {
            gateway,
            cookie,
            _status,
        }
    }

    fn request(&self, method: &str, path: &str) -> Request<Body> {
        Request::builder()
            .method(method)
            .uri(path)
            .header("host", &self.gateway.state.host)
            .header("origin", self.gateway.origin())
            .header("cookie", &self.cookie)
            .header("accept", "text/html")
            .body(Body::empty())
            .unwrap()
    }

    async fn response(&self, method: &str, path: &str) -> Response<Body> {
        handle(
            State(self.gateway.state.clone()),
            self.request(method, path),
        )
        .await
    }

    async fn stop(self) {
        self.gateway.stop().await.unwrap();
    }
}

#[tokio::test]
async fn ticket_t_11_spa_head_and_asset_methods() {
    let fixture = Fixture::start().await;
    for path in ["/builds/42", "/assets/app.js"] {
        let get = fixture.response("GET", path).await;
        assert_eq!(get.status(), StatusCode::OK);
        let mime = get.headers()["content-type"].clone();
        let bytes = get.into_body().collect().await.unwrap().to_bytes();
        let head = fixture.response("HEAD", path).await;
        assert_eq!(head.status(), StatusCode::OK, "{path}");
        assert_eq!(head.headers()["content-type"], mime);
        assert_eq!(head.headers()["content-length"], bytes.len().to_string());
        assert!(
            head.into_body()
                .collect()
                .await
                .unwrap()
                .to_bytes()
                .is_empty()
        );
    }
    for method in ["POST", "PUT", "DELETE", "OPTIONS"] {
        let response = fixture.response(method, "/assets/app.js").await;
        assert_eq!(
            response.status(),
            StatusCode::METHOD_NOT_ALLOWED,
            "{method}"
        );
        assert_eq!(response.headers()["allow"], "GET, HEAD");
    }
    fixture.stop().await;
}

#[tokio::test]
async fn ticket_t_11_asset_content_types_and_guards() {
    let fixture = Fixture::start().await;
    for (name, mime) in ASSETS {
        let response = fixture.response("GET", &format!("/assets/{name}")).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()["content-type"], mime, "{name}");
        assert_eq!(response.headers()["x-content-type-options"], "nosniff");
        assert_eq!(
            response.into_body().collect().await.unwrap().to_bytes(),
            "asset"
        );
    }
    let manifest = fixture.response("GET", "/manifest.json").await;
    assert_eq!(
        manifest.headers()["content-type"],
        "application/manifest+json"
    );
    drop(manifest);
    for path in ["/assets/missing.js", "/assets/", "/not-a-spa-page"] {
        assert_eq!(
            fixture.response("GET", path).await.status(),
            StatusCode::NOT_FOUND
        );
    }
    assert_eq!(
        fixture
            .response("GET", "/assets/%2e%2e/index.html")
            .await
            .status(),
        StatusCode::BAD_REQUEST
    );
    let api = fixture.response("GET", "/api/v1/filaments/custom").await;
    assert_eq!(api.status(), StatusCode::OK);
    assert_eq!(
        api.into_body().collect().await.unwrap().to_bytes(),
        "api-route"
    );
    let mut unauthenticated = fixture.request("GET", "/assets/app.js");
    unauthenticated.headers_mut().remove("cookie");
    assert_eq!(
        handle(State(fixture.gateway.state.clone()), unauthenticated)
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );
    fixture.stop().await;
}
