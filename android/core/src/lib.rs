//! Pluto for Android: what the app asks of the code shared with the other builds.
//! `Core.java` declares the same functions; `bridge.rs` connects the two.

#[allow(dead_code)]
#[path = "../../../src/address.rs"]
mod address;
mod bridge;
#[allow(dead_code)]
#[path = "../../../src/guard.rs"]
mod guard;
#[path = "../../../linux/guard-plugin/src/kind.rs"]
mod kind;
#[allow(dead_code)]
#[path = "../../../src/start.rs"]
mod start;
#[allow(dead_code)]
#[path = "../../../src/store.rs"]
mod store;

use std::panic::catch_unwind;
use std::path::PathBuf;
use std::sync::{OnceLock, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};

use adblock::Engine;

use store::{remember, Recent, Settings, Store};

static ENGINE_DATA: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/engine.dat"));

/// `None` inside means it could not be loaded: nothing is blocked. Whoever needs it
/// first loads it and the rest wait, so no request slips past while Pluto starts.
static ENGINE: OnceLock<Option<Engine>> = OnceLock::new();

fn engine() -> Option<&'static Engine> {
    ENGINE
        .get_or_init(|| {
            catch_unwind(|| {
                let mut engine = Engine::default();
                engine.deserialize(ENGINE_DATA).ok().map(|()| engine)
            })
            .ok()
            .flatten()
        })
        .as_ref()
}

/// One request a page wants to make, as WebView describes it.
#[derive(Default)]
struct Asked<'a> {
    url: &'a str,
    /// The page in the tab; empty for service workers.
    page: &'a str,
    dest: &'a str,
    mode: &'a str,
    accept: &'a str,
    referrer: &'a str,
}

struct Core {
    store: Store,
    settings: RwLock<Settings>,
    recents: RwLock<Vec<Recent>>,
}

/// The data stays consistent even if a thread panicked while holding the lock.
fn read<T>(lock: &RwLock<T>) -> RwLockReadGuard<'_, T> {
    lock.read().unwrap_or_else(PoisonError::into_inner)
}

fn write<T>(lock: &RwLock<T>) -> RwLockWriteGuard<'_, T> {
    lock.write().unwrap_or_else(PoisonError::into_inner)
}

impl Core {
    fn new(dir: PathBuf) -> std::io::Result<Self> {
        let store = Store::new(dir)?;
        Ok(Self {
            settings: RwLock::new(store.settings()),
            recents: RwLock::new(store.recents()),
            store,
        })
    }

    fn change(&self, edit: impl FnOnce(&mut Settings)) {
        let mut settings = write(&self.settings);
        edit(&mut settings);
        self.store.save_settings(&settings);
    }

    fn resolve(&self, typed: &str) -> Option<String> {
        address::resolve(typed, &read(&self.settings).search_url)
    }

    /// Never asked about top-level documents; those are never blocked.
    fn blocks(&self, asked: &Asked) -> bool {
        {
            let settings = read(&self.settings);
            if !settings.magic_guard_enabled {
                return false;
            }
            let top = guard::site_host(asked.page).or_else(|| guard::site_host(asked.referrer));
            if top.is_some_and(|host| settings.site_exceptions.contains(&host)) {
                return false;
            }
        }
        let source = guard::source_url(asked.referrer, asked.page, asked.url);
        kind::of(asked.dest, asked.mode, asked.accept, false)
            .iter()
            .any(|kind| guard::should_block(engine(), asked.url, source, kind))
    }

    fn site_protected(&self, page: &str) -> bool {
        !guard::site_host(page).is_some_and(|h| read(&self.settings).site_exceptions.contains(&h))
    }

    fn protect_site(&self, page: &str, on: bool) {
        let Some(host) = guard::site_host(page) else {
            return;
        };
        self.change(|s| {
            if on {
                s.site_exceptions.remove(&host);
            } else {
                s.site_exceptions.insert(host);
            }
        });
    }

