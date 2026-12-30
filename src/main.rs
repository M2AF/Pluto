//! Pluto: a borderless Win32 window whose whole surface is the page,
//! with glass islands that appear on demand. See README.md for the layout.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod address;
mod app;
mod extensions;
mod glass;
mod guard;
mod mcp;
mod net;
mod pipe;
mod popup;
mod release;
mod start;
mod store;
mod system;
mod task;
mod update;
mod vault;
mod view;
mod window;

use std::path::{Path, PathBuf};

use windows::core::{Result, HSTRING};
use windows::Win32::System::Ole::OleInitialize;
use windows::Win32::System::WinRT::{
    CreateDispatcherQueueController, DispatcherQueueOptions, DQTAT_COM_NONE, DQTYPE_THREAD_CURRENT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, MessageBoxW, TranslateMessage, MB_ICONERROR, MSG,
};

fn data_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("PLUTO_DATA") {
        return dir.into();
    }
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("Pluto")
}

/// What Windows passes when Pluto opens a link or a saved page. Anything else
/// on the command line is ignored.
fn address_from(arg: &str) -> Option<String> {
    let lower = arg.to_ascii_lowercase();
    if lower.starts_with("https://") || lower.starts_with("http://") {
        return Some(arg.to_owned());
    }
    let path = std::path::absolute(Path::new(arg)).ok()?;
    let page = path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("html") || e.eq_ignore_ascii_case("htm"));
    (page && path.is_file())
        .then(|| url::Url::from_file_path(path).ok())
        .flatten()
        .map(String::from)
}

fn run() -> Result<()> {
    let first = std::env::args().nth(1).and_then(|a| address_from(&a));
    let profile = data_dir();
    let name = system::instance_name(&profile);
    if !system::claim_or_hand_off(&name, first.as_deref()) {
        return Ok(());
    }

    // SAFETY: plain thread setup, before any window or COM object exists.
    let _queue = unsafe {
        OleInitialize(None)?;
        CreateDispatcherQueueController(DispatcherQueueOptions {
            dwSize: size_of::<DispatcherQueueOptions>() as u32,
            threadType: DQTYPE_THREAD_CURRENT,
            apartmentType: DQTAT_COM_NONE,
        })?
    };
    let store = store::Store::new(profile)?;
    window::open(store, &name, first)?;
    let mut msg = MSG::default();
    // SAFETY: standard message pump on the window's own thread.
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    update::restart_if_asked();
    Ok(())
}

pub fn fatal(what: &str, error: &windows::core::Error) {
    let text = format!("{what}\n\n{} ({:#010x})", error.message(), error.code().0);
    // SAFETY: both strings outlive the call.
    unsafe {
        MessageBoxW(
            None,
            &HSTRING::from(text),
            &HSTRING::from("Pluto"),
            MB_ICONERROR,
        );
    }
}

fn main() {
    if std::env::args().nth(1).as_deref() == Some("--mcp") {
        return mcp::run(&data_dir());
    }
    if let Err(e) = run() {
        fatal("Pluto could not start.", &e);
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_web_addresses_and_saved_pages_open() {
        assert_eq!(
            address_from("https://a.com/?q=1").as_deref(),
            Some("https://a.com/?q=1")
        );
        let page = std::env::temp_dir().join(format!("pluto page {}.html", std::process::id()));
        std::fs::write(&page, "x").unwrap();
        let url = address_from(page.to_str().unwrap()).unwrap();
        assert!(url.starts_with("file:///") && url.contains("pluto%20page"));
        std::fs::remove_file(&page).unwrap();
        for arg in [
            page.to_str().unwrap(),
            "javascript:alert(1)",
            "--flag",
            "Cargo.toml",
            "",
        ] {
            assert_eq!(address_from(arg), None, "{arg}");
        }
    }
}
