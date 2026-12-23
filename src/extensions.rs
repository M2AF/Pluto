//! Chrome extensions as files: manifests, signed store packages, and the
//! copies other browsers keep on this PC. Running them is `app/extensions.rs`.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::c_void;
use std::fs;
use std::io::{self, Cursor, Read};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use windows::core::{w, HSTRING};
use windows::Win32::Foundation::{LocalFree, HLOCAL};
use windows::Win32::Networking::WinHttp::*;
use windows::Win32::Security::Cryptography::*;

use crate::start::base64;

const STORE_PAGE: &str = "https://chromewebstore.google.com/";
const UPDATE_HOST: &str = "clients2.google.com";
/// The store's update service, as extensions name it in their own manifest.
const UPDATE_URL: &str = "https://clients2.google.com/service/update2/crx";
const MAX_DOWNLOAD: usize = 256 * 1024 * 1024;
const MAX_UNPACKED: u64 = 1024 * 1024 * 1024;
const MAX_ICON: u64 = 256 * 1024;

type Outcome<T> = Result<T, String>;

fn explain(e: impl std::fmt::Display) -> String {
    e.to_string()
}

// ── Records ─────────────────────────────────────────────────────────────

/// `extensions.json`: which folder each installed extension runs from.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Records {
    /// When the store was last asked for updates (Unix seconds).
    pub checked: u64,
    pub items: BTreeMap<String, Record>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Record {
    pub dir: PathBuf,
    /// Comes from the Chrome Web Store, so it can be updated from there.
    pub store: bool,
}

/// Extension ids are 32 letters from a to p.
pub fn is_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| (b'a'..=b'p').contains(&b))
}

/// The extension whose store page this is.
pub fn store_id(url: &str) -> Option<&str> {
    let path = url.strip_prefix(STORE_PAGE)?.split(['?', '#']).next()?;
    let mut parts = path.split('/');
    (parts.next() == Some("detail")).then_some(())?;
    parts.find(|p| is_id(p))
}

// ── Manifests ───────────────────────────────────────────────────────────

pub struct Manifest {
    json: Value,
    dir: PathBuf,
}

impl Manifest {
    pub fn read(dir: &Path) -> Outcome<Self> {
        let text = fs::read_to_string(dir.join("manifest.json"))
            .map_err(|_| "This folder has no manifest.json, so it is not an extension.")?;
        let text = text.trim_start_matches('\u{feff}');
        // Chrome allows whole-line comments.
        let json: Value = serde_json::from_str(text)
            .or_else(|_| {
                let kept: Vec<&str> = text
                    .lines()
                    .filter(|l| !l.trim_start().starts_with("//"))
                    .collect();
                serde_json::from_str(&kept.join("\n"))
            })
            .map_err(|e| format!("The extension's manifest.json is not valid. ({e})"))?;
        Ok(Self {
            json,
            dir: dir.to_owned(),
        })
    }

    fn text(&self, key: &str) -> &str {
        self.json[key].as_str().unwrap_or_default()
    }

    pub fn version(&self) -> &str {
        self.text("version")
    }

