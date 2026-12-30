//! Pluto for Linux: GTK draws the window and its glass islands, WebKitGTK draws
//! pages. Shares its address rules, storage and Magic Guard policy with the
//! Windows build in `../../src`.
#![cfg_attr(not(target_os = "linux"), allow(unused))]

#[path = "../../../src/address.rs"]
mod address;
#[allow(dead_code)]
#[path = "../../../src/guard.rs"]
mod guard;
#[cfg(target_os = "linux")]
#[path = "../../../src/mcp.rs"]
mod mcp;
#[cfg(target_os = "linux")]
#[path = "../../../src/release.rs"]
mod release;
#[path = "../../../src/start.rs"]
mod start;
#[allow(dead_code)]
#[path = "../../../src/store.rs"]
mod store;
#[cfg(target_os = "linux")]
#[path = "../../../src/task.rs"]
mod task;
#[cfg(target_os = "linux")]
#[path = "../../../src/vault.rs"]
mod vault;

#[cfg(target_os = "linux")]
mod app;
#[cfg(target_os = "linux")]
mod chrome;
#[cfg(target_os = "linux")]
mod icon;
#[cfg(target_os = "linux")]
mod keyring;
#[cfg(target_os = "linux")]
mod pages;
#[cfg(target_os = "linux")]
mod pipe;
#[cfg(target_os = "linux")]
mod stage;

#[cfg(target_os = "linux")]
fn main() -> gtk::glib::ExitCode {
    if std::env::args().nth(1).as_deref() == Some("--mcp") {
        mcp::run(&app::data_dirs().0);
        return gtk::glib::ExitCode::SUCCESS;
    }
    if std::env::var_os("GSK_RENDERER").is_none() && !has_gpu() {
        // GL without a GPU is emulated: it took 4 to 6 times the processor time
        // of GTK's plain renderer, and drew fewer frames with the islands open.
        std::env::set_var("GSK_RENDERER", "cairo");
    }
    app::run()
}

/// Whether a real graphics device is present, as opposed to a virtual machine's
/// display adapter. Runs before GTK starts, so it cannot ask the GL driver.
#[cfg(target_os = "linux")]
fn has_gpu() -> bool {
    // WSL passes the Windows GPU through this device.
    if std::path::Path::new("/dev/dxg").exists() {
        return true;
    }
    // Named, because virtual adapters turn up under ever new names. Missing a
    // real one costs some smoothness; trusting a virtual one costs far more.
    const REAL: [&str; 12] = [
        "amdgpu", "radeon", "i915", "xe", "nvidia", "nouveau", "msm_dpu", "panfrost", "panthor",
        "v3d", "vc4-drm", "asahi",
    ];
    let Ok(devices) = std::fs::read_dir("/sys/class/drm") else {
        return false;
    };
    devices.flatten().any(|d| {
        d.file_name().to_string_lossy().starts_with("renderD")
            && std::fs::read_link(d.path().join("device/driver"))
                .ok()
                .and_then(|p| Some(p.file_name()?.to_string_lossy().into_owned()))
                .is_some_and(|driver| REAL.contains(&driver.as_str()))
    })
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("This package is the Linux build. On Windows, use `cargo build`.");
}
