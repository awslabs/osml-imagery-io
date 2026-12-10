//! Build script for the Python extension module.
//!
//! Re-emits link flags that the core crate hands on as `links` metadata
//! (`rustc-link-arg` applies only to the package that emits it). Core no
//! longer emits any — every native library is linked by its `-sys` crate — so
//! this is a no-op, removed together with the `static` feature.

fn main() {
    println!("cargo:rerun-if-env-changed=DEP_OSML_IMAGERY_IO_NATIVE_STATIC_LINK_ARGS");
    if let Ok(args) = std::env::var("DEP_OSML_IMAGERY_IO_NATIVE_STATIC_LINK_ARGS") {
        for arg in args.split('\x1f').filter(|a| !a.is_empty()) {
            println!("cargo:rustc-link-arg={arg}");
        }
    }
}
