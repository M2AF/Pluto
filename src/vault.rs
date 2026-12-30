//! Saved logins: one file, encrypted by Windows for this user account (DPAPI),
//! or on Linux an entry in the desktop's keyring (`linux/app/src/keyring.rs`).
//! Plus the export format every browser and password manager can write (CSV).
//!
//! They are decrypted per operation; only sites and usernames stay in memory.
//! Unlike `store.rs`, an unreadable store is an error, never "no logins": saving
//! over it would destroy every password.

use std::collections::BTreeSet;
use std::io;

use serde::{Deserialize, Serialize};
use url::{Host, Url};

#[cfg(not(windows))]
use crate::keyring::Place;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Login {
    pub id: u32,
    /// An origin (`https://example.com`), or free text for non-web entries.
    pub site: String,
    pub username: String,
    pub password: String,
    #[serde(default)]
    pub note: String,
}

/// What the interface may know without asking for the password.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct LoginInfo {
    pub id: u32,
    pub site: String,
    pub username: String,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Logins {
    next_id: u32,
    pub items: Vec<Login>,
    /// Origins that never get a "save this login?" offer.
    pub never: BTreeSet<String>,
}

#[derive(Debug, Default, PartialEq)]
pub struct Imported {
    pub added: usize,
    /// Of `added`: same site and username as another login, different password.
    pub differing: usize,
    pub known: usize,
    pub skipped: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    site: String,
    username: String,
    password: String,
    note: String,
}

impl Logins {
    pub fn get(&self, id: u32) -> Option<&Login> {
        self.items.iter().find(|l| l.id == id)
    }

    pub fn infos(&self) -> Vec<LoginInfo> {
        self.items
            .iter()
            .map(|l| LoginInfo {
                id: l.id,
                site: l.site.clone(),
                username: l.username.clone(),
            })
            .collect()
    }

    fn add(&mut self, row: Row) {
        self.next_id += 1;
        self.items.push(Login {
            id: self.next_id,
            site: row.site,
            username: row.username,
            password: row.password,
            note: row.note,
        });
    }

    /// Add a login, or change the password of the one already there.
    pub fn save(&mut self, site: &str, username: &str, password: &str) {
        let mut found = false;
        for l in &mut self.items {
            if l.site == site && l.username == username {
                l.password = password.to_owned();
                found = true;
            }
        }
        if !found {
            self.add(Row {
                site: site.into(),
                username: username.into(),
                password: password.into(),
                note: String::new(),
            });
        }
    }

    /// Never overwrites: a differing password is kept beside the existing one.
    pub fn import(&mut self, rows: Vec<Row>, skipped: usize) -> Imported {
        let mut result = Imported {
            skipped,
            ..Default::default()
        };
        for row in rows {
            let mut same = self
                .items
                .iter()
                .filter(|l| l.site == row.site && l.username == row.username)
                .peekable();
            let differs = same.peek().is_some();
            if same.any(|l| l.password == row.password) {
                result.known += 1;
                continue;
            }
            result.added += 1;
            result.differing += usize::from(differs);
            self.add(row);
        }
        result
    }
}

pub struct Vault {
    place: Place,
}

impl Vault {
    pub fn new(at: impl Into<Place>) -> Self {
        Self { place: at.into() }
    }

    /// See [`Place::unlock`](crate::keyring::Place::unlock).
    #[cfg(not(windows))]
    pub fn unlock(&self, done: impl FnOnce(bool) + 'static) {
        self.place.unlock(done);
    }

    pub fn read(&self) -> io::Result<Logins> {
        match self.place.load()? {
            Some(bytes) => Ok(serde_json::from_slice(&bytes)?),
            None => Ok(Logins::default()),
        }
    }

    pub fn edit<T>(&self, change: impl FnOnce(&mut Logins) -> T) -> io::Result<T> {
        let mut logins = self.read()?;
        let result = change(&mut logins);
        self.place.store(&serde_json::to_vec(&logins)?)?;
        Ok(result)
    }
}

#[cfg(windows)]
use file::Place;

/// A file only this Windows account can read.
#[cfg(windows)]
mod file {
    use std::fs::{self, File};
    use std::io::{self, Write};
    use std::path::PathBuf;

