# Third-party licenses

The `osml-imagery-io` Python wheel's extension module (`aws/osml/io/_io`) is a
single binary that contains, besides this project's own code (`LICENSE`,
`NOTICE`), the C libraries and Rust crates listed here. This directory carries
their copyright notices and license texts, and the wheel ships it in its
`.dist-info/licenses/` directory.

The crates published to crates.io do not bundle any C library and do not ship
this directory; each `osml-*-sys` crate carries the license of the library it
declares bindings for.

## C libraries

Each text is copied verbatim from the release tarball of the pinned version.
The *Pin* column names the variable that pins that version in
`scripts/build-static-deps.sh` and `.github/workflows/release.yml`;
`scripts/check-wheel-licenses.sh` fails a wheel whose recorded versions disagree
with those pins, or that lacks any file listed here.

| Library | Version | Pin | License | Files | Linked statically into |
| --- | --- | --- | --- | --- | --- |
| OpenJPEG | 2.5.3 | `OPENJPEG_VERSION` | BSD-2-Clause | `LICENSE-openjpeg` | every wheel |
| libjpeg-turbo | 3.1.0 | `LIBJPEG_TURBO_VERSION` | IJG AND BSD-3-Clause AND Zlib | `LICENSE-libjpeg-turbo.md`, `README.ijg` | every wheel |
| libtiff | 4.7.0 | `LIBTIFF_VERSION` | libtiff | `LICENSE-libtiff.md` | every wheel |
| LERC | 4.1.0 | `LERC_VERSION` | Apache-2.0 | `LICENSE-lerc`, `NOTICE-lerc` | every wheel |
| Zstandard | 1.5.7 | `ZSTD_VERSION` | BSD-3-Clause | `LICENSE-zstd` | every wheel |
| libdeflate | 1.25 | `LIBDEFLATE_VERSION` | MIT | `LICENSE-libdeflate` | every wheel |
| zlib | 1.3.1 | `ZLIB_VERSION` | Zlib | `LICENSE-zlib` | aarch64 Linux wheels |
| XZ Utils (liblzma) | 5.6.4 | `XZ_VERSION` | 0BSD | `COPYING-xz`, `COPYING.0BSD-xz` | aarch64 Linux wheels |

This software is based in part on the work of the Independent JPEG Group.

Notes:

- **Zstandard** is dual-licensed under BSD-3-Clause or GPL-2.0; the wheel uses
  it under BSD-3-Clause, the text shipped here.
- **XZ Utils:** only liblzma is linked, and it is under 0BSD (`COPYING-xz`
  describes which parts of the XZ Utils package carry which license; none of
  the GPL- or LGPL-licensed parts are built).
- **zlib and liblzma** are linked statically only into the cross-compiled
  aarch64 Linux wheel. The other wheels load the platform's copies, and a
  manylinux repair may vendor the build image's copies into the wheel's
  `.libs/` directory; both libraries are under the licenses above (liblzma
  releases before 5.6 placed it in the public domain). The texts ship in every
  wheel so that no wheel depends on how it was repaired.

## Rust crates

`RUST_CRATES.txt` lists every crate compiled into the extension module, grouped
by license, with each license's full text. It is generated at wheel-build time
by `scripts/generate-third-party-licenses.sh` (with
[cargo-about](https://github.com/EmbarkStudios/cargo-about)) from the
dependency graph the build resolves, so it is not checked in. Crates offered
under a choice of licenses are listed under the first of their options that
the project's license policy allows. The Rust standard library, also compiled
into the module, is under `MIT OR Apache-2.0`
(Copyright (c) The Rust Project Contributors) and is used under Apache-2.0;
`RUST_CRATES.txt` says so in its header and carries that text.
