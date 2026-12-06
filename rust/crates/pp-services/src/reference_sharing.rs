//! References-only sharing manifest contract, validation, and deterministic
//! ZIP bundle codec (`printpartner-reference-share` v1).
//!
//! Ported from `web/packages/contracts/src/reference-sharing.ts` and
//! `web/apps/server/src/services/reference-sharing.ts`. Pure: no storage,
//! filesystem, or network access.

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::io::{Cursor, Read, Write};

use serde::{Deserialize, Serialize};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, DateTime, ZipArchive, ZipWriter};

pub const REFERENCE_SHARE_FORMAT: &str = "printpartner-reference-share";
pub const REFERENCE_SHARE_VERSION: u32 = 1;
pub const REFERENCE_SHARE_FILENAME: &str = "printpartner.share.json";
pub const README_FILENAME: &str = "README.md";
pub const GITIGNORE_FILENAME: &str = ".gitignore";
pub const MAX_REFERENCE_SHARE_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_TEXT_CHARS: usize = 2_000;
pub const MAX_SOURCES: usize = 1_000;
pub const MAX_LAYERS: usize = 1_000;
pub const MAX_FILE_RULES: usize = 10_000;
pub const MAX_SELECTION_ITEMS: usize = 1_000;
pub const MAX_PARTS: usize = 100_000;
pub const MAX_PART_QUANTITY: u32 = 1_000_000;

pub const PUBLISHER_HOSTS: &[&str] = &[
    "github.com",
    "gitlab.com",
    "codeberg.org",
    "printables.com",
    "www.printables.com",
    "makerworld.com",
    "www.makerworld.com",
    "thangs.com",
    "www.thangs.com",
];

pub const GIT_BUNDLE_GITIGNORE: &str =
    "*.stl\n*.STL\n*.3mf\n*.3MF\n*.obj\n*.step\n*.stp\n*.gcode\n*.bgcode\n*.zip\n*.tar.gz\n.env*\n";

const FIXED_UNIX_PERMISSIONS: u32 = 0o644;

/// Discriminator for a references-only sharing manifest.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReferenceShareKind {
    Collection,
    Build,
}

impl ReferenceShareKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Collection => "collection",
            Self::Build => "build",
        }
    }
}

/// Validated v1 references-only sharing manifest.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum ReferenceShareManifest {
    #[serde(rename = "collection")]
    Collection(CollectionManifest),
    #[serde(rename = "build")]
    Build(BuildManifest),
}

impl ReferenceShareManifest {
    pub fn format(&self) -> &str {
        match self {
            Self::Collection(m) => &m.format,
            Self::Build(m) => &m.format,
        }
    }

    pub fn version(&self) -> u32 {
        match self {
            Self::Collection(m) => m.version,
            Self::Build(m) => m.version,
        }
    }

    pub const fn kind(&self) -> ReferenceShareKind {
        match self {
            Self::Collection(_) => ReferenceShareKind::Collection,
            Self::Build(_) => ReferenceShareKind::Build,
        }
    }

    pub fn title(&self) -> &str {
        match self {
            Self::Collection(m) => &m.title,
            Self::Build(m) => &m.title,
        }
    }

    pub fn sources(&self) -> &[ReferenceSource] {
        match self {
            Self::Collection(m) => &m.sources,
            Self::Build(m) => &m.sources,
        }
    }

    pub fn validate(&self) -> Result<(), ReferenceShareError> {
        validate_manifest(self)
    }
}

/// Collection manifest sharing selected Library Source references.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CollectionManifest {
    pub format: String,
    pub version: u32,
    pub title: String,
    pub sources: Vec<ReferenceSource>,
}

/// Build manifest sharing a recipe's sources, layers, options, and parts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BuildManifest {
    pub format: String,
    pub version: u32,
    pub title: String,
    pub sources: Vec<ReferenceSource>,
    pub layers: Vec<ReferenceLayer>,
    pub selections: BTreeMap<String, SelectionValue>,
    pub include: Vec<String>,
    pub exclude: Vec<String>,
    pub replacements: BTreeMap<String, String>,
    pub parts: Vec<ReferencePart>,
}

/// One Source reference within a sharing manifest.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReferenceSource {
    pub key: String,
    pub name: String,
    pub location: SourceLocation,
    pub revision: SourceRevision,
    pub file_rules: Vec<String>,
}