    /// Why the engine could never run this, if so.
    pub fn unsupported(&self) -> Option<&'static str> {
        if !self.json["theme"].is_null() {
            Some("This is a theme. Pluto does not support themes.")
        } else if self.json["manifest_version"].as_u64() < Some(3) {
            Some("This extension uses the old Manifest V2 format, which no longer runs.")
        } else {
            None
        }
    }

    pub fn is_from_store(&self) -> bool {
        self.text("update_url") == UPDATE_URL
    }

    pub fn name(&self) -> String {
        let raw = self.text("name");
        self.translate(raw).unwrap_or_else(|| raw.to_owned())
    }

    /// Resolve `__MSG_key__` in the extension's default language.
    fn translate(&self, raw: &str) -> Option<String> {
        let key = raw.strip_prefix("__MSG_")?.strip_suffix("__")?;
        let locale = self.text("default_locale");
        let plain = |s: &str| {
            s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
        };
        if locale.is_empty() || !plain(locale) {
            return None;
        }
        let file = self.dir.join("_locales").join(locale).join("messages.json");
        let text = fs::read_to_string(file).ok()?;
        let all: Value = serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()?;
        let (_, entry) = all
            .as_object()?
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))?;
        entry["message"].as_str().map(str::to_owned)
    }

    pub fn options_page(&self) -> Option<&str> {
        self.json["options_ui"]["page"]
            .as_str()
            .or(self.json["options_page"].as_str())
            .filter(|p| !p.is_empty())
    }

    /// The icon closest above the size it is drawn at, as a data address.
    pub fn icon(&self) -> String {
        let mut sizes: Vec<(u32, &str)> = self.json["icons"]
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(size, path)| Some((size.parse().ok()?, path.as_str()?)))
            .collect();
        sizes.sort_unstable();
        let best = sizes.iter().find(|(s, _)| *s >= 32).or(sizes.last());
        best.and_then(|(_, path)| self.image(path))
            .unwrap_or_default()
    }

    fn image(&self, path: &str) -> Option<String> {
        let kind = match path.rsplit('.').next()?.to_ascii_lowercase().as_str() {
            "png" => "png",
            "jpg" | "jpeg" => "jpeg",
            "svg" => "svg+xml",
            "webp" => "webp",
            _ => return None,
        };
        // The path is the extension's own claim: keep it inside its folder.
        let root = self.dir.canonicalize().ok()?;
        let file = root
            .join(path.trim_start_matches(['/', '\\', '.']))
            .canonicalize()
            .ok()?;
        if !file.starts_with(&root) || fs::metadata(&file).ok()?.len() > MAX_ICON {
            return None;
        }
        let bytes = fs::read(file).ok()?;
        Some(format!("data:image/{kind};base64,{}", base64(&bytes)))
    }

    /// What the extension will be able to do, in words, worst first.
    pub fn warnings(&self) -> Vec<String> {
        let list = |v: &Value| -> Vec<String> {
            v.as_array()
                .into_iter()
                .flatten()
                .filter_map(|p| p.as_str().map(str::to_owned))
                .collect()
        };
        let permissions: BTreeSet<String> = list(&self.json["permissions"]).into_iter().collect();
        let mut sites: BTreeSet<String> =
            list(&self.json["host_permissions"]).into_iter().collect();
        for script in self.json["content_scripts"]
            .as_array()
            .into_iter()
            .flatten()
        {
            sites.extend(list(&script["matches"]));
        }
        let mut out = vec![];
        let everywhere = |s: &String| {
            s == "<all_urls>"
                || s.split_once("://")
                    .is_some_and(|(_, rest)| rest.starts_with("*/") || rest == "*")
        };
        if sites.iter().any(everywhere) {
            out.push("Read and change everything on every website, passwords included".into());
        } else {
            let hosts: BTreeSet<&str> = sites
                .iter()
                .filter_map(|s| s.split_once("://")?.1.split('/').next())
                .map(|h| h.trim_start_matches("*."))
                .collect();
            for host in hosts {
                out.push(format!("Read and change everything on {host}"));
            }
        }
        for (names, what) in [
            (&["debugger"][..], "Take full control of pages"),
            (&["nativeMessaging"], "Talk to programs on this PC"),
            (&["proxy"], "Redirect your internet traffic"),
            (
                &["tabs", "webNavigation", "history"],
                "See which sites you visit",
            ),
            (&["clipboardRead"], "Read what you copy"),
            (&["management"], "Manage your other extensions"),
            (&["privacy"], "Change privacy settings"),
            (&["downloads"], "Manage downloads"),
            (&["geolocation"], "Know where you are"),
        ] {
            if names.iter().any(|n| permissions.contains(*n)) {
                out.push(what.into());
            }
        }
        out
    }
}

