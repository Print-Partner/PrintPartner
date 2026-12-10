//! Filament dispatch with an uninhabited request when rebuild support is absent.
mod runtime;
pub(super) use runtime::cleanup_temporary_files;
pub use runtime::{FilamentClient, NamedColor, Outcome, Request};

/// Node-compatible custom filament JSON format.
pub const FORMAT_VERSION: u32 = 1;

pub(super) type Message = (runtime::Command, runtime::Reply);

impl From<Message> for crate::Envelope {
    fn from(message: Message) -> Self {
        Self::Filaments(message)
    }
}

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