    use windows::core::w;
    use windows::Win32::Foundation::{LocalFree, HLOCAL};
    use windows::Win32::Security::Cryptography::{
        CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };

    pub struct Place(PathBuf);

    impl From<PathBuf> for Place {
        fn from(path: PathBuf) -> Self {
            Self(path)
        }
    }

    impl Place {
        /// `None` when nothing was ever stored.
        pub fn load(&self) -> io::Result<Option<Vec<u8>>> {
            match fs::read(&self.0) {
                Ok(bytes) => unprotect(&bytes).map(Some),
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
                Err(e) => Err(e),
            }
        }

        pub fn store(&self, plain: &[u8]) -> io::Result<()> {
            let bytes = protect(plain)?;
            let tmp = self.0.with_extension("tmp");
            let mut file = File::create(&tmp)?;
            file.write_all(&bytes)?;
            file.sync_all()?;
            drop(file);
            fs::rename(&tmp, &self.0)
        }
    }

    fn blob(bytes: &[u8]) -> io::Result<CRYPT_INTEGER_BLOB> {
        Ok(CRYPT_INTEGER_BLOB {
            cbData: u32::try_from(bytes.len()).map_err(io::Error::other)?,
            pbData: bytes.as_ptr().cast_mut(),
        })
    }

    /// Copy out and free a buffer DPAPI allocated.
    ///
    /// # Safety
    /// `out` must come from a successful CryptProtectData or CryptUnprotectData.
    unsafe fn take(out: CRYPT_INTEGER_BLOB) -> Vec<u8> {
        let copy = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        std::ptr::write_bytes(out.pbData, 0, out.cbData as usize);
        LocalFree(Some(HLOCAL(out.pbData.cast())));
        copy
    }

    fn protect(plain: &[u8]) -> io::Result<Vec<u8>> {
        let (input, mut out) = (blob(plain)?, CRYPT_INTEGER_BLOB::default());
        // SAFETY: `input` borrows `plain` for the call; `out` is freed by `take`.
        unsafe {
            CryptProtectData(
                &input,
                w!("Pluto passwords"),
                None,
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )?;
            Ok(take(out))
        }
    }

    fn unprotect(secret: &[u8]) -> io::Result<Vec<u8>> {
        let (input, mut out) = (blob(secret)?, CRYPT_INTEGER_BLOB::default());
        // SAFETY: as in `protect`.
        unsafe {
            CryptUnprotectData(
                &input,
                None,
                None,
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )?;
            Ok(take(out))
        }
    }
}

// ── Sites ───────────────────────────────────────────────────────────────

/// The origin of a web address, or `None` for anything that is not one.
pub fn origin(url: &str) -> Option<String> {
    let url = Url::parse(url).ok()?;
    matches!(url.scheme(), "http" | "https").then(|| url.origin().ascii_serialization())
}

/// How a typed or imported address is stored. `example.com` means https.
pub fn site(text: &str) -> String {
    let text = text.trim();
    let bare = !text.contains("://") && text.contains('.') && !text.contains(char::is_whitespace);
    let full = if bare {
        format!("https://{text}")
    } else {
        text.to_owned()
    };
    origin(&full).unwrap_or_else(|| text.to_owned())
}

/// The part of a host one owner controls: `example.co.uk`, `me.github.io`.
fn owner(url: &Url) -> Option<&str> {
    let Some(Host::Domain(host)) = url.host() else {
        return None;
    };
    let suffix = psl::suffix(host.as_bytes())?;
    suffix.is_known().then(|| psl::domain_str(host)).flatten()
}

/// May a login saved for `site` be used on `page`? The same origin, or https
/// on another subdomain of the same owner.
pub fn fits(site: &str, page: &str) -> bool {
    let Some(page_origin) = origin(page) else {
        return false;
    };
    if site == page_origin {
        return true;
    }
    match (Url::parse(site), Url::parse(&page_origin)) {
        (Ok(a), Ok(b)) if a.scheme() == "https" && b.scheme() == "https" => {
            owner(&a).is_some() && owner(&a) == owner(&b)
        }
        _ => false,
    }
}

// ── CSV ─────────────────────────────────────────────────────────────────

