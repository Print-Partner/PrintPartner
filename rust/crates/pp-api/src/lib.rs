pub mod auth;

/// Validated external HTTP authority supplied by the headless composition layer.
/// This extension never substitutes for a session or API key.
#[derive(Clone, Debug)]
pub struct NetworkAdmission {
    pub origin: String,
    pub host: String,
}

impl NetworkAdmission {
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

pub mod diagnostics;
pub mod problem;
pub mod serving;

pub mod accepted;
pub mod admin;
pub mod backup;
pub mod builds;
pub mod catalog;
pub mod checkoff;
pub mod client_contract;
pub mod drafts;
pub mod events;
pub mod exports;
pub mod farm;
pub mod filaments;
pub mod file_assignments;
pub mod first_run;
pub mod fixtures;
pub mod history;
pub mod integrations;
pub mod jobs;
pub mod kit_catalog;
mod loopback;
pub mod mcp;
pub mod modules;
mod multipart_form;
pub mod notifications;
pub mod path_hints;
pub mod planning;
pub mod plates;
pub mod printer_cancel;
pub mod printer_host;
pub mod printer_status;
pub mod printer_stream;
pub mod printers;
pub mod profile_sync;
pub mod restore;
pub mod send_queue;
pub mod settings;
pub mod settings_support;
pub mod source_files;
pub mod sources_github;
pub mod spoolman_deductions;
pub mod spools;
mod update_check;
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
