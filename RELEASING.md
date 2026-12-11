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

Note that no CI job builds the `static` feature that the release wheels use, so a
release-only compile error will not surface until this workflow runs.
`scripts/build-static-deps.sh` followed by `scripts/build-wheel.sh` reproduces the
same feature set locally for the host platform.

## What the Release Workflow Does

1. Compiles six C libraries from source as static libraries for each target platform, in
   dependency order: OpenJPEG, libjpeg-turbo, libdeflate, zstd, LERC, then libtiff.
   libtiff is built last because it links the four preceding it for JPEG, Deflate, Zstd,
   and LERC tile compression.
2. Builds abi3 wheels (Python 3.11+ stable ABI) for four platforms using `maturin`, with the C libraries linked statically through the `-sys` crates' `OSML_*_SYS_STATIC` switches.
3. Builds an sdist (source distribution) as a fallback for platforms without pre-compiled wheels.
4. Publishes all wheels and the sdist to PyPI via OIDC trusted publishing.

No API tokens are used. Authentication is handled by PyPI's OIDC trusted publisher mechanism.

## Supported Platforms

| Platform | Runner | Target Triple |
|----------|--------|---------------|
| Linux x86_64 | ubuntu-latest (manylinux_2_28) | x86_64-unknown-linux-gnu |
| Linux aarch64 | ubuntu-latest (manylinux_2_28 + QEMU) | aarch64-unknown-linux-gnu |
| macOS x86_64 | macos-13 | x86_64-apple-darwin |
| macOS arm64 | macos-14 | aarch64-apple-darwin |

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

The release workflow pins specific versions of each native C library for reproducible builds. These are defined as environment variables at the top of `release.yml`:

| Library | Version | Source |
|---------|---------|--------|
| OpenJPEG | 2.5.3 | [github.com/uclouvain/openjpeg](https://github.com/uclouvain/openjpeg) |
| libjpeg-turbo | 3.1.0 | [github.com/libjpeg-turbo/libjpeg-turbo](https://github.com/libjpeg-turbo/libjpeg-turbo) |
| libtiff | 4.7.0 | [download.osgeo.org/libtiff](https://download.osgeo.org/libtiff/) |

### Updating Library Versions

> **Warning:** Updating a C library version is not a simple dependency bump. These
> libraries are linked via hand-written FFI bindings (`src/*/sys.rs`). A version
> change can alter struct layouts, add or remove fields, or change ABI versions,
> causing silent memory corruption. See `docs/design/native-library-ffi.md` for the
> full procedure and background.

To bump a C library version:

1. Read the library's changelog for struct layout changes, ABI version bumps, or
   removed API functions.
2. Update the corresponding `env` variable in `.github/workflows/release.yml` (e.g.,
   `OPENJPEG_VERSION`, `LIBJPEG_TURBO_VERSION`, `LIBTIFF_VERSION`).
3. Update the matching package version in `environment.yml` so local development
   uses the same version.
4. Rebuild the conda environment: `conda env update -f environment.yml`.
5. Run the FFI struct verification procedure described in
   `docs/design/native-library-ffi.md` to confirm all `sizeof()` and `offsetof()`
   values match between C and Rust.
6. Fix any struct mismatches in `src/*/sys.rs` and update compile-time size assertions.
7. Run the full test suite (`cargo test`, `maturin develop`, `pytest`).
8. Test by pushing a tag to a fork or using `workflow_dispatch` if enabled.
9. Commit the version bump together with any FFI struct changes.

For libjpeg-turbo specifically, check `JPEG_LIB_VERSION` in the new version's
`jconfig.h` — this controls which fields exist in the compress/decompress structs.
See `docs/design/native-library-ffi.md` for details.
