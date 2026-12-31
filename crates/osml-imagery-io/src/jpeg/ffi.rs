//! Safe Rust wrappers for libjpeg-turbo FFI.
//!
//! This module provides safe abstractions over the raw libjpeg-turbo FFI bindings,
//! handling memory management, error handling, and type conversions.
//!
//! These wrappers are used internally by the `JpegBlockDecoder` and `JpegBlockEncoder`
//! implementations.

use std::ffi::CStr;
use std::ptr;

use crate::error::CodecError;

use std::os::raw::c_int;

use osml_libjpeg_turbo_sys::{
    self as sys, tjhandle, TJCS_RGB, TJERR_WARNING, TJINIT_COMPRESS, TJPARAM, TJPARAM_COLORSPACE,
    TJPARAM_FASTDCT, TJPARAM_QUALITY, TJPARAM_RESTARTROWS, TJPARAM_SUBSAMP, TJPF_GRAY, TJPF_RGB,
    TJSAMP_420, TJSAMP_444, TJSAMP_GRAY,
};

// =============================================================================
// Error Messages
// =============================================================================

/// Get the error message from a TurboJPEG handle.
fn get_tj_error(handle: tjhandle) -> String {
    unsafe {
        let err_ptr = sys::tjGetErrorStr2(handle);
        if err_ptr.is_null() {
            "Unknown TurboJPEG error".to_string()
        } else {
            CStr::from_ptr(err_ptr)
                .to_str()
                .unwrap_or("Invalid error message")
                .to_string()
        }
    }
}

/// Opening text of every warning (`JWRN_*`) libjpeg-turbo 3.1's decoder can
/// raise, from its `jerror.h`. Every other message is fatal.
const LIBJPEG_WARNING_PREFIXES: &[&str] = &[
    // Bad arithmetic or Huffman code, extraneous bytes before a marker, premature
    // end of data segment, marker found instead of RSTn, bad ICC marker.
    "Corrupt JPEG data:",
    "Premature end of JPEG file",
    "Unknown Adobe color transform code",
    "Inconsistent progression sequence",
    "Warning: unknown JFIF revision number",
    "Invalid SOS parameters for sequential JPEG",
    "Application transferred too many scanlines",
];

/// Whether the last failed TurboJPEG call on `handle`, which reported
/// `message`, hit only a warning rather than a fatal error.
///
/// libjpeg treats some stream defects as warnings: the decoder recovers and
/// produces a complete image (for example "Corrupt JPEG data: premature end of
/// data segment" when an entropy-coded segment ends early, which libjpeg fills
/// in). TurboJPEG still returns -1 for these unless `TJFLAG_STOPONWARNING` is
/// set, so the caller has to ask which kind it was.
///
/// `tjGetErrorCode` alone cannot answer that: its warning flag is sticky within
/// a call, so a fatal error raised after a warning still reports
/// `TJERR_WARNING`. The message tells them apart. libjpeg formats only the
/// first warning of a handle into the error string, but a fatal error always
/// overwrites it, so a call that failed fatally never leaves a warning's text
/// behind.
fn is_warning_only(handle: tjhandle, message: &str) -> bool {
    let code = unsafe { sys::tjGetErrorCode(handle) };
    code == TJERR_WARNING as std::os::raw::c_int
        && LIBJPEG_WARNING_PREFIXES
            .iter()
            .any(|prefix| message.starts_with(prefix))
}

// =============================================================================
// TurboJPEG Handle Wrapper
// =============================================================================

/// Safe wrapper for a TurboJPEG 3 compressor handle.
pub struct TjCompressor {
    handle: tjhandle,
}

impl TjCompressor {
    /// Create a new TurboJPEG compressor.
    pub fn new() -> Result<Self, CodecError> {
        let handle = unsafe { sys::tj3Init(TJINIT_COMPRESS as c_int) };
        if handle.is_null() {
            return Err(CodecError::Encode(
                "Failed to initialize TurboJPEG compressor".into(),
            ));
        }
        Ok(Self { handle })
    }

    /// The error message of the last failed call on this handle.
    fn error(&self) -> String {
        unsafe {
            let err_ptr = sys::tj3GetErrorStr(self.handle);
            if err_ptr.is_null() {
                "Unknown TurboJPEG error".to_string()
            } else {
                CStr::from_ptr(err_ptr).to_string_lossy().into_owned()
            }
        }
    }

    /// Sets one compression parameter.
    fn set(&self, param: TJPARAM, value: c_int) -> Result<(), CodecError> {
        if unsafe { sys::tj3Set(self.handle, param as c_int, value) } != 0 {
            return Err(CodecError::Encode(format!(
                "JPEG compression setup failed: {}",
                self.error()
            )));
        }
        Ok(())
    }

