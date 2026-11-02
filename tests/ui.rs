//! Runs the browser-side logic tests (`tests/ui/*.test.mjs`) with Node, when Node is installed.
//! The frontend has no build step and no dependencies, so these only need `node` itself.

use std::process::Command;

#[test]
fn frontend_logic_tests_pass() {
    let version = Command::new("node").arg("--version").output();
    let Ok(out) = version else {
        eprintln!("node not installed; skipping frontend logic tests");
        return;
    };
    let text = String::from_utf8_lossy(&out.stdout);
    let major: u32 = text
        .trim()
        .trim_start_matches('v')
        .split('.')
        .next()
        .and_then(|m| m.parse().ok())
        .unwrap_or(0);
    if major < 22 {
        eprintln!("node {text} is too old for ES-module detection; skipping");
        return;
    }
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/ui");
    let mut tests: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "mjs"))
        .collect();
    tests.sort();
    assert!(!tests.is_empty());
    let res = Command::new("node")
        .arg("--test")
        .args(&tests)
        .output()
        .unwrap();
    assert!(
        res.status.success(),
        "frontend tests failed:\n{}\n{}",
        String::from_utf8_lossy(&res.stdout),
        String::from_utf8_lossy(&res.stderr)
    );
}
