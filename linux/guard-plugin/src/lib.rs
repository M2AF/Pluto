//! Magic Guard on Linux. WebKit loads this into every page process and asks it
//! about each request before it is sent. Decisions come from `src/guard.rs`,
//! the code the Windows build uses.
//!
//! WebKit has no Rust binding for this API, so the few calls needed are
//! declared here. Everything runs on the page process's main thread.
#![cfg(target_os = "linux")]

#[allow(dead_code)]
#[path = "../../../src/guard.rs"]
mod guard;
mod kind;

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::ffi::{c_char, c_int, c_void, CStr};
use std::panic::{catch_unwind, AssertUnwindSafe};

use adblock::Engine;
use glib::prelude::*;
use glib::translate::*;
use glib::{ffi as g, gobject_ffi as gobject, Variant};

static ENGINE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/engine.dat"));

#[repr(C)]
struct Opaque([u8; 0]);

extern "C" {
    fn webkit_web_page_get_uri(page: *mut Opaque) -> *const c_char;
    fn webkit_web_page_send_message_to_view(
        page: *mut Opaque,
        message: *mut Opaque,
        cancellable: *mut c_void,
        done: *const c_void,
        data: *mut c_void,
    );
    fn webkit_uri_request_get_uri(request: *mut Opaque) -> *const c_char;
    fn webkit_uri_request_get_http_headers(request: *mut Opaque) -> *mut Opaque;
    fn webkit_user_message_new(name: *const c_char, parameters: *mut g::GVariant) -> *mut Opaque;
    fn webkit_user_message_get_parameters(message: *mut Opaque) -> *mut g::GVariant;
    fn soup_message_headers_get_one(headers: *mut Opaque, name: *const c_char) -> *const c_char;
}

#[derive(Default)]
struct State {
    /// `None` means the engine failed to load: nothing is blocked.
    engine: Option<Engine>,
    enabled: bool,
    exceptions: BTreeSet<String>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
}

/// (enabled, site exceptions), as `linux::guard_settings` packs it.
fn apply(settings: &Variant) {
    if let Some((enabled, sites)) = settings.get::<(bool, Vec<String>)>() {
        STATE.with_borrow_mut(|s| {
            s.enabled = enabled;
            s.exceptions = sites.into_iter().collect();
        });
    }
}

unsafe fn str_or_empty(p: *const c_char) -> String {
    if p.is_null() {
        String::new()
    } else {
        CStr::from_ptr(p).to_string_lossy().into_owned()
    }
}

unsafe fn connect(object: *mut c_void, signal: &CStr, handler: *const c_void) {
    // SAFETY: GObject calls the handler back with the signature it was written for.
    let handler = std::mem::transmute::<*const c_void, gobject::GCallback>(handler);
    gobject::g_signal_connect_data(
        object.cast(),
        signal.as_ptr(),
        handler,
        std::ptr::null_mut(),
        None,
        0,
    );
}

unsafe fn tell_view(page: *mut Opaque, name: &CStr, value: &Variant) {
    // The message takes its own reference to `value` and is itself consumed.
    let message = webkit_user_message_new(name.as_ptr(), value.to_glib_none().0);
    webkit_web_page_send_message_to_view(
        page,
        message,
        std::ptr::null_mut(),
        std::ptr::null(),
        std::ptr::null_mut(),
    );
}

fn blocks(url: &str, page: &str, header: impl Fn(&CStr) -> String) -> bool {
    let kinds = kind::of(
        &header(c"Sec-Fetch-Dest"),
        &header(c"Sec-Fetch-Mode"),
        &header(c"Accept"),
        url == page,
    );
    let referrer = header(c"Referer");
    STATE.with_borrow(|s| {
        if !s.enabled {
            return false;
        }
        let top = guard::site_host(page).or_else(|| guard::site_host(&referrer));
        if top.is_some_and(|h| s.exceptions.contains(&h)) {
            return false;
        }
        let source = guard::source_url(&referrer, page, url);
        kinds
            .iter()
            .any(|kind| guard::should_block(s.engine.as_ref(), url, source, kind))
    })
}

unsafe extern "C" fn send_request(
    page: *mut Opaque,
    request: *mut Opaque,
    _redirected: *mut Opaque,
    _data: *mut c_void,
) -> c_int {
    let url = str_or_empty(webkit_uri_request_get_uri(request));
    let page_url = str_or_empty(webkit_web_page_get_uri(page));
    let headers = webkit_uri_request_get_http_headers(request);
    let header = |name: &CStr| {
        if headers.is_null() {
            String::new()
        } else {
            str_or_empty(soup_message_headers_get_one(headers, name.as_ptr()))
        }
    };
    // Fail open: a bug here must not break the page, or unwind into WebKit.
    let block = catch_unwind(AssertUnwindSafe(|| blocks(&url, &page_url, header))).unwrap_or(false);
    if block {
        tell_view(page, c"blocked", &url.to_variant());
    }
    block as c_int
}

unsafe extern "C" fn page_created(_: *mut Opaque, page: *mut Opaque, _: *mut c_void) {
    connect(page.cast(), c"send-request", send_request as *const c_void);
    let ready = STATE.with_borrow(|s| s.engine.is_some());
    tell_view(page, c"guard-ready", &ready.to_variant());
}

unsafe extern "C" fn message_received(_: *mut Opaque, message: *mut Opaque, _: *mut c_void) {
    let parameters = webkit_user_message_get_parameters(message);
    if !parameters.is_null() {
        apply(&from_glib_none(parameters));
    }
}

/// # Safety
/// Called once by WebKit, on the main thread, with valid objects.
#[no_mangle]
pub unsafe extern "C" fn webkit_web_process_extension_initialize_with_user_data(
    extension: *mut c_void,
    settings: *mut g::GVariant,
) {
    let engine = catch_unwind(|| {
        let mut engine = Engine::default();
        engine.deserialize(ENGINE).ok().map(|()| engine)
    });
    STATE.with_borrow_mut(|s| {
        s.enabled = true;
        s.engine = engine.ok().flatten();
    });
    if !settings.is_null() {
        apply(&from_glib_none(settings));
    }
    connect(extension, c"page-created", page_created as *const c_void);
    connect(
        extension,
        c"user-message-received",
        message_received as *const c_void,
    );
}
