//! Path normalization and cross-platform validity checks (docs/spec.md §8).
//! Pure functions, so they are testable on any filesystem.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use unicode_normalization::UnicodeNormalization;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Problem {
    /// Names must be valid UTF-8; we reject rather than guess an encoding.
    NonUtf8 { display: String },
    /// Not usable on Windows. Never silently renamed.
    WindowsInvalid { path: String, reason: String },
    /// Paths that differ only by case; they cannot coexist on macOS/Windows.
    CaseCollision { paths: Vec<String> },
    /// Different byte sequences that normalize to the same NFC path.
    NormalizationCollision { path: String },
}

impl std::fmt::Display for Problem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NonUtf8 { display } => write!(
                f,
                "file name is not valid UTF-8: {display} (rename it; Stemma does not guess encodings)"
            ),
            Self::WindowsInvalid { path, reason } => {
                write!(f, "{path}: {reason} (invalid on Windows; rename it)")
            }
            Self::CaseCollision { paths } => write!(
                f,
                "paths differ only by letter case and would collide on macOS/Windows: {}",
                paths.join(", ")
            ),
            Self::NormalizationCollision { path } => write!(
                f,
                "{path}: two files have names that are identical after Unicode normalization"
            ),
        }
    }
}

pub fn nfc(s: &str) -> String {
    s.nfc().collect()
}

/// Normalizes a client-supplied relative path (`a/b/c.wav`) to the stored form:
/// NFC, `/`-separated, no empty/`.`/`..` components, no control characters.
/// Windows-validity and collisions are checked separately.
pub fn normalize_relative(raw: &str) -> Result<String, String> {
    if raw.is_empty() || raw.len() > 4096 {
        return Err("path is empty or too long".into());
    }
    if raw.starts_with('/') {
        return Err("path must be relative".into());
    }
    let mut parts = Vec::new();
    for comp in raw.split('/') {
        if comp.is_empty() || comp == "." || comp == ".." {
            return Err(format!("path {raw:?} has an empty, '.' or '..' component"));
        }
        if comp.chars().any(|c| (c as u32) < 32 || c == '\u{7f}') {
            return Err(format!("path {raw:?} contains control characters"));
        }
        parts.push(nfc(comp));
    }
    Ok(parts.join("/"))
}

/// One path component to NFC UTF-8, or the lossy display form on failure.
pub fn component_to_nfc(c: &OsStr) -> Result<String, String> {
    match c.to_str() {
        Some(s) => Ok(nfc(s)),
        None => Err(c.to_string_lossy().into_owned()),
    }
}

