use super::create_build::{execute, json_call};
use super::reads::session;
use super::*;
use sha2::{Digest, Sha256};

const TOOLS: &str = "list_sources,get_source_inventory,search_source_files,read_source_file,inspect_repo_tree,get_source_docs,compare_source_revisions,audit_source_provenance";
const DIG_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const DIG_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

async fn setup() -> (McpServer, Vec<(String, String)>) {
    let s = McpServer::seeded("").await;
    let h = session(&s, &format!("Bearer {}", s.create_key().await.1)).await;
    let (dd, src) = (&s._directory, s._directory.join("repos/101"));
    let pdf = b"%PDF-1.4\n%fixture\n%%EOF\n";
    let w = |p: &str, b: &[u8]| {
        let f = src.join(p);
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        std::fs::write(f, b).unwrap();
    };
    for (p, b) in [
        (
            "README.md",
            b"# EMU Kit\nAuthor: Poitee Builders\nPrint frame first.\n" as &[u8],
        ),
        ("LICENSE.md", b"GPL-3.0\n"),
        ("STLs/Base/frame.stl", b"solid frame\n"),
        ("Mods/StepperMount/mount.stl", b"solid mount\n"),
        ("null.bin", b"a\0b"),
        ("docs/manual.pdf", pdf),
        ("docs/pending.pdf", b"%PDF-1.4\n"),
        ("revisions/a/old.stl", b"old"),
        ("revisions/a/part.stl", b"v1"),
        ("revisions/a/move.stl", b"same"),
        ("revisions/b/new.stl", b"new"),
        ("revisions/b/part.stl", b"v2"),
        ("revisions/b/moved.stl", b"same"),
    ] {
        w(p, b);
    }
    w("big.txt", "A".repeat(120 * 1024).as_bytes());
    let h24 = &hex::encode(Sha256::digest(pdf))[..24];
    let pdir = format!("derived/{DIG_B}/pdf-text");
    w(&format!("{pdir}/{h24}.txt"), b"Torque M5 bolts to 4 Nm.\n");
    w(
        &format!("{pdir}/{h24}.chunks.json"),
        br#"[{"text":"Torque M5 bolts to 4 Nm."}]"#,
    );
    let out = dd.join("outside");
    std::fs::create_dir_all(&out).unwrap();
    std::fs::write(out.join("secret.txt"), "secret").unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(out.join("secret.txt"), src.join("escape.txt")).unwrap();
        std::os::unix::fs::symlink(&out, src.join("linked-dir")).unwrap();
    }
    let (dds, ts) = (dd.to_str().unwrap(), "2026-11-01T00:00:00.000Z");
    let meta = r#"{"category":"Printers/Frame","remote_update_status":"up_to_date"}"#;
    execute(&s, &format!(
        "INSERT INTO app_settings(tenant_id,key,value) VALUES('default','source_categories','[\"Printers\",\"Printers/Frame\",\"Mods\"]');
         INSERT INTO projects(id,tenant_id,name,url,source_kind,source_type,branch,local_path,last_synced_at,last_commit_sha,current_source_revision_id,metadata_json) VALUES
           (101,'default','EMU-Kit','https://github.com/example/emu','github','git','main','{dds}/repos/101','{ts}','deadbeefdeadbeefdeadbeefdeadbeefdeadbeef',NULL,'{meta}'),
           (102,'default','Unsynced-Mod','https://github.com/example/emu-unsynced','github','git','main',NULL,NULL,NULL,NULL,'{{\"category\":\"Mods\"}}'),
           (103,'foreign','Foreign-Kit','https://github.com/foreign/kit','github','git','main','{dds}/repos/103','{ts}','cafebabecafebabecafebabecafebabecafebabe',NULL,'{meta}');
         INSERT INTO source_revisions(id,tenant_id,project_id,upstream_revision_key,manifest_digest,snapshot_locator,synced_at,completeness) VALUES
           (200,'default',101,'prev-sha','{DIG_A}','101/revisions/a','2026-10-01T00:00:00.000Z','complete'),
           (201,'default',101,'deadbeefdeadbeefdeadbeefdeadbeefdeadbeef','{DIG_B}','101/revisions/b','{ts}','complete'),
           (203,'foreign',103,'cafebabe','{DIG_A}','103/revisions/a','{ts}','complete');
         UPDATE projects SET current_source_revision_id=CASE id WHEN 101 THEN 201 ELSE 203 END WHERE id IN(101,103);
         INSERT INTO source_docs(id,tenant_id,project_id,path,kind,size_bytes,extract_status,page_count,updated_at) VALUES
           (301,'default',101,'README.md','readme',120,'na',NULL,'{ts}'),(302,'default',101,'docs/manual.pdf','pdf',32,'ok',2,'{ts}'),(303,'default',101,'docs/pending.pdf','pdf',10,'pending',NULL,'{ts}');
         INSERT INTO source_notes(id,tenant_id,project_id,profile_id,title,body_markdown,author_user_id,created_at,updated_at) VALUES
           (401,'default',101,NULL,'Assembly Note','Use 40mm extrusions.','user-1','{ts}','{ts}');"
    ));
    (s, h)
}

async fn ok(s: &McpServer, h: &[(String, String)], t: &str, raw: &str) -> Value {
    let a = serde_json::from_str(raw).unwrap();
    let (v, err) = json_call(s, h, t, a).await;
    assert!(!err, "{t}: {v}");
    v
}

