//! Pins the constructs that carry security or availability risk, so a new one is a decision and
//! not an accident. Each rule counts occurrences per production file and compares them with the
//! table below; a file that gains one fails the test, and so does a file that loses one (lower
//! the number, so the table keeps telling the truth).
//!
//! When a test fails because you meant to add something: add it, update the number here, and say
//! why in the commit. Every entry is a place a reviewer should look at again.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

type Counts = BTreeMap<String, usize>;

/// `unsafe` blocks, functions and impls: FFI to libc and the Windows API, nothing else.
const UNSAFE: &[(&str, usize)] = &[
    ("client/creds.rs", 3),
    ("logging.rs", 3),
    ("cli/winargs.rs", 1),
    // Reading the person's own SID for the private ACL is the fourth.
    ("platform.rs", 4),
    // Copy-on-write clones: clonefile (macOS), FICLONE (Linux), and on Windows the ReFS block
    // cloning calls (volume flags, integrity settings, end of file, DeviceIoControl, a POD view).
    ("platform/clone.rs", 7),
    ("platform/volumes.rs", 3),
    ("service/schtasks.rs", 8),
    // The native window's alert, confirm and prompt dialogs, added to wry's WKWebView delegate
    // at run time.
    ("tray/native_panels.rs", 2),
];

/// Programs we start. Every one is given arguments, never a shell line.
const COMMANDS: &[(&str, usize)] = &[
    ("client/mod.rs", 1),
    ("platform.rs", 8),
    ("platform/volumes.rs", 1),
    ("preview/audio.rs", 2),
    ("net/tailscale.rs", 1),
    ("preview/ffmpeg.rs", 2),
    ("server/nodes.rs", 1),
    ("service/launchd.rs", 2),
    ("service/schtasks.rs", 2),
    ("service/systemd.rs", 2),
    ("tray/shell.rs", 7),
];

/// SQL assembled with `format!`. Each interpolates a constant (a column list or a fixed table
/// list), never text from a request; values always go through `?` parameters.
const FORMATTED_SQL: &[(&str, usize)] = &[("repo/delete.rs", 1), ("repo/peers.rs", 4)];

/// `.unwrap()` and `.expect(` in the code that handles requests, peers and the store. A request
/// must never be able to panic a worker, so each is an invariant or a start-up check.
const PANICS: &[(&str, usize)] = &[
    ("identity/mod.rs", 2),
    // A fixed-length seed, an exact-length signature buffer, OS randomness; never on verify.
    ("identity/pq.rs", 3),
    ("model/mod.rs", 1),
    ("server/session.rs", 1),
    ("server/state.rs", 2),
    ("server/upload/committing.rs", 1),
    ("server/upload/zipfile.rs", 1),
    ("store/loose.rs", 3),
];

/// Modules whose production code answers to the network or owns the data directory.
const PANIC_SCOPE: &[&str] = &["server", "peer", "net", "identity", "store", "model"];

/// `http://` and `https://` literals in production code. This app never calls home, so each of
/// these is an address the person typed, a documented local one, or a link in the UI text.
const URLS: &[(&str, usize)] = &[
    ("cli/install_cmds.rs", 3),
    ("client/status.rs", 1),
    ("client/watch.rs", 1),
    ("main.rs", 1),
    ("net/host.rs", 9),
    ("net/reach.rs", 4),
    ("net/tailscale.rs", 3),
    // The release check a person starts with a button (net/update.rs): the GitHub release list, and
    // the checks that the page and the package offered for opening are github.com ones.
    ("net/update.rs", 3),
    ("platform.rs", 2),
    ("repo/datadir.rs", 2),
    ("repo/peers.rs", 2),
    ("server/client_mode.rs", 2),
    ("server/exposure.rs", 5),
    ("server/locality.rs", 2),
    ("server/reach.rs", 1),
    ("server/vouch.rs", 2),
    ("server/webauthn.rs", 2),
    ("service/launchd.rs", 1),
    ("service/schtasks.rs", 1),
    ("tray/model.rs", 6),
    ("tray/shell.rs", 3),
    // The native window's passkey page answers on a one-time 127.0.0.1 listener.
    ("tray/native_window.rs", 1),
];

