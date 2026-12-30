//! Compiles the filter lists into the engine's binary form, as the Linux plugin
//! does, so a phone starts filtering without parsing 140,000 rules first.

#[allow(dead_code)]
#[path = "../../src/guard.rs"]
mod guard;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../../src/guard.rs");
    println!("cargo:rerun-if-changed=../../assets/magic-guard");
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").expect("set by cargo"));
    let engine = guard::build_engine(guard::LISTS);
    std::fs::write(out.join("engine.dat"), engine.serialize()).expect("writing the engine");
}
