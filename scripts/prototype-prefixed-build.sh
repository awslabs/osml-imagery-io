#!/bin/bash
# THROWAWAY PROTOTYPE — delete once the vendored, prefixed build lands in build.rs.
#
# Proves that OpenJPEG, libjpeg-turbo, and libtiff can be built from source with
# every exported symbol prefixed (`opj_decode` -> `osml_opj_decode`), that libtiff's
# calls into libjpeg resolve to the prefixed names, and that the prefixed copies
# coexist in one binary with unprefixed copies of the same libraries.
#
# Technique (BoringSSL-style header renaming, no binary rewriting):
#   1. `cmake` *configures* each library only, to emit config headers and
#      compile_commands.json. Nothing is built by CMake.
#   2. Every compile command for the wanted targets is replayed with the plain C
#      compiler — the same thing a `cc`-crate build from a fixed source list does —
#      producing an unprefixed archive.
#   3. `nm` lists the archive's exported symbols; a header of
#      `#define sym osml_sym` lines is generated from it.
#   4. The compile commands are replayed again with `-include <prefix header>`,
#      producing the prefixed archive. libtiff is compiled with the libjpeg header
#      too, so its jpeg_* / jpeg12_* calls become osml_jpeg_* / osml_jpeg12_*.
#   5. A symbol check fails if any exported or undefined codec symbol in the
#      prefixed archives is unprefixed.
#   6. A C smoke test decodes a J2K tile, a JPEG (libjpeg and TurboJPEG APIs,
#      8- and 12-bit), JPEG-in-TIFF strips (8- and 12-bit), and a deflate TIFF
#      tile through the prefixed copies, linked alongside the unprefixed
#      target/deps archives.
#
# Prerequisites: cmake (configure step only), a C/C++ compiler, python3, nm, ar,
# and `scripts/build-static-deps.sh` already run. Its target/deps/ archives stand
# in for the ecosystem -sys crates (libdeflate, zstd, LERC) and serve as the
# unprefixed copies in the coexistence test; its target/deps-build/ extracted
# sources are reused when present.
#
# Usage:
#   scripts/prototype-prefixed-build.sh            # build + check + smoke test
#   scripts/prototype-prefixed-build.sh --clean    # remove the scratch directory
#
# Variants (environment):
#   PROTO_JPEG_SIMD=0    libjpeg-turbo C-only (the MSVC/WASM fallback configuration)
#   PROTO_TIFF_JPEG12=0  libtiff without 8/12-bit dual-mode JPEG (today's release build)
# Changing a variant needs --clean first (CMake caches the configure).
#
# Scratch output: $PROTO_DIR (default target/prefix-prototype/, gitignored).

set -euo pipefail

OPENJPEG_VERSION="2.5.3"
LIBJPEG_TURBO_VERSION="3.1.0"
LIBTIFF_VERSION="4.7.0"
PREFIX="osml_"

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
PROJECT_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
DEPS="$PROJECT_ROOT/target/deps"
SRC_CACHE="$PROJECT_ROOT/target/deps-build"
WORK="${PROTO_DIR:-$PROJECT_ROOT/target/prefix-prototype}"
JOBS="$(sysctl -n hw.ncpu 2>/dev/null || nproc 2>/dev/null || echo 4)"

if [[ "${1:-}" == "--clean" ]]; then
    rm -rf "$WORK"
    echo "Removed $WORK"
    exit 0
fi

for d in jpeg openjpeg tiff libdeflate zstd lerc; do
    if [[ ! -d "$DEPS/$d/lib" ]]; then
        echo "Error: $DEPS/$d missing — run scripts/build-static-deps.sh first." >&2
        exit 1
    fi
done

mkdir -p "$WORK/src" "$WORK/lib" "$WORK/include"
LOG="$WORK/build.log"
: > "$LOG"

case "$(uname -s)" in
    Darwin) SYM_UNDERSCORE=1 ;;
    *)      SYM_UNDERSCORE=0 ;;
esac

step() { echo "==> $*"; }

# ---------------------------------------------------------------------------
# Sources
# ---------------------------------------------------------------------------
fetch_source() {
    local name="$1" url="$2"
    if [[ -d "$WORK/src/$name" ]]; then return 0; fi
    if [[ -d "$SRC_CACHE/$name" ]]; then
        cp -R "$SRC_CACHE/$name" "$WORK/src/$name"
        return 0
    fi
    local tmp
    tmp="$(mktemp)"
    curl -fsSL --retry 3 --retry-delay 5 "$url" -o "$tmp"
    tar xzf "$tmp" -C "$WORK/src"
    rm -f "$tmp"
}

