//! Printer-host reads in the Rust-only runtime (GRE-360, GRE-1044). The
//! `pp-api` routes resolve a printer through storage's fleet and integration
//! settings and read Moonraker and PrusaLink hosts through the gateway's drivers. Every read is
//! user-initiated and read-only: no upload, start or Checkoff change. The
//! print-file download and camera view stream the printer's reply through. The only
//! resend is PrusaLink's single Digest resend after a 401 (see
//! `pp_gateway::printer_host`). Home Assistant (GRE-435) is a status-only
//! host read on demand through [`home_assistant`].
pub(crate) mod home_assistant;
pub(crate) mod probe;

use home_assistant::CheckedHaTransport;
use pp_api::printer_host::{
    Answer, Capabilities, HostAnswer, HostFile, HostStream, PrinterHostPort, TlsPin, TlsPinReset,
};
use pp_gateway::printer_host::{BambuPin, HostReads, HostTarget, Opened, OpenedFile};
use pp_services::home_assistant::{self as ha, HomeAssistantConfig};
use pp_storage::{
    SettingsClient,
    checkoff_progress::print_file,
    features,
    printer_hosts::{self, PrinterLink, StoredIntegration},
    tls_pins::{self, Pin},
};
use serde_json::{Value, json};
use std::{sync::atomic::AtomicBool, time::Duration};

mod pin_lock;
use pin_lock::{PIN_LOCKS, under_lock};
#[cfg(test)]
#[path = "printer_host/tests/home_assistant.rs"]
mod home_assistant_tests;
#[cfg(test)]
#[path = "printer_host/tests/stalled_pin.rs"]
mod stalled_pin_tests;

const READER_WAIT: Duration = Duration::from_millis(500);
/// Types Node has an adapter for that this runtime cannot read yet.
const UNPORTED: [&str; 3] = ["spoolman", "slicer_sidecar", "ai_assistant"];

pub(crate) struct StoredPrinterHosts {
    settings: SettingsClient,
    reads: HostReads,
    ha: CheckedHaTransport,
}

impl StoredPrinterHosts {
    pub(crate) fn new(settings: SettingsClient, reads: HostReads, ha: CheckedHaTransport) -> Self {
        Self {
            settings,
            reads,
            ha,
        }
    }
}

pub(crate) enum Host {
    Read(HostTarget),
    /// Bambu: a status-only target. It is never `Read`, so file, camera and
    /// upload paths refuse it (GRE-362).
    Status,
    /// Home Assistant: status only, read on demand (GRE-435). Never `Read`.
    HomeAssistant,
    Unported,
}

pub(crate) fn host(integration: StoredIntegration) -> Option<Host> {
    match integration.kind.as_str() {
        "moonraker" => Some(Host::Read(HostTarget::Moonraker {
            base_url: integration.base_url,
            api_key: integration.api_key,
        })),
        "prusalink" => Some(Host::Read(HostTarget::PrusaLink {
            base_url: integration.base_url,
            username: integration.username,
            password: integration.password,
            storage: integration.storage,
        })),
        "bambu" => Some(Host::Status),
        "home_assistant" => Some(Host::HomeAssistant),
        kind if UNPORTED.contains(&kind) => Some(Host::Unported),
        _ => None,
    }
}

/// The printer's linked host, or the answer that ends the request.
async fn linked<T>(settings: &SettingsClient, printer: String) -> Result<Host, HostAnswer<T>> {
    linked_watched(settings, printer, false)
        .await
        .map(|(host, _)| host)
}

/// Whether the watchers take this PrusaLink or Bambu row: storage took it
/// (within the cap, not on an id another row has) and it has an address. A
/// Bambu row also needs the tenant's Bambu feature on.
fn status_watched(
    integration: &StoredIntegration,
    hosts: Option<printer_hosts::WatchedHosts>,
) -> bool {
    hosts.is_some_and(|hosts| {
        hosts
            .prusalink
            .iter()
            .any(|row| row.id == integration.id && !row.base_url.trim().is_empty())
            || hosts.bambu_feature == Some(true)
                && hosts
                    .bambu
                    .iter()
                    .any(|row| row.id == integration.id && row.address().is_some())
    })
}