/// Lines that use a cryptographic library: the inventory of docs/crypto.md, kept honest. A new
/// signature, cipher, key derivation or TLS setting is a decision; see that doc for which
/// algorithms are quantum-vulnerable. Hashing with blake3 is content addressing and not counted.
const CRYPTO: &[(&str, usize)] = &[
    ("identity/export.rs", 3),
    ("identity/mod.rs", 1),
    ("identity/pq.rs", 1),
    ("net/http.rs", 3),
    ("server/auth.rs", 2),
    ("server/state.rs", 5),
    // The passkey ceremony, and naming each passkey's algorithm (docs/crypto.md, "Passkeys").
    ("server/webauthn.rs", 3),
];

const CRYPTO_CRATES: &[&str] = &[
    "ed25519_dalek",
    "argon2",
    "rustls",
    "aws_lc_rs",
    "ml_dsa",
    "webauthn_rs",
];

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

/// The file without its test module. Lines may end in `\r\n`: git checks files out that way on
/// Windows, and the whole file would otherwise count as production code there.
pub(crate) fn production_code(text: &str) -> &str {
    [
        "#[cfg(test)]\nmod ",
        "#[cfg(test)]\npub mod ",
        "#[cfg(test)]\r\nmod ",
        "#[cfg(test)]\r\npub mod ",
    ]
    .iter()
    .flat_map(|marker| text.match_indices(marker).map(|(at, _)| at))
    // An inline module (`mod tests {`), not a declaration of a test-only file (`mod testkit;`),
    // which production code may follow.
    .filter(|&at| {
        let line = text[at..].lines().nth(1).unwrap_or("");
        line.trim_end().ends_with('{')
    })
    .min()
    .map_or(text, |at| &text[..at])
}

#[test]
fn the_test_module_is_found_whatever_the_line_endings() {
    let unix = "fn a() {}\n#[cfg(test)]\nmod tests {\n  x.unwrap();\n}\n";
    assert_eq!(production_code(unix), "fn a() {}\n");
    let windows = unix.replace('\n', "\r\n");
    assert_eq!(production_code(&windows), "fn a() {}\r\n");
    // A test-only file declared near the top hides nothing after it.
    let declared = "mod a;\n#[cfg(test)]\nmod testkit;\nfn b() {}\n#[cfg(test)]\nmod tests {\n}\n";
    assert_eq!(
        production_code(declared),
        "mod a;\n#[cfg(test)]\nmod testkit;\nfn b() {}\n"
    );
}

/// Code lines only: comments, doc comments and blank lines never count.
fn code_lines(code: &str) -> impl Iterator<Item = &str> {
    code.lines().filter(|l| {
        let t = l.trim_start();
        !t.is_empty() && !t.starts_with("//")
    })
}

fn counts(src: &Path, scope: &[&str], count_in_line: fn(&str) -> usize) -> Counts {
    let mut files = Vec::new();
    rust_files(src, &mut files);
    let mut found = Counts::new();
    for file in files {
        let relative = file.strip_prefix(src).unwrap();
        let name = relative.file_name().unwrap().to_str().unwrap();
        if name.contains("test") {
            continue;
        }
        let top = relative.components().next().unwrap().as_os_str();
        let top = top.to_str().unwrap().trim_end_matches(".rs");
        if !scope.is_empty() && !scope.contains(&top) {
            continue;
        }
        let text = fs::read_to_string(&file).unwrap();
        let n: usize = code_lines(production_code(&text)).map(count_in_line).sum();
        if n > 0 {
            found.insert(relative.to_str().unwrap().replace('\\', "/"), n);
        }
    }
    found
}

fn unsafe_in(line: &str) -> usize {
    ["unsafe {", "unsafe fn", "unsafe impl", "unsafe extern"]
        .iter()
        .map(|p| line.matches(p).count())
        .sum()
}

fn command_in(line: &str) -> usize {
    line.matches("Command::new(").count()
}

fn formatted_sql_in(line: &str) -> usize {
    let Some(at) = line.find("format!(") else {
        return 0;
    };
    let sql = [
        "SELECT ", "INSERT ", "UPDATE ", "DELETE ", " WHERE ", "PRAGMA ",
    ];
    usize::from(sql.iter().any(|k| line[at..].contains(k)))
}

fn panic_in(line: &str) -> usize {
    line.matches(".unwrap()").count() + line.matches(".expect(").count()
}

fn url_in(line: &str) -> usize {
    line.matches("http://").count() + line.matches("https://").count()
}

fn crypto_in(line: &str) -> usize {
    usize::from(CRYPTO_CRATES.iter().any(|c| line.contains(c)))
}

