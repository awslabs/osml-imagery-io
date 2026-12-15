# Releasing

## How to Cut a Release

1. Update `[workspace.package] version` in the root `Cargo.toml`, and the `=X.Y.Z`
   pins on the workspace crates in `[workspace.dependencies]` to match. Every crate
   and the wheel take their version from it (`pyproject.toml` declares the version
   `dynamic`, so maturin reads it from the bindings crate). `Cargo.lock` is gitignored and regenerates on the next `cargo` invocation, so it
   is not part of the commit.
2. Commit the version bump.
3. Tag the commit with a `v` prefix and push the tag:
   ```bash
   git tag vX.Y.Z
   git push origin vX.Y.Z
   ```
4. Publish a GitHub Release for that tag:
   ```bash
   gh release create vX.Y.Z --title vX.Y.Z --notes-file <notes>
   ```

**Publishing the Release is what triggers the release workflow**
(`.github/workflows/release.yml`), which builds the wheels and publishes to PyPI.
Pushing the tag alone does nothing — the workflow is triggered by
`release: [published]`, not by a tag push. The same event also triggers the docs
workflow (`.github/workflows/docs.yml`), which deploys the Sphinx site to GitHub
Pages.

### Building wheels without publishing

To exercise the full wheel build without touching PyPI, dispatch the workflow
manually and leave `publish` unchecked (its default):

```bash
gh workflow run release.yml
```

Every build job runs and uploads its artifacts; only the `publish` job is skipped.
Dispatching with `publish: true` builds *and* publishes, which is the escape hatch
if a Release was published but the workflow needs re-running.

CI (`ci.yml`) builds a statically linked wheel per OS the same way the release does
and runs the Python suite against it, but only `release.yml` builds every release
platform, including the cross-compiled ones. `scripts/build-static-deps.sh` followed
by `scripts/build-wheel.sh` reproduces the release build locally for the host
platform (it needs `cargo install cargo-about --features cli --locked`), and
checks the result with `scripts/check-wheel-symbols.sh` and
`scripts/check-wheel-licenses.sh`.

The wheel carries the copyright notices and license texts of everything its extension
module bundles: the C libraries' texts in `THIRD_PARTY_LICENSES/` (with a README
recording each pinned version), and `THIRD_PARTY_LICENSES/RUST_CRATES.txt`, generated
at build time by `scripts/generate-third-party-licenses.sh` (cargo-about) because
`Cargo.lock` is not committed. `pyproject.toml`'s `license-files` puts them, with
`LICENSE` and `NOTICE`, in the wheel's `.dist-info/licenses/` and in the sdist.

## Publishing the Rust crates

The four published crates (`osml-openjpeg-sys`, `osml-libjpeg-turbo-sys`,
`osml-libtiff-sys`, then `osml-imagery-io`) share the workspace version with the
wheel and are released together; core pins each `-sys` crate at exactly that
version. `osml-imagery-io-py` is `publish = false`.

```bash
scripts/ci-check-packaging.sh          # package contents and dry-run publish order
cargo publish --workspace              # Cargo >= 1.90 publishes in dependency order
```

A crates.io publish cannot be undone, only yanked, so run the packaging check
first.

## What the Release Workflow Does

1. Compiles six C libraries from source (eight for the cross-compiled aarch64 Linux wheel, which also builds zlib and liblzma) as static libraries for each target platform, in
   dependency order: OpenJPEG, libjpeg-turbo, libdeflate, zstd, LERC, then libtiff.
   libtiff is built last because it links the four preceding it for JPEG, Deflate, Zstd,
   and LERC tile compression.
2. Builds abi3 wheels (Python 3.11+ stable ABI) for four platforms using `maturin`, with the C libraries linked statically through the `-sys` crates' `OSML_*_SYS_STATIC` switches, and checks each with `scripts/check-wheel-symbols.sh` and `scripts/check-wheel-licenses.sh`.
3. Builds an sdist (source distribution) as a fallback for platforms without pre-compiled wheels.
4. Installs each wheel on the oldest and newest supported Python (3.11 and 3.15) on every platform and runs `scripts/smoke-test-wheel.py` (import and decode).
5. Publishes all wheels and the sdist to PyPI via OIDC trusted publishing.

No API tokens are used. Authentication is handled by PyPI's OIDC trusted publisher mechanism.

## Supported Platforms

