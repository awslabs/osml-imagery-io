# Contributing Guidelines

Thank you for your interest in contributing to our project. Whether it's a bug report, new feature, correction, or additional
documentation, we greatly value feedback and contributions from our community.

Please read through this document before submitting any issues or pull requests to ensure we have all the necessary
information to effectively respond to your bug report or contribution.


## Reporting Bugs/Feature Requests

We welcome you to use the GitHub issue tracker to report bugs or suggest features.

When filing an issue, please check existing open, or recently closed, issues to make sure somebody else hasn't already
reported the issue. Please try to include as much information as you can. Details like these are incredibly useful:

* A reproducible test case or series of steps
* The version of our code being used
* Any modifications you've made relevant to the bug
* Anything unusual about your environment or deployment


## Contributing via Pull Requests
Contributions via pull requests are much appreciated. Before sending us a pull request, please ensure that:

1. You are working against the latest source on the *main* branch.
2. You check existing open, and recently merged, pull requests to make sure someone else hasn't addressed the problem already.
3. You open an issue to discuss any significant work - we would hate for your time to be wasted.

To send us a pull request, please:

1. Fork the repository.
2. Modify the source; please focus on the specific change you are contributing. If you also reformat all the code, it will be hard for us to focus on your change.
3. Ensure local tests pass.
4. Commit to your fork using clear commit messages.
5. Send us a pull request, answering any default questions in the pull request interface.
6. Pay attention to any automated CI failures reported in the pull request, and stay involved in the conversation.