/// The printer's linked host and, when `status` asks, whether the status
/// watchers take it. Storage skips a PrusaLink row past the host cap or with
/// an id a Moonraker row has (`printer_hosts::watched`), so its status is not
/// served here. Only capabilities ask, so file and camera reads read the
/// settings once.
async fn linked_watched<T>(
    settings: &SettingsClient,
    printer: String,
    status: bool,
) -> Result<(Host, bool), HostAnswer<T>> {
    let client = settings.clone();
    let link = tokio::task::spawn_blocking(move || {
        let link = printer_hosts::printer_link(&client, READER_WAIT, &printer)?;
        let watched = match &link {
            PrinterLink::Linked(integration)
                if status && matches!(integration.kind.as_str(), "prusalink" | "bambu") =>
            {
                status_watched(integration, printer_hosts::read(&client, READER_WAIT)?)
            }
            _ => true,
        };
        anyhow::Ok((link, watched))
    })
    .await;
    match link {
        Ok(Ok((PrinterLink::Linked(integration), watched))) => host(integration)
            .map(|host| (host, watched))
            .ok_or(HostAnswer::Unavailable),
        Ok(Ok((PrinterLink::PrinterNotFound, _))) => Err(HostAnswer::NotFound),
        Ok(Ok((PrinterLink::NotLinked, _))) => Err(HostAnswer::NotLinked),
        Ok(Ok((PrinterLink::NotAvailable, _))) => Err(HostAnswer::Unavailable),
        Ok(Err(_)) | Err(_) => Err(HostAnswer::Busy),
    }
}

/// The readable host linked to `printer`, or the answer that ends the request.
async fn readable<T>(
    settings: &SettingsClient,
    printer: String,
) -> Result<HostTarget, HostAnswer<T>> {
    match linked(settings, printer).await? {
        Host::Read(target) => Ok(target),
        Host::Status | Host::HomeAssistant | Host::Unported => Err(HostAnswer::Unsupported),
    }
}

fn answer<T>(result: anyhow::Result<T>) -> HostAnswer<T> {
    result.map_or_else(
        |error| HostAnswer::Failed(error.to_string()),
        HostAnswer::Ok,
    )
}

fn stream(opened: Opened) -> HostStream {
    HostStream {
        status: opened.status,
        content_type: opened.content_type,
        content_length: opened.content_length,
        body: opened.body,
    }
}

fn file(opened: OpenedFile) -> HostFile {
    HostFile {
        stream: stream(opened.opened),
        name: opened.name,
        identity: opened.identity,
    }
}

impl StoredPrinterHosts {
    /// A print-file browse of `path`, or the camera list when `path` is `None`.
    fn read(&self, printer: String, path: Option<String>) -> Answer<Value> {
        let (settings, reads) = (self.settings.clone(), self.reads.clone());
        Box::pin(async move {
            let target = match readable(&settings, printer).await {
                Ok(target) => target,
                Err(answer) => return answer,
            };
            answer(match path {
                Some(path) => reads.browse(&target, &path).await,
                None => reads.cameras(&target).await,
            })
        })
    }

    /// A streamed read off the printer's readable host.
    fn open<T, F>(
        &self,
        printer: String,
        read: impl FnOnce(HostReads, HostTarget) -> F + Send + 'static,
    ) -> Answer<Option<T>>
    where
        F: std::future::Future<Output = anyhow::Result<Option<T>>> + Send,
        T: Send + 'static,
    {
        let (settings, reads) = (self.settings.clone(), self.reads.clone());
        Box::pin(async move {
            match readable(&settings, printer).await {
                Ok(target) => answer(read(reads, target).await),
                Err(answer) => answer,
            }
        })
    }
}

impl PrinterHostPort for StoredPrinterHosts {
    fn capabilities(&self, printer: String) -> Answer<Capabilities> {
        let settings = self.settings.clone();
        Box::pin(async move {
            match linked_watched(&settings, printer, true).await {
                // Moonraker and PrusaLink both have status watchers.
                Ok((Host::Read(_), watched)) => HostAnswer::Ok(Capabilities {
                    files: true,
                    cameras: true,
                    status: watched,
                }),
                // Bambu has a status watcher (GRE-1176) and nothing to browse.
                Ok((Host::Status, watched)) => HostAnswer::Ok(Capabilities {
                    files: false,
                    cameras: false,
                    status: watched,
                }),
                // Home Assistant answers status on demand and has no files.
                Ok((Host::HomeAssistant, _)) => HostAnswer::Ok(Capabilities {
                    files: false,
                    cameras: false,
                    status: true,
                }),
                Ok((Host::Unported, _)) => HostAnswer::Unsupported,
                Err(answer) => answer,
            }
        })
    }

