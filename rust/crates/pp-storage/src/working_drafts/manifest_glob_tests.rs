use super::super::observation::BuilderGlob;
use super::{
    Glob, canonicalize_regex_unit, dot_matches, find_masked, find_short_masked, fits,
    wildcard_matches,
};
use crate::manifest_text::{JsText, ManifestText};
use serde_json::Value;
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::hint::black_box;
use std::ops::RangeInclusive;
use std::time::{Duration, Instant};

// Unicode 18.0 code point ranges unassigned in Node's ICU 78.3 (Unicode 17.0)
// case tables (`manifest-case-node.jsonl`), per GRE-1936.
const UNICODE_18_NEWLY_ASSIGNED: &[RangeInclusive<char>] = &[
    '\u{558}'..='\u{558}',
    '\u{58B}'..='\u{58C}',
    '\u{5C8}'..='\u{5C9}',
    '\u{B53}'..='\u{B54}',
    '\u{1ADE}'..='\u{1ADF}',
    '\u{1AEC}'..='\u{1AF0}',
    '\u{208F}'..='\u{208F}',
    '\u{209D}'..='\u{209F}',
    '\u{A7DD}'..='\u{A7DD}',
    '\u{A7E2}'..='\u{A7E2}',
    '\u{AB6C}'..='\u{AB6D}',
    '\u{107BB}'..='\u{107BF}',
    '\u{10EC9}'..='\u{10ECF}',
    '\u{10EF0}'..='\u{10EF9}',
    '\u{11DF0}'..='\u{11DF0}',
    '\u{1D127}'..='\u{1D128}',
    '\u{1D25B}'..='\u{1D25C}',
    '\u{1D6A6}'..='\u{1D6A6}',
    '\u{1DF1F}'..='\u{1DF24}',
    '\u{1DF2B}'..='\u{1DF7F}',
    '\u{1DF90}'..='\u{1DF96}',
    '\u{1DFCD}'..='\u{1DFFF}',
];

const _: () = {
    assert!(UNICODE_18_NEWLY_ASSIGNED.len() == 22);
    let mut index = 0;
    while index < UNICODE_18_NEWLY_ASSIGNED.len() {
        let range = &UNICODE_18_NEWLY_ASSIGNED[index];
        assert!((*range.start() as u32) <= (*range.end() as u32));
        if index > 0 {
            let prev = &UNICODE_18_NEWLY_ASSIGNED[index - 1];
            assert!((*prev.end() as u32) < (*range.start() as u32));
        }
        index += 1;
    }
};

fn is_unicode_18_newly_assigned(c: char) -> bool {
    UNICODE_18_NEWLY_ASSIGNED
        .binary_search_by(|range| {
            if c < *range.start() {
                Ordering::Greater
            } else if c > *range.end() {
                Ordering::Less
            } else {
                Ordering::Equal
            }
        })
        .is_ok()
}

fn is_permitted_unicode_18_case_mismatch(
    unicode_version: (u8, u8, u8),
    scalar: Option<char>,
    node_absent: bool,
) -> bool {
    unicode_version >= (18, 0, 0) && node_absent && scalar.is_some_and(is_unicode_18_newly_assigned)
}

struct NodeCaseTables {
    ignore_case: BTreeMap<u16, u16>,
    lowercase: BTreeMap<u32, Vec<u16>>,
}

impl NodeCaseTables {
    fn load() -> Result<Self, String> {
        let mut raw = BTreeMap::<String, BTreeMap<u32, Value>>::new();
        for row in include_str!("../../tests/fixtures/manifest-case-node.jsonl").lines() {
            let (block, entries): (String, Vec<(u32, Value)>) =
                serde_json::from_str(row).map_err(|err| err.to_string())?;
            let (kind, _) = block
                .split_once(' ')
                .ok_or_else(|| format!("malformed block header: {block}"))?;
            raw.entry(kind.to_owned()).or_default().extend(entries);
        }
        let raw_ignore_case = raw
            .get("ignore-case")
            .ok_or_else(|| String::from("missing ignore-case table"))?;
        let mut ignore_case = BTreeMap::new();
        for (&unit, value) in raw_ignore_case {
            let unit = u16::try_from(unit).map_err(|err| err.to_string())?;
            let raw_expected = value
                .as_u64()
                .ok_or_else(|| format!("non-integer ignore-case value for {unit:#x}"))?;
            let expected = u16::try_from(raw_expected).map_err(|err| err.to_string())?;
            ignore_case.insert(unit, expected);
        }
        let raw_lowercase = raw
            .get("lowercase")
            .ok_or_else(|| String::from("missing lowercase table"))?;
        let mut lowercase = BTreeMap::new();
        for (&scalar, value) in raw_lowercase {
            let expected: Vec<u16> =
                serde_json::from_value(value.clone()).map_err(|err| err.to_string())?;
            lowercase.insert(scalar, expected);
        }
        Ok(Self {
            ignore_case,
            lowercase,
        })
    }
}

