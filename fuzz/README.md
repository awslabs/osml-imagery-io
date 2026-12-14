# Fuzz targets

[cargo-fuzz](https://github.com/rust-fuzz/cargo-fuzz) targets for every parser
`osml-imagery-io` exposes through `open`, and for the index-supplied codec token.
This crate is not published and is not a member of the root workspace: it needs a
nightly toolchain, and stable `cargo` commands at the root never build it.

| Target | Input | Exercises |
|---|---|---|
| `open_nitf`, `open_tiff`, `open_jpeg2000`, `open_jpeg`, `open_png`, `open_dted` | a file | `open` with the format forced, dataset and asset metadata, `has_block` / `get_block` on the first and last block at full and lowest resolution, a band subset, and `decode_tile` on up to four chunks of the image's `tile_index` |
| `codec_config` | `u16` LE token length, token, chunk bytes | `CodecConfig::from_bytes`, its `to_bytes` round trip, and `decode_tile` on the chunk |

Every target must return normally on every input. A panic, an abort, an
AddressSanitizer report, or running out of memory is a bug. The library allocates
whatever a header or token declares, so the targets skip decodes that declare more
than `MAX_DECODE_BYTES` (64 MiB; see `src/lib.rs`). Otherwise a well-formed header
for a huge image would be reported as an out-of-memory crash.

## Running

```bash
rustup toolchain install nightly
cargo install cargo-fuzz

cd fuzz
cargo run --release --bin seed_corpus          # writes corpus/<target>/
cargo +nightly fuzz build                       # every target, with AddressSanitizer
cargo +nightly fuzz run open_nitf -- -max_total_time=30 -timeout=10
```

The C codec libraries are linked dynamically, as in any local build. If a target
fails with `Library not loaded`, prefix the command with
`DYLD_LIBRARY_PATH="${CONDA_PREFIX}/lib"` (macOS) or set `LD_LIBRARY_PATH`.

`seed_corpus` copies `data/unit/` into the matching `open_*` corpus by sniffed
format. It also writes small synthetic files through `create`, one per format,
compression scheme, and NITF IMODE the writers support, because `data/unit/` has no
standalone JPEG or PNG. From every `open_*` seed's tile index it then derives
`codec_config` inputs. `corpus/`, `artifacts/`, `coverage/`, and `target/` are
not checked in.

## Reproducing and fixing a crash

```bash
cargo +nightly fuzz run <target> artifacts/<target>/crash-<hash>
```

Add the minimized input, or the smallest case it reduces to, as a regression test
next to the code it broke. Leave a short note there that fuzzing found it. Most
fixes so far were unchecked arithmetic on header fields, string slicing on
non-ASCII header bytes, and allocations sized from a header before the data was
validated.
