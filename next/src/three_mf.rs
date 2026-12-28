//! Resolve the build, including repeated instances and local production components.
//! Keep the package itself. Render one printable STL per build item.
use crate::{
    domain::Map,
    error::*,
    files::{self, FILE_LIMIT},
    storage::Blobs,
};
use roxmltree::Node;

type Transform = [f64; 12];
fn bad() -> Error {
    Error::Invalid("Check the 3MF build, object references and transforms.".into())
}
fn number(s: &str) -> Result<f64> {
    s.parse::<f64>()
        .ok()
        .filter(|n| n.is_finite())
        .ok_or_else(bad)
}
fn matrix(node: Node) -> Result<Transform> {
    let values = node
        .attribute("transform")
        .unwrap_or("1 0 0 0 1 0 0 0 1 0 0 0");
    values
        .split_ascii_whitespace()
        .take(13)
        .map(number)
        .collect::<Result<Vec<_>>>()?
        .try_into()
        .map_err(|_| bad())
}
fn apply(m: &Transform, p: [f64; 3], offset: bool) -> [f64; 3] {
    std::array::from_fn(|i| {
        p[0] * m[i] + p[1] * m[3 + i] + p[2] * m[6 + i] + if offset { m[9 + i] } else { 0. }
    })
}
fn compose(a: &Transform, b: &Transform) -> Transform {
    let mut out = [0.; 12];
    for i in (0..12).step_by(3) {
        out[i..i + 3].copy_from_slice(&apply(b, [a[i], a[i + 1], a[i + 2]], i == 9));
    }
    out
}
fn mesh(node: Node, m: &Transform, out: &mut Vec<u8>, left: &mut usize) -> Result<()> {
    let det = m[0] * (m[4] * m[8] - m[5] * m[7]) - m[1] * (m[3] * m[8] - m[5] * m[6])
        + m[2] * (m[3] * m[7] - m[4] * m[6]);
    require(
        det.is_finite() && det != 0.,
        "A 3MF component has a singular transform.",
    )?;
    let mut points = vec![];
    for v in node
        .descendants()
        .filter(|n| n.tag_name().name() == "vertex")
    {
        let coord = |axis| number(v.attribute(axis).ok_or_else(bad)?);
        let p = apply(m, [coord("x")?, coord("y")?, coord("z")?], true);
        require(
            p.iter().all(|v| v.abs() <= 1e6) && points.len() < 6_000_000,
            "3MF vertex out of range.",
        )?;
        points.push(p.map(|v| v as f32));
    }
    let start = out.len();
    for t in node
        .descendants()
        .filter(|n| n.tag_name().name() == "triangle")
    {
        *left = left.checked_sub(50).ok_or_else(bad)?;
        out.extend([0; 12]);
        let indices = if det < 0. {
            ["v1", "v3", "v2"]
        } else {
            ["v1", "v2", "v3"]
        };
        for field in indices {
            let i = t
                .attribute(field)
                .ok_or_else(bad)?
                .parse::<usize>()
                .map_err(|_| bad())?;
            for v in points.get(i).ok_or_else(bad)? {
                out.extend(v.to_le_bytes())
            }
        }
        out.extend([0; 2]);
    }
    require(start < out.len(), "A 3MF mesh contains no triangles.")
}
struct Model<'a> {
    objects: Map<Node<'a, 'a>>,
    scale: f64,
}
struct Reader<'a> {
    models: Map<Model<'a>>,
    left: usize,
    count: usize,
}
impl Reader<'_> {
    fn append(
        &mut self,
        path: &str,
        reference: Node,
        parent: &Transform,
        out: &mut Vec<u8>,
        depth: usize,
    ) -> Result<()> {
        self.count += 1;
        require(
            depth < 64 && self.count <= 50000,
            "3MF component cycle or expansion limit.",
        )?;
        let file = reference
            .attributes()
            .find(|a| a.name() == "path")
            .map(|a| a.value().trim_start_matches('/'))
            .unwrap_or(path);
        let model = self.models.get(file).ok_or_else(bad)?;
        let obj = *model
            .objects
            .get(reference.attribute("objectid").ok_or_else(bad)?)
            .ok_or_else(bad)?;
        let mut local = matrix(reference)?;
        let ratio = model.scale / self.models[path].scale;
        for v in &mut local[..9] {
            *v *= ratio;
        }
        let mat = compose(&local, parent);
        let mut children = obj
            .children()
            .filter(|n| matches!(n.tag_name().name(), "mesh" | "components"));
        let child = children.next().ok_or_else(bad)?;
        require(children.next().is_none(), "Ambiguous 3MF object contents.")?;
        if child.tag_name().name() == "mesh" {
            return mesh(child, &mat, out, &mut self.left);
        }
        let before = out.len();
        for part in child
            .children()
            .filter(|n| n.tag_name().name() == "component")
        {
            self.append(file, part, &mat, out, depth + 1)?;
        }
        require(before < out.len(), "Empty component assembly.")
    }
}

