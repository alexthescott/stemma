//! Cross-platform path rules: docs/spec.md §8.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use unicode_normalization::UnicodeNormalization;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Problem {
    NonUtf8 { display: String },
    WindowsInvalid { path: String, reason: String },
    CaseCollision { paths: Vec<String> },
    NormalizationCollision { path: String },
    FileAndFolder { path: String },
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
            Self::FileAndFolder { path } => write!(
                f,
                "{path} is both a file and a folder; rename one of them"
            ),
        }
    }
}

pub fn nfc(s: &str) -> String {
    s.nfc().collect()
}

/// Windows validity and collisions are checked separately ([`validate_paths`]).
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

/// `Err` holds the lossy display form.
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

/// Directory prefixes take part in case-collision detection.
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

/// A file whose path is also a folder (`stems` beside `stems/kick.wav`): no version can hold both.
pub fn file_folder_clashes(files: &[String], dirs: &[String]) -> Vec<Problem> {
    let file_set: std::collections::HashSet<&str> = files.iter().map(String::as_str).collect();
    let mut clashes = std::collections::BTreeSet::new();
    for p in files.iter().chain(dirs) {
        if dirs.contains(p) && file_set.contains(p.as_str()) {
            clashes.insert(p.clone());
        }
        for (i, _) in p.match_indices('/') {
            if file_set.contains(&p[..i]) {
                clashes.insert(p[..i].to_owned());
            }
        }
    }
    clashes
        .into_iter()
        .map(|path| Problem::FileAndFolder { path })
        .collect()
}

/// Refuses anything that could land outside `root` or mean something else on another OS (`..`,
/// a leading `/`, `\\`, `:`, device names, a trailing dot or space Windows strips). Guards the
/// read side (manifests from disk, a server or a peer), on every OS alike.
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

/// A free name for a copy kept beside `path`: `a/kick.wav` -> `a/kick (tag).wav`, then
/// `a/kick (tag 2).wav`. Only the file name changes: a `/` in the tag (line names may have one)
/// must not make a folder, nor any character Windows refuses.
pub fn beside_name(path: &str, tag: &str, taken: &dyn Fn(&str) -> bool) -> String {
    let (dir, file) = match path.rfind('/') {
        Some(i) => (&path[..=i], &path[i + 1..]),
        None => ("", path),
    };
    // A leading dot is part of the name (".gitignore"), not an extension.
    let (stem, ext) = match file.rfind('.') {
        Some(i) if i > 0 => (&file[..i], &file[i..]),
        _ => (file, ""),
    };
    let tag: String = tag
        .chars()
        .map(|c| {
            if c.is_control() || "/\\:*?\"<>|".contains(c) {
                '-'
            } else {
                c
            }
        })
        .collect();
    (1..)
        .map(|n| match n {
            1 => format!("{dir}{stem} ({tag}){ext}"),
            n => format!("{dir}{stem} ({tag} {n}){ext}"),
        })
        .find(|name| !taken(name))
        .unwrap_or_else(|| path.to_owned())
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
    fn a_path_that_is_both_a_file_and_a_folder_is_named_once() {
        let s = |v: &[&str]| v.iter().map(|p| (*p).to_owned()).collect::<Vec<_>>();
        let clash = |p: &str| Problem::FileAndFolder { path: p.into() };
        assert_eq!(
            file_folder_clashes(&s(&["stems", "stems/x.txt", "stems/y.txt"]), &[]),
            vec![clash("stems")]
        );
        assert_eq!(
            file_folder_clashes(&s(&["notes.txt"]), &s(&["notes.txt", "a/notes.txt/deep"])),
            vec![clash("notes.txt")]
        );
        assert_empty!(file_folder_clashes(
            &s(&["stems/x.txt", "stems2", "stems.wav"]),
            &s(&["stems", "empty"])
        ));
    }

    #[test]
    fn clean_paths_pass() {
        assert_empty!(v(&["a/b.wav", "a/c.wav", "d.txt"]));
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
        assert_empty!(v(&["a/kick.wav", "b/Kick.wav"]));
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