// ── Other browsers ──────────────────────────────────────────────────────

pub struct Found {
    pub browser: &'static str,
    pub id: String,
    pub dir: PathBuf,
}

/// Extensions other Chromium browsers have installed, newest version of each.
/// Only their program files: wallets and settings stay in that browser.
pub fn in_other_browsers() -> Vec<Found> {
    let Some(local) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from) else {
        return vec![];
    };
    let mut found: Vec<Found> = vec![];
    for (browser, path) in [
        ("Brave", r"BraveSoftware\Brave-Browser\User Data"),
        ("Chrome", r"Google\Chrome\User Data"),
        ("Edge", r"Microsoft\Edge\User Data"),
        ("Vivaldi", r"Vivaldi\User Data"),
        ("Chromium", r"Chromium\User Data"),
    ] {
        for profile in folders(&local.join(path)) {
            for extension in folders(&profile.join("Extensions")) {
                let id = file_name(&extension);
                let newest = folders(&extension)
                    .into_iter()
                    .max_by_key(|d| version_key(&file_name(d)));
                if let (true, Some(dir)) = (is_id(&id), newest) {
                    let known = found
                        .iter_mut()
                        .find(|f| f.browser == browser && f.id == id);
                    match known {
                        Some(f) => {
                            if version_key(&file_name(&f.dir)) < version_key(&file_name(&dir)) {
                                f.dir = dir;
                            }
                        }
                        None => found.push(Found { browser, id, dir }),
                    }
                }
            }
        }
    }
    found
}

fn folders(dir: &Path) -> Vec<PathBuf> {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect()
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// "1.10.2_0" sorts after "1.9".
pub fn version_key(version: &str) -> Vec<u32> {
    version
        .split(['.', '_'])
        .map(|n| n.parse().unwrap_or(0))
        .collect()
}

/// Copy an installed extension. `_metadata` is the other browser's own, and
/// the engine refuses folders that contain it. Links are not followed.
pub fn copy(from: &Path, to: &Path) -> io::Result<()> {
    fn walk(from: &Path, to: &Path, top: bool) -> io::Result<()> {
        fs::create_dir_all(to)?;
        for entry in fs::read_dir(from)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            let target = to.join(entry.file_name());
            if kind.is_dir() {
                if !(top && entry.file_name() == "_metadata") {
                    walk(&entry.path(), &target, false)?;
                }
            } else if kind.is_file() {
                fs::copy(entry.path(), target)?;
            }
        }
        Ok(())
    }
    walk(from, to, true)
}

/// Delete folders of ours that no record uses: old versions, removed
/// extensions and interrupted downloads. Never touches anything else.
pub fn tidy(root: &Path, records: &Records) {
    for folder in folders(root) {
        let name = file_name(&folder);
        if name.strip_prefix(".new-").is_some_and(is_id) {
            let _ = fs::remove_dir_all(&folder);
        } else if is_id(&name) {
            for version in folders(&folder) {
                if !records.items.values().any(|r| r.dir == version) {
                    let _ = fs::remove_dir_all(version);
                }
            }
            // Only succeeds once it is empty.
            let _ = fs::remove_dir(folder);
        }
    }
}

// ── Store packages (CRX3) ───────────────────────────────────────────────

/// One field of a protocol-buffer message: its number and bytes.
fn fields(mut data: &[u8]) -> Option<Vec<(u64, &[u8])>> {
    fn varint(data: &mut &[u8]) -> Option<u64> {
        let mut value = 0u64;
        for shift in (0..64).step_by(7) {
            let (first, rest) = data.split_first()?;
            *data = rest;
            value |= u64::from(first & 0x7f) << shift;
            if first & 0x80 == 0 {
                return Some(value);
            }
        }
        None
    }
    let mut out = vec![];
    while !data.is_empty() {
        let tag = varint(&mut data)?;
        // Every field of this format is length-delimited.
        if tag & 7 != 2 {
            return None;
        }
        let len = usize::try_from(varint(&mut data)?).ok()?;
        if len > data.len() {
            return None;
        }
        let (value, rest) = data.split_at(len);
        out.push((tag >> 3, value));
        data = rest;
    }
    Some(out)
}

