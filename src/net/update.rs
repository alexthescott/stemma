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
    parse(&body, current)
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

fn parse(body: &Value, current: &str) -> Result<Latest, String> {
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
    Ok(Latest {
        newer: is_newer(&version, current),
        version,
        page,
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
        let l = parse(&body, "0.2.0").unwrap();
        assert_eq!(l.version, "0.3.0");
        assert!(l.newer);
        assert!(!parse(&body, "0.3.0").unwrap().newer);
    }

    #[test]
    fn a_page_that_is_not_github_is_not_offered_for_opening() {
        let body = json!({"tag_name": "v9.0.0", "html_url": "file:///etc/passwd"});
        assert_eq!(parse(&body, "0.1.0").unwrap().page, "");
    }

    #[test]
    fn an_answer_without_a_version_is_an_error() {
        assert!(parse(&json!({}), "0.1.0").is_err());
    }
}