fn collect_node_case_mismatches(
    tables: &NodeCaseTables,
    unicode_version: (u8, u8, u8),
    mut canonicalize: impl FnMut(u16) -> u16,
    mut to_lowercase_utf16: impl FnMut(char) -> Vec<u16>,
) -> Vec<String> {
    let mut mismatches = Vec::new();
    for range in UNICODE_18_NEWLY_ASSIGNED {
        for scalar in range.clone() {
            let code_point = u32::from(scalar);
            if let Ok(unit) = u16::try_from(code_point)
                && let Some(expected) = tables.ignore_case.get(&unit)
            {
                mismatches.push(format!(
                    "fixture unexpectedly maps /i {unit:#06x} -> {expected:#06x}"
                ));
            }
            if let Some(expected) = tables.lowercase.get(&code_point) {
                mismatches.push(format!(
                    "fixture unexpectedly maps toLowerCase {code_point:#x} -> {expected:x?}"
                ));
            }
        }
    }
    // A non-unicode /i RegExp matches two units when they canonicalize equally;
    // Node pins each unit to the smallest unit in its class.
    let mut smallest = BTreeMap::new();
    for unit in 0..=u16::MAX {
        smallest.entry(canonicalize(unit)).or_insert(unit);
    }
    for unit in 0..=u16::MAX {
        let node_entry = tables.ignore_case.get(&unit).copied();
        let expected = node_entry.unwrap_or(unit);
        let actual = smallest[&canonicalize(unit)];
        if actual != expected
            && !is_permitted_unicode_18_case_mismatch(
                unicode_version,
                char::from_u32(u32::from(unit)),
                node_entry.is_none(),
            )
        {
            mismatches.push(format!(
                "/i {unit:#06x}: Node {expected:#06x}, Rust {actual:#06x}"
            ));
        }
    }
    for scalar in (0..=0x10_ffff).filter_map(char::from_u32) {
        let code_point = u32::from(scalar);
        let node_entry = tables.lowercase.get(&code_point);
        let expected: Vec<u16> = node_entry
            .cloned()
            .unwrap_or_else(|| scalar.encode_utf16(&mut [0; 2]).to_vec());
        let actual = to_lowercase_utf16(scalar);
        if actual != expected
            && !is_permitted_unicode_18_case_mismatch(
                unicode_version,
                Some(scalar),
                node_entry.is_none(),
            )
        {
            mismatches.push(format!(
                "toLowerCase {code_point:#x}: Node {expected:x?}, Rust {actual:x?}"
            ));
        }
    }
    mismatches
}

#[test]
fn builder_globs_match_node_differential_corpus() {
    let corpus = include_str!("../../tests/fixtures/manifest-globs-node.jsonl");
    let mut mismatches = Vec::new();
    for (index, row) in corpus.lines().enumerate() {
        let (name, units, key, expected): (String, Vec<u16>, String, bool) =
            serde_json::from_str(row).unwrap();
        let pattern = ManifestText(JsText::from_units(units));
        let actual = BuilderGlob::new(&pattern).matches(&key);
        if actual != expected {
            mismatches.push(format!(
                "row {index} ({name}): {:?}, {key:?}: expected {expected}, got {actual}",
                pattern.units()
            ));
        }
    }
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
}

#[test]
fn builder_glob_case_mappings_match_node_tables() {
    let tables = NodeCaseTables::load().unwrap();
    let mismatches = collect_node_case_mismatches(
        &tables,
        char::UNICODE_VERSION,
        canonicalize_regex_unit,
        |scalar| {
            scalar
                .to_lowercase()
                .collect::<String>()
                .encode_utf16()
                .collect()
        },
    );
    assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
}

