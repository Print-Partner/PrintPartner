//! Confirmation-gated `propose_import_source_files` MCP tool (`GRE-1968` slice 2b).
//!
//! Stages validated inline ZIP/file uploads in `pending_actions` (without writing
//! to disk during propose) and delegates confirmed execution to `pp-core`'s shared
//! [`SourceUploads`] owner (`SourceUploadService`).

use super::{
    ProductMcp,
    pending_actions::Decision,
    reads::as_int,
    source_mutations::fail,
    write_result::{Code, Refusal, writer_failure},
};
use crate::catalog::{SourceUploads, UploadFailure, UploadKind, UploadPart, UploadParts};
use crate::loopback::PresentedCredential;
use base64::{Engine, engine::general_purpose::STANDARD};
use pp_services::mcp_domain::{ProposedAction, ToolResult};
use pp_storage::{
    auth::Secret, catalog::Credentials, pending_actions::StagedBy, read_model::views::js_trim,
};
use serde_json::{Map, Value, json};
use std::{
    collections::HashSet,
    io::{self, Cursor},
    sync::atomic::AtomicBool,
};

pub(super) const TOOL: &str = "propose_import_source_files";
const MAX_MCP_INLINE_FILE_BYTES: usize = 64 * 1024 * 1024;
const UNAVAILABLE_DETAIL: &str = "Source revision publication is unavailable in this configuration";
const TOO_LARGE_DETAIL: &str = "upload exceeds the 64 MiB MCP limit";
const SOURCE_MISSING_DETAIL: &str = "source_id must reference an existing Source";

struct DecodedFile {
    path: String,
    encoded: String,
    bytes: Vec<u8>,
}

enum ParsedUpload {
    Archive { encoded: String, bytes: Vec<u8> },
    Files(Vec<DecodedFile>),
}

impl ParsedUpload {
    fn kind(&self) -> UploadKind {
        match self {
            Self::Archive { .. } => UploadKind::Zip,
            Self::Files(_) => UploadKind::Files,
        }
    }

    fn count(&self) -> usize {
        match self {
            Self::Archive { .. } => 1,
            Self::Files(files) => files.len(),
        }
    }

    fn total_bytes(&self) -> u64 {
        match self {
            Self::Archive { bytes, .. } => bytes.len() as u64,
            Self::Files(files) => files.iter().map(|file| file.bytes.len() as u64).sum(),
        }
    }

    fn into_params(self, source_id: i64) -> Map<String, Value> {
        let mut params = Map::new();
        params.insert("source_id".into(), json!(source_id));
        match self {
            Self::Archive { encoded, .. } => {
                params.insert("archive_base64".into(), json!(encoded));
            }
            Self::Files(files) => {
                let items: Vec<Value> = files
                    .into_iter()
                    .map(|file| {
                        json!({
                            "path": file.path,
                            "content_base64": file.encoded,
                        })
                    })
                    .collect();
                params.insert("files".into(), Value::Array(items));
            }
        }
        params
    }

    fn into_parts(self) -> UploadParts {
        let parts: Vec<io::Result<UploadPart>> = match self {
            Self::Archive { bytes, .. } => {
                vec![Ok(("upload.zip".into(), Box::new(Cursor::new(bytes))))]
            }
            Self::Files(files) => files
                .into_iter()
                .map(|file| {
                    Ok((
                        file.path,
                        Box::new(Cursor::new(file.bytes)) as Box<dyn io::Read + Send>,
                    ))
                })
                .collect(),
        };
        Box::new(parts.into_iter())
    }
}

fn catalog_credentials(presented: PresentedCredential) -> Credentials {
    match presented {
        PresentedCredential::Session(secret) => Credentials::Session(Secret::new(secret)),
        PresentedCredential::ApiKey { tenant, secret } => Credentials::Key {
            tenant_id: tenant,
            key: Secret::new(secret),
        },
    }
}

fn decode_base64_checked(raw: &str) -> Result<Vec<u8>, (Code, &'static str)> {
    if raw.is_empty()
        || !raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=' | b'\r' | b'\n'))
    {
        return Err((Code::InvalidInput, "content must be base64"));
    }
    let clean: Vec<u8> = raw
        .bytes()
        .filter(|b| !matches!(b, b'\r' | b'\n'))
        .collect();
    if clean.is_empty() || (clean.len() * 3) / 4 > MAX_MCP_INLINE_FILE_BYTES + 3 {
        return Err(if clean.is_empty() {
            (Code::InvalidInput, "content must be base64")
        } else {
            (Code::InvalidInput, TOO_LARGE_DETAIL)
        });
    }
    let decoded = STANDARD
        .decode(&clean)
        .map_err(|_| (Code::InvalidInput, "content must be base64"))?;
    if decoded.is_empty() {
        return Err((Code::InvalidInput, "content must be base64"));
    }
    if decoded.len() > MAX_MCP_INLINE_FILE_BYTES {
        return Err((Code::InvalidInput, TOO_LARGE_DETAIL));
    }
    Ok(decoded)
}

