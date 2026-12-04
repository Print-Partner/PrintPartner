mod logs;
pub use logs::{CoreLog, log_folder, recent_diagnostics, recent_logs};
pub mod redact;

use serde::Serialize;

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Status {
    Starting,
    Ready { generation: String, pid: u32 },
    Backoff { attempt: usize },
    Guarded,
    Stopping,
    Stopped,
    Failed,
}
