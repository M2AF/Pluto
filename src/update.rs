//! Updates from the project's GitHub releases: finding one, checking the
//! download, and putting it in this program's place. The button for it is
//! `app/update.rs`.
//!
//! Windows lets a running program be renamed but not overwritten, so the old
//! one steps aside as `*.old` and is deleted by a later run.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use crate::net::{self, sha256, Failure};
use crate::release::{newer, source, Outcome, BY_HAND, MAX_PROGRAM, MAX_REPLY};
pub use crate::release::{Release, VERSION};

/// The release file that is the program itself.
const FILE: &str = "Pluto.exe";

/// Ask GitHub for a newer release. Blocks.
pub fn check() -> Outcome<Option<Release>> {
    newer_than(VERSION)
}

fn newer_than(current: &str) -> Outcome<Option<Release>> {
    let (latest, downloads) = source();
    match net::get(&latest, MAX_REPLY, |_| ()) {
        Ok(reply) => newer(&reply, current, &downloads, |name, _| name == FILE),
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
