//! Filament dispatch with an uninhabited request when rebuild support is absent.
#[cfg(feature = "desktop_rebuild")]
mod runtime;
#[cfg(feature = "desktop_rebuild")]
pub(super) use runtime::cleanup_temporary_files;
#[cfg(feature = "desktop_rebuild")]
pub use runtime::{FilamentClient, NamedColor, Outcome, Request};
#[cfg(not(feature = "desktop_rebuild"))]
pub(super) fn cleanup_temporary_files(_: &std::path::Path) {}

/// Node-compatible custom filament JSON format.
#[cfg(feature = "desktop_rebuild")]
pub const FORMAT_VERSION: u32 = 1;

#[cfg(feature = "desktop_rebuild")]
pub(super) type Message = (runtime::Command, runtime::Reply);
#[cfg(not(feature = "desktop_rebuild"))]
pub(super) type Message = std::convert::Infallible;

impl From<Message> for crate::Envelope {
    fn from(message: Message) -> Self {
        Self::Filaments(message)
    }
}

#[cfg(feature = "desktop_rebuild")]
pub(super) fn dispatch(
    connection: &mut rusqlite::Connection,
    secret_store: &crate::secret_store::SecretStore,
    message: Message,
    deadline: crate::writer_admission::Deadline,
) {
    let (command, reply) = message;
    reply.send(runtime::execute(
        connection,
        secret_store,
        command,
        deadline,
    ));
}

#[cfg(not(feature = "desktop_rebuild"))]
pub(super) fn dispatch(
    _: &mut rusqlite::Connection,
    _: &crate::secret_store::SecretStore,
    message: Message,
    _: crate::writer_admission::Deadline,
) {
    match message {}
}
