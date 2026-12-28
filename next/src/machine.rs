use crate::{error::*, web::Host};
use axum::{
    Json,
    extract::{Path, State as App},
    http::HeaderMap,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
type Number = u64;
#[derive(Debug, Serialize, Deserialize, PartialEq)]
pub struct Node {
    pub name: String,
    pub product_id: String,
    pub instance: Option<String>,
    pub depth: usize,
}

fn invalid() -> Error {
    Error::Invalid(
        "The STEP assembly is incomplete or has an unsupported product structure.".into(),
    )
}
fn entity(s: &str) -> Result<Number> {
    s.trim()
        .strip_prefix('#')
        .ok_or_else(invalid)?
        .parse()
        .map_err(|_| invalid())
}
fn label(s: &str) -> Result<String> {
    let v = s.trim();
    if v == "$" || v == "*" {
        return Ok(String::new());
    }
    let out = v
        .strip_prefix('\'')
        .and_then(|v| v.strip_suffix('\''))
        .ok_or_else(invalid)?
        .replace("''", "'");
    require(out.len() < 65536, "A product name is too long.")?;
    Ok(out)
}
fn fields(s: &str) -> Vec<&str> {
    let mut quoted = false;
    let mut depth = 0;
    s.split(|c| match c {
        '\'' => {
            quoted = !quoted;
            false
        }
        '(' if !quoted => {
            depth += 1;
            false
        }
        ')' if !quoted => {
            depth -= 1;
            false
        }
        ',' => !quoted && depth == 0,
        _ => false,
    })
    .collect()
}
pub fn tree(raw: &[u8]) -> Result<Vec<Node>> {
    let s = std::str::from_utf8(raw).map_err(|_| invalid())?;
    require(
        s.contains("ISO-10303-21;") && s.contains("END-ISO-10303-21;"),
        "Choose a complete ISO 10303-21 exchange file.",
    )?;
    let mut source = String::with_capacity(s.len());
    let mut quoted = false;
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c == '/' && !quoted && it.next_if_eq(&'*').is_some() {
            loop {
                let ch = it.next().ok_or_else(invalid)?;
                if ch == '*' && it.next_if_eq(&'/').is_some() {
                    break;
                }
            }
            source.push(' ');
        } else {
            if c == '\'' {
                quoted = !quoted;
            }
            source.push(c);
        }
    }
    let s = source.as_str();
    let mut products = BTreeMap::new();
    let mut formations = BTreeMap::new();
    let mut definitions = BTreeMap::new();
    let mut occurrences = BTreeMap::new();
    let mut kept = BTreeSet::new();
    let mut bytes = 0;
    let mut quoted = false;
    for chunk in s.split(|c| {
        if c == '\'' {
            quoted = !quoted
        }
        c == ';' && !quoted
    }) {
        let Some((_, chunk)) = chunk.split_once('#') else {
            continue;
        };
        let Some((num, body)) = chunk.split_once('=') else {
            continue;
        };
        let Some((name, args)) = body.split_once('(') else {
            continue;
        };
        let name = name.trim();
        if !matches!(
            name,
            "PRODUCT"
                | "PRODUCT_DEFINITION"
                | "PRODUCT_DEFINITION_FORMATION"
                | "PRODUCT_DEFINITION_FORMATION_WITH_SPECIFIED_SOURCE"
                | "NEXT_ASSEMBLY_USAGE_OCCURRENCE"
                | "ASSEMBLY_COMPONENT_USAGE"
        ) {
            continue;
        }
        let id = num.trim().parse::<Number>().map_err(|_| invalid())?;
        bytes += body.len();
        require(
            kept.insert(id) && kept.len() <= 400000 && bytes <= 16 * 1024 * 1024,
            "The STEP structure is too large or repeats an identity.",
        )?;
        let columns = fields(args.trim_end().strip_suffix(')').ok_or_else(invalid)?);
        let arg = |i: usize| columns.get(i).copied().ok_or_else(invalid);
        match name {
            "PRODUCT" => {
                products.insert(id, (label(arg(0)?)?, label(arg(1)?)?));
            }
            "PRODUCT_DEFINITION" => {
                definitions.insert(id, entity(arg(2)?)?);
            }
            "PRODUCT_DEFINITION_FORMATION"
            | "PRODUCT_DEFINITION_FORMATION_WITH_SPECIFIED_SOURCE" => {
                formations.insert(id, entity(arg(2)?)?);
            }
            _ => {
                let mut note = label(arg(1)?)?;
                if note.is_empty() {
                    note = label(arg(0)?)?
                }
                occurrences.insert(id, (entity(arg(3)?)?, entity(arg(4)?)?, note));
            }
        }
    }
    require(
        !definitions.is_empty(),
        "This file has no product definitions.",
    )?;
    let mut children = BTreeMap::<_, Vec<_>>::new();
    let mut roots: BTreeSet<_> = definitions.keys().copied().collect();
    for (parent, child, instance) in occurrences.values() {
        require(
            definitions.contains_key(parent) && definitions.contains_key(child),
            "A STEP occurrence refers to an absent product.",
        )?;
        roots.remove(child);
        children
            .entry(*parent)
            .or_default()
            .push((*child, instance));
    }
    let mut todo: Vec<_> = roots.iter().rev().map(|n| (*n, None, 0)).collect();
    let mut path = vec![];
    let mut seen = BTreeSet::new();
    let mut output = vec![];
    let mut text_bytes = 0;
    while let Some((number, instance, depth)) = todo.pop() {
        path.truncate(depth);
        require(
            !path.contains(&number),
            "The STEP assembly contains a cycle.",
        )?;
        require(
            output.len() < 100000 && depth < 60,
            "The expanded assembly exceeds 100,000 occurrences or 60 levels.",
        )?;
        seen.insert(number);
        path.push(number);
        let product = formations
            .get(&definitions[&number])
            .and_then(|n| products.get(n))
            .ok_or_else(invalid)?;
        let name = if product.1.is_empty() {
            &product.0
        } else {
            &product.1
        };
        let instance: Option<&String> = instance;
        text_bytes += name.len() + product.0.len() + instance.map_or(0, |s| s.len());
        require(
            text_bytes <= 32 * 1024 * 1024,
            "The expanded assembly has too much product text.",
        )?;
        output.push(Node {
            product_id: product.0.clone(),
            name: name.clone(),
            depth,
            instance: instance.cloned(),
        });
        if let Some(list) = children.get(&number) {
            require(
                list.len() + todo.len() + output.len() <= 100000,
                "The expanded assembly is too large.",
            )?;
            todo.extend(list.iter().rev().map(|(c, s)| (*c, Some(*s), depth + 1)))
        }
    }
    require(
        seen.len() == definitions.len(),
        "The STEP assembly contains a cycle.",
    )?;
    Ok(output)
}