    fn files(&self, printer: String, path: String) -> Answer<Value> {
        self.read(printer, Some(path))
    }

    fn cameras(&self, printer: String) -> Answer<Value> {
        self.read(printer, None)
    }

    fn file(&self, printer: String, path: String) -> Answer<Option<HostFile>> {
        self.open(printer, |reads, target| async move {
            Ok(reads.open_file(&target, &path).await?.map(file))
        })
    }

    fn camera_view(&self, printer: String, camera: String) -> Answer<Option<HostStream>> {
        self.open(printer, |reads, target| async move {
            Ok(reads.open_camera(&target, &camera).await?.map(stream))
        })
    }

    fn snapshot_source(&self, printer: String) -> Answer<Option<String>> {
        let settings = self.settings.clone();
        Box::pin(async move {
            let read = tokio::task::spawn_blocking(move || {
                print_file::file_source(&settings, READER_WAIT, &printer)
            })
            .await;
            match read {
                Ok(Ok(source)) => HostAnswer::Ok(source),
                Ok(Err(_)) | Err(_) => HostAnswer::Busy,
            }
        })
    }

    fn build_exists(&self, profile_id: i64) -> Answer<bool> {
        let settings = self.settings.clone();
        Box::pin(async move {
            let read = tokio::task::spawn_blocking(move || {
                print_file::build_exists(&settings, READER_WAIT, profile_id)
            })
            .await;
            match read {
                Ok(Ok(exists)) => HostAnswer::Ok(exists),
                Ok(Err(_)) | Err(_) => HostAnswer::Busy,
            }
        })
    }

    fn test(&self, integration: String) -> Answer<Value> {
        let (settings, reads, transport) =
            (self.settings.clone(), self.reads.clone(), self.ha.clone());
        Box::pin(async move {
            let client = settings.clone();
            let stored = tokio::task::spawn_blocking(move || {
                printer_hosts::integration(&client, READER_WAIT, &integration)
            })
            .await;
            let stored = match stored {
                Ok(Ok(Some(stored))) => stored,
                Ok(Ok(None)) => return HostAnswer::NotFound,
                Ok(Err(_)) | Err(_) => return HostAnswer::Busy,
            };
            let kind = stored.kind.clone();
            let id = stored.id.clone();
            match host(stored) {
                Some(Host::Read(target)) => HostAnswer::Ok(reads.test(&target).await),
                Some(Host::Status) => bambu_test(&settings, &reads, id).await,
                Some(Host::HomeAssistant) => {
                    ha_answer(settings, id, |row| async move {
                        let config = HomeAssistantConfig::from_value(&row.config);
                        json!(ha::test_connection(&transport, &config).await)
                    })
                    .await
                }
                Some(Host::Unported) => HostAnswer::Unsupported,
                None => HostAnswer::Ok(json!({
                    "ok": false,
                    "message": format!("Unknown integration type: {kind}"),
                })),
            }
        })
    }

    fn devices(&self, integration: String) -> Answer<Value> {
        let (settings, transport) = (self.settings.clone(), self.ha.clone());
        Box::pin(ha_answer(settings, integration, |row| async move {
            let config = HomeAssistantConfig::from_value(&row.config);
            json!({ "devices": ha::list_devices(&transport, &config).await })
        }))
    }

    fn tls_pin(&self, integration: String) -> Answer<TlsPin> {
        let settings = self.settings.clone();
        Box::pin(async move {
            let read = tokio::task::spawn_blocking(move || {
                let Some(_) = printer_hosts::integration(&settings, READER_WAIT, &integration)?
                else {
                    return anyhow::Ok(None);
                };
                Ok(Some(tls_pins::read(&settings, READER_WAIT, &integration)?))
            })
            .await;
            match read {
                Ok(Ok(Some(pin))) => HostAnswer::Ok(match pin {
                    Some(pin) => TlsPin {
                        pinned: true,
                        sha256_prefix: Some(hex::encode(&pin.sha256[..6])),
                        pinned_at: Some(pin.pinned_at),
                    },
                    None => TlsPin {
                        pinned: false,
                        sha256_prefix: None,
                        pinned_at: None,
                    },
                }),
                Ok(Ok(None)) => HostAnswer::NotFound,
                Ok(Err(_)) | Err(_) => HostAnswer::Busy,
            }
        })
    }

