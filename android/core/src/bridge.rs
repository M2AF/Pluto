//! The native half of `Core.java`. Nothing here may unwind into Java, and nothing
//! may fail loudly: a request Pluto cannot judge is allowed, as on the desktop.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::OnceLock;

use jni::objects::{JClass, JString};
use jni::sys::{jboolean, jstring};
use jni::JNIEnv;

use crate::{address, engine, guard, read, start, Asked, Core};

static CORE: OnceLock<Core> = OnceLock::new();

/// A Java string, or an empty one for `null`.
fn text(env: &mut JNIEnv, s: &JString) -> String {
    if s.is_null() {
        return String::new();
    }
    env.get_string(s).map(Into::into).unwrap_or_default()
}

fn answer(env: &JNIEnv, s: Option<String>) -> jstring {
    s.and_then(|s| env.new_string(s).ok())
        .map_or(std::ptr::null_mut(), |s| s.into_raw())
}

fn guarded<T>(otherwise: T, run: impl FnOnce() -> T) -> T {
    catch_unwind(AssertUnwindSafe(run)).unwrap_or(otherwise)
}

/// False if the folder cannot be used.
#[no_mangle]
extern "system" fn Java_dev_pluto_browser_Core_start(
    mut env: JNIEnv,
    _: JClass,
    dir: JString,
) -> jboolean {
    let dir = text(&mut env, &dir);
    guarded(false, || {
        if CORE.get().is_none() {
            match Core::new(dir.into()) {
                Ok(core) => _ = CORE.set(core),
                Err(_) => return false,
            }
            // Ready before the first page asks, most of the time.
            let _ = std::thread::Builder::new()
                .name("magic-guard".into())
                .spawn(|| engine().is_some());
        }
        true
    })
    .into()
}

#[no_mangle]
extern "system" fn Java_dev_pluto_browser_Core_resolve(
    mut env: JNIEnv,
    _: JClass,
    typed: JString,
) -> jstring {
    let typed = text(&mut env, &typed);
    let url = guarded(None, || match CORE.get() {
        Some(core) => core.resolve(&typed),
        None => address::resolve(&typed, address::DEFAULT_SEARCH),
    });
    answer(&env, url)
}

#[no_mangle]
extern "system" fn Java_dev_pluto_browser_Core_startPage(env: JNIEnv, _: JClass) -> jstring {
    answer(&env, guarded(None, || Some(start::page())))
}

#[no_mangle]
extern "system" fn Java_dev_pluto_browser_Core_siteHost(
    mut env: JNIEnv,
    _: JClass,
    url: JString,
) -> jstring {
    let url = text(&mut env, &url);
    answer(&env, guarded(None, || guard::site_host(&url)))
}

#[no_mangle]
extern "system" fn Java_dev_pluto_browser_Core_isPhishing(
    mut env: JNIEnv,
    _: JClass,
    url: JString,
) -> jboolean {
    let url = text(&mut env, &url);
    guarded(false, || guard::is_phishing(&url)).into()
}

#[no_mangle]
extern "system" fn Java_dev_pluto_browser_Core_blocks(
    mut env: JNIEnv,
    _: JClass,
    url: JString,
    page: JString,
    dest: JString,
    mode: JString,
    accept: JString,
    referrer: JString,
) -> jboolean {
    let [url, page, dest, mode, accept, referrer] =
        [&url, &page, &dest, &mode, &accept, &referrer].map(|s| text(&mut env, s));
    guarded(false, || {
        CORE.get().is_some_and(|core| {
            core.blocks(&Asked {
                url: &url,
                page: &page,
                dest: &dest,
                mode: &mode,
                accept: &accept,
                referrer: &referrer,
            })
        })
    })
    .into()
}

/// Whether the filter lists could be loaded. Waits for them.
#[no_mangle]
extern "system" fn Java_dev_pluto_browser_Core_guardWorks(_: JNIEnv, _: JClass) -> jboolean {
    guarded(false, || engine().is_some()).into()
}

#[no_mangle]
extern "system" fn Java_dev_pluto_browser_Core_guardOn(_: JNIEnv, _: JClass) -> jboolean {
    guarded(false, || {
        CORE.get()
            .is_some_and(|core| read(&core.settings).magic_guard_enabled)
    })
    .into()
}

#[no_mangle]
extern "system" fn Java_dev_pluto_browser_Core_setGuardOn(_: JNIEnv, _: JClass, on: jboolean) {
    guarded((), || {
        if let Some(core) = CORE.get() {
            core.change(|s| s.magic_guard_enabled = on != 0);
        }
    });
}

#[no_mangle]
extern "system" fn Java_dev_pluto_browser_Core_siteProtected(
    mut env: JNIEnv,
    _: JClass,
    page: JString,
) -> jboolean {
    let page = text(&mut env, &page);
    guarded(true, || {
        CORE.get().is_none_or(|core| core.site_protected(&page))
    })
    .into()
}

#[no_mangle]
extern "system" fn Java_dev_pluto_browser_Core_setSiteProtected(
    mut env: JNIEnv,
    _: JClass,
    page: JString,
    on: jboolean,
) {
    let page = text(&mut env, &page);
    guarded((), || {
        if let Some(core) = CORE.get() {
            core.protect_site(&page, on != 0);
        }
    });
}

#[no_mangle]
extern "system" fn Java_dev_pluto_browser_Core_alwaysShowBar(_: JNIEnv, _: JClass) -> jboolean {
    guarded(false, || {
        CORE.get()
            .is_some_and(|core| read(&core.settings).always_show_bar)
    })
    .into()
}

#[no_mangle]
extern "system" fn Java_dev_pluto_browser_Core_setAlwaysShowBar(
    _: JNIEnv,
    _: JClass,
    on: jboolean,
) {
    guarded((), || {
        if let Some(core) = CORE.get() {
            core.change(|s| s.always_show_bar = on != 0);
        }
    });
}

#[no_mangle]
extern "system" fn Java_dev_pluto_browser_Core_remember(
    mut env: JNIEnv,
    _: JClass,
    url: JString,
    title: JString,
) {
    let (url, title) = (text(&mut env, &url), text(&mut env, &title));
    guarded((), || {
        if let Some(core) = CORE.get() {
            core.remember(&url, &title);
        }
    });
}

#[no_mangle]
extern "system" fn Java_dev_pluto_browser_Core_forgetRecents(_: JNIEnv, _: JClass) {
    guarded((), || {
        if let Some(core) = CORE.get() {
            core.forget_recents();
        }
    });
}

#[no_mangle]
extern "system" fn Java_dev_pluto_browser_Core_suggestions(
    mut env: JNIEnv,
    _: JClass,
    typed: JString,
) -> jstring {
    let typed = text(&mut env, &typed);
    let found = guarded(None, || CORE.get().map(|core| core.suggestions(&typed)));
    answer(&env, found)
}