/// Where a recipient obtains the original Source files.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SourceLocation {
    Publisher(PublisherLocation),
    Manual(ManualLocation),
}

/// HTTPS publisher page location.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PublisherLocation {
    pub url: String,
}

/// Manual location when no shareable publisher URL is recorded.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManualLocation {}

/// Recorded Git revision metadata for a Source.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceRevision {
    pub branch: Option<String>,
    pub tag: Option<String>,
    pub commit: Option<String>,
}

/// Layer attachment inside a Build manifest.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReferenceLayer {
    pub source: String,
    pub role: String,
}

/// Kit manifest option selection value.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum SelectionValue {
    Single(String),
    Multiple(Vec<String>),
}

/// Part reference inside a Build manifest.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReferencePart {
    pub source: String,
    pub path: String,
    pub quantity: u32,
    pub included: bool,
    pub role: String,
    pub color: Option<String>,
}

/// Preview export payload pairing a validated manifest with recipient warnings.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReferenceShareExport {
    pub manifest: ReferenceShareManifest,
    pub warnings: Vec<String>,
}

/// Decoded contents of a reference-share Git ZIP bundle.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodedGitBundle {
    pub manifest: ReferenceShareManifest,
    pub readme: Option<String>,
    pub gitignore: Option<String>,
}

/// Failure returned by reference-share validation, serialization, or ZIP coding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReferenceShareError {
    TooLarge {
        bytes: usize,
        limit: usize,
    },
    InvalidJson(String),
    UnsupportedFormat,
    UnsupportedVersion(u32),
    EmptyField(&'static str),
    OversizedText {
        field: &'static str,
        len: usize,
        max: usize,
    },
    TooManyItems {
        field: &'static str,
        count: usize,
        max: usize,
    },
    InvalidSourceKey,
    DuplicateSourceKey(String),
    UnknownSourceReference {
        context: &'static str,
        key: String,
    },
    UnsafePublisherUrl,
    InvalidCommitSha,
    UnsafeRelativePath(&'static str),
    QuantityOutOfRange {
        quantity: u32,
        max: u32,
    },
    InvalidColor,
    InvalidArchive(String),
    MissingManifest,
    UnexpectedArchiveEntry(String),
}

impl fmt::Display for ReferenceShareError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge { bytes, limit } => {
                write!(f, "Reference manifest or archive exceeds the {limit} byte limit ({bytes} bytes)")
            }
            Self::InvalidJson(message) => write!(f, "Invalid reference manifest JSON: {message}"),
            Self::UnsupportedFormat => f.write_str("Unsupported reference manifest format"),
            Self::UnsupportedVersion(v) => write!(f, "Unsupported reference manifest version: {v}"),
            Self::EmptyField(field) => write!(f, "{field} must not be empty"),
            Self::OversizedText { field, len, max } => {
                write!(f, "{field} exceeds maximum length ({len} > {max})")
            }
            Self::TooManyItems { field, count, max } => {
                write!(f, "{field} exceeds maximum count ({count} > {max})")
            }
            Self::InvalidSourceKey => f.write_str("source key must match source-<n>"),
            Self::DuplicateSourceKey(key) => write!(f, "duplicate source key: {key}"),
            Self::UnknownSourceReference { context, key } => {
                write!(f, "{context} references unknown source key: {key}")
            }
            Self::UnsafePublisherUrl => f.write_str(
                "publisher URL must use HTTPS on a supported host without query, fragment, or credentials",
            ),
            Self::InvalidCommitSha => f.write_str("commit must be 40 to 64 hex characters"),
            Self::UnsafeRelativePath(field) => {
                write!(f, "{field} must be a relative path without traversal or control characters")
            }
            Self::QuantityOutOfRange { quantity, max } => {
                write!(f, "part quantity {quantity} exceeds limit {max}")
            }
            Self::InvalidColor => f.write_str("part color must be a #rrggbb hex string"),
            Self::InvalidArchive(message) => write!(f, "Invalid reference share archive: {message}"),
            Self::MissingManifest => write!(f, "Missing {REFERENCE_SHARE_FILENAME} in archive"),
            Self::UnexpectedArchiveEntry(name) => write!(f, "Unexpected or unsafe archive entry: {name}"),
        }
    }
}

impl std::error::Error for ReferenceShareError {}