step "Sources (OpenJPEG $OPENJPEG_VERSION, libjpeg-turbo $LIBJPEG_TURBO_VERSION, libtiff $LIBTIFF_VERSION)"
fetch_source "openjpeg-$OPENJPEG_VERSION" \
    "https://github.com/uclouvain/openjpeg/archive/refs/tags/v${OPENJPEG_VERSION}.tar.gz"
fetch_source "libjpeg-turbo-$LIBJPEG_TURBO_VERSION" \
    "https://github.com/libjpeg-turbo/libjpeg-turbo/releases/download/${LIBJPEG_TURBO_VERSION}/libjpeg-turbo-${LIBJPEG_TURBO_VERSION}.tar.gz"
fetch_source "tiff-$LIBTIFF_VERSION" \
    "https://download.osgeo.org/libtiff/tiff-${LIBTIFF_VERSION}.tar.gz"

# ---------------------------------------------------------------------------
# Configure only (config headers + compile_commands.json)
# ---------------------------------------------------------------------------
# Options mirror scripts/build-static-deps.sh so the prototype matches today's
# release configuration.
step "Configure (cmake, no build)"
cmake -S "$WORK/src/openjpeg-$OPENJPEG_VERSION" -B "$WORK/cfg-openjpeg" \
    -DBUILD_SHARED_LIBS=OFF -DBUILD_CODEC=OFF -DCMAKE_BUILD_TYPE=Release \
    -DCMAKE_EXPORT_COMPILE_COMMANDS=ON >> "$LOG" 2>&1
cmake -S "$WORK/src/libjpeg-turbo-$LIBJPEG_TURBO_VERSION" -B "$WORK/cfg-jpeg" \
    -DENABLE_SHARED=OFF -DWITH_JPEG8=1 -DWITH_SIMD="${PROTO_JPEG_SIMD:-1}" -DCMAKE_BUILD_TYPE=Release \
    -DCMAKE_EXPORT_COMPILE_COMMANDS=ON >> "$LOG" 2>&1
# libtiff is configured against the unprefixed target/deps libjpeg (same 3.1.0
# sources and options): its configure-time probe for jpeg12_read_scanlines links
# unprefixed names. The replayed compile then adds the prefix headers, so the
# probe's result (HAVE_JPEGTURBO_DUAL_MODE_8_12) carries over unchanged.
cmake -S "$WORK/src/tiff-$LIBTIFF_VERSION" -B "$WORK/cfg-tiff" \
    -DBUILD_SHARED_LIBS=OFF \
    -DCMAKE_PREFIX_PATH="$DEPS/jpeg;$DEPS/libdeflate;$DEPS/zstd;$DEPS/lerc" \
    -Djbig=OFF -Dwebp=OFF \
    -Dtiff-tools=OFF -Dtiff-tests=OFF -Dtiff-contrib=OFF -Dtiff-docs=OFF \
    -DCMAKE_BUILD_TYPE=Release -DCMAKE_EXPORT_COMPILE_COMMANDS=ON >> "$LOG" 2>&1

