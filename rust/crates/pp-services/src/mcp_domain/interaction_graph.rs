//! Executable kit interaction graph: conflicts, slots, and part replacements.
//! Pure domain port of `web/apps/server/src/services/interaction-graph.ts`.

use super::addon::{explain, list, trim, unique};
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

macro_rules! pub_structs { ($($n:ident { $($(#[$m:meta])* $f:ident : $t:ty),* $(,)? })+) => { $( #[derive(Clone, Debug, PartialEq, Eq, Serialize)] pub struct $n { $( $(#[$m])* pub $f: $t ),* } )+ }; }
pub_structs! {
    PartReplacement { #[serde(skip_serializing_if = "Option::is_none")] from_source: Option<String>, from_slug_or_path: String, #[serde(skip_serializing_if = "Option::is_none")] to_slug_or_path: Option<String> }
    SourceExplanation { source_name: String, kind: Option<String>, attaches_to_bases: Vec<String>, conflicts_with: Vec<String>, not_for: Vec<String>, replaces_slots: Vec<String>, replaces_parts: Vec<PartReplacement>, replaces: Vec<String>, catalog_category: Option<String>, catalog_slot: Option<String>, merge_conflict_ids: Vec<String> }
    InteractionWarning { severity: &'static str, code: &'static str, message: String, #[serde(skip_serializing_if = "Option::is_none")] sources: Option<Vec<String>>, #[serde(skip_serializing_if = "Option::is_none")] conflict_id: Option<String>, #[serde(skip_serializing_if = "Option::is_none")] slot: Option<String> }
    StackConflict { a: String, b: String, reason: String }
    ReplacementsResult { warnings: Vec<InteractionWarning>, suggested_excludes: Vec<String>, conflicts: Vec<StackConflict> }
    StackCompatibilityResult { layers: Vec<String>, warnings: Vec<InteractionWarning>, suggested_excludes: Vec<String>, conflicts: Vec<StackConflict>, slots_occupied: BTreeMap<String, Vec<String>> }
}

struct Mc {
    id: String,
    hay: String,
    res: String,
}
macro_rules! iw_push {
    ($w:expr; $sev:expr, $code:expr, $msg:expr, $srcs:expr, $cid:expr, $slot:expr) => {
        $w.push(InteractionWarning {
            severity: $sev,
            code: $code,
            message: $msg,
            sources: Some($srcs),
            conflict_id: $cid,
            slot: $slot,
        });
    };
}
macro_rules! cf_push {
    ($cf:expr; $a:expr, $b:expr, $r:expr) => {
        $cf.push(StackConflict {
            a: $a,
            b: $b,
            reason: $r,
        });
    };
}

fn mcs(docs: &Value) -> Vec<Mc> {
    let Some(arr) = docs["merge_conflicts"]["conflicts"].as_array() else {
        return Vec::new();
    };
    arr.iter()
        .filter(|r| r.is_object())
        .map(|row| {
            let id = row["slug_or_path"]
                .as_str()
                .or_else(|| row["id"].as_str())
                .or_else(|| row["paths"][0].as_str())
                .unwrap_or("?")
                .to_owned();
            let srcs = list(row.get("sources").unwrap_or(&row["stacks"]));
            let res = row
                .get("resolution")
                .filter(|v| !v.is_null())
                .map(super::js_string)
                .unwrap_or_default();
            Mc {
                hay: format!("{id} {} {res}", srcs.join(" ")).to_lowercase(),
                id,
                res,
            }
        })
        .collect()
}

fn norm(raw: &[String]) -> Vec<String> {
    unique(
        raw.iter()
            .map(|s| trim(s).to_owned())
            .filter(|s| !s.is_empty()),
    )
}
fn push_ex(out: &mut Vec<String>, p: &str) {
    let h = p
        .replace('\\', "/")
        .rsplit('/')
        .next()
        .unwrap_or_default()
        .to_lowercase();
    if !h.is_empty() && !out.contains(&h) {
        out.push(h);
    }
}
fn slots_occupied(layers: &[String], docs: &Value) -> BTreeMap<String, Vec<String>> {
    let mut slots: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for ex in layers.iter().filter_map(|n| explain_source(n, docs)) {
        for s in ex.replaces_slots {
            slots.entry(s).or_default().push(ex.source_name.clone());
        }
    }
    slots
}

fn same(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

/// A layer's printer family as declared by `docs.catalog`.
enum Family {
    /// The layer is a catalog base with this non-blank `printer_family`.
    Base(String),
    /// The layer is an addon whose every target base has a known family.
    Targets(Vec<String>),
}

/// Resolve `name` to a catalog base by `source_name`, then by base id, ignoring case.
/// The inner value is the base's trimmed `printer_family`, or `None` when it is blank or absent.
fn catalog_base<'a>(name: &str, docs: &'a Value) -> Option<Option<&'a str>> {
    let bases = docs["catalog"]["bases"].as_object()?;
    let name = trim(name);
    let base = bases
        .values()
        .find(|b| {
            b["source_name"]
                .as_str()
                .is_some_and(|s| same(trim(s), name))
        })
        .or_else(|| bases.iter().find(|(id, _)| same(id, name)).map(|(_, b)| b))?;
    Some(
        base["printer_family"]
            .as_str()
            .map(trim)
            .filter(|f| !f.is_empty()),
    )
}

/// Families an addon targets: catalog `compatible_bases`, else the source's `attaches_to_bases`.
/// `None` unless every listed target is a catalog base with a known family.
fn target_families(name: &str, docs: &Value) -> Option<Vec<String>> {
    let name = trim(name);
    let mut targets: Vec<String> = docs["catalog"]["addon_categories"]
        .as_object()
        .into_iter()
        .flat_map(|cats| cats.values())
        .flat_map(|cat| cat["sources"].as_array().into_iter().flatten())
        .filter(|src| src["name"].as_str().is_some_and(|n| same(trim(n), name)))
        .flat_map(|src| list(&src["compatible_bases"]))
        .collect();
    if targets.is_empty() {
        targets = explain(name, docs)?.attaches_to_bases;
    }
    if targets.is_empty() {
        return None;
    }
    let mut families: Vec<String> = Vec::new();
    for target in &targets {
        let family = catalog_base(target, docs)??;
        if !families.iter().any(|f| same(f, family)) {
            families.push(family.to_owned());
        }
    }
    Some(families)
}

fn family_of(name: &str, docs: &Value) -> Option<Family> {
    match catalog_base(name, docs) {
        Some(family) => family.map(|f| Family::Base(f.to_owned())),
        None => target_families(name, docs).map(Family::Targets),
    }
}

fn mixed_pair(a: &str, fa: &Family, b: &str, fb: &Family) -> Option<(String, String, String)> {
    let addon_msg = |addon: &str, families: &[String], base: &str, family: &str| {
        (!families.iter().any(|f| same(f, family))).then(|| {
            let list = families
                .iter()
                .map(|f| format!("\"{f}\""))
                .collect::<Vec<_>>()
                .join(", ");
            (
                addon.to_owned(),
                base.to_owned(),
                format!("\"{addon}\" only targets printer family {list} (plan has \"{base}\" in \"{family}\")."),
            )
        })
    };
    match (fa, fb) {
        (Family::Base(x), Family::Base(y)) => (!same(x, y)).then(|| {
            (
                a.to_owned(),
                b.to_owned(),
                format!("\"{a}\" (printer family \"{x}\") and \"{b}\" (printer family \"{y}\") mix different printer families."),
            )
        }),
        (Family::Targets(fs), Family::Base(y)) => addon_msg(a, fs, b, y),
        (Family::Base(x), Family::Targets(fs)) => addon_msg(b, fs, a, x),
        (Family::Targets(_), Family::Targets(_)) => None,
    }
}

/// Mixed-printer-family warnings and conflicts over `layers`, once per pair.
/// With `only`, keeps the pairs that include that layer.
fn mixed_families(
    layers: &[String],
    only: Option<&str>,
    docs: &Value,
) -> (Vec<InteractionWarning>, Vec<StackConflict>) {
    let (mut w, mut cf, mut seen) = (Vec::new(), Vec::new(), BTreeSet::new());
    let families: Vec<_> = layers.iter().map(|l| family_of(l, docs)).collect();
    for i in 0..layers.len() {
        for j in (i + 1)..layers.len() {
            let (a, b) = (&layers[i], &layers[j]);
            if same(a, b) || only.is_some_and(|o| !same(a, o) && !same(b, o)) {
                continue;
            }
            let (Some(fa), Some(fb)) = (&families[i], &families[j]) else {
                continue;
            };
            let Some((x, y, msg)) = mixed_pair(a, fa, b, fb) else {
                continue;
            };
            let (lx, ly) = (x.to_lowercase(), y.to_lowercase());
            if !seen.insert(if lx <= ly { (lx, ly) } else { (ly, lx) }) {
                continue;
            }
            iw_push! { w; "warning", "compat_mixed_family", msg, vec![x.clone(), y.clone()], None, None };
            cf_push! { cf; x, y, "mixed_printer_family".into() };
        }
    }
    (w, cf)
}

/// Explain a source's compatibility, slot ownership, replacements, and curated merge conflicts.
pub fn explain_source(source_name: &str, docs: &Value) -> Option<SourceExplanation> {
    let r = explain(source_name, docs)?;
    let (nl, rl) = (
        r.name.to_lowercase(),
        r.raw_conflicts
            .iter()
            .map(|x| x.to_lowercase())
            .collect::<Vec<_>>(),
    );
    let mc_ids = mcs(docs)
        .into_iter()
        .filter(|m| m.hay.contains(&nl) || rl.iter().any(|x| m.hay.contains(x)))
        .map(|m| m.id)
        .collect();
    let replaces_parts = r
        .parts
        .into_iter()
        .map(|(f, t)| PartReplacement {
            from_source: None,
            from_slug_or_path: f,
            to_slug_or_path: t,
        })
        .collect();
    Some(SourceExplanation {
        source_name: r.name,
        kind: r.kind,
        attaches_to_bases: r.attaches_to_bases,
        conflicts_with: r.conflicts,
        not_for: r.not_for,
        replaces_slots: r.slots,
        replaces_parts,
        replaces: r.replaces,
        catalog_category: r.catalog_category,
        catalog_slot: r.catalog_slot,
        merge_conflict_ids: mc_ids,
    })
}

/// Evaluate conflicts, slot collisions, base exclusions, and suggested excludes when adding an addon.
pub fn replacements_when_adding(
    addon: &str,
    layers_in: &[String],
    docs: &Value,
) -> ReplacementsResult {
    let (mut w, mut ex, mut cf) = (Vec::new(), Vec::new(), Vec::new());
    let layers = norm(layers_in);
    let added = trim(addon);
    let mut stack = layers.clone();
    if !added.is_empty() && !stack.iter().any(|l| same(l, added)) {
        stack.push(added.to_owned());
    }
    let (mixed_w, mixed_cf) = mixed_families(&stack, Some(added), docs);
    let Some(ad) = explain_source(addon, docs) else {
        return ReplacementsResult {
            warnings: mixed_w,
            suggested_excludes: ex,
            conflicts: mixed_cf,
        };
    };
    let (nm, nl) = (&ad.source_name, ad.source_name.to_lowercase());
    for p in ad
        .conflicts_with
        .iter()
        .filter(|p| layers.iter().any(|l| l.eq_ignore_ascii_case(p)))
    {
        iw_push! { w; "warning", "compat_conflict", format!("\"{nm}\" conflicts with \"{p}\" (pick one)."), vec![nm.into(), p.into()], None, None };
        cf_push! { cf; nm.into(), p.into(), "conflicts_with".into() };
    }
    for (slot, list) in slots_occupied(&layers, docs) {
        let hs: Vec<_> = list
            .into_iter()
            .filter(|h| h.to_lowercase() != nl)
            .collect();
        if !ad.replaces_slots.contains(&slot) || hs.is_empty() {
            continue;
        }
        let msg = format!(
            "Slot \"{slot}\" already occupied by {}; adding {nm} may require removing them.",
            hs.join(", ")
        );
        iw_push! { w; "warning", "compat_slot", msg, [vec![nm.into()], hs.clone()].concat(), None, Some(slot.clone()) };
        for h in hs {
            cf_push! { cf; nm.into(), h, format!("slot:{slot}") };
        }
    }
    for base in &ad.not_for {
        let bl = base.to_lowercase();
        if let Some(hit) = layers
            .iter()
            .find(|l| l.to_lowercase() == bl || bl.contains(&l.to_lowercase()))
        {
            iw_push! { w; "warning", "compat_not_for", format!("\"{nm}\" is marked not_for {base} (plan has {hit})."), vec![nm.into(), hit.into()], None, None };
        }
    }
    for p in &ad.replaces_parts {
        push_ex(&mut ex, &p.from_slug_or_path);
        let msg = match p.to_slug_or_path.as_deref().filter(|s| !s.is_empty()) {
            Some(to) => format!("{nm} suggests replacing {} → {to}", p.from_slug_or_path),
            None if !p.from_slug_or_path.is_empty() => {
                format!("{nm} suggests excluding/replacing {}", p.from_slug_or_path)
            }
            None => continue,
        };
        iw_push! { w; "info", "compat_replace_part", msg, vec![nm.into()], None, None };
    }
    if !layers.is_empty() {
        for mc in mcs(docs).iter().filter(|m| m.hay.contains(&nl)) {
            let txt: String = mc.res.chars().take(160).collect();
            iw_push! { w; "info", "merge_conflict_curated", format!("{}: {txt}", mc.id), vec![nm.into()], Some(mc.id.clone()), None };
        }
    }
    w.extend(mixed_w);
    cf.extend(mixed_cf);
    ReplacementsResult {
        warnings: w,
        suggested_excludes: ex,
        conflicts: cf,
    }
}

/// Evaluate pairwise conflicts, shared slot occupancy, suggested excludes, and curated merge conflicts.
pub fn conflicts_for_stack(layer_names: &[String], docs: &Value) -> StackCompatibilityResult {
    let layers = norm(layer_names);
    let (mut w, mut ex, mut cf) = (Vec::new(), Vec::new(), Vec::new());
    let occupied = slots_occupied(&layers, docs);
    let explained: Vec<_> = layers.iter().map(|n| explain_source(n, docs)).collect();
    let has_c = |e: &Option<SourceExplanation>, t: &str| {
        e.as_ref()
            .is_some_and(|x| x.conflicts_with.iter().any(|c| c.eq_ignore_ascii_case(t)))
    };
    for i in 0..layers.len() {
        for j in (i + 1)..layers.len() {
            let (a, b) = (&layers[i], &layers[j]);
            let (ab, ba) = (has_c(&explained[i], b), has_c(&explained[j], a));
            if ab || ba {
                let msg = if ab {
                    format!("\"{a}\" conflicts with \"{b}\".")
                } else {
                    format!("\"{b}\" conflicts with \"{a}\".")
                };
                iw_push! { w; "warning", "compat_conflict", msg, vec![a.into(), b.into()], None, None };
                cf_push! { cf; a.into(), b.into(), "conflicts_with".into() };
            }
        }
    }
    for (slot, hs) in &occupied {
        if hs.len() < 2 {
            continue;
        }
        iw_push! { w; "warning", "compat_slot", format!("Slot \"{slot}\" has multiple occupants: {}.", hs.join(", ")), hs.clone(), None, Some(slot.into()) };
        for i in 0..hs.len() {
            for j in (i + 1)..hs.len() {
                cf_push! { cf; hs[i].clone(), hs[j].clone(), format!("slot:{slot}") };
            }
        }
    }
    for p in explained.iter().flatten().flat_map(|e| &e.replaces_parts) {
        push_ex(&mut ex, &p.from_slug_or_path);
    }
    let probe_re = regress::Regex::with_flags(r"tap|klicky|boop", "i").ok();
    for mc in &mcs(docs) {
        let is_probe = mc.id == "probe_slot";
        let inv: Vec<_> = layers
            .iter()
            .filter(|l| {
                if is_probe {
                    probe_re.as_ref().is_some_and(|r| r.find(l).is_some())
                } else {
                    mc.hay.contains(&l.to_lowercase())
                }
            })
            .cloned()
            .collect();
        if inv.len() < 2 {
            continue;
        }
        let (sev, txt): (_, String) = if is_probe {
            ("warning", mc.res.clone())
        } else {
            ("info", mc.res.chars().take(160).collect())
        };
        iw_push! { w; sev, "merge_conflict_curated", format!("{}: {txt}", mc.id), inv, Some(mc.id.clone()), None };
    }
    let (mixed_w, mixed_cf) = mixed_families(&layers, None, docs);
    w.extend(mixed_w);
    cf.extend(mixed_cf);
    StackCompatibilityResult {
        layers,
        warnings: w,
        suggested_excludes: ex,
        conflicts: cf,
        slots_occupied: occupied,
    }
}