fn normalize_relative_path(raw: &str) -> Result<String, &'static str> {
    let normalized = js_trim(raw).replace('\\', "/");
    if normalized.is_empty()
        || normalized.starts_with('/')
        || normalized.chars().any(|ch| ch.is_control())
    {
        return Err("File path escapes Source root");
    }
    let segments: Vec<&str> = normalized.split('/').collect();
    if segments.iter().any(|seg| matches!(*seg, "" | "." | "..")) {
        return Err("File path escapes Source root");
    }
    if segments
        .first()
        .is_some_and(|first| first.as_bytes().get(1) == Some(&b':'))
    {
        return Err("File path escapes Source root");
    }
    Ok(segments.join("/"))
}

fn parse_upload_payload(args: &Value) -> Result<ParsedUpload, (Code, &'static str)> {
    let archive = match args.get("archive_base64") {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => js_trim(s).to_owned(),
        Some(_) => return Err((Code::InvalidInput, "archive_base64 must be a string")),
    };
    let raw_files = match args.get("files") {
        None | Some(Value::Null) => &[] as &[Value],
        Some(Value::Array(items)) => items.as_slice(),
        Some(_) => return Err((Code::InvalidInput, "files must be an array")),
    };
    if (archive.is_empty() && raw_files.is_empty())
        || (!archive.is_empty() && !raw_files.is_empty())
    {
        return Err((
            Code::InvalidInput,
            "provide exactly one of archive_base64 or files",
        ));
    }
    if !archive.is_empty() {
        let bytes = decode_base64_checked(&archive)?;
        return Ok(ParsedUpload::Archive {
            encoded: archive,
            bytes,
        });
    }
    let mut seen = HashSet::with_capacity(raw_files.len());
    let mut files = Vec::with_capacity(raw_files.len());
    let mut total_bytes: usize = 0;
    for entry in raw_files {
        let Some(row) = entry.as_object() else {
            return Err((
                Code::InvalidInput,
                "Each file requires path and content_base64",
            ));
        };
        let Some(raw_path) = row.get("path").and_then(Value::as_str) else {
            return Err((
                Code::InvalidInput,
                "Each file requires path and content_base64",
            ));
        };
        let Some(raw_content) = row.get("content_base64").and_then(Value::as_str) else {
            return Err((
                Code::InvalidInput,
                "Each file requires path and content_base64",
            ));
        };
        let encoded = js_trim(raw_content).to_owned();
        if js_trim(raw_path).is_empty() || encoded.is_empty() {
            return Err((
                Code::InvalidInput,
                "Each file requires path and content_base64",
            ));
        }
        let path = normalize_relative_path(raw_path).map_err(|msg| (Code::InvalidInput, msg))?;
        if !seen.insert(path.clone()) {
            return Err((Code::InvalidInput, "Duplicate file path in upload"));
        }
        let bytes = decode_base64_checked(&encoded)?;
        total_bytes = total_bytes
            .checked_add(bytes.len())
            .filter(|&sum| sum <= MAX_MCP_INLINE_FILE_BYTES)
            .ok_or((Code::InvalidInput, TOO_LARGE_DETAIL))?;
        files.push(DecodedFile {
            path,
            encoded,
            bytes,
        });
    }
    Ok(ParsedUpload::Files(files))
}

fn refusal_decision(refusal: Refusal) -> Decision {
    if refusal.code == Code::OutcomeUnknown {
        Decision::unknown(
            "The Source upload outcome is unknown. Check job status before proposing again.",
        )
    } else {
        Decision::confirmed(refusal.confirmation())
    }
}

fn upload_failure_decision(failure: UploadFailure) -> Decision {
    match failure {
        UploadFailure::NoFiles => Decision::confirmed(
            Refusal::new(Code::InvalidInput, "Upload contained no files").confirmation(),
        ),
        UploadFailure::InvalidFile(msg) => Decision::confirmed(json!({
            "ok": false,
            "code": Code::InvalidInput.as_str(),
            "detail": msg,
        })),
        UploadFailure::TooLarge => {
            Decision::confirmed(Refusal::new(Code::InvalidInput, TOO_LARGE_DETAIL).confirmation())
        }
        UploadFailure::InsufficientSpace => Decision::confirmed(
            Refusal::new(
                Code::Unavailable,
                "Not enough free disk space for Source upload",
            )
            .confirmation(),
        ),
        UploadFailure::Busy => Decision::confirmed(
            Refusal::new(
                Code::Unavailable,
                "Another Source import is already in progress",
            )
            .confirmation(),
        ),
        UploadFailure::Unavailable => {
            Decision::confirmed(Refusal::new(Code::Unavailable, UNAVAILABLE_DETAIL).confirmation())
        }
        UploadFailure::Storage(wf) => refusal_decision(writer_failure(&wf)),
        UploadFailure::Failed => {
            Decision::confirmed(Refusal::new(Code::Internal, "Source upload failed").confirmation())
        }
    }
}