#[test]
fn unicode_18_newly_assigned_exemptions_are_version_and_range_bounded() {
    let mut matched = 0usize;
    for scalar in (0..=0x10_ffff).filter_map(char::from_u32) {
        let expected = UNICODE_18_NEWLY_ASSIGNED
            .iter()
            .any(|range| range.contains(&scalar));
        assert_eq!(
            is_unicode_18_newly_assigned(scalar),
            expected,
            "binary search disagreed at U+{:04X}",
            u32::from(scalar)
        );
        matched += usize::from(expected);
    }
    assert_eq!(matched, 199);
    assert!(!is_unicode_18_newly_assigned('\u{557}'));
    assert!(is_unicode_18_newly_assigned('\u{558}'));
    assert!(!is_unicode_18_newly_assigned('\u{559}'));
    assert!(!is_unicode_18_newly_assigned('\u{A7DC}'));
    assert!(is_unicode_18_newly_assigned('\u{A7DD}'));
    assert!(is_unicode_18_newly_assigned('\u{1DFFF}'));
    assert!(!is_unicode_18_newly_assigned('\u{1E000}'));

    assert!(!is_permitted_unicode_18_case_mismatch(
        (17, 0, 0),
        Some('\u{A7DD}'),
        true
    ));
    assert!(!is_permitted_unicode_18_case_mismatch(
        (17, 9, 9),
        Some('\u{A7DD}'),
        true
    ));
    assert!(is_permitted_unicode_18_case_mismatch(
        (18, 0, 0),
        Some('\u{A7DD}'),
        true
    ));
    assert!(!is_permitted_unicode_18_case_mismatch(
        (18, 0, 0),
        Some('\u{A7DD}'),
        false
    ));
    assert!(!is_permitted_unicode_18_case_mismatch(
        (18, 0, 0),
        None,
        true
    ));
    assert!(!is_permitted_unicode_18_case_mismatch(
        (18, 0, 0),
        Some('\u{0277}'),
        true
    ));

    let tables = NodeCaseTables::load().unwrap();
    let u18_canonicalize = |unit: u16| match unit {
        0x0277 => 0xA7DD,
        0x027C => 0xA7E2,
        0xAB4B => 0xAB6C,
        0xAB4C => 0xAB6D,
        other => canonicalize_regex_unit(other),
    };
    let u18_lowercase = |scalar: char| match scalar {
        '\u{A7DD}' => vec![0x0277],
        '\u{A7E2}' => vec![0x027C],
        '\u{AB6C}' => vec![0xAB4B],
        '\u{AB6D}' => vec![0xAB4C],
        other => other
            .to_lowercase()
            .collect::<String>()
            .encode_utf16()
            .collect(),
    };

    let mismatches_on_17 =
        collect_node_case_mismatches(&tables, (17, 0, 0), u18_canonicalize, u18_lowercase);
    assert_eq!(
        mismatches_on_17,
        vec![
            "/i 0xa7dd: Node 0xa7dd, Rust 0x0277",
            "/i 0xa7e2: Node 0xa7e2, Rust 0x027c",
            "/i 0xab6c: Node 0xab6c, Rust 0xab4b",
            "/i 0xab6d: Node 0xab6d, Rust 0xab4c",
            "toLowerCase 0xa7dd: Node [a7dd], Rust [277]",
            "toLowerCase 0xa7e2: Node [a7e2], Rust [27c]",
            "toLowerCase 0xab6c: Node [ab6c], Rust [ab4b]",
            "toLowerCase 0xab6d: Node [ab6d], Rust [ab4c]",
        ]
    );

    let mismatches_on_18 =
        collect_node_case_mismatches(&tables, (18, 0, 0), u18_canonicalize, u18_lowercase);
    assert!(
        mismatches_on_18.is_empty(),
        "{}",
        mismatches_on_18.join("\n")
    );

    let extra_drift = collect_node_case_mismatches(
        &tables,
        (18, 0, 0),
        |unit| {
            if unit == 0x0041 {
                0x0042
            } else {
                u18_canonicalize(unit)
            }
        },
        |scalar| {
            if scalar == 'A' {
                vec![0x007a]
            } else {
                u18_lowercase(scalar)
            }
        },
    );
    assert!(
        extra_drift.iter().any(|msg| msg.starts_with("/i 0x0061:")),
        "{extra_drift:?}"
    );
    assert!(
        extra_drift
            .iter()
            .any(|msg| msg.starts_with("toLowerCase 0x41:")),
        "{extra_drift:?}"
    );
}

#[test]
#[ignore = "run in an exclusive landing slot for timing"]
fn builder_glob_backtracking_probe() {
    let key = "a".repeat(30);
    for k in [8, 10, 12, 64] {
        let pattern = ManifestText::from(format!("{}*b", "*a".repeat(k)));
        let mut timings = Vec::new();
        for _ in 0..5 {
            let start = Instant::now();
            assert!(!black_box(
                BuilderGlob::new(black_box(&pattern)).matches(black_box(&key))
            ));
            timings.push(start.elapsed());
        }
        timings.sort();
        eprintln!(
            "k={k}, median={:?}, range={:?}..={:?}, 5 correct non-matches",
            timings[2], timings[0], timings[4]
        );
        let bound = if cfg!(debug_assertions) {
            Duration::from_secs(2)
        } else {
            Duration::from_millis(10)
        };
        assert!(timings[4] < bound, "k={k}: {:?} >= {bound:?}", timings[4]);
    }
}

