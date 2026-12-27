//! Safe Rust wrappers for OpenJPEG FFI.
//!
//! This module provides safe abstractions over the raw OpenJPEG FFI bindings,
//! handling memory management, error handling, and type conversions.
//!
//! These wrappers are used internally by the `OpenJpegCodec` implementation.

use std::ffi::CStr;
use std::os::raw::{c_char, c_int, c_void};
use std::ptr;
use std::ptr::NonNull;
use std::sync::Mutex;

use crate::error::CodecError;
use crate::owned_buffer::OwnedBuffer;

use osml_openjpeg_sys::{
    self as sys, opj_codec_t, opj_cparameters_t, opj_dparameters_t, opj_image_cmptparm_t,
    opj_image_t, opj_stream_t, OPJ_CLRSPC_GRAY, OPJ_CLRSPC_SRGB, OPJ_CLRSPC_UNSPECIFIED,
    OPJ_CODEC_J2K, OPJ_FALSE, OPJ_TRUE,
};

/// Size of OpenJPEG's internal stream buffer (1 MiB, the library default).
pub(super) const STREAM_BUFFER_SIZE: usize = sys::OPJ_J2K_STREAM_CHUNK_SIZE as usize;

// =============================================================================
// Message Handler
// =============================================================================

/// The last error and warning OpenJPEG reported for one codec.
///
/// Boxed and owned by its [`OjpCodec`]; the codec's message handlers receive a
/// pointer to it as their `client_data`, so concurrent codecs never see each
/// other's messages. A `Mutex`, because OpenJPEG may report from its worker
/// threads when the codec is multi-threaded.
#[derive(Default)]
struct Messages {
    error: Mutex<Option<String>>,
    warning: Mutex<Option<String>>,
}

impl Messages {
    fn store(slot: &Mutex<Option<String>>, msg: *const c_char) {
        if msg.is_null() {
            return;
        }
        // SAFETY: OpenJPEG passes a NUL-terminated message.
        if let Ok(s) = unsafe { CStr::from_ptr(msg) }.to_str() {
            if let Ok(mut guard) = slot.lock() {
                *guard = Some(s.trim().to_string());
            }
        }
    }

    fn take(slot: &Mutex<Option<String>>) -> Option<String> {
        slot.lock().ok().and_then(|mut guard| guard.take())
    }
}

/// Callback for OpenJPEG error messages. `client_data` is the codec's [`Messages`].
unsafe extern "C" fn error_callback(msg: *const c_char, client_data: *mut c_void) {
    if let Some(messages) = (client_data as *const Messages).as_ref() {
        Messages::store(&messages.error, msg);
    }
}

/// Callback for OpenJPEG warning messages. `client_data` is the codec's [`Messages`].
unsafe extern "C" fn warning_callback(msg: *const c_char, client_data: *mut c_void) {
    if let Some(messages) = (client_data as *const Messages).as_ref() {
        Messages::store(&messages.warning, msg);
    }
}

/// Callback for OpenJPEG info messages (ignored)
unsafe extern "C" fn info_callback(_msg: *const c_char, _client_data: *mut c_void) {
    // Info messages are ignored
}

// =============================================================================
// Memory Stream Adapters
// =============================================================================

/// User data for memory read stream
struct MemoryReadStreamData {
    data: *const u8,
    len: usize,
    pos: usize,
}

/// Read callback for memory stream
unsafe extern "C" fn memory_read_callback(
    p_buffer: *mut c_void,
    p_nb_bytes: usize,
    p_user_data: *mut c_void,
) -> usize {
    if p_user_data.is_null() || p_buffer.is_null() {
        return usize::MAX; // Error indicator
    }

    let stream_data = &mut *(p_user_data as *mut MemoryReadStreamData);
    let remaining = stream_data.len.saturating_sub(stream_data.pos);
    let to_read = p_nb_bytes.min(remaining);

    if to_read == 0 {
        return usize::MAX; // EOF
    }

    ptr::copy_nonoverlapping(
        stream_data.data.add(stream_data.pos),
        p_buffer as *mut u8,
        to_read,
    );
    stream_data.pos += to_read;

    to_read
}

/// Skip callback for memory stream
unsafe extern "C" fn memory_skip_callback(p_nb_bytes: i64, p_user_data: *mut c_void) -> i64 {
    if p_user_data.is_null() {
        return -1;
    }

    let stream_data = &mut *(p_user_data as *mut MemoryReadStreamData);

    if p_nb_bytes < 0 {
        // Backward skip
        let skip = (-p_nb_bytes) as usize;
        if skip > stream_data.pos {
            stream_data.pos = 0;
        } else {
            stream_data.pos -= skip;
        }
    } else {
        // Forward skip
        let skip = p_nb_bytes as usize;
        let new_pos = stream_data.pos.saturating_add(skip);
        stream_data.pos = new_pos.min(stream_data.len);
    }

    p_nb_bytes
}

/// Seek callback for memory stream
unsafe extern "C" fn memory_seek_callback(p_nb_bytes: i64, p_user_data: *mut c_void) -> c_int {
    if p_user_data.is_null() || p_nb_bytes < 0 {
        return OPJ_FALSE;
    }

    let stream_data = &mut *(p_user_data as *mut MemoryReadStreamData);
    let new_pos = p_nb_bytes as usize;

    if new_pos > stream_data.len {
        return OPJ_FALSE;
    }

    stream_data.pos = new_pos;
    OPJ_TRUE
}

