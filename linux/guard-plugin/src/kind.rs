//! What sort of request WebKit is about to send, in the filter engine's terms.

/// Request types to test. WebKit labels requests with `Sec-Fetch-Dest`, but
/// leaves it off for plain http sites; `Accept` tells most of those apart.
pub fn of(dest: &str, mode: &str, accept: &str, is_page_itself: bool) -> &'static [&'static str] {
    match dest {
        "document" => &["document"],
        "iframe" | "frame" | "embed" | "object" => &["subdocument"],
        "script" | "worker" | "sharedworker" | "serviceworker" => &["script"],
        "style" => &["stylesheet"],
        "image" => &["image"],
        "font" => &["font"],
        "audio" | "video" | "track" => &["media"],
        "report" => &["csp_report"],
        // Beacons and no-cors fetches look the same from here.
        "empty" if mode == "no-cors" => &["xmlhttprequest", "ping"],
        "empty" => &["xmlhttprequest"],
        "" if accept.starts_with("text/html") => {
            if is_page_itself {
                &["document"]
            } else {
                &["subdocument"]
            }
        }
        "" if accept.starts_with("text/css") => &["stylesheet"],
        "" if accept.starts_with("image/") => &["image"],
        // `*/*` covers scripts, fetches, fonts and media.
        "" => &["script", "xmlhttprequest"],
        _ => &["other"],
    }
}

#[cfg(test)]
mod tests {
    use super::of;

    #[test]
    fn labels_win_over_guesses() {
        assert_eq!(of("iframe", "navigate", "text/html", true), ["subdocument"]);
        assert_eq!(of("empty", "cors", "*/*", false), ["xmlhttprequest"]);
        assert_eq!(of("manifest", "cors", "*/*", false), ["other"]);
    }

    #[test]
    fn plain_http_pages_are_never_mistaken_for_frames() {
        assert_eq!(of("", "", "text/html,*/*;q=0.8", true), ["document"]);
        assert_eq!(of("", "", "text/html,*/*;q=0.8", false), ["subdocument"]);
        assert_eq!(of("", "", "text/css,*/*;q=0.1", false), ["stylesheet"]);
    }
}
