//! Pure build planning analysis, source contribution suggestions, coverage
//! auditing, and heuristic build decision detection.

use crate::build_url::{self, BuildUrl, UrlClass};
use crate::guide;
use regress::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fmt;
use std::sync::OnceLock;
use url::Url;

const MAX_DECISIONS: usize = 12;
const MAX_GUIDE_QUESTIONS: usize = 4;
const GENERIC_SEGMENTS: [&str; 10] = [
    "stl",
    "stls",
    "model",
    "models",
    "part",
    "parts",
    "printable",
    "printables",
    "files",
    "src",
];
const SLOT_TERMS: [(&str, &[&str]); 9] = [
    ("hotend", &["hotend", "heatbreak", "nozzle"]),
    ("extruder", &["extruder", "filament_path"]),
    ("probe", &["probe", "endstop", "leveling"]),
    (
        "toolhead_electronics",
        &["toolboard", "canboard", "toolhead_pcb"],
    ),
    (
        "cable_routing",
        &["umbilical", "strain_relief", "cable", "chain_anchor"],
    ),
    (
        "controller",
        &["controller", "mainboard", "electronics_bay"],
    ),
    ("toolhead", &["toolhead", "printhead", "carriage"]),
    ("z_drives", &["z_drive", "z_idler", "leadscrew", "belted_z"]),
    ("skirts_panels", &["skirt", "panel", "screen", "display"]),
];

const PAT_PROJ: &str = r"\b(?:build|print|make)\s+(?:(?:a|an|the)\s+)?(.+?)(?=\s+with\b|\s+using\b|\s+from\b|[,;]|\.(?!\d)|$)";
const PAT_COL: &str = r"\b(primary|accent)\s+color\s+(?:is|[:=])\s*(.+?)(?=\s+and\s+(?:primary|accent)\s+color|[,.;]|$)";
const PAT_FEAT: &str = r"\b(?:with|include|including|needs?|must have)\s+(.+?)(?=\s+(?:with|include|including|needs?|must have)\b|[,.;]|$)";
const PAT_ROLE: &str =
    r"\b(?:canonical|official|structural|base|vendor|overlay|mod|addon|add-on)\b";
const PAT_OVL: &str = r"\bvendor(?:-kit)?\b.*\boverlay\b|\bvendor-kit overlay\b";
const PAT_CAN: &str = r"\bcanonical\b|\bstructural\s+base\b|\bofficial\b.*\b(?:base|design)\b";
const PAT_LANES: &str = r"\b(?:single|dual|multi)[- ]?lane\b|\b\d+\s*lanes?\b|\bexpandable\b";
const EV_ELEC: &str =
    "Guide/README lists compatible lane electronics (distinct from PCB LED/button STL folders).";
const EV_LANE: &str =
    "Guide/README describes expandable single / dual / multi-lane setups — pick your kit size.";
const NOTE_EMPTY: &str = "No decision points detected — repo may be a single-variant kit, or it needs a sync so docs/tree are available.";
const NOTE_ASK: &str =
    "These are candidate decisions — ask one at a time; do not dump every candidate.";