/// Free callback for memory read stream
unsafe extern "C" fn memory_read_free_callback(p_user_data: *mut c_void) {
    if !p_user_data.is_null() {
        drop(Box::from_raw(p_user_data as *mut MemoryReadStreamData));
    }
}

// -----------------------------------------------------------------------------
// OwnedBuffer-backed read stream (Remote-capable)
//
// These callbacks mirror the resident `MemoryReadStreamData` ones but pull bytes
// from an `OwnedBuffer` that may be `Remote`. OpenJPEG drives its own
// seeks/reads through these, so for a tiled codestream it materializes only the
// ranges it actually touches — never the whole file — with no reliance on parsed
// tile-part metadata. When the buffer is resident (`Mapped`/`Heap`) the read
// takes a zero-copy fast path.
// -----------------------------------------------------------------------------

/// User data for an [`OwnedBuffer`]-backed read stream.
struct BufferReadStreamData {
    buffer: OwnedBuffer,
    len: usize,
    pos: usize,
}

/// Read callback for an [`OwnedBuffer`]-backed stream.
unsafe extern "C" fn buffer_read_callback(
    p_buffer: *mut c_void,
    p_nb_bytes: usize,
    p_user_data: *mut c_void,
) -> usize {
    if p_user_data.is_null() || p_buffer.is_null() {
        return usize::MAX; // Error indicator
    }

    let stream_data = &mut *(p_user_data as *mut BufferReadStreamData);
    let remaining = stream_data.len.saturating_sub(stream_data.pos);
    let to_read = p_nb_bytes.min(remaining);

    if to_read == 0 {
        return usize::MAX; // EOF
    }

    // Fast path: resident bytes.
    if let Some(bytes) = stream_data.buffer.resident_bytes() {
        ptr::copy_nonoverlapping(
            bytes.as_ptr().add(stream_data.pos),
            p_buffer as *mut u8,
            to_read,
        );
        stream_data.pos += to_read;
        return to_read;
    }

    // Remote: fetch the requested range on demand.
    match stream_data.buffer.read_range(stream_data.pos, to_read) {
        Ok(data) => {
            ptr::copy_nonoverlapping(data.as_ptr(), p_buffer as *mut u8, data.len());
            stream_data.pos += data.len();
            data.len()
        }
        Err(_) => usize::MAX,
    }
}

/// Skip callback for an [`OwnedBuffer`]-backed stream.
unsafe extern "C" fn buffer_skip_callback(p_nb_bytes: i64, p_user_data: *mut c_void) -> i64 {
    if p_user_data.is_null() {
        return -1;
    }

    let stream_data = &mut *(p_user_data as *mut BufferReadStreamData);

    if p_nb_bytes < 0 {
        let skip = (-p_nb_bytes) as usize;
        if skip > stream_data.pos {
            stream_data.pos = 0;
        } else {
            stream_data.pos -= skip;
        }
    } else {
        let skip = p_nb_bytes as usize;
        let new_pos = stream_data.pos.saturating_add(skip);
        stream_data.pos = new_pos.min(stream_data.len);
    }

    p_nb_bytes
}

/// Seek callback for an [`OwnedBuffer`]-backed stream.
unsafe extern "C" fn buffer_seek_callback(p_nb_bytes: i64, p_user_data: *mut c_void) -> c_int {
    if p_user_data.is_null() || p_nb_bytes < 0 {
        return OPJ_FALSE;
    }

    let stream_data = &mut *(p_user_data as *mut BufferReadStreamData);
    let new_pos = p_nb_bytes as usize;

    if new_pos > stream_data.len {
        return OPJ_FALSE;
    }

    stream_data.pos = new_pos;
    OPJ_TRUE
}

/// Free callback for an [`OwnedBuffer`]-backed read stream.
unsafe extern "C" fn buffer_read_free_callback(p_user_data: *mut c_void) {
    if !p_user_data.is_null() {
        drop(Box::from_raw(p_user_data as *mut BufferReadStreamData));
    }
}

/// User data for memory write stream
struct MemoryWriteStreamData {
    buffer: Vec<u8>,
    pos: usize,
}

/// Write callback for memory stream
unsafe extern "C" fn memory_write_callback(
    p_buffer: *mut c_void,
    p_nb_bytes: usize,
    p_user_data: *mut c_void,
) -> usize {
    if p_user_data.is_null() || p_buffer.is_null() {
        return usize::MAX;
    }

    let stream_data = &mut *(p_user_data as *mut MemoryWriteStreamData);
    let src = std::slice::from_raw_parts(p_buffer as *const u8, p_nb_bytes);

    // Ensure buffer is large enough
    let required_len = stream_data.pos + p_nb_bytes;
    if required_len > stream_data.buffer.len() {
        stream_data.buffer.resize(required_len, 0);
    }

    // Copy data
    stream_data.buffer[stream_data.pos..stream_data.pos + p_nb_bytes].copy_from_slice(src);
    stream_data.pos += p_nb_bytes;

    p_nb_bytes
}