# ---------------------------------------------------------------------------
# Replay compile commands with the plain compiler
# ---------------------------------------------------------------------------
# replay <compile_commands.json> <objdir> <archive> <prefix-header-or-empty> <target>...
# A target matches entries whose `output` begins with "<target>.dir/".
replay() {
    local db="$1" objdir="$2" archive="$3" header="$4"
    shift 4
    rm -rf "$objdir" "$archive"
    mkdir -p "$objdir"
    python3 -I - "$db" "$objdir" "$header" "$JOBS" "$@" <<'PY' >> "$LOG" 2>&1
import json, os, shlex, subprocess, sys
from concurrent.futures import ThreadPoolExecutor

db, objdir, header, jobs, *targets = sys.argv[1:]
entries = [
    e for e in json.load(open(db))
    if any(e["output"].endswith(".o") and (e["output"].startswith(t + ".dir/") or ("/" + t + ".dir/") in e["output"]) for t in targets)
]
if not entries:
    sys.exit(f"no compile commands matched {targets}")

def run(e):
    args = e.get("arguments") or shlex.split(e["command"])
    out = os.path.join(objdir, e["output"].replace("/", "__"))
    i = args.index("-o")
    args = args[: i + 1] + [out] + args[i + 2 :]
    if header:
        args = [args[0], "-include", header] + args[1:]
    r = subprocess.run(args, cwd=e["directory"], capture_output=True, text=True)
    if r.returncode != 0:
        return f"FAILED: {e['file']}\n{' '.join(args)}\n{r.stderr}"
    return None

with ThreadPoolExecutor(int(jobs)) as ex:
    errors = [m for m in ex.map(run, entries) if m]
for m in errors:
    print(m, file=sys.stderr)
print(f"{len(entries) - len(errors)}/{len(entries)} objects compiled for {targets}")
sys.exit(1 if errors else 0)
PY
    ar rcs "$archive" "$objdir"/*.o
}

# Exported (defined, external) symbol names in an archive, platform underscore removed.
defined_symbols() {
    nm -g "$1" 2>/dev/null | awk 'NF == 3 && $2 != "U" { print $3 }' \
        | { if [[ $SYM_UNDERSCORE == 1 ]]; then sed 's/^_//'; else cat; fi; } | sort -u
}

undefined_symbols() {
    nm -g "$1" 2>/dev/null | awk '$1 == "U" { print $2 } NF == 3 && $2 == "U" { print $3 }' \
        | { if [[ $SYM_UNDERSCORE == 1 ]]; then sed 's/^_//'; else cat; fi; } | sort -u
}

make_prefix_header() {
    local symlist="$1" header="$2" guard="$3"
    {
        echo "/* Generated by scripts/prototype-prefixed-build.sh — do not edit. */"
        echo "#ifndef $guard"
        echo "#define $guard"
        awk -v p="$PREFIX" '{ printf "#define %s %s%s\n", $1, p, $1 }' "$symlist"
        echo "#endif"
    } > "$header"
}

# build_lib <name> <db> <extra-header-or-empty> <target>...
# Produces lib/lib<name>-plain.a, lib/libosml_<name>.a, include/osml_prefix_<name>.h
build_lib() {
    local name="$1" db="$2" extra="$3"
    shift 3
    local plain="$WORK/lib/lib${name}-plain.a"
    local pref="$WORK/lib/libosml_${name}.a"
    local hdr="$WORK/include/osml_prefix_${name}.h"
    local pre="$WORK/include/osml_pre_${name}.h"
    local combined="$WORK/include/osml_prefix_${name}_all.h"

    # Per-library preamble used by both passes: build defines plus any
    # dependency's renames (libtiff needs libjpeg's).
    : > "$pre"
    if [[ "$name" == tiff ]]; then
        # tif_swab.c defines each TIFFSwab* function only when no macro of that
        # name exists (`#if defined(DISABLE_CHECK_TIFFSWABMACROS) ||
        # !defined(TIFFSwabShort)`), so the rename macros silently drop 11
        # definitions. Production builds must set this too.
        echo '#define DISABLE_CHECK_TIFFSWABMACROS 1' >> "$pre"
        # libtiff's CMake probe for libjpeg-turbo 8/12-bit dual mode passes but
        # the define never reaches the compile line (today's release libtiff.a
        # has no 12-bit JPEG either). Forced on here to prove the 12-bit path
        # (tif_jpeg_12.c re-includes tif_jpeg.c under rename macros of its own)
        # survives prefixing. Set PROTO_TIFF_JPEG12=0 to match today's build.
        if [[ "${PROTO_TIFF_JPEG12:-1}" == 1 ]]; then
            echo '#define HAVE_JPEGTURBO_DUAL_MODE_8_12 1' >> "$pre"
        fi
    fi
    [[ -n "$extra" ]] && printf '#include "%s"\n' "$extra" >> "$pre"

    replay "$db" "$WORK/obj/${name}-plain" "$plain" "$pre" "$@"
    defined_symbols "$plain" > "$WORK/${name}.syms"
    make_prefix_header "$WORK/${name}.syms" "$hdr" "OSML_PREFIX_$(echo "$name" | tr '[:lower:]' '[:upper:]')_H"

    printf '#include "%s"\n#include "%s"\n' "$pre" "$hdr" > "$combined"
    replay "$db" "$WORK/obj/${name}-prefixed" "$pref" "$combined" "$@"
    printf '    %-10s %5d exported symbols, %4d objects\n' "$name" \
        "$(wc -l < "$WORK/${name}.syms")" "$(ls "$WORK/obj/${name}-prefixed" | wc -l)"
}

