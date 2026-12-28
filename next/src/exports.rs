use crate::{
    domain::*,
    error::*,
    files::{Mesh, archive, model_pack},
    production::{Placement, Plate},
    storage::{Blobs, Store, hash},
    web::{Host, download},
};
use axum::{
    Json,
    extract::{Path, State as App},
    http::HeaderMap,
    response::Response,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;

const LIMIT: usize = 512 * 1024 * 1024;
fn xml(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_control() || matches!(c, '\t' | '\n' | '\r'))
        .collect::<String>()
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}
pub(crate) fn slug(s: &str) -> String {
    let pattern: String = s
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(65)
        .collect();
    if pattern.is_empty() {
        "General".into()
    } else {
        pattern
    }
}
fn archive_xml(rows: &[(&str, &str)]) -> Result<Vec<u8>> {
    archive(
        rows.iter()
            .map(|(path, data)| (path.to_string(), data.as_bytes().to_vec()))
            .collect(),
    )
}
fn xyz(mesh: &Mesh, v: &[f32; 3], a: &Placement) -> [f64; 3] {
    let x = f64::from(v[0] - mesh.min[0]);
    let y = f64::from(v[1] - mesh.min[1]);
    let [w, d, _] = mesh.dimensions();
    let (x, y) = match a.angle {
        90 => (d - y, x),
        180 => (w - x, d - y),
        270 => (y, w - x),
        _ => (x, y),
    };
    [a.x + x, a.y + y, f64::from(v[2] - mesh.min[2])]
}
fn model_object(
    mesh: &Mesh,
    index: usize,
    part: &Part,
    item: &Placement,
    out: &mut String,
) -> Result<()> {
    require(
        mesh.triangles.len() <= 2_000_000,
        "Choose a smaller mesh for 3MF.",
    )?;
    let mut ids = BTreeMap::<[u32; 3], usize>::new();
    let mut faces = String::new();
    write!(
        out,
        r#"<object id="{index}" type="model" name="{}" partnumber="{}"><mesh><vertices>"#,
        xml(&format!("{}__{}", part.name, item.unit)),
        item.unit
    )
    .map_err(|_| Error::Interrupted)?;
    for t in &mesh.triangles {
        let mut face = [0; 3];
        for (n, point) in t.iter().enumerate() {
            let id = point.map(|x| if x == 0.0 { 0 } else { x.to_bits() });
            let next = ids.len();
            if !ids.contains_key(&id) {
                let [x, y, z] = xyz(mesh, point, item);
                write!(out, r#"<vertex x="{x:.6}" y="{y:.6}" z="{z:.6}"/>"#)
                    .map_err(|_| Error::Interrupted)?;
            }
            face[n] = *ids.entry(id).or_insert(next);
        }
        let [a, b, c] = face;
        write!(faces, r#"<triangle v1="{a}" v2="{b}" v3="{c}"/>"#)
            .map_err(|_| Error::Interrupted)?;
        require(
            out.len() + faces.len() < LIMIT / 2,
            "The plate is too large. Split it into smaller plates.",
        )?
    }
    out.push_str("</vertices><triangles>");
    out.push_str(&faces);
    out.push_str("</triangles></mesh></object>");
    Ok(())
}
pub fn plate_file(plate: &Plate, build: &Build, files: &Blobs) -> Result<Vec<u8>> {
    let model = plate_model(plate, build, files)?;
    let types = r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="model" ContentType="application/vnd.ms-package.3dmanufacturing-3dmodel+xml"/></Types>"#;
    let rels = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Target="/3D/3dmodel.model" Id="r" Type="http://schemas.microsoft.com/3dmanufacturing/2013/01/3dmodel"/></Relationships>"#;
    archive_xml(&[
        ("[Content_Types].xml", types),
        ("_rels/.rels", rels),
        ("3D/3dmodel.model", &model),
    ])
}

fn plate_model(plate: &Plate, build: &Build, files: &Blobs) -> Result<String> {
    require(!plate.items.is_empty(), "Add copies to this plate first.")?;
    let plan = build.accepted()?;
    let parts: Map<_> = plan.parts.iter().map(|a| (a.key.clone(), a)).collect();
    let units: Map<_> = build
        .pieces
        .iter()
        .map(|a| (a.id.clone(), parts[&a.part]))
        .collect();
    let mut model = String::from(
        r#"<?xml version="1.0" encoding="UTF-8"?><model unit="millimeter" xml:lang="en-US" xmlns="http://schemas.microsoft.com/3dmanufacturing/core/2015/02"><resources>"#,
    );
    let mut list = String::new();
    let mut last: Option<(&str, Mesh)> = None;
    for (i, item) in plate.items.iter().enumerate() {
        let part = units
            .get(&item.unit)
            .ok_or_else(|| Error::Conflict("This copy no longer belongs to the plan.".into()))?;
        if last.as_ref().is_none_or(|(k, _)| *k != part.hash) {
            last = Some((
                &part.hash,
                Mesh::stl(files.get(&part.hash).ok_or(Error::Interrupted)?)?,
            ));
        }
        let index = i + 1;
        model_object(
            &last.as_ref().ok_or(Error::Interrupted)?.1,
            index,
            part,
            item,
            &mut model,
        )?;
        write!(
            list,
            r#"<item objectid="{index}" partnumber="{}"/>"#,
            item.unit
        )
        .map_err(|_| Error::Interrupted)?;
    }
    model.push_str("</resources><build>");
    model.push_str(&list);
    model.push_str("</build></model>");
    Ok(model)
}

fn spreadsheet(rows: &[Vec<String>], xlsx: bool) -> Result<Vec<u8>> {
    if !xlsx {
        let mut out = csv::WriterBuilder::new()
            .terminator(csv::Terminator::CRLF)
            .from_writer(vec![]);
        for row in rows {
            out.write_record(row.iter().map(|v| {
                if v.trim_start().starts_with(['=', '+', '-', '@']) {
                    format!("'{v}")
                } else {
                    v.clone()
                }
            }))
            .map_err(|_| Error::Interrupted)?
        }
        return out.into_inner().map_err(|_| Error::Interrupted);
    }
    let types = r#"<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/><Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/></Types>"#;
    let root = r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#;
    let book = r#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Copies" sheetId="1" r:id="rId1"/></sheets></workbook>"#;
    let refs = r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#;
    let mut sheet = String::from(
        r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><cols><col min="1" max="12" width="24" customWidth="1"/></cols><sheetData>"#,
    );
    for (i, row) in rows.iter().enumerate() {
        sheet.push_str("<row>");
        for (j, v) in row.iter().enumerate() {
            let col = (b'A' + j as u8) as char;
            write!(
                sheet,
                r#"<c r="{col}{}" t="inlineStr"><is><t xml:space="preserve">{}</t></is></c>"#,
                i + 1,
                xml(v)
            )
            .map_err(|_| Error::Interrupted)?;
        }
        sheet.push_str("</row>");
    }
    sheet.push_str("</sheetData></worksheet>");
    archive_xml(&[
        ("[Content_Types].xml", types),
        ("_rels/.rels", root),
        ("xl/workbook.xml", book),
        ("xl/_rels/workbook.xml.rels", refs),
        ("xl/worksheets/sheet1.xml", &sheet),
    ])
}

// A small orthographic depth buffer keeps checklists usable without a browser connection.
fn thumbnail(mesh: &Mesh) -> Result<String> {
    const SIZE: usize = 96;
    let [w, d, h] = mesh.dimensions();
    let scale = 86.0 / (w + d + h).max(0.01);
    let mut rgba = vec![0u8; SIZE * SIZE * 4];
    let mut depth = vec![f64::NEG_INFINITY; SIZE * SIZE];
    let project = |point: [f32; 3]| {
        let [x, y, z]: [f64; 3] =
            std::array::from_fn(|i| f64::from(point[i] - (mesh.min[i] + mesh.max[i]) / 2.));
        [
            (x - y) * scale + 48.,
            ((x + y) * 0.5 - z) * scale + 48.,
            x + y + z,
        ]
    };
    for triangle in &mesh.triangles {
        let [[x, y, z], [a, b, c], [d, e, f]] = triangle.map(project);
        let det = (a - x) * (e - y) - (d - x) * (b - y);
        if det.abs() < 1e-10 {
            continue;
        }
        for yy in y.min(b).min(e).floor().max(0.) as usize
            ..=(y.max(b).max(e).ceil() as usize).min(SIZE - 1)
        {
            for xx in x.min(a).min(d).floor().max(0.) as usize
                ..=(x.max(a).max(d).ceil() as usize).min(SIZE - 1)
            {
                let u = ((xx as f64 - x) * (e - y) - (yy as f64 - y) * (d - x)) / det;
                let v = ((yy as f64 - y) * (a - x) - (xx as f64 - x) * (b - y)) / det;
                if u < 0. || v < 0. || u + v > 1. {
                    continue;
                }
                let z = z + u * (c - z) + v * (f - z);
                let i = yy * SIZE + xx;
                if z > depth[i] {
                    let light = (125. + z * scale).clamp(36., 200.) as u8;
                    depth[i] = z;
                    rgba[4 * i..4 * i + 4].copy_from_slice(&[light / 2, light, light + 42, 255])
                }
            }
        }
    }
    let mut png = vec![];
    let mut enc = png::Encoder::new(&mut png, SIZE as u32, SIZE as u32);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header()
        .map_err(|_| Error::Interrupted)?
        .write_image_data(&rgba)
        .map_err(|_| Error::Interrupted)?;
    Ok(STANDARD.encode(png))
}

#[derive(Default, Deserialize, Clone)]
#[serde(default, deny_unknown_fields)]
pub struct Options {
    pub version: u64,
    pub units: Vec<Id>,
    pub remaining: bool,
    pub group: String,
    pub filename: Option<crate::grouping::Filter>,
    pub plate: Option<Id>,
}
pub struct Output {
    pub file: &'static str,
    pub mime: &'static str,
    pub bytes: Vec<u8>,
}
fn checklist(p: &Plan, records: &[(&Part, &Piece)], files: &Blobs) -> Result<Vec<u8>> {
    let mut page = format!(
        r#"<!DOCTYPE html><html lang="en"><meta charset="utf-8"><meta name="viewport" content="width=device-width"><title>{}</title>
    <style>body{{max-width:800px;margin:24px auto;font:16px/1.55 sans-serif;color:#172237}}article{{padding:8px;border-top:1px solid #b7bcc5;break-inside:avoid}}img{{height:58px;vertical-align:middle}}label{{display:inline-block;margin:5px}}input{{width:17px;height:17px}}small{{display:block;color:#47516b;overflow-wrap:anywhere}} @media print{{body{{font-size:12px}}article{{break-inside:avoid}}}}</style><h1>{}</h1><p>{} copies · Personal checklist. Record final inspection in Print Partner.</p>"#,
        xml(&p.name),
        xml(&p.name),
        records.len()
    );
    let mut used = 0;
    for chunk in records.chunk_by(|(p, _), (q, _)| p.key == q.key) {
        let part = chunk[0].0;
        page.push_str("<article>");
        if used < 8 * 1024 * 1024 {
            let picture = thumbnail(&Mesh::stl(
                files.get(&part.hash).ok_or(Error::Interrupted)?,
            )?)?;
            used += picture.len();
            if used <= 8 * 1024 * 1024 {
                page.push_str(&format!(
                    r#"<img alt="" src="data:image/png;base64,{picture}"> "#
                ))
            }
        }
        page.push_str(&format!(
            "<strong>{}</strong> · {} {}<small>{} · {}</small>",
            xml(&part.name),
            xml(&part.material),
            part.color,
            xml(&part.role),
            xml(&part.path)
        ));
        for (_, u) in chunk {
            let checked = if u.mark.verified() { "checked" } else { "" };
            page.push_str(&format!(
                r#"<label title="{}"><input type="checkbox" {checked}> #{} {:?}</label>"#,
                u.id, u.number, u.mark
            ))
        }
        page.push_str("</article>")
    }
    if used > 8 * 1024 * 1024 {
        page.push_str("<p>Some thumbnails omitted to keep images within 8 MiB. All selected copies are listed.</p>")
    }
    page.push_str("</html>");
    Ok(page.into_bytes())
}
pub(crate) fn subset<'a>(b: &'a Build, opt: &Options) -> Result<Vec<(&'a Part, &'a Piece)>> {
    let set: BTreeSet<_> = opt.units.iter().collect();
    require(set.len() == opt.units.len(), "A copy was requested twice.")?;
    let parts: Map<_> = b
        .accepted()?
        .parts
        .iter()
        .map(|a| (a.key.clone(), a))
        .collect();
    let result: Vec<_> = b
        .pieces
        .iter()
        .filter(|u| {
            (set.is_empty() || set.contains(&u.id)) && (!opt.remaining || !u.mark.verified())
        })
        .map(|u| (parts[&u.part], u))
        .collect();
    require(
        !result.is_empty() && (set.is_empty() || result.len() == set.len()),
        "Choose current copies within this export scope.",
    )?;
    Ok(result)
}
type Selection<'a> = (Vec<(&'a Part, &'a Piece)>, Map<String>);
fn select_export<'a>(b: &'a Build, opt: &Options, kind: &str) -> Result<Selection<'a>> {
    let mut records = subset(b, opt)?;
    let mut folders = Map::new();
    if let Some(f) = &opt.filename {
        require(
            matches!(kind, "stl" | "manifest"),
            "Filename rules apply to STL files and manifests.",
        )?;
        let keys = records.iter().map(|(p, _)| p.key.as_str()).collect();
        folders = f.folders(b.accepted()?, &keys)?;
        records.retain(|(part, _)| folders.contains_key(&part.key));
    }
    Ok((records, folders))
}
fn selected_plate<'a>(b: &'a Build, opt: &Options) -> Result<&'a Plate> {
    b.production
        .plates
        .iter()
        .find(|p| Some(&p.id) == opt.plate.as_ref())
        .ok_or_else(|| Error::Missing("Select a current plate.".into()))
}