macro_rules! str_enum { ($n:ident { $($v:ident = $w:literal),+ $(,)? }) => { #[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)] pub enum $n { $(#[serde(rename = $w)] $v),+ } }; }
str_enum!(RequirementStatus { Unverified = "unverified", Satisfied = "satisfied", Incompatible = "incompatible", UserWaived = "user_waived" });
str_enum!(EvidenceKind { CanonicalDesign = "canonical_design", VendorOverlay = "vendor_overlay", Mod = "mod", Component = "component", ModelSource = "model_source", InformationalEvidence = "informational_evidence" });
str_enum!(EvidenceInputKind { Url = "url", ModelPage = "model_page", Upload = "upload" });
str_enum!(SourceRole { StructuralBase = "structural_base", Overlay = "overlay", Addon = "addon", Evidence = "evidence" });
str_enum!(SyncStatus { Pending = "pending", Synced = "synced", Failed = "failed" });
str_enum!(ContributionResponsibility { PrintableParts = "printable_parts", HardwareConstraint = "hardware_constraint", InformationalEvidence = "informational_evidence" });
str_enum!(ContributionConfidence { Low = "low", Medium = "medium", High = "high" });
str_enum!(ContributionStatus { Proposed = "proposed", Confirmed = "confirmed", Rejected = "rejected" });
str_enum!(BuildDecisionKind { Variant = "variant", OptionalMod = "optional_mod", Config = "config" });

macro_rules! re {
    ($pat:expr, $flags:expr) => {{
        static RE: OnceLock<Option<Regex>> = OnceLock::new();
        RE.get_or_init(|| Regex::with_flags($pat, $flags).ok())
            .as_ref()
    }};
    ($pat:expr) => {
        re!($pat, "i")
    };
}
macro_rules! re_has {
    ($pat:expr, $hay:expr) => {
        re!($pat).is_some_and(|r| r.find($hay).is_some())
    };
}
macro_rules! pub_structs { ($($(#[$m:meta])* $n:ident $(<$lt:lifetime>)? { $($(#[$fm:meta])* $f:ident : $t:ty),* $(,)? })+) => { $( $(#[$m])* pub struct $n $(<$lt>)? { $( $(#[$fm])* pub $f: $t ),* } )+ }; }
macro_rules! opt_m {
    ($id:expr, $lbl:expr, $ev:expr, $sel:expr) => {
        BuildDecisionOption {
            id: $id.into(),
            label: $lbl.into(),
            evidence: $ev,
            selection: $sel,
        }
    };
}
macro_rules! kv_m {
    ($k:expr, $v:expr) => {
        Some(BTreeMap::from([($k.into(), Value::String($v.into()))]))
    };
}
macro_rules! dec_m {
    ($id:expr, $lbl:expr, $kind:expr, $opts:expr, $ev:expr, $sug:expr) => {
        BuildDecision {
            id: $id.into(),
            label: $lbl.into(),
            kind: $kind,
            options: $opts,
            evidence: $ev.into(),
            suggested_selection: $sug,
        }
    };
}
macro_rules! push_r {
    ($reqs:expr; $k:expr, $v:expr) => {
        let t = $v.trim();
        if !t.is_empty() {
            $reqs.push(BuildRequirement {
                key: $k.into(),
                value: t.into(),
                status: RequirementStatus::Unverified,
                detail: None,
            });
        }
    };
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InvalidBuildUrl {
    pub url: String,
}
impl fmt::Display for InvalidBuildUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Invalid or unsupported HTTP(S) build URL: {}", self.url)
    }
}
impl std::error::Error for InvalidBuildUrl {}

pub_structs! {
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)] BuildRequirement { key: String, value: String, status: RequirementStatus, #[serde(skip_serializing_if = "Option::is_none")] detail: Option<String> }
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)] BuildEvidence { id: String, url: String, normalized_url: String, kind: EvidenceKind, #[serde(skip_serializing_if = "Option::is_none")] input_kind: Option<EvidenceInputKind>, #[serde(skip_serializing_if = "Option::is_none")] upload_required: Option<bool>, #[serde(skip_serializing_if = "Option::is_none")] source_role: Option<SourceRole>, #[serde(skip_serializing_if = "Option::is_none")] sync_status: Option<SyncStatus> }
    #[derive(Clone, Debug, PartialEq, Eq, Serialize)] BuildRequestAnalysis { special_request: String, requirements: Vec<BuildRequirement>, evidence: Vec<BuildEvidence> }
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)] SourceContribution { id: String, evidence_id: String, slot: String, responsibility: ContributionResponsibility, path_scopes: Vec<String>, confidence: ContributionConfidence, evidence_text: String, status: ContributionStatus }
    #[derive(Clone, Debug, PartialEq, Eq)] AuditPart { id: i64, filename: String, relative_path: String, requirement: Option<String>, included: bool }
    #[derive(Clone, Debug, PartialEq, Eq, Serialize)] CoverageItem { requirement: BuildRequirement, represented: bool, part_ids: Vec<i64>, evidence: Vec<String> }
    #[derive(Clone, Debug, PartialEq, Eq, Serialize)] BuildCoverageAudit { plan_id: i64, draft_id: Option<i64>, coverage: Vec<CoverageItem>, uncovered: Vec<String> }
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)] BuildDecisionOption { id: String, label: String, #[serde(skip_serializing_if = "Option::is_none")] evidence: Option<String>, #[serde(skip_serializing_if = "Option::is_none")] selection: Option<BTreeMap<String, Value>> }
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)] BuildDecision { id: String, label: String, kind: BuildDecisionKind, options: Vec<BuildDecisionOption>, evidence: String, #[serde(skip_serializing_if = "Option::is_none")] suggested_selection: Option<String> }
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)] RepoVariantOption { id: String, label: String, path: String, stl_count: usize, file_count: usize, #[serde(default)] deprecated: bool }
    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)] RepoVariantCandidate { group_id: String, dir: String, kind: BuildDecisionKind, options: Vec<RepoVariantOption>, reason: String, #[serde(default)] suggested_option: Option<String> }
    #[derive(Clone, Debug, Default, PartialEq, Eq)] GuideExtractInput { open_questions: Vec<String>, replacements: Vec<String>, required_addons: Vec<String> }
    #[derive(Clone, Debug, PartialEq, Eq, Deserialize)] CuratedDecisionOptionInput { id: String, #[serde(default)] label: Option<String>, #[serde(default)] selection: Option<BTreeMap<String, Value>> }
    #[derive(Clone, Debug, PartialEq, Eq, Deserialize)] CuratedDecisionInput { id: String, #[serde(default)] kind: Option<String>, #[serde(default)] label: Option<String>, #[serde(default)] options: Vec<CuratedDecisionOptionInput> }
    #[derive(Clone, Debug, Default)] BuildDecisionsInput<'a> { variant_candidates: &'a [RepoVariantCandidate], guide_extract: Option<&'a GuideExtractInput>, guide_text: Option<&'a str>, user_constraints: Option<&'a str>, curated_decisions: &'a [CuratedDecisionInput], source_name: Option<&'a str> }
    #[derive(Clone, Debug, PartialEq, Eq, Serialize)] BuildDecisionsResult { decisions: Vec<BuildDecision>, notes: Vec<String>, method: &'static str }
}

