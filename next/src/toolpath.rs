use crate::{domain::*, error::*, storage::hash};
use serde::Serialize;
use serde_json::Value;
use std::{collections::BTreeSet, io::Read};

#[derive(Serialize, Default, Debug)]
pub struct Preview {
    pub units: Vec<Id>,
    pub unmatched: Vec<String>,
    pub grams: Option<f64>,
    pub mm: Option<f64>,
    pub status: String,
    pub binding: String,
}
#[derive(Default)]
struct Parsed {
    names: BTreeSet<String>,
    placed: Vec<String>,
    grams: Option<f64>,
    mm: Option<f64>,
    unsupported: bool,
}
fn label(s: &str) -> String {
    s.trim()
        .trim_matches('"')
        .chars()
        .filter(|x| !x.is_control())
        .take(200)
        .collect()
}
fn sum(s: &str) -> Option<f64> {
    let n: f64 = s
        .trim()
        .split([',', ';'])
        .map(|raw| raw.trim().parse::<f64>().ok())
        .sum::<Option<_>>()?;
    (n > 0.0 && n <= 1e6).then_some(n)
}
impl Parsed {
    fn lines(&mut self, raw: &[u8], objects: bool) -> std::result::Result<(), &'static str> {
        let text = std::str::from_utf8(raw).map_err(|_| "unreadable")?;
        for line in text.lines() {
            let l = line.trim().trim_start_matches(';').trim();
            if let Some((k, v)) = l.split_once(['=', ':']) {
                match k.trim() {
                    "total filament used [g]" | "total filament weight [g]" => self.grams = sum(v),
                    "filament used [g]" if self.grams.is_none() => self.grams = sum(v),
                    "total filament length [mm]" | "filament used [mm]" => self.mm = sum(v),
                    "objects_info" => {
                        if v.len() > 4 * 1024 * 1024 {
                            return Err("too_many_objects");
                        }
                        let data =
                            serde_json::from_str::<Value>(v.trim()).map_err(|_| "unreadable")?;
                        if let Some(items) = data["objects"].as_array().or_else(|| data.as_array())
                        {
                            for item in items {
                                if let Some(name) = item["name"].as_str() {
                                    self.placed.push(label(name));
                                    if self.placed.len() > 10000 {
                                        return Err("too_many_objects");
                                    }
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            if !objects {
                continue;
            }
            let value = if let Some(rest) = l.strip_prefix("EXCLUDE_OBJECT_DEFINE ") {
                rest.split_whitespace()
                    .find_map(|v| v.strip_prefix("NAME="))
            } else if let Some(rest) = l.strip_prefix("M486 ") {
                rest.strip_prefix('A')
                    .or_else(|| rest.split_once(" A").map(|r| r.1))
            } else if let Some(rest) = l.strip_prefix("printing object ") {
                Some(rest.split(" id:").next().unwrap_or(rest))
            } else {
                l.strip_prefix("MESH:").filter(|v| *v != "NONMESH")
            };
            if let Some(v) = value
                && !v.is_empty()
            {
                self.names.insert(label(v));
            }
            if self.names.len() > 10000 {
                return Err("too_many_objects");
            }
        }
        Ok(())
    }
}
fn decode(bytes: &[u8], out: &mut Parsed) -> std::result::Result<(), &'static str> {
    if !bytes.starts_with(b"GCDE") {
        return out.lines(bytes, true);
    }
    let bad = "unreadable";
    let u16_at =
        |i| -> Option<u16> { Some(u16::from_le_bytes(bytes.get(i..i + 2)?.try_into().ok()?)) };
    let u32_at =
        |i| -> Option<u32> { Some(u32::from_le_bytes(bytes.get(i..i + 4)?.try_into().ok()?)) };
    let crc = u16_at(8).ok_or(bad)?;
    if crc > 1 || u32_at(4) != Some(1) || bytes.len() <= 10 {
        return Err(bad);
    }
    let mut offset = 10;
    let mut total = 0;
    while offset < bytes.len() {
        let start = offset;
        let kind = u16_at(offset).ok_or(bad)?;
        let compression = u16_at(offset + 2).ok_or(bad)?;
        let size = u32_at(offset + 4).ok_or(bad)? as usize;
        offset += 8;
        total += size;
        if size > 64 << 20 || total > 512 << 20 || kind > 5 || compression > 3 {
            return Err(bad);
        }
        let n = if compression != 0 {
            offset += 4;
            u32_at(offset - 4).ok_or(bad)? as usize
        } else {
            size
        };
        let encoding = u16_at(offset).ok_or(bad)?;
        offset += if kind == 5 { 6 } else { 2 };
        let block = bytes.get(offset..offset + n).ok_or(bad)?;
        offset += n;
        if crc == 1 {
            if crc32fast::hash(&bytes[start..offset]) != u32_at(offset).ok_or(bad)? {
                return Err(bad);
            }
            offset += 4;
        }
        if kind == 5 {
            continue;
        }
        if compression >= 2 || encoding != 0 {
            out.unsupported = true;
            continue;
        }
        if compression == 1 {
            let mut raw = Vec::new();
            flate2::read::ZlibDecoder::new(block)
                .take(size as u64 + 1)
                .read_to_end(&mut raw)
                .map_err(|_| bad)?;
            if raw.len() != size {
                return Err(bad);
            }
            out.lines(&raw, kind == 1)?
        } else {
            out.lines(block, kind == 1)?
        }
    }
    if out.unsupported && out.placed.is_empty() {
        return Err("unsupported");
    }
    Ok(())
}
pub(crate) fn stem(name: &str) -> String {
    let base = name.rsplit('/').next().unwrap_or(name);
    let lower = base.to_lowercase();
    lower
        .strip_suffix(".stl")
        .or_else(|| lower.strip_suffix(".3mf"))
        .unwrap_or(&lower)
        .chars()
        .filter(|c| c.is_alphanumeric())
        .collect()
}
pub fn preview(build: &Build, bytes: &[u8]) -> Result<Preview> {
    let plan = build.accepted()?;
    let mut data = Parsed::default();
    let mut result = Preview::default();
    let status = decode(bytes, &mut data);
    result.status = status.err().unwrap_or("read").into();
    if status.is_ok() {
        let mut available: Map<_> = build
            .pieces
            .iter()
            .filter(|u| !u.mark.verified())
            .map(|u| (u.id.clone(), u))
            .collect();
        let names = if data.placed.is_empty() {
            data.names.into_iter().collect()
        } else {
            data.placed
        };
        let mut labels: Map<BTreeSet<Id>> = Map::new();
        for p in &plan.parts {
            for name in [&p.path, &p.name] {
                labels.entry(stem(name)).or_default().insert(p.key.clone());
            }
        }
        let mut by_part = Map::<Vec<_>>::new();
        for u in build.pieces.iter().rev().filter(|u| !u.mark.verified()) {
            by_part
                .entry(u.part.clone())
                .or_default()
                .push(u.id.clone())
        }
        for raw in names {
            let name = raw.trim_end_matches(".stl");
            let exact = name.rsplit_once("__").map(|v| v.1);
            let matched = if let Some(id) = exact {
                available.remove(id).map(|u| u.id.clone())
            } else if let Some(parts) = labels.get(&stem(name)).filter(|s| s.len() == 1) {
                let mut next = None;
                if let Some(group) = parts.first().and_then(|k| by_part.get_mut(k)) {
                    while let Some(k) = group.pop() {
                        if available.remove(&k).is_some() {
                            next = Some(k);
                            break;
                        }
                    }
                }
                next
            } else {
                None
            };
            if let Some(k) = matched {
                result.units.push(k)
            } else {
                result.unmatched.push(raw)
            }
        }
        if result.units.len() > 1000 || serde_json::to_vec(&result.units)?.len() > 48 * 1024 {
            result.status = "too_many_units".into();
            result.units.clear();
        }
        if !result.units.is_empty() {
            result.grams = data.grams;
            result.mm = data.mm
        }
    }
    result.binding = hash(&serde_json::to_vec(&(
        build.revisions.last().map(|r| &r.id),
        hash(bytes),
        &result.units,
    ))?);
    Ok(result)
}
#[test]
fn damaged_binary_is_never_claimed() {
    let mut code = b"GCDE\x01\0\0\0\x01\0".to_vec();
    let s = b";MESH:bracket.stl\n; filament used [g] = 10, 5\n";
    code.extend([1, 0, 0, 0]);
    code.extend((s.len() as u32).to_le_bytes());
    code.extend([0, 0]);
    code.extend(s);
    code.extend(crc32fast::hash(&code[10..]).to_le_bytes());
    let mut data = Parsed::default();
    decode(&code, &mut data).unwrap();
    assert_eq!(data.grams, Some(15.));
    assert!(data.names.contains("bracket.stl"));
    code[22] ^= 1;
    assert_eq!(decode(&code, &mut Parsed::default()), Err("unreadable"));
}