    /// Compress an image to JPEG format.
    ///
    /// # Arguments
    /// * `src` - Source pixel data
    /// * `width` - Image width in pixels
    /// * `height` - Image height in pixels
    /// * `num_bands` - Number of color bands (1 for grayscale, 3 for RGB)
    /// * `quality` - JPEG quality (1-100)
    /// * `restart_rows` - MCU rows per restart interval; 0 writes no DRI
    ///   segment and no restart markers
    /// * `rgb_direct` - for 3 bands, code the R, G, B components as they are,
    ///   at full resolution, instead of converting them to YCbCr and
    ///   subsampling the chrominance 4:2:0
    ///
    /// # Returns
    /// The compressed JPEG data.
    #[allow(clippy::too_many_arguments)]
    pub fn compress(
        &self,
        src: &[u8],
        width: usize,
        height: usize,
        num_bands: usize,
        quality: u8,
        restart_rows: u16,
        rgb_direct: bool,
    ) -> Result<Vec<u8>, CodecError> {
        let pixel_format = match num_bands {
            1 => TJPF_GRAY,
            3 => TJPF_RGB,
            _ => {
                return Err(CodecError::Encode(format!(
                    "Unsupported number of bands for JPEG: {}",
                    num_bands
                )));
            }
        };

        let rgb_direct = rgb_direct && num_bands == 3;
        let subsamp = match num_bands {
            1 => TJSAMP_GRAY,
            3 if rgb_direct => TJSAMP_444,
            3 => TJSAMP_420, // Use 4:2:0 subsampling for RGB (common for JPEG)
            _ => TJSAMP_444,
        };

        let expected_size = width * height * num_bands;
        if src.len() != expected_size {
            return Err(CodecError::Encode(format!(
                "Source buffer size {} doesn't match expected size {}",
                src.len(),
                expected_size
            )));
        }

        // The fast integer DCT: the TurboJPEG 2 API's default for compression,
        // which this encoder has always used (the TurboJPEG 3 default is the
        // accurate one).
        self.set(TJPARAM_FASTDCT, 1)?;
        self.set(TJPARAM_QUALITY, quality as c_int)?;
        self.set(TJPARAM_SUBSAMP, subsamp as c_int)?;
        self.set(TJPARAM_RESTARTROWS, restart_rows as c_int)?;
        if rgb_direct {
            self.set(TJPARAM_COLORSPACE, TJCS_RGB as c_int)?;
        }

        let mut jpeg_buf: *mut u8 = ptr::null_mut();
        let mut jpeg_size: usize = 0;

        let result = unsafe {
            sys::tj3Compress8(
                self.handle,
                src.as_ptr(),
                width as c_int,
                0, // pitch (0 = width * pixel_size)
                height as c_int,
                pixel_format as c_int,
                &mut jpeg_buf,
                &mut jpeg_size,
            )
        };

        if result != 0 {
            let err = self.error();
            if !jpeg_buf.is_null() {
                unsafe { sys::tj3Free(jpeg_buf.cast()) };
            }
            return Err(CodecError::Encode(format!(
                "JPEG compression failed: {}",
                err
            )));
        }

        // Copy the data to a Vec and free the TurboJPEG buffer
        let jpeg_data = unsafe {
            let slice = std::slice::from_raw_parts(jpeg_buf, jpeg_size);
            let vec = slice.to_vec();
            sys::tj3Free(jpeg_buf.cast());
            vec
        };

        Ok(jpeg_data)
    }
}

impl Drop for TjCompressor {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe {
                sys::tj3Destroy(self.handle);
            }
        }
    }
}

// Safety: TurboJPEG handles are thread-safe
unsafe impl Send for TjCompressor {}

// =============================================================================
// JPEG Stream Helpers
// =============================================================================

/// Skip leading 0xFF fill bytes to find the JPEG SOI marker (FF D8).
///
/// NITF files may pad JPEG data with 0xFF bytes before the actual stream
/// (e.g., for word-alignment). This function returns a slice starting at SOI.
#[cfg(any(test, feature = "nitf"))]
fn skip_to_soi(data: &[u8]) -> Result<&[u8], CodecError> {
    // Fast path: already starts with SOI
    if data.len() >= 2 && data[0] == 0xFF && data[1] == 0xD8 {
        return Ok(data);
    }

    // Skip consecutive 0xFF fill bytes
    let mut offset = 0;
    while offset < data.len() && data[offset] == 0xFF {
        if offset + 1 < data.len() && data[offset + 1] == 0xD8 {
            return Ok(&data[offset..]);
        }
        offset += 1;
    }

    Err(CodecError::Decode(format!(
        "Not a JPEG file: SOI marker (FF D8) not found in first {} bytes",
        offset.min(32)
    )))
}

/// The output of a successful JPEG decode.
#[derive(Debug)]
pub struct Decompressed {
    /// Decoded pixels, pixel-interleaved.
    pub pixels: Vec<u8>,
    /// The libjpeg warning raised while decoding, if any (e.g. "Corrupt JPEG
    /// data: premature end of data segment"). The pixels are complete, but the
    /// region the warning covers may hold filler rather than image data.
    pub warning: Option<String>,
}

/// Safe wrapper for TurboJPEG decompressor handle.
pub struct TjDecompressor {
    handle: tjhandle,
}

impl TjDecompressor {
    /// Create a new TurboJPEG decompressor.
    pub fn new() -> Result<Self, CodecError> {
        let handle = unsafe { sys::tjInitDecompress() };
        if handle.is_null() {
            return Err(CodecError::Decode(
                "Failed to initialize TurboJPEG decompressor".into(),
            ));
        }
        Ok(Self { handle })
    }

    /// Get information about a JPEG image without decompressing it.
    ///
    /// # Arguments
    /// * `jpeg_data` - The JPEG compressed data
    ///
    /// # Returns
    /// Tuple of (width, height, subsampling, colorspace).
    pub fn get_header(&self, jpeg_data: &[u8]) -> Result<(usize, usize, i32, i32), CodecError> {
        let mut width: i32 = 0;
        let mut height: i32 = 0;
        let mut subsamp: i32 = 0;
        let mut colorspace: i32 = 0;

        let result = unsafe {
            sys::tjDecompressHeader3(
                self.handle,
                jpeg_data.as_ptr(),
                jpeg_data.len() as std::os::raw::c_ulong,
                &mut width,
                &mut height,
                &mut subsamp,
                &mut colorspace,
            )
        };

        // After a warning alone the header fields are filled in; decompress()
        // reports any warning that matters to the caller. The field check is a
        // second guard: a failed read leaves them at -1.
        if result != 0 {
            let err = get_tj_error(self.handle);
            let fields_valid = width > 0 && height > 0 && subsamp >= 0 && colorspace >= 0;
            if !(fields_valid && is_warning_only(self.handle, &err)) {
                return Err(CodecError::Decode(format!(
                    "Failed to read JPEG header: {}",
                    err
                )));
            }
        }

        Ok((width as usize, height as usize, subsamp, colorspace))
    }

