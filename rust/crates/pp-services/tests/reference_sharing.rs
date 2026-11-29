use std::collections::BTreeMap;
use std::io::{Cursor, Write};

use pp_services::reference_sharing::{
    BuildManifest, CollectionManifest, GIT_BUNDLE_GITIGNORE, GITIGNORE_FILENAME, MAX_FILE_RULES,
    MAX_LAYERS, MAX_PART_QUANTITY, MAX_PARTS, MAX_REFERENCE_SHARE_BYTES, MAX_SELECTION_ITEMS,
    MAX_SOURCES, MAX_TEXT_CHARS, ManualLocation, PUBLISHER_HOSTS, PublisherLocation,
    README_FILENAME, REFERENCE_SHARE_FILENAME, REFERENCE_SHARE_FORMAT, REFERENCE_SHARE_VERSION,
    ReferenceLayer, ReferencePart, ReferenceShareError, ReferenceShareManifest, ReferenceSource,
    SelectionValue, SourceLocation, SourceRevision, decode_git_bundle, decode_manifest_json,
    decode_manifest_str, encode_git_bundle, encode_manifest_json, is_share_publisher_url,
    is_valid_relative_path, reference_share_warnings, validate_manifest,
};
use serde_json::{Value, json};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, DateTime, ZipArchive, ZipWriter};

fn sample_publisher_source(key: &str) -> ReferenceSource {
    ReferenceSource {
        key: key.to_owned(),
        name: "Milo".to_owned(),
        location: SourceLocation::Publisher(PublisherLocation {
            url: "https://github.com/MillenniumMachines/Milo-V2.0".to_owned(),
        }),
        revision: SourceRevision {
            branch: Some("main".to_owned()),
            tag: Some("v2.0".to_owned()),
            commit: Some("a".repeat(40)),
        },
        file_rules: vec!["STL Files/**".to_owned()],
    }
}

fn sample_manual_source(key: &str) -> ReferenceSource {
    ReferenceSource {
        key: key.to_owned(),
        name: "Local design".to_owned(),
        location: SourceLocation::Manual(ManualLocation {}),
        revision: SourceRevision {
            branch: None,
            tag: None,
            commit: None,
        },
        file_rules: vec!["parts/bracket.stl".to_owned()],
    }
}

fn collection() -> CollectionManifest {
    CollectionManifest {
        format: REFERENCE_SHARE_FORMAT.to_owned(),
        version: REFERENCE_SHARE_VERSION,
        title: "Milo sources".to_owned(),
        sources: vec![sample_manual_source("source-1")],
    }
}

fn build() -> BuildManifest {
    let mut selections = BTreeMap::new();
    selections.insert("size".to_owned(), SelectionValue::Single("65mm".to_owned()));
    selections.insert(
        "mounts".to_owned(),
        SelectionValue::Multiple(vec!["nema17".to_owned(), "optical".to_owned()]),
    );
    let mut replacements = BTreeMap::new();
    replacements.insert("parts/old.stl".to_owned(), "parts/bracket.stl".to_owned());
    BuildManifest {
        format: REFERENCE_SHARE_FORMAT.to_owned(),
        version: REFERENCE_SHARE_VERSION,
        title: "Shared Build".to_owned(),
        sources: vec![
            sample_publisher_source("source-1"),
            sample_manual_source("source-2"),
        ],
        layers: vec![
            ReferenceLayer {
                source: "source-1".to_owned(),
                role: "base".to_owned(),
            },
            ReferenceLayer {
                source: "source-2".to_owned(),
                role: "addon".to_owned(),
            },
        ],
        selections,
        include: vec!["parts/bracket.stl".to_owned()],
        exclude: vec!["docs/readme.stl".to_owned()],
        replacements,
        parts: vec![ReferencePart {
            source: "source-1".to_owned(),
            path: "parts/bracket.stl".to_owned(),
            quantity: 2,
            included: true,
            role: "accent".to_owned(),
            color: Some("#112233".to_owned()),
        }],
    }
}