pub async fn display(
    App(host): App<Host>,
    h: HeaderMap,
    Path(digest): Path<String>,
) -> Result<Json<Vec<Node>>> {
    host.reader(&h)?;
    let state = host.store()?.read();
    require(
        state
            .sources
            .values()
            .flat_map(|s| &s.versions)
            .flat_map(|v| &v.files)
            .any(|file| file.hash == digest && file.kind == "step"),
        "Choose a STEP source file.",
    )?;
    tokio::task::spawn_blocking(move || {
        let key = format!("assembly/v1/{digest}");
        if let Some(cached) = host.store()?.private(&key)? {
            return Ok(Json(serde_json::from_str(&cached)?));
        }
        let raw = host.store()?.file(&digest)?;
        let list = tree(&raw)?;
        host.store()?
            .set_private(&key, &serde_json::to_string(&list)?)?;
        Ok(Json(list))
    })
    .await
    .map_err(|_| Error::Interrupted)?
}
#[test]
fn nested_occurrences_repeated_subassemblies_and_cycles() {
    let text="ISO-10303-21;DATA; /* Maker's drawing; #1=PRODUCT('Ignore',0); */
    #1=PRODUCT('A','Printer',$,());#2=PRODUCT('B','Bracket, left',$,());#3=PRODUCT('C','Bolt',$,());
    #4=PRODUCT_DEFINITION_FORMATION('','',#1);#5=PRODUCT_DEFINITION_FORMATION('','',#2);#6=PRODUCT_DEFINITION_FORMATION('','',#3);
    #7=PRODUCT_DEFINITION('','',#4,#20);#8=PRODUCT_DEFINITION('','',#5,#20);#9=PRODUCT_DEFINITION('','',#6,#20);
    #11=NEXT_ASSEMBLY_USAGE_OCCURRENCE('i','L',$,#7,#8,$);#12=NEXT_ASSEMBLY_USAGE_OCCURRENCE('j','R',$,#7,#8,$);
    #13=NEXT_ASSEMBLY_USAGE_OCCURRENCE('fastener','',$,#8,#9,$);ENDSEC;END-ISO-10303-21;";
    let nodes = tree(text.as_bytes()).unwrap();
    assert_eq!(
        nodes
            .iter()
            .map(|x| (x.depth, x.name.as_str()))
            .collect::<Vec<_>>(),
        [
            (0, "Printer"),
            (1, "Bracket, left"),
            (2, "Bolt"),
            (1, "Bracket, left"),
            (2, "Bolt")
        ]
    );
    assert_eq!(nodes[2].instance.as_deref(), Some("fastener"));
    assert!(tree(text.replace("#7,#8", "#9,#8").as_bytes()).is_err())
}

