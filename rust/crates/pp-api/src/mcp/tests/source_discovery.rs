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
        ("revisions/a/.printpartner-source-snapshot.json", b"rev-a"),
        ("revisions/b/.printpartner-source-snapshot.json", b"rev-b"),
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

fn arr(v: &Value) -> &[Value] {
    v.as_array().unwrap()
}

async fn ok(s: &McpServer, h: &[(String, String)], t: &str, raw: &str) -> Value {
    let (v, err) = json_call(s, h, t, serde_json::from_str(raw).unwrap()).await;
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
    macro_rules! run {
        ($t:expr, $a:expr) => {
            ok(&s, &h, $t, $a).await
        };
    }
    let list_req = json!({"jsonrpc":"2.0","id":2,"method":"tools/list"});
    let (st, body, _) = s.post("/api/v1/mcp", &r, &list_req).await;
    assert_eq!(st, 200, "{body}");
    let listed = rpc(&body)["result"]["tools"].clone();
    let tt = arr(&listed)
        .iter()
        .find(|e| e["name"] == "inspect_repo_tree")
        .unwrap();
    let props = tt["inputSchema"]["properties"].as_object().unwrap();
    assert_eq!(tt["inputSchema"]["required"], json!(["source_id"]));
    assert!(
        props["source_id"]["type"] == "integer"
            && !props.contains_key("url")
            && !props.contains_key("ref")
    );

    let res = run!("list_sources", "{}");
    let ns: Vec<_> = arr(&res["sources"])
        .iter()
        .map(|v| v["name"].as_str().unwrap())
        .collect();
    assert_eq!(ns, ["EMU-Kit", "Fixture Source", "Unsynced-Mod"]);
    let sub = run!("list_sources", r#"{"category":"Printers"}"#);
    assert_eq!(arr(&sub["sources"]).len(), 1);
    let ex = run!(
        "list_sources",
        r#"{"category":"Printers","include_subcategories":false}"#
    );
    assert!(arr(&ex["sources"]).is_empty());

    let inv = run!("get_source_inventory", r#"{"source_id":101}"#);
    assert!(inv["sync"]["synchronized"] == true && arr(&inv["artifacts"]).len() == 2);
    let uns = run!("get_source_inventory", r#"{"source_id":102}"#);
    assert_eq!(uns["sync"]["synchronized"], false);

    let sf = run!(
        "search_source_files",
        r#"{"source_name":"EMU-Kit","query":"frame"}"#
    );
    assert_eq!(sf["files"][0]["path"], "STLs/Base/frame.stl");
    let lim = run!(
        "search_source_files",
        r#"{"source_id":101,"query":".","limit":2}"#
    );
    assert_eq!(lim["truncated"], true);

    let rd = run!(
        "read_source_file",
        r#"{"source":"EMU-Kit","path":"README.md"}"#
    );
    assert!(rd["text"].as_str().unwrap().contains("Poitee Builders"));
    assert!(
        rd["untrusted_banner"]
            .as_str()
            .unwrap()
            .contains("UNTRUSTED")
    );
    let big = run!("read_source_file", r#"{"source":"101","path":"big.txt"}"#);
    assert!(big["truncated"] == true && big["text"].as_str().unwrap().len() == 100 * 1024);

    let tree = run!("inspect_repo_tree", r#"{"source_id":101}"#);
    assert!(tree["origin"] == "local_synced_stls" && tree["total_stls"] == 2);
    assert!(
        arr(&tree["variant_candidates"])
            .iter()
            .any(|c| c["dir"] == "Mods")
    );

    let docs = run!(
        "get_source_docs",
        r#"{"source_name":"EMU-Kit","query":"Torque"}"#
    );
    assert!(docs["untrusted"] == true && docs["buckets"]["pdf_pending"] == 1);
    assert!(
        arr(&docs["docs"])
            .iter()
            .any(|d| d["path"] == "docs/manual.pdf")
    );

    let diff = run!(
        "compare_source_revisions",
        r#"{"source_id":101,"revision_a_id":200,"revision_b_id":201}"#
    );
    assert_eq!(
        diff["counts"],
        json!({"added":1,"changed":1,"removed":1,"renamed":1})
    );

    let audit = run!("audit_source_provenance", r#"{"source_id":101}"#);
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
        r#"inspect_repo_tree|{"source_id":102}|source_not_synced"#,
        r#"inspect_repo_tree|{"source_id":103}|source_not_found"#,
        r#"inspect_repo_tree|{"url":"https://github.com/example/unsynced"}|invalid_input"#,
        r#"inspect_repo_tree|{}|invalid_input"#,
        r#"get_source_docs|{"source_name":"DoesNotExist"}|source_not_found"#,
        r#"compare_source_revisions|{"source_id":101,"revision_a_id":200,"revision_b_id":9999}|not_found"#,
    ] {
        let mut it = spec.split('|');
        let (t, raw, want) = (it.next().unwrap(), it.next().unwrap(), it.next().unwrap());
        let (v, err) = json_call(&s, &h, t, serde_json::from_str(raw).unwrap()).await;
        assert!(err && v["code"] == want, "{t} expected {want}: {v}");
    }

    let put = |p: &str, b: &[u8]| {
        let f = s._directory.join("repos/101").join(p);
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        std::fs::write(f, b).unwrap();
    };
    let nest = "nested/.printpartner-source-snapshot.json";
    put(&format!("revisions/a/{nest}"), b"u1");
    put(&format!("revisions/b/{nest}"), b"u2");
    put("left/bracket.stl", b"solid identical-bracket\n");
    put("right/bracket.stl", b"solid identical-bracket\n");
    put("accessories.zip", b"PK\x03\x04fixture-zip");

    let cmp_args = r#"{"source_id":101,"revision_a_id":200,"revision_b_id":201}"#;
    let d2 = run!("compare_source_revisions", cmp_args);
    let diffs = arr(&d2["differences"]);
    let has = |p: &str| diffs.iter().any(|d| d["path_a"] == p);
    assert!(!has(".printpartner-source-snapshot.json") && has(nest));
    assert_eq!(
        d2["counts"],
        json!({"added":1,"changed":2,"removed":1,"renamed":1})
    );

    let src = s._directory.join("repos/101");
    let mk_huge = |p| {
        std::fs::File::create(src.join(p))
            .unwrap()
            .set_len(256 * 1024 * 1024 + 1)
            .unwrap()
    };
    mk_huge("STLs/huge.stl");
    let inv2 = run!("get_source_inventory", r#"{"source_id":101}"#);
    let arts = arr(&inv2["artifacts"]);
    assert_eq!(arts.len(), 6, "{inv2}");
    let art = |k: &str| arts.iter().find(|a| a["path"] == k).unwrap();
    let (h_art, l, r, z) = (
        art("STLs/huge.stl"),
        art("left/bracket.stl"),
        art("right/bracket.stl"),
        art("accessories.zip"),
    );
    assert!(h_art["sha256"].is_null() && h_art["hash_status"] == "omitted_file_too_large");
    assert!(l["sha256"].as_str().is_some() && l["sha256"] == r["sha256"]);
    let zip_sha = hex::encode(Sha256::digest(b"PK\x03\x04fixture-zip"));
    assert!(
        z["format"] == "zip"
            && z["printable"] == false
            && z["hash_status"] == "hashed"
            && z["sha256"] == zip_sha
    );

    mk_huge("revisions/b/huge.stl");
    let cmp_val: Value = serde_json::from_str(cmp_args).unwrap();
    let (e, is_err) = json_call(&s, &h, "compare_source_revisions", cmp_val).await;
    assert!(is_err && e["code"] == "snapshot_unavailable", "{e}");
}