| Platform | Build runner | Target Triple |
|----------|--------------|---------------|
| Linux x86_64 | ubuntu-latest (manylinux_2_28) | x86_64-unknown-linux-gnu |
| Linux aarch64 | ubuntu-latest (manylinux_2_28, cross-compiled) | aarch64-unknown-linux-gnu |
| macOS x86_64 | macos-14 (cross-compiled) | x86_64-apple-darwin |
| macOS arm64 | macos-14 | aarch64-apple-darwin |

The smoke tests run natively on `ubuntu-24.04`, `ubuntu-24.04-arm`, `macos-14`, and
`macos-15-intel`. Windows is not supported yet.

## Supported Python Versions

The package supports every CPython version still maintained upstream (see
[devguide.python.org/versions](https://devguide.python.org/versions/)): currently
3.11 through 3.15. `requires-python`, the `pyproject.toml` classifiers, the CI test
matrix, and the README badge must agree; see `CONTRIBUTING.md` for the policy.

## PyPI Trusted Publisher Setup

This is a one-time manual configuration on [pypi.org](https://pypi.org):

1. Go to **Your projects** → **osml-imagery-io** → **Publishing**.
2. Add a new trusted publisher:
   - Owner: `awslabs`
   - Repository: `osml-imagery-io`
   - Workflow: `release.yml`
   - Environment: `release`
3. Save.

Until this is configured, the publish step will fail with an authentication error.

## Pinned C Library Versions

The release workflow pins specific versions of each native C library for reproducible builds. These are defined as environment variables at the top of `release.yml`, and the same pins appear in `scripts/build-static-deps.sh` (and, for the three codec libraries, `scripts/generate-ffi-bindings.sh`; for OpenJPEG, libjpeg-turbo, LERC, and libtiff, `scripts/build-shared-deps.sh`):

| Library | Version | Source |
|---------|---------|--------|
| OpenJPEG | 2.5.3 | [github.com/uclouvain/openjpeg](https://github.com/uclouvain/openjpeg) |
| libjpeg-turbo | 3.1.0 | [github.com/libjpeg-turbo/libjpeg-turbo](https://github.com/libjpeg-turbo/libjpeg-turbo) |
| libdeflate | 1.25 | [github.com/ebiggers/libdeflate](https://github.com/ebiggers/libdeflate) |
| zstd | 1.5.7 | [github.com/facebook/zstd](https://github.com/facebook/zstd) |
| LERC | 4.1.0 | [github.com/Esri/lerc](https://github.com/Esri/lerc) |
| libtiff | 4.7.0 | [download.osgeo.org/libtiff](https://download.osgeo.org/libtiff/) |

### Updating Library Versions

> **Note:** The Rust declarations for OpenJPEG, libjpeg-turbo, and libtiff are
> generated by bindgen from the pinned release's headers and committed in each
> `crates/osml-*-sys/src/lib.rs`; each `-sys` build script rejects a library
> outside the supported major and minimum minor version. See
> `docs/design/native-library-ffi.md` for the full procedure and background.

To bump a C library version:

1. Read the library's changelog for removed or changed declarations and new
   required dependencies. For libjpeg-turbo, check that the build still passes
   `-DWITH_JPEG8=1` (`JPEG_LIB_VERSION = 80`).
2. Update the version in `.github/workflows/release.yml`,
   `scripts/build-static-deps.sh`, and, where the library appears,
   `scripts/build-shared-deps.sh` and `scripts/generate-ffi-bindings.sh`. If the
   minimum supported version changes, also update `MIN_MINOR` (or the major) in the
   `-sys` crate's `build.rs` and README.
3. Rebuild the pinned libraries and regenerate the declarations:
   `scripts/build-static-deps.sh`, then `scripts/generate-ffi-bindings.sh all`.
   Review the diff of each `src/lib.rs` and adapt core's `ffi.rs` wrappers to any
   change in what they call.
4. Refresh the bundled license texts from the new release tarball: the `-sys`
   crate's `LICENSE-*` copies (and `README.ijg` for libjpeg-turbo), and the
   wheel's copies in `THIRD_PARTY_LICENSES/`, whose README table records the
   version. `scripts/check-wheel-licenses.sh` fails a wheel whose recorded
   version disagrees with the pins, so this step cannot be skipped silently.
5. Run the full test suite (`cargo test`, `maturin develop`, `pytest`), then
   `scripts/build-wheel.sh`, which runs `scripts/check-wheel-symbols.sh` and
   `scripts/check-wheel-licenses.sh`.
6. Exercise the release build with `gh workflow run release.yml` (no publish).
7. Commit the version bump together with the regenerated declarations and any
   wrapper changes.
