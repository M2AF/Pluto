//! Magic Guard: the same policy as the wallet's `src/main/magic-guard.ts`, on
//! the same engine version and the same bundled EasyList/EasyPrivacy snapshot.
//!
//! - network rules only; top-level documents are never blocked
//! - one global switch plus exact-hostname site exceptions
//! - fails OPEN: a missing engine, bad URL or engine panic allows the request
//! - block counters per page and per tab (held on the tab)

use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Arc, OnceLock};

use adblock::lists::{FilterSet, ParseOptions, RuleTypes};
use adblock::request::Request;
use adblock::Engine;
use serde::Serialize;
use url::Url;

// Snapshots copied from the wallet's resources/magic-guard; see assets/NOTICES.md.
pub const LISTS: [&str; 3] = [
    include_str!("../assets/magic-guard/easylist.txt"),
    include_str!("../assets/magic-guard/easyprivacy.txt"),
    include_str!("../assets/magic-guard/magicmoney-unbreak.txt"),
];

/// 128-bit FNV-1a hashes of known crypto phishing hosts (from the wallet's
/// browser-manager.ts). Stored hashed so scam domain strings aren't baked into
/// the binary's static data section.
const PHISHING_HASHES: [u128; 9] = [
    0x07b3_585b_1cea_897b_7760_9629_7018_21f1,
    0x5b0a_18c4_987a_4488_2df2_3edd_a7b2_8419,
    0x4aef_3339_e33d_e9d1_cf27_f773_6e7f_083f,
    0x220b_3b43_109e_cb31_9c10_8198_0b2c_117b,
    0x07b1_9a45_57d7_fefa_1605_2df0_f98a_7611,
    0x3aac_c112_1d95_0fba_b56f_f30d_b804_9951,
    0xe4b5_157f_e321_53ab_ab8b_2624_6403_6327,
    0x04b1_c4d8_224b_d7f6_948a_4384_6111_3411,
    0x38fa_889d_22cc_a21c_85e5_dfd3_b3f4_248d,
];

fn fnv1a_128(host: &str) -> u128 {
    host.bytes().fold(0x6c62_272e_07bb_0142_62b8_2175_6295_c58du128, |h, b| {
        (h ^ u128::from(b.to_ascii_lowercase()))
            .wrapping_mul(0x0000_0000_0100_0000_0000_0000_0000_013b)
    })
}

pub fn is_phishing(url: &str) -> bool {
    let Ok(url) = Url::parse(url) else {
        return false;
    };
    let Some(host) = url.host_str() else {
        return false;
    };
    let mut suffix = host.trim_end_matches('.');
    loop {
        if PHISHING_HASHES.contains(&fnv1a_128(suffix)) {
            return true;
        }
        let Some((_, rest)) = suffix.split_once('.') else {
            return false;
        };
        suffix = rest;
    }
}

pub fn build_engine<'a>(lists: impl IntoIterator<Item = &'a str>) -> Engine {
    let mut set = FilterSet::new(false);
    for text in lists.into_iter().filter(|t| !t.trim().is_empty()) {
        set.add_filter_list(
            text.to_owned(),
            ParseOptions {
                rule_types: RuleTypes::NetworkOnly,
                ..ParseOptions::default()
            },
        );
    }
    Engine::new_with_filter_set(set)
}

/// Exact, comparable hostname, or `None` when the URL has no plausible site host.
pub fn site_host(url: &str) -> Option<String> {
    let url = Url::parse(url).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let host = url.host_str()?.trim_end_matches('.').to_ascii_lowercase();
    let labels: Vec<&str> = host.split('.').collect();
    let ok = labels.len() >= 2
        && labels
            .iter()
            .all(|l| !l.is_empty() && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'));
    ok.then_some(host)
}

fn is_http(url: &str) -> bool {
    Url::parse(url).is_ok_and(|u| matches!(u.scheme(), "http" | "https"))
}

/// Which document asked: the referrer, else the tab, else the request itself.
/// (WebView2 does not report the requesting frame, the wallet's first choice.)
pub fn source_url<'a>(referrer: &'a str, tab_url: &'a str, url: &'a str) -> &'a str {
    [referrer, tab_url]
        .into_iter()
        .find(|u| is_http(u))
        .unwrap_or(url)
}

