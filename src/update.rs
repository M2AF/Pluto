//! Updates from the project's GitHub releases: finding one, checking the
//! download, and putting it in this program's place. The button for it is
//! `app/update.rs`.
//!
//! Windows lets a running program be renamed but not overwritten, so the old
//! one steps aside as `*.old` and is deleted by a later run.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use serde::Deserialize;

use crate::net::{self, sha256, Failure};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
const LATEST: &str = "https://api.github.com/repos/M2AF/Pluto/releases/latest";
const DOWNLOADS: &str = "https://github.com/M2AF/Pluto/releases/download/";
const BY_HAND: &str = "github.com/M2AF/Pluto/releases";
/// The release file that is the program itself.
const FILE: &str = "Pluto.exe";
const MAX_REPLY: usize = 4 * 1024 * 1024;
const MAX_PROGRAM: usize = 256 * 1024 * 1024;

type Outcome<T> = Result<T, String>;

#[derive(Clone, Debug, PartialEq)]
pub struct Release {
    pub version: String,
    url: String,
    sha256: String,
    size: usize,
}

/// Where to ask, and what download addresses must start with. The tests point a
/// debug build at their own server; a release build only ever asks GitHub.
fn source() -> (String, String) {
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

/// The release in GitHub's reply, if it is newer than `current`.
fn newer(reply: &[u8], current: &str, downloads: &str) -> Outcome<Option<Release>> {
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
        (a.name == FILE && a.browser_download_url.starts_with(downloads)).then_some(Release {
            version: version.to_owned(),
            url: a.browser_download_url,
            sha256,
            size: a.size,
        })
    });
    usable.map(Some).ok_or_else(|| {
        format!("Pluto {version} is out, but has to be downloaded by hand: {BY_HAND}")
    })
}

/// Ask GitHub for a newer release. Blocks.
pub fn check() -> Outcome<Option<Release>> {
    newer_than(VERSION)
}

fn newer_than(current: &str) -> Outcome<Option<Release>> {
    let (latest, downloads) = source();
    match net::get(&latest, MAX_REPLY, |_| ()) {
        Ok(reply) => newer(&reply, current, &downloads),
        // Nothing released yet.
        Err(Failure::Status(404)) => Ok(None),
        Err(e) => Err(explain(&e)),
    }
}

fn explain(e: &Failure) -> String {
    match e {
        Failure::Offline(code) => format!("GitHub could not be reached. ({code:#010x})"),
        Failure::Status(status) => format!("GitHub did not answer as expected. (HTTP {status})"),
        Failure::TooLarge => "The update is too large to be right.".into(),
    }
}

/// Download `release`, check it, and put it where `exe` is. Blocks. `progress`
/// hears each new percentage.
pub fn install(release: &Release, exe: &Path, progress: impl Fn(usize)) -> Outcome<()> {
    let mut last = 0;
    let program = net::get(&release.url, MAX_PROGRAM, |got| {
        let percent = (got * 100 / release.size.max(1)).min(100);
        if percent != last {
            last = percent;
            progress(percent);
        }
    })
    .map_err(|e| explain(&e))?;
    let hash = sha256(&program).map_err(|e| e.message())?;
    let hash: String = hash.iter().map(|b| format!("{b:02x}")).collect();
    if hash != release.sha256 {
        return Err("The download was damaged, so nothing was changed. Try again.".into());
    }
    replace(exe, &program).map_err(|e| {
        format!("Pluto could not replace its own file ({e}). Download it by hand: {BY_HAND}")
    })
}

fn beside(exe: &Path, extra: &str) -> PathBuf {
    let mut name = exe.as_os_str().to_owned();
    name.push(extra);
    name.into()
}

fn replace(exe: &Path, program: &[u8]) -> std::io::Result<()> {
    let (new, old) = (beside(exe, ".new"), beside(exe, ".old"));
    let result = write_through(&new, program)
        .and_then(|()| fs::rename(exe, &old))
        .and_then(|()| {
            fs::rename(&new, exe).inspect_err(|_| {
                // Never leave without a program.
                let _ = fs::rename(&old, exe);
            })
        });
    if result.is_err() {
        let _ = fs::remove_file(&new);
    }
    result
}

/// On disk before it takes the program's name, so a power cut cannot leave an
/// empty one there.
fn write_through(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let mut file = fs::File::create(path)?;
    std::io::Write::write_all(&mut file, data)?;
    file.sync_all()
}

/// Delete what the last update left. It fails while the old program still runs;
/// the next start tries again.
pub fn clean_up(exe: &Path) {
    let _ = fs::remove_file(beside(exe, ".old"));
}

static RESTART: OnceLock<PathBuf> = OnceLock::new();

/// Start `exe` once this process has closed its window.
pub fn restart_as(exe: PathBuf) {
    let _ = RESTART.set(exe);
}

pub fn restart_if_asked() {
    if let Some(exe) = RESTART.get() {
        if let Err(e) = std::process::Command::new(exe).spawn() {
            eprintln!("[update] could not start {}: {e}", exe.display());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
            newer(&reply(tag, FILE, &url, digest), current, DOWNLOADS)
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
            assert!(newer(&reply("v9.0.0", name, url, digest), "0.1.0", DOWNLOADS).is_err());
        }
        assert!(newer(b"<html>", "0.1.0", DOWNLOADS).is_err());
    }

    /// Asks the real GitHub: `cargo test -- --ignored published`.
    #[test]
    #[ignore = "needs the internet"]
    fn the_published_release_installs() {
        let dir = std::env::temp_dir().join(format!("pluto-published-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("Pluto.exe");
        fs::write(&exe, "old").unwrap();
        let release = newer_than("0.0.1").unwrap().unwrap();
        install(&release, &exe, |_| ()).unwrap();
        assert_eq!(fs::read(&exe).unwrap().len(), release.size);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn replacing_keeps_the_old_program_until_cleaned_up() {
        let dir = std::env::temp_dir().join(format!("pluto-update-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("My Pluto.exe");
        fs::write(&exe, "one").unwrap();
        for next in ["two", "three"] {
            replace(&exe, next.as_bytes()).unwrap();
            assert_eq!(fs::read_to_string(&exe).unwrap(), next);
        }
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 2);
        clean_up(&exe);
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        // Something in the way: the program stays as it was.
        fs::create_dir(beside(&exe, ".old")).unwrap();
        assert!(replace(&exe, b"four").is_err());
        assert_eq!(fs::read_to_string(&exe).unwrap(), "three");
        assert!(!beside(&exe, ".new").exists());
        fs::remove_dir_all(dir).unwrap();
    }
}