/// Skip callback for write stream
unsafe extern "C" fn memory_write_skip_callback(p_nb_bytes: i64, p_user_data: *mut c_void) -> i64 {
    if p_user_data.is_null() {
        return -1;
    }

    let stream_data = &mut *(p_user_data as *mut MemoryWriteStreamData);

    if p_nb_bytes < 0 {
        let skip = (-p_nb_bytes) as usize;
        if skip > stream_data.pos {
            stream_data.pos = 0;
        } else {
            stream_data.pos -= skip;
        }
    } else {
        let skip = p_nb_bytes as usize;
        stream_data.pos = stream_data.pos.saturating_add(skip);
        // Extend buffer if needed
        if stream_data.pos > stream_data.buffer.len() {
            stream_data.buffer.resize(stream_data.pos, 0);
        }
    }

    p_nb_bytes
}

/// Seek callback for write stream
unsafe extern "C" fn memory_write_seek_callback(
    p_nb_bytes: i64,
    p_user_data: *mut c_void,
) -> c_int {
    if p_user_data.is_null() || p_nb_bytes < 0 {
        return OPJ_FALSE;
    }

    let stream_data = &mut *(p_user_data as *mut MemoryWriteStreamData);
    let new_pos = p_nb_bytes as usize;

    // Extend buffer if needed
    if new_pos > stream_data.buffer.len() {
        stream_data.buffer.resize(new_pos, 0);
    }

    stream_data.pos = new_pos;
    OPJ_TRUE
}

/// Free callback for memory write stream (does not free - we extract the data)
unsafe extern "C" fn memory_write_free_callback(_p_user_data: *mut c_void) {
    // Don't free - the data will be extracted by finalize()
}

// =============================================================================
// Safe Wrapper Types
// =============================================================================

/// Safe wrapper for OpenJPEG codec handle.
pub struct OjpCodec {
    ptr: *mut opj_codec_t,
    /// This codec's last error and warning. OpenJPEG holds a pointer to it as
    /// handler `client_data`, so it stays boxed and outlives the codec.
    messages: Box<Messages>,
}

impl OjpCodec {
    /// Wrap a new codec handle, routing its messages to a per-codec slot.
    fn with_handlers(ptr: *mut opj_codec_t) -> Self {
        let messages = Box::<Messages>::default();
        let client_data = &*messages as *const Messages as *mut c_void;
        // SAFETY: `ptr` is a live codec. `messages` is heap-allocated and owned
        // by the returned codec, whose `Drop` destroys the handle before the
        // box is freed.
        unsafe {
            sys::opj_set_error_handler(ptr, Some(error_callback), client_data);
            sys::opj_set_warning_handler(ptr, Some(warning_callback), client_data);
            sys::opj_set_info_handler(ptr, Some(info_callback), ptr::null_mut());
        }
        Self { ptr, messages }
    }

    /// Get and clear this codec's last error message.
    fn take_last_error(&self) -> Option<String> {
        Messages::take(&self.messages.error)
    }

    /// Get and clear this codec's last warning message.
    #[allow(dead_code)]
    fn take_last_warning(&self) -> Option<String> {
        Messages::take(&self.messages.warning)
    }

    /// Create a new decompression codec.
    pub fn new_decompress() -> Result<Self, CodecError> {
        let ptr = unsafe { sys::opj_create_decompress(OPJ_CODEC_J2K) };
        if ptr.is_null() {
            return Err(CodecError::Decode(
                "Failed to create OpenJPEG decoder".into(),
            ));
        }

        Ok(Self::with_handlers(ptr))
    }

    /// Create a new compression codec.
    pub fn new_compress() -> Result<Self, CodecError> {
        let ptr = unsafe { sys::opj_create_compress(OPJ_CODEC_J2K) };
        if ptr.is_null() {
            return Err(CodecError::Encode(
                "Failed to create OpenJPEG encoder".into(),
            ));
        }

        Ok(Self::with_handlers(ptr))
    }

    /// Set the number of threads for encoding/decoding.
    pub fn set_threads(&self, num_threads: usize) -> Result<(), CodecError> {
        let result = unsafe { sys::opj_codec_set_threads(self.ptr, num_threads as c_int) };
        if result == OPJ_FALSE {
            return Err(CodecError::Decode("Failed to set thread count".into()));
        }
        Ok(())
    }

    /// Setup decoder with parameters.
    pub fn setup_decoder(&self, params: &mut opj_dparameters_t) -> Result<(), CodecError> {
        let result = unsafe { sys::opj_setup_decoder(self.ptr, params) };
        if result == OPJ_FALSE {
            let msg = self
                .take_last_error()
                .unwrap_or_else(|| "Unknown error".into());
            return Err(CodecError::Decode(format!(
                "Failed to setup decoder: {}",
                msg
            )));
        }
        Ok(())
    }

    /// Setup encoder with parameters and image.
    pub fn setup_encoder(
        &self,
        params: &mut opj_cparameters_t,
        image: &OjpImage,
    ) -> Result<(), CodecError> {
        let result = unsafe { sys::opj_setup_encoder(self.ptr, params, image.ptr.as_ptr()) };
        if result == OPJ_FALSE {
            let msg = self
                .take_last_error()
                .unwrap_or_else(|| "Unknown error".into());
            return Err(CodecError::Encode(format!(
                "Failed to setup encoder: {}",
                msg
            )));
        }
        Ok(())
    }

