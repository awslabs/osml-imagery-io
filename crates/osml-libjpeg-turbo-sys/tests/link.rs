//! Link smoke test: calls into both libraries the build script links, so a
//! missing library, or a libjpeg without the 12-bit entry points, fails here
//! rather than in a dependent.

use core::mem::MaybeUninit;
use osml_libjpeg_turbo_sys as sys;

#[test]
fn turbojpeg_api_links_and_runs() {
    // SAFETY: init/destroy pair on a handle owned by this test.
    unsafe {
        let handle = sys::tjInitDecompress();
        assert!(!handle.is_null());
        assert_eq!(sys::tjDestroy(handle), 0);
    }
}

#[test]
fn libjpeg_api_links_and_runs() {
    // SAFETY: the structs are zero-initialised as libjpeg expects before
    // jpeg_CreateDecompress, and destroyed before they go out of scope.
    unsafe {
        let mut err = MaybeUninit::<sys::jpeg_error_mgr>::zeroed();
        let mut cinfo = MaybeUninit::<sys::jpeg_decompress_struct>::zeroed();
        let cinfo = cinfo.as_mut_ptr();
        (*cinfo).err = sys::jpeg_std_error(err.as_mut_ptr());
        // libjpeg checks the version and struct size it was built with, so this
        // also checks the declarations against the linked library.
        sys::jpeg_CreateDecompress(
            cinfo,
            sys::JPEG_LIB_VERSION,
            core::mem::size_of::<sys::jpeg_decompress_struct>(),
        );
        sys::jpeg_destroy_decompress(cinfo);
    }
}

#[test]
fn twelve_bit_entry_points_link() {
    // Taking the addresses forces the linker to resolve the symbols.
    let entry_points = [
        sys::jpeg12_read_scanlines as *const () as usize,
        sys::jpeg12_write_scanlines as *const () as usize,
        sys::jpeg12_read_raw_data as *const () as usize,
        sys::jpeg12_write_raw_data as *const () as usize,
    ];
    assert!(entry_points.iter().all(|&p| p != 0));
}