pub fn collect(db: &Store, k: &str, opt: &Options, kind: &str) -> Result<Blobs> {
    let state = db.read();
    ensure(
        state.version == opt.version,
        "The workshop changed. Review your selection.",
    )?;
    let b = state.build(k)?;
    let mut files = Blobs::new();
    let mut size = 0;
    if !matches!(kind, "csv" | "xlsx" | "manifest") {
        let chosen = if matches!(kind, "plate" | "plate-model") {
            Some(
                selected_plate(b, opt)?
                    .items
                    .iter()
                    .map(|i| i.unit.as_str())
                    .collect::<BTreeSet<_>>(),
            )
        } else {
            None
        };
        for (part, piece) in select_export(b, opt, kind)?.0 {
            if chosen
                .as_ref()
                .is_some_and(|ids| !ids.contains(piece.id.as_str()))
            {
                continue;
            }
            if !files.contains_key(&part.hash) {
                let value = db.file(&part.hash)?;
                size += value.len();
                require(size <= LIMIT, "Use smaller groups for this download.")?;
                files.insert(part.hash.clone(), value);
            }
        }
    }
    Ok(files)
}
pub fn generate(b: &Build, opt: &Options, kind: &str, files: &Blobs) -> Result<Output> {
    let p = b.accepted()?;
    let rev = &b.revisions.last().ok_or(Error::Interrupted)?.id;
    let (records, folders) = select_export(b, opt, kind)?;
    let out = |file, mime, bytes| Ok(Output { file, mime, bytes });
    let zip = "application/zip";
    match kind {
        "checklist" => out(
            "checklist.html",
            "text/html; charset=utf-8",
            checklist(p, &records, files)?,
        ),
        "csv" | "xlsx" => {
            let mut rows = vec![
                [
                    "Part", "Copy", "ID", "Status", "Role", "Material", "Color", "Spool", "Grams",
                    "Minutes", "Path", "Revision",
                ]
                .map(String::from)
                .to_vec(),
            ];
            for (a, u) in records {
                rows.push(vec![
                    a.name.clone(),
                    u.number.to_string(),
                    u.id.clone(),
                    format!("{:?}", u.mark),
                    a.role.clone(),
                    a.material.clone(),
                    a.color.clone(),
                    a.spool.clone().unwrap_or_default(),
                    a.grams.map(|g| g.to_string()).unwrap_or_default(),
                    a.minutes.map(|m| m.to_string()).unwrap_or_default(),
                    a.path.clone(),
                    rev.clone(),
                ])
            }
            if kind == "csv" {
                out(
                    "copies.csv",
                    "text/csv; charset=utf-8",
                    spreadsheet(&rows, false)?,
                )
            } else {
                out(
                    "copies.xlsx",
                    "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
                    spreadsheet(&rows, true)?,
                )
            }
        }
        "plate" => out(
            "plate.3mf",
            "model/3mf",
            plate_file(selected_plate(b, opt)?, b, files)?,
        ),
        "plate-model" => {
            let model = plate_model(selected_plate(b, opt)?, b, files)?;
            require(
                model.len() <= 12 * 1024 * 1024,
                "This plate exceeds the 3D preview limit. View its 3MF in your slicer.",
            )?;
            out("plate.model", "application/xml", model.into_bytes())
        }
        "plates" => {
            let mut data = Blobs::new();
            let mut plates = Vec::new();
            let mut size = 0;
            for (i, plate) in b
                .production
                .plates
                .iter()
                .enumerate()
                .filter(|(_, p)| !p.items.is_empty())
            {
                let body = plate_file(plate, b, files)?;
                size += body.len();
                require(size <= LIMIT, "Download these plates separately.")?;
                let name = format!("plates/{:04}.3mf", i + 1);
                plates.push(json!({"path":name,"sha256":hash(&body),"plate":plate}));
                data.insert(name, body);
            }
            require(!plates.is_empty(), "Arrange a plate first.")?;
            data.insert(
                "manifest.json".into(),
                serde_json::to_vec_pretty(
                    &json!({"plan":rev,"layout":b.production.revision,"plates":plates}),
                )?,
            );
            out("plates.zip", zip, archive(data)?)
        }
        "kit" => {
            let mut counts = Map::<u32>::new();
            for (part, _) in records {
                *counts.entry(part.key.clone()).or_default() += 1
            }
            let mut data = Blobs::new();
            let mut names = Map::new();
            let mut rules = vec![];
            let mut size = 0;
            for (i, a) in p.parts.iter().enumerate() {
                let Some(n) = counts.get(&a.key) else {
                    continue;
                };
                let path = format!("models/{:04}-{}.stl", i + 1, slug(&a.name));
                let bytes = files.get(&a.hash).ok_or(Error::Interrupted)?;
                size += bytes.len();
                require(size <= LIMIT, "Choose fewer models.")?;
                data.insert(path.clone(), bytes.clone());
                rules.push(json!({"match":path,"name":a.name,"slot":a.slot,"quantity":n,"role":a.role,"color":a.color,"material":a.material,"orientation":a.orientation,"grams":a.grams,"minutes":a.minutes}));
                names.insert(a.key.clone(), path);
            }
            let phases:Vec<_>=b.steps.iter().map(|s|json!({"id":s.id,"name":s.name,"section":s.section,"after":s.after,"parts":s.parts.iter().filter_map(|k|names.get(k)).collect::<Vec<_>>()})).collect();
            let meta = serde_json::to_vec(
                &json!({"kit":p.kit,"size":p.size,"variant":p.variant,"options":p.options,"rules":rules,"phases":phases}),
            )?;
            require(
                meta.len() <= 1024 * 1024 && size + meta.len() <= LIMIT,
                "This kit exceeds the manifest or archive limit.",
            )?;
            data.insert("kit.json".to_string(), meta);
            out("kit.zip", zip, archive(data)?)
        }
        "stl" | "manifest" => {
            let mut paths = Map::new();
            let mut units = Vec::<Value>::new();
            let mut size = 0;
            for (i, (part, u)) in records.into_iter().enumerate() {
                let folder = if let Some(folder) = folders.get(&part.key) {
                    folder.clone()
                } else {
                    match opt.group.as_str() {
                        "source" => slug(&part.source),
                        "part" => slug(&part.name),
                        "material" => slug(&part.material),
                        "color" => slug(&part.color),
                        "flat" => "Models".into(),
                        _ => slug(&part.role),
                    }
                };
                let path = format!("{folder}/{:05}_{}__{}.stl", i + 1, slug(&part.name), u.id);
                units.push(json!({"path":path,"unit":u.id,"part":part.key,"copy":u.number,"sha256":part.hash}));
                if kind == "stl" {
                    let bytes = files.get(&part.hash).ok_or(Error::Interrupted)?;
                    size += bytes.len();
                    require(
                        size <= LIMIT && i < 9999,
                        "Select fewer copies for this ZIP.",
                    )?;
                    paths.insert(path, part.hash.as_str());
                }
            }
            let manifest = serde_json::to_vec_pretty(
                &json!({"plan":rev,"name":p.name,"layers":p.layers,"parts":p.parts,"units":units}),
            )?;
            if kind == "manifest" {
                return out("manifest.json", "application/json", manifest);
            }
            out("models.zip", zip, model_pack(paths, files, &manifest)?)
        }
        _ => Err(Error::Invalid("Choose a supported export format.".into())),
    }
}
pub async fn export(
    App(host): App<Host>,
    h: HeaderMap,
    Path((build, kind)): Path<(Id, String)>,
    Json(opt): Json<Options>,
) -> Result<Response> {
    host.reader(&h)?;
    tokio::task::spawn_blocking(move || {
        let (state, files) = {
            let db = host.store()?;
            (db.read(), collect(&db, &build, &opt, &kind)?)
        };
        let result = generate(state.build(&build)?, &opt, &kind, &files)?;
        Ok(download(result.file, result.mime, result.bytes))
    })
    .await
    .map_err(|_| Error::Interrupted)?
}