    /// Set extra encoder options.
    ///
    /// This must be called after `setup_encoder()` and before `start_compress()`.
    /// Supported options (OpenJPEG 2.4.0+):
    /// - `TLM=YES` - Write TLM (Tile-part Length Marker) segments
    /// - `PLT=YES` - Write PLT (Packet Length) marker segments
    ///
    /// # Arguments
    /// * `options` - Slice of option strings in "KEY=VALUE" format
    pub fn set_extra_options(&self, options: &[&str]) -> Result<(), CodecError> {
        use std::ffi::CString;

        // Convert options to CStrings
        let c_options: Vec<CString> = options
            .iter()
            .map(|s| CString::new(*s).expect("Option string contains null byte"))
            .collect();

        // Create array of pointers (null-terminated)
        let mut option_ptrs: Vec<*const c_char> = c_options.iter().map(|s| s.as_ptr()).collect();
        option_ptrs.push(ptr::null()); // Null terminator

        let result = unsafe { sys::opj_encoder_set_extra_options(self.ptr, option_ptrs.as_ptr()) };

        if result == OPJ_FALSE {
            let msg = self
                .take_last_error()
                .unwrap_or_else(|| "Unknown error".into());
            return Err(CodecError::Encode(format!(
                "Failed to set extra options: {}",
                msg
            )));
        }
        Ok(())
    }

    /// Read header from stream.
    pub fn read_header(&self, stream: &OjpStream) -> Result<OjpImage, CodecError> {
        let mut image_ptr: *mut opj_image_t = ptr::null_mut();
        let result = unsafe { sys::opj_read_header(stream.ptr, self.ptr, &mut image_ptr) };
        if result == OPJ_FALSE || image_ptr.is_null() {
            let msg = self
                .take_last_error()
                .unwrap_or_else(|| "Unknown error".into());
            return Err(CodecError::Decode(format!(
                "Failed to read header: {}",
                msg
            )));
        }
        // Safety: we just checked image_ptr is non-null above
        Ok(OjpImage {
            ptr: unsafe { NonNull::new_unchecked(image_ptr) },
        })
    }

    /// Set decoded resolution factor.
    pub fn set_decoded_resolution_factor(&self, factor: u32) -> Result<(), CodecError> {
        let result = unsafe { sys::opj_set_decoded_resolution_factor(self.ptr, factor) };
        if result == OPJ_FALSE {
            let msg = self
                .take_last_error()
                .unwrap_or_else(|| "Unknown error".into());
            return Err(CodecError::Decode(format!(
                "Failed to set resolution factor: {}",
                msg
            )));
        }
        Ok(())
    }

    /// Start compression.
    pub fn start_compress(&self, image: &OjpImage, stream: &OjpStream) -> Result<(), CodecError> {
        let result = unsafe { sys::opj_start_compress(self.ptr, image.ptr.as_ptr(), stream.ptr) };
        if result == OPJ_FALSE {
            let msg = self
                .take_last_error()
                .unwrap_or_else(|| "Unknown error".into());
            return Err(CodecError::Encode(format!(
                "Failed to start compress: {}",
                msg
            )));
        }
        Ok(())
    }

    /// Encode image.
    ///
    /// Whole-image encode entry point. The NITF C8/CD block-encode path uses
    /// the tile-based `encode_tile`/`start_compress` flow instead; this method
    /// is retained for the standalone whole-image encode API.
    #[allow(dead_code)]
    pub fn encode(&self, stream: &OjpStream) -> Result<(), CodecError> {
        let result = unsafe { sys::opj_encode(self.ptr, stream.ptr) };
        if result == OPJ_FALSE {
            let msg = self
                .take_last_error()
                .unwrap_or_else(|| "Unknown error".into());
            return Err(CodecError::Encode(format!("Failed to encode: {}", msg)));
        }
        Ok(())
    }

    /// End compression.
    pub fn end_compress(&self, stream: &OjpStream) -> Result<(), CodecError> {
        let result = unsafe { sys::opj_end_compress(self.ptr, stream.ptr) };
        if result == OPJ_FALSE {
            let msg = self
                .take_last_error()
                .unwrap_or_else(|| "Unknown error".into());
            return Err(CodecError::Encode(format!(
                "Failed to end compress: {}",
                msg
            )));
        }
        Ok(())
    }

    /// Write a tile.
    pub fn write_tile(
        &self,
        tile_index: u32,
        data: &[u8],
        stream: &OjpStream,
    ) -> Result<(), CodecError> {
        let result = unsafe {
            sys::opj_write_tile(
                self.ptr,
                tile_index,
                data.as_ptr() as *mut u8,
                data.len() as u32,
                stream.ptr,
            )
        };
        if result == OPJ_FALSE {
            let msg = self
                .take_last_error()
                .unwrap_or_else(|| "Unknown error".into());
            return Err(CodecError::Encode(format!(
                "Failed to write tile {}: {}",
                tile_index, msg
            )));
        }
        Ok(())
    }