impl From<&guide::Extract> for GuideExtractInput {
    fn from(ext: &guide::Extract) -> Self {
        Self {
            open_questions: ext
                .open_questions()
                .iter()
                .map(|q| (*q).to_owned())
                .collect(),
            replacements: ext.replacements().to_vec(),
            required_addons: ext.required_addons().to_vec(),
        }
    }
}

fn sha24(input: &str, len: usize) -> String {
    hex::encode(Sha256::digest(input.as_bytes()))[..len].to_owned()
}

fn snake_slug(value: &str, split_camel: bool) -> String {
    let (mut out, mut prev_us, mut prev_ld) = (String::with_capacity(value.len()), true, false);
    for ch in value.chars() {
        if ch.is_ascii_alphanumeric() {
            if split_camel && ch.is_ascii_uppercase() && prev_ld && !prev_us {
                out.push('_');
            }
            out.push(ch.to_ascii_lowercase());
            prev_us = false;
            prev_ld = ch.is_ascii_lowercase() || ch.is_ascii_digit();
        } else if !prev_us {
            out.push('_');
            prev_us = true;
            prev_ld = false;
        } else {
            prev_ld = false;
        }
    }
    while out.ends_with('_') {
        out.pop();
    }
    out
}

fn cap1<'a>(r: Option<&Regex>, s: &'a str) -> Option<&'a str> {
    r.and_then(|x| x.find(s))
        .and_then(|m| m.group(1).or_else(|| m.group(2)))
        .map(|g| &s[g])
}

fn classify_url(raw: &str) -> Result<BuildEvidence, InvalidBuildUrl> {
    let BuildUrl { normalized, class } =
        build_url::classify(raw).ok_or_else(|| InvalidBuildUrl {
            url: raw.to_owned(),
        })?;
    let is_model = matches!(class, UrlClass::ModelPage);
    let (kind, source_role, sync_status) = match class {
        UrlClass::ModelPage => (EvidenceKind::ModelSource, None, None),
        UrlClass::Git { .. } => (
            EvidenceKind::Mod,
            Some(SourceRole::Addon),
            Some(SyncStatus::Pending),
        ),
        UrlClass::Link => (EvidenceKind::InformationalEvidence, None, None),
    };
    let input_kind = Some(if is_model {
        EvidenceInputKind::ModelPage
    } else {
        EvidenceInputKind::Url
    });
    Ok(BuildEvidence {
        id: sha24(&normalized, 20),
        url: raw.to_owned(),
        normalized_url: normalized,
        kind,
        input_kind,
        upload_required: is_model.then_some(true),
        source_role,
        sync_status,
    })
}

