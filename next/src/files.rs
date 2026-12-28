use crate::{
    domain::*,
    error::*,
    storage::{Blobs, hash},
};
use std::io::{Cursor, Read, Write};
use zip::{ZipArchive, ZipWriter, write::SimpleFileOptions};

pub const FILE_LIMIT: u64 = 256 * 1024 * 1024;
pub(crate) const ENTRY_LIMIT: usize = 10_000;
pub const SOURCE_LIMIT: u64 = 512 * 1024 * 1024;
pub fn path_ok(path: &str) -> Result<()> {
    require(
        path.len() <= 768
            && !path.contains(['\\', ':'])
            && !path.chars().any(char::is_control)
            && path
                .split('/')
                .all(|s| !matches!(s, "" | "." | "..") && s.len() <= 255),
        "Each file needs a safe relative path.",
    )
}
pub fn unpack(input: &[u8], limit: u64) -> Result<Blobs> {
    let mut archive = ZipArchive::new(Cursor::new(input))?;
    require(
        archive.len() <= ENTRY_LIMIT,
        "The archive has too many entries.",
    )?;
    let mut out = Map::new();
    let mut remaining = limit;
    for i in 0..archive.len() {
        let f = archive.by_index(i)?;
        require(
            f.enclosed_name().is_some() && !f.is_symlink(),
            "Archive paths must stay in the source folder.",
        )?;
        if f.is_dir() {
            continue;
        }
        let name = f.name()?.into_owned();
        path_ok(&name)?;
        let size = f.size();
        require(
            size <= FILE_LIMIT.min(remaining),
            "The archive is too large when unpacked.",
        )?;
        let mut data = vec![];
        f.take(size + 1).read_to_end(&mut data)?;
        require(
            data.len() as u64 == size,
            "The archive contains an incomplete file.",
        )?;
        remaining -= size;
        require(
            out.insert(name, data).is_none(),
            "Duplicate file in archive.",
        )?;
    }
    Ok(out)
}
fn write_entry(zip: &mut ZipWriter<Cursor<Vec<u8>>>, name: &str, data: &[u8]) -> Result<()> {
    path_ok(name)?;
    zip.start_file(
        name,
        SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated),
    )?;
    zip.write_all(data)?;
    Ok(())
}
pub fn archive(files: Blobs) -> Result<Vec<u8>> {
    let mut zip = ZipWriter::new(Cursor::new(vec![]));
    for (name, data) in files {
        write_entry(&mut zip, &name, &data)?;
    }
    Ok(zip.finish()?.into_inner())
}

pub(crate) fn model_pack(paths: Map<&str>, files: &Blobs, manifest: &[u8]) -> Result<Vec<u8>> {
    let mut zip = ZipWriter::new(Cursor::new(vec![]));
    let mut first = std::collections::BTreeMap::<&str, String>::new();
    for (path, digest) in paths {
        if let Some(original) = first.get(digest) {
            // Give every copy a matching local ZIP header and reuse the compressed mesh.
            path_ok(&path)?;
            zip.deep_copy_file(original, &path)?;
        } else {
            let model = files.get(digest).ok_or(Error::Interrupted)?;
            write_entry(&mut zip, &path, model)?;
            first.insert(digest, path);
        }
    }
    write_entry(&mut zip, "manifest.json", manifest)?;
    Ok(zip.finish()?.into_inner())
}