    /// Decode a specific tile from the codestream.
    ///
    /// This decodes only the specified tile, not the entire image.
    /// The decoded data is written into the image's component buffers.
    ///
    /// # Arguments
    /// * `stream` - The input stream containing the codestream
    /// * `image` - The image to decode into (must have been created from read_header)
    /// * `tile_index` - The index of the tile to decode (row-major order)
    pub fn get_decoded_tile(
        &self,
        stream: &OjpStream,
        image: &OjpImage,
        tile_index: u32,
    ) -> Result<(), CodecError> {
        let result = unsafe {
            sys::opj_get_decoded_tile(self.ptr, stream.ptr, image.ptr.as_ptr(), tile_index)
        };
        if result == OPJ_FALSE {
            let msg = self
                .take_last_error()
                .unwrap_or_else(|| "Unknown error".into());
            return Err(CodecError::Decode(format!(
                "Failed to decode tile {}: {}",
                tile_index, msg
            )));
        }
        Ok(())
    }
}

impl Drop for OjpCodec {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            unsafe {
                sys::opj_destroy_codec(self.ptr);
            }
        }
    }
}

// Safety: OpenJPEG codec can be sent between threads
unsafe impl Send for OjpCodec {}

/// Safe wrapper for OpenJPEG stream handle.
pub struct OjpStream {
    ptr: *mut opj_stream_t,
    /// Keep the user data alive
    _user_data: Option<Box<dyn std::any::Any>>,
}

impl OjpStream {
    /// Create a memory read stream from a byte slice.
    ///
    /// # Safety
    /// The returned stream holds a pointer to the data. The caller must ensure
    /// the data outlives the stream.
    pub fn from_memory_read(data: &[u8]) -> Result<Self, CodecError> {
        let ptr = unsafe { sys::opj_stream_create(STREAM_BUFFER_SIZE, OPJ_TRUE) };
        if ptr.is_null() {
            return Err(CodecError::Decode("Failed to create read stream".into()));
        }

        // Create user data
        let user_data = Box::new(MemoryReadStreamData {
            data: data.as_ptr(),
            len: data.len(),
            pos: 0,
        });
        let user_data_ptr = Box::into_raw(user_data);

        unsafe {
            sys::opj_stream_set_read_function(ptr, Some(memory_read_callback));
            sys::opj_stream_set_skip_function(ptr, Some(memory_skip_callback));
            sys::opj_stream_set_seek_function(ptr, Some(memory_seek_callback));
            sys::opj_stream_set_user_data(
                ptr,
                user_data_ptr as *mut c_void,
                Some(memory_read_free_callback),
            );
            sys::opj_stream_set_user_data_length(ptr, data.len() as u64);
        }

        Ok(Self {
            ptr,
            _user_data: None, // User data is managed by OpenJPEG via free callback
        })
    }

    /// Create a read stream over an [`OwnedBuffer`] (which may be `Remote`).
    ///
    /// OpenJPEG drives all reads through the buffer-backed callbacks, fetching
    /// byte ranges on demand for a `Remote` source (and taking a zero-copy path
    /// for a resident one). The `OwnedBuffer` is cheap to clone (refcount), so
    /// the stream owns its own handle for its whole lifetime.
    pub fn from_owned_buffer(buffer: OwnedBuffer) -> Result<Self, CodecError> {
        let ptr = unsafe { sys::opj_stream_create(STREAM_BUFFER_SIZE, OPJ_TRUE) };
        if ptr.is_null() {
            return Err(CodecError::Decode("Failed to create read stream".into()));
        }

        let len = buffer.len();
        let user_data = Box::new(BufferReadStreamData {
            buffer,
            len,
            pos: 0,
        });
        let user_data_ptr = Box::into_raw(user_data);

        unsafe {
            sys::opj_stream_set_read_function(ptr, Some(buffer_read_callback));
            sys::opj_stream_set_skip_function(ptr, Some(buffer_skip_callback));
            sys::opj_stream_set_seek_function(ptr, Some(buffer_seek_callback));
            sys::opj_stream_set_user_data(
                ptr,
                user_data_ptr as *mut c_void,
                Some(buffer_read_free_callback),
            );
            sys::opj_stream_set_user_data_length(ptr, len as u64);
        }

        Ok(Self {
            ptr,
            _user_data: None, // Managed by OpenJPEG via the free callback
        })
    }

    /// Create a memory write stream.
    pub fn new_memory_write() -> Result<Self, CodecError> {
        let ptr = unsafe { sys::opj_stream_create(STREAM_BUFFER_SIZE, OPJ_FALSE) };
        if ptr.is_null() {
            return Err(CodecError::Encode("Failed to create write stream".into()));
        }

        // Create user data
        let user_data = Box::new(MemoryWriteStreamData {
            buffer: Vec::with_capacity(1024 * 1024), // 1MB initial capacity
            pos: 0,
        });
        let user_data_ptr = Box::into_raw(user_data);

        unsafe {
            sys::opj_stream_set_write_function(ptr, Some(memory_write_callback));
            sys::opj_stream_set_skip_function(ptr, Some(memory_write_skip_callback));
            sys::opj_stream_set_seek_function(ptr, Some(memory_write_seek_callback));
            sys::opj_stream_set_user_data(
                ptr,
                user_data_ptr as *mut c_void,
                Some(memory_write_free_callback),
            );
        }

        Ok(Self {
            ptr,
            _user_data: Some(unsafe { Box::from_raw(user_data_ptr) }),
        })
    }

