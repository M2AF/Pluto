//! The new tab page: each one shows one of the bundled backgrounds, picked at
//! random. To add another, put it in `ui/backgrounds` and list it here.

use std::hash::{BuildHasher, RandomState};

const PAGE: &str = include_str!("../ui/start.html");
/// How far across to look when the window is too narrow for all of it, and the
/// picture. Pluto and any title should be the last things cropped.
const BACKGROUNDS: [(&str, &[u8]); 5] = [
    ("30%", include_bytes!("../ui/backgrounds/heart.webp")),
    ("30%", include_bytes!("../ui/backgrounds/system.webp")),
    ("30%", include_bytes!("../ui/backgrounds/horizon.webp")),
    ("0%", include_bytes!("../ui/backgrounds/orbits.webp")),
    ("0%", include_bytes!("../ui/backgrounds/family.webp")),
];

pub fn page() -> String {
    let (across, image) = BACKGROUNDS[pick()];
    let data = format!("data:image/webp;base64,{}", base64(image));
    PAGE.replace("ACROSS", across).replace("BACKGROUND", &data)
}

/// Every `RandomState` has its own random keys, so each is equally likely.
fn pick() -> usize {
    (RandomState::new().hash_one(()) % BACKGROUNDS.len() as u64) as usize
}

pub fn base64(bytes: &[u8]) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for c in bytes.chunks(3) {
        let n = (c[0] as u32) << 16
            | (*c.get(1).unwrap_or(&0) as u32) << 8
            | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            if i <= c.len() {
                out.push(ABC[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// `None` for anything but standard base64.
pub fn unbase64(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    let (mut bits, mut n) = (0u32, 0);
    for b in text.trim_end_matches('=').bytes() {
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        bits = bits << 6 | u32::from(v);
        n += 6;
        if n >= 8 {
            n -= 8;
            out.push((bits >> n) as u8);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_rfc4648() {
        for (i, o) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(base64(i.as_bytes()), o);
            assert_eq!(unbase64(o).unwrap(), i.as_bytes());
        }
    }

    #[test]
    fn every_background_gets_its_turn() {
        assert!(BACKGROUNDS.iter().all(|(_, b)| &b[8..12] == b"WEBP"));
        assert!(page().contains("url(data:image/webp;base64,UklGR"));
        let mut seen = [0; BACKGROUNDS.len()];
        (0..1000 * seen.len()).for_each(|_| seen[pick()] += 1);
        assert!(seen.iter().all(|n| (800..1200).contains(n)), "{seen:?}");
    }
}