#[test]
fn round_trips_collection_and_build_json_and_git_zip_deterministically() {
    for manifest in [
        ReferenceShareManifest::Collection(collection()),
        ReferenceShareManifest::Build(build()),
    ] {
        let json_text = encode_manifest_json(&manifest).unwrap();
        assert!(json_text.ends_with('\n'));
        assert_eq!(decode_manifest_str(&json_text).unwrap(), manifest);

        let zip_a = encode_git_bundle(&manifest).unwrap();
        let zip_b = encode_git_bundle(&manifest).unwrap();
        assert_eq!(zip_a, zip_b, "ZIP output must be byte-for-byte identical");

        let mut archive = ZipArchive::new(Cursor::new(&zip_a)).unwrap();
        let names: Vec<String> = (0..archive.len())
            .map(|i| archive.by_index(i).unwrap().name().unwrap().into_owned())
            .collect();
        assert_eq!(
            names,
            vec![
                GITIGNORE_FILENAME,
                README_FILENAME,
                REFERENCE_SHARE_FILENAME
            ]
        );
        for i in 0..archive.len() {
            let entry = archive.by_index(i).unwrap();
            assert_eq!(entry.last_modified(), Some(DateTime::DEFAULT));
            assert_eq!(entry.unix_mode(), Some(0o100644));
        }

        let unpacked = decode_git_bundle(&zip_a).unwrap();
        assert_eq!(unpacked.manifest, manifest);
        assert_eq!(unpacked.gitignore.as_deref(), Some(GIT_BUNDLE_GITIGNORE));
        let readme = unpacked.readme.as_deref().unwrap();
        assert!(readme.contains("not model files"));
        assert!(readme.contains(manifest.kind().as_str()));
    }
}

#[test]
fn rejects_embedded_model_and_unknown_fields_at_every_level() {
    let base_collection = json!({
        "format": "printpartner-reference-share",
        "version": 1,
        "kind": "collection",
        "title": "Milo sources",
        "sources": [{
            "key": "source-1",
            "name": "Milo",
            "location": { "kind": "manual" },
            "revision": { "branch": null, "tag": null, "commit": null },
            "file_rules": ["STL Files/**"]
        }]
    });

    for key in [
        "bytes",
        "stl",
        "three_mf",
        "content_base64",
        "data",
        "models",
        "files",
        "credentials",
        "print_progress",
        "thumbnail",
        "gcode",
        "layers",
        "parts",
    ] {
        let mut doc = base_collection.clone();
        doc[key] = json!("embedded payload");
        assert!(matches!(
            decode_manifest_str(&doc.to_string()),
            Err(ReferenceShareError::InvalidJson(_))
        ));
    }

    let build_doc: Value = serde_json::from_str(
        &encode_manifest_json(&ReferenceShareManifest::Build(build())).unwrap(),
    )
    .unwrap();
    for key in ["bytes", "stl", "three_mf", "content_base64", "data"] {
        for (mut doc, ptr) in [
            (base_collection.clone(), "/sources/0"),
            (base_collection.clone(), "/sources/0/location"),
            (base_collection.clone(), "/sources/0/revision"),
            (build_doc.clone(), "/layers/0"),
            (build_doc.clone(), "/parts/0"),
        ] {
            doc.pointer_mut(ptr).unwrap()[key] = json!("AQID");
            assert!(matches!(
                decode_manifest_str(&doc.to_string()),
                Err(ReferenceShareError::InvalidJson(_))
            ));
        }
    }
    let mut bad_top = build_doc;
    bad_top["order_number"] = json!("ORD-1");
    assert!(matches!(
        decode_manifest_str(&bad_top.to_string()),
        Err(ReferenceShareError::InvalidJson(_))
    ));
}