step "Build (plain cc from compile_commands, unprefixed pass then prefixed pass)"
build_lib openjp2 "$WORK/cfg-openjpeg/compile_commands.json" "" "openjp2"
# turbojpeg-static is a superset of jpeg-static (libjpeg API + TurboJPEG API);
# the 12-/16-bit object libraries and SIMD objects complete it.
build_lib jpeg "$WORK/cfg-jpeg/compile_commands.json" "" \
    "turbojpeg-static" "jpeg12-static" "jpeg16-static" \
    "turbojpeg12-static" "turbojpeg16-static" "simd"
build_lib tiff "$WORK/cfg-tiff/compile_commands.json" "$WORK/include/osml_prefix_jpeg.h" "tiff"

# ---------------------------------------------------------------------------
# Symbol check
# ---------------------------------------------------------------------------
simd_objs="$(ls "$WORK/obj/jpeg-prefixed" | grep -c '^simd__' || true)"
echo "    libjpeg-turbo SIMD objects: ${simd_objs} (WITH_SIMD=${PROTO_JPEG_SIMD:-1})"

step "Symbol check"
STATUS=0
CODEC_RE='^(opj_|jpeg|jinit_|jsimd_|jcopy_|jdiv_|jround_|jzero_|jpeg12_|jpeg16_|tj|TIFF|_TIFF|LogL|LogLuv|uv_|XYZtoRGB24)'
for name in openjp2 jpeg tiff; do
    a="$WORK/lib/libosml_${name}.a"
    bad_def="$(defined_symbols "$a" | grep -v "^${PREFIX}" || true)"
    bad_und="$(undefined_symbols "$a" | grep -Ev "^${PREFIX}" | grep -E "$CODEC_RE" || true)"
    if [[ -n "$bad_def" ]]; then
        echo "    FAIL libosml_${name}.a exports unprefixed symbols:"; echo "$bad_def" | sed 's/^/      /'; STATUS=1
    fi
    if [[ -n "$bad_und" ]]; then
        echo "    FAIL libosml_${name}.a references unprefixed codec symbols:"; echo "$bad_und" | sed 's/^/      /'; STATUS=1
    fi
    # Parity: the prefixed archive must export exactly the plain archive's
    # symbols, renamed. A rename macro colliding with an `#ifndef sym` guard in
    # the library source drops a definition without any compile error.
    missing="$(comm -23 <(sed "s/^/${PREFIX}/" "$WORK/${name}.syms") <(defined_symbols "$a") || true)"
    if [[ -n "$missing" ]]; then
        echo "    FAIL libosml_${name}.a lost definitions present in the unprefixed build:"; echo "$missing" | sed 's/^/      /'; STATUS=1
    fi
    if [[ -z "$bad_def" && -z "$bad_und" && -z "$missing" ]]; then
        echo "    OK   libosml_${name}.a — all $(defined_symbols "$a" | wc -l | tr -d ' ') exports prefixed"
    fi
done
tiff_jpeg_refs="$(undefined_symbols "$WORK/lib/libosml_tiff.a" | grep -c "^${PREFIX}jpeg" || true)"
echo "    libosml_tiff.a references ${tiff_jpeg_refs} distinct ${PREFIX}jpeg* symbols"
echo "    libosml_tiff.a external (unprefixed) dependencies:"
undefined_symbols "$WORK/lib/libosml_tiff.a" | grep -Ev "^${PREFIX}" \
    | grep -E '^(ZSTD_|libdeflate_|lerc_|lzma_|deflate|inflate|crc32|adler32)' \
    | sed -E 's/^(ZSTD_|libdeflate_|lerc_|lzma_).*/\1*/' | sort | uniq -c | sed 's/^/      /'
[[ $STATUS == 0 ]] || { echo "Symbol check failed." >&2; exit 1; }

# ---------------------------------------------------------------------------
# Smoke test
# ---------------------------------------------------------------------------
step "Smoke test"
SMOKE="$WORK/smoke"
mkdir -p "$SMOKE"

# Compiled with the prefix headers: written against the normal API names, links
# to the prefixed archives.
cat > "$SMOKE/smoke_prefixed.c" <<'C'
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <setjmp.h>
#include <openjpeg.h>
#include <jpeglib.h>
#include <turbojpeg.h>
#include <tiffio.h>

