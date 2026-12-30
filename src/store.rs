//! Small JSON files in the profile folder. A missing or corrupt file means
//! defaults; writes go through a temp file so a crash cannot truncate one.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{de::DeserializeOwned, Deserialize, Serialize};

use crate::address::DEFAULT_SEARCH;

const MAX_RECENTS: usize = 300;

#[derive(Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Settings {
    pub magic_guard_enabled: bool,
    pub site_exceptions: BTreeSet<String>,
    /// Search address; `%s` is replaced by the query.
    pub search_url: String,
    /// Keep the islands on screen, above the page (Linux build only so far).
    pub always_show_bar: bool,
    /// Minutes before a tab out of sight goes to sleep; 0 for never (Windows
    /// build only).
    pub sleep_after_minutes: f64,
    /// Minutes before its page is closed, to load again when shown; 0 for never.
    pub discard_after_minutes: f64,
    /// Ask GitHub for a newer Pluto now and then.
    pub check_for_updates: bool,
    /// Let AI agents use the browser through `pluto --mcp`.
    pub allow_agents: bool,
    /// Let the program an agent runs in put Pluto's questions to its user and pass
    /// on the answer. For a Pluto whose screen the agent itself controls; anywhere
    /// else it would only be a way around the question, so there is no switch.
    pub agents_ask_in_app: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            magic_guard_enabled: true,
            site_exceptions: BTreeSet::new(),
            search_url: DEFAULT_SEARCH.into(),
            always_show_bar: false,
            sleep_after_minutes: 5.0,
            discard_after_minutes: 60.0,
            check_for_updates: true,
            allow_agents: false,
            agents_ask_in_app: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Recent {
    pub url: String,
    pub title: String,
}

pub struct Store {
    dir: PathBuf,
}

impl Store {
    pub fn new(dir: PathBuf) -> std::io::Result<Self> {
        fs::create_dir_all(&dir)?;
        Ok(Self { dir })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn webview_dir(&self) -> PathBuf {
        self.dir.join("WebView2")
    }

    pub fn settings(&self) -> Settings {
        let mut s: Settings = read(&self.dir.join("settings.json"));
        if !s.search_url.starts_with("https://") || !s.search_url.contains("%s") {
            s.search_url = DEFAULT_SEARCH.into();
        }
        s
    }

    pub fn save_settings(&self, s: &Settings) {
        write(&self.dir.join("settings.json"), s);
    }

    pub fn recents(&self) -> Vec<Recent> {
        read(&self.dir.join("recents.json"))
    }

    pub fn save_recents(&self, r: &[Recent]) {
        write(&self.dir.join("recents.json"), r);
    }
}

/// Move `url` to the front. A blank title never replaces a known one.
pub fn remember(recents: &mut Vec<Recent>, url: &str, title: &str) {
    let old = recents
        .iter()
        .position(|r| r.url == url)
        .map(|i| recents.remove(i));
    let title = match old {
        Some(o) if title.is_empty() => o.title,
        _ => title.to_owned(),
    };
    recents.insert(
        0,
        Recent {
            url: url.to_owned(),
            title,
        },
    );
    recents.truncate(MAX_RECENTS);
}

fn read<T: DeserializeOwned + Default>(path: &Path) -> T {
    fs::read(path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn write<T: Serialize + ?Sized>(path: &Path, value: &T) {
    let tmp = path.with_extension("tmp");
    let result = serde_json::to_vec_pretty(value)
        .map_err(std::io::Error::from)
        .and_then(|b| fs::write(&tmp, b))
        .and_then(|()| fs::rename(&tmp, path));
    if let Err(e) = result {
        eprintln!("[store] could not save {}: {e}", path.display());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recents_dedupe_keep_titles_and_cap() {
        let mut r = vec![];
        remember(&mut r, "https://a/", "A");
        remember(&mut r, "https://b/", "B");
        remember(&mut r, "https://a/", "");
        assert_eq!(
            r[0],
            Recent {
                url: "https://a/".into(),
                title: "A".into()
            }
        );
        assert_eq!(r.len(), 2);
        for i in 0..400 {
            remember(&mut r, &format!("https://x/{i}"), "");
        }
        assert_eq!(r.len(), MAX_RECENTS);
    }

    #[test]
    fn corrupt_settings_fall_back_to_protected() {
        let dir = std::env::temp_dir().join(format!("pluto-test-{}", std::process::id()));
        let store = Store::new(dir.clone()).unwrap();
        fs::write(dir.join("settings.json"), b"{nope").unwrap();
        assert!(store.settings().magic_guard_enabled);
        let mut s = store.settings();
        s.magic_guard_enabled = false;
        s.search_url = "javascript:%s".into();
        store.save_settings(&s);
        assert!(!store.settings().magic_guard_enabled);
        assert_eq!(store.settings().search_url, DEFAULT_SEARCH);
        fs::remove_dir_all(dir).unwrap();
    }
}