#[test]
fn rejects_bad_format_version_kind_keys_and_dangling_references() {
    let mut c = collection();
    c.format = "other-format".to_owned();
    assert_eq!(
        validate_manifest(&ReferenceShareManifest::Collection(c)),
        Err(ReferenceShareError::UnsupportedFormat)
    );

    let mut c = collection();
    c.version = 2;
    assert_eq!(
        validate_manifest(&ReferenceShareManifest::Collection(c)),
        Err(ReferenceShareError::UnsupportedVersion(2))
    );

    let mut c = collection();
    c.sources.push(sample_manual_source("source-1"));
    assert_eq!(
        validate_manifest(&ReferenceShareManifest::Collection(c)),
        Err(ReferenceShareError::DuplicateSourceKey(
            "source-1".to_owned()
        ))
    );

    for bad_key in ["", "source-0", "source-01", "source-", "s-1", "1"] {
        let mut c = collection();
        c.sources[0].key = bad_key.to_owned();
        assert_eq!(
            validate_manifest(&ReferenceShareManifest::Collection(c)),
            Err(ReferenceShareError::InvalidSourceKey)
        );
    }

    let mut b = build();
    b.layers[0].source = "source-99".to_owned();
    assert_eq!(
        validate_manifest(&ReferenceShareManifest::Build(b)),
        Err(ReferenceShareError::UnknownSourceReference {
            context: "layer",
            key: "source-99".to_owned(),
        })
    );

    let mut b = build();
    b.parts[0].source = "source-99".to_owned();
    assert_eq!(
        validate_manifest(&ReferenceShareManifest::Build(b)),
        Err(ReferenceShareError::UnknownSourceReference {
            context: "part",
            key: "source-99".to_owned(),
        })
    );
}

#[test]
fn rejects_unsafe_relative_paths_across_all_path_fields() {
    for path in [
        "",
        "..",
        "../part.stl",
        "parts/../../part.stl",
        "parts/..",
        "/home/me/part.stl",
        "\\private\\part.stl",
        "parts\\part.stl",
        "C:\\private\\part.stl",
        "C:part.stl",
        "z:part.stl",
        "parts/\0bad.stl",
        "parts/bad\n.stl",
        "parts/bad\r.stl",
        "parts/\x1fbad.stl",
    ] {
        assert!(
            !is_valid_relative_path(path),
            "path {path:?} must be rejected"
        );
        let mut c = collection();
        c.sources[0].file_rules = vec![path.to_owned()];
        assert!(validate_manifest(&ReferenceShareManifest::Collection(c)).is_err());

        for mutator in [
            (|b: &mut BuildManifest, p: &str| b.include = vec![p.to_owned()])
                as fn(&mut BuildManifest, &str),
            |b, p| b.exclude = vec![p.to_owned()],
            |b, p| {
                b.replacements.insert(p.to_owned(), "ok.stl".to_owned());
            },
            |b, p| {
                b.replacements.insert("ok.stl".to_owned(), p.to_owned());
            },
            |b, p| b.parts[0].path = p.to_owned(),
        ] {
            let mut b = build();
            mutator(&mut b, path);
            assert!(validate_manifest(&ReferenceShareManifest::Build(b)).is_err());
        }
    }
}

#[test]
fn enforces_publisher_url_allowlist_and_safety() {
    for host in PUBLISHER_HOSTS {
        assert!(is_share_publisher_url(&format!(
            "https://{host}/owner/repo"
        )));
    }
    assert!(is_share_publisher_url(
        "https://GitHub.com/owner/repository"
    ));
    assert!(is_share_publisher_url(
        "HTTPS://WWW.PRINTABLES.COM/model/123-example"
    ));
    assert!(is_share_publisher_url("https://github.com"));

    for url in [
        "",
        "http://github.com/a/b",
        "http://192.168.1.1/models",
        "file:///private/model",
        "javascript:alert(1)",
        "https://user:secret@github.com/a/b",
        "https://github.com/a/b?token=secret",
        "https://github.com/a/b#secret",
        "https://github.com.evil.test/a",
        "HTTPS://GitHub.com.evil.test/owner/repository",
        "https://localhost/a",
        "https://github.com:443/a",
        "https://github.com/a\nb",
        "https://github.com/a b",
        "https://evil.example/a",
    ] {
        assert!(
            !is_share_publisher_url(url),
            "unsafe URL {url:?} must be rejected"
        );
        let mut c = collection();
        c.sources[0].location = SourceLocation::Publisher(PublisherLocation {
            url: url.to_owned(),
        });
        assert_eq!(
            validate_manifest(&ReferenceShareManifest::Collection(c)),
            Err(if url.is_empty() {
                ReferenceShareError::EmptyField("source.location.url")
            } else {
                ReferenceShareError::UnsafePublisherUrl
            })
        );
    }
}