pub fn should_block(engine: Option<&Engine>, url: &str, source: &str, kind: &str) -> bool {
    let Some(engine) = engine else { return false };
    if kind == "document" {
        return false;
    }
    let filterable =
        Url::parse(url).is_ok_and(|u| matches!(u.scheme(), "http" | "https" | "ws" | "wss"));
    if !filterable {
        return false;
    }
    catch_unwind(AssertUnwindSafe(|| {
        Request::new(url, source, kind, "")
            .map(|r| engine.check_network_request(&r).should_block())
            .unwrap_or(false)
    }))
    .unwrap_or(false)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GuardState {
    pub enabled: bool,
    pub site_enabled: bool,
    pub status: &'static str,
    pub hostname: Option<String>,
    pub page: u32,
    pub tab: u32,
}

pub struct Guard {
    /// `None` inside the lock means the build failed (degraded).
    engine: Arc<OnceLock<Option<Engine>>>,
    pub enabled: Cell<bool>,
    pub exceptions: RefCell<BTreeSet<String>>,
}

impl Guard {
    pub fn new(enabled: bool, exceptions: BTreeSet<String>) -> Self {
        Self {
            engine: Arc::default(),
            enabled: Cell::new(enabled),
            exceptions: RefCell::new(exceptions),
        }
    }

    /// Parse the lists off the UI thread; `done` runs on that thread afterwards.
    pub fn load(&self, done: impl FnOnce() + Send + 'static) {
        let slot = self.engine.clone();
        let spawned = std::thread::Builder::new()
            .name("magic-guard".into())
            .spawn(move || {
                let built = catch_unwind(|| build_engine(LISTS)).ok();
                let _ = slot.set(built);
                done();
            });
        if spawned.is_err() {
            let _ = self.engine.set(None);
        }
    }

    /// Decide one request. `kind` is an adblock request type ("script", …).
    pub fn blocks(&self, url: &str, referrer: &str, tab_url: &str, kind: &str) -> bool {
        if !self.enabled.get() {
            return false;
        }
        let top = site_host(tab_url).or_else(|| site_host(referrer));
        if self.excepted(top.as_deref()) {
            return false;
        }
        let engine = self.engine.get().and_then(Option::as_ref);
        should_block(engine, url, source_url(referrer, tab_url, url), kind)
    }

    fn excepted(&self, host: Option<&str>) -> bool {
        host.is_some_and(|h| self.exceptions.borrow().contains(h))
    }

    pub fn set_site(&self, tab_url: &str, protect: bool) {
        if let Some(host) = site_host(tab_url) {
            let mut set = self.exceptions.borrow_mut();
            if protect {
                set.remove(&host);
            } else {
                set.insert(host);
            }
        }
    }

    pub fn state(&self, tab_url: &str, page: u32, tab: u32) -> GuardState {
        let hostname = site_host(tab_url);
        GuardState {
            enabled: self.enabled.get(),
            site_enabled: !self.excepted(hostname.as_deref()),
            status: match self.engine.get() {
                _ if !self.enabled.get() => "disabled",
                None => "loading",
                Some(None) => "degraded",
                Some(Some(_)) => "ready",
            },
            hostname,
            page,
            tab,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = "https://news.example.com/story";

    fn ready(enabled: bool) -> Guard {
        let g = Guard::new(enabled, BTreeSet::new());
        let _ = g.engine.set(Some(build_engine(["[Adblock Plus 2.0]\n/fixture-ad.js^\n||tracker.test^$third-party\n||frames.test^$subdocument\n"])));
        g
    }

    #[test]
    fn blocks_ads_and_allows_the_rest() {
        let g = ready(true);
        assert!(g.blocks("https://cdn.example.com/fixture-ad.js", "", PAGE, "script"));
        assert!(!g.blocks("https://cdn.example.com/ok.js", "", PAGE, "script"));
        assert!(g.blocks("https://frames.test/a", "", PAGE, "subdocument"));
        assert!(!g.blocks("https://frames.test/a", "", PAGE, "image"));
    }

    #[test]
    fn third_party_uses_the_source() {
        let g = ready(true);
        assert!(g.blocks("https://tracker.test/p", "", PAGE, "xmlhttprequest"));
        assert!(!g.blocks(
            "https://tracker.test/p",
            "https://tracker.test/",
            "https://tracker.test/",
            "image"
        ));
    }

    #[test]
    fn never_blocks_top_level_or_odd_schemes() {
        let g = ready(true);
        assert!(!g.blocks("https://tracker.test/", "", PAGE, "document"));
        assert!(!g.blocks("data:text/plain,/fixture-ad.js", "", PAGE, "script"));
        assert!(!g.blocks("not a url", "", PAGE, "script"));
    }

    #[test]
    fn global_switch_and_exact_host_exception() {
        assert!(!ready(false).blocks("https://tracker.test/p", "", PAGE, "script"));
        let g = ready(true);
        g.set_site(PAGE, false);
        assert!(!g.blocks("https://tracker.test/p", "", PAGE, "script"));
        // Exact hostname only: the parent and siblings stay protected.
        assert!(g.blocks(
            "https://tracker.test/p",
            "",
            "https://example.com/",
            "script"
        ));
        assert!(!g.state(PAGE, 0, 0).site_enabled);
        g.set_site(PAGE, true);
        assert!(g.blocks("https://tracker.test/p", "", PAGE, "script"));
    }

    #[test]
    fn fails_open_while_loading_or_degraded() {
        let g = Guard::new(true, BTreeSet::new());
        assert_eq!(g.state(PAGE, 0, 0).status, "loading");
        assert!(!g.blocks("https://tracker.test/p", "", PAGE, "script"));
        let _ = g.engine.set(None);
        assert_eq!(g.state(PAGE, 0, 0).status, "degraded");
        assert!(!g.blocks("https://tracker.test/p", "", PAGE, "script"));
    }

    #[test]
    fn hostnames_are_canonical() {
        assert_eq!(
            site_host("https://A.Example.com./x").as_deref(),
            Some("a.example.com")
        );
        assert_eq!(site_host("http://localhost:3000/"), None);
        assert_eq!(site_host("file:///c:/x"), None);
    }

    #[test]
    fn phishing_matches_host_and_subdomains_only() {
        for host in [
            "metarnask.io",
            "myehereum.com",
            "pancakeswep.finance",
            "unisvvap.org",
            "opensea-nft.io",
            "etherscan-login.com",
            "metamask-login.com",
            "wallet-connect.live",
            "claimreward.net",
        ] {
            assert!(is_phishing(&format!("https://{host}/")), "{host}");
            assert!(is_phishing(&format!("https://app.{host}/x")), "sub.{host}");
        }
        assert!(!is_phishing("https://notmetarnask.io/"));
        assert!(!is_phishing("https://metamask.io/?u=metarnask.io"));
    }

    #[test]
    fn bundled_lists_load_and_block_real_ad_hosts() {
        let e = build_engine(LISTS);
        assert!(should_block(
            Some(&e),
            "https://securepubads.g.doubleclick.net/tag/js/gpt.js",
            PAGE,
            "script"
        ));
        assert!(should_block(
            Some(&e),
            "https://www.google-analytics.com/analytics.js",
            PAGE,
            "script"
        ));
        assert!(!should_block(
            Some(&e),
            "https://upload.wikimedia.org/logo.png",
            "https://en.wikipedia.org/",
            "image"
        ));
        // Google's cookie choice does not go through without this, and only there.
        let log = "https://play.google.com/log?format=json&hasfast=true&authuser=0";
        let consent = "https://consent.google.com/c/o?continue=x";
        assert!(!should_block(Some(&e), log, consent, "xmlhttprequest"));
        assert!(should_block(Some(&e), log, PAGE, "xmlhttprequest"));
    }
}
