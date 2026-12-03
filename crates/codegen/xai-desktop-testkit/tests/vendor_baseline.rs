//! TASK-001: the vendored agent-desktop v1.4.0 baseline is complete and pinned.
//!
//! Upstream test IDs: PKG-020, PKG-023, CTR-092, CTR-194.

use std::path::{Path, PathBuf};

fn vendor() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../third_party/agent-desktop")
        .canonicalize()
        .expect("vendor tree missing")
}

fn read(rel: &str) -> String {
    std::fs::read_to_string(vendor().join(rel)).unwrap_or_else(|e| panic!("{rel}: {e}"))
}

// PKG-020: the baseline is the v1.4.0 tag at the pinned commit.
#[test]
fn pkg_020_vendor_baseline_is_pinned() {
    let manifest = read("Cargo.toml");
    assert!(manifest.contains("version      = \"1.4.0\""), "{manifest}");
    assert!(manifest.contains("rust-version = \"1.89\""));
    let source = read("SOURCE.md");
    assert!(source.contains("43d839c169979447d3f2773193fc99e41ee7fcde"));
    assert!(source.contains("72a7a29d44cb4f7786a1716acc4d6f81e9b2e038bb1ebeb9b797659c8508f8a9"));
}

// PKG-023: the imported tree is not truncated.
#[test]
fn pkg_023_vendor_tree_is_complete() {
    let mut rust_files = 0usize;
    let mut stack = vec![vendor()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                rust_files += 1;
            }
        }
    }
    assert!(rust_files >= 2_000, "only {rust_files} Rust files");
    for crate_dir in [
        "crates/core",
        "crates/macos",
        "crates/windows",
        "crates/linux",
        "src",
    ] {
        assert!(vendor().join(crate_dir).exists(), "missing {crate_dir}");
    }
}

// CTR-092: the vendor crate version exposed to the migration is 1.4.0.
#[test]
fn ctr_092_vendor_core_is_version_1_4_0() {
    let core = read("crates/core/Cargo.toml");
    assert!(core.contains("version.workspace = true") || core.contains("1.4.0"));
    assert!(read("Cargo.toml").contains("agent-desktop-core = { path = \"crates/core\" }"));
}

// CTR-194: upstream licence and notice material travel with the import.
#[test]
fn ctr_194_vendor_notice_material_is_present() {
    let license = read("LICENSE");
    assert!(license.contains("Apache License"));
    assert!(vendor().join("THIRD-PARTY-NOTICES").exists() || vendor().join("NOTICE").exists());
}
