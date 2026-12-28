use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::json;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum Error {
    #[error("This library needs a newer Print Partner. Update before opening it.")]
    Schema,
    #[error("{0}")]
    Invalid(String),
    #[error("{0}")]
    Conflict(String),
    #[error("{0}")]
    Missing(String),
    #[error("Sign in to continue.")]
    Unauthorized,
    #[error("This device does not have access to this action.")]
    Forbidden,
    #[error("Unable to update the local database. Check the data directory and free space.")]
    Database(#[from] rusqlite::Error),
    #[error("The local file could not be read or written.")]
    File(#[from] std::io::Error),
    #[error("The document is incomplete or does not match this format.")]
    Format(#[from] serde_json::Error),
    #[error("The archive is damaged or unsupported.")]
    Archive(#[from] zip::result::ZipError),
    #[error("The provider did not complete the request. Check the service and connection.")]
    Provider(#[from] reqwest::Error),
    #[error("This operation did not finish. Reopen the workshop before trying again.")]
    Interrupted,
}
pub type Result<T> = std::result::Result<T, Error>;
pub fn require(ok: bool, message: impl Into<String>) -> Result<()> {
    if !ok {
        return Err(Error::Invalid(message.into()));
    }
    Ok(())
}
pub fn ensure(ok: bool, message: impl Into<String>) -> Result<()> {
    if !ok {
        return Err(Error::Conflict(message.into()));
    }
    Ok(())
}
impl IntoResponse for Error {
    fn into_response(self) -> Response {
        let status = match self {
            Self::Invalid(_) | Self::Format(_) | Self::Archive(_) => StatusCode::BAD_REQUEST,
            Self::Conflict(_) => StatusCode::CONFLICT,
            Self::Missing(_) => StatusCode::NOT_FOUND,
            Self::Unauthorized => StatusCode::UNAUTHORIZED,
            Self::Forbidden => StatusCode::FORBIDDEN,
            Self::Provider(_) => StatusCode::BAD_GATEWAY,
            _ => StatusCode::INTERNAL_SERVER_ERROR,
        };
        (status, Json(json!({"error":self.to_string()}))).into_response()
    }
}