impl ProductMcp {
    fn active_uploads(&self) -> Option<&std::sync::Arc<dyn SourceUploads>> {
        self.reads
            .source_uploads
            .as_ref()
            .filter(|uploads| !uploads.closing())
    }

    async fn existing_source(
        &self,
        presented: &PresentedCredential,
        source_id: i64,
    ) -> Result<pp_storage::catalog::SourceSummary, ToolResult> {
        let (_, sources) = self.read_sources(presented).await?;
        sources
            .into_iter()
            .find(|source| source.id == source_id)
            .ok_or_else(|| fail(Code::SourceNotFound, SOURCE_MISSING_DETAIL))
    }

    pub(super) async fn propose_import_source_files(
        &self,
        args: Value,
        presented: PresentedCredential,
        staged_by: StagedBy,
    ) -> ToolResult {
        if self.active_uploads().is_none() {
            return fail(Code::Unavailable, UNAVAILABLE_DETAIL);
        }
        let Some(source_id) = as_int(args.get("source_id")).filter(|id| *id > 0) else {
            return fail(Code::SourceNotFound, SOURCE_MISSING_DETAIL);
        };
        if let Err(err) = self.existing_source(&presented, source_id).await {
            return err;
        }
        let parsed = match parse_upload_payload(&args) {
            Ok(parsed) => parsed,
            Err((code, msg)) => return fail(code, msg),
        };
        let action = ProposedAction::new(
            TOOL,
            0,
            "import Source files".into(),
            "Publish the confirmed upload as a pinned Source revision.",
            parsed.into_params(source_id),
        );
        self.stage_action(action, None, presented, staged_by).await
    }

    pub(super) async fn confirm_import_source_files(
        &self,
        action: ProposedAction,
        presented: PresentedCredential,
    ) -> Decision {
        let Some(uploads) = self.active_uploads().cloned() else {
            return Decision::confirmed(
                Refusal::new(Code::Unavailable, UNAVAILABLE_DETAIL).confirmation(),
            );
        };
        let params = Value::Object(action.params);
        let Some(source_id) = as_int(params.get("source_id")).filter(|id| *id > 0) else {
            return Decision::confirmed(
                Refusal::new(Code::InvalidProposal, "source_id required").confirmation(),
            );
        };
        let source = match self.read_sources(&presented).await {
            Ok((_, sources)) => match sources.into_iter().find(|s| s.id == source_id) {
                Some(source) => source,
                None => {
                    return Decision::confirmed(
                        Refusal::new(Code::SourceNotFound, "Source not found").confirmation(),
                    );
                }
            },
            Err(_) => {
                return Decision::confirmed(
                    Refusal::new(Code::Unavailable, "Source lookup failed").confirmation(),
                );
            }
        };
        let parsed = match parse_upload_payload(&params) {
            Ok(parsed) => parsed,
            Err((code, msg)) => return Decision::confirmed(Refusal::new(code, msg).confirmation()),
        };
        let kind = parsed.kind();
        let count = parsed.count();
        let total_bytes = parsed.total_bytes();
        let parts = parsed.into_parts();
        let cred = catalog_credentials(presented.clone());
        let outcome = tokio::task::spawn_blocking(move || {
            uploads.upload(cred, source_id, kind, total_bytes, parts)
        })
        .await;
        let job_id = match outcome {
            Ok(Ok(job_id)) => job_id,
            Ok(Err(failure)) => return upload_failure_decision(failure),
            Err(_) => {
                return Decision::unknown(
                    "The Source upload task stopped unexpectedly. Check job status before proposing again.",
                );
            }
        };
        let latest_source = self
            .reads
            .accepted
            .clone()
            .source_list(
                presented.into_credential(),
                &AtomicBool::new(false),
                self.reads.wait,
            )
            .ok()
            .and_then(|(_, rows)| rows.into_iter().map(|(s, _)| s).find(|s| s.id == source_id))
            .unwrap_or(source);
        let kind_label = match kind {
            UploadKind::Zip => "zip",
            UploadKind::Files => "files",
        };
        Decision::confirmed(json!({
            "ok": true,
            "result": {
                "source_id": source_id,
                "job_id": job_id,
                "imported_files": count,
                "kind": kind_label,
                "source": latest_source,
            }
        }))
    }
}
