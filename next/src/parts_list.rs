//! Compare spreadsheet rows with the selected models. Only the normal draft command saves changes.
use crate::{domain::*, error::*, files::path_ok, web::Host};
use axum::{
    Json,
    body::Bytes,
    extract::{Path, State as App},
    http::HeaderMap,
};
use csv::StringRecord;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Serialize, Default)]
pub(crate) struct Comparison {
    base: u64,
    matched: usize,
    changes: Vec<Change>,
    skipped: Vec<String>,
}

#[derive(Serialize)]
struct Change {
    part: Id,
    rows: Vec<usize>,
    quantity: u32,
    role: Option<&'static str>,
    color: Option<&'static str>,
}

struct Columns {
    file: usize,
    count: usize,
    role: Option<usize>,
    folder: Option<usize>,
}

fn columns(first: &StringRecord) -> Result<(Columns, bool)> {
    let find = |names: &[&str]| -> Result<Option<usize>> {
        let mut hits = first
            .iter()
            .enumerate()
            .filter(|(_, cell)| names.contains(&clean(cell).as_str()));
        let found = hits.next().map(|(i, _)| i);
        require(
            hits.next().is_none(),
            format!("Use only one {} column.", names[0]),
        )?;
        Ok(found)
    };
    if (2..=3).contains(&first.len()) && first[1].parse::<u32>().is_ok() {
        return Ok((
            Columns {
                file: 0,
                count: 1,
                role: (first.len() == 3).then_some(2),
                folder: None,
            },
            false,
        ));
    }
    let invalid = || {
        Error::Invalid("Include Part and Quantity headers, or paste file, count and optional role columns in that order.".into())
    };
    Ok((
        Columns {
            file: find(&[
                "part",
                "part name",
                "file",
                "filename",
                "file name",
                "path",
                "stl",
            ])?
            .ok_or_else(invalid)?,
            count: find(&["quantity", "qty", "copies", "count"])?.ok_or_else(invalid)?,
            role: find(&["role", "color", "colour", "color role"])?,
            folder: find(&["folder", "directory"])?,
        },
        true,
    ))
}

fn compare(plan: &Plan, raw: &[u8], base: u64) -> Result<Comparison> {
    require(raw.len() <= 1024 * 1024, "Use a parts list up to 1 MiB.")?;
    let input = std::str::from_utf8(raw)
        .map_err(|_| Error::Invalid("Choose a UTF-8 CSV or TSV file.".into()))?
        .trim_start_matches('\u{feff}');
    let first = input
        .lines()
        .find(|s| !s.trim().is_empty())
        .unwrap_or_default();
    let sep = if first.contains('\t') {
        b'\t'
    } else if first.contains(';') && !first.contains(',') {
        b';'
    } else {
        b','
    };
    let mut reader = csv::ReaderBuilder::new()
        .delimiter(sep)
        .has_headers(false)
        .trim(csv::Trim::All)
        .from_reader(input.as_bytes());
    let first = reader
        .headers()
        .map_err(|_| Error::Invalid("Check the first row of the parts list.".into()))?;
    require(first.len() <= 64, "Use up to 64 columns.")?;
    let (c, header) = columns(first)?;
    let mut result = Comparison {
        base,
        ..Default::default()
    };
    let mut files: Map<Vec<(String, &Part)>> = Map::new();
    for part in &plan.parts {
        let path = clean(&part.path);
        let name = path.rsplit('/').next().unwrap_or_default().to_string();
        files.entry(name).or_default().push((path, part));
    }
    let mut requests = BTreeMap::new();
    for (i, record) in reader.records().enumerate().skip(usize::from(header)) {
        let row = i + 1;
        let r = record.map_err(|_| Error::Invalid(format!("Check the columns on row {row}.")))?;
        require(
            row <= 4096 + usize::from(header),
            "Use up to 4,096 rows of parts.",
        )?;
        if r.iter().all(str::is_empty) {
            continue;
        }
        let mut file = r[c.file].replace('\\', "/");
        if let Some(folder) = c.folder
            && !r[folder].is_empty()
        {
            file = format!(
                "{}/{}",
                r[folder].replace('\\', "/").trim_end_matches('/'),
                file
            );
        }
        path_ok(&file)
            .map_err(|_| Error::Invalid(format!("Use a relative model path on row {row}.")))?;
        let mut path = clean(&file);
        if !path.ends_with(".stl") {
            path.push_str(".stl")
        }
        let quantity = r[c.count]
            .parse::<u32>()
            .ok()
            .filter(|v| (1..=10000).contains(v))
            .ok_or_else(|| {
                Error::Invalid(format!("Enter 1 to 10,000 whole copies on row {row}."))
            })?;
        let role = match c.role.map(|j| clean(&r[j])).as_deref() {
            None | Some("") => None,
            Some("primary" | "body") => Some("Body"),
            Some("alternate" | "accent") => Some("Accent"),
            _ => {
                return Err(Error::Invalid(format!(
                    "Use Body, Primary, Accent or Alternate on row {row}, or leave the role blank."
                )));
            }
        };
        // Folder uploads can add a root. Match complete path components only.
        let name = path.rsplit('/').next().unwrap_or_default();
        let mut candidates = files
            .get(name)
            .into_iter()
            .flatten()
            .filter(|(candidate, _)| {
                candidate
                    .strip_suffix(&path)
                    .is_some_and(|prefix| prefix.is_empty() || prefix.ends_with('/'))
            });
        let Some((_, part)) = candidates.next() else {
            result
                .skipped
                .push(format!("Row {row} · {file} is not selected in this plan."));
            continue;
        };
        if candidates.next().is_some() {
            result.skipped.push(format!("Row {row} · {file} matches several parts. Include the folder or edit the part directly."));
            continue;
        }
        let request = requests.entry(&part.key).or_insert_with(|| Change {
            part: part.key.clone(),
            rows: Vec::new(),
            quantity: 0,
            role: None,
            color: None,
        });
        require(
            role.is_none() || request.role.is_none() || request.role == role,
            format!("Row {row} disagrees with an earlier role for this file."),
        )?;
        request.role = role.or(request.role);
        request.rows.push(row);
        request.quantity += quantity;
        require(
            request.quantity <= 10000,
            format!("Row {row} raises this part above 10,000 copies."),
        )?;
    }
    result.matched = requests.len();
    require(
        result.matched > 0 || !result.skipped.is_empty(),
        "Include at least one part and its quantity.",
    )?;
    for part in &plan.parts {
        if let Some(mut change) = requests.remove(&part.key)
            && (change.quantity != part.quantity || change.role.is_some_and(|r| r != part.role))
        {
            // Recolor only a default swatch. Physical assignments and custom colors win.
            if part.spool.is_none() {
                change.color = match (part.role.as_str(), change.role) {
                    ("Body", Some("Accent")) if part.color.eq_ignore_ascii_case("#465778") => {
                        Some("#e75427")
                    }
                    ("Accent", Some("Body")) if part.color.eq_ignore_ascii_case("#e75427") => {
                        Some("#465778")
                    }
                    _ => None,
                };
            }
            result.changes.push(change)
        }
    }
    result.changes.sort_by_key(|c| c.rows[0]);
    Ok(result)
}