pub fn parts(name: &str, bytes: &[u8]) -> Result<Blobs> {
    let inner = files::unpack(bytes, FILE_LIMIT)?;
    let mut docs = Map::new();
    for (path, content) in &inner {
        if path.to_ascii_lowercase().ends_with(".model") {
            let xml = std::str::from_utf8(content).map_err(|_| bad())?;
            let doc = roxmltree::Document::parse_with_options(
                xml,
                roxmltree::ParsingOptions {
                    nodes_limit: 8_000_000,
                    ..Default::default()
                },
            )
            .map_err(|_| bad())?;
            docs.insert(path.clone(), doc);
        }
    }
    let mut models = Map::new();
    for (path, doc) in &docs {
        let scale = match doc.root_element().attribute("unit").unwrap_or("millimeter") {
            "millimeter" => 1.,
            "micron" => 0.001,
            "centimeter" => 10.,
            "inch" => 25.4,
            "foot" => 304.8,
            "meter" => 1000.,
            _ => return Err(bad()),
        };
        let mut objects = Map::new();
        for o in doc
            .descendants()
            .filter(|n| n.tag_name().name() == "object")
        {
            require(
                objects
                    .insert(o.attribute("id").ok_or_else(bad)?.into(), o)
                    .is_none(),
                "Duplicate 3MF object.",
            )?;
        }
        models.insert(path.clone(), Model { scale, objects });
    }
    let mut reader = Reader {
        models,
        left: FILE_LIMIT as usize,
        count: 0,
    };
    let mut output = Map::new();
    let start = if let Some(rels) = inner.get("_rels/.rels") {
        let rels = roxmltree::Document::parse(std::str::from_utf8(rels).map_err(|_| bad())?)
            .map_err(|_| bad())?;
        let mut roots = rels.descendants().filter(|n| {
            n.tag_name().name() == "Relationship"
                && n.attribute("Type").is_some_and(|t| t.ends_with("/3dmodel"))
        });
        let root = roots.next().ok_or_else(bad)?;
        require(
            roots.next().is_none() && root.attribute("TargetMode") != Some("External"),
            "Choose a 3MF with a single local start model.",
        )?;
        root.attribute("Target")
            .ok_or_else(bad)?
            .trim_start_matches('/')
            .to_owned()
    } else if docs.contains_key("3D/3dmodel.model") {
        "3D/3dmodel.model".to_owned()
    } else {
        require(docs.len() == 1, "Missing 3MF start model.")?;
        docs.keys().next().ok_or_else(bad)?.clone()
    };
    {
        let (index, (path, doc)) = docs
            .iter()
            .enumerate()
            .find(|(_, (k, _))| **k == start)
            .ok_or_else(bad)?;
        let s = reader.models[path].scale;
        for (i, item) in doc
            .descendants()
            .filter(|n| {
                n.tag_name().name() == "item"
                    && n.parent_element()
                        .is_some_and(|p| p.tag_name().name() == "build")
            })
            .enumerate()
        {
            if matches!(item.attribute("printable"), Some("0" | "false")) {
                continue;
            }
            require(output.len() < 5000, "Too many items in a 3MF build.")?;
            let mut data = vec![0; 84];
            reader.append(
                path,
                item,
                &[s, 0., 0., 0., s, 0., 0., 0., s, 0., 0., 0.],
                &mut data,
                0,
            )?;
            let n = ((data.len() - 84) / 50) as u32;
            data[80..84].copy_from_slice(&n.to_le_bytes());
            let object = item
                .attribute("objectid")
                .and_then(|id| reader.models[path].objects.get(id));
            let mut title = object
                .and_then(|n| n.attribute("name"))
                .unwrap_or("")
                .trim()
                .chars()
                .map(|c| {
                    if c.is_alphanumeric() || " ()[]-_".contains(c) {
                        c
                    } else {
                        ' '
                    }
                })
                .collect::<String>();
            title.truncate(title.floor_char_boundary(title.len().min(112)));
            let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
            let file = if title.is_empty() {
                format!("mesh-{}-{}", index + 1, i + 1)
            } else {
                format!("{title} (item {})", i + 1)
            };
            output.insert(format!("{name}.parts/{file}.stl"), data);
        }
    }
    require(!output.is_empty(), "The 3MF has no printable build items.")?;
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn foreign_parts_use_their_own_units_and_only_the_start_build_runs() {
        let rels=br#"<Relationships><Relationship Type="http://schemas.microsoft.com/3dmanufacturing/2013/01/3dmodel" Target="/3D/top.model"/></Relationships>"#;
        let top=br#"<model xmlns:p="production"><resources><object id="2"><components><component p:path="/3D/sub.model" objectid="1" transform="1 0 0 0 1 0 0 0 1 5 0 0"/></components></object></resources><build><item objectid="2"/></build></model>"#;
        let sub=br#"<model unit="inch"><resources><object id="1"><mesh><vertices><vertex x="0" y="0" z="0"/><vertex x="1" y="0" z="0"/><vertex x="0" y="1" z="0"/></vertices><triangles><triangle v1="0" v2="1" v3="2"/></triangles></mesh></object></resources><build><item objectid="1"/></build></model>"#;
        let bytes = files::archive(Map::from([
            ("_rels/.rels".into(), rels.to_vec()),
            ("3D/top.model".into(), top.to_vec()),
            ("3D/sub.model".into(), sub.to_vec()),
        ]))
        .unwrap();
        let parts = parts("part.3mf", &bytes).unwrap();
        assert_eq!(parts.len(), 1);
        let m = files::Mesh::stl(parts.values().next().unwrap()).unwrap();
        assert!((m.dimensions()[0] - 25.4).abs() < 0.00001);
        assert_eq!(m.min[0], 5.);
    }
    #[test]
    fn github_archive_keeps_named_build_instances_and_their_original() {
        let xml=br#"<model><resources><object name="Lock / pin" id="1"><mesh><vertices><vertex x="0" y="0" z="0"/><vertex x="3" y="0" z="0"/><vertex x="0" y="2" z="0"/></vertices><triangles><triangle v1="0" v2="1" v3="2"/></triangles></mesh></object></resources><build><item objectid="1"/><item objectid="1" transform="2 0 0 0 1 0 0 0 1 0 0 0"/></build></model>"#;
        let package =
            files::archive(Map::from([("3D/3dmodel.model".into(), xml.to_vec())])).unwrap();
        let root =
            files::archive(Map::from([("kit-rev1/kit.3mf".into(), package.clone())])).unwrap();
        let (assets, blobs) = crate::sources::snapshot(&root).unwrap();
        assert_eq!(assets.len(), 3);
        assert_eq!(blobs[&assets[0].hash], package);
        assert_eq!(assets[1].path, "kit.3mf.parts/Lock pin (item 1).stl");
        assert_eq!(assets[1].dimensions, Some([3., 2., 0.]));
        assert_eq!(assets[2].dimensions, Some([6., 2., 0.]));
    }
    #[test]
    fn repeated_transformed_items_and_cycle_refusal() {
        let build = r#"<model unit="centimeter"><resources><object id="1"><mesh><vertices><vertex x="0" y="0" z="0"/><vertex x="3" y="0" z="0"/><vertex x="0" y="2" z="0"/></vertices><triangles><triangle v1="0" v2="1" v3="2"/></triangles></mesh></object>
        <object id="2"><components><component objectid="1" transform="1 0 0 0 1 0 0 0 1 2 0 0"/></components></object></resources><build>
        <item objectid="2" transform="0 1 0 -1 0 0 0 0 1 4 0 0"/><item objectid="1"/><item printable="false" objectid="1"/></build></model>"#;
        let pack = |xml: &str| {
            files::archive(Map::from([(
                "3D/3dmodel.model".into(),
                xml.as_bytes().to_vec(),
            )]))
            .unwrap()
        };
        let transformed = parts("rail.3mf", &pack(build)).unwrap();
        assert_eq!(transformed.len(), 2);
        let mesh = files::Mesh::stl(&transformed["rail.3mf.parts/mesh-1-1.stl"]).unwrap();
        assert_eq!(mesh.min, [20., 20., 0.]);
        assert_eq!(mesh.max, [40., 50., 0.]);
        assert!(
            parts(
                "loop.3mf",
                &pack(&build.replace("component objectid=\"1\"", "component objectid=\"2\""))
            )
            .is_err()
        );
    }
}