fn sha256(data: &[u8]) -> Outcome<[u8; 32]> {
    let mut hash = [0; 32];
    // SAFETY: the output buffer has the digest's size.
    unsafe { BCryptHash(BCRYPT_SHA256_ALG_HANDLE, None, data, &mut hash) }
        .ok()
        .map_err(explain)?;
    Ok(hash)
}

fn id_of(key: &[u8]) -> Outcome<String> {
    let hash = sha256(key)?;
    Ok(hash[..16]
        .iter()
        .flat_map(|b| [b >> 4, b & 15])
        .map(|n| char::from(b'a' + n))
        .collect())
}

/// RSA PKCS#1 v1.5 with SHA-256; `key` is a DER SubjectPublicKeyInfo.
fn signed_by(key: &[u8], signature: &[u8], data: &[u8]) -> Outcome<bool> {
    let hash = sha256(data)?;
    let mut info: *mut CERT_PUBLIC_KEY_INFO = std::ptr::null_mut();
    let mut size = 0;
    // SAFETY: CryptDecodeObjectEx allocates `info`, which is freed once the key
    // has been imported; the key is destroyed after use.
    unsafe {
        CryptDecodeObjectEx(
            X509_ASN_ENCODING,
            X509_PUBLIC_KEY_INFO,
            key,
            CRYPT_DECODE_ALLOC_FLAG,
            None,
            Some((&raw mut info).cast::<c_void>()),
            &mut size,
        )
        .map_err(explain)?;
        let mut handle = BCRYPT_KEY_HANDLE::default();
        let imported = CryptImportPublicKeyInfoEx2(
            X509_ASN_ENCODING,
            info,
            CRYPT_IMPORT_PUBLIC_KEY_FLAGS(0),
            None,
            &mut handle,
        );
        LocalFree(Some(HLOCAL(info.cast())));
        imported.map_err(explain)?;
        let padding = BCRYPT_PKCS1_PADDING_INFO {
            pszAlgId: BCRYPT_SHA256_ALGORITHM,
        };
        let status = BCryptVerifySignature(
            handle,
            Some((&raw const padding).cast()),
            &hash,
            signature,
            BCRYPT_PAD_PKCS1,
        );
        let _ = BCryptDestroyKey(handle);
        Ok(status.is_ok())
    }
}

/// Check that a package is `id`'s, signed by the key that defines that id.
/// Returns that key and the zip archive.
fn open_crx<'a>(crx: &'a [u8], id: &str) -> Outcome<(&'a [u8], &'a [u8])> {
    const DAMAGED: &str = "The download is damaged.";
    let word = |at: usize| -> Option<usize> {
        let bytes: [u8; 4] = crx.get(at..at + 4)?.try_into().ok()?;
        usize::try_from(u32::from_le_bytes(bytes)).ok()
    };
    if crx.get(..4) != Some(b"Cr24") || word(4) != Some(3) {
        return Err("The store did not send an extension.".into());
    }
    let end = word(8).and_then(|n| n.checked_add(12)).ok_or(DAMAGED)?;
    let header = fields(crx.get(12..end).ok_or(DAMAGED)?).ok_or(DAMAGED)?;
    let archive = &crx[end..];
    let signed = header.iter().find(|f| f.0 == 10000).ok_or(DAMAGED)?.1;
    let mut message = b"CRX3 SignedData\0".to_vec();
    message.extend_from_slice(&(signed.len() as u32).to_le_bytes());
    message.extend_from_slice(signed);
    message.extend_from_slice(archive);
    for (_, proof) in header.iter().filter(|f| f.0 == 2) {
        let proof = fields(proof).ok_or(DAMAGED)?;
        let part = |n| proof.iter().find(|f| f.0 == n).map(|f| f.1);
        if let (Some(key), Some(signature)) = (part(1), part(2)) {
            if id_of(key)? == id && signed_by(key, signature, &message)? {
                return Ok((key, archive));
            }
        }
    }
    Err("The download is not signed by this extension's publisher, so it was refused.".into())
}