    /// Decompress a JPEG image.
    ///
    /// # Arguments
    /// * `jpeg_data` - The JPEG compressed data
    /// * `num_bands` - Expected number of output bands (1 for grayscale, 3 for RGB)
    ///
    /// # Returns
    /// The decompressed pixel data, plus the warning libjpeg raised if it had to
    /// recover from a defect in the stream. A fatal error is returned as `Err`.
    pub fn decompress(
        &self,
        jpeg_data: &[u8],
        num_bands: usize,
    ) -> Result<Decompressed, CodecError> {
        // Get image dimensions
        let (width, height, subsamp, _colorspace) = self.get_header(jpeg_data)?;

        let pixel_format = match num_bands {
            1 => TJPF_GRAY,
            3 => TJPF_RGB,
            _ => {
                return Err(CodecError::Decode(format!(
                    "Unsupported number of bands for JPEG: {}",
                    num_bands
                )));
            }
        };

        // Handle grayscale JPEG with RGB output request
        let actual_bands = if subsamp == TJSAMP_GRAY && num_bands == 3 {
            // Grayscale JPEG, but RGB output requested - decompress as grayscale
            1
        } else {
            num_bands
        };

        let actual_pixel_format = if actual_bands == 1 {
            TJPF_GRAY
        } else {
            pixel_format
        };

        let output_size = width * height * actual_bands;
        let mut output = vec![0u8; output_size];

        let result = unsafe {
            sys::tjDecompress2(
                self.handle,
                jpeg_data.as_ptr(),
                jpeg_data.len() as std::os::raw::c_ulong,
                output.as_mut_ptr(),
                width as i32,
                0, // pitch
                height as i32,
                actual_pixel_format,
                0, // flags
            )
        };

        // A warning means libjpeg recovered and wrote every row, as `djpeg` and
        // GDAL do; keep the pixels and hand the message to the caller.
        let warning = if result != 0 {
            let err = get_tj_error(self.handle);
            if !is_warning_only(self.handle, &err) {
                return Err(CodecError::Decode(format!(
                    "JPEG decompression failed: {}",
                    err
                )));
            }
            Some(err)
        } else {
            None
        };

        // If we decompressed grayscale but RGB was requested, expand to RGB
        let pixels = if actual_bands == 1 && num_bands == 3 {
            let mut rgb_output = Vec::with_capacity(width * height * 3);
            for &gray in &output {
                rgb_output.push(gray);
                rgb_output.push(gray);
                rgb_output.push(gray);
            }
            rgb_output
        } else {
            output
        };

        Ok(Decompressed { pixels, warning })
    }
}

impl Drop for TjDecompressor {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe {
                sys::tjDestroy(self.handle);
            }
        }
    }
}

// Safety: TurboJPEG handles are thread-safe
unsafe impl Send for TjDecompressor {}

// =============================================================================
// Public API Functions
// =============================================================================

/// Compress 8-bit image data to JPEG format.
///
/// # Arguments
/// * `src` - Source pixel data (row-major, band-interleaved for RGB)
/// * `width` - Image width in pixels
/// * `height` - Image height in pixels
/// * `num_bands` - Number of bands (1 for grayscale, 3 for RGB)
/// * `quality` - JPEG quality (1-100)
///
/// # Returns
/// The compressed JPEG data.
pub fn compress_8bit(
    src: &[u8],
    width: usize,
    height: usize,
    num_bands: usize,
    quality: u8,
) -> Result<Vec<u8>, CodecError> {
    compress_8bit_with_restarts(src, width, height, num_bands, quality, 0)
}

/// Compress 8-bit image data to JPEG format with a restart interval of
/// `restart_rows` MCU rows (0: no restart interval), as [`compress_8bit`]
/// otherwise.
///
/// With a restart interval the stream carries a DRI segment, and an RSTn marker
/// ends every interval but the last (ITU-T T.81 B.2.4.4, B.1.1.5).
pub fn compress_8bit_with_restarts(
    src: &[u8],
    width: usize,
    height: usize,
    num_bands: usize,
    quality: u8,
    restart_rows: u16,
) -> Result<Vec<u8>, CodecError> {
    let compressor = TjCompressor::new()?;
    compressor.compress(src, width, height, num_bands, quality, restart_rows, false)
}

/// Compress 8-bit pixel-interleaved RGB data to JPEG with the components coded
/// as they are: no colour transform and no subsampling, otherwise as
/// [`compress_8bit_with_restarts`]. libjpeg marks such a stream with an Adobe
/// APP14 segment (transform 0) and component identifiers `R`, `G`, `B`.
#[cfg(any(test, feature = "nitf"))]
pub fn compress_8bit_rgb_with_restarts(
    src: &[u8],
    width: usize,
    height: usize,
    quality: u8,
    restart_rows: u16,
) -> Result<Vec<u8>, CodecError> {
    let compressor = TjCompressor::new()?;
    compressor.compress(src, width, height, 3, quality, restart_rows, true)
}

/// The tables of a one-component, 8-bit baseline JPEG stream coded with
/// [`compress_gray_8bit_with_tables`].
#[cfg(feature = "nitf")]
pub struct GrayTables<'a> {
    /// The quantization table, in zig-zag order (as a DQT segment lists it).
    pub quant_zigzag: &'a [u8; 64],
    /// The DC Huffman table: code counts per length 1-16, then the symbols.
    pub dc: (&'a [u8; 16], &'a [u8]),
    /// The AC Huffman table: code counts per length 1-16, then the symbols.
    pub ac: (&'a [u8; 16], &'a [u8]),
}

/// The natural (row-major) index of each zig-zag position of an 8x8 block
/// (ITU-T T.81 Figure A.6).
#[cfg(feature = "nitf")]
const ZIGZAG_TO_NATURAL: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20,
    13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59,
    52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

/// libjpeg's fatal-error handler for [`compress_gray_8bit_with_tables`].
///
/// libjpeg expects `error_exit` not to return, and Rust cannot catch the
/// `longjmp` its own examples use, so this reports the message and aborts. The
/// caller validates every parameter libjpeg checks, so only an allocation
/// failure or a defect in this module reaches it; the default handler would
/// call `exit` instead.
#[cfg(feature = "nitf")]
unsafe extern "C" fn abort_on_libjpeg_error(cinfo: sys::j_common_ptr) {
    let mut message = [0 as std::os::raw::c_char; 200]; // JMSG_LENGTH_MAX
                                                        // SAFETY: libjpeg passes the object whose error manager raised the error;
                                                        // `format_message` writes at most JMSG_LENGTH_MAX bytes, NUL-terminated.
    unsafe {
        if let Some(format) = (*(*cinfo).err).format_message {
            format(cinfo, message.as_mut_ptr());
        }
        let text = CStr::from_ptr(message.as_ptr()).to_string_lossy();
        eprintln!("libjpeg: fatal error during JPEG compression: {text}");
    }
    std::process::abort();
}

