use std::{env, fs, path::PathBuf};

fn main() {
    println!("cargo:rerun-if-env-changed=PP_DESKTOP_RELEASE_MANIFEST");
    // Cargo can reuse this executable across checkouts. Read the crate directory at
    // run time. Canonicalizing away the crate prefix hides checkout switches from Cargo.
    let Some(crate_dir) = env::var_os("CARGO_MANIFEST_DIR") else {
        panic!("Cargo did not set CARGO_MANIFEST_DIR");
    };
    let manifest = PathBuf::from(crate_dir).join(
        env::var_os("PP_DESKTOP_RELEASE_MANIFEST")
            .unwrap_or_else(|| "../../bundle-manifest.json".into()),
    );
    println!("cargo:rerun-if-changed={}", manifest.display());
    let Some(out_dir) = env::var_os("OUT_DIR") else {
        panic!("Cargo output directory");
    };
    let output = PathBuf::from(out_dir);
    if let Err(error) = fs::copy(&manifest, output.join("bundle-manifest.json")) {
        panic!("Generate the measured desktop manifest before building Rust: {error}");
    }
}