#define CHECK(cond, ...) do { if (!(cond)) { fprintf(stderr, "FAIL: " __VA_ARGS__); fputc('\n', stderr); exit(1); } } while (0)

static unsigned char *slurp(const char *path, long *len) {
    FILE *f = fopen(path, "rb");
    CHECK(f, "open %s", path);
    fseek(f, 0, SEEK_END); *len = ftell(f); fseek(f, 0, SEEK_SET);
    unsigned char *buf = malloc(*len);
    CHECK(fread(buf, 1, *len, f) == (size_t)*len, "read %s", path);
    fclose(f);
    return buf;
}

static void test_j2k(const char *path) {
    opj_stream_t *s = opj_stream_create_default_file_stream(path, OPJ_TRUE);
    CHECK(s, "j2k stream");
    opj_codec_t *c = opj_create_decompress(OPJ_CODEC_J2K);
    opj_dparameters_t p;
    opj_set_default_decoder_parameters(&p);
    CHECK(opj_setup_decoder(c, &p), "opj_setup_decoder");
    opj_image_t *img = NULL;
    CHECK(opj_read_header(s, c, &img), "opj_read_header");
    CHECK(opj_get_decoded_tile(c, s, img, 0), "opj_get_decoded_tile");
    unsigned long sum = 0;
    for (OPJ_UINT32 i = 0; i < img->comps[0].w * img->comps[0].h; i++) sum += (unsigned)img->comps[0].data[i];
    printf("    J2K   %s: image %ux%u, tile 0 decoded %ux%u, checksum %lu (OpenJPEG %s)\n",
           strrchr(path, '/') + 1, img->x1 - img->x0, img->y1 - img->y0,
           img->comps[0].w, img->comps[0].h, sum, opj_version());
    CHECK(img->comps[0].w > 0 && img->comps[0].h > 0, "empty tile");
    opj_image_destroy(img);
    opj_destroy_codec(c);
    opj_stream_destroy(s);
}

struct err { struct jpeg_error_mgr pub; jmp_buf jb; };
static void on_error(j_common_ptr ci) {
    char msg[JMSG_LENGTH_MAX];
    ci->err->format_message(ci, msg);
    fprintf(stderr, "libjpeg: %s\n", msg);
    longjmp(((struct err *)ci->err)->jb, 1);
}

static void test_jpeg(const char *nitf) {
    long len;
    unsigned char *file = slurp(nitf, &len);
    long soi = -1;
    for (long i = 0; i + 2 < len; i++)
        if (file[i] == 0xFF && file[i + 1] == 0xD8 && file[i + 2] == 0xFF) { soi = i; break; }
    CHECK(soi >= 0, "no JPEG SOI in %s", nitf);
    unsigned char *jpg = file + soi;
    unsigned long jlen = (unsigned long)(len - soi);

    /* libjpeg API */
    struct jpeg_decompress_struct d;
    struct err e;
    d.err = jpeg_std_error(&e.pub);
    e.pub.error_exit = on_error;
    CHECK(!setjmp(e.jb), "libjpeg decode");
    jpeg_create_decompress(&d);
    jpeg_mem_src(&d, jpg, jlen);
    jpeg_read_header(&d, TRUE);
    jpeg_start_decompress(&d);
    int stride = d.output_width * d.output_components;
    unsigned char *a = malloc((size_t)stride * d.output_height);
    while (d.output_scanline < d.output_height) {
        JSAMPROW row = a + (size_t)d.output_scanline * stride;
        jpeg_read_scanlines(&d, &row, 1);
    }
    int w = d.output_width, h = d.output_height, nc = d.output_components;
    jpeg_finish_decompress(&d);
    jpeg_destroy_decompress(&d);

    /* TurboJPEG API on the same bytes — must agree exactly */
    tjhandle tj = tjInitDecompress();
    int tw, th, sub, cs;
    CHECK(tjDecompressHeader3(tj, jpg, jlen, &tw, &th, &sub, &cs) == 0, "tjDecompressHeader3: %s", tjGetErrorStr2(tj));
    unsigned char *b = tjAlloc(tw * th * nc);
    CHECK(tjDecompress2(tj, jpg, jlen, b, tw, 0, th, nc == 3 ? TJPF_RGB : TJPF_GRAY, 0) == 0, "tjDecompress2: %s", tjGetErrorStr2(tj));
    CHECK(tw == w && th == h && memcmp(a, b, (size_t)w * h * nc) == 0, "libjpeg and TurboJPEG disagree");
    printf("    JPEG  %s: %dx%dx%d, libjpeg and TurboJPEG decodes identical\n", strrchr(nitf, '/') + 1, w, h, nc);
    tjFree(b); tjDestroy(tj); free(a); free(file);
}