/// Returns true when `value` is a supported HTTPS publisher URL with no
/// credentials, port, query, fragment, or whitespace/control characters.
pub fn is_share_publisher_url(value: &str) -> bool {
    let Some(scheme) = value.get(..8) else {
        return false;
    };
    if !scheme.eq_ignore_ascii_case("https://") {
        return false;
    }
    let (host, path) = match value[8..].split_once('/') {
        Some((host, path)) => (host, Some(path)),
        None => (&value[8..], None),
    };
    if host.is_empty()
        || !host.is_ascii()
        || !PUBLISHER_HOSTS
            .iter()
            .any(|allowed| host.eq_ignore_ascii_case(allowed))
    {
        return false;
    }
    path.is_none_or(|p| {
        !p.chars()
            .any(|c| matches!(c, '?' | '#' | '\u{feff}') || c.is_whitespace() || u32::from(c) < 32)
    })
}

/// Returns true when `value` is a non-empty relative path within `MAX_TEXT_CHARS`
/// with no traversal (`..`), control characters (including NUL), leading `/`,
/// backslashes, or Windows drive prefixes.
pub fn is_valid_relative_path(value: &str) -> bool {
    if value.is_empty() || text_len(value) > MAX_TEXT_CHARS {
        return false;
    }
    if value.starts_with(['/', '\\']) || value.contains('\\') {
        return false;
    }
    let bytes = value.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return false;
    }
    !value.chars().any(|c| u32::from(c) < 32) && !value.split('/').any(|seg| seg == "..")
}

/// Returns true when `value` matches `^source-[1-9][0-9]*$` and fits `MAX_TEXT_CHARS`.
pub fn is_valid_source_key(value: &str) -> bool {
    if text_len(value) > MAX_TEXT_CHARS {
        return false;
    }
    let Some(suffix) = value.strip_prefix("source-") else {
        return false;
    };
    let mut bytes = suffix.bytes();
    matches!(bytes.next(), Some(b'1'..=b'9')) && bytes.all(|b| b.is_ascii_digit())
}

