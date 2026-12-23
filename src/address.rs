//! What the address island does with typed text. Port of the wallet's
//! `src/shared/address-input.ts`, so both browsers agree on "site or search?".

use url::Url;

pub const DEFAULT_SEARCH: &str = "https://www.chainlensnft.info/search?q=%s";

pub fn search_url(template: &str, query: &str) -> String {
    let query = query.split_whitespace().collect::<Vec<_>>().join(" ");
    let encoded: String = url::form_urlencoded::byte_serialize(query.as_bytes())
        .collect::<String>()
        .replace('+', "%20");
    template.replace("%s", &encoded)
}

/// A host someone plausibly meant to visit: localhost, dotted IPv4, bracketed
/// IPv6, or dotted labels ending in an alphabetic or punycode TLD. Bare words
/// ("uniswap") and numbers ("3.5") are searches.
fn is_host_like(authority: &str) -> bool {
    let (host, port) = if authority.starts_with('[') {
        match authority.find(']') {
            Some(end) => {
                let rest = &authority[end + 1..];
                (
                    &authority[..=end],
                    rest.strip_prefix(':').or((!rest.is_empty()).then_some("x")),
                )
            }
            None => return false,
        }
    } else {
        match authority.split_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (authority, None),
        }
    };
    if let Some(port) = port {
        if port.is_empty() || port.len() > 5 || !port.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
    }
    if host.starts_with('[') {
        return host.len() > 2
            && host[1..host.len() - 1]
                .bytes()
                .all(|b| b.is_ascii_hexdigit() || b == b':' || b == b'.');
    }
    let host = host.to_ascii_lowercase();
    if host == "localhost" {
        return true;
    }
    let labels: Vec<&str> = host.split('.').collect();
    if labels.len() == 4
        && labels
            .iter()
            .all(|l| (1..=3).contains(&l.len()) && l.bytes().all(|b| b.is_ascii_digit()))
    {
        return true;
    }
    let label_ok = |l: &&str| {
        !l.is_empty()
            && !l.starts_with('-')
            && !l.ends_with('-')
            && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    };
    let tld = labels[labels.len() - 1];
    let tld_ok = ((2..=63).contains(&tld.len()) && tld.bytes().all(|b| b.is_ascii_alphabetic()))
        || (tld.len() > 4 && tld.starts_with("xn--"));
    labels.len() >= 2 && labels.iter().all(label_ok) && tld_ok
}

/// The URL to load for typed input, or `None` when it is blank. Only ever
/// yields http(s): `javascript:`, `file:` and friends become searches.
pub fn resolve(input: &str, search_template: &str) -> Option<String> {
    let raw = input.trim();
    if raw.is_empty() {
        return None;
    }
    let lower = raw.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return Some(match Url::parse(raw) {
            Ok(u) => u.to_string(),
            Err(_) => search_url(search_template, raw),
        });
    }
    if !raw.contains(char::is_whitespace) {
        let host = raw.split(['/', '?', '#']).next().unwrap_or_default();
        if is_host_like(host) {
            // Local dev servers rarely speak TLS.
            let local = host.eq_ignore_ascii_case("localhost")
                || host.to_ascii_lowercase().starts_with("localhost:")
                || host.starts_with("127.")
                || host.starts_with("[::1]");
            let scheme = if local { "http" } else { "https" };
            if let Ok(u) = Url::parse(&format!("{scheme}://{raw}")) {
                return Some(u.to_string());
            }
        }
    }
    Some(search_url(search_template, raw))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(s: &str) -> String {
        resolve(s, DEFAULT_SEARCH).unwrap()
    }

    #[test]
    fn addresses_navigate() {
        assert_eq!(r("example.com"), "https://example.com/");
        assert_eq!(r("  https://a.b/c?d#e "), "https://a.b/c?d#e");
        assert_eq!(r("example.com:8443/x"), "https://example.com:8443/x");
        assert_eq!(r("localhost:3000"), "http://localhost:3000/");
        assert_eq!(r("127.0.0.1:80/a"), "http://127.0.0.1/a");
        assert_eq!(r("[::1]:9000"), "http://[::1]:9000/");
        assert_eq!(r("foo.xn--p1ai"), "https://foo.xn--p1ai/");
    }

    #[test]
    fn everything_else_searches() {
        for q in [
            "uniswap",
            "3.5",
            "what is a.b c",
            "javascript:alert(1)",
            "file:///c:/x",
            "a..com",
            "example.com:abc",
            "[zz",
        ] {
            assert!(
                r(q).starts_with("https://www.chainlensnft.info/search?q="),
                "{q} -> {}",
                r(q)
            );
        }
        assert!(r("a  b&c").ends_with("q=a%20b%26c"));
        assert_eq!(resolve("   ", DEFAULT_SEARCH), None);
    }
}