use crate::web::download;
use rusqlite::OptionalExtension;
use std::{fs, process::Stdio};

fn cached(host: &Host, k: &str, kind: &str) -> Result<Option<Vec<u8>>> {
    let sql = if kind == "glb" {
        "SELECT glb FROM preview WHERE id=?"
    } else {
        "SELECT stl FROM preview WHERE id=?"
    };
    Ok(host
        .store()?
        .db
        .query_row(sql, [k], |r| r.get(0))
        .optional()?)
}
// DRAW sees a constant program, one input file and no network or workshop mount.
async fn generate(prefix: &std::path::Path, input: Vec<u8>) -> Result<(Vec<u8>, Vec<u8>)> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    tokio::fs::write(root.join("input.step"), input).await?;
    let mut cmd = tokio::process::Command::new("/usr/bin/bwrap");
    cmd.env_clear().args(["--unshare-all","--die-with-parent","--new-session","--ro-bind","/usr","/usr","--symlink","usr/bin","/bin","--symlink","usr/lib","/lib","--symlink","usr/lib","/lib64","--ro-bind"]).arg(prefix)
        .args(["/opt/occt","--tmpfs","/tmp","--dev","/dev","--proc","/proc","--bind"]).arg(root)
        .args(["/work","--chdir","/work","--setenv","HOME","/work","--setenv","LD_LIBRARY_PATH","/opt/occt/lib",
            "--setenv","TCL_LIBRARY","/opt/occt/lib/tcl8.6","--setenv","CSF_OCCTResourcePath","/opt/occt/share/opencascade/resources",
            "--setenv","DRAWHOME","/opt/occt/share/opencascade/resources/DrawResources","--setenv","DRAWDEFAULT","/opt/occt/share/opencascade/resources/DrawResources/DrawDefault",
            "/usr/bin/prlimit","--cpu=80","--fsize=134217728","--as=4000000000","--","/opt/occt/bin/DRAWEXE","-b","-c",
            "pload MODELING XDE; ReadStep doc input.step; XGetOneShape shape doc; incmesh shape 0.3; writestl shape preview.stl 1; WriteGltf doc preview.glb -mergeFaces"])
        .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).kill_on_drop(true);
    let done = tokio::time::timeout(std::time::Duration::from_secs(120), cmd.status())
        .await
        .map_err(|_| {
            Error::Conflict(
                "The STEP preview timed out. Use the part tree or a smaller assembly.".into(),
            )
        })??;
    let output = |file: &str| -> Result<Vec<u8>> {
        let p = root.join(file);
        let meta = fs::symlink_metadata(&p).map_err(|_| invalid())?;
        require(
            done.success() && meta.is_file() && meta.len() <= 128 * 1024 * 1024,
            "The CAD process could not generate a preview.",
        )?;
        Ok(fs::read(p)?)
    };
    let stl = output("preview.stl")?;
    let glb = output("preview.glb")?;
    crate::files::Mesh::stl(&stl)?;
    require(
        glb.len() > 20
            && glb.starts_with(b"glTF\x02\0\0\0")
            && glb[8..12] == (glb.len() as u32).to_le_bytes(),
        "The preview file is incomplete.",
    )?;
    Ok((stl, glb))
}

pub async fn mesh(
    App(host): App<Host>,
    h: HeaderMap,
    Path((digest, kind)): Path<(String, String)>,
) -> Result<axum::response::Response> {
    host.reader(&h)?;
    require(
        matches!(kind.as_str(), "stl" | "glb"),
        "Choose a mesh format.",
    )?;
    let state = host.store()?.read();
    require(
        state
            .sources
            .values()
            .flat_map(|s| &s.versions)
            .flat_map(|v| &v.files)
            .any(|file| file.hash == digest && file.kind == "step"),
        "Choose a STEP file from the library.",
    )?;
    let key = format!("step-mm-v1/{digest}");
    let _permit = host
        .rendering
        .acquire()
        .await
        .map_err(|_| Error::Interrupted)?;
    let data = if let Some(bytes) = cached(&host, &key, &kind)? {
        bytes
    } else {
        let exe=host.cad.as_ref().ok_or_else(||Error::Conflict("To render STEP geometry, run this host with --cad and its Open CASCADE directory. Part trees are available separately.".into()))?;
        let input = host.store()?.file(&digest)?;
        let (stl, glb) = generate(exe, input).await?;
        host.reader(&h)?;
        host.store()?.db.execute(
            "INSERT OR REPLACE INTO preview VALUES(?,?,?)",
            rusqlite::params![key, stl, glb],
        )?;
        if kind == "glb" { glb } else { stl }
    };
    host.reader(&h)?;
    Ok(if kind == "glb" {
        download("assembly.glb", "model/gltf-binary", data)
    } else {
        download("assembly.stl", "model/stl", data)
    })
}