/// Compress one band of 8-bit samples (`width x height`, row-major) to a
/// baseline JPEG stream coded with the given quantization and Huffman tables,
/// with a restart interval of `restart_rows` MCU rows (0: none).
///
/// TurboJPEG derives its tables from a quality factor, so this drives the
/// libjpeg API instead: its default parameters for a gray scale image, with the
/// tables replaced before compression starts. The stream carries the tables
/// (DQT and DHT segments) and a JFIF APP0 segment.
#[cfg(feature = "nitf")]
pub fn compress_gray_8bit_with_tables(
    src: &[u8],
    width: usize,
    height: usize,
    tables: &GrayTables<'_>,
    restart_rows: u16,
) -> Result<Vec<u8>, CodecError> {
    const JPEG_MAX_DIMENSION: usize = 65500;
    if width == 0 || height == 0 || width > JPEG_MAX_DIMENSION || height > JPEG_MAX_DIMENSION {
        return Err(CodecError::Encode(format!(
            "JPEG dimensions {width}x{height} are outside 1-{JPEG_MAX_DIMENSION}"
        )));
    }
    if src.len() != width * height {
        return Err(CodecError::Encode(format!(
            "Source buffer size {} doesn't match expected size {}",
            src.len(),
            width * height
        )));
    }
    let huffman_ok = |(bits, vals): (&[u8; 16], &[u8])| {
        bits.iter().map(|&b| b as usize).sum::<usize>() == vals.len() && vals.len() <= 256
    };
    if !huffman_ok(tables.dc) || !huffman_ok(tables.ac) || tables.quant_zigzag.contains(&0) {
        return Err(CodecError::Encode(
            "invalid JPEG table specification".into(),
        ));
    }

    let mut out_ptr: *mut std::os::raw::c_uchar = ptr::null_mut();
    let mut out_len: std::os::raw::c_ulong = 0;
    // SAFETY: the structs are zero-initialised before jpeg_CreateCompress, as
    // libjpeg expects, live until jpeg_destroy_compress, and are not moved in
    // between. The table pointers jpeg_set_defaults allocates are checked
    // before they are written. Each scanline pointer addresses `width` samples
    // of `src`, which outlives the call. The output buffer libjpeg allocates is
    // copied, then released with the `free` that tj3Free calls.
    unsafe {
        let mut err = std::mem::MaybeUninit::<sys::jpeg_error_mgr>::zeroed();
        let mut cinfo = std::mem::MaybeUninit::<sys::jpeg_compress_struct>::zeroed();
        let c = cinfo.as_mut_ptr();
        (*c).err = sys::jpeg_std_error(err.as_mut_ptr());
        (*(*c).err).error_exit = Some(abort_on_libjpeg_error);
        sys::jpeg_CreateCompress(
            c,
            sys::JPEG_LIB_VERSION,
            std::mem::size_of::<sys::jpeg_compress_struct>(),
        );
        sys::jpeg_mem_dest(c, &mut out_ptr, &mut out_len);
        (*c).image_width = width as sys::JDIMENSION;
        (*c).image_height = height as sys::JDIMENSION;
        (*c).input_components = 1;
        (*c).in_color_space = sys::JCS_GRAYSCALE;
        sys::jpeg_set_defaults(c);
        (*c).optimize_coding = 0;
        (*c).restart_in_rows = restart_rows as std::os::raw::c_int;

        let quant = (*c).quant_tbl_ptrs[0];
        let dc = (*c).dc_huff_tbl_ptrs[0];
        let ac = (*c).ac_huff_tbl_ptrs[0];
        if quant.is_null() || dc.is_null() || ac.is_null() {
            sys::jpeg_destroy_compress(c);
            return Err(CodecError::Encode(
                "libjpeg allocated no default tables".into(),
            ));
        }
        for (k, &q) in tables.quant_zigzag.iter().enumerate() {
            (*quant).quantval[ZIGZAG_TO_NATURAL[k]] = q as u16;
        }
        for (table, (bits, vals)) in [(dc, tables.dc), (ac, tables.ac)] {
            let mut counts = [0u8; 17];
            counts[1..].copy_from_slice(bits);
            let mut symbols = [0u8; 256];
            symbols[..vals.len()].copy_from_slice(vals);
            (*table).bits = counts;
            (*table).huffval = symbols;
        }

        sys::jpeg_start_compress(c, 1);
        for row in src.chunks_exact(width) {
            let mut line = row.as_ptr() as sys::JSAMPROW;
            sys::jpeg_write_scanlines(c, &mut line, 1);
        }
        sys::jpeg_finish_compress(c);
        sys::jpeg_destroy_compress(c);

        if out_ptr.is_null() {
            return Err(CodecError::Encode("libjpeg produced no output".into()));
        }
        let stream = std::slice::from_raw_parts(out_ptr, out_len as usize).to_vec();
        sys::tj3Free(out_ptr.cast());
        Ok(stream)
    }
}

