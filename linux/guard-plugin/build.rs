//! Compiles the filter lists into the engine's binary form, so a page process
//! starts filtering without parsing 140,000 rules first.

#[allow(dead_code)]
#[path = "../../src/guard.rs"]
mod guard;

fn main() {
    println!("cargo:rerun-if-changed=../../src/guard.rs");
    println!("cargo:rerun-if-changed=../../assets/magic-guard");
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").expect("set by cargo"));
    let engine = guard::build_engine(guard::LISTS);
    std::fs::write(out.join("engine.dat"), engine.serialize()).expect("writing the engine");

    #[cfg(target_os = "linux")]
    pkg_config::Config::new()
        .atleast_version("2.44")
        .probe("webkitgtk-web-process-extension-6.0")
        .expect("install libwebkitgtk-6.0-dev");
}
