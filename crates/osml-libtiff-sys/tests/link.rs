//! Link smoke test: calls into the library the build script links, so a
//! missing or mismatched libtiff fails here rather than in a dependent.
//! The codec configuration is asserted in osml-imagery-io, which owns the
//! codec set it ships.

use osml_libtiff_sys as sys;

#[test]
fn libtiff_links_and_reports_a_4_x_version() {
    // SAFETY: TIFFGetVersion returns a static NUL-terminated string.
    let version = unsafe { core::ffi::CStr::from_ptr(sys::TIFFGetVersion()) };
    let version = version.to_str().unwrap();
    assert!(version.contains("Version 4."), "{version}");
}

#[test]
fn uncompressed_is_always_configured() {
    // SAFETY: a pure query on libtiff's static codec table.
    let configured = unsafe { sys::TIFFIsCODECConfigured(sys::COMPRESSION_NONE as u16) };
    assert_eq!(configured, 1);
}
