//! Source cover image candidate resolution and media-type sniffing (GRE-2057).
//!
//! Ported from `web/apps/server/src/lib/source-cover.ts`. Given a [`CoverProject`],
//! [`resolve_cover_candidates`] yields ordered candidates (`Metadata`,
//! `GithubOpenGraph`, `RepoFile`, and `PageRefetch`) and [`find_repo_cover_path`]
//! scans README references, root cover files, and image subdirectories without
//! following symbolic links.
//!
//! This module performs no SQLite queries, outbound network requests, or cover
//! cache writes. `pp_storage::catalog::cover` owns database lookups and the
//! `<data>/covers` cache; `pp-api` and `pp-core` wire HTTP transport in Slice 2.

use crate::sync::github_url::js_trim;
use serde_json::Value;
use std::{
    fs::{self, File},
    io::Read,
    path::{Component, Path, PathBuf},
    sync::OnceLock,
};

pub const MAX_COVER_BYTES: usize = 3_000_000;
pub const MAX_COVER_PAGE_BYTES: usize = 1_000_000;
const MAX_README_BYTES: u64 = 2 * 1024 * 1024;
const ROOT_COVERS: [&str; 8] = [
    "cover.png",
    "cover.jpg",
    "preview.png",
    "preview.jpg",
    "hero.png",
    "hero.jpg",
    "banner.png",
    "thumbnail.png",
];
const COVER_SUBDIRS: [&str; 4] = ["assets", "images", "img", ".github"];

#[derive(Clone, Copy, Debug)]
pub struct CoverProject<'a> {
    pub id: i64,
    pub url: &'a str,
    pub source_kind: Option<&'a str>,
    pub source_type: Option<&'a str>,
    pub local_path: Option<&'a Path>,
    pub metadata_json: Option<&'a str>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CoverCandidate {
    Metadata(String),
    GithubOpenGraph(String),
    RepoFile(PathBuf),
    PageRefetch(String),
}

impl CoverCandidate {
    pub fn resolved_from(&self) -> &'static str {
        match self {
            Self::Metadata(_) => "metadata",
            Self::GithubOpenGraph(_) => "github_og",
            Self::RepoFile(_) => "repo_file",
            Self::PageRefetch(_) => "page_refetch",
        }
    }
}

pub fn github_repo_slug(url: &str) -> Option<(String, String)> {
    let parsed = url::Url::parse(js_trim(url)).ok()?;
    let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
    if !matches!(parsed.scheme(), "http" | "https")
        || (host != "github.com" && host != "www.github.com")
    {
        return None;
    }
    let mut parts = parsed.path().split('/').filter(|s| !s.is_empty());
    let (owner, repo_raw) = (parts.next()?.to_owned(), parts.next()?);
    let repo = repo_raw.strip_suffix(".git").unwrap_or(repo_raw).to_owned();
    (!owner.is_empty() && !repo.is_empty()).then_some((owner, repo))
}

pub fn github_opengraph_image_url(url: &str) -> Option<String> {
    let (owner, repo) = github_repo_slug(url)?;
    Some(format!(
        "https://opengraph.githubassets.com/1/{owner}/{repo}"
    ))
}

fn compile_regex(
    slot: &'static OnceLock<Option<regress::Regex>>,
    pat: &str,
    flags: &str,
) -> Option<&'static regress::Regex> {
    slot.get_or_init(|| regress::Regex::with_flags(pat, flags).ok())
        .as_ref()
}