fn classify_evidence_from_request(request: &str, mut ev: BuildEvidence) -> BuildEvidence {
    let (Some(split_re), Ok(parsed)) = (
        re!(r"\b(?:then|and)\b|[,.;]"),
        Url::parse(&ev.normalized_url),
    ) else {
        return ev;
    };
    let owner = parsed
        .path()
        .split('/')
        .find(|s| !s.is_empty())
        .map(str::to_lowercase);
    let terms: Vec<_> = parsed
        .path()
        .split(['/', '_', '.', '-'])
        .map(str::to_lowercase)
        .filter(|s| s.len() >= 3 && !matches!(s.as_str(), "github" | "repository" | "repo"))
        .collect();
    let (mut best, mut last, mut idx) = (None::<(Reverse<usize>, usize, usize, String)>, 0, 0);
    for m in split_re
        .find_iter(request)
        .map(Some)
        .chain(std::iter::once(None))
    {
        let end = m.as_ref().map_or(request.len(), |x| x.range().start);
        let low = request[last..end].to_lowercase();
        last = m.as_ref().map_or(request.len(), |x| x.range().end);
        let hits = terms.iter().filter(|t| low.contains(t.as_str())).count();
        let role = usize::from(re!(PAT_ROLE).is_some_and(|r| r.find(&low).is_some()));
        let own = usize::from(
            owner
                .as_deref()
                .is_some_and(|o| !o.is_empty() && low.contains(o)),
        ) * 100;
        let key = (Reverse(own + hits * 10 + role), idx, hits, low);
        if best.as_ref().is_none_or(|b| (key.0, key.1) < (b.0, b.1)) {
            best = Some(key);
        }
        idx += 1;
    }
    let Some((_, _, hits, low)) = best else {
        return ev;
    };
    if hits == 0 {
        return ev;
    }
    if re!(PAT_OVL, "").is_some_and(|r| r.find(&low).is_some()) {
        ev.kind = EvidenceKind::VendorOverlay;
        ev.source_role = Some(SourceRole::Overlay);
    } else if re!(PAT_CAN, "").is_some_and(|r| r.find(&low).is_some()) {
        ev.kind = EvidenceKind::CanonicalDesign;
        ev.source_role = Some(SourceRole::StructuralBase);
    } else if re!(r"\b(?:mod|addon|add-on)\b", "").is_some_and(|r| r.find(&low).is_some()) {
        ev.kind = EvidenceKind::Mod;
        ev.source_role = Some(SourceRole::Addon);
    }
    ev
}

fn slot_pattern_label(slot: &str) -> String {
    let (mut out, mut sep) = (String::new(), false);
    for ch in slot.chars() {
        match ch {
            '_' | '-' if !sep => {
                out.push_str("[ _-]?");
                sep = true;
            }
            '_' | '-' => {}
            _ => {
                sep = false;
                if r"\.^$|?*+()[]{}".contains(ch) {
                    out.push('\\');
                }
                out.push(ch);
            }
        }
    }
    out
}

/// Extract shape-based requirements and classified URL evidence from a build request.
pub fn analyze_build_request(
    request: &str,
    urls: &[String],
    known_slots: &[String],
) -> Result<BuildRequestAnalysis, InvalidBuildUrl> {
    let mut reqs = Vec::new();
    if let Some(p) = cap1(re!(PAT_PROJ), request)
        && !re_has!(r"^(?:this|that|these|those)\b", p.trim())
    {
        push_r! { reqs; "project", p };
    }
    for (k, pat) in [
        (
            "revision",
            re!(r"\d(r\d+)\b|\b(r\d+|v\d+(?:\.\d+)+|rev\s*\d+)\b"),
        ),
        ("size", re!(r"\b(\d{3})\s*mm\b")),
        ("transport", re!(r"\b(usb|can(?:bus)?|ethernet|wifi)\b")),
        ("umbilical", re!(r"\b(usb|can(?:bus)?)\s+umbilical\b")),
    ] {
        if let Some(v) = cap1(pat, request) {
            push_r! { reqs; k, v };
        }
    }
    for slot in known_slots {
        let pat = format!(
            r"\b{}\b\s*[:=]?\s*([\w][\w .+-]{{0,40}}?)(?=\s+and\s|\s*[,;]|\.(?!\d)|$)",
            slot_pattern_label(slot)
        );
        if let Some(v) = cap1(Regex::with_flags(&pat, "i").ok().as_ref(), request) {
            push_r! { reqs; slot, v.trim_end_matches(['.', ',', ';']) };
        }
    }
    for m in re!(PAT_COL).into_iter().flat_map(|r| r.find_iter(request)) {
        if let (Some(a), Some(b)) = (m.group(1), m.group(2)) {
            push_r! { reqs; format!("color_{}", request[a].to_lowercase()), &request[b] };
        }
    }
    for (i, r) in re!(PAT_FEAT)
        .into_iter()
        .flat_map(|r| r.find_iter(request))
        .filter_map(|m| m.group(1))
        .enumerate()
    {
        push_r! { reqs; format!("requested_feature_{}", i + 1), &request[r] };
    }
    let mut evidence = Vec::with_capacity(urls.len());
    for raw in urls {
        evidence.push(classify_evidence_from_request(request, classify_url(raw)?));
    }
    Ok(BuildRequestAnalysis {
        special_request: request.to_owned(),
        requirements: reqs,
        evidence,
    })
}

