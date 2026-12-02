use std::{env, fs, path::PathBuf};

fn main() {
    println!("cargo:rerun-if-env-changed=PP_DESKTOP_RELEASE_MANIFEST");
    let manifest = env::var_os("PP_DESKTOP_RELEASE_MANIFEST")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../bundle-manifest.json")
        });
    println!("cargo:rerun-if-changed={}", manifest.display());
    let Some(out_dir) = env::var_os("OUT_DIR") else {
        panic!("Cargo output directory");
    };
    let output = PathBuf::from(out_dir);
    if let Err(error) = fs::copy(&manifest, output.join("bundle-manifest.json")) {
        panic!("Generate the measured desktop manifest before building Rust: {error}");
    }
}
