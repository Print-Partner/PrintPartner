pub mod contract;
mod http;
pub(crate) mod wire;

#[cfg(feature = "desktop_rebuild")]
pub use http::upload::{
    SourceUploads, UploadFailure, UploadKind, UploadPart, UploadParts, admit_upload_routes,
};
pub use http::{
    CatalogHttpConfig, CoverFetcher, CoverFuture, admit_catalog_routes,
    admit_catalog_routes_with_covers,
};
#[cfg(test)]
pub(crate) use http::{catalog_error, naming_error};