    /// Extract the written data from a write stream.
    ///
    /// This consumes the stream and returns the written bytes.
    pub fn finalize_write(mut self) -> Result<Vec<u8>, CodecError> {
        if let Some(user_data) = self._user_data.take() {
            if let Ok(stream_data) = user_data.downcast::<MemoryWriteStreamData>() {
                let mut buffer = stream_data.buffer;
                // Truncate to actual written length
                buffer.truncate(stream_data.pos);
                return Ok(buffer);
            }
        }
        Err(CodecError::Encode("Failed to extract written data".into()))
    }
}

impl Drop for OjpStream {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            unsafe {
                sys::opj_stream_destroy(self.ptr);
            }
        }
    }
}

// Safety: OpenJPEG stream can be sent between threads
unsafe impl Send for OjpStream {}

/// Safe wrapper for OpenJPEG image handle.
pub struct OjpImage {
    ptr: NonNull<opj_image_t>,
}

impl OjpImage {
    /// Create a new image for encoding.
    ///
    /// Whole-image constructor. The NITF block-encode path uses `new_tile`;
    /// this and [`OjpImage::set_component_data`] back the whole-image encode API.
    #[allow(dead_code)]
    pub fn new(
        width: u32,
        height: u32,
        num_components: u32,
        bits_per_component: u8,
        is_signed: bool,
    ) -> Result<Self, CodecError> {
        let mut cmptparms: Vec<opj_image_cmptparm_t> = (0..num_components)
            .map(|_| opj_image_cmptparm_t {
                dx: 1,
                dy: 1,
                w: width,
                h: height,
                x0: 0,
                y0: 0,
                prec: bits_per_component as u32,
                bpp: bits_per_component as u32,
                sgnd: if is_signed { 1 } else { 0 },
            })
            .collect();

        let color_space = match num_components {
            1 => OPJ_CLRSPC_GRAY,
            3 => OPJ_CLRSPC_SRGB,
            _ => OPJ_CLRSPC_UNSPECIFIED,
        };

        let raw_ptr =
            unsafe { sys::opj_image_create(num_components, cmptparms.as_mut_ptr(), color_space) };

        let ptr = NonNull::new(raw_ptr)
            .ok_or_else(|| CodecError::Encode("Failed to create image".into()))?;

        // Set image dimensions
        unsafe {
            let p = ptr.as_ptr();
            (*p).x0 = 0;
            (*p).y0 = 0;
            (*p).x1 = width;
            (*p).y1 = height;
        }

        Ok(Self { ptr })
    }

    /// Create a new image for tile-based encoding.
    pub fn new_tile(
        width: u32,
        height: u32,
        num_components: u32,
        bits_per_component: u8,
        is_signed: bool,
    ) -> Result<Self, CodecError> {
        let mut cmptparms: Vec<opj_image_cmptparm_t> = (0..num_components)
            .map(|_| opj_image_cmptparm_t {
                dx: 1,
                dy: 1,
                w: width,
                h: height,
                x0: 0,
                y0: 0,
                prec: bits_per_component as u32,
                bpp: bits_per_component as u32,
                sgnd: if is_signed { 1 } else { 0 },
            })
            .collect();

        let color_space = match num_components {
            1 => OPJ_CLRSPC_GRAY,
            3 => OPJ_CLRSPC_SRGB,
            _ => OPJ_CLRSPC_UNSPECIFIED,
        };

        let raw_ptr = unsafe {
            sys::opj_image_tile_create(num_components, cmptparms.as_mut_ptr(), color_space)
        };

        let ptr = NonNull::new(raw_ptr)
            .ok_or_else(|| CodecError::Encode("Failed to create tile image".into()))?;

        // Set image dimensions
        unsafe {
            let p = ptr.as_ptr();
            (*p).x0 = 0;
            (*p).y0 = 0;
            (*p).x1 = width;
            (*p).y1 = height;
        }

        Ok(Self { ptr })
    }

    /// Create an 8-bit unsigned image covering the reference-grid area
    /// `[x0, x1) x [y0, y1)` with one component per `(dx, dy)` sub-sampling
    /// entry, for tests that need non-zero origins or sub-sampled components.
    #[cfg(test)]
    pub fn new_with_geometry(
        (x0, y0): (u32, u32),
        (x1, y1): (u32, u32),
        subsampling: &[(u32, u32)],
    ) -> Result<Self, CodecError> {
        let mut cmptparms: Vec<opj_image_cmptparm_t> = subsampling
            .iter()
            .map(|&(dx, dy)| opj_image_cmptparm_t {
                dx,
                dy,
                w: x1.div_ceil(dx) - x0.div_ceil(dx),
                h: y1.div_ceil(dy) - y0.div_ceil(dy),
                x0: x0.div_ceil(dx),
                y0: y0.div_ceil(dy),
                prec: 8,
                bpp: 8,
                sgnd: 0,
            })
            .collect();
        let raw_ptr = unsafe {
            sys::opj_image_create(
                cmptparms.len() as u32,
                cmptparms.as_mut_ptr(),
                OPJ_CLRSPC_UNSPECIFIED,
            )
        };
        let ptr = NonNull::new(raw_ptr)
            .ok_or_else(|| CodecError::Encode("Failed to create image".into()))?;
        unsafe {
            let p = ptr.as_ptr();
            (*p).x0 = x0;
            (*p).y0 = y0;
            (*p).x1 = x1;
            (*p).y1 = y1;
        }
        Ok(Self { ptr })
    }

