//! Startup for a Rust-only gateway, with an optional explicit network listener.
use super::{
    Gateway, GatewayState, MoonrakerHosts, MoonrakerStatus, RustOnlyMode, RustStatus, ServedUi,
    SignOut,
};
use anyhow::Result;
use std::{borrow::Cow, sync::Arc};
use tokio::net::TcpListener;

impl Gateway {
    /// Dispatch through the gateway's HTTP admission; transports supply `ConnectInfo`.
    /// Test-only: this crate's unit tests, and the `test-support` feature, which
    /// only `[dev-dependencies]` entries enable, so release binaries never have it.
    #[cfg(any(test, feature = "test-support"))]
    pub async fn respond(
        &self,
        request: axum::http::Request<axum::body::Body>,
    ) -> axum::http::Response<axum::body::Body> {
        super::handle(axum::extract::State(self.state.clone()), request).await
    }

    /// Start a runtime with no Node child: `product` answers admitted
    /// requests, nothing is forwarded, and `/__runtime` reports `status`.
    /// Moonraker watchers poll the hosts `hosts` reads; `product` receives
    /// the status lookup so an authenticated route can answer from them.
    /// `ui` is the legacy build's root, or the replacement bytes release
    /// verification retained.
    pub fn start_rust_only(
        listener: TcpListener,
        ui: ServedUi,
        product: impl FnOnce(MoonrakerStatus) -> axum::Router + 'static,
        status: tokio::sync::watch::Receiver<RustStatus>,
        hosts: Arc<dyn MoonrakerHosts>,
        sign_out: SignOut,
    ) -> Result<Self> {
        Self::start_rust_only_with_network(
            listener,
            RustOnlyMode {
                network: false,
                sign_out,
            },
            ui,
            product,
            status,
            hosts,
        )
    }

    /// Explicit headless listener. Desktop callers use `start_rust_only`.
    pub fn start_rust_only_with_network(
        listener: TcpListener,
        mode: RustOnlyMode,
        ui: ServedUi,
        product: impl FnOnce(MoonrakerStatus) -> axum::Router + 'static,
        status: tokio::sync::watch::Receiver<RustStatus>,
        hosts: Arc<dyn MoonrakerHosts>,
    ) -> Result<Self> {
        Self::start_inner(listener, ui, Box::new(product), (status, hosts, mode))
    }
}

/// Desktop requests keep the configured authority. Explicit listener and
/// runtime LAN listener requests use the validated IP authority the client
/// reached. MCP clients send no Origin, so on the MCP paths an unsafe request
/// may omit it; the MCP key guard then admits it only with an API key.
pub(super) fn authority<'a, B>(
    state: &'a GatewayState,
    request: &axum::http::Request<B>,
) -> Result<(Cow<'a, str>, Cow<'a, str>)> {
    if let Some(https) = request.extensions().get::<super::LanHttps>() {
        let (origin, host) = if super::is_mcp(request.uri().path()) {
            pp_net::inbound::https_authority(request, https.allowed_dns_names())?
        } else {
            pp_net::inbound::https_origin(request, https.allowed_dns_names())?
        };
        Ok((Cow::Owned(origin), Cow::Owned(host)))
    } else if state.network || request.extensions().get::<super::LanRequest>().is_some() {
        let (origin, host) = if super::is_mcp(request.uri().path()) {
            pp_net::inbound::authority(request)?
        } else {
            pp_net::inbound::origin(request)?
        };
        Ok((Cow::Owned(origin), Cow::Owned(host)))
    } else {
        Ok((Cow::Borrowed(&state.origin), Cow::Borrowed(&state.host)))
    }
}