#[test]
fn builder_glob_rejects_adversarial_stars_within_debug_bound() {
    let pattern = ManifestText::from(format!("{}*b", "*a".repeat(64)));
    let start = Instant::now();
    assert!(!BuilderGlob::new(&pattern).matches(&"a".repeat(30)));
    assert!(start.elapsed() < Duration::from_secs(2));
}

/// `^pattern$` with `*` as `.*` and `?` as `.`, by dynamic programming.
fn regex_matches(pattern: &[u16], key: &[u16]) -> bool {
    let mut row = vec![false; key.len() + 1];
    row[key.len()] = true;
    for unit in pattern.iter().rev() {
        let mut next = vec![false; key.len() + 1];
        for at in (0..=key.len()).rev() {
            let consumed = at < key.len()
                && if *unit == 0x2a || *unit == 0x3f {
                    dot_matches(key[at])
                } else {
                    *unit == key[at]
                };
            next[at] = if *unit == 0x2a {
                row[at] || (consumed && next[at + 1])
            } else {
                consumed && row[at + 1]
            };
        }
        row = next;
    }
    row[0]
}

fn strings(alphabet: &[u16], max_len: u32) -> Vec<Vec<u16>> {
    let mut all = vec![Vec::new()];
    let mut layer = vec![Vec::new()];
    for _ in 0..max_len {
        layer = layer
            .iter()
            .flat_map(|prefix| {
                alphabet.iter().map(move |unit| {
                    let mut next: Vec<u16> = prefix.clone();
                    next.push(*unit);
                    next
                })
            })
            .collect();
        all.extend(layer.iter().cloned());
    }
    all
}

#[test]
fn segment_search_matches_regex_semantics_exhaustively() {
    let patterns = strings(&[0x61, 0x62, 0x0a, 0x3f, 0x2a], 5);
    let keys = strings(&[0x61, 0x62, 0x0a], 6);
    let (mut accepted, mut digest) = (0, 0x811c_9dc5_u32);
    for pattern in &patterns {
        for key in &keys {
            let expected = regex_matches(pattern, key);
            assert_eq!(
                wildcard_matches(pattern, key, &mut 0),
                expected,
                "{pattern:x?}, {key:x?}"
            );
            accepted += usize::from(expected);
            digest = (digest ^ u32::from(expected)).wrapping_mul(0x0100_0193);
        }
    }
    assert_eq!((patterns.len(), keys.len()), (3906, 1093));
    // Node's `RegExp("^" + regex + "$", "i").test`, run over the same pairs in
    // the same order, gives this accept count and FNV-1a digest of outcomes.
    assert_eq!((accepted, digest), (96_409, 0xc528_d672));
}

#[test]
fn segment_search_matches_regex_semantics_on_long_keys() {
    let mut seed = 748_u32;
    let mut next = |bound: usize| {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (seed >> 8) as usize % bound
    };
    let units = [
        0x61, 0x61, 0x61, 0x61, 0x61, 0x61, 0x62, 0x62, 0x62, 0x62, 0x62, 0x2028,
    ];
    let (mut accepted, mut digest) = (0, 0x811c_9dc5_u32);
    for case in 0..4000 {
        let key: Vec<u16> = (0..case % 400).map(|_| units[next(units.len())]).collect();
        // Derive the pattern from the key so about half the cases match.
        let mut pattern = Vec::new();
        let mut at = 0;
        while at < key.len() {
            // Every other pair of cases spaces stars far enough apart that
            // segments outgrow Shift-And and take the NTT search.
            match next(if case % 4 < 2 { 16 } else { 256 }) {
                _ if !dot_matches(key[at]) => {
                    pattern.push(key[at]);
                    at += 1;
                }
                0 => {
                    pattern.push(0x2a);
                    let stop = (at + next(24)).min(key.len());
                    while at < stop && dot_matches(key[at]) {
                        at += 1;
                    }
                }
                1..=3 => {
                    pattern.push(0x3f);
                    at += 1;
                }
                _ => {
                    pattern.push(key[at]);
                    at += 1;
                }
            }
        }
        if case % 2 == 1 && !pattern.is_empty() {
            let at = next(pattern.len());
            pattern[at] = units[next(units.len())];
        }
        let expected = regex_matches(&pattern, &key);
        assert_eq!(
            wildcard_matches(&pattern, &key, &mut 0),
            expected,
            "case {case}: {pattern:x?}, {key:x?}"
        );
        accepted += usize::from(expected);
        digest = (digest ^ u32::from(expected)).wrapping_mul(0x0100_0193);
    }
    // Node gives the same outcomes for the same generator.
    assert_eq!((accepted, digest), (2804, 0xe572_5571));
}