/// Returns true when `value` is 40 to 64 ASCII hex digits.
pub fn is_valid_commit_sha(value: &str) -> bool {
    (40..=64).contains(&value.len()) && value.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Returns true when `value` is `#` followed by 6 ASCII hex digits.
pub fn is_valid_hex_color(value: &str) -> bool {
    value
        .strip_prefix('#')
        .is_some_and(|hex| hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn text_len(value: &str) -> usize {
    value.encode_utf16().count()
}

fn check_text(field: &'static str, value: &str) -> Result<(), ReferenceShareError> {
    let len = text_len(value);
    if len > MAX_TEXT_CHARS {
        return Err(ReferenceShareError::OversizedText {
            field,
            len,
            max: MAX_TEXT_CHARS,
        });
    }
    Ok(())
}

fn check_nonempty_text(field: &'static str, value: &str) -> Result<(), ReferenceShareError> {
    if value.trim().is_empty() {
        return Err(ReferenceShareError::EmptyField(field));
    }
    check_text(field, value)
}

fn check_limit(field: &'static str, count: usize, max: usize) -> Result<(), ReferenceShareError> {
    if count > max {
        return Err(ReferenceShareError::TooManyItems { field, count, max });
    }
    Ok(())
}

fn check_relative_path(field: &'static str, value: &str) -> Result<(), ReferenceShareError> {
    if is_valid_relative_path(value) {
        return Ok(());
    }
    if value.is_empty() {
        return Err(ReferenceShareError::EmptyField(field));
    }
    check_text(field, value)?;
    Err(ReferenceShareError::UnsafeRelativePath(field))
}

fn check_source_ref(
    context: &'static str,
    key: &str,
    keys: &HashSet<&str>,
) -> Result<(), ReferenceShareError> {
    if !is_valid_source_key(key) {
        return Err(ReferenceShareError::InvalidSourceKey);
    }
    if !keys.contains(key) {
        return Err(ReferenceShareError::UnknownSourceReference {
            context,
            key: key.to_owned(),
        });
    }
    Ok(())
}

fn validate_sources(sources: &[ReferenceSource]) -> Result<HashSet<&str>, ReferenceShareError> {
    check_limit("sources", sources.len(), MAX_SOURCES)?;
    let mut keys = HashSet::with_capacity(sources.len());
    for source in sources {
        if !is_valid_source_key(&source.key) {
            return Err(ReferenceShareError::InvalidSourceKey);
        }
        if !keys.insert(source.key.as_str()) {
            return Err(ReferenceShareError::DuplicateSourceKey(source.key.clone()));
        }
        check_text("source.name", &source.name)?;
        if let SourceLocation::Publisher(loc) = &source.location {
            check_nonempty_text("source.location.url", &loc.url)?;
            if !is_share_publisher_url(&loc.url) {
                return Err(ReferenceShareError::UnsafePublisherUrl);
            }
        }
        if let Some(branch) = &source.revision.branch {
            check_text("source.revision.branch", branch)?;
        }
        if let Some(tag) = &source.revision.tag {
            check_text("source.revision.tag", tag)?;
        }
        if let Some(commit) = &source.revision.commit
            && !is_valid_commit_sha(commit)
        {
            return Err(ReferenceShareError::InvalidCommitSha);
        }
        check_limit("source.file_rules", source.file_rules.len(), MAX_FILE_RULES)?;
        for rule in &source.file_rules {
            check_relative_path("source.file_rules", rule)?;
        }
    }
    Ok(keys)
}

fn validate_build(build: &BuildManifest, keys: &HashSet<&str>) -> Result<(), ReferenceShareError> {
    check_limit("layers", build.layers.len(), MAX_LAYERS)?;
    for layer in &build.layers {
        check_source_ref("layer", &layer.source, keys)?;
        check_text("layer.role", &layer.role)?;
    }

    for (key, value) in &build.selections {
        check_text("selections.key", key)?;
        match value {
            SelectionValue::Single(v) => check_text("selections.value", v)?,
            SelectionValue::Multiple(items) => {
                check_limit("selections.value", items.len(), MAX_SELECTION_ITEMS)?;
                for item in items {
                    check_text("selections.value", item)?;
                }
            }
        }
    }

    check_limit("include", build.include.len(), MAX_FILE_RULES)?;
    for path in &build.include {
        check_relative_path("include", path)?;
    }
    check_limit("exclude", build.exclude.len(), MAX_FILE_RULES)?;
    for path in &build.exclude {
        check_relative_path("exclude", path)?;
    }
    for (from, to) in &build.replacements {
        check_relative_path("replacements.key", from)?;
        check_relative_path("replacements.value", to)?;
    }

    check_limit("parts", build.parts.len(), MAX_PARTS)?;
    for part in &build.parts {
        check_source_ref("part", &part.source, keys)?;
        check_relative_path("part.path", &part.path)?;
        if part.quantity > MAX_PART_QUANTITY {
            return Err(ReferenceShareError::QuantityOutOfRange {
                quantity: part.quantity,
                max: MAX_PART_QUANTITY,
            });
        }
        check_text("part.role", &part.role)?;
        if let Some(color) = &part.color
            && !is_valid_hex_color(color)
        {
            return Err(ReferenceShareError::InvalidColor);
        }
    }
    Ok(())
}

/// Validates all structural, path, URL, reference, and size-bound invariants
/// on an in-memory manifest.
pub fn validate_manifest(manifest: &ReferenceShareManifest) -> Result<(), ReferenceShareError> {
    if manifest.format() != REFERENCE_SHARE_FORMAT {
        return Err(ReferenceShareError::UnsupportedFormat);
    }
    if manifest.version() != REFERENCE_SHARE_VERSION {
        return Err(ReferenceShareError::UnsupportedVersion(manifest.version()));
    }
    check_nonempty_text("title", manifest.title())?;
    let keys = validate_sources(manifest.sources())?;
    if let ReferenceShareManifest::Build(build) = manifest {
        validate_build(build, &keys)?;
    }
    Ok(())
}

/// Decodes and validates a references-only JSON manifest within the 4 MiB cap.
pub fn decode_manifest_json(bytes: &[u8]) -> Result<ReferenceShareManifest, ReferenceShareError> {
    if bytes.len() > MAX_REFERENCE_SHARE_BYTES {
        return Err(ReferenceShareError::TooLarge {
            bytes: bytes.len(),
            limit: MAX_REFERENCE_SHARE_BYTES,
        });
    }
    let manifest: ReferenceShareManifest = serde_json::from_slice(bytes)
        .map_err(|error| ReferenceShareError::InvalidJson(error.to_string()))?;
    validate_manifest(&manifest)?;
    Ok(manifest)
}

/// Decodes and validates a references-only JSON manifest string within the 4 MiB cap.
pub fn decode_manifest_str(json: &str) -> Result<ReferenceShareManifest, ReferenceShareError> {
    decode_manifest_json(json.as_bytes())
}

/// Validates and serializes `manifest` as pretty JSON with a trailing newline,
/// enforcing the 4 MiB serialized document limit.
pub fn encode_manifest_json(
    manifest: &ReferenceShareManifest,
) -> Result<String, ReferenceShareError> {
    validate_manifest(manifest)?;
    let mut json = serde_json::to_string_pretty(manifest)
        .map_err(|error| ReferenceShareError::InvalidJson(error.to_string()))?;
    json.push('\n');
    if json.len() > MAX_REFERENCE_SHARE_BYTES {
        return Err(ReferenceShareError::TooLarge {
            bytes: json.len(),
            limit: MAX_REFERENCE_SHARE_BYTES,
        });
    }
    Ok(json)
}

/// Recipient-facing safety and verification warnings for a manifest.
pub fn reference_share_warnings(manifest: &ReferenceShareManifest) -> Vec<String> {
    let mut warnings = vec![
        "No model files are included. Recipients must obtain files from the original publishers."
            .to_owned(),
        "Review names, relative paths, options, and source visibility before sharing. Private repositories may still have publisher URLs."
            .to_owned(),
    ];
    for source in manifest.sources() {
        match &source.location {
            SourceLocation::Manual(_) => warnings.push(format!(
                "{}: original files must be located manually; no shareable publisher URL is included.",
                source.name
            )),
            SourceLocation::Publisher(_) if source.revision.commit.is_none() => {
                warnings.push(format!(
                    "{}: no immutable commit is recorded; the recipient must verify the revision.",
                    source.name
                ));
            }
            SourceLocation::Publisher(_) => {}
        }
    }
    warnings
}

/// Human guidance README included in a reference-share Git ZIP bundle.
pub fn git_bundle_readme(kind: ReferenceShareKind) -> String {
    let kind_str = kind.as_str();
    format!(
        "# PrintPartner reference manifest\n\n\
         This repository contains a {kind_str} recipe, not model files.\n\n\
         1. Review {REFERENCE_SHARE_FILENAME} for the required sources, file selections, and quantities.\n\
         2. Obtain models from their original publishers using your own authorized access.\n\
         3. Follow the original creators' attribution and license terms. This manifest grants no model rights.\n\n\
         Local-only sources require the recipient to locate files independently. A branch or tag may change; verify revisions before building.\n\n\
         Current PrintPartner can validate this format and create a Build after each reference is mapped to files you already have. It does not download models.\n\n\
         ## Share through Git\n\n\
         Copy these text files into a repository you own, inspect the diff, and commit them with your usual Git client. Choose repository visibility deliberately. No account credentials belong in the repository.\n\n\
         Do not add models, previews, sliced files, backups, or printer settings. The ignore rules are a reminder, not an enforcement mechanism. Review every commit.\n"
    )
}

/// Encodes a deterministic Git-ready ZIP archive containing only
/// `.gitignore`, `README.md`, and `printpartner.share.json` in sorted order
/// with fixed DOS timestamps and Unix file permissions.
pub fn encode_git_bundle(
    manifest: &ReferenceShareManifest,
) -> Result<Vec<u8>, ReferenceShareError> {
    let manifest_json = encode_manifest_json(manifest)?;
    let readme = git_bundle_readme(manifest.kind());

    let mut entries: BTreeMap<&str, &[u8]> = BTreeMap::new();
    entries.insert(GITIGNORE_FILENAME, GIT_BUNDLE_GITIGNORE.as_bytes());
    entries.insert(README_FILENAME, readme.as_bytes());
    entries.insert(REFERENCE_SHARE_FILENAME, manifest_json.as_bytes());

    let options = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .last_modified_time(DateTime::DEFAULT)
        .unix_permissions(FIXED_UNIX_PERMISSIONS);

    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    let zip_error =
        |err: zip::result::ZipError| ReferenceShareError::InvalidArchive(err.to_string());
    let io_error = |err: std::io::Error| ReferenceShareError::InvalidArchive(err.to_string());

    for (name, content) in entries {
        writer.start_file(name, options).map_err(zip_error)?;
        writer.write_all(content).map_err(io_error)?;
    }
    let archive = writer.finish().map_err(zip_error)?.into_inner();
    if archive.len() > MAX_REFERENCE_SHARE_BYTES {
        return Err(ReferenceShareError::TooLarge {
            bytes: archive.len(),
            limit: MAX_REFERENCE_SHARE_BYTES,
        });
    }
    Ok(archive)
}

/// Decodes and validates a reference-share Git ZIP archive in memory without
/// extracting any entries to disk.
pub fn decode_git_bundle(bytes: &[u8]) -> Result<DecodedGitBundle, ReferenceShareError> {
    if bytes.is_empty() {
        return Err(ReferenceShareError::InvalidArchive(
            "Empty archive".to_owned(),
        ));
    }
    if bytes.len() > MAX_REFERENCE_SHARE_BYTES {
        return Err(ReferenceShareError::TooLarge {
            bytes: bytes.len(),
            limit: MAX_REFERENCE_SHARE_BYTES,
        });
    }
    let zip_error =
        |err: zip::result::ZipError| ReferenceShareError::InvalidArchive(err.to_string());
    let io_error = |err: std::io::Error| ReferenceShareError::InvalidArchive(err.to_string());
    let mut archive = ZipArchive::new(Cursor::new(bytes)).map_err(zip_error)?;
    if archive.len() > 3 {
        return Err(ReferenceShareError::InvalidArchive(format!(
            "Archive has {} entries; at most 3 are allowed",
            archive.len()
        )));
    }

    let mut seen = HashSet::with_capacity(archive.len());
    let mut declared_total: u64 = 0;
    let mut indices = Vec::with_capacity(archive.len());
    for index in 0..archive.len() {
        let entry = archive.by_index(index).map_err(zip_error)?;
        let name = entry.name().map_err(zip_error)?.into_owned();
        if entry.is_dir()
            || entry.is_symlink()
            || !is_valid_relative_path(&name)
            || !matches!(
                name.as_str(),
                REFERENCE_SHARE_FILENAME | README_FILENAME | GITIGNORE_FILENAME
            )
        {
            return Err(ReferenceShareError::UnexpectedArchiveEntry(name));
        }
        if !seen.insert(name.clone()) {
            return Err(ReferenceShareError::InvalidArchive(format!(
                "Duplicate archive entry: {name}"
            )));
        }
        declared_total = declared_total.saturating_add(entry.size());
        if entry.size() > MAX_REFERENCE_SHARE_BYTES as u64
            || declared_total > MAX_REFERENCE_SHARE_BYTES as u64
        {
            return Err(ReferenceShareError::TooLarge {
                bytes: declared_total.min(usize::MAX as u64) as usize,
                limit: MAX_REFERENCE_SHARE_BYTES,
            });
        }
        indices.push((name, index));
    }

    let mut manifest_bytes = None;
    let mut readme = None;
    let mut gitignore = None;
    let mut read_total: usize = 0;

    for (name, index) in indices {
        let entry = archive.by_index(index).map_err(zip_error)?;
        let mut buf = Vec::new();
        entry
            .take(MAX_REFERENCE_SHARE_BYTES as u64 + 1)
            .read_to_end(&mut buf)
            .map_err(io_error)?;
        read_total = read_total.saturating_add(buf.len());
        if buf.len() > MAX_REFERENCE_SHARE_BYTES || read_total > MAX_REFERENCE_SHARE_BYTES {
            return Err(ReferenceShareError::TooLarge {
                bytes: read_total,
                limit: MAX_REFERENCE_SHARE_BYTES,
            });
        }
        match name.as_str() {
            REFERENCE_SHARE_FILENAME => manifest_bytes = Some(buf),
            README_FILENAME => readme = Some(utf8_entry(README_FILENAME, buf)?),
            GITIGNORE_FILENAME => gitignore = Some(utf8_entry(GITIGNORE_FILENAME, buf)?),
            _ => return Err(ReferenceShareError::UnexpectedArchiveEntry(name)),
        }
    }

    let manifest_bytes = manifest_bytes.ok_or(ReferenceShareError::MissingManifest)?;
    Ok(DecodedGitBundle {
        manifest: decode_manifest_json(&manifest_bytes)?,
        readme,
        gitignore,
    })
}

fn utf8_entry(name: &str, bytes: Vec<u8>) -> Result<String, ReferenceShareError> {
    String::from_utf8(bytes)
        .map_err(|_| ReferenceShareError::InvalidArchive(format!("{name} is not valid UTF-8")))
}
