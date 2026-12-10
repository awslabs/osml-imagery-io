#!/usr/bin/env bash
set -euo pipefail

# Run the full benchmark suite and generate the results report.
#
# Prerequisites:
#   - maturin develop --release  (optimized build installed)
#   - AWS credentials available in the environment for S3 tests
#
# Source dimensions:
#   - local  — open datasets by path (mmap). Always runs.
#   - remote — drive the Remote OwnedBuffer range-read path via a seekable,
#              sized file-like handle (metadata/block-read) / byte-counting
#              file:// fsspec filesystem (index-gen). Runs OFFLINE — no S3 or
#              credentials needed — and records a bytes-fetched metric
#              quantifying the range-read reduction vs. the file size.
#   - s3     — TWO distinct things, both gated on OSML_IO_BENCHMARK_S3_BUCKET
#              (+ s3fs + AWS credentials); both skipped by --skip-s3:
#                * NATIVE s3 (metadata, index-gen, block-read): the Remote
#                  OwnedBuffer path over a REAL s3fs handle — IO.open(s3_handle)
#                  / OversightMLParser("s3://…") issuing HTTP range GETs, NO
#                  Zarr. This is the read path the remote range-read feature
#                  exists to enable; records bytes-fetched over the network.
#                * ZARR s3 (test_bench_zarr_read): tile reads through the
#                  MultiReferenceFileSystem/Zarr pipeline against S3.
#
# S3 setup: the bucket must mirror the local paths under OSML_IO_BENCHMARK_DATA,
# e.g.  aws s3 sync data/integration/ s3://my-bucket/benchmark-data/
# (see docs/performance.md).
#
# NOTE: native s3 benchmarks are SLOW by nature — each timed round is a full
# cold-start decode over the network, and a large J2K without TLM markers
# re-scans much of the file per round (read amplification is real, not a hang).
# Timed rounds default to 3 for s3 (vs 10 offline); override with
# OSML_IO_BENCHMARK_S3_ROUNDS=N.  Expect minutes per large-J2K ROI case.
#
# Usage:
#   scripts/run-benchmarks.sh                          # all benchmarks (local + remote + S3)
#   scripts/run-benchmarks.sh --skip-s3               # local + remote only, skip S3 tests
#   OSML_IO_BENCHMARK_S3_BUCKET=s3://... scripts/run-benchmarks.sh  # custom bucket

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
cd "$PROJECT_ROOT"

# Defaults
export OSML_IO_BENCHMARK_DATA="${OSML_IO_BENCHMARK_DATA:-data/integration}"

SKIP_S3=false
for arg in "$@"; do
    case "$arg" in
        --skip-s3) SKIP_S3=true ;;
        *) echo "Unknown argument: $arg"; exit 1 ;;
    esac
done

if [ "$SKIP_S3" = false ]; then
    export OSML_IO_BENCHMARK_S3_BUCKET="${OSML_IO_BENCHMARK_S3_BUCKET:-s3://rawimagery-parrised-devaccount/osml-imagery-io/}"
fi

echo "=== Benchmark Configuration ==="
echo "  Data dir:   $OSML_IO_BENCHMARK_DATA"
echo "  S3 bucket:  ${OSML_IO_BENCHMARK_S3_BUCKET:-<skipped>}"
echo "==============================="
echo ""

pytest -m benchmark --benchmark-autosave -v \
    tests/benchmark/test_bench_block_read.py \
    tests/benchmark/test_bench_dted.py \
    tests/benchmark/test_bench_index_gen.py \
    tests/benchmark/test_bench_metadata.py \
    tests/benchmark/test_bench_zarr_read.py

echo ""
echo "=== Generating report ==="
python scripts/generate_benchmark_report.py -o docs/_benchmark_results.md
echo "Done. Results written to docs/_benchmark_results.md"