GitHub provides additional document on [forking a repository](https://help.github.com/articles/fork-a-repo/) and
[creating a pull request](https://help.github.com/articles/creating-a-pull-request/).


## Development

### Setup

The conda environment provides Python, NumPy, maturin, pkg-config, and the native
codec libraries:

```bash
conda env create -f environment.yml
conda activate osml-imagery-io-dev
source scripts/setup-dev-env.sh   # library paths, and a check of the native library versions
maturin develop
pip install -e . --group dev      # outside conda: the whole dev group (pip >= 25.1)
```

The repository is a Cargo workspace. `crates/osml-imagery-io` is the published Rust
core (no Python), `crates/osml-imagery-io-py` the PyO3 bindings that maturin builds,
and `crates/osml-openjpeg-sys`, `crates/osml-libjpeg-turbo-sys`, and
`crates/osml-libtiff-sys` the raw declarations for the three C libraries. Local
builds link those libraries dynamically, found with pkg-config. Outside conda, install
the development packages for libtiff >= 4.7, OpenJPEG >= 2.5.3, and libjpeg-turbo >= 3.1;
`scripts/build-shared-deps.sh [PREFIX]` builds the pinned OpenJPEG, libjpeg-turbo,
LERC, and libtiff where the system's are too old. If a test binary fails with
`Library not loaded`, prefix the command with
`DYLD_LIBRARY_PATH="${CONDA_PREFIX}/lib"` (macOS) or set `LD_LIBRARY_PATH` (Linux).

### Checks

```bash
cargo test                                    # whole workspace
cargo test -p osml-imagery-io                 # core only, without libpython
pytest                                        # Python tests; `pytest -rs` lists skips
cargo clippy --all-targets -- -D warnings
ruff check .
cargo deny check && cargo machete
scripts/ci-feature-matrix.sh                  # minimal-feature builds
scripts/check-no-ambient-config.sh            # core reads no env vars, no global state
scripts/check-doc-examples.sh                 # no ```ignore doc examples in core
cargo test -p osml-imagery-io --doc           # core doc examples (part of `cargo test`)
cargo run -p osml-imagery-io --example read_blocks   # also ranged_source, write_cog, raw_tiles
scripts/generate-ffi-bindings.sh --check all  # committed -sys declarations are current
scripts/ci-check-packaging.sh                 # crate package contents, publish dry run
make html -C docs
```

CI (`.github/workflows/ci.yml`) runs these on Linux and macOS.

Doc examples on the core crate's public API run as doctests. Build their input in
memory (hidden `# ` lines: a `BufferedImageAssetProvider` written with
`create(ByteSink::memory(), …)` and read back with `open`), so the packaged crate's
tests need no file from `data/`. Use `no_run` only when running needs something
outside the process, such as a local path that is the point of the example. Gate an
example that needs a format on its feature (`# #[cfg(feature = "nitf")] { … # }`), and
prefer formats with no C library (NITF uncompressed, PNG, DTED). Private items get
`#[cfg(test)]` tests, not doc examples: doctests cannot reach them.

### Native library declarations

The `-sys` crates' `src/lib.rs` files are generated by bindgen from the pinned
releases' headers and committed; never edit them by hand. To add a C function that
core calls, add it to the allowlist in `scripts/generate-ffi-bindings.sh` and
regenerate (`scripts/build-static-deps.sh` once, then
`scripts/generate-ffi-bindings.sh all`). The script needs the pinned bindgen-cli
version and libclang. See
[Native Library FFI Design](docs/design/native-library-ffi.md).

### Benchmarks

- `cargo bench` runs the Criterion suite in `crates/osml-imagery-io/benches/`:
  `get_block` and `read_window` for every format, and NITF across every IMODE.
  Internal kernels (interleave, byte swap) are measured through these public calls
  rather than in separate micro-benchmarks.
- `pytest tests/benchmark/test_bench_block_copy.py` measures Python `get_block` /
  `set_block` and needs no test data. It uses only long-standing API, so the same file
  runs against an older wheel for before/after comparisons.
- `pytest -m benchmark` runs the remaining Python benchmarks, which need
  `data/benchmark/`.

### Fuzzing

`fuzz/` holds [cargo-fuzz](https://github.com/rust-fuzz/cargo-fuzz) targets for every
parser reachable through `open` and for `CodecConfig` tokens. It is its own workspace,
excluded from the root one, and needs a nightly toolchain:

```bash
cd fuzz
cargo run --release --bin seed_corpus
cargo +nightly fuzz build
cargo +nightly fuzz run open_nitf -- -max_total_time=30
```

Prefix with `DYLD_LIBRARY_PATH="${CONDA_PREFIX}/lib"` if a target cannot load the
codec libraries. A crash found by fuzzing is fixed with a regression test next to the
code it broke. See [fuzz/README.md](fuzz/README.md) for the targets and how to
reproduce a crash.

### Python support policy

The package supports every CPython version still maintained upstream, as listed at
[devguide.python.org/versions](https://devguide.python.org/versions/), and drops each
version when it reaches end of life. A newly released CPython joins the CI matrix when
`actions/setup-python` offers it; prereleases may run as non-blocking jobs. Supported
versions are currently 3.11 through 3.15 (3.11 reaches end of life in October 2027).

When the set changes, update together: `requires-python` and the classifiers in
`pyproject.toml`, the `test-python` matrix and minimum-versions job in
`.github/workflows/ci.yml`, the smoke-test matrix in `.github/workflows/release.yml`,
and the Python badge in `README.md`. The NumPy floor in `pyproject.toml` is the oldest
NumPy release with wheels for the oldest supported Python; CI's minimum-versions job
installs exactly the declared floors.


## Finding contributions to work on
Looking at the existing issues is a great way to find something to contribute on. As our projects, by default, use the default GitHub issue labels (enhancement/bug/duplicate/help wanted/invalid/question/wontfix), looking at any 'help wanted' issues is a great place to start.


## Code of Conduct
This project has adopted the [Amazon Open Source Code of Conduct](https://aws.github.io/code-of-conduct).
For more information see the [Code of Conduct FAQ](https://aws.github.io/code-of-conduct-faq) or contact
opensource-codeofconduct@amazon.com with any additional questions or comments.


## Security issue notifications
If you discover a potential security issue in this project we ask that you notify AWS/Amazon Security via our [vulnerability reporting page](http://aws.amazon.com/security/vulnerability-reporting/). Please do **not** create a public github issue.


## Licensing

See the [LICENSE](LICENSE) file for our project's licensing. We will ask you to confirm the licensing of your contribution.