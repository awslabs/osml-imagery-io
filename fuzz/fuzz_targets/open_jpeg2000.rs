//! `open` with the format forced to `Format::Jpeg2000`, then metadata and `get_block`.
#![no_main]

use libfuzzer_sys::fuzz_target;
use osml_imagery_io::Format;

fuzz_target!(|data: &[u8]| osml_imagery_io_fuzz::exercise_open(Format::Jpeg2000, data));