/// Verify a store package and unpack it into the new folder `to`.
pub fn unpack(crx: &[u8], id: &str, to: &Path) -> Outcome<()> {
    let (key, archive) = open_crx(crx, id)?;
    let mut zip = zip::ZipArchive::new(Cursor::new(archive)).map_err(explain)?;
    let mut left = MAX_UNPACKED;
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i).map_err(explain)?;
        let path = entry
            .enclosed_name()
            .ok_or("The extension contains an unsafe file name.")?;
        if entry.is_dir() || path.starts_with("_metadata") {
            continue;
        }
        let target = to.join(path);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(explain)?;
        }
        let mut file = fs::File::create(target).map_err(explain)?;
        let written = io::copy(&mut (&mut entry).take(left + 1), &mut file).map_err(explain)?;
        left = left
            .checked_sub(written)
            .ok_or("The extension is too large.")?;
    }
    // The key gives an unpacked extension the same id it has in the store,
    // which is what web pages and its own settings know it by.
    let mut manifest = Manifest::read(to)?;
    manifest.json["key"] = base64(key).into();
    let text = serde_json::to_vec_pretty(&manifest.json).map_err(explain)?;
    fs::write(to.join("manifest.json"), text).map_err(explain)
}

// ── The store's download service ────────────────────────────────────────

/// `engine` is the browser version; the store picks compatible packages by it.
pub fn download(id: &str, engine: &str) -> Outcome<Vec<u8>> {
    get(&format!(
        "/service/update2/crx?response=redirect&acceptformat=crx3&prodversion={engine}&x=id%3D{id}%26installsource%3Dondemand%26uc"
    ))
}

/// The newest version in the store, or `None` when it is no longer there.
pub fn latest(id: &str, version: &str, engine: &str) -> Outcome<Option<String>> {
    let xml = get(&format!(
        "/service/update2/crx?response=updatecheck&acceptformat=crx3&prodversion={engine}&x=id%3D{id}%26v%3D{version}%26uc"
    ))?;
    Ok(offered_version(&String::from_utf8_lossy(&xml)))
}

fn offered_version(xml: &str) -> Option<String> {
    let check = xml.split("<updatecheck").nth(1)?.split('>').next()?;
    let version = check.split(" version=\"").nth(1)?.split('"').next()?;
    let ok = !version.is_empty() && version.bytes().all(|b| b.is_ascii_digit() || b == b'.');
    ok.then(|| version.to_owned())
}

struct Handle(*mut c_void);

impl Handle {
    fn new(raw: *mut c_void) -> Outcome<Self> {
        if raw.is_null() {
            Err(windows::core::Error::from_thread().message())
        } else {
            Ok(Self(raw))
        }
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: an open WinHTTP handle owned by this value.
        unsafe {
            let _ = WinHttpCloseHandle(self.0);
        }
    }
}

