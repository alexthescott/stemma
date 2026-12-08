//! Asked only when a person presses "check for updates"; nothing runs by itself or downloads.
//! The request carries no identity: a fixed client name, no version, account or address.

use serde_json::Value;
use std::time::Duration;

/// The release GitHub marks "latest" (never a draft or a prerelease).
const LATEST: &str = "https://api.github.com/repos/alexthescott/stemma/releases/latest";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Latest {
    pub version: String,
    pub page: String,
    pub newer: bool,
    /// The release notes, plain text, cut to [`NOTES_MAX`] characters.
    pub notes: String,
    /// The package for this computer, from the release's own files: `(name, github.com address)`.
    /// The person downloads it; Stemma never does.
    pub download: Option<(String, String)>,
}

/// The notes are shown in a small box; the release page has the rest.
const NOTES_MAX: usize = 1500;

/// The end of the package name that fits this computer (docs/install.md, "The packages").
fn package_suffix() -> &'static str {
    let deb = std::path::Path::new("/etc/debian_version").exists();
    match (std::env::consts::OS, std::env::consts::ARCH, deb) {
        ("macos", _, _) => "-macos-universal.dmg",
        ("windows", "aarch64", _) => "-windows-aarch64-setup.exe",
        ("windows", _, _) => "-windows-x86_64-setup.exe",
        ("linux", "aarch64", true) => "-linux-aarch64.deb",
        ("linux", "aarch64", false) => "-linux-aarch64.AppImage",
        ("linux", _, true) => "-linux-x86_64.deb",
        _ => "-linux-x86_64.AppImage",
    }
}

/// `current` is compared locally, never sent.
pub fn check(current: &str) -> Result<Latest, String> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .tls_config(super::http::tls())
        .timeout_global(Some(Duration::from_secs(10)))
        .build()
        .into();
    let body: Value = agent
        .get(LATEST)
        .header("User-Agent", "stemma")
        .header("Accept", "application/vnd.github+json")
        .call()
        .map_err(|e| why_not(&e))?
        .body_mut()
        .read_json()
        .map_err(|e| format!("the release list was not understood: {e}"))?;
    parse(&body, current, package_suffix())
}

/// GitHub answers an anonymous 404 both for no published release and for a private repository.
fn why_not(e: &ureq::Error) -> String {
    match e {
        ureq::Error::StatusCode(404) => {
            "no published releases to compare with (the repository has none, or is private)".into()
        }
        e => format!("could not reach the release list: {e}"),
    }
}

fn parse(body: &Value, current: &str, suffix: &str) -> Result<Latest, String> {
    let tag = body["tag_name"]
        .as_str()
        .ok_or("the release list named no version")?;
    let version = tag.trim_start_matches('v').to_owned();
    let page = body["html_url"].as_str().unwrap_or_default().to_owned();
    // Only a github.com page: the caller opens it.
    let page = if page.starts_with("https://github.com/") {
        page
    } else {
        String::new()
    };
    let notes: String = body["body"]
        .as_str()
        .unwrap_or_default()
        .trim()
        .chars()
        .take(NOTES_MAX)
        .collect();
    let download = body["assets"].as_array().and_then(|assets| {
        assets.iter().find_map(|a| {
            let name = a["name"].as_str()?;
            let url = a["browser_download_url"].as_str()?;
            (name.starts_with("stemma-")
                && name.ends_with(suffix)
                && url.starts_with("https://github.com/"))
            .then(|| (name.to_owned(), url.to_owned()))
        })
    });
    Ok(Latest {
        newer: is_newer(&version, current),
        version,
        page,
        notes,
        download,
    })
}

/// Numeric per part (`0.10.0` > `0.9.0`); a version that is not dotted numbers is never newer.
pub fn is_newer(latest: &str, current: &str) -> bool {
    fn parts(v: &str) -> Option<Vec<u64>> {
        let core = v.trim_start_matches('v').split(['-', '+']).next()?;
        core.split('.').map(|p| p.parse().ok()).collect()
    }
    match (parts(latest), parts(current)) {
        (Some(l), Some(c)) => l > c,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn no_releases_is_said_plainly() {
        let msg = why_not(&ureq::Error::StatusCode(404));
        assert!(msg.starts_with("no published releases"), "{msg}");
        let other = why_not(&ureq::Error::StatusCode(500));
        assert!(
            other.starts_with("could not reach the release list"),
            "{other}"
        );
    }

    #[test]
    fn the_notes_and_this_computers_package_come_from_the_release_and_only_from_github() {
        let body = json!({
            "tag_name": "v0.0.2",
            "html_url": "https://github.com/alexthescott/stemma/releases/tag/v0.0.2",
            "body": format!("  fixes  {}", "x".repeat(5000)),
            "assets": [
                {"name": "stemma-0.0.2-linux-x86_64.deb", "browser_download_url": "https://github.com/a/b/stemma-0.0.2-linux-x86_64.deb"},
                {"name": "stemma-0.0.2-macos-universal.dmg", "browser_download_url": "https://elsewhere.example/stemma.dmg"},
                {"name": "stemma-0.0.2-windows-x86_64-setup.exe", "browser_download_url": "https://github.com/a/b/stemma-0.0.2-windows-x86_64-setup.exe"},
            ],
        });
        let l = parse(&body, "0.0.1", "-windows-x86_64-setup.exe").unwrap();
        assert!(l.newer);
        assert!(l.notes.starts_with("fixes"));
        assert_eq!(l.notes.chars().count(), NOTES_MAX);
        assert_eq!(
            l.download,
            Some((
                "stemma-0.0.2-windows-x86_64-setup.exe".into(),
                "https://github.com/a/b/stemma-0.0.2-windows-x86_64-setup.exe".into()
            ))
        );
        // A package hosted anywhere but github.com is never offered.
        assert_eq!(
            parse(&body, "0.0.1", "-macos-universal.dmg")
                .unwrap()
                .download,
            None
        );
    }

    #[test]
    fn numbers_compare_as_numbers() {
        assert!(is_newer("0.10.0", "0.9.0"));
        assert!(is_newer("0.0.2", "0.0.1"));
        assert!(is_newer("0.1.0", "0.0.9"));
        assert!(!is_newer("0.0.1-rc1", "0.0.1"));
        assert!(is_newer("v1.0.0", "0.9.9"));
        assert!(!is_newer("0.1.0", "0.1.0"));
        assert!(!is_newer("0.1.0", "0.2.0"));
        assert!(!is_newer("nightly", "0.1.0"));
        assert!(!is_newer("0.2.0", "garbage"));
    }

    #[test]
    fn a_release_answer_is_read_and_compared() {
        let body = json!({"tag_name": "v0.3.0", "html_url": "https://github.com/alexthescott/stemma/releases/tag/v0.3.0"});
        let l = parse(&body, "0.2.0", ".dmg").unwrap();
        assert_eq!(l.version, "0.3.0");
        assert!(l.newer);
        assert!(!parse(&body, "0.3.0", ".dmg").unwrap().newer);
    }

    #[test]
    fn a_page_that_is_not_github_is_not_offered_for_opening() {
        let body = json!({"tag_name": "v9.0.0", "html_url": "file:///etc/passwd"});
        assert_eq!(parse(&body, "0.1.0", ".dmg").unwrap().page, "");
    }

    #[test]
    fn an_answer_without_a_version_is_an_error() {
        assert!(parse(&json!({}), "0.1.0", ".dmg").is_err());
    }
}