fn slot_name(value: &str) -> String {
    let s = snake_slug(value, true);
    if s.is_empty() {
        "general_parts".into()
    } else {
        s
    }
}

/// Extract `slot -> normalized product/variant aliases` from a kit catalog JSON document.
pub fn catalog_slot_aliases(catalog: &Value) -> BTreeMap<String, Vec<String>> {
    let mut out = BTreeMap::new();
    let Some(cats) = catalog["addon_categories"].as_object() else {
        return out;
    };
    for (slot, cat) in cats {
        let mut aliases = Vec::new();
        for src in cat["sources"].as_array().into_iter().flatten() {
            for field in ["name", "variant_id", "label"] {
                if let Some(raw) = src[field].as_str() {
                    let alias = snake_slug(raw.trim(), false);
                    if alias.len() >= 3 && !aliases.contains(&alias) {
                        aliases.push(alias);
                    }
                }
            }
        }
        if !aliases.is_empty() {
            out.insert(slot.clone(), aliases);
        }
    }
    out
}

fn suggested_slot(
    path: &str,
    known: &HashSet<&str>,
    aliases: &BTreeMap<String, Vec<String>>,
) -> (String, ContributionConfidence) {
    let s = slot_name(path);
    for (slot, list) in aliases {
        if known.contains(slot.as_str())
            && list.iter().any(|t| !t.is_empty() && s.contains(t.as_str()))
        {
            return (slot.clone(), ContributionConfidence::High);
        }
    }
    for (slot, terms) in SLOT_TERMS {
        if known.contains(slot) && terms.iter().any(|t| s.contains(t)) {
            return (slot.to_owned(), ContributionConfidence::High);
        }
    }
    let parts: Vec<_> = path.split('/').filter(|x| !x.is_empty()).collect();
    for seg in &parts[..parts.len().saturating_sub(1)] {
        let cand = slot_name(seg);
        if !GENERIC_SEGMENTS.contains(&cand.as_str()) {
            return (cand, ContributionConfidence::Medium);
        }
    }
    ("general_parts".into(), ContributionConfidence::Low)
}

/// Suggest slot responsibilities and path scopes from a Source's printable file paths.
pub fn suggest_source_contributions(
    evidence_id: &str,
    source_name: &str,
    printable_paths: &[String],
    known_slots: &[String],
    slot_aliases: &BTreeMap<String, Vec<String>>,
) -> Vec<SourceContribution> {
    let known: HashSet<&str> = known_slots.iter().map(String::as_str).collect();
    let mut groups: BTreeMap<String, (ContributionConfidence, BTreeSet<String>, usize)> =
        BTreeMap::new();
    for raw in printable_paths {
        let norm = raw.replace('\\', "/");
        let parts: Vec<_> = norm.split('/').filter(|s| !s.is_empty()).collect();
        if parts.is_empty() {
            continue;
        }
        let dir = parts[..parts.len() - 1].join("/");
        let (slot, conf) = suggested_slot(&norm, &known, slot_aliases);
        let g = groups
            .entry(slot)
            .or_insert_with(|| (conf, BTreeSet::new(), 0));
        g.2 += 1;
        g.1.insert(if dir.is_empty() {
            parts[0].to_owned()
        } else {
            format!("{dir}/**")
        });
        if conf == ContributionConfidence::High {
            g.0 = ContributionConfidence::High;
        }
    }
    groups.into_iter().map(|(slot, (confidence, scopes, count))| {
        let path_scopes: Vec<_> = scopes.into_iter().collect();
        let id = sha24(&format!("{evidence_id}\0{slot}\0{}", path_scopes.join("\0")), 24);
        let s = if count == 1 { "" } else { "s" };
        let evidence_text = format!("{source_name} contains {count} printable file{s} under the proposed {slot} responsibility.");
        SourceContribution { id, evidence_id: evidence_id.to_owned(), slot, path_scopes, confidence, responsibility: ContributionResponsibility::PrintableParts, evidence_text, status: ContributionStatus::Proposed }
    }).collect()
}