/// Decompress 8-bit JPEG data.
///
/// # Arguments
/// * `jpeg_data` - The JPEG compressed data
/// * `expected_width` - Expected image width (NPPBH from NITF image subheader)
/// * `expected_height` - Expected image height (NPPBV from NITF image subheader)
/// * `num_bands` - Expected number of output bands
///
/// # Returns
/// The decompressed pixel data at `expected_width × expected_height` dimensions,
/// with any libjpeg warning (see [`Decompressed`]). If the JPEG stream is smaller
/// than expected (partial edge block), the output is zero-padded to the expected
/// dimensions. Multi-band output is pixel-interleaved (RGBRGB...) in both cases.
///
/// # Edge block handling
///
/// JBP-2024.1 Section 5.12.1.8.3 (requirements JBP-2021.2-063 and JBP-2021.2-064)
/// requires that writers pad edge blocks to full NPPBH×NPPBV dimensions before
/// encoding. A conformant C3/M3 JPEG stream should therefore always have dimensions
/// equal to the declared block size.
///
/// However, some encoders write the JPEG stream at the actual edge dimensions
/// without padding — producing, for example, a 360×360 stream for a 512×512
/// block. This is technically non-conformant per JBP requirements 063/064, but
/// common enough in real-world files that a robust decoder must handle it.
///
/// JBP Section 5.12.3 also notes that pad pixel masks are "of limited use with
/// lossy compressed STI" since lossy compression does not preserve pad pixel values,
/// which may explain why some encoders skip padding for JPEG blocks.
///
/// When the JPEG stream is smaller than expected, we decompress at the stream's
/// native dimensions and zero-pad the result to the full block size. The caller
/// (`JpegNitfBlockDecoder::decode_block`) then crops to actual image dimensions.
#[cfg(any(test, feature = "nitf"))]
pub fn decompress_8bit(
    jpeg_data: &[u8],
    expected_width: usize,
    expected_height: usize,
    num_bands: usize,
) -> Result<Decompressed, CodecError> {
    // Skip leading 0xFF fill bytes to find the SOI marker (FF D8).
    // NITF files may pad JPEG streams with FF bytes for alignment.
    let jpeg_data = skip_to_soi(jpeg_data)?;

    let decompressor = TjDecompressor::new()?;

    let (width, height, _subsamp, _colorspace) = decompressor.get_header(jpeg_data)?;

    // JPEG stream must not exceed expected block dimensions — a larger stream
    // indicates a genuine format error, not an edge block.
    if width > expected_width || height > expected_height {
        return Err(CodecError::Decode(format!(
            "JPEG dimensions {}x{} exceed expected block size {}x{}",
            width, height, expected_width, expected_height
        )));
    }

    let Decompressed {
        pixels: decoded,
        warning,
    } = decompressor.decompress(jpeg_data, num_bands)?;

    // Conformant case: JPEG dimensions match the block size exactly.
    if width == expected_width && height == expected_height {
        return Ok(Decompressed {
            pixels: decoded,
            warning,
        });
    }

    // Non-conformant edge block: JPEG stream is smaller than the declared block
    // size (see doc comment above). TurboJPEG returns pixel-interleaved rows
    // (`TJPF_RGB` for 3 bands), so copy each decoded row into the top-left of a
    // zeroed block-size buffer with the same interleaved layout.
    let src_row = width * num_bands;
    let dst_row = expected_width * num_bands;
    let mut padded = vec![0u8; expected_height * dst_row];

    for (src, dst) in decoded
        .chunks_exact(src_row)
        .zip(padded.chunks_exact_mut(dst_row))
        .take(height)
    {
        dst[..src_row].copy_from_slice(src);
    }

    Ok(Decompressed {
        pixels: padded,
        warning,
    })
}

/// Compress 12-bit image data to JPEG format.
///
/// Note: 12-bit JPEG requires the libjpeg API (not TurboJPEG): libjpeg-turbo 3
/// provides it as the `jpeg12_*` entry points in the same `libjpeg` that
/// `osml-libjpeg-turbo-sys` links. This is a placeholder until the unfinished
/// `jpeg-12bit` feature is completed.
///
/// # Arguments
/// * `src` - Source pixel data (u16 values packed as bytes, little-endian)
/// * `width` - Image width in pixels
/// * `height` - Image height in pixels
/// * `quality` - JPEG quality (1-100)
///
/// # Returns
/// The compressed JPEG data.
#[allow(dead_code)] // Future work: 12-bit encode path (see `jpeg-12bit` feature).
pub fn compress_12bit(
    _src: &[u8],
    _width: usize,
    _height: usize,
    _quality: u8,
) -> Result<Vec<u8>, CodecError> {
    // 12-bit JPEG compression drives the libjpeg API with `data_precision = 12`
    // and `jpeg12_write_scanlines`. Not yet implemented.
    Err(CodecError::Unsupported(
        "12-bit JPEG compression is not yet implemented".into(),
    ))
}