#[test]
fn enforces_empty_oversized_field_and_collection_bounds() {
    let mut c = collection();
    c.title = "   ".to_owned();
    assert_eq!(
        validate_manifest(&ReferenceShareManifest::Collection(c)),
        Err(ReferenceShareError::EmptyField("title"))
    );

    let mut c = collection();
    c.title = "a".repeat(MAX_TEXT_CHARS + 1);
    assert!(matches!(
        validate_manifest(&ReferenceShareManifest::Collection(c)),
        Err(ReferenceShareError::OversizedText { field: "title", .. })
    ));

    let mut c = collection();
    c.sources = (1..=MAX_SOURCES + 1)
        .map(|i| sample_manual_source(&format!("source-{i}")))
        .collect();
    assert!(matches!(
        validate_manifest(&ReferenceShareManifest::Collection(c)),
        Err(ReferenceShareError::TooManyItems {
            field: "sources",
            ..
        })
    ));

    let mut c = collection();
    c.sources[0].file_rules = vec!["part.stl".to_owned(); MAX_FILE_RULES + 1];
    assert!(matches!(
        validate_manifest(&ReferenceShareManifest::Collection(c)),
        Err(ReferenceShareError::TooManyItems {
            field: "source.file_rules",
            ..
        })
    ));

    let mut b = build();
    b.layers = vec![
        ReferenceLayer {
            source: "source-1".to_owned(),
            role: "addon".to_owned()
        };
        MAX_LAYERS + 1
    ];
    assert!(matches!(
        validate_manifest(&ReferenceShareManifest::Build(b)),
        Err(ReferenceShareError::TooManyItems {
            field: "layers",
            ..
        })
    ));

    let mut b = build();
    b.selections.insert(
        "k".to_owned(),
        SelectionValue::Multiple(vec!["v".to_owned(); MAX_SELECTION_ITEMS + 1]),
    );
    assert!(matches!(
        validate_manifest(&ReferenceShareManifest::Build(b)),
        Err(ReferenceShareError::TooManyItems {
            field: "selections.value",
            ..
        })
    ));

    let mut b = build();
    b.parts = vec![
        ReferencePart {
            source: "source-1".to_owned(),
            path: "p.stl".to_owned(),
            quantity: 1,
            included: true,
            role: "primary".to_owned(),
            color: None,
        };
        MAX_PARTS + 1
    ];
    assert!(matches!(
        validate_manifest(&ReferenceShareManifest::Build(b)),
        Err(ReferenceShareError::TooManyItems { field: "parts", .. })
    ));

    let mut b = build();
    b.parts[0].quantity = MAX_PART_QUANTITY + 1;
    assert_eq!(
        validate_manifest(&ReferenceShareManifest::Build(b)),
        Err(ReferenceShareError::QuantityOutOfRange {
            quantity: MAX_PART_QUANTITY + 1,
            max: MAX_PART_QUANTITY,
        })
    );

    for bad_color in ["112233", "#12345", "#1234567", "#GGGGGG"] {
        let mut b = build();
        b.parts[0].color = Some(bad_color.to_owned());
        assert_eq!(
            validate_manifest(&ReferenceShareManifest::Build(b)),
            Err(ReferenceShareError::InvalidColor)
        );
    }

    for bad_commit in ["abc", &"a".repeat(39), &"a".repeat(65), &"z".repeat(40)] {
        let mut c = collection();
        c.sources[0].revision.commit = Some(bad_commit.to_owned());
        assert_eq!(
            validate_manifest(&ReferenceShareManifest::Collection(c)),
            Err(ReferenceShareError::InvalidCommitSha)
        );
    }
}

