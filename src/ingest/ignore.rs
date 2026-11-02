//! Ignore rules: basename globs (`*`, `?`). A trailing `/` restricts a pattern to directories.

pub const DEFAULT_PATTERNS: &[&str] = &[
    ".DS_Store",
    "Thumbs.db",
    "desktop.ini",
    "._*",
    "*.tmp",
    "Backup/", // Ableton autosave folder
    "Icon\r",  // Finder custom-folder-icon file; its name ends in a carriage return
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IgnoreRules {
    patterns: Vec<String>,
}

impl Default for IgnoreRules {
    fn default() -> Self {
        Self::new(DEFAULT_PATTERNS.iter().map(|s| (*s).to_owned()))
    }
}

impl IgnoreRules {
    pub fn new(patterns: impl IntoIterator<Item = String>) -> Self {
        Self {
            patterns: patterns
                .into_iter()
                // Only strip spaces/newlines: a trailing '\r' can be part of the name ("Icon\r").
                .map(|p| p.trim_matches([' ', '\t', '\n']).to_owned())
                .filter(|p| !p.is_empty())
                .collect(),
        }
    }

    pub fn patterns(&self) -> &[String] {
        &self.patterns
    }

    /// Whether a relative `/`-separated file path hits a rule at any level
    /// (every component but the last is a directory).
    pub fn is_path_ignored(&self, path: &str) -> bool {
        let comps: Vec<&str> = path.split('/').collect();
        let last = comps.len().saturating_sub(1);
        comps
            .iter()
            .enumerate()
            .any(|(i, c)| self.is_ignored(c, i != last))
    }

    pub fn is_ignored(&self, name: &str, is_dir: bool) -> bool {
        self.patterns.iter().any(|p| match p.strip_suffix('/') {
            Some(dir_pat) => is_dir && glob_match(dir_pat, name),
            None => glob_match(p, name),
        })
    }
}

/// Minimal glob: `*` matches any run (including empty), `?` any single char.
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let (p, t): (Vec<char>, Vec<char>) = (pattern.chars().collect(), text.chars().collect());
    let (mut pi, mut ti) = (0, 0);
    let mut backtrack: Option<(usize, usize)> = None;
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            backtrack = Some((pi, ti));
            pi += 1;
        } else if let Some((sp, st)) = backtrack {
            pi = sp + 1;
            ti = st + 1;
            backtrack = Some((sp, st + 1));
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|&c| c == '*')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn globs() {
        assert!(glob_match("*.tmp", "a.tmp"));
        assert!(glob_match("._*", "._foo"));
        assert!(glob_match("a?c", "abc"));
        assert!(glob_match("*", ""));
        assert!(!glob_match("*.tmp", "a.tmpx"));
        assert!(!glob_match("._*", "foo._bar"));
        assert!(glob_match("a*b*c", "aXXbYYc"));
    }

    #[test]
    fn path_level_matching() {
        let r = IgnoreRules::default();
        assert!(r.is_path_ignored("a/b/.DS_Store"));
        assert!(
            r.is_path_ignored("Set/Backup/old.als"),
            "ignored directory anywhere in the path"
        );
        assert!(
            !r.is_path_ignored("Set/Backup"),
            "Backup/ only matches directories; as the last component it is a file"
        );
        assert!(!r.is_path_ignored("Set/live.als"));
    }

    #[test]
    fn default_rules() {
        let r = IgnoreRules::default();
        for n in [
            ".DS_Store",
            "Thumbs.db",
            "desktop.ini",
            "._x",
            "x.tmp",
            "Icon\r",
        ] {
            assert!(r.is_ignored(n, false), "{n}");
        }
        assert!(r.is_ignored("Backup", true));
        assert!(
            !r.is_ignored("Backup", false),
            "Backup/ only matches directories"
        );
        assert!(!r.is_ignored("kick.wav", false));
        assert!(
            !r.is_ignored("Icon", false),
            "only the carriage-return variant is Finder junk"
        );
    }
}