    fn reset_tls_pin(&self, integration: String) -> Answer<TlsPinReset> {
        let settings = self.settings.clone();
        Box::pin(async move {
            // Waits out a Test connection in flight, so a first-use pin it
            // is about to store cannot outlive this reset.
            let Some(guard) = PIN_LOCKS.lock(&integration).await else {
                return HostAnswer::Busy;
            };
            let reset = under_lock(
                guard,
                move || {
                    let Some(_) = printer_hosts::integration(&settings, READER_WAIT, &integration)?
                    else {
                        return Ok(None);
                    };
                    let reply = settings.reset_tls_pin(
                        &integration,
                        &AtomicBool::new(false),
                        WRITE_WAIT,
                    )?;
                    Ok(Some(reply))
                },
                Ok,
            )
            .await;
            match reset {
                Some(Ok(Some(reset))) => HostAnswer::Ok(TlsPinReset { reset }),
                Some(Ok(None)) => HostAnswer::NotFound,
                Some(Err(_)) | None => HostAnswer::Busy,
            }
        })
    }
}

/// Runs `read` on Home Assistant integration `id` with its token hydrated.
async fn ha_answer<F: std::future::Future<Output = Value>>(
    settings: SettingsClient,
    id: String,
    read: impl FnOnce(printer_hosts::HomeAssistantIntegration) -> F,
) -> HostAnswer<Value> {
    match home_assistant::stored(&settings, READER_WAIT, id).await {
        home_assistant::Stored::Found(row) => HostAnswer::Ok(read(row).await),
        home_assistant::Stored::Missing => HostAnswer::NotFound,
        home_assistant::Stored::OtherType => HostAnswer::Unsupported,
        home_assistant::Stored::Busy => HostAnswer::Busy,
    }
}

/// How long a pin write or reset may wait for a place in the writer's queue.
const WRITE_WAIT: Duration = Duration::from_secs(5);