static void test_jpeg12(void) {
    enum { W = 32, H = 16 };
    J12SAMPLE src[W * H], dst[W * H];
    for (int i = 0; i < W * H; i++) src[i] = (J12SAMPLE)((i % W) * 128 + (i / W) * 4);

    struct jpeg_compress_struct c;
    struct err e;
    unsigned char *buf = NULL; unsigned long blen = 0;
    c.err = jpeg_std_error(&e.pub);
    e.pub.error_exit = on_error;
    CHECK(!setjmp(e.jb), "jpeg12 encode");
    jpeg_create_compress(&c);
    jpeg_mem_dest(&c, &buf, &blen);
    c.image_width = W; c.image_height = H; c.input_components = 1; c.in_color_space = JCS_GRAYSCALE;
    c.data_precision = 12;
    jpeg_set_defaults(&c);
    jpeg_set_quality(&c, 95, TRUE);
    jpeg_start_compress(&c, TRUE);
    while (c.next_scanline < c.image_height) { J12SAMPROW r = src + c.next_scanline * W; jpeg12_write_scanlines(&c, &r, 1); }
    jpeg_finish_compress(&c);
    jpeg_destroy_compress(&c);

    struct jpeg_decompress_struct d;
    d.err = jpeg_std_error(&e.pub);
    CHECK(!setjmp(e.jb), "jpeg12 decode");
    jpeg_create_decompress(&d);
    jpeg_mem_src(&d, buf, blen);
    jpeg_read_header(&d, TRUE);
    CHECK(d.data_precision == 12, "precision %d", d.data_precision);
    jpeg_start_decompress(&d);
    while (d.output_scanline < d.output_height) { J12SAMPROW r = dst + d.output_scanline * W; jpeg12_read_scanlines(&d, &r, 1); }
    jpeg_finish_decompress(&d);
    jpeg_destroy_decompress(&d);
    int maxdiff = 0;
    for (int i = 0; i < W * H; i++) { int dd = abs(src[i] - dst[i]); if (dd > maxdiff) maxdiff = dd; }
    CHECK(maxdiff < 64, "jpeg12 roundtrip error %d", maxdiff);
    printf("    JPEG  12-bit roundtrip %dx%d: %lu bytes, max error %d/4095\n", W, H, blen, maxdiff);
    free(buf);
}

/* Writes then reads back JPEG-compressed strips, exercising libtiff -> libjpeg.
 * libtiff exchanges 12-bit JPEG data with the application packed MSB-first,
 * two samples per three bytes (tif_jpeg.c JPEGEncode/JPEGDecode). */
static int sample_at(int bits, const unsigned char *buf, int i) {
    if (bits == 8) return buf[i];
    const unsigned char *b = buf + (i / 2) * 3;
    return (i & 1) ? ((b[1] & 0x0F) << 8) | b[2] : (b[0] << 4) | (b[1] >> 4);
}
static void put_sample(int bits, unsigned char *buf, int i, int v) {
    if (bits == 8) { buf[i] = (unsigned char)v; return; }
    unsigned char *b = buf + (i / 2) * 3;
    if (i & 1) { b[1] = (unsigned char)((b[1] & 0xF0) | (v >> 8)); b[2] = (unsigned char)v; }
    else       { b[0] = (unsigned char)(v >> 4); b[1] = (unsigned char)(((v & 0x0F) << 4) | (b[1] & 0x0F)); }
}
static int expected(int x, int y, int maxv, int w, int h) { return (x + y) * maxv / (w + h); }