pub(crate) struct Review<'a> {
    plan: &'a Plan,
    token: String,
    comparison: Comparison,
}

pub(crate) fn review<'a>(
    build: &str,
    plan: &'a Plan,
    base: u64,
    sheet: &str,
) -> Result<Review<'a>> {
    let comparison = compare(plan, sheet.as_bytes(), base)?;
    let token = crate::storage::hash(&serde_json::to_vec(&(build, base, plan, sheet))?);
    Ok(Review {
        plan,
        token,
        comparison,
    })
}

impl Review<'_> {
    pub(crate) fn summary(&self) -> serde_json::Value {
        use serde_json::json;
        let parts: BTreeMap<_, _> = self.plan.parts.iter().map(|p| (&p.key, p)).collect();
        let changes: Vec<_> = self.comparison.changes.iter().map(|c| {
            let p = parts[&c.part];
            json!({
                "path":p.path, "rows":c.rows,
                "from":{"quantity":p.quantity,"role":p.role,"color":p.color},
                "to":{"quantity":c.quantity,"role":c.role.unwrap_or(&p.role),"color":c.color.unwrap_or(&p.color)}
            })
        }).collect();
        json!({"review":self.token,"matched":self.comparison.matched,"changes":changes,"skipped":self.comparison.skipped})
    }

    pub(crate) fn selected(self, token: &str, rows: Vec<usize>) -> Result<Plan> {
        ensure(
            token == self.token,
            "The sheet or workshop changed. Compare the parts again.",
        )?;
        let count = rows.len();
        let mut rows: BTreeSet<_> = rows.into_iter().collect();
        require(
            count != 0 && rows.len() == count,
            "Select distinct rows from the comparison.",
        )?;
        let mut plan = self.plan.clone();
        let mut parts: Map<_> = plan.parts.iter_mut().map(|p| (p.key.clone(), p)).collect();
        for c in self.comparison.changes {
            let taken = c.rows.iter().filter(|n| rows.remove(n)).count();
            if taken == 0 {
                continue;
            }
            require(
                taken == c.rows.len(),
                "Select every row of a combined count or leave it out.",
            )?;
            let part = parts.get_mut(&c.part).ok_or(Error::Interrupted)?;
            part.quantity = c.quantity;
            if let Some(role) = c.role {
                part.role = role.into();
            }
            if let Some(color) = c.color {
                part.color = color.into();
            }
        }
        require(
            rows.is_empty(),
            "Select only changed rows from the comparison.",
        )?;
        Ok(plan)
    }
}

