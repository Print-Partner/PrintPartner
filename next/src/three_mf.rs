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
        let mat = compose(&matrix(reference)?, parent);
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
    for (index, (path, doc)) in docs.iter().enumerate() {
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
            output.insert(
                format!("{name}.parts/mesh-{}-{}.stl", index + 1, i + 1),
                data,
            );
        }
    }
    require(!output.is_empty(), "The 3MF has no printable build items.")?;
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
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