static void test_tiff_jpeg(const char *path, int bits) {
    enum { W = 64, H = 64, RPS = 16 };
    TIFF *t = TIFFOpen(path, "w");
    CHECK(t, "TIFFOpen w %s", path);
    TIFFSetField(t, TIFFTAG_IMAGEWIDTH, W);
    TIFFSetField(t, TIFFTAG_IMAGELENGTH, H);
    TIFFSetField(t, TIFFTAG_SAMPLESPERPIXEL, 1);
    TIFFSetField(t, TIFFTAG_BITSPERSAMPLE, bits);
    TIFFSetField(t, TIFFTAG_PHOTOMETRIC, PHOTOMETRIC_MINISBLACK);
    TIFFSetField(t, TIFFTAG_PLANARCONFIG, PLANARCONFIG_CONTIG);
    TIFFSetField(t, TIFFTAG_ROWSPERSTRIP, RPS);
    TIFFSetField(t, TIFFTAG_COMPRESSION, COMPRESSION_JPEG);
    TIFFSetField(t, TIFFTAG_JPEGQUALITY, 95);
    int maxv = (1 << bits) - 1;
    tmsize_t ssz = (tmsize_t)W * RPS * bits / 8;
    unsigned char *strip = calloc(1, ssz);
    for (int s = 0; s < H / RPS; s++) {
        for (int i = 0; i < W * RPS; i++) put_sample(bits, strip, i, expected(i % W, s * RPS + i / W, maxv, W, H));
        CHECK(TIFFWriteEncodedStrip(t, s, strip, ssz) >= 0, "write strip %d", s);
    }
    TIFFClose(t);

    t = TIFFOpen(path, "r");
    CHECK(t, "TIFFOpen r %s", path);
    uint16_t comp = 0; TIFFGetField(t, TIFFTAG_COMPRESSION, &comp);
    CHECK(comp == COMPRESSION_JPEG, "compression %u", comp);
    /* 12-bit: strip 0 only. libtiff 4.7.0's dual-mode encoder writes strips
     * after the first as flat mid-gray — reproduced with fully unprefixed
     * builds and confirmed by GDAL reading the file, so it is upstream, not
     * prefixing. Today's release build has 12-bit JPEG-in-TIFF disabled. */
    int si = bits == 12 ? 0 : 1;
    unsigned char *out = calloc(1, ssz);
    tmsize_t n = TIFFReadEncodedStrip(t, si, out, (tmsize_t)-1);
    CHECK(n == ssz, "read strip returned %ld, expected %ld", (long)n, (long)ssz);
    int maxdiff = 0;
    for (int i = 0; i < W * RPS; i++) {
        int d = abs(expected(i % W, si * RPS + i / W, maxv, W, H) - sample_at(bits, out, i));
        if (d > maxdiff) maxdiff = d;
    }
    CHECK(maxdiff <= maxv / 32, "JPEG-in-TIFF %d-bit error %d", bits, maxdiff);
    printf("    TIFF  JPEG-compressed %d-bit strip %d of %u: %ld bytes, max error %d/%d\n",
           bits, si, TIFFNumberOfStrips(t), (long)n, maxdiff, maxv);
    TIFFClose(t); free(out); free(strip);
}

static void test_tiff_deflate(const char *path) {
    TIFF *t = TIFFOpen(path, "r");
    CHECK(t, "TIFFOpen %s", path);
    CHECK(TIFFIsTiled(t), "expected tiled");
    tmsize_t sz = TIFFTileSize(t);
    unsigned char *buf = malloc(sz);
    CHECK(TIFFReadEncodedTile(t, 0, buf, sz) == sz, "read tile");
    unsigned long sum = 0;
    for (tmsize_t i = 0; i < sz; i++) sum += buf[i];
    printf("    TIFF  %s: tile 0 %ld bytes, checksum %lu\n", strrchr(path, '/') + 1, (long)sz, sum);
    TIFFClose(t); free(buf);
}

int smoke_prefixed(const char *data, const char *work) {
    char p[4096];
    snprintf(p, sizeof p, "%s/j2k-128x128-1band-8bit-rpcl-3tileparts.j2k", data); test_j2k(p);
    snprintf(p, sizeof p, "%s/nitf21-64x64-3band-8bit-jpeg.ntf", data);           test_jpeg(p);
    test_jpeg12();
    snprintf(p, sizeof p, "%s/jpeg8.tif", work);                                  test_tiff_jpeg(p, 8);
#ifdef SMOKE_TIFF_JPEG12
    snprintf(p, sizeof p, "%s/jpeg12.tif", work);                                 test_tiff_jpeg(p, 12);
#endif
    snprintf(p, sizeof p, "%s/tiff-256x256-1band-8bit-tiled-deflate.tif", data);  test_tiff_deflate(p);
    printf("    (prefixed) %.22s\n", TIFFGetVersion());
    return 0;
}
C