/// Check whether each requirement is represented by included draft parts via >2-char token matching.
pub fn audit_build_coverage(
    plan_id: i64,
    draft_id: Option<i64>,
    requirements: &[BuildRequirement],
    parts: &[AuditPart],
) -> BuildCoverageAudit {
    let inc: Vec<_> = parts.iter().filter(|p| p.included).collect();
    let (mut coverage, mut uncovered) = (Vec::with_capacity(requirements.len()), Vec::new());
    for r in requirements {
        let key = format!("{} {}", r.key, r.value).to_lowercase();
        let (mut part_ids, mut evidence) = (Vec::new(), Vec::new());
        for p in &inc {
            let hay = format!(
                "{} {} {}",
                p.filename,
                p.relative_path,
                p.requirement.as_deref().unwrap_or("")
            )
            .to_lowercase();
            if hay
                .split_whitespace()
                .any(|t| t.chars().count() > 2 && key.contains(t))
            {
                part_ids.push(p.id);
                if evidence.len() < 10 {
                    evidence.push(p.relative_path.clone());
                }
            }
        }
        if part_ids.is_empty() {
            uncovered.push(r.key.clone());
        }
        coverage.push(CoverageItem {
            represented: !part_ids.is_empty(),
            requirement: r.clone(),
            part_ids,
            evidence,
        });
    }
    BuildCoverageAudit {
        plan_id,
        draft_id,
        coverage,
        uncovered,
    }
}

pub fn slugify_tree_path(raw: &str) -> String {
    snake_slug(raw, false).chars().take(64).collect()
}

fn humanize_dir_label(dir: &str) -> String {
    let base = dir.rsplit('/').next().unwrap_or(dir);
    let words: Vec<_> = base.split(['_', '-']).filter(|s| !s.is_empty()).collect();
    if words.is_empty() {
        dir.to_owned()
    } else {
        words.join(" ").trim().to_owned()
    }
}

fn humanize_board_label(tok: &str) -> String {
    let t = tok.trim();
    if t.eq_ignore_ascii_case("slb") || re_has!(r"solo\s*lane\s*board", t) {
        "Solo Lane Board (SLB)".into()
    } else if t.eq_ignore_ascii_case("mmb") {
        "MMB (reuse)".into()
    } else {
        t.into()
    }
}

fn decision_from_candidate(cand: &RepoVariantCandidate) -> BuildDecision {
    let mods = cand.kind == BuildDecisionKind::OptionalMod && cand.options.len() > 1;
    let mut opts = Vec::with_capacity(cand.options.len() + 1);
    for o in &cand.options {
        let p = if o.path.is_empty() {
            &cand.dir
        } else {
            &o.path
        };
        let dep = if o.deprecated { " [deprecated]" } else { "" };
        let sk = if mods {
            slugify_tree_path(&o.path)
        } else {
            cand.group_id.clone()
        };
        let sv = if cand.kind == BuildDecisionKind::OptionalMod {
            "include"
        } else {
            &o.id
        };
        let ev = Some(format!(
            "{p} — {} STL(s), {} file(s){dep}",
            o.stl_count, o.file_count
        ));
        opts.push(opt_m! { &o.id, &o.label, ev, kv_m!(&sk, sv) });
    }
    let mut sug = cand.suggested_option.clone();
    if mods {
        opts.insert(
            0,
            opt_m! { "none", "No optional mods", None, Some(BTreeMap::new()) },
        );
        sug.get_or_insert_with(|| "none".into());
    } else if cand.kind == BuildDecisionKind::OptionalMod && opts.len() == 1 {
        opts.insert(
            0,
            opt_m! { "skip", "Skip (stock parts)", None, kv_m!(&cand.group_id, "skip") },
        );
        sug.get_or_insert_with(|| "skip".into());
    }
    dec_m! { &cand.group_id, humanize_dir_label(&cand.dir), cand.kind, opts, &cand.reason, sug }
}