#[test]
fn enforces_4_mib_cap_on_json_encode_decode_and_zip_decode() {
    let oversized = vec![b' '; MAX_REFERENCE_SHARE_BYTES + 1];
    assert!(matches!(
        decode_manifest_json(&oversized),
        Err(ReferenceShareError::TooLarge { .. })
    ));
    assert!(matches!(
        decode_git_bundle(&oversized),
        Err(ReferenceShareError::TooLarge { .. })
    ));

    let mut b = build();
    b.parts = (0..30_000)
        .map(|i| ReferencePart {
            source: "source-1".to_owned(),
            path: format!("part-{i}.stl"),
            quantity: 1,
            included: true,
            role: "primary".to_owned(),
            color: None,
        })
        .collect();
    let large = ReferenceShareManifest::Build(b);
    assert!(serde_json::to_vec(&large).unwrap().len() < MAX_REFERENCE_SHARE_BYTES);
    assert!(matches!(
        encode_manifest_json(&large),
        Err(ReferenceShareError::TooLarge { .. })
    ));
    assert!(matches!(
        encode_git_bundle(&large),
        Err(ReferenceShareError::TooLarge { .. })
    ));

    let mut bomb = ZipWriter::new(Cursor::new(Vec::new()));
    let opts = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .last_modified_time(DateTime::DEFAULT);
    bomb.start_file(REFERENCE_SHARE_FILENAME, opts).unwrap();
    bomb.write_all(&vec![b' '; MAX_REFERENCE_SHARE_BYTES + 64])
        .unwrap();
    let bomb_bytes = bomb.finish().unwrap().into_inner();
    assert!(bomb_bytes.len() < 100_000);
    assert!(matches!(
        decode_git_bundle(&bomb_bytes),
        Err(ReferenceShareError::TooLarge { .. })
    ));
}

#[test]
fn zip_decoder_rejects_missing_manifest_model_entries_and_unsafe_paths() {
    assert!(matches!(
        decode_git_bundle(b""),
        Err(ReferenceShareError::InvalidArchive(_))
    ));
    assert!(matches!(
        decode_git_bundle(b"not a zip"),
        Err(ReferenceShareError::InvalidArchive(_))
    ));

    let opts = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .last_modified_time(DateTime::DEFAULT);
    let col = ReferenceShareManifest::Collection(collection());
    let manifest_json = encode_manifest_json(&col).unwrap();

    let zip_with = |entries: &[(&str, &[u8])]| {
        let mut w = ZipWriter::new(Cursor::new(Vec::new()));
        for (name, data) in entries {
            w.start_file(*name, opts).unwrap();
            w.write_all(data).unwrap();
        }
        w.finish().unwrap().into_inner()
    };

    assert_eq!(
        decode_git_bundle(&zip_with(&[(README_FILENAME, b"hi")])),
        Err(ReferenceShareError::MissingManifest)
    );
    assert_eq!(
        decode_git_bundle(&zip_with(&[
            (REFERENCE_SHARE_FILENAME, manifest_json.as_bytes()),
            ("part.stl", b"solid x\n")
        ])),
        Err(ReferenceShareError::UnexpectedArchiveEntry(
            "part.stl".to_owned()
        ))
    );
    assert_eq!(
        decode_git_bundle(&zip_with(&[(
            "../printpartner.share.json",
            manifest_json.as_bytes()
        )])),
        Err(ReferenceShareError::UnexpectedArchiveEntry(
            "../printpartner.share.json".to_owned()
        ))
    );

    let minimal = decode_git_bundle(&zip_with(&[(
        REFERENCE_SHARE_FILENAME,
        manifest_json.as_bytes(),
    )]))
    .unwrap();
    assert_eq!(minimal.manifest, col);
    assert_eq!(minimal.readme, None);
    assert_eq!(minimal.gitignore, None);
}

#[test]
fn produces_expected_warnings_for_manual_and_unpinned_sources() {
    let warnings = reference_share_warnings(&ReferenceShareManifest::Build(build()));
    assert_eq!(warnings.len(), 3);
    assert!(warnings[0].contains("No model files are included"));
    assert!(warnings[1].contains("Review names"));
    assert!(warnings[2].contains("Local design: original files must be located manually"));

    let mut unpinned = sample_publisher_source("source-1");
    unpinned.revision.commit = None;
    let mut c = collection();
    c.sources = vec![unpinned];
    let unpinned_warnings = reference_share_warnings(&ReferenceShareManifest::Collection(c));
    assert_eq!(unpinned_warnings.len(), 3);
    assert!(unpinned_warnings[2].contains("Milo: no immutable commit is recorded"));
}