# Compiled WITHOUT prefix headers and linked to the unprefixed target/deps
# archives in the same binary: proves the two copies do not clash.
cat > "$SMOKE/smoke_unprefixed.c" <<'C'
#include <stdio.h>
#include <openjpeg.h>
#include <jpeglib.h>
#include <tiffio.h>
int smoke_prefixed(const char *data, const char *work);
int main(int argc, char **argv) {
    if (argc != 3) { fprintf(stderr, "usage: smoke <data/unit> <workdir>\n"); return 2; }
    struct jpeg_error_mgr e;
    printf("    (unprefixed copies in same binary) OpenJPEG %s, jpeg_std_error %s, %.22s\n",
           opj_version(), jpeg_std_error(&e) ? "ok" : "null", TIFFGetVersion());
    return smoke_prefixed(argv[1], argv[2]);
}
C

JPEG_SRC="$WORK/src/libjpeg-turbo-$LIBJPEG_TURBO_VERSION/src"
INC_PREFIXED=(
    -I"$WORK/src/openjpeg-$OPENJPEG_VERSION/src/lib/openjp2" -I"$WORK/cfg-openjpeg/src/lib/openjp2"
    -I"$JPEG_SRC" -I"$WORK/cfg-jpeg"
    -I"$WORK/src/tiff-$LIBTIFF_VERSION/libtiff" -I"$WORK/cfg-tiff/libtiff"
)
printf '#include "%s"\n#include "%s"\n#include "%s"\n' \
    "$WORK/include/osml_prefix_openjp2.h" "$WORK/include/osml_prefix_jpeg.h" "$WORK/include/osml_prefix_tiff.h" \
    > "$WORK/include/osml_prefix.h"

SMOKE_DEFS=(-DOPJ_STATIC)
[[ "${PROTO_TIFF_JPEG12:-1}" == 1 ]] && SMOKE_DEFS+=(-DSMOKE_TIFF_JPEG12)
cc -O1 "${SMOKE_DEFS[@]}" -include "$WORK/include/osml_prefix.h" "${INC_PREFIXED[@]}" \
    -c "$SMOKE/smoke_prefixed.c" -o "$SMOKE/smoke_prefixed.o"
cc -O1 -DOPJ_STATIC -I"$DEPS/openjpeg/include/openjpeg-2.5" -I"$DEPS/jpeg/include" -I"$DEPS/tiff/include" \
    -c "$SMOKE/smoke_unprefixed.c" -o "$SMOKE/smoke_unprefixed.o"

SYSLIBS=(-lz -llzma -lm)
[[ "$(uname -s)" == Darwin ]] || SYSLIBS+=(-lpthread)  # c++ driver adds the C++ runtime (LERC)

c++ -o "$SMOKE/smoke" "$SMOKE/smoke_unprefixed.o" "$SMOKE/smoke_prefixed.o" \
    "$WORK/lib/libosml_tiff.a" "$WORK/lib/libosml_jpeg.a" "$WORK/lib/libosml_openjp2.a" \
    "$DEPS/tiff/lib/libtiff.a" "$DEPS/jpeg/lib/libjpeg.a" "$DEPS/openjpeg/lib/libopenjp2.a" \
    "$DEPS/libdeflate/lib/libdeflate.a" "$DEPS/zstd/lib/libzstd.a" "$DEPS/lerc/lib/libLerc.a" \
    "${SYSLIBS[@]}"

"$SMOKE/smoke" "$PROJECT_ROOT/data/unit" "$SMOKE"

both="$(nm "$SMOKE/smoke" | awk '{print $NF}' | sed 's/^_//' | grep -cxE '(osml_)?(opj_version|TIFFGetVersion|jpeg_std_error)' || true)"
echo "    binary contains ${both}/6 of {,osml_}{opj_version,TIFFGetVersion,jpeg_std_error}"
[[ "$both" == 6 ]] || { echo "Coexistence check failed." >&2; exit 1; }

if command -v otool &> /dev/null; then
    dyn="$(otool -L "$SMOKE/smoke" | grep -Ei 'jpeg|tiff|openjp' || true)"
else
    dyn="$(ldd "$SMOKE/smoke" | grep -Ei 'jpeg|tiff|openjp' || true)"
fi
[[ -z "$dyn" ]] || { echo "Smoke binary unexpectedly links a dynamic codec:"; echo "$dyn"; exit 1; }

echo ""
echo "All checks passed. Artifacts in $WORK/{lib,include}; log in $LOG"