fn guide_boards(text: &str) -> Vec<(String, String)> {
    let (mut boards, mut seen) = (Vec::new(), HashSet::new());
    let slug = |r: &str| {
        r.chars()
            .filter(char::is_ascii_alphanumeric)
            .map(|c| c.to_ascii_lowercase())
            .collect::<String>()
    };
    if let Some(re) = re!(r"\b(?:EBB|SHT|MMB|SLB|BTT)(?:[-_]?\w+)?\b") {
        for m in re.find_iter(text) {
            let (raw, id) = (&text[m.range()], slug(&text[m.range()]));
            if id.len() >= 3 && seen.insert(id.clone()) {
                boards.push((id, raw.to_owned()));
            }
        }
    }
    if re_has!(r"\bSolo\s+Lane\s+Board\b", text) && seen.insert("slb".into()) {
        boards.push(("slb".into(), "SLB".into()));
    }
    let (ctx, near) = (
        re!(r"\b(?:board|electronics|controller|MCU|PCB)\b"),
        re!(r"\b([A-Z]{2,}\d{2,}[A-Z0-9]*)\b", ""),
    );
    if let (Some(ctx), Some(near)) = (ctx, near) {
        for s in text
            .split(['.', '!', '?', '\n'])
            .filter(|s| ctx.find(s).is_some())
        {
            for r in near.find_iter(s).filter_map(|m| m.group(1)) {
                let (raw, id) = (&s[r.clone()], slug(&s[r]));
                let v_tag =
                    id.starts_with('v') && id.as_bytes().get(1).is_some_and(u8::is_ascii_digit);
                if (3..=16).contains(&id.len())
                    && !v_tag
                    && !id.starts_with("vt")
                    && seen.insert(id.clone())
                {
                    boards.push((id, raw.to_owned()));
                }
            }
        }
    }
    boards
}

/// Mine electronics board and lane-count config decisions from guide prose without kit-name literals.
pub fn config_decisions_from_guide_text(guide_text: &str) -> Vec<BuildDecision> {
    let text = guide_text.trim();
    if text.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let boards = guide_boards(text);
    if boards.len() >= 2 {
        let opts = boards.into_iter().map(|(id, raw)| opt_m! { &id, humanize_board_label(&raw), Some(format!("Guide mentions {raw} as compatible electronics")), kv_m!("electronics_board", &id) }).collect();
        out.push(dec_m! { "electronics_board", "Which electronics board per lane?", BuildDecisionKind::Config, opts, EV_ELEC, None });
    }
    if re_has!(r"\blanes?\b", text) && re_has!(PAT_LANES, text) {
        let opts = (1..=5).map(|n| opt_m! { n.to_string(), format!("{n} lane{}", if n == 1 { "" } else { "s" }), Some("Guide describes lane/modular count".into()), kv_m!("lane_count", n.to_string()) }).collect();
        out.push(dec_m! { "lane_count", "How many lanes are you building?", BuildDecisionKind::Config, opts, EV_LANE, None });
    }
    out
}

/// Parse curated `decisions.yaml` rows (already converted to JSON) into [`CuratedDecisionInput`] values.
pub fn parse_curated_decisions_value(raw: &Value) -> Vec<CuratedDecisionInput> {
    let Some(arr) = raw.as_array() else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|r| serde_json::from_value::<CuratedDecisionInput>(r.clone()).ok())
        .filter(|r| !r.id.trim().is_empty())
        .collect()
}

fn decisions_from_curated(
    curated: &[CuratedDecisionInput],
    source_name: &str,
) -> Vec<BuildDecision> {
    let mut out = Vec::new();
    let ev_opt = Some(format!("Domain pack decisions.yaml for {source_name}"));
    let ev = format!("Curated decision candidates from domain pack ({source_name}).");
    for row in curated {
        let kind = match row.kind.as_deref() {
            Some("variant") => BuildDecisionKind::Variant,
            Some("optional_mod") => BuildDecisionKind::OptionalMod,
            _ => BuildDecisionKind::Config,
        };
        let mut opts = Vec::new();
        for o in row.options.iter().filter(|o| !o.id.trim().is_empty()) {
            let sel = o.selection.clone().or_else(|| kv_m!(&row.id, &o.id));
            opts.push(opt_m! { &o.id, o.label.as_deref().unwrap_or(&o.id), ev_opt.clone(), sel });
        }
        if !opts.is_empty() {
            out.push(
                dec_m! { &row.id, row.label.as_deref().unwrap_or(&row.id), kind, opts, &ev, None },
            );
        }
    }
    out
}

