//! T-10 (GRE-1056 / GRE-2140): the bundle names the relocated shipped
//! community manifests directory under `web_root/dist/manifests`, staged from
//! canonical `manifests/` rather than `web/apps/server`.
use pp_core::VerifiedBundle;
use std::path::Path;

#[test]
fn ticket_t_10_draftreads_bundle_names_community_manifests() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let web = root.join("web");
    let bundle = VerifiedBundle {
        node: "/runtime/node".into(),
        entry: "/absent/apps/server/dist/current/desktop.js".into(),
        web_root: web.clone(),
        runtime_version: "test".into(),
        commit: "test".into(),
    };
    assert_eq!(
        bundle.community_manifests_dir(),
        Some(web.join("dist").join("manifests"))
    );

    // Canonical community manifests and registry live in `manifests/`, outside `web/apps/server`.
    let canonical = root.join("manifests");
    assert!(canonical.join("registry/index.yaml").is_file());
    assert!(canonical.join("community").is_dir());
}