pub(crate) async fn preview(
    App(host): App<Host>,
    h: HeaderMap,
    Path(build): Path<Id>,
    raw: Bytes,
) -> Result<Json<Comparison>> {
    host.owner(&h)?;
    let state = host.store()?.read();
    let plan = state.build(&build)?.working()?;
    Ok(Json(compare(plan, &raw, state.version)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan() -> Plan {
        let paths = ["Kit/A/clip.stl", "Kit/BA/clip.stl", "Kit/rail, left.STL"];
        Plan {
            parts: paths
                .iter()
                .enumerate()
                .map(|(i, path)| Part {
                    key: format!("p{i}"),
                    path: (*path).into(),
                    quantity: 1,
                    role: "Body".into(),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        }
    }

    #[test]
    fn folder_qualified_rows_combine_without_claiming_similar_names() {
        let example = "Quantity\tFolder\tPart\tColor\r\n3\tA\tClip\tPrimary\r\n1\tA\tclip.stl\t\r\n1\tBA\tclip\tAlternate";
        let result = compare(&plan(), example.as_bytes(), 42).unwrap();
        assert_eq!(
            serde_json::to_value(result).unwrap(),
            serde_json::json!({
                "base":42, "matched":2, "skipped":[],
                "changes":[
                    {"part":"p0","rows":[2,3],"quantity":4,"role":"Body","color":null},
                    {"part":"p1","rows":[4],"quantity":1,"role":"Accent","color":null}
                ]
            })
        );
    }

    #[test]
    fn mixed_csv_skips_missing_or_ambiguous_paths_and_keeps_the_first_data_row() {
        let result = compare(
            &plan(),
            b"\"rail, left\",2\nclip,1\nC/clip.stl,3\nBA\\clip,1",
            9,
        )
        .unwrap();
        assert_eq!(
            serde_json::to_value(result).unwrap(),
            serde_json::json!({
                "base":9, "matched":2,
                "skipped":[
                    "Row 2 · clip matches several parts. Include the folder or edit the part directly.",
                    "Row 3 · C/clip.stl is not selected in this plan."
                ],
                "changes":[{"part":"p2","rows":[1],"quantity":2,"role":null,"color":null}]
            })
        );
    }

    #[test]
    fn selection_is_tied_to_the_sheet_and_plan_and_preserves_spools() {
        let mut p = plan();
        for part in &mut p.parts {
            part.color = "#465778".into();
        }
        p.parts[1].spool = Some("assigned".into());
        let sheet = "Part,Qty,Role\nA/clip,3,Accent\nA/clip,1,\nBA/clip,2,Alternate";
        let check = review("kit", &p, 4, sheet).unwrap();
        let token = check.token.clone();
        for (build, base, input) in [
            ("kit", 5, sheet),
            ("second", 4, sheet),
            ("kit", 4, "A/clip,4,Body"),
        ] {
            assert!(
                review(build, &p, base, input)
                    .unwrap()
                    .selected(&token, vec![2, 3, 4])
                    .is_err()
            );
        }
        let mut alternate = p.clone();
        alternate.parts[0].quantity = 2;
        assert!(
            review("kit", &alternate, 4, sheet)
                .unwrap()
                .selected(&token, vec![2, 3])
                .is_err()
        );
        let actual = check.selected(&token, vec![2, 3, 4]).unwrap();
        p.parts[0].quantity = 4;
        p.parts[0].role = "Accent".into();
        p.parts[0].color = "#e75427".into();
        p.parts[1].quantity = 2;
        p.parts[1].role = "Accent".into();
        assert_eq!(actual, p);
    }

    #[test]
    fn a_bad_sheet_never_returns_partial_changes() {
        for raw in [
            "",
            "Part,Qty",
            "Part,Qty,Count\nA/clip,2,3",
            "File,Qty\n../clip,3",
            "A/clip,1\nBA/clip,0",
            "A/clip,1.5",
            "A/clip,2\nA/clip,9999",
            "A/clip,3\nBA/clip",
            "A/clip,1,Blue",
            "A/clip,1,Accent\nA/clip,1,Body",
        ] {
            assert!(
                matches!(compare(&plan(), raw.as_bytes(), 0), Err(Error::Invalid(_))),
                "{raw}"
            );
        }
        let valid = compare(&plan(), b"\xef\xbb\xbfPath;Qty\r\nA/clip;10000", 0).unwrap();
        assert_eq!(valid.changes[0].quantity, 10000);
        assert!(compare(&plan(), &[255, 254], 0).is_err());
        assert!(compare(&plan(), "A/clip,1\n".repeat(4097).as_bytes(), 0).is_err());
    }
}
