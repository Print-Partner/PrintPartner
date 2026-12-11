//! The printer side of `POST /api/v2/printers/{id}/cancel` (GRE-1128): the
//! printer's link from the fleet settings, and one cancel through the
//! gateway's Moonraker or PrusaLink driver. Bambu and Home Assistant hosts are
//! status-only and refuse before anything is stored or sent.
use crate::printer_host::{Host, host};
use pp_api::printer_cancel::{CancelAnswer, CancelRefusal, HostCancel, PrinterCancels};
use pp_gateway::printer_host::{CancelOutcome, CancelRefusal as DriverRefusal, HostSends};
use pp_storage::{
    SettingsClient,
    printer_hosts::{self, PrinterLink},
};
use std::{sync::Arc, time::Duration};

const UNAVAILABLE: &str = "Printer settings unavailable";
const READER_WAIT: Duration = Duration::from_millis(500);
const STATUS_ONLY: &str = "This printer is status-only in Print Partner. Cancel it on the printer.";

#[derive(Clone)]
pub(crate) struct StoredCancels {
    pub(crate) settings: SettingsClient,
    pub(crate) sends: Arc<HostSends>,
}

impl StoredCancels {
    fn target(
        &self,
        printer_id: &str,
    ) -> Result<pp_gateway::printer_host::HostTarget, CancelRefusal> {
        let link = printer_hosts::printer_link(&self.settings, READER_WAIT, printer_id)
            .map_err(|_| CancelRefusal::Offline(UNAVAILABLE.into()))?;
        let integration = match link {
            PrinterLink::Linked(integration) => integration,
            PrinterLink::PrinterNotFound => return Err(CancelRefusal::PrinterNotFound),
            PrinterLink::NotLinked | PrinterLink::NotAvailable => {
                return Err(CancelRefusal::NotLinked);
            }
        };
        match host(integration) {
            Some(Host::Read(target)) => Ok(target),
            _ => Err(CancelRefusal::Unsupported(STATUS_ONLY.into())),
        }
    }
}

impl PrinterCancels for StoredCancels {
    fn check(&self, printer_id: &str) -> Result<(), CancelRefusal> {
        self.target(printer_id).map(drop)
    }

    fn cancel(&self, printer_id: String, expected_filename: String) -> CancelAnswer {
        let stored = self.clone();
        Box::pin(async move {
            let sends = Arc::clone(&stored.sends);
            match tokio::task::spawn_blocking(move || stored.target(&printer_id)).await {
                Ok(Ok(target)) => answer(sends.cancel(&target, &expected_filename).await),
                Ok(Err(refused)) => HostCancel::Refused(refused),
                Err(_) => HostCancel::Refused(CancelRefusal::Offline(UNAVAILABLE.into())),
            }
        })
    }
}

/// The driver's outcome in the route's terms.
fn answer(outcome: CancelOutcome) -> HostCancel {
    match outcome {
        CancelOutcome::Cancelled {
            filename,
            printed_seconds,
        } => HostCancel::Cancelled {
            filename,
            printed_seconds,
        },
        CancelOutcome::Unknown {
            filename,
            printed_seconds,
            message,
        } => HostCancel::Unknown {
            filename,
            printed_seconds,
            detail: message,
        },
        CancelOutcome::Refused(refused) => HostCancel::Refused(match refused {
            DriverRefusal::ChangedJob { actual, .. } => CancelRefusal::ChangedJob { actual },
            DriverRefusal::NotPrinting { state } => {
                CancelRefusal::NotPrinting(format!("{state:?}").to_lowercase())
            }
            DriverRefusal::Offline(message) => CancelRefusal::Offline(message),
            DriverRefusal::Unsupported(message) => CancelRefusal::Unsupported(message),
            DriverRefusal::Rejected(message) => CancelRefusal::Rejected(message),
        }),
    }
}

#[cfg(test)]
mod tests;