fn apply_user_constraints(decisions: &mut [BuildDecision], user_constraints: &str) {
    let lower = user_constraints.to_lowercase();
    if lower.trim().is_empty() {
        return;
    }
    for d in decisions {
        if d.id == "electronics_board" || re_has!(r"electronics|board", &d.label) {
            for o in &d.options {
                let pat = format!(
                    r"\b{}s?\b",
                    slot_pattern_label(&o.id).replace("[ _-]?", "[-_ ]?")
                );
                if Regex::with_flags(&pat, "i")
                    .ok()
                    .is_some_and(|r| r.find(&lower).is_some())
                {
                    d.suggested_selection = Some(o.id.clone());
                    break;
                }
            }
        }
        if (d.id == "lane_count" || re_has!(r"lanes?", &d.label))
            && let Some(id) = cap1(re!(r"\b(\d+)\s*lanes?\b", ""), &lower)
            && d.options.iter().any(|o| o.id == id)
        {
            d.suggested_selection = Some(id.to_owned());
        }
    }
}

/// Build a kit-selection merge map from decisions with `suggested_selection`, skipping `"none"` / `"skip"`.
pub fn selections_from_suggested_decisions(decisions: &[BuildDecision]) -> BTreeMap<String, Value> {
    let mut out = BTreeMap::new();
    for d in decisions {
        if let Some(sug) = d.suggested_selection.as_deref()
            && let Some(o) = d.options.iter().find(|o| o.id == sug)
            && let Some(sel) = o.selection.as_ref().filter(|s| !s.is_empty())
            && o.id != "none"
            && o.id != "skip"
        {
            out.extend(sel.iter().map(|(k, v)| (k.clone(), v.clone())));
        }
    }
    out
}

/// Heuristic candidate build decisions from repo variants, guide text/extract, curated YAML, and user constraints.
pub fn detect_build_decisions_heuristic(input: &BuildDecisionsInput<'_>) -> BuildDecisionsResult {
    let mut decisions = config_decisions_from_guide_text(input.guide_text.unwrap_or_default());
    let mut seen: HashSet<String> = decisions.iter().map(|d| d.id.clone()).collect();
    if let Some(name) = input.source_name.map(str::trim).filter(|s| !s.is_empty()) {
        for d in decisions_from_curated(input.curated_decisions, name) {
            if decisions.len() < MAX_DECISIONS && seen.insert(d.id.clone()) {
                decisions.push(d);
            }
        }
    }
    for cand in input.variant_candidates {
        if decisions.len() >= MAX_DECISIONS {
            break;
        }
        decisions.push(decision_from_candidate(cand));
    }
    let mut notes = Vec::new();
    if let Some(ext) = input.guide_extract {
        let q_opts = vec![
            opt_m! { "yes", "Yes", None, None },
            opt_m! { "no", "No", None, None },
        ];
        for (idx, q) in ext
            .open_questions
            .iter()
            .take(MAX_GUIDE_QUESTIONS)
            .enumerate()
        {
            if decisions.len() >= MAX_DECISIONS {
                break;
            }
            let ev = format!(
                "Guide open question (untrusted): {}",
                q.chars().take(200).collect::<String>()
            );
            let lbl: String = q.chars().take(140).collect();
            decisions.push(dec_m! { format!("guide_question_{}", idx + 1), lbl, BuildDecisionKind::Config, q_opts.clone(), ev, None });
        }
        for r in ext.replacements.iter().take(4) {
            notes.push(format!("Guide mentions replacement: {r}"));
        }
        if !ext.required_addons.is_empty() {
            let joined = ext.required_addons.join(", ");
            notes.push(format!(
                "Guide lists required addons (use add_addon, not kit selections): {joined}"
            ));
        }
    }
    if let Some(constraints) = input.user_constraints {
        apply_user_constraints(&mut decisions, constraints);
    }
    notes.push(
        if decisions.is_empty() {
            NOTE_EMPTY
        } else {
            NOTE_ASK
        }
        .into(),
    );
    BuildDecisionsResult {
        decisions,
        notes,
        method: "heuristic",
    }
}