pub type Point = [f32; 3];
pub type Triangle = [Point; 3];
pub struct Mesh {
    pub triangles: Vec<Triangle>,
    pub min: Point,
    pub max: Point,
}
fn bad() -> Error {
    Error::Invalid("Choose a complete STL with finite vertices and valid triangles.".into())
}
fn numbers<'a>(tokens: &mut impl Iterator<Item = &'a str>) -> Result<Point> {
    let mut p = [0.; 3];
    for v in &mut p {
        *v = tokens.next().ok_or_else(bad)?.parse().map_err(|_| bad())?
    }
    Ok(p)
}
fn word<'a>(tokens: &mut impl Iterator<Item = &'a str>, w: &str) -> Result<()> {
    tokens
        .next()
        .filter(|s| s.eq_ignore_ascii_case(w))
        .map(|_| ())
        .ok_or_else(bad)
}
impl Mesh {
    pub fn stl(data: &[u8]) -> Result<Self> {
        let mut triangles = vec![];
        let count = data
            .get(80..84)
            .and_then(|b| b.try_into().ok())
            .map_or(0, u32::from_le_bytes) as usize;
        if count > 0 && count <= 2_000_000 && 84 + count * 50 == data.len() {
            for raw in data[84..].as_chunks::<50>().0 {
                let mut tri = [[0.; 3]; 3];
                for (dest, c) in tri.iter_mut().flatten().zip(raw[12..48].as_chunks::<4>().0) {
                    *dest = f32::from_le_bytes(*c)
                }
                triangles.push(tri)
            }
        } else {
            let s = std::str::from_utf8(data).map_err(|_| bad())?.trim();
            let mut lines = s.lines();
            word(
                &mut lines.next().ok_or_else(bad)?.split_whitespace(),
                "solid",
            )?;
            word(
                &mut lines.next_back().ok_or_else(bad)?.split_whitespace(),
                "endsolid",
            )?;
            let mut tokens = lines.flat_map(str::split_whitespace).peekable();
            while tokens.peek().is_some() {
                word(&mut tokens, "facet")?;
                word(&mut tokens, "normal")?;
                if numbers(&mut tokens)?.iter().any(|v| !v.is_finite()) {
                    return Err(bad());
                }
                word(&mut tokens, "outer")?;
                word(&mut tokens, "loop")?;
                let mut tri = [[0.; 3]; 3];
                for p in &mut tri {
                    word(&mut tokens, "vertex")?;
                    *p = numbers(&mut tokens)?
                }
                word(&mut tokens, "endloop")?;
                word(&mut tokens, "endfacet")?;
                triangles.push(tri);
                if triangles.len() > 2_000_000 {
                    return Err(bad());
                }
            }
        }
        let mut min = [f32::INFINITY; 3];
        let mut max = [f32::NEG_INFINITY; 3];
        if triangles.is_empty() {
            return Err(bad());
        }
        for tri in &triangles {
            for p in tri {
                for i in 0..3 {
                    if !p[i].is_finite() || p[i].abs() > 1e6 {
                        return Err(bad());
                    }
                    min[i] = min[i].min(p[i]);
                    max[i] = max[i].max(p[i]);
                }
            }
            let [a, b, c] = tri;
            if (0..3).all(|i| {
                let j = (i + 1) % 3;
                (b[i] - a[i]) * (c[j] - a[j]) == (c[i] - a[i]) * (b[j] - a[j])
            }) {
                return Err(bad());
            }
        }
        Ok(Self {
            triangles,
            min,
            max,
        })
    }
    pub fn dimensions(&self) -> [f64; 3] {
        std::array::from_fn(|i| f64::from(self.max[i] - self.min[i]))
    }
}

