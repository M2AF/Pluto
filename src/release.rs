//! What GitHub says about the newest Pluto, for the update button of both
//! builds: whether it is newer, and which of its files to trust.

use serde::Deserialize;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
const LATEST: &str = "https://api.github.com/repos/M2AF/Pluto/releases/latest";
const DOWNLOADS: &str = "https://github.com/M2AF/Pluto/releases/download/";
pub const BY_HAND: &str = "github.com/M2AF/Pluto/releases";
pub const MAX_REPLY: usize = 4 * 1024 * 1024;
pub const MAX_PROGRAM: usize = 256 * 1024 * 1024;

pub type Outcome<T> = Result<T, String>;

#[derive(Clone, Debug, PartialEq)]
pub struct Release {
    pub version: String,
    pub url: String,
    pub sha256: String,
    pub size: usize,
}

/// Where to ask, and what download addresses must start with. The tests point a
/// debug build at their own server; a release build only ever asks GitHub.
pub fn source() -> (String, String) {
    #[cfg(debug_assertions)]
    if let Ok(server) = std::env::var("PLUTO_UPDATE_SERVER") {
        return (format!("{server}/latest"), format!("{server}/"));
    }
    (LATEST.into(), DOWNLOADS.into())
}

fn numbers(version: &str) -> Option<[u32; 3]> {
    let mut parts = version.split('.').map(|p| p.parse().ok());
    let found = [parts.next()??, parts.next()??, parts.next()??];
    parts.next().is_none().then_some(found)
}

/// The release in GitHub's reply, if it is newer than `current` and has a file
/// that `file` takes for this system's, given the file's name and the version.
/// An error if it has none that can be checked.
pub fn newer(
    reply: &[u8],
    current: &str,
    downloads: &str,
    file: impl Fn(&str, &str) -> bool,
) -> Outcome<Option<Release>> {
    #[derive(Deserialize)]
    struct Asset {
        name: String,
        browser_download_url: String,
        digest: Option<String>,
        size: usize,
    }
    #[derive(Deserialize)]
    struct Reply {
        tag_name: String,
        assets: Vec<Asset>,
    }
    let reply: Reply = serde_json::from_slice(reply)
        .map_err(|_| "GitHub's answer about updates made no sense.".to_owned())?;
    let version = reply.tag_name.trim_start_matches('v');
    if numbers(version).is_none() || numbers(version) <= numbers(current) {
        return Ok(None);
    }
    let usable = reply.assets.into_iter().find_map(|a| {
        let sha256 = a.digest?.strip_prefix("sha256:")?.to_ascii_lowercase();
        (file(&a.name, version) && a.browser_download_url.starts_with(downloads)).then_some(
            Release {
                version: version.to_owned(),
                url: a.browser_download_url,
                sha256,
                size: a.size,
            },
        )
    });
    usable.map(Some).ok_or_else(|| {
        format!("Pluto {version} is out, but has to be downloaded by hand: {BY_HAND}")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = "Pluto.exe";
    fn ours(name: &str, _version: &str) -> bool {
        name == FILE
    }

    fn reply(tag: &str, name: &str, url: &str, digest: &str) -> Vec<u8> {
        format!(
            r#"{{"tag_name":"{tag}","assets":[{{"name":"LICENSE","browser_download_url":"{DOWNLOADS}x/LICENSE","digest":null,"size":1}},{{"name":"{name}","browser_download_url":"{url}","digest":{digest},"size":9}}]}}"#
        )
        .into_bytes()
    }

    #[test]
    fn only_newer_releases_from_the_project_are_offered() {
        let url = format!("{DOWNLOADS}v0.10.0/Pluto.exe");
        let digest = r#""sha256:AB""#;
        let ask = |tag: &str, current: &str| {
            newer(&reply(tag, FILE, &url, digest), current, DOWNLOADS, ours)
                .unwrap()
                .map(|r| r.version)
        };
        assert_eq!(ask("v0.10.0", "0.9.9").as_deref(), Some("0.10.0"));
        for (tag, current) in [
            ("v0.10.0", "0.10.0"),
            ("v0.9.9", "0.10.0"),
            ("v0.11.0-beta", "0.10.0"),
            ("nightly", "0.10.0"),
            ("v1.2.3.4", "0.10.0"),
        ] {
            assert_eq!(ask(tag, current), None, "{tag}");
        }
        for (name, url, digest) in [
            (
                FILE,
                "https://github.com/Evil/Pluto/releases/download/v9/Pluto.exe",
                digest,
            ),
            (FILE, url.as_str(), "null"),
            (FILE, url.as_str(), r#""md5:ab""#),
            ("Other.exe", url.as_str(), digest),
        ] {
            assert!(newer(
                &reply("v9.0.0", name, url, digest),
                "0.1.0",
                DOWNLOADS,
                ours
            )
            .is_err());
        }
        assert!(newer(b"<html>", "0.1.0", DOWNLOADS, ours).is_err());
    }
}