    /// Get image width.
    pub fn width(&self) -> u32 {
        unsafe {
            let p = self.ptr.as_ptr();
            (*p).x1 - (*p).x0
        }
    }

    /// Reference-grid origin `(x0, y0)` of the image area (after a tile decode,
    /// of the decoded tile).
    pub fn origin(&self) -> (u32, u32) {
        unsafe {
            let p = self.ptr.as_ptr();
            ((*p).x0, (*p).y0)
        }
    }

    /// Get image height.
    pub fn height(&self) -> u32 {
        unsafe {
            let p = self.ptr.as_ptr();
            (*p).y1 - (*p).y0
        }
    }

    /// Get number of components.
    pub fn num_components(&self) -> u32 {
        unsafe { (*self.ptr.as_ptr()).numcomps }
    }

    /// Get component info.
    pub fn component(&self, index: u32) -> Option<ComponentInfo> {
        if index >= self.num_components() {
            return None;
        }
        unsafe {
            let comp = &*(*self.ptr.as_ptr()).comps.add(index as usize);
            Some(ComponentInfo {
                width: comp.w,
                height: comp.h,
                precision: comp.prec as u8,
                is_signed: comp.sgnd != 0,
                dx: comp.dx,
                dy: comp.dy,
                x0: comp.x0,
                y0: comp.y0,
            })
        }
    }

    /// Get component data as a slice.
    pub fn component_data(&self, index: u32) -> Option<&[i32]> {
        if index >= self.num_components() {
            return None;
        }
        unsafe {
            let comp = &*(*self.ptr.as_ptr()).comps.add(index as usize);
            if comp.data.is_null() {
                return None;
            }
            let len = (comp.w * comp.h) as usize;
            Some(std::slice::from_raw_parts(comp.data, len))
        }
    }

    /// Set component data from a slice.
    ///
    /// Paired with [`OjpImage::new`] for the whole-image encode API (see note there).
    #[allow(dead_code)]
    pub fn set_component_data(&mut self, index: u32, data: &[i32]) -> Result<(), CodecError> {
        if index >= self.num_components() {
            return Err(CodecError::Encode(format!(
                "Component index {} out of range",
                index
            )));
        }
        unsafe {
            let comp = &mut *(*self.ptr.as_ptr()).comps.add(index as usize);
            let expected_len = (comp.w * comp.h) as usize;
            if data.len() != expected_len {
                return Err(CodecError::Encode(format!(
                    "Data length {} doesn't match component size {}",
                    data.len(),
                    expected_len
                )));
            }
            if comp.data.is_null() {
                comp.data = sys::opj_image_data_alloc(expected_len * std::mem::size_of::<i32>())
                    as *mut i32;
                if comp.data.is_null() {
                    return Err(CodecError::Encode(
                        "Failed to allocate component data".into(),
                    ));
                }
            }
            ptr::copy_nonoverlapping(data.as_ptr(), comp.data, expected_len);
        }
        Ok(())
    }
}

impl Drop for OjpImage {
    fn drop(&mut self) {
        unsafe {
            sys::opj_image_destroy(self.ptr.as_ptr());
        }
    }
}

// Safety: OpenJPEG image can be sent between threads
unsafe impl Send for OjpImage {}

/// Information about an image component.
#[derive(Debug, Clone)]
pub struct ComponentInfo {
    /// Component width
    pub width: u32,
    /// Component height
    pub height: u32,
    /// Precision (bits per sample)
    pub precision: u8,
    /// Whether the component is signed
    pub is_signed: bool,
    /// Horizontal sub-sampling factor (XRsiz)
    pub dx: u32,
    /// Vertical sub-sampling factor (YRsiz)
    pub dy: u32,
    /// Full-resolution component x origin, `ceil(image x0 / dx)`
    pub x0: u32,
    /// Full-resolution component y origin, `ceil(image y0 / dy)`
    pub y0: u32,
}

/// A lossless 1-band 8-bit codestream, for tests, whose image area [1, 6) x [1, 6)
/// is tiled from the image origin with 4x4 tiles and has 2 resolutions. At level 1
/// the image is `ceil(6/2) - ceil(1/2)` = 2 samples across and the second tile
/// row and column, `ceil(6/2) - ceil(5/2)` = 0 samples, are empty: OpenJPEG fails
/// to decode those tiles at that level.
#[cfg(test)]
pub(crate) fn encode_with_empty_reduced_tiles() -> Vec<u8> {
    encode_with_geometry((1, 1), (6, 6), (1, 1), (4, 4), &[(1, 1)], 2, |_, i, j| {
        (i * 40 + j * 7) as u8
    })
}