fn from_3mf(name: &str, data: &[u8]) -> Result<Blobs> {
    let inner = unpack(data, FILE_LIMIT)?;
    let mut out = Map::new();
    for (idx, (_, bytes)) in inner
        .iter()
        .filter(|(path, _)| path.to_lowercase().ends_with(".model"))
        .enumerate()
    {
        let bad = || Error::Invalid(format!("The 3MF mesh in {name} could not be read."));
        let xml = std::str::from_utf8(bytes).map_err(|_| bad())?;
        let doc = roxmltree::Document::parse(xml).map_err(|_| bad())?;
        let scale = match doc.root_element().attribute("unit").unwrap_or("millimeter") {
            "millimeter" => 1.0,
            "micron" => 0.001,
            "centimeter" => 10.0,
            "inch" => 25.4,
            "foot" => 304.8,
            "meter" => 1000.0,
            _ => return Err(bad()),
        };
        for (n, mesh) in doc
            .descendants()
            .filter(|n| n.tag_name().name() == "mesh")
            .enumerate()
        {
            let mut vertices = vec![];
            for v in mesh
                .descendants()
                .filter(|v| v.tag_name().name() == "vertex")
            {
                let coord = |axis| -> Result<f32> {
                    Ok(v.attribute(axis)
                        .ok_or_else(bad)?
                        .parse::<f32>()
                        .map_err(|_| bad())?
                        * scale)
                };
                vertices.push([coord("x")?, coord("y")?, coord("z")?]);
            }
            let mut binary = vec![0; 84];
            for tri in mesh
                .descendants()
                .filter(|v| v.tag_name().name() == "triangle")
            {
                binary.extend([0; 12]);
                for field in ["v1", "v2", "v3"] {
                    let j = tri
                        .attribute(field)
                        .ok_or_else(bad)?
                        .parse::<usize>()
                        .map_err(|_| bad())?;
                    for c in vertices.get(j).ok_or_else(bad)? {
                        binary.extend(c.to_le_bytes())
                    }
                }
                binary.extend([0; 2]);
                require(
                    binary.len() <= FILE_LIMIT as usize,
                    "The 3MF model is too large.",
                )?
            }
            let count = ((binary.len() - 84) / 50) as u32;
            binary[80..84].copy_from_slice(&count.to_le_bytes());
            out.insert(
                format!("{name}.parts/mesh-{}-{}.stl", idx + 1, n + 1),
                binary,
            );
        }
    }
    Ok(out)
}
pub fn inspect(path: &str, bytes: &[u8]) -> Result<Asset> {
    path_ok(path)?;
    require(
        bytes.len() as u64 <= FILE_LIMIT,
        "Source file exceeds 256 MiB.",
    )?;
    let ext = path.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    let mut labels = Vec::new();
    let mut dimensions = None;
    let kind = match ext.as_str() {
        "stl" => {
            dimensions = Some(Mesh::stl(bytes)?.dimensions());
            "stl"
        }
        "3mf" => "3mf",
        "stp" | "step" => {
            let data = String::from_utf8_lossy(bytes);
            for line in data
                .split(';')
                .filter(|s| s.contains("PRODUCT("))
                .take(5000)
            {
                if let Some((_, p)) = line.split_once("PRODUCT(") {
                    let label = p.split("'").nth(1).unwrap_or("").trim();
                    if !label.is_empty() {
                        labels.push(label.chars().take(160).collect())
                    }
                }
            }
            "step"
        }
        "pdf" | "txt" | "md" => "document",
        "yaml" | "yml" | "json" | "csv" | "ini" => "manifest",
        "png" | "jpeg" | "jpg" => "image",
        "gcode" | "gco" | "bgcode" => "toolpath",
        _ => "other",
    };
    Ok(Asset {
        path: path.to_owned(),
        hash: hash(bytes),
        bytes: bytes.len() as u64,
        kind: kind.into(),
        dimensions,
        labels,
    })
}
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Knowledge {
    source: Id,
    version: Id,
    files: Vec<Document>,
}
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    path: String,
    sha256: String,
}
pub fn catalog(input: Blobs) -> Result<(Vec<Asset>, Blobs)> {
    if let Some(manifest) = input.get("knowledge.pp") {
        require(
            manifest.len() <= 1024 * 1024,
            "The document index is too large.",
        )?;
        let m: Knowledge = serde_json::from_slice(manifest)?;
        key(&m.source)?;
        key(&m.version)?;
        let mut seen = std::collections::BTreeSet::new();
        require(
            !m.files.is_empty() && m.files.len() + 1 == input.len(),
            "Check the document bundle for missing files.",
        )?;
        for f in m.files {
            require(
                f.path.starts_with("documents/")
                    && seen.insert(f.path.clone())
                    && input.get(&f.path).is_some_and(|v| hash(v) == f.sha256),
                "One or more documents have changed since export.",
            )?;
            let meta = inspect(&f.path, &input[&f.path])?;
            require(
                matches!(meta.kind.as_str(), "document" | "manifest"),
                "A document bundle must contain only documents.",
            )?;
        }
    }
    let mut used = 0u64;
    let mut all = Map::new();
    let mut files = vec![];
    let mut add = |name: &str, data: Vec<u8>| -> Result<()> {
        used += data.len() as u64;
        require(
            used <= SOURCE_LIMIT && files.len() < 5000,
            "Limit a source to 512 MiB and 5,000 files.",
        )?;
        let info = inspect(name, &data)?;
        all.insert(info.hash.clone(), data);
        files.push(info);
        Ok(())
    };
    for (path, data) in input {
        if path.to_lowercase().ends_with(".3mf") {
            for (n, d) in from_3mf(&path, &data)? {
                add(&n, d)?
            }
        }
        add(&path, data)?
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok((files, all))
}
pub fn document(file: &Asset, data: &[u8]) -> Result<String> {
    if file.path.to_lowercase().ends_with(".pdf") {
        require(
            data.len() <= 32 * 1024 * 1024,
            "For text extraction choose a PDF of at most 32 MiB.",
        )?;
        let pdf = lopdf::Document::load_mem(data)
            .map_err(|_| Error::Invalid("This PDF could not be read.".into()))?;
        require(!pdf.is_encrypted(), "Choose an unencrypted PDF.")?;
        let pages: Vec<_> = pdf.get_pages().into_keys().collect();
        require(
            (1..=300).contains(&pages.len()),
            "Choose a PDF with 1 to 300 pages.",
        )?;
        return pdf
            .extract_text_with_limit(&pages, 16 * 1024 * 1024)
            .map(|t| t.chars().take(1_000_000).collect())
            .map_err(|_| Error::Invalid("No readable PDF text was found.".into()));
    }
    require(
        matches!(file.kind.as_str(), "document" | "manifest"),
        "Choose a text document.",
    )?;
    Ok(String::from_utf8_lossy(data)
        .chars()
        .take(1_000_000)
        .collect())
}