#[tokio::test]
async fn source_discovery_tools_end_to_end() {
    let (s, h) = setup().await;
    assert_eq!(
        s.unkeyed_call_status(&h, "list_sources", json!({})).await,
        401
    );
    let r: Vec<_> = h.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    let tools = s.tool_names(&r).await;
    assert!(TOOLS.split(',').all(|t| tools.iter().any(|x| x == t)));

    let res = ok(&s, &h, "list_sources", "{}").await;
    let ns: Vec<_> = res["sources"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["name"].as_str().unwrap())
        .collect();
    assert_eq!(ns, vec!["EMU-Kit", "Fixture Source", "Unsynced-Mod"]);
    let sub = ok(&s, &h, "list_sources", r#"{"category":"Printers"}"#).await;
    assert_eq!(sub["sources"].as_array().unwrap().len(), 1);
    let ex = ok(
        &s,
        &h,
        "list_sources",
        r#"{"category":"Printers","include_subcategories":false}"#,
    )
    .await;
    assert!(ex["sources"].as_array().unwrap().is_empty());

    let inv = ok(&s, &h, "get_source_inventory", r#"{"source_id":101}"#).await;
    assert!(inv["sync"]["synchronized"] == true && inv["artifacts"].as_array().unwrap().len() == 2);
    let uns = ok(&s, &h, "get_source_inventory", r#"{"source_id":102}"#).await;
    assert_eq!(uns["sync"]["synchronized"], false);

    let sf = ok(
        &s,
        &h,
        "search_source_files",
        r#"{"source_name":"EMU-Kit","query":"frame"}"#,
    )
    .await;
    assert_eq!(sf["files"][0]["path"], "STLs/Base/frame.stl");
    let lim = ok(
        &s,
        &h,
        "search_source_files",
        r#"{"source_id":101,"query":".","limit":2}"#,
    )
    .await;
    assert_eq!(lim["truncated"], true);

    let rd = ok(
        &s,
        &h,
        "read_source_file",
        r#"{"source":"EMU-Kit","path":"README.md"}"#,
    )
    .await;
    assert!(rd["text"].as_str().unwrap().contains("Poitee Builders"));
    assert!(
        rd["untrusted_banner"]
            .as_str()
            .unwrap()
            .contains("UNTRUSTED")
    );
    let big = ok(
        &s,
        &h,
        "read_source_file",
        r#"{"source":"101","path":"big.txt"}"#,
    )
    .await;
    assert!(big["truncated"] == true && big["text"].as_str().unwrap().len() == 100 * 1024);

    let tree = ok(&s, &h, "inspect_repo_tree", r#"{"source_name":"EMU-Kit"}"#).await;
    assert!(tree["origin"] == "local_synced_stls" && tree["total_stls"] == 2);
    assert!(
        tree["variant_candidates"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["dir"] == "Mods")
    );

    let docs = ok(
        &s,
        &h,
        "get_source_docs",
        r#"{"source_name":"EMU-Kit","query":"Torque"}"#,
    )
    .await;
    assert!(docs["untrusted"] == true && docs["buckets"]["pdf_pending"] == 1);
    assert!(
        docs["docs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["path"] == "docs/manual.pdf")
    );

    let diff = ok(
        &s,
        &h,
        "compare_source_revisions",
        r#"{"source_id":101,"revision_a_id":200,"revision_b_id":201}"#,
    )
    .await;
    assert_eq!(
        diff["counts"],
        json!({ "added": 1, "changed": 1, "removed": 1, "renamed": 1 })
    );

    let audit = ok(&s, &h, "audit_source_provenance", r#"{"source_id":101}"#).await;
    let p = &audit["provenance"];
    assert!(p["confidence"] == "revision_pinned" && p["license_files"] == json!(["LICENSE.md"]));
    assert!(
        p["author_signal"]
            .as_str()
            .unwrap()
            .contains("Poitee Builders")
    );

    for spec in [
        r#"read_source_file|{"source":"EMU-Kit","path":"../outside/secret.txt"}|path_denied"#,
        r#"read_source_file|{"source":"EMU-Kit","path":"/etc/passwd"}|path_denied"#,
        r#"read_source_file|{"source":"EMU-Kit","path":"escape.txt"}|path_denied"#,
        r#"read_source_file|{"source":"EMU-Kit","path":"linked-dir/secret.txt"}|path_denied"#,
        r#"read_source_file|{"source":"EMU-Kit","path":"STLs\\Base\\frame.stl"}|path_denied"#,
        r#"read_source_file|{"source":"EMU-Kit","path":"STLs/Base/frame.stl"}|binary_file_refused"#,
        r#"read_source_file|{"source":"EMU-Kit","path":"null.bin"}|binary_file_refused"#,
        r#"list_sources|{"category":"Missing"}|category_not_found"#,
        r#"get_source_inventory|{"source_id":103}|source_not_found"#,
        r#"read_source_file|{"source":"Unsynced-Mod","path":"README.md"}|source_not_synced"#,
        r#"inspect_repo_tree|{"url":"https://gitlab.com/a/b"}|invalid_url"#,
        r#"inspect_repo_tree|{"url":"https://github.com/example/unsynced"}|unavailable"#,
        r#"get_source_docs|{"source_name":"DoesNotExist"}|source_not_found"#,
        r#"compare_source_revisions|{"source_id":101,"revision_a_id":200,"revision_b_id":9999}|not_found"#,
    ] {
        let mut it = spec.split('|');
        let (t, raw, want) = (it.next().unwrap(), it.next().unwrap(), it.next().unwrap());
        let (v, err) = json_call(&s, &h, t, serde_json::from_str(raw).unwrap()).await;
        assert!(err && v["code"] == want, "{t} expected {want}: {v}");
    }
}