/// Losslessly encode an 8-bit image with arbitrary SIZ geometry, for tests: the
/// image area `[origin, end)`, a tile grid from `tile_origin` with `tile_size`
/// tiles, one component per `subsampling` entry, and `num_resolutions` levels.
/// `sample(component, i, j)` gives the value at absolute component coordinates.
#[cfg(test)]
pub(crate) fn encode_with_geometry(
    origin: (u32, u32),
    end: (u32, u32),
    tile_origin: (u32, u32),
    tile_size: (u32, u32),
    subsampling: &[(u32, u32)],
    num_resolutions: u32,
    sample: impl Fn(usize, u32, u32) -> u8,
) -> Vec<u8> {
    let mut image = OjpImage::new_with_geometry(origin, end, subsampling).unwrap();
    for (c, &(dx, dy)) in subsampling.iter().enumerate() {
        let data: Vec<i32> = (origin.1.div_ceil(dy)..end.1.div_ceil(dy))
            .flat_map(|j| {
                let sample = &sample;
                (origin.0.div_ceil(dx)..end.0.div_ceil(dx)).map(move |i| i32::from(sample(c, i, j)))
            })
            .collect();
        image.set_component_data(c as u32, &data).unwrap();
    }

    let mut params: osml_openjpeg_sys::opj_cparameters_t = unsafe { std::mem::zeroed() };
    unsafe { osml_openjpeg_sys::opj_set_default_encoder_parameters(&mut params) };
    params.tile_size_on = OPJ_TRUE;
    params.cp_tx0 = tile_origin.0 as c_int;
    params.cp_ty0 = tile_origin.1 as c_int;
    params.cp_tdx = tile_size.0 as c_int;
    params.cp_tdy = tile_size.1 as c_int;
    params.numresolution = num_resolutions as c_int;
    params.tcp_numlayers = 1;
    params.tcp_rates[0] = 0.0; // lossless
    params.cp_disto_alloc = 1;
    params.irreversible = 0;
    params.tcp_mct = 0;

    let codec = OjpCodec::new_compress().unwrap();
    codec.setup_encoder(&mut params, &image).unwrap();
    let stream = OjpStream::new_memory_write().unwrap();
    codec.start_compress(&image, &stream).unwrap();
    codec.encode(&stream).unwrap();
    codec.end_compress(&stream).unwrap();
    stream.finalize_write().unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// SOC plus a SIZ segment for an `x`×`y` image with `c` 8-bit components,
    /// and nothing after it.
    fn soc_siz(x: u32, y: u32, c: u16) -> Vec<u8> {
        let mut v = vec![0xFF, 0x4F, 0xFF, 0x51];
        v.extend_from_slice(&(38 + 3 * c).to_be_bytes());
        v.extend_from_slice(&0u16.to_be_bytes()); // Rsiz
        for n in [x, y, 0, 0, x.max(1), y.max(1), 0, 0] {
            v.extend_from_slice(&n.to_be_bytes());
        }
        v.extend_from_slice(&c.to_be_bytes());
        for _ in 0..c {
            v.extend_from_slice(&[7, 1, 1]);
        }
        v
    }

    /// A SIZ with no components, which OpenJPEG rejects while reading SIZ.
    const BAD_SIZ: &str = "Marker handler function failed to read the marker segment";
    /// A valid SIZ with nothing after it, which runs out of stream.
    const TRUNCATED: &str = "Stream too short";

    fn read_header_error(codestream: &[u8]) -> String {
        let codec = OjpCodec::new_decompress().unwrap();
        let mut params: opj_dparameters_t = unsafe { std::mem::zeroed() };
        unsafe { sys::opj_set_default_decoder_parameters(&mut params) };
        codec.setup_decoder(&mut params).unwrap();
        let stream = OjpStream::from_memory_read(codestream).unwrap();
        match codec.read_header(&stream) {
            Err(CodecError::Decode(msg)) => msg,
            Err(other) => panic!("expected a decode error, got {other:?}"),
            Ok(_) => panic!("expected a decode error, got a header"),
        }
    }

    #[test]
    fn test_openjpeg_message_reaches_codec_error() {
        assert!(read_header_error(&soc_siz(8, 8, 0)).contains(BAD_SIZ));
        assert!(read_header_error(&soc_siz(8, 8, 1)).contains(TRUNCATED));
    }

    #[test]
    fn test_messages_are_per_codec() {
        let failed = OjpCodec::new_decompress().unwrap();
        let other = OjpCodec::new_decompress().unwrap();
        let mut params: opj_dparameters_t = unsafe { std::mem::zeroed() };
        unsafe { sys::opj_set_default_decoder_parameters(&mut params) };
        failed.setup_decoder(&mut params).unwrap();
        let bad = soc_siz(8, 8, 0);
        let stream = OjpStream::from_memory_read(&bad).unwrap();
        // Fail a header read without consuming the message.
        let mut image: *mut opj_image_t = ptr::null_mut();
        let ok = unsafe { sys::opj_read_header(stream.ptr, failed.ptr, &mut image) };
        assert_eq!(ok, OPJ_FALSE);

        // Another codec on the same thread does not see it; the failed one does.
        assert_eq!(other.take_last_error(), None);
        assert!(failed.take_last_error().unwrap().contains(BAD_SIZ));
    }

    #[test]
    fn test_concurrent_decodes_do_not_mix_messages() {
        let bad = soc_siz(8, 8, 0);
        let truncated = soc_siz(8, 8, 1);
        std::thread::scope(|scope| {
            for t in 0..16 {
                let (input, expected) = if t % 2 == 0 {
                    (&bad, BAD_SIZ)
                } else {
                    (&truncated, TRUNCATED)
                };
                scope.spawn(move || {
                    for _ in 0..200 {
                        let msg = read_header_error(input);
                        assert!(msg.contains(expected), "thread {t}: {msg}");
                    }
                });
            }
        });
    }
}