/// An https request without cookies or any identification. Blocks.
fn get(path: &str) -> Outcome<Vec<u8>> {
    let offline = |e: windows::core::Error| {
        format!(
            "The Chrome Web Store could not be reached. ({:#010x})",
            e.code().0
        )
    };
    // SAFETY: handles are closed in reverse order on return, strings and
    // buffers outlive each synchronous call.
    unsafe {
        let session = Handle::new(WinHttpOpen(
            w!("Pluto"),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            None,
            None,
            0,
        ))?;
        WinHttpSetTimeouts(session.0, 15_000, 15_000, 30_000, 30_000).map_err(offline)?;
        let host = Handle::new(WinHttpConnect(
            session.0,
            &HSTRING::from(UPDATE_HOST),
            INTERNET_DEFAULT_HTTPS_PORT,
            0,
        ))?;
        let request = Handle::new(WinHttpOpenRequest(
            host.0,
            w!("GET"),
            &HSTRING::from(path),
            None,
            None,
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        ))?;
        WinHttpSendRequest(request.0, None, None, 0, 0, 0).map_err(offline)?;
        WinHttpReceiveResponse(request.0, std::ptr::null_mut()).map_err(offline)?;
        let (mut status, mut size) = (0u32, 4u32);
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            None,
            Some((&raw mut status).cast()),
            &mut size,
            std::ptr::null_mut(),
        )
        .map_err(offline)?;
        if status != 200 {
            return Err(format!(
                "The Chrome Web Store has no download for this extension. (HTTP {status})"
            ));
        }
        let mut body = vec![];
        let mut chunk = vec![0u8; 64 * 1024];
        loop {
            let mut got = 0;
            WinHttpReadData(
                request.0,
                chunk.as_mut_ptr().cast(),
                chunk.len() as u32,
                &mut got,
            )
            .map_err(offline)?;
            if got == 0 {
                return Ok(body);
            }
            body.extend_from_slice(&chunk[..got as usize]);
            if body.len() > MAX_DOWNLOAD {
                return Err("The extension is too large.".into());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str, files: &[(&str, &str)]) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("pluto-ext-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        for (path, text) in files {
            let path = dir.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        dir
    }

    #[test]
    fn store_pages_name_their_extension() {
        let id = "eimadpbcbfnmbkopoojfekhnkhdbieeh";
        for url in [
            format!("https://chromewebstore.google.com/detail/dark-reader/{id}"),
            format!("https://chromewebstore.google.com/detail/{id}?hl=en"),
            format!("https://chromewebstore.google.com/detail/a/{id}/reviews"),
        ] {
            assert_eq!(store_id(&url), Some(id), "{url}");
        }
        for url in [
            format!("https://chromewebstore.google.com.evil.net/detail/x/{id}"),
            format!("https://evil.net/detail/x/{id}"),
            "https://chromewebstore.google.com/category/extensions".into(),
        ] {
            assert_eq!(store_id(&url), None, "{url}");
        }
    }

    #[test]
    fn manifests_are_described() {
        let dir = folder(
            "manifest",
            &[
                (
                    "manifest.json",
                    "\u{feff}{\n// a comment\n\"name\":\"__MSG_appName__\",\"default_locale\":\"en\",\"version\":\"1.2\",\"manifest_version\":3,\"permissions\":[\"tabs\",\"storage\"],\"host_permissions\":[\"https://*.a.com/*\"],\"content_scripts\":[{\"matches\":[\"https://b.org/x/*\"]}],\"icons\":{\"16\":\"s.png\",\"48\":\"/i/m.png\",\"128\":\"l.png\"}}",
                ),
                ("_locales/en/messages.json", "{\"appname\":{\"message\":\"My App\"}}"),
                ("i/m.png", "foo"),
            ],
        );
        let m = Manifest::read(&dir).unwrap();
        assert_eq!((m.name().as_str(), m.version()), ("My App", "1.2"));
        assert_eq!(m.icon(), "data:image/png;base64,Zm9v");
        assert_eq!(m.unsupported(), None);
        assert_eq!(
            m.warnings(),
            [
                "Read and change everything on a.com",
                "Read and change everything on b.org",
                "See which sites you visit"
            ]
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn broad_access_and_old_formats_are_recognised() {
        let warns = |hosts: &str| {
            let dir = folder(
                "broad",
                &[("manifest.json", &format!("{{\"manifest_version\":2,\"host_permissions\":[\"{hosts}\"],\"icons\":{{\"48\":\"../../secret.png\"}}}}"))],
            );
            let m = Manifest::read(&dir).unwrap();
            assert!(m.unsupported().is_some());
            assert_eq!(m.icon(), "");
            let all = m.warnings().iter().any(|w| w.contains("every website"));
            fs::remove_dir_all(dir).unwrap();
            all
        };
        for hosts in ["<all_urls>", "*://*/*", "https://*/*"] {
            assert!(warns(hosts), "{hosts}");
        }
        assert!(!warns("https://*.example.com/*"));
    }

    #[test]
    fn copies_leave_out_what_the_engine_refuses() {
        let from = folder(
            "copy",
            &[
                ("a/b.js", "x"),
                ("_metadata/h.json", "x"),
                ("_locales/en/m", "x"),
            ],
        );
        let to = from.with_extension("to");
        copy(&from, &to).unwrap();
        assert!(to.join("a/b.js").exists() && to.join("_locales/en/m").exists());
        assert!(!to.join("_metadata").exists());
        fs::remove_dir_all(from).unwrap();
        fs::remove_dir_all(to).unwrap();
    }

    #[test]
    fn tidying_keeps_what_is_in_use() {
        let id = "eimadpbcbfnmbkopoojfekhnkhdbieeh";
        let gone = "ddkjiahejlhfcafbddmgiahcphecmpfh";
        let root = folder(
            "tidy",
            &[
                (&format!("{id}/v1/a"), ""),
                (&format!("{id}/v2/a"), ""),
                (&format!("{gone}/v1/a"), ""),
                (&format!(".new-{id}/a"), ""),
                ("something else/a", ""),
            ],
        );
        let mut records = Records::default();
        let dir = root.join(id).join("v2");
        records.items.insert(id.into(), Record { dir, store: true });
        tidy(&root, &records);
        let mut left: Vec<String> = folders(&root).iter().map(|p| file_name(p)).collect();
        left.sort();
        assert_eq!(left, [id, "something else"]);
        assert_eq!(folders(&root.join(id)).len(), 1);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn versions_compare_by_number() {
        assert!(version_key("1.10") > version_key("1.9.9"));
        assert!(version_key("2.0_1") > version_key("2.0_0"));
        let xml = r#"<?xml version="1.0"?><gupdate protocol="2.0"><app status="ok"><updatecheck codebase="https://x" status="ok" version="4.9.135"/></app>"#;
        assert_eq!(offered_version(xml).as_deref(), Some("4.9.135"));
        assert_eq!(
            offered_version(r#"<?xml version="1.0"?><updatecheck status="noupdate"/>"#),
            None
        );
    }

    #[test]
    fn forged_packages_are_refused() {
        let id = "eimadpbcbfnmbkopoojfekhnkhdbieeh";
        assert!(open_crx(b"PK\x03\x04", id).is_err());
        assert!(open_crx(b"Cr24\x03\0\0\0\xff\xff\xff\xff", id).is_err());
        assert!(open_crx(b"Cr24\x03\0\0\0\x02\0\0\0\x12\x7f", id).is_err());
    }

    /// Needs a package from the store: `PLUTO_TEST_CRX=<id>.crx cargo test -- --ignored`
    #[test]
    #[ignore]
    fn a_real_package_verifies_and_a_changed_one_does_not() {
        let path = PathBuf::from(std::env::var_os("PLUTO_TEST_CRX").unwrap());
        let id = path.file_stem().unwrap().to_str().unwrap().to_owned();
        let mut crx = fs::read(&path).unwrap();
        let to = folder("real", &[]);
        unpack(&crx, &id, &to).unwrap();
        let m = Manifest::read(&to).unwrap();
        assert!(!m.name().is_empty() && !m.name().starts_with("__MSG") && !m.icon().is_empty());
        assert!(m.is_from_store());
        fs::remove_dir_all(&to).unwrap();
        assert!(open_crx(&crx, "ddkjiahejlhfcafbddmgiahcphecmpfh").is_err());
        let last = crx.len() - 30;
        crx[last] ^= 1;
        assert!(open_crx(&crx, &id).is_err());
    }
}