/// The user's Bambu Test connection (GRE-1245). Node's tenant-wide Bambu
/// admission first. With no pin stored, the test trusts the certificate the
/// printer presents and, once it has read the printer's status, stores that
/// certificate's pin; only this route ever writes one. A pin taken at another
/// address, or a different certificate, fails without trusting anything.
/// Holds the integration's pin lock throughout, and through the pin write
/// until the writer answers (see [`pin_lock`]).
async fn bambu_test(settings: &SettingsClient, reads: &HostReads, id: String) -> HostAnswer<Value> {
    let Some(guard) = PIN_LOCKS.lock(&id).await else {
        return HostAnswer::Busy;
    };
    let client = settings.clone();
    let lookup = id.clone();
    let stored = tokio::task::spawn_blocking(move || {
        let enabled = features::bambu_enabled(&client, READER_WAIT)?;
        let config = printer_hosts::integration_config(&client, READER_WAIT, &lookup)?;
        let pin = tls_pins::read(&client, READER_WAIT, &lookup)?;
        anyhow::Ok((enabled, config, pin))
    })
    .await;
    let (config, pin) = match stored {
        Ok(Ok((Some(true), Some(config), pin))) => (config, pin),
        Ok(Ok((Some(false), ..))) => return HostAnswer::FeatureDisabled("bambu"),
        Ok(Ok((None, ..))) => return HostAnswer::FeatureInvalid,
        Ok(Ok((_, None, _))) => return HostAnswer::NotFound,
        Ok(Err(_)) | Err(_) => return HostAnswer::Busy,
    };
    let pin = pin.map(|pin| BambuPin {
        host: pin.host,
        port: pin.port,
        sha256: pin.sha256,
    });
    let test = reads.bambu_test(&config, pin.as_ref()).await;
    let Some(taken) = test.pin else {
        return HostAnswer::Ok(test.result);
    };
    let (client, reader) = (settings.clone(), settings.clone());
    let lookup = id.clone();
    let sha256 = taken.sha256;
    let stored = under_lock(
        guard,
        move || {
            let pin = Pin {
                host: taken.host,
                port: taken.port,
                sha256: taken.sha256,
                pinned_at: String::new(),
            };
            Ok(Some(client.pin_tls(
                &id,
                pin,
                &AtomicBool::new(false),
                WRITE_WAIT,
            )?))
        },
        move |_| tls_pins::read(&reader, READER_WAIT, &lookup),
    )
    .await;
    match stored {
        // Another Test connection may have pinned first; only its pin counts.
        Some(Ok(Some(stored))) if stored.sha256 == sha256 => HostAnswer::Ok(test.result),
        Some(Ok(_)) => HostAnswer::Ok(json!({
            "ok": false,
            "message": pp_gateway::printer_host::BAMBU_CERTIFICATE_CHANGED,
        })),
        Some(Err(_)) | None => HostAnswer::Busy,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stored(kind: &str) -> StoredIntegration {
        StoredIntegration {
            id: "i".into(),
            kind: kind.into(),
            base_url: "http://p.test".into(),
            api_key: None,
            username: String::new(),
            password: None,
            storage: None,
            enabled: true,
        }
    }

    /// Every type Node's adapter registry (`integrations/registry.ts`) knows
    /// is read here (Moonraker, PrusaLink), status-only (Bambu, Home
    /// Assistant) or unported; anything else is unknown.
    #[test]
    fn ticket_t_21_host_types_follow_nodes_registry() {
        assert!(matches!(
            host(stored("moonraker")),
            Some(Host::Read(HostTarget::Moonraker { .. }))
        ));
        assert!(matches!(
            host(stored("prusalink")),
            Some(Host::Read(HostTarget::PrusaLink { .. }))
        ));
        assert!(matches!(host(stored("bambu")), Some(Host::Status)));
        assert!(matches!(
            host(stored("home_assistant")),
            Some(Host::HomeAssistant)
        ));
        for kind in ["spoolman", "slicer_sidecar", "ai_assistant"] {
            assert!(matches!(host(stored(kind)), Some(Host::Unported)), "{kind}");
        }
        for kind in ["", "slicer-sidecar", "Moonraker", "mystery"] {
            assert!(host(stored(kind)).is_none(), "{kind}");
        }
    }

    /// Capabilities report status only for PrusaLink rows the watchers take:
    /// not past the host cap, and not on an id a Moonraker row already has.
    #[test]
    fn ticket_t_22_prusalink_status_capability_follows_the_watched_rows() {
        let hosts = |moonraker: usize, prusalink: &str| {
            let mut rows: Vec<Value> = (0..moonraker)
                .map(|i| json!({"id": format!("m{i}"), "type": "moonraker", "config": {"base_url": "http://m.test"}}))
                .collect();
            rows.push(
                json!({"id": prusalink, "type": "prusalink", "config": {"base_url": "http://p.test"}}),
            );
            printer_hosts::watched(Some(&Value::Array(rows).to_string()))
        };
        let prusalink = stored("prusalink");
        assert!(status_watched(&prusalink, hosts(127, "i")));
        assert!(!status_watched(&prusalink, hosts(128, "i")), "past the cap");
        assert!(!status_watched(&prusalink, None), "unusable setting");
        let shared = StoredIntegration {
            id: "m0".into(),
            ..stored("prusalink")
        };
        assert!(status_watched(&shared, hosts(0, "m0")));
        assert!(
            !status_watched(&shared, hosts(1, "m0")),
            "id a Moonraker row has"
        );
        let blank = json!([{"id": "i", "type": "prusalink", "config": {"base_url": " "}}]);
        let blank = printer_hosts::watched(Some(&blank.to_string()));
        assert!(!status_watched(&prusalink, blank), "no address");

        // A Bambu row reports status only while the tenant's Bambu feature
        // is on, since the watchers do not connect otherwise.
        let bambu = json!([{"id": "i", "type": "bambu", "config": {"host": "192.168.1.20"}}]);
        let with = |feature| {
            printer_hosts::watched(Some(&bambu.to_string())).map(|mut hosts| {
                hosts.bambu_feature = feature;
                hosts
            })
        };
        let x1c = stored("bambu");
        assert!(status_watched(&x1c, with(Some(true))));
        assert!(!status_watched(&x1c, with(Some(false))), "feature off");
        assert!(!status_watched(&x1c, with(None)), "invalid toggles");
    }
}