fn check(rule: &str, what: &str, expected: &[(&str, usize)], actual: &Counts) {
    let expected: Counts = expected
        .iter()
        .map(|(f, n)| ((*f).to_owned(), *n))
        .collect();
    if *actual == expected {
        return;
    }
    let mut report = String::new();
    for file in actual.keys().chain(expected.keys()) {
        let (a, e) = (actual.get(file), expected.get(file));
        if a != e && !report.contains(&format!("{file}:")) {
            let a = a.copied().unwrap_or(0);
            let e = e.copied().unwrap_or(0);
            report += &format!("  {file}: {a} found, {e} allowed\n");
        }
    }
    let table: String = actual
        .iter()
        .map(|(f, n)| format!("    (\"{f}\", {n}),\n"))
        .collect();
    panic!(
        "{rule}: {what}\n{report}\nIf this is on purpose, review it, then make the table in \
         tests/it/hygiene.rs read:\n{table}"
    );
}

fn src() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("src")
}

#[test]
fn unsafe_code_stays_where_it_is() {
    check(
        "unsafe",
        "unsafe code is only for the OS calls listed here",
        UNSAFE,
        &counts(&src(), &[], unsafe_in),
    );
}

#[test]
fn programs_are_started_only_from_the_listed_places() {
    check(
        "commands",
        "a new place starts a program; check its arguments never come from a request",
        COMMANDS,
        &counts(&src(), &[], command_in),
    );
}

#[test]
fn sql_is_never_built_from_request_text() {
    check(
        "sql",
        "SQL built with format!; values must be ? parameters, and any name a constant",
        FORMATTED_SQL,
        &counts(&src(), &[], formatted_sql_in),
    );
}

#[test]
fn request_handling_code_has_no_new_ways_to_panic() {
    check(
        "panics",
        "unwrap/expect where a bad request, peer or file must produce an error instead",
        PANICS,
        &counts(&src(), PANIC_SCOPE, panic_in),
    );
}

#[test]
fn production_code_names_no_new_web_address() {
    check(
        "urls",
        "this app never calls home; a new address in production code needs a reason",
        URLS,
        &counts(&src(), &[], url_in),
    );
}

#[test]
fn cryptography_is_used_only_from_the_inventoried_places() {
    check(
        "crypto",
        "a new use of a crypto library; add it to docs/crypto.md with its quantum status",
        CRYPTO,
        &counts(&src(), &[], crypto_in),
    );
}

/// An agent built without `tls()` would use no provider (or ring's classical key exchange) and
/// fail its first HTTPS connection. why: docs/crypto.md, "Transport"
#[test]
fn every_http_agent_uses_the_post_quantum_tls_provider() {
    let built = counts(&src(), &[], |l| {
        l.matches("ureq::Agent::config_builder()").count()
    });
    let with_tls = counts(&src(), &[], |l| l.matches(".tls_config(").count());
    assert!(!built.is_empty(), "the counter found no agents at all");
    assert_eq!(
        built, with_tls,
        "every ureq agent must call .tls_config(crate::net::http::tls())"
    );
}

#[test]
fn the_counter_sees_what_it_should_and_ignores_comments_and_tests() {
    let text = "// unsafe { in a comment }\n/// Command::new(\"x\")\nlet a = x.unwrap();\n\
                let b = unsafe { f() };\nlet c = format!(\"SELECT {COLS} FROM t\");\n\
                let d = format!(\"{x} is a name\");\n#[cfg(test)]\nmod tests {\n  x.unwrap();\n}\n";
    let code: Vec<&str> = code_lines(production_code(text)).collect();
    assert_eq!(code.iter().map(|l| unsafe_in(l)).sum::<usize>(), 1);
    assert_eq!(code.iter().map(|l| command_in(l)).sum::<usize>(), 0);
    assert_eq!(code.iter().map(|l| panic_in(l)).sum::<usize>(), 1);
    assert_eq!(code.iter().map(|l| formatted_sql_in(l)).sum::<usize>(), 1);
}

#[test]
fn a_table_that_is_out_of_date_is_reported_with_the_fix() {
    let actual: Counts = [("server/a.rs".to_owned(), 2)].into();
    let result =
        std::panic::catch_unwind(|| check("panics", "why", &[("server/a.rs", 1)], &actual));
    let message = *result.unwrap_err().downcast::<String>().unwrap();
    assert!(
        message.contains("server/a.rs: 2 found, 1 allowed"),
        "{message}"
    );
    assert!(message.contains("(\"server/a.rs\", 2),"), "{message}");
}