#[test]
fn masked_searches_find_the_leftmost_start() {
    let leftmost = |needle: &[u16], haystack: &[u16]| {
        (0..=haystack.len().checked_sub(needle.len())?)
            .find(|start| fits(needle, &haystack[*start..start + needle.len()], &mut 0))
    };
    let needles: Vec<_> = strings(&[0x61, 0x62, 0x0a, 0x3f], 4)
        .into_iter()
        .filter(|needle| needle.contains(&0x3f))
        .collect();
    let haystacks = strings(&[0x61, 0x62, 0x0a], 6);
    let mut found = 0;
    for needle in &needles {
        for haystack in &haystacks {
            let expected = leftmost(needle, haystack);
            let short = find_short_masked(needle, haystack, &mut 0);
            let long = find_masked(needle, haystack, &mut 0);
            assert_eq!(
                (short, long),
                (expected, expected),
                "{needle:x?}, {haystack:x?}"
            );
            found += usize::from(expected.is_some());
        }
    }
    assert_eq!((needles.len(), haystacks.len(), found), (220, 1093, 35222));
    let mut seed = 870_u32;
    let mut next = |bound: usize| {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (seed >> 8) as usize % bound
    };
    let mut found = 0;
    for case in 0..200 {
        let haystack: Vec<u16> = (0..130 + next(400))
            .map(|_| [0x61, 0x61, 0x61, 0x62, 0x2028][next(5)])
            .collect();
        let start = next(haystack.len() - 129);
        let mut needle = haystack[start..start + 65 + next(haystack.len() - start - 64)].to_vec();
        // Even cases mask units so the copied window still matches; odd cases
        // also change one literal, which usually moves or removes the match.
        for _ in 0..1 + next(needle.len()) {
            let at = next(needle.len());
            if dot_matches(needle[at]) {
                needle[at] = 0x3f;
            }
        }
        if case % 2 == 1 {
            let at = next(needle.len());
            needle[at] = [0x61, 0x62][next(2)];
        }
        if !needle.contains(&0x3f) {
            let at = needle.iter().position(|unit| dot_matches(*unit)).unwrap();
            needle[at] = 0x3f;
        }
        let expected = leftmost(&needle, &haystack);
        assert!(needle.len() > 64);
        assert_eq!(
            find_masked(&needle, &haystack, &mut 0),
            expected,
            "case {case}"
        );
        found += usize::from(expected.is_some());
    }
    assert_eq!(found, 134);
}

#[test]
fn matcher_steps_grow_linearly_for_literal_and_quasilinearly_for_masked_segments() {
    let steps = |pattern: String, key: String| {
        let (matched, work) = Glob::new(&ManifestText::from(pattern)).counted_matches(&key);
        assert!(!matched);
        work
    };
    for (name, family, bound) in [
        (
            "ticket",
            (|n: usize| (format!("*{}b", "a".repeat(n / 2)), "a".repeat(n)))
                as fn(usize) -> (String, String),
            2.1,
        ),
        (
            "literal",
            |n: usize| (format!("*{}b*", "a".repeat(n / 2)), "a".repeat(n)),
            2.1,
        ),
        (
            "short-masked",
            |n: usize| (format!("*{}b*", "a?".repeat(31)), "a".repeat(n)),
            2.1,
        ),
        (
            "masked",
            |n: usize| (format!("*{}b*", "a?".repeat(n / 4)), "a".repeat(n)),
            2.3,
        ),
        (
            "many-masked",
            |n: usize| (format!("*{}b*", "a?*".repeat(n / 8)), "a".repeat(n)),
            2.3,
        ),
    ] {
        let counts: Vec<_> = [2048, 4096, 8192]
            .map(|n| {
                let (pattern, key) = family(n);
                steps(pattern, key)
            })
            .to_vec();
        for pair in counts.windows(2) {
            let ratio = pair[1] as f64 / pair[0] as f64;
            assert!(ratio < bound, "{name}: {counts:?} doubles by {ratio:.2}");
        }
        eprintln!("{name}: steps {counts:?} for n = 2048, 4096, 8192");
    }
}