/// RFC 4180: quoted fields may hold commas, line breaks and doubled quotes.
fn csv(text: &str) -> Result<Vec<Vec<String>>, String> {
    let mut rows = vec![];
    let mut row = vec![];
    let mut field = String::new();
    let mut quoted = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                chars.next();
                field.push('"');
            }
            '"' if quoted => quoted = false,
            _ if quoted => field.push(c),
            '"' if field.is_empty() => quoted = true,
            ',' => row.push(std::mem::take(&mut field)),
            '\r' if chars.peek() == Some(&'\n') => {}
            '\n' | '\r' => {
                row.push(std::mem::take(&mut field));
                rows.push(std::mem::take(&mut row));
            }
            _ => field.push(c),
        }
    }
    if quoted {
        return Err("The file ends in the middle of an entry, so it may be incomplete.".into());
    }
    if !field.is_empty() || !row.is_empty() {
        row.push(field);
        rows.push(row);
    }
    rows.retain(|r| r.iter().any(|f| !f.is_empty()));
    Ok(rows)
}

/// Read a password export. Columns are found by name, which covers Chromium
/// browsers, Firefox, Safari, Bitwarden, 1Password and LastPass. Also returns
/// how many rows had no password.
pub fn parse_export(bytes: &[u8]) -> Result<(Vec<Row>, usize), String> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| "This is not a UTF-8 text file. Choose the CSV file your browser exported.")?;
    let mut rows = csv(text.trim_start_matches('\u{feff}'))?.into_iter();
    let header: Vec<String> = rows
        .next()
        .unwrap_or_default()
        .iter()
        .map(|h| h.trim().to_ascii_lowercase())
        .collect();
    let column = |names: &[&str]| {
        names
            .iter()
            .find_map(|n| header.iter().position(|h| h == n))
    };
    let (Some(url), Some(username), Some(password)) = (
        column(&["url", "login_uri", "website"]),
        column(&["username", "login_username"]),
        column(&["password", "login_password"]),
    ) else {
        return Err(
            "This file has no url, username and password columns, so it is not a password export."
                .into(),
        );
    };
    let title = column(&["name", "title"]);
    let note = column(&["note", "notes", "extra"]);
    let otp = column(&["otpauth", "totp", "login_totp"]);
    let mut skipped = 0;
    let mut out = vec![];
    for row in rows {
        let get = |i: Option<usize>| i.and_then(|i| row.get(i)).map_or("", String::as_str);
        if get(Some(password)).is_empty() {
            skipped += 1;
            continue;
        }
        let address = [get(Some(url)), get(title)]
            .into_iter()
            .find(|s| !s.trim().is_empty())
            .unwrap_or("(no site)");
        // Pluto has no code generator; keep the secret rather than lose it.
        let note = [get(note), get(otp)]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        out.push(Row {
            site: site(address),
            username: get(Some(username)).to_owned(),
            password: get(Some(password)).to_owned(),
            note,
        });
    }
    Ok((out, skipped))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(site: &str, username: &str, password: &str) -> Row {
        Row {
            site: site.into(),
            username: username.into(),
            password: password.into(),
            note: String::new(),
        }
    }

    #[test]
    fn reads_every_browsers_export() {
        let one = |text: &str| {
            let (mut rows, skipped) = parse_export(text.as_bytes()).unwrap();
            assert_eq!((rows.len(), skipped), (1, 0), "{text}");
            rows.remove(0)
        };
        let want = row("https://a.example.com", "me", "p,\"w\n1");
        // Brave, Chrome, Edge, Opera, Vivaldi
        assert_eq!(
            one("name,url,username,password,note\r\na,https://a.example.com/login?x=1,me,\"p,\"\"w\n1\",\r\n"),
            want
        );
        // Firefox
        assert_eq!(
            one("\"url\",\"username\",\"password\",\"httpRealm\",\"formActionOrigin\",\"guid\"\n\"https://a.example.com\",\"me\",\"p,\"\"w\n1\",,\"\",\"{1}\""),
            want
        );
        // Safari, with a byte order mark
        let safari = one("\u{feff}Title,URL,Username,Password,Notes,OTPAuth\nA,https://a.example.com/,me,x,hi,otpauth://totp/a?secret=B\n");
        assert_eq!(safari.note, "hi\notpauth://totp/a?secret=B");
        // Bitwarden
        assert_eq!(
            one("folder,favorite,type,name,notes,fields,reprompt,login_uri,login_username,login_password,login_totp\n,,login,A,,,0,a.example.com,me,\"p,\"\"w\n1\",\n"),
            want
        );
    }

    #[test]
    fn keeps_odd_entries_and_counts_blank_ones() {
        let (rows, skipped) = parse_export(
            b"name,url,username,password\napp,android://hash@com.app/,me,x\nrouter,,admin,y\nz,https://z.com,me,\n",
        )
        .unwrap();
        assert_eq!(skipped, 1);
        assert_eq!(rows[0].site, "android://hash@com.app/");
        assert_eq!(rows[1].site, "router");
        assert!(!fits(&rows[0].site, "https://com.app/"));
    }

    #[test]
    fn refuses_files_it_cannot_fully_read() {
        assert!(parse_export(b"a,b,c\n1,2,3").is_err());
        assert!(parse_export(b"").is_err());
        assert!(parse_export(b"\xff\xfeu\0r\0l\0").is_err());
        assert!(parse_export(b"url,username,password\nhttps://a.com,me,\"cut").is_err());
    }

    #[test]
    fn importing_never_loses_a_password_and_can_be_repeated() {
        let mut l = Logins::default();
        l.save("https://a.com", "me", "old");
        let rows = || {
            vec![
                row("https://a.com", "me", "new"),
                row("https://b.com", "me", "x"),
            ]
        };
        let first = l.import(rows(), 0);
        assert_eq!((first.added, first.differing, first.known), (2, 1, 0));
        let again = l.import(rows(), 0);
        assert_eq!((again.added, again.known), (0, 2));
        assert_eq!(l.items.len(), 3);
        assert_eq!(l.items[0].password, "old");
        let ids: BTreeSet<u32> = l.items.iter().map(|l| l.id).collect();
        assert_eq!(ids.len(), 3);
    }

    #[test]
    fn logins_only_fit_their_own_site() {
        assert!(fits("https://a.com", "https://a.com/login"));
        assert!(fits("https://www.a.com", "https://accounts.a.com/"));
        assert!(fits("http://localhost:3000", "http://localhost:3000/x"));
        for (site, page) in [
            ("https://a.com", "http://a.com/"),
            ("http://a.com", "https://a.com/"),
            ("https://a.com", "https://a.com.evil.net/"),
            ("https://a.com", "https://nota.com/"),
            ("https://me.github.io", "https://you.github.io/"),
            ("https://a.co.uk", "https://b.co.uk/"),
            ("https://10.0.0.1", "https://10.0.0.2/"),
            ("http://localhost:3000", "http://localhost:4000/"),
            ("router", "https://router/"),
            ("https://a.com", "file:///c:/a.com"),
        ] {
            assert!(!fits(site, page), "{site} must not fit {page}");
        }
        assert_eq!(site(" example.com/login "), "https://example.com");
    }

    #[cfg(windows)]
    #[test]
    fn file_is_encrypted_and_never_replaced_when_unreadable() {
        use std::fs;
        let path = std::env::temp_dir().join(format!("pluto-vault-{}.dat", std::process::id()));
        let vault = Vault::new(path.clone());
        assert!(vault.read().unwrap().items.is_empty());
        vault
            .edit(|l| l.save("https://a.com", "someone", "hunter2"))
            .unwrap();
        let raw = fs::read(&path).unwrap();
        for word in [&b"hunter2"[..], b"someone", b"a.com"] {
            assert!(!raw.windows(word.len()).any(|w| w == word));
        }
        assert_eq!(vault.read().unwrap().items[0].password, "hunter2");

        fs::write(&path, &raw[..raw.len() - 8]).unwrap();
        assert!(vault.read().is_err());
        assert!(vault.edit(|l| l.save("https://b.com", "x", "y")).is_err());
        assert_eq!(fs::read(&path).unwrap(), &raw[..raw.len() - 8]);
        fs::remove_file(path).unwrap();
    }
}
