//! Repository conventions that a scan of the committed files decides.

use std::path::{Path, PathBuf};
use std::process::Command;

/// Code from elsewhere, kept as it came.
const FOREIGN: &[&str] = &["vendor/"];

/// The identity section the project name may appear in, besides packaging metadata.
const IDENTITY_FILE: &str = "crates/app/src/consts.rs";

/// The committed Markdown files, with the most bytes one may take. Raising a limit or adding a file
/// is the maintainer's decision: a constraint on one place in the code is a comment there.
const MARKDOWN: &[(&str, Option<usize>)] = &[
    ("README.md", None),
    ("ARCHITECTURE.md", Some(6 * 1024)),
    ("AGENTS.md", Some(8 * 1024)),
    ("CLAUDE.md", Some(8 * 1024)),
];

/// Steps for checks by hand, beside the tests they complement.
fn is_manual_steps(path: &str) -> bool {
    path.starts_with("crates/") && path.contains("/tests/")
}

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
    let installed = [format!("assets/{name}.desktop"), format!("assets/{name}.service")];
    let mut hits = Vec::new();
    for (path, text) in files() {
        let docs = path.ends_with(".md");
        let generated = path.ends_with("Cargo.lock");
        if docs || generated || path == IDENTITY_FILE || installed.contains(&path) {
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
        "project name outside Cargo package names, the desktop entry, the user service and the identity section of consts.rs; \
         refer to it through those constants or the crate aliases `engine` / `provider`",
        hits,
    );
}

#[test]
fn markdown_stays_few_and_short() {
    let mut hits = Vec::new();
    for (path, text) in files() {
        if !path.ends_with(".md") || is_manual_steps(&path) {
            continue;
        }
        match MARKDOWN.iter().find(|(known, _)| *known == path) {
            None => hits.push(format!("{path}: not in the list")),
            Some((_, Some(limit))) if text.len() > *limit => {
                hits.push(format!("{path}: {} bytes, at most {limit}", text.len()));
            }
            Some(_) => {}
        }
    }
    assert_none("Markdown beyond what the repository keeps", hits);
}

#[test]
fn code_names_no_markdown_file() {
    let mut hits = Vec::new();
    for (path, text) in files().iter().filter(|(path, _)| path.ends_with(".rs")) {
        for (n, line) in text.lines().enumerate() {
            let named = line
                .split(|c: char| !c.is_alphanumeric() && !"._-/".contains(c))
                .any(|word| word.trim_end_matches('.').ends_with(".md"));
            if named && !path.ends_with("tests/conventions.rs") {
                hits.push(format!("{path}:{}", n + 1));
            }
        }
    }
    assert_none("a Markdown file named in code; state the reason there instead", hits);
}