pub fn extract_og_image_url(html: &str) -> Option<String> {
    static RE1: OnceLock<Option<regress::Regex>> = OnceLock::new();
    static RE2: OnceLock<Option<regress::Regex>> = OnceLock::new();
    let p1 = r#"<meta[^>]+property=["']og:image["'][^>]+content=["']([^"']+)["']"#;
    let p2 = r#"<meta[^>]+content=["']([^"']+)["'][^>]+property=["']og:image["']"#;
    for re in [compile_regex(&RE1, p1, "i"), compile_regex(&RE2, p2, "i")]
        .into_iter()
        .flatten()
    {
        if let Some(found) = re.find(html)
            && let Some(range) = found.group(1)
        {
            let trimmed = js_trim(&html[range]);
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

pub fn metadata_image_url(metadata_json: Option<&str>) -> Option<String> {
    let Value::Object(map) =
        serde_json::from_str::<Value>(metadata_json.filter(|s| !s.is_empty())?).ok()?
    else {
        return None;
    };
    let text = match map.get("image_url")? {
        Value::String(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        _ => return None,
    };
    let trimmed = js_trim(&text);
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn is_image(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
        matches!(
            e.to_ascii_lowercase().as_str(),
            "png" | "jpg" | "jpeg" | "webp" | "gif" | "svg"
        )
    })
}

fn regular_under_root(root: &Path, parts: &[&str]) -> Option<PathBuf> {
    if parts.is_empty() || !fs::symlink_metadata(root).ok()?.file_type().is_dir() {
        return None;
    }
    let mut current = root.to_path_buf();
    for (idx, part) in parts.iter().enumerate() {
        let mut comps = Path::new(part).components();
        if !matches!(
            (comps.next(), comps.next()),
            (Some(Component::Normal(_)), None)
        ) {
            return None;
        }
        current.push(part);
        let ft = fs::symlink_metadata(&current).ok()?.file_type();
        if (idx + 1 == parts.len() && !ft.is_file()) || (idx + 1 < parts.len() && !ft.is_dir()) {
            return None;
        }
    }
    Some(current)
}

fn resolve_image_ref(root: &Path, raw: &str) -> Option<PathBuf> {
    let cleaned = raw.split_whitespace().next().unwrap_or("");
    let lower = cleaned.to_ascii_lowercase();
    if cleaned.is_empty()
        || lower.starts_with("data:")
        || lower.starts_with("http://")
        || lower.starts_with("https://")
    {
        return None;
    }
    let norm = cleaned.trim_start_matches("./").replace('\\', "/");
    let mut segs = Vec::new();
    for c in Path::new(&norm).components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                segs.pop()?;
            }
            Component::Normal(s) => {
                let t = s.to_str()?;
                if t.contains(':') {
                    return None;
                }
                segs.push(t);
            }
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    regular_under_root(root, &segs).filter(|p| is_image(p))
}

pub fn find_repo_cover_path(root: &Path) -> Option<PathBuf> {
    if !fs::symlink_metadata(root).ok()?.file_type().is_dir() {
        return None;
    }
    static MD_RE: OnceLock<Option<regress::Regex>> = OnceLock::new();
    static HTML_RE: OnceLock<Option<regress::Regex>> = OnceLock::new();
    if let Some(text) = ["README.md", "readme.md", "Readme.md"]
        .iter()
        .find_map(|name| {
            let mut buf = String::new();
            File::open(regular_under_root(root, &[name])?)
                .ok()?
                .take(MAX_README_BYTES)
                .read_to_string(&mut buf)
                .ok()?;
            Some(buf)
        })
    {
        let md = compile_regex(&MD_RE, r"!\[[^\]]*\]\(([^)]+)\)", "");
        let html = compile_regex(&HTML_RE, r#"<img[^>]+src=["']([^"']+)["']"#, "i");
        for re in [md, html].into_iter().flatten() {
            for found in re.find_iter(&text) {
                if let Some(range) = found.group(1)
                    && let Some(resolved) = resolve_image_ref(root, &text[range])
                {
                    return Some(resolved);
                }
            }
        }
    }
    for name in ROOT_COVERS {
        if let Some(p) = regular_under_root(root, &[name]) {
            return Some(p);
        }
    }
    for sub in COVER_SUBDIRS {
        let dir_path = root.join(sub);
        let Ok(meta) = fs::symlink_metadata(&dir_path) else {
            continue;
        };
        if !meta.file_type().is_dir() {
            continue;
        }
        let Ok(entries) = fs::read_dir(&dir_path) else {
            continue;
        };
        let mut names: Vec<_> = entries
            .filter_map(|e| e.ok()?.file_name().into_string().ok())
            .collect();
        names.sort();
        for name in names {
            if let Some(p) = regular_under_root(root, &[sub, &name]).filter(|p| is_image(p)) {
                return Some(p);
            }
        }
    }
    None
}

pub fn resolve_cover_candidates(project: &CoverProject<'_>) -> Vec<CoverCandidate> {
    let mut out = Vec::new();
    let meta_url = metadata_image_url(project.metadata_json);
    if let Some(url) = &meta_url {
        out.push(CoverCandidate::Metadata(url.clone()));
    }
    let kind = project.source_kind.unwrap_or("github");
    if (kind == "github" || project.source_type.unwrap_or("git") == "git")
        && let Some(og) = github_opengraph_image_url(project.url)
    {
        out.push(CoverCandidate::GithubOpenGraph(og));
    }
    if let Some(path) = project.local_path.and_then(find_repo_cover_path) {
        out.push(CoverCandidate::RepoFile(path));
    }
    let url = js_trim(project.url);
    if matches!(kind, "printables" | "makerworld" | "self") && !url.is_empty() && meta_url.is_none()
    {
        out.push(CoverCandidate::PageRefetch(url.to_owned()));
    }
    out
}

pub fn cover_media_type(bytes: &[u8]) -> &'static str {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        "image/png"
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        "image/jpeg"
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        "image/gif"
    } else if bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
        "image/webp"
    } else if let Ok(p) = std::str::from_utf8(&bytes[..bytes.len().min(512)])
        && {
            let t = p.trim_start();
            t.starts_with("<svg") || (t.starts_with("<?xml") && t.contains("<svg"))
        }
    {
        "image/svg+xml"
    } else {
        "image/png"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn resolves_slug_og_media_and_repo_cover_candidates() {
        assert_eq!(
            github_repo_slug("https://github.com/VoronDesign/Voron-2"),
            Some(("VoronDesign".into(), "Voron-2".into()))
        );
        assert_eq!(
            github_repo_slug("https://github.com/org/repo.git"),
            Some(("org".into(), "repo".into()))
        );
        assert_eq!(github_repo_slug("https://printables.com/model/123"), None);
        assert_eq!(
            github_opengraph_image_url("https://github.com/octocat/Hello-World"),
            Some("https://opengraph.githubassets.com/1/octocat/Hello-World".into())
        );
        assert_eq!(
            extract_og_image_url(
                r#"<meta property="og:image" content="https://cdn.example.com/a.jpg" />"#
            ),
            Some("https://cdn.example.com/a.jpg".into())
        );
        assert_eq!(
            extract_og_image_url(
                r#"<meta content="https://cdn.example.com/b.png" property="og:image" />"#
            ),
            Some("https://cdn.example.com/b.png".into())
        );
        assert_eq!(
            (
                cover_media_type(b"\x89PNG\r\n\x1a\n"),
                cover_media_type(&[0xFF, 0xD8, 0xFF, 0xE0]),
                cover_media_type(b"RIFF\x00\x00\x00\x00WEBP"),
                cover_media_type(b"<svg viewBox=\"0 0 1 1\"/>")
            ),
            ("image/png", "image/jpeg", "image/webp", "image/svg+xml")
        );

        let (root, outside) = (tempdir().unwrap(), tempdir().unwrap());
        fs::write(outside.path().join("secret.png"), b"\x89PNG\r\n\x1a\n").unwrap();
        fs::create_dir(root.path().join("images")).unwrap();
        let preview = root.path().join("images/preview.png");
        fs::write(&preview, b"\x89PNG\r\n\x1a\n").unwrap();
        fs::write(
            root.path().join("README.md"),
            "# Kit\n\n![escape](../secret.png)\n![hero](./images/preview.png)\n",
        )
        .unwrap();
        assert_eq!(find_repo_cover_path(root.path()), Some(preview.clone()));

        let project = CoverProject {
            id: 1,
            url: "https://github.com/a/b",
            source_kind: Some("github"),
            source_type: Some("git"),
            local_path: Some(root.path()),
            metadata_json: Some(r#"{"image_url":"https://example.com/cover.png"}"#),
        };
        assert_eq!(
            resolve_cover_candidates(&project),
            vec![
                CoverCandidate::Metadata("https://example.com/cover.png".into()),
                CoverCandidate::GithubOpenGraph("https://opengraph.githubassets.com/1/a/b".into()),
                CoverCandidate::RepoFile(preview)
            ]
        );

        let refetch = CoverProject {
            id: 2,
            url: "https://printables.com/model/123",
            source_kind: Some("printables"),
            source_type: Some("page"),
            local_path: None,
            metadata_json: Some(r#"{"image_url":"   "}"#),
        };
        assert_eq!(
            resolve_cover_candidates(&refetch),
            vec![CoverCandidate::PageRefetch(
                "https://printables.com/model/123".into()
            )]
        );
    }
}