    fn remember(&self, url: &str, title: &str) {
        if url.starts_with("http") {
            let mut recents = write(&self.recents);
            remember(&mut recents, url, title);
            self.store.save_recents(&recents);
        }
    }

    fn forget_recents(&self) {
        let mut recents = write(&self.recents);
        recents.clear();
        self.store.save_recents(&recents);
    }

    /// Recent sites whose address or title contains every typed word, as JSON.
    fn suggestions(&self, typed: &str) -> String {
        const MOST: usize = 6;
        let words: Vec<String> = typed.split_whitespace().map(str::to_lowercase).collect();
        let recents = read(&self.recents);
        let found: Vec<&Recent> = recents
            .iter()
            .filter(|r| {
                let text = format!("{} {}", r.url, r.title).to_lowercase();
                words.iter().all(|w| text.contains(w))
            })
            .take(MOST)
            .collect();
        serde_json::to_string(&found).unwrap_or_else(|_| "[]".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = "https://news.example.com/story";
    const AD: &str = "https://securepubads.g.doubleclick.net/tag/js/gpt.js";

    /// A core in a folder of its own, removed again at the end.
    struct Fixture(Core);
    impl Fixture {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("pluto-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            Self(Core::new(dir).unwrap())
        }
        fn again(&self) -> Core {
            Core::new(self.0.store.dir().to_owned()).unwrap()
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(self.0.store.dir());
        }
    }

    fn ad() -> Asked<'static> {
        // What WebView passes on for a script: no Sec-Fetch headers.
        Asked { url: AD, page: PAGE, accept: "*/*", ..Asked::default() }
    }

    #[test]
    fn the_compiled_lists_load_and_block() {
        assert!(engine().is_some());
        let f = Fixture::new("blocks");
        assert!(f.0.blocks(&ad()));
        assert!(!f.0.blocks(&Asked {
            url: "https://upload.wikimedia.org/logo.png",
            page: "https://en.wikipedia.org/",
            accept: "image/avif,image/webp,*/*;q=0.8",
            ..Asked::default()
        }));
    }

    #[test]
    fn switches_apply_at_once_and_are_kept() {
        let f = Fixture::new("switches");
        f.0.protect_site(PAGE, false);
        assert!(!f.0.site_protected(PAGE));
        assert!(!f.0.blocks(&ad()));
        assert!(f.0.blocks(&Asked { page: "https://example.com/", ..ad() }));
        assert!(!f.again().site_protected(PAGE));
        f.0.protect_site(PAGE, true);
        assert!(f.0.blocks(&ad()));
        f.0.change(|s| s.magic_guard_enabled = false);
        assert!(!f.0.blocks(&ad()));
        assert!(!f.again().blocks(&ad()));
    }

    #[test]
    fn service_workers_are_judged_by_their_referrer() {
        let f = Fixture::new("workers");
        let asked = || Asked { page: "", referrer: PAGE, ..ad() };
        assert!(f.0.blocks(&asked()));
        f.0.protect_site(PAGE, false);
        assert!(!f.0.blocks(&asked()));
    }

    #[test]
    fn suggestions_match_every_word_newest_first() {
        let f = Fixture::new("recents");
        f.0.remember("https://en.wikipedia.org/wiki/Pluto", "Pluto - Wikipedia");
        f.0.remember("https://example.com/", "Example");
        f.0.remember("about:blank", "");
        let titles = |typed: &str| -> Vec<String> {
            let found: Vec<Recent> = serde_json::from_str(&f.0.suggestions(typed)).unwrap();
            found.into_iter().map(|r| r.title).collect()
        };
        assert_eq!(titles("PLUTO wiki"), ["Pluto - Wikipedia"]);
        assert_eq!(titles("pluto example"), [""; 0]);
        assert_eq!(f.again().suggestions("example"), f.0.suggestions("example"));
        f.0.forget_recents();
        assert_eq!(f.again().suggestions(""), "[]");
    }
}
