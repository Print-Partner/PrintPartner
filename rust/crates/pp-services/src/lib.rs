//! Move deferred until after #171.

#[cfg(feature = "desktop_rebuild")]
pub mod build_analysis;
pub mod build_url;
pub mod catalog;
#[cfg(feature = "desktop_rebuild")]
pub mod checkoff_3mf;
pub mod directories;
pub mod discovery;
pub mod exports;
pub mod guide;
#[cfg(feature = "desktop_rebuild")]
pub mod handoff;
pub mod home_assistant;
#[cfg(feature = "desktop_rebuild")]
pub mod kit;
pub mod mcp_domain;
pub mod native_slicers;
#[cfg(feature = "desktop_rebuild")]
pub mod notifications;
pub mod profile_sync;
pub mod reference_sharing;
pub mod sync;
pub mod watcher;
