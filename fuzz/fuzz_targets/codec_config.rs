//! `CodecConfig::from_bytes` on an index-supplied token, then `decode_tile` with
//! the parsed configuration on the chunk bytes that follow it.
//!
//! Input: a little-endian `u16` token length, the token, the chunk bytes.
#![no_main]

use libfuzzer_sys::fuzz_target;
use osml_imagery_io::codec::{decode_tile, CodecConfig};

fuzz_target!(|data: &[u8]| {
    let Some((token, chunk)) = osml_imagery_io_fuzz::split_codec_input(data) else {
        return;
    };
    let Ok(config) = CodecConfig::from_bytes(token) else {
        return;
    };
    // A parsed token re-serializes to one that parses to the same configuration.
    let again = CodecConfig::from_bytes(&config.to_bytes()).expect("re-serialized token parses");
    assert_eq!(again, config);
    // The library allocates what a token declares; skip the claims that are only
    // out-of-memory reports (see `MAX_DECODE_BYTES`).
    if osml_imagery_io_fuzz::declared_decode_bytes(&config, chunk)
        .is_some_and(|n| n <= osml_imagery_io_fuzz::MAX_DECODE_BYTES)
    {
        let _ = decode_tile(&config, chunk);
    }
});
