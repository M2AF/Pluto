//! Downloads and checksums, with what Windows has built in.

use std::ffi::c_void;

use url::Url;
use windows::core::{w, Error, Result, HSTRING};
use windows::Win32::Networking::WinHttp::*;
use windows::Win32::Security::Cryptography::{BCryptHash, BCRYPT_SHA256_ALG_HANDLE};

pub enum Failure {
    /// Windows' error code.
    Offline(i32),
    Status(u32),
    TooLarge,
}

impl From<Error> for Failure {
    fn from(e: Error) -> Self {
        Self::Offline(e.code().0)
    }
}

pub fn sha256(data: &[u8]) -> Result<[u8; 32]> {
    let mut hash = [0; 32];
    // SAFETY: the output buffer has the digest's size.
    unsafe { BCryptHash(BCRYPT_SHA256_ALG_HANDLE, None, data, &mut hash) }.ok()?;
    Ok(hash)
}

struct Handle(*mut c_void);

impl Handle {
    fn new(raw: *mut c_void) -> Result<Self> {
        if raw.is_null() {
            Err(Error::from_thread())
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

/// A request without cookies or any identification beyond "Pluto". Blocks.
/// `progress` hears the number of bytes so far. Follows redirects, but Windows
/// refuses one from https to http.
pub fn get(
    url: &str,
    limit: usize,
    mut progress: impl FnMut(usize),
) -> std::result::Result<Vec<u8>, Failure> {
    let bad = || Failure::Offline(ERROR_WINHTTP_INVALID_URL as i32);
    let url = Url::parse(url).map_err(|_| bad())?;
    let host = url.host_str().ok_or_else(bad)?;
    let port = url.port_or_known_default().ok_or_else(bad)?;
    let path = &url[url::Position::BeforePath..url::Position::AfterQuery];
    let flags = if url.scheme() == "https" {
        WINHTTP_FLAG_SECURE
    } else {
        WINHTTP_OPEN_REQUEST_FLAGS(0)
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
        WinHttpSetTimeouts(session.0, 15_000, 15_000, 30_000, 30_000)?;
        let host = Handle::new(WinHttpConnect(session.0, &HSTRING::from(host), port, 0))?;
        let request = Handle::new(WinHttpOpenRequest(
            host.0,
            w!("GET"),
            &HSTRING::from(path),
            None,
            None,
            std::ptr::null(),
            flags,
        ))?;
        WinHttpSendRequest(request.0, None, None, 0, 0, 0)?;
        WinHttpReceiveResponse(request.0, std::ptr::null_mut())?;
        let (mut status, mut size) = (0u32, 4u32);
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            None,
            Some((&raw mut status).cast()),
            &mut size,
            std::ptr::null_mut(),
        )?;
        if status != 200 {
            return Err(Failure::Status(status));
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
            )?;
            if got == 0 {
                return Ok(body);
            }
            body.extend_from_slice(&chunk[..got as usize]);
            if body.len() > limit {
                return Err(Failure::TooLarge);
            }
            progress(body.len());
        }
    }
}
