//! Is there a newer Oreyard? Asks GitHub for a project's releases and picks out the one to
//! offer. Nothing about the person or their servers is sent.

use semver::Version;
use serde::Deserialize;

use crate::{Catalog, Result};

/// A release on GitHub; only the fields Oreyard uses.
#[derive(Deserialize)]
struct Release {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
}

/// A version to update to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewVersion {
    /// "0.2.0"
    pub version: String,
    /// The release's tag on GitHub: "v0.2.0". Safe in a web address: it's a plain version.
    pub tag: String,
}

impl Catalog {
    /// The newest release that's newer than `current`, if there is one. `releases_url` is a
    /// project's list of releases on GitHub:
    /// `https://api.github.com/repos/<owner>/<project>/releases`.
    pub fn newer_version(&self, releases_url: &str, current: &str) -> Result<Option<NewVersion>> {
        Ok(newest(self.get_json(releases_url)?, current))
    }
}

/// The newest release worth offering to someone on `current`. Test versions are only offered
/// to people already testing: on a test version, or on 0.x, which is all testing.
fn newest(releases: Vec<Release>, current: &str) -> Option<NewVersion> {
    let current = Version::parse(current).ok()?;
    let testing = current.major == 0 || !current.pre.is_empty();
    releases
        .into_iter()
        .filter(|release| !release.draft)
        .filter_map(|release| {
            // Tags that aren't a version ("nightly") are skipped.
            let version = Version::parse(release.tag_name.trim_start_matches('v')).ok()?;
            let test = release.prerelease || !version.pre.is_empty();
            (version > current && (testing || !test)).then_some((version, release.tag_name))
        })
        .max()
        .map(|(version, tag)| NewVersion {
            version: version.to_string(),
            tag,
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn offered(current: &str, releases: &str) -> Option<String> {
        let releases = serde_json::from_str(releases).unwrap();
        newest(releases, current).map(|new| new.tag)
    }

    #[test]
    fn offers_the_newest_version_whatever_the_order() {
        let list = r#"[{"tag_name": "v0.9.0"}, {"tag_name": "v0.10.0"}, {"tag_name": "v0.2.0"}]"#;
        // By number, not by letter: 0.10 is newer than 0.9.
        assert_eq!(offered("0.1.0", list).as_deref(), Some("v0.10.0"));
        assert_eq!(offered("0.9.0", list).as_deref(), Some("v0.10.0"));
    }

    #[test]
    fn nothing_to_offer() {
        assert_eq!(offered("0.1.0", "[]"), None);
        assert_eq!(offered("0.2.0", r#"[{"tag_name": "v0.2.0"}]"#), None);
        assert_eq!(offered("0.3.0", r#"[{"tag_name": "v0.2.0"}]"#), None);
        assert_eq!(offered("0.1.0", r#"[{"tag_name": "nightly"}]"#), None);
        assert_eq!(
            offered("0.1.0", r#"[{"tag_name": "v0.2.0", "draft": true}]"#),
            None
        );
    }

    #[test]
    fn test_versions_are_for_testers() {
        let list = r#"[{"tag_name": "v2.0.0-beta.1"}, {"tag_name": "v1.9.0", "prerelease": true},
                       {"tag_name": "v1.1.0"}]"#;
        assert_eq!(offered("1.0.0", list).as_deref(), Some("v1.1.0"));
        assert_eq!(offered("0.1.0", list).as_deref(), Some("v2.0.0-beta.1"));
        assert_eq!(
            offered("1.0.0-beta.1", list).as_deref(),
            Some("v2.0.0-beta.1")
        );
        // A finished version is newer than its own tests.
        let done = r#"[{"tag_name": "v0.2.0"}]"#;
        assert_eq!(offered("0.2.0-beta.3", done).as_deref(), Some("v0.2.0"));
    }

    /// `cargo test -p oreyard-core -- --ignored`
    #[test]
    #[ignore]
    fn github_answers() {
        let url = "https://api.github.com/repos/oreyard/oreyard-desktop/releases";
        // Nothing is newer than this, but the list has to arrive and make sense.
        let newer = Catalog::new().newer_version(url, "9999.0.0").unwrap();
        assert_eq!(newer, None);
    }
}
