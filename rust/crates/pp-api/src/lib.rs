pub mod auth;

/// Validated external HTTP authority supplied by the headless composition layer.
/// This extension never substitutes for a session or API key.
#[derive(Clone, Debug)]
pub struct NetworkAdmission {
    pub origin: String,
    pub host: String,
}

impl NetworkAdmission {
    pub(crate) fn origin_matches(presented: Option<&str>, expected: &str) -> bool {
        let Some(presented) = presented else {
            return false;
        };
        if presented == expected {
            return true;
        }
        match (
            presented.strip_prefix("https://"),
            expected.strip_prefix("https://"),
        ) {
            (Some(actual), Some(expected)) => matches!(
                (
                    canonical_https_authority(actual),
                    canonical_https_authority(expected),
                ),
                (Some(a), Some(b)) if a == b
            ),
            _ => false,
        }
    }

    pub(crate) fn authority<'a, B>(
        request: &'a axum::http::Request<B>,
        origin: &'a str,
        host: &'a str,
    ) -> (&'a str, &'a str) {
        match request.extensions().get::<Self>() {
            Some(admission) => (&admission.origin, &admission.host),
            None => (origin, host),
        }
    }

    /// Keep the socket identity for rate limits, including in explicit listener mode.
    pub(crate) fn peer<B>(
        request: &axum::http::Request<B>,
    ) -> Result<std::net::SocketAddr, (axum::http::StatusCode, &'static str)> {
        use axum::{extract::ConnectInfo, http::StatusCode};
        let ConnectInfo(peer) = request
            .extensions()
            .get::<ConnectInfo<std::net::SocketAddr>>()
            .ok_or((
                StatusCode::INTERNAL_SERVER_ERROR,
                "Transport identity unavailable",
            ))?;
        if !peer.ip().is_loopback() && request.extensions().get::<Self>().is_none() {
            return Err((StatusCode::FORBIDDEN, "Loopback transport required"));
        }
        Ok(*peer)
    }
}

fn canonical_https_authority(raw: &str) -> Option<(String, u16)> {
    if raw.is_empty() || raw.contains(['@', '/', '?', '#']) || raw.chars().any(char::is_whitespace)
    {
        return None;
    }
    let auth: axum::http::uri::Authority = raw.parse().ok()?;
    let raw_host = auth.host();
    let port = auth.port_u16().unwrap_or(443);
    if raw != raw_host
        && !auth
            .port_u16()
            .is_some_and(|p| raw == format!("{raw_host}:{p}"))
    {
        return None;
    }
    let bracket = raw_host.strip_prefix('[').and_then(|s| s.strip_suffix(']'));
    if let Ok(ip) = bracket.unwrap_or(raw_host).parse::<std::net::IpAddr>() {
        if bracket.is_some() != ip.is_ipv6() {
            return None;
        }
        let canon = match ip {
            std::net::IpAddr::V4(v4) => v4.to_string(),
            std::net::IpAddr::V6(v6) => format!("[{v6}]"),
        };
        return Some((canon, port));
    }
    Some((raw_host.to_ascii_lowercase(), port))
}

#[cfg(feature = "desktop_rebuild")]
pub mod diagnostics;
#[cfg(feature = "desktop_rebuild")]
pub mod problem;
pub mod serving;
/// With `desktop_rebuild` off, pp-api errors keep their legacy JSON bodies.
#[cfg(not(feature = "desktop_rebuild"))]
pub mod problem {
    /// A legacy body has no problem envelope, so it comes back unchanged.
    pub fn without_envelope(body: serde_json::Value) -> serde_json::Value {
        body
    }
}

#[cfg(feature = "desktop_rebuild")]
pub mod accepted;
#[cfg(feature = "desktop_rebuild")]
pub mod admin;
#[cfg(feature = "desktop_rebuild")]
pub mod backup;
#[cfg(feature = "desktop_rebuild")]
pub mod builds;
#[cfg(feature = "desktop_rebuild")]
pub mod catalog;
#[cfg(feature = "desktop_rebuild")]
pub mod checkoff;
#[cfg(feature = "desktop_rebuild")]
pub mod client_contract;
#[cfg(feature = "desktop_rebuild")]
pub mod drafts;
#[cfg(feature = "desktop_rebuild")]
pub mod events;
#[cfg(feature = "desktop_rebuild")]
pub mod exports;
#[cfg(feature = "desktop_rebuild")]
pub mod farm;
#[cfg(feature = "desktop_rebuild")]
pub mod filaments;
#[cfg(feature = "desktop_rebuild")]
pub mod file_assignments;
#[cfg(feature = "desktop_rebuild")]
pub mod first_run;
#[cfg(feature = "desktop_rebuild")]
pub mod fixtures;
#[cfg(feature = "desktop_rebuild")]
pub mod history;
#[cfg(feature = "desktop_rebuild")]
pub mod integrations;
#[cfg(feature = "desktop_rebuild")]
pub mod jobs;
#[cfg(feature = "desktop_rebuild")]
pub mod kit_catalog;
#[cfg(feature = "desktop_rebuild")]
mod loopback;
#[cfg(feature = "desktop_rebuild")]
pub mod mcp;
#[cfg(feature = "desktop_rebuild")]
pub mod modules;
#[cfg(feature = "desktop_rebuild")]
mod multipart_form;
#[cfg(feature = "desktop_rebuild")]
pub mod notifications;
#[cfg(feature = "desktop_rebuild")]
pub mod path_hints;
#[cfg(feature = "desktop_rebuild")]
pub mod planning;
#[cfg(feature = "desktop_rebuild")]
pub mod plates;
#[cfg(feature = "desktop_rebuild")]
pub mod printer_host;
#[cfg(feature = "desktop_rebuild")]
pub mod printer_status;
#[cfg(feature = "desktop_rebuild")]
pub mod printer_stream;
#[cfg(feature = "desktop_rebuild")]
pub mod printers;
#[cfg(feature = "desktop_rebuild")]
pub mod profile_sync;
#[cfg(feature = "desktop_rebuild")]
pub mod restore;
#[cfg(feature = "desktop_rebuild")]
pub mod send_queue;
#[cfg(feature = "desktop_rebuild")]
pub mod settings;
#[cfg(feature = "desktop_rebuild")]
pub mod settings_support;
#[cfg(feature = "desktop_rebuild")]
pub mod source_files;
#[cfg(feature = "desktop_rebuild")]
pub mod sources_github;
#[cfg(feature = "desktop_rebuild")]
pub mod spoolman_deductions;
#[cfg(feature = "desktop_rebuild")]
mod update_check;
#[cfg(feature = "desktop_rebuild")]
pub mod workflow;

#[cfg(test)]
#[path = "../../pp-storage/tests/common/cleanup.rs"]
mod cleanup;
/// Auto-removing test scratch, shared with pp-storage's tests.
#[cfg(test)]
#[path = "../../pp-storage/tests/common/scratch.rs"]
mod scratch;

#[cfg(test)]
#[test]
fn scratch_root_is_empty_after_lib_tests() {
    cleanup::assert_test_run_clean(&["--skip", "scratch_root_is_empty_after_lib_tests"]);
}
