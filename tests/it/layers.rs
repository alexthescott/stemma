//! Keeps the modules layered: production code may only import from a lower layer. Without this,
//! one convenient import is all it takes to tie two modules into a cycle again.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

/// Lowest first. A module may use anything in an earlier layer.
const LAYERS: &[&[&str]] = &[
    &["locks", "human"],
    &["model", "platform", "parallel"],
    &["logging", "failure"],
    &["store", "db", "ingest"],
    &["identity", "net"],
    &["repo"],
    &["peer", "client", "preview"],
    &["server"],
    &["service", "tray"],
    &["cli"],
];

/// The only imports allowed between modules in one layer: (from, to).
const SAME_LAYER: &[(&str, &str)] = &[
    ("ingest", "store"),
    ("net", "identity"),
    ("service", "tray"),
    ("tray", "service"),
];

fn layer_of(module: &str) -> Option<usize> {
    LAYERS.iter().position(|l| l.contains(&module))
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// The file without its test module, which may reach across layers to set things up.
fn production_code(text: &str) -> &str {
    super::hygiene::production_code(text)
}

/// Every module named by a `crate::<name>` path, skipping comments.
fn imported_modules(code: &str) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    for line in code.lines().filter(|l| !l.trim_start().starts_with("//")) {
        for (at, _) in line.match_indices("crate::") {
            let rest = &line[at + "crate::".len()..];
            let end = rest
                .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                .unwrap_or(rest.len());
            found.insert(rest[..end].to_owned());
        }
    }
    found
}

fn violations(src: &Path) -> Vec<String> {
    let mut files = Vec::new();
    rust_files(src, &mut files);
    let mut problems = Vec::new();
    for file in files {
        let relative = file.strip_prefix(src).unwrap();
        let name = relative.file_name().unwrap().to_str().unwrap();
        if name.contains("test") {
            continue;
        }
        let first = relative.components().next().unwrap();
        let module = first.as_os_str().to_str().unwrap().trim_end_matches(".rs");
        let Some(mine) = layer_of(module) else {
            continue;
        };
        for used in imported_modules(production_code(&fs::read_to_string(&file).unwrap())) {
            let Some(theirs) = layer_of(&used) else {
                continue;
            };
            let allowed =
                used == module || theirs < mine || SAME_LAYER.contains(&(module, used.as_str()));
            if !allowed {
                let shown = relative.display().to_string().replace('\\', "/");
                problems.push(format!("{shown} imports {used}"));
            }
        }
    }
    problems.sort();
    problems
}

#[test]
fn every_top_level_module_has_a_layer() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    for entry in fs::read_dir(&src).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name().into_string().unwrap();
        let module = name.trim_end_matches(".rs");
        // `web` holds the frontend, not Rust.
        if module != "main" && module != "web" {
            assert!(layer_of(module).is_some(), "add {module} to LAYERS");
        }
    }
}

#[test]
fn production_code_only_imports_from_lower_layers() {
    let problems = violations(&Path::new(env!("CARGO_MANIFEST_DIR")).join("src"));
    assert!(
        problems.is_empty(),
        "layering broken:\n{}",
        problems.join("\n")
    );
}

#[test]
fn the_check_notices_a_higher_layer_import() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("store")).unwrap();
    fs::write(
        dir.path().join("store/bad.rs"),
        "// crate::cli in a comment is fine\nuse crate::repo::Repo;\n",
    )
    .unwrap();
    assert_eq!(violations(dir.path()), ["store/bad.rs imports repo"]);
}