const RESERVED: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// Why a single path component is invalid on Windows, if it is.
pub fn windows_problem(component: &str) -> Option<String> {
    if let Some(c) = component
        .chars()
        .find(|c| matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*' | '\\') || (*c as u32) < 32)
    {
        return Some(format!("contains the character {c:?}"));
    }
    if component.ends_with('.') || component.ends_with(' ') {
        return Some("ends with a dot or space".into());
    }
    // Reserved even with an extension: "con.txt" is still CON.
    let stem = component.split('.').next().unwrap_or(component);
    if RESERVED.iter().any(|r| r.eq_ignore_ascii_case(stem)) {
        return Some(format!("{stem:?} is a reserved device name"));
    }
    None
}

/// Checks a full set of normalized file paths for Windows-invalid components and
/// case collisions. Directory prefixes take part in collision detection.
pub fn validate_paths(paths: &[String]) -> Vec<Problem> {
    let mut problems = Vec::new();

    let mut bad_components = std::collections::BTreeSet::new();
    for path in paths {
        for comp in path.split('/') {
            if let Some(reason) = windows_problem(comp) {
                if bad_components.insert((path.clone(), comp.to_owned())) {
                    problems.push(Problem::WindowsInvalid {
                        path: path.clone(),
                        reason: format!("component {comp:?} {reason}"),
                    });
                }
            }
        }
    }

    // folded -> distinct original spellings (files and every ancestor directory)
    let mut by_fold: BTreeMap<String, std::collections::BTreeSet<String>> = BTreeMap::new();
    for path in paths {
        let mut end = 0;
        for comp in path.split('/') {
            end += comp.len();
            let prefix = &path[..end];
            by_fold
                .entry(prefix.to_lowercase())
                .or_default()
                .insert(prefix.to_owned());
            end += 1; // the '/'
        }
    }
    for spellings in by_fold.into_values().filter(|s| s.len() > 1) {
        problems.push(Problem::CaseCollision {
            paths: spellings.into_iter().collect(),
        });
    }
    problems
}

/// Joins a stored path (`Samples/kick.wav`) onto `root`, refusing anything that could land
/// outside it or mean something else on another OS: an empty path, empty, `.` or `..`
/// components, a leading `/`, and any component [`windows_problem`] refuses (`\\`, a separator
/// on Windows; `:`, a drive prefix; NUL; device names like `NUL` or `con.txt`; a trailing dot or
/// space, which Windows strips, so `a.` would become `a`). Every way into the store already
/// rejects these; this guards the read side, where a manifest comes back from disk, a server or
/// a peer. It applies on every OS so a store behaves the same wherever it is checked out. The
/// error names the path.
pub fn safe_join(root: &Path, rel: &str) -> Result<PathBuf, String> {
    let unsafe_path = || format!("{rel:?}");
    if rel.is_empty() {
        return Err(unsafe_path());
    }
    let mut joined = root.to_path_buf();
    for part in rel.split('/') {
        if part.is_empty() || part == "." || part == ".." || windows_problem(part).is_some() {
            return Err(unsafe_path());
        }
        joined.push(part);
    }
    Ok(joined)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_join_keeps_every_path_inside_the_root() {
        let root = Path::new("/data/music");
        for bad in [
            "",
            ".",
            "..",
            "../x",
            "a/../../x",
            "a/./b",
            "/etc/passwd",
            "a//b",
            "a/",
            "a\\b",
            "..\\x",
            "c:evil",
            "C:/x",
            "a\0b",
            // Names Windows reinterprets: a device, or a name it trims to another file's.
            "NUL",
            "Samples/con.wav",
            "aux/kick.wav",
            "kick.wav.",
            "take ",
            "Takes./a.wav",
        ] {
            assert!(safe_join(root, bad).is_err(), "{bad:?} was accepted");
        }
        assert_eq!(
            safe_join(root, "Samples/kick.wav").unwrap(),
            root.join("Samples").join("kick.wav")
        );
        assert_eq!(safe_join(root, "..ok").unwrap(), root.join("..ok"));
    }

    fn v(paths: &[&str]) -> Vec<Problem> {
        validate_paths(
            &paths
                .iter()
                .map(std::string::ToString::to_string)
                .collect::<Vec<_>>(),
        )
    }

    #[test]
    fn nfd_becomes_nfc() {
        let nfd = "e\u{301}.wav";
        let nfc_form = "\u{e9}.wav";
        assert_ne!(nfd, nfc_form);
        assert_eq!(nfc(nfd), nfc_form);
        assert_eq!(nfc(nfc_form), nfc_form);
    }

    #[test]
    fn normalize_relative_rules() {
        assert_eq!(normalize_relative("a/b.wav").unwrap(), "a/b.wav");
        assert_eq!(normalize_relative("e\u{301}/x").unwrap(), "\u{e9}/x");
        for bad in [
            "",
            "/abs",
            "a//b",
            "a/./b",
            "../x",
            "a/../b",
            "a/b/",
            "tab\tname",
            "nul\0",
        ] {
            assert!(normalize_relative(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn clean_paths_pass() {
        assert!(v(&["a/b.wav", "a/c.wav", "d.txt"]).is_empty());
    }

    #[test]
    fn detects_case_collision_in_files_and_dirs() {
        let p = v(&["drums/Kick.wav", "drums/kick.wav"]);
        assert_eq!(
            p,
            vec![Problem::CaseCollision {
                paths: vec!["drums/Kick.wav".into(), "drums/kick.wav".into()]
            }]
        );
        let p = v(&["Samples/a.wav", "samples/b.wav"]);
        assert!(p.iter().any(
            |x| matches!(x, Problem::CaseCollision { paths } if paths == &["Samples", "samples"])
        ));
    }

    #[test]
    fn same_name_in_different_dirs_is_fine() {
        assert!(v(&["a/kick.wav", "b/Kick.wav"]).is_empty());
    }

    #[test]
    fn windows_reserved_and_bad_chars() {
        for bad in [
            "CON",
            "nul.txt",
            "Com1.wav",
            "lpt9",
            "a:b",
            "what?",
            "x*y",
            "q\"r",
            "p|q",
            "a<b",
            "a>b",
            "trail.",
            "trail ",
            "tab\tname",
        ] {
            assert!(windows_problem(bad).is_some(), "{bad:?} should be rejected");
        }
        for ok in [
            "console",
            "com10",
            "kick.wav",
            "a b",
            ".hidden",
            "CONX.txt",
            "résumé.txt",
        ] {
            assert!(windows_problem(ok).is_none(), "{ok:?} should be accepted");
        }
    }

    #[test]
    fn reports_windows_problem_with_path() {
        let p = v(&["good/nul.txt"]);
        assert!(matches!(&p[0], Problem::WindowsInvalid { path, .. } if path == "good/nul.txt"));
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_component_rejected_with_lossy_display() {
        use std::os::unix::ffi::OsStrExt;
        let name = OsStr::from_bytes(b"bad\xff.wav");
        let err = component_to_nfc(name).unwrap_err();
        assert!(err.contains("bad") && err.contains(".wav"));
    }
}