/// Decompress 12-bit JPEG data.
///
/// 12-bit JPEG cannot go through the TurboJPEG API, which is 8-bit only. It
/// needs the libjpeg API's 12-bit entry points (`jpeg12_read_scanlines`), which
/// libjpeg-turbo 3 builds into the same `libjpeg` that `osml-libjpeg-turbo-sys`
/// links — no separately compiled library is needed.
///
/// # Arguments
/// * `jpeg_data` - The JPEG compressed data
/// * `expected_width` - Expected image width (for validation)
/// * `expected_height` - Expected image height (for validation)
///
/// # Returns
/// The decompressed pixel data (u16 values packed as bytes, little-endian).
///
/// # Requirements
/// - 1.3: Decode 12-bit monochrome JPEG blocks
///
/// # Note
/// This function currently returns an error: the `jpeg-12bit` feature is
/// unfinished, and the decode path below is not written yet.
#[cfg(any(test, feature = "nitf"))]
pub fn decompress_12bit(
    _jpeg_data: &[u8],
    _expected_width: usize,
    _expected_height: usize,
) -> Result<Vec<u8>, CodecError> {
    // To support 12-bit JPEG: jpeg_CreateDecompress + jpeg_mem_src +
    // jpeg_read_header (which sets data_precision = 12), jpeg_start_decompress,
    // then jpeg12_read_scanlines into J12SAMPLE rows instead of
    // jpeg_read_scanlines.
    Err(CodecError::Unsupported(
        "12-bit JPEG decompression is not yet implemented (the jpeg-12bit feature is \
         unfinished)"
            .into(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_compressor_creation() {
        let result = TjCompressor::new();
        assert!(result.is_ok());
    }

    #[test]
    fn test_decompressor_creation() {
        let result = TjDecompressor::new();
        assert!(result.is_ok());
    }

    #[test]
    fn test_grayscale_roundtrip() {
        // Create a simple 8x8 grayscale image
        let width = 8;
        let height = 8;
        let mut src = vec![0u8; width * height];
        for (i, val) in src.iter_mut().enumerate() {
            *val = (i * 4) as u8;
        }

        // Compress
        let jpeg_data = compress_8bit(&src, width, height, 1, 90).unwrap();
        assert!(!jpeg_data.is_empty());

        // Decompress
        let decoded = decompress_8bit(&jpeg_data, width, height, 1)
            .unwrap()
            .pixels;
        assert_eq!(decoded.len(), src.len());

        // JPEG is lossy, so we can't expect exact match, but values should be close
        for (orig, dec) in src.iter().zip(decoded.iter()) {
            assert!(
                (*orig as i32 - *dec as i32).abs() < 20,
                "Pixel difference too large: {} vs {}",
                orig,
                dec
            );
        }
    }

    #[test]
    fn test_rgb_roundtrip() {
        // Create a simple 8x8 RGB image
        let width = 8;
        let height = 8;
        let mut src = vec![0u8; width * height * 3];
        for i in 0..width * height {
            src[i * 3] = (i * 4) as u8; // R
            src[i * 3 + 1] = (i * 2) as u8; // G
            src[i * 3 + 2] = (i * 3) as u8; // B
        }

        // Compress
        let jpeg_data = compress_8bit(&src, width, height, 3, 90).unwrap();
        assert!(!jpeg_data.is_empty());

        // Decompress
        let decoded = decompress_8bit(&jpeg_data, width, height, 3)
            .unwrap()
            .pixels;
        assert_eq!(decoded.len(), src.len());
    }

    #[test]
    fn test_invalid_bands() {
        let src = vec![0u8; 64];
        let result = compress_8bit(&src, 8, 8, 4, 90);
        assert!(result.is_err());
    }

    #[test]
    fn test_12bit_compress_not_implemented() {
        let src = vec![0u8; 128]; // 8x8 * 2 bytes per pixel
        let result = compress_12bit(&src, 8, 8, 90);
        assert!(result.is_err());
    }

    #[test]
    fn test_12bit_decompress_not_implemented() {
        let result = decompress_12bit(&[], 8, 8);
        assert!(result.is_err());

        if let Err(CodecError::Unsupported(msg)) = result {
            assert!(msg.contains("12-bit"));
        }
    }

    /// The 12-bit entry points come from the same libjpeg as the 8-bit API, so
    /// `jpeg-12bit` needs no separately built library. Taking the addresses
    /// makes the linker resolve them.
    #[cfg(feature = "jpeg-12bit")]
    #[test]
    fn test_12bit_entry_points_link() {
        let entry_points = [
            sys::jpeg12_read_scanlines as usize,
            sys::jpeg12_write_scanlines as usize,
        ];
        assert!(entry_points.iter().all(|&p| p != 0));
    }

    #[test]
    fn test_partial_block_grayscale_pads_to_expected() {
        // Reproduce BUG_JPEG_DIMENSION_MISMATCH: a JPEG stream encoded at smaller
        // dimensions than the declared NITF block size (edge block scenario).
        let jpeg_w = 6;
        let jpeg_h = 6;
        let block_w = 8;
        let block_h = 8;

        let mut src = vec![0u8; jpeg_w * jpeg_h];
        for (i, px) in src.iter_mut().enumerate() {
            *px = (i * 7 % 256) as u8;
        }

        // Compress at the JPEG's native (smaller) dimensions
        let jpeg_data = compress_8bit(&src, jpeg_w, jpeg_h, 1, 95).unwrap();

        // Decompress expecting the larger block dimensions — this used to fail
        let decoded = decompress_8bit(&jpeg_data, block_w, block_h, 1)
            .unwrap()
            .pixels;
        assert_eq!(decoded.len(), block_w * block_h);

        // The top-left jpeg_w×jpeg_h region should contain the image data
        for row in 0..jpeg_h {
            for col in 0..jpeg_w {
                let dec = decoded[row * block_w + col] as i32;
                let orig = src[row * jpeg_w + col] as i32;
                assert!(
                    (dec - orig).abs() < 20,
                    "Pixel ({},{}) differs too much: {} vs {}",
                    row,
                    col,
                    dec,
                    orig
                );
            }
        }

        // The padding region should be zero
        for row in 0..block_h {
            for col in 0..block_w {
                if row >= jpeg_h || col >= jpeg_w {
                    assert_eq!(
                        decoded[row * block_w + col],
                        0,
                        "Padding pixel ({},{}) should be zero",
                        row,
                        col
                    );
                }
            }
        }
    }

    #[test]
    fn test_partial_block_rgb_pads_to_expected() {
        // A 3-band stream smaller than the block must come back pixel-interleaved
        // (RGBRGB...) at the block size, like a full-size stream: the decoded rows
        // in the top-left corner, zeros elsewhere. Each band carries a different
        // smooth gradient so a row or band taken from the wrong offset shows up.
        let jpeg_w = 16;
        let jpeg_h = 12;
        let block_w = 24;
        let block_h = 20;
        let num_bands = 3;

        let expected = |row: usize, col: usize, band: usize| -> i32 {
            match band {
                0 => (col * 14) as i32,
                1 => (row * 18) as i32,
                _ => 250 - ((row + col) * 7) as i32,
            }
        };

        let mut src = vec![0u8; jpeg_w * jpeg_h * num_bands];
        for row in 0..jpeg_h {
            for col in 0..jpeg_w {
                for band in 0..num_bands {
                    src[(row * jpeg_w + col) * num_bands + band] = expected(row, col, band) as u8;
                }
            }
        }

        let jpeg_data = compress_8bit(&src, jpeg_w, jpeg_h, num_bands, 95).unwrap();
        let decoded = decompress_8bit(&jpeg_data, block_w, block_h, num_bands)
            .unwrap()
            .pixels;
        assert_eq!(decoded.len(), block_w * block_h * num_bands);

        for row in 0..block_h {
            for col in 0..block_w {
                for band in 0..num_bands {
                    let dec = decoded[(row * block_w + col) * num_bands + band] as i32;
                    if row < jpeg_h && col < jpeg_w {
                        let want = expected(row, col, band);
                        assert!(
                            (dec - want).abs() <= 20,
                            "pixel ({row},{col}) band {band}: decoded {dec}, expected {want}"
                        );
                    } else {
                        assert_eq!(dec, 0, "pad pixel ({row},{col}) band {band} should be zero");
                    }
                }
            }
        }
    }

    #[test]
    fn test_jpeg_larger_than_expected_is_rejected() {
        // A JPEG stream larger than the expected block should still be an error
        let jpeg_w = 16;
        let jpeg_h = 16;
        let block_w = 8;
        let block_h = 8;

        let src = vec![128u8; jpeg_w * jpeg_h];
        let jpeg_data = compress_8bit(&src, jpeg_w, jpeg_h, 1, 90).unwrap();

        let result = decompress_8bit(&jpeg_data, block_w, block_h, 1);
        assert!(result.is_err());
    }

    #[test]
    fn test_skip_to_soi_no_padding() {
        let data = [0xFF, 0xD8, 0xFF, 0xE0];
        let result = skip_to_soi(&data).unwrap();
        assert_eq!(result.len(), 4);
        assert_eq!(result[0], 0xFF);
        assert_eq!(result[1], 0xD8);
    }

    #[test]
    fn test_skip_to_soi_with_padding() {
        // 4 FF padding bytes before SOI
        let data = [0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xD8, 0xFF, 0xE0];
        let result = skip_to_soi(&data).unwrap();
        assert_eq!(result.len(), 4); // FF D8 FF E0
        assert_eq!(result[0], 0xFF);
        assert_eq!(result[1], 0xD8);
    }

    #[test]
    fn test_skip_to_soi_no_soi_found() {
        let data = [0xFF, 0xFF, 0xFF, 0x00];
        let result = skip_to_soi(&data);
        assert!(result.is_err());
    }

    #[test]
    fn test_decompress_with_ff_padding() {
        // Simulate NITF-style FF padding before a valid JPEG stream
        let width = 8;
        let height = 8;
        let src = vec![128u8; width * height];
        let jpeg_data = compress_8bit(&src, width, height, 1, 90).unwrap();

        // Prepend FF padding (like NITF alignment)
        let mut padded = vec![0xFF; 6];
        padded.extend_from_slice(&jpeg_data);

        let decoded = decompress_8bit(&padded, width, height, 1).unwrap().pixels;
        assert_eq!(decoded.len(), width * height);
    }
    /// Encode a 32x32 grayscale gradient. TurboJPEG writes no restart markers,
    /// so the scan is a single entropy-coded segment (which is also the last).
    fn gradient_jpeg() -> Vec<u8> {
        let (width, height) = (32, 32);
        let src: Vec<u8> = (0..width * height).map(|i| (i % 251) as u8).collect();
        let jpeg = compress_8bit(&src, width, height, 1, 90).unwrap();
        assert_eq!(&jpeg[jpeg.len() - 2..], &[0xFF, 0xD9]);
        jpeg
    }

    /// Start of the entropy-coded data: the byte after the SOS segment.
    fn entropy_start(jpeg: &[u8]) -> usize {
        let sos = jpeg
            .windows(2)
            .position(|w| w == [0xFF, 0xDA])
            .expect("SOS marker");
        let len = u16::from_be_bytes([jpeg[sos + 2], jpeg[sos + 3]]) as usize;
        sos + 2 + len
    }

    #[test]
    fn test_clean_decode_has_no_warning() {
        let jpeg = gradient_jpeg();
        let decoded = decompress_8bit(&jpeg, 32, 32, 1).unwrap();
        assert_eq!(decoded.pixels.len(), 32 * 32);
        assert_eq!(decoded.warning, None);
    }

    /// An entropy-coded segment that ends early is a libjpeg *warning*: the
    /// decoder fills in the missing data and returns the whole image, as
    /// `djpeg` and GDAL do. It must not fail the decode.
    #[test]
    fn test_truncated_entropy_segment_decodes_with_warning() {
        let jpeg = gradient_jpeg();
        let start = entropy_start(&jpeg);
        let eoi = jpeg.len() - 2;
        assert!(eoi - start > 16, "entropy segment too short to truncate");

        // Keep the first quarter of the last entropy-coded segment, then EOI.
        let mut truncated = jpeg[..start + (eoi - start) / 4].to_vec();
        truncated.extend_from_slice(&[0xFF, 0xD9]);

        let decoded = decompress_8bit(&truncated, 32, 32, 1).unwrap();
        assert_eq!(decoded.pixels.len(), 32 * 32);
        let warning = decoded.warning.expect("truncation should raise a warning");
        assert!(
            warning.contains("premature end of data segment"),
            "unexpected warning: {warning}"
        );

        // The first block, decoded before the cut, is image data, not filler.
        let clean = decompress_8bit(&jpeg, 32, 32, 1).unwrap().pixels;
        assert_eq!(&decoded.pixels[..8], &clean[..8]);
    }

    /// The truncated stream from the test above, with `tail` inserted before EOI.
    fn truncated_then(tail: &[u8]) -> Vec<u8> {
        let jpeg = gradient_jpeg();
        let start = entropy_start(&jpeg);
        let eoi = jpeg.len() - 2;
        let mut stream = jpeg[..start + (eoi - start) / 4].to_vec();
        stream.extend_from_slice(tail);
        stream.extend_from_slice(&[0xFF, 0xD9]);
        stream
    }

    /// A fatal error after a warning in the same call still fails: TurboJPEG's
    /// warning flag stays set, so the error code alone would call it a warning.
    #[test]
    fn test_fatal_error_after_warning_still_fails() {
        // A DHT marker with a length too short to hold its own length field.
        let bad_length = truncated_then(&[0xFF, 0xC4, 0x00, 0x01]);
        let result = decompress_8bit(&bad_length, 32, 32, 1);
        assert!(
            matches!(&result, Err(CodecError::Decode(msg)) if msg.contains("Bogus marker length")),
            "expected a fatal decode error, got {result:?}"
        );

        // A second SOF inside the image.
        let jpeg = gradient_jpeg();
        let sof = jpeg.windows(2).position(|w| w == [0xFF, 0xC0]).unwrap();
        let sof_len = u16::from_be_bytes([jpeg[sof + 2], jpeg[sof + 3]]) as usize;
        let second_sof = truncated_then(&jpeg[sof..sof + 2 + sof_len]);
        let result = decompress_8bit(&second_sof, 32, 32, 1);
        assert!(
            matches!(result, Err(CodecError::Decode(_))),
            "expected a fatal decode error, got {result:?}"
        );
    }

    /// A header read that warns and then fails fatally is an error, not a
    /// header of -1 fields.
    #[test]
    fn test_header_fatal_error_after_warning_still_fails() {
        let jpeg = gradient_jpeg();
        let sof = jpeg.windows(2).position(|w| w == [0xFF, 0xC0]).unwrap();
        // Junk bytes before SOF (a warning), then SOF with height 0 (fatal).
        let mut stream = jpeg[..sof].to_vec();
        stream.extend_from_slice(&[0x00, 0x11, 0x22]);
        let mut sof_segment = jpeg[sof..].to_vec();
        sof_segment[5] = 0;
        sof_segment[6] = 0;
        stream.extend_from_slice(&sof_segment);

        let decompressor = TjDecompressor::new().unwrap();
        let result = decompressor.get_header(&stream);
        assert!(
            matches!(result, Err(CodecError::Decode(_))),
            "expected a header error, got {result:?}"
        );
        assert!(decompress_8bit(&stream, 32, 32, 1).is_err());
    }

    /// A fatal libjpeg error still fails the decode.
    #[test]
    fn test_fatal_decode_error_still_fails() {
        let jpeg = gradient_jpeg();
        // Drop everything after the header: no SOS, so no scan to decode.
        let sos = jpeg.windows(2).position(|w| w == [0xFF, 0xDA]).unwrap();
        let mut no_scan = jpeg[..sos].to_vec();
        no_scan.extend_from_slice(&[0xFF, 0xD9]);

        let result = decompress_8bit(&no_scan, 32, 32, 1);
        assert!(
            matches!(result, Err(CodecError::Decode(_))),
            "expected a decode error, got {result:?}"
        );
    }

    /// The marker segments of a stream up to its first scan header.
    #[cfg(feature = "nitf")]
    fn segments_before_scan(stream: &[u8]) -> Vec<(u8, Vec<u8>)> {
        let mut out = Vec::new();
        let mut pos = 2;
        loop {
            let marker = stream[pos + 1];
            let len = u16::from_be_bytes([stream[pos + 2], stream[pos + 3]]) as usize;
            out.push((marker, stream[pos + 4..pos + 2 + len].to_vec()));
            if marker == 0xDA {
                return out;
            }
            pos += 2 + len;
        }
    }

    #[cfg(feature = "nitf")]
    #[test]
    fn gray_stream_carries_the_given_tables() {
        use crate::jpeg::comrat::*;
        let (w, h) = (40, 24);
        // A smooth ramp (no wrap-around edges), which even Q1 keeps close.
        let src: Vec<u8> = (0..w * h)
            .map(|i| ((i % w) * 3 + (i / w) * 2) as u8)
            .collect();
        let mut errors = Vec::new();
        for (level, quant) in GRAY8_QUANT_TABLES.iter().enumerate() {
            let tables = GrayTables {
                quant_zigzag: quant,
                dc: (&GRAY8_DC_BITS, &GRAY8_DC_HUFFVAL),
                ac: (&GRAY8_AC_BITS, &GRAY8_AC_HUFFVAL),
            };
            let stream = compress_gray_8bit_with_tables(&src, w, h, &tables, 1).unwrap();
            let segments = segments_before_scan(&stream);
            let body = |m: u8| {
                segments
                    .iter()
                    .filter(|(marker, _)| *marker == m)
                    .map(|(_, b)| b.clone())
                    .collect::<Vec<_>>()
            };
            // One 8-bit table 0 in zig-zag order (T.81 B.2.4.1).
            let mut dqt = vec![0x00];
            dqt.extend_from_slice(quant);
            assert_eq!(body(0xDB), vec![dqt], "Q{}", level + 1);
            // DC table 0 and AC table 0 of Appendix B.
            let dht: Vec<u8> = body(0xC4).concat();
            let mut want = vec![0x00];
            want.extend_from_slice(&GRAY8_DC_BITS);
            want.extend_from_slice(&GRAY8_DC_HUFFVAL);
            want.push(0x10);
            want.extend_from_slice(&GRAY8_AC_BITS);
            want.extend_from_slice(&GRAY8_AC_HUFFVAL);
            assert_eq!(dht, want);
            // Baseline, one component, with a one-MCU-row restart interval.
            assert_eq!(body(0xC0)[0][5], 1);
            assert_eq!(body(0xDD), vec![vec![0, 5]]);

            let decoded = decompress_8bit(&stream, w, h, 1).unwrap().pixels;
            errors.push(
                src.iter()
                    .zip(&decoded)
                    .map(|(a, b)| a.abs_diff(*b))
                    .max()
                    .unwrap(),
            );
        }
        // Q5 has the highest fidelity, Q1 the most compression (Appendix A §40.1).
        assert!(
            errors[4] <= 4 && errors[0] <= 32,
            "errors Q1-Q5: {errors:?}"
        );
        assert!(errors[0] >= errors[4], "errors Q1-Q5: {errors:?}");
    }

    #[cfg(feature = "nitf")]
    #[test]
    fn gray_stream_rejects_bad_input() {
        use crate::jpeg::comrat::*;
        let tables = GrayTables {
            quant_zigzag: &GRAY8_QUANT_TABLES[0],
            dc: (&GRAY8_DC_BITS, &GRAY8_DC_HUFFVAL),
            ac: (&GRAY8_AC_BITS, &GRAY8_AC_HUFFVAL),
        };
        assert!(compress_gray_8bit_with_tables(&[0; 15], 4, 4, &tables, 0).is_err());
        assert!(compress_gray_8bit_with_tables(&[], 0, 0, &tables, 0).is_err());
        assert!(compress_gray_8bit_with_tables(&vec![0; 65501], 65501, 1, &tables, 0).is_err());
        let short = GrayTables {
            dc: (&GRAY8_DC_BITS, &GRAY8_DC_HUFFVAL[..11]),
            ..tables
        };
        assert!(compress_gray_8bit_with_tables(&[0; 16], 4, 4, &short, 0).is_err());
    }
}
