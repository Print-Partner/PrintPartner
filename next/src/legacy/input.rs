use crate::{error::*, files::path_ok, storage::Blobs};
use serde::Deserialize;
use std::{fs, io::Read, path::Path};
const MAX: u64 = 1024 * 1024 * 1024;
const DB: &str = "print-partner.db";
fn wanted(s: &str) -> bool {
    matches!(s, DB | "print-partner.db-wal" | "backup-metadata.json") || s.starts_with("repos/")
}
fn add(map: &mut Blobs, name: String, input: impl Read, size: u64) -> Result<()> {
    path_ok(&name)?;
    let mut bytes = Vec::new();
    input.take(size + 1).read_to_end(&mut bytes)?;
    require(
        bytes.len() as u64 == size && map.insert(name, bytes).is_none(),
        "Repeated, changed or incomplete backup file.",
    )
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Metadata {
    format_version: Option<u8>,
    version: Option<String>,
    scope: Option<Scope>,
}
#[derive(Deserialize)]
struct Scope {
    kind: String,
}

pub(super) fn archive(bytes: &[u8]) -> Result<Blobs> {
    require(
        bytes.len() as u64 <= MAX,
        "Use an archive of at most 1 GiB.",
    )?;
    let reader = flate2::read::GzDecoder::new(bytes).take(MAX + 1);
    let mut archive = tar::Archive::new(reader);
    let mut map = Blobs::new();
    let mut total = 0u64;
    for (index, item) in archive.entries()?.enumerate() {
        let mut item = item?;
        let kind = item.header().entry_type();
        require(
            index < 20_000 && (kind.is_dir() || kind.is_file()),
            "Unexpected link, special file or too many entries.",
        )?;
        let raw = item.path_bytes();
        let name = std::str::from_utf8(&raw)
            .map_err(|_| Error::Invalid("Invalid filename.".into()))?
            .trim_start_matches("./")
            .trim_end_matches('/')
            .to_owned();
        if kind.is_dir() && name.is_empty() {
            continue;
        }
        path_ok(&name)?;
        let size = item.size();
        require(
            size <= MAX - total && size <= 256 * 1024 * 1024,
            "The expanded backup exceeds the import limits.",
        )?;
        total += size;
        if kind.is_file() && wanted(&name) {
            add(&mut map, name, &mut item, size)?;
        }
    }
    let mut rest = archive.into_inner();
    std::io::copy(&mut rest, &mut std::io::sink())?;
    require(rest.limit() > 0, "The archive exceeds 1 GiB.")?;
    let meta = map
        .remove("backup-metadata.json")
        .ok_or_else(|| Error::Invalid("Missing Print Partner backup metadata.".into()))?;
    require(meta.len() <= 65536, "Oversize backup metadata.")?;
    let meta: Metadata = serde_json::from_slice(&meta)?;
    require(
        match meta.format_version {
            Some(2) => meta.scope.is_some_and(|s| s.kind == "full"),
            Some(1) => true,
            None => meta.version.as_deref() == Some("1"),
            _ => false,
        },
        "Use a full Print Partner v1 or v2 backup.",
    )?;
    Ok(map)
}
pub(super) fn copy(path: &Path) -> Result<Blobs> {
    let kind = path.symlink_metadata()?.file_type();
    if kind.is_file() {
        let mut data = Vec::new();
        fs::File::open(path)?.take(MAX + 1).read_to_end(&mut data)?;
        return archive(&data);
    }
    require(
        kind.is_dir()
            && !path.join(".desktop-lease").try_exists()?
            && !path.join("print-partner.db-journal").try_exists()?,
        "Choose a stopped copy or a full archive.",
    )?;
    let mut map = Blobs::new();
    let mut left = MAX;
    let mut pending = vec![path.to_owned()];
    while let Some(folder) = pending.pop() {
        for entry in fs::read_dir(folder)? {
            let entry = entry?;
            let file = entry.path();
            let name = file
                .strip_prefix(path)
                .map_err(|_| Error::Interrupted)?
                .to_str()
                .ok_or_else(|| Error::Invalid("Use UTF-8 paths.".into()))?
                .replace(std::path::MAIN_SEPARATOR, "/");
            if !wanted(&name) && name != "repos" {
                continue;
            }
            path_ok(&name)?;
            let ty = entry.file_type()?;
            if ty.is_dir() {
                pending.push(file);
                continue;
            }
            require(ty.is_file(), "Links and special files cannot be imported.")?;
            let f = fs::File::open(&file)?;
            let size = f.metadata()?.len();
            require(
                size <= left && size <= 256 * 1024 * 1024 && map.len() < 20_000,
                "The stopped copy exceeds the import limits.",
            )?;
            add(&mut map, name, f, size)?;
            left -= size;
        }
    }
    for name in [DB, "print-partner.db-wal"] {
        let p = path.join(name);
        if let Some(data) = map.get(name) {
            let mut check = Vec::new();
            fs::File::open(p)?
                .take(data.len() as u64 + 1)
                .read_to_end(&mut check)?;
            ensure(
                data == &check,
                "The source database is changing. Use a stopped copy.",
            )?;
        } else {
            ensure(!p.try_exists()?, "The source changed. Use a stopped copy.")?
        }
    }
    Ok(map)
}