pub async fn knowledge(
    App(host): App<Host>,
    h: HeaderMap,
    Path((source, version)): Path<(Id, Id)>,
) -> Result<Response> {
    host.reader(&h)?;
    tokio::task::spawn_blocking(move || {
        let s = host.store()?.read();
        let rev = s.version(&source, &version)?;
        let mut data = Blobs::new();
        let mut bytes = 0;
        let mut entries = vec![];
        for f in rev
            .files
            .iter()
            .filter(|f| matches!(f.kind.as_str(), "document" | "manifest"))
        {
            bytes += f.bytes;
            require(
                bytes <= crate::files::SOURCE_LIMIT - 1024 * 1024 && data.len() < 4999,
                "Choose fewer documents.",
            )?;
            let path = format!("documents/{}", f.path);
            data.insert(path.clone(), host.store()?.file(&f.hash)?);
            entries.push(json!({"path":path,"sha256":f.hash}));
        }
        require(!entries.is_empty(), "No documents in this revision.")?;
        let manifest =
            serde_json::to_vec(&json!({"source":source,"version":version,"files":entries}))?;
        require(
            manifest.len() <= 1024 * 1024,
            "This bundle has too many long file names.",
        )?;
        data.insert("knowledge.pp".into(), manifest);
        host.reader(&h)?;
        Ok(download("documents.zip", "application/zip", archive(data)?))
    })
    .await
    .map_err(|_| Error::Interrupted)?
}
