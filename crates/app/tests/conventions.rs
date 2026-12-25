//! Repository conventions that a scan of the committed files decides.

use std::path::{Path, PathBuf};
use std::process::Command;

/// Code from elsewhere, kept as it came.
const FOREIGN: &[&str] = &["vendor/"];

/// The identity section the project name may appear in, besides packaging metadata.
const IDENTITY_FILE: &str = "crates/app/src/consts.rs";

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Committed and new files as `(path, text)`, skipping foreign code and non-UTF-8 files.
fn files() -> Vec<(String, String)> {
    let root = root();
    let out = Command::new("git")
        .args(["ls-files", "-z", "--cached", "--others", "--exclude-standard"])
        .current_dir(&root)
        .output()
        .expect("git runs");
    assert!(out.status.success(), "git ls-files failed");
    String::from_utf8(out.stdout)
        .expect("UTF-8 paths")
        .split('\0')
        .filter(|path| !path.is_empty() && !FOREIGN.iter().any(|dir| path.starts_with(dir)))
        .filter_map(|path| {
            // A path deleted from the working copy is still listed until the index forgets it.
            let text = std::fs::read_to_string(root.join(path)).ok()?;
            Some((path.to_owned(), text))
        })
        .collect()
}

fn assert_none(what: &str, hits: Vec<String>) {
    assert!(hits.is_empty(), "{what}:\n{}", hits.join("\n"));
}

#[test]
fn project_name_stays_in_package_names_and_identity() {
    let name = env!("CARGO_PKG_NAME").to_lowercase();
    let desktop_entry = format!("assets/{name}.desktop");
    let mut hits = Vec::new();
    for (path, text) in files() {
        let docs = path.ends_with(".md");
        let generated = path.ends_with("Cargo.lock");
        if docs || generated || path == IDENTITY_FILE || path == desktop_entry {
            continue;
        }
        let manifest = path.ends_with("Cargo.toml");
        for (n, line) in text.lines().enumerate() {
            if path == ".github/workflows/ci.yml" && line.contains(&format!(" -p {name} ")) {
                continue;
            }
            let package_name = manifest
                && (line.trim_start().starts_with("name =") || line.contains("package = "));
            if line.to_lowercase().contains(&name) && !package_name {
                hits.push(format!("{path}:{}", n + 1));
            }
        }
    }
    assert_none(
        "project name outside Cargo package names, the desktop entry and the identity section of consts.rs; \
         refer to it through those constants or the crate aliases `engine` / `provider`",
        hits,
    );
}
