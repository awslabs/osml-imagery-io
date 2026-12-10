//! Build script for the Python extension module.
//!
//! In `static` mode the core crate's build script force-loads libtiff and
//! OpenJPEG (and on Linux, orders every archive) with `rustc-link-arg`, which
//! Cargo applies only to the core package's own targets. Core hands the same
//! flags on as `links` metadata; this re-emits them for the extension module.

fn main() {
    println!("cargo:rerun-if-env-changed=DEP_OSML_IMAGERY_IO_NATIVE_STATIC_LINK_ARGS");
    if let Ok(args) = std::env::var("DEP_OSML_IMAGERY_IO_NATIVE_STATIC_LINK_ARGS") {
        for arg in args.split('\x1f').filter(|a| !a.is_empty()) {
            println!("cargo:rustc-link-arg={arg}");
        }
    }
}
