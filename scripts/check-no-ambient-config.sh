#!/bin/bash
# Enforce the core crate's "no ambient configuration" contract: it reads no
# environment variables and holds no process-global mutable state or caches.
# Every behavior is set per call or per handle instead.
#
# Scans crates/osml-imagery-io/src for:
#   - runtime environment access: `std::env`, `env::var`, `env::vars`, ...
#     (the compile-time `env!` / `option_env!` macros are not runtime input)
#   - `static` items whose type has interior mutability (OnceLock, OnceCell,
#     LazyLock, Lazy, Once, Mutex, RwLock, Cell, RefCell, UnsafeCell, Atomic*),
#     and `static mut`
#   - `thread_local!` and `lazy_static!`
#
# Exempt: build.rs (not under src/), and test code: items under `#[cfg(test)]`
# or `#[cfg(all(test, ...))]`, including whole module files declared that way
# (`#[cfg(test)] mod tests;`). Comments and string literals are ignored.
#
# A finding that is genuinely needed goes in ALLOWLIST below as
# "<path relative to the scanned dir>: <trimmed source line>". It starts empty.
#
# Usage:
#   scripts/check-no-ambient-config.sh              # scan the core crate
#   scripts/check-no-ambient-config.sh <src-dir>    # scan another tree
#   scripts/check-no-ambient-config.sh --self-test  # check the checker

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
PROJECT_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

ALLOWLIST=(
)

# Prints "<file>:<line>: <source>" for each finding in the .rs files under $1.
scan() {
    local root="$1"
    local files
    files="$(cd "$root" && find . -name '*.rs' | sed 's|^\./||' | LC_ALL=C sort)"
    [[ -n "$files" ]] || return 0

    # Pass 1: module files declared under a test cfg are test-only.
    local test_files
    test_files="$(cd "$root" && awk '
        function modfile(parent, name,    dir, stem) {
            dir = parent; sub(/[^\/]*$/, "", dir)
            stem = parent; sub(/^.*\//, "", stem); sub(/\.rs$/, "", stem)
            if (stem != "mod" && stem != "lib" && stem != "main") dir = dir stem "/"
            print dir name ".rs"; print dir name "/mod.rs"
        }
        FNR == 1 { pending = 0; path = "" }
        /^[[:space:]]*#\[cfg\((all\()?test[,)]/ { pending = 1; next }
        pending && /^[[:space:]]*#\[path[[:space:]]*=/ {
            path = $0; sub(/^[^"]*"/, "", path); sub(/".*$/, "", path); next
        }
        pending && /^[[:space:]]*(#|\/\/|$)/ { next }
        pending {
            if (match($0, /^[[:space:]]*(pub(\([a-z]+\))?[[:space:]]+)?mod[[:space:]]+[A-Za-z0-9_]+[[:space:]]*;/)) {
                name = $0; sub(/^[[:space:]]*(pub(\([a-z]+\))?[[:space:]]+)?mod[[:space:]]+/, "", name)
                sub(/[[:space:]]*;.*$/, "", name)
                if (path != "") { d = FILENAME; sub(/[^\/]*$/, "", d); print d path }
                else modfile(FILENAME, name)
            }
            pending = 0; path = ""
        }
    ' $files)"

    local f
    for f in $files; do
        if grep -qxF "$f" <<<"$test_files"; then
            continue
        fi
        (cd "$root" && awk -v file="$f" '
            # Blank out string and char literals, then drop line comments.
            function code(s,    t) {
                t = s
                gsub(/\\\\/, "", t)
                gsub(/\\"/, "", t)
                gsub(/"[^"]*"/, "\"\"", t)
                gsub(/'"'"'[^'"'"'\\]'"'"'/, "'"'"''"'"'", t)
                sub(/\/\/.*$/, "", t)
                return t
            }
            function count(s, ch,    n, i) {
                n = 0
                for (i = 1; i <= length(s); i++) if (substr(s, i, 1) == ch) n++
                return n
            }
            {
                c = code($0)
                if (in_block) {
                    depth += count(c, "{") - count(c, "}")
                    if (seek) {
                        # Item header spanning lines: wait for its body or `;`.
                        if (depth > 0) seek = 0
                        else if (c ~ /;[[:space:]]*$/) in_block = 0
                    } else if (depth <= 0) in_block = 0
                    next
                }
                if (in_comment) { if (c ~ /\*\//) in_comment = 0; next }
                if (c ~ /^[[:space:]]*\/\*/ && c !~ /\*\//) { in_comment = 1; next }
                if (c ~ /^[[:space:]]*#\[cfg\((all\()?test[,)]/) { pending = 1; next }
                if (pending) {
                    if (c ~ /^[[:space:]]*(#|$)/) next
                    pending = 0
                    depth = count(c, "{") - count(c, "}")
                    if (depth > 0) in_block = 1
                    else if (c !~ /[;}][[:space:]]*$/) { in_block = 1; depth = 0; seek = 1 }
                    next
                }
                hit = 0
                if (c ~ /(^|[^A-Za-z0-9_:])(std::)?env::[a-z_]+/ || c ~ /std::env/) hit = 1
                if (c ~ /(^|[^A-Za-z0-9_])(thread_local|lazy_static)!/) hit = 1
                if (c ~ /^[[:space:]]*(pub(\([a-z ]+\))?[[:space:]]+)?static[[:space:]]+mut[[:space:]]/) hit = 1
                if (c ~ /^[[:space:]]*(pub(\([a-z ]+\))?[[:space:]]+)?static[[:space:]]+[A-Za-z0-9_]+[[:space:]]*:/ &&
                    c ~ /(OnceLock|OnceCell|LazyLock|LazyCell|Lazy<|Once[^A-Za-z0-9_]|Once$|Mutex|RwLock|Cell<|UnsafeCell|Atomic[A-Z])/) hit = 1
                if (hit) {
                    line = $0; sub(/^[[:space:]]+/, "", line); sub(/[[:space:]]+$/, "", line)
                    print file ":" FNR ": " line
                }
            }
        ' "$f")
    done
}

# Prints the findings in $1 that are not allowlisted.
check() {
    local finding key entry allowed
    while IFS= read -r finding; do
        [[ -n "$finding" ]] || continue
        # "<file>:<line>: <source>" -> "<file>: <source>"
        key="${finding%%:*}: ${finding#*: }"
        allowed=0
        for entry in ${ALLOWLIST[@]+"${ALLOWLIST[@]}"}; do
            [[ "$entry" == "$key" ]] && { allowed=1; break; }
        done
        [[ $allowed -eq 1 ]] || echo "$finding"
    done < <(scan "$1")
}

run() {
    local root="$1" findings
    findings="$(check "$root")"
    if [[ -n "$findings" ]]; then
        echo "error: ambient configuration in $root (environment reads or global mutable state):" >&2
        echo "$findings" >&2
        echo "Pass the setting per call or per handle instead; see the allowlist in $0." >&2
        return 1
    fi
    echo "OK: no ambient configuration in $root"
}

self_test() {
    local tmp
    tmp="$(mktemp -d)"
    trap 'rm -rf "$tmp"' RETURN
    mkdir -p "$tmp/src/sub"

    # Clean code, test-only uses, comments, and strings: no findings.
    cat >"$tmp/src/lib.rs" <<'EOF'
//! Mentions std::env::var in a doc comment.
mod sub;
static TABLE: &[u8] = b"std::env";
const S: &str = "thread_local! { static X: Mutex<u8> }";
pub fn f() -> usize { std::thread::available_parallelism().map_or(1, |n| n.get()) }
pub fn g() -> &'static str { env!("CARGO_PKG_NAME") }
struct PerHandle { cache: std::sync::OnceLock<u8> }

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    static LOG: Mutex<Vec<u8>> = Mutex::new(Vec::new());
    #[test]
    fn t() { let _ = std::env::var("X"); let _ = '{'; }
}

#[cfg(all(test, feature = "x"))]
fn helper() -> Option<String> { std::env::var("Y").ok() }
EOF
    cat >"$tmp/src/sub/mod.rs" <<'EOF'
#[cfg(test)]
mod tests;
EOF
    cat >"$tmp/src/sub/tests.rs" <<'EOF'
use std::env;
static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
EOF
    local got
    got="$(check "$tmp/src")"
    [[ -z "$got" ]] || { echo "self-test FAILED: false positives:" >&2; echo "$got" >&2; return 1; }

    # Each planted violation is reported.
    cat >"$tmp/src/sub/planted.rs" <<'EOF'
pub fn a() -> Option<String> { std::env::var("PLANTED").ok() }
use std::env;
pub fn b() -> bool { env::var_os("PLANTED").is_some() }
static CACHE: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
pub(crate) static LOCK: Mutex<u8> = Mutex::new(0);
static COUNT: AtomicUsize = AtomicUsize::new(0);
static INIT: Once = Once::new();
static mut RAW: u8 = 0;
thread_local! { static LAST: RefCell<u8> = RefCell::new(0); }
EOF
    echo "mod planted;" >>"$tmp/src/sub/mod.rs"
    got="$(check "$tmp/src")"
    local expected=(1 2 3 4 5 6 7 8 9) line
    for line in "${expected[@]}"; do
        grep -q "^sub/planted.rs:$line: " <<<"$got" \
            || { echo "self-test FAILED: planted line $line not reported; got:" >&2; echo "$got" >&2; return 1; }
    done
    [[ "$(grep -c . <<<"$got")" -eq ${#expected[@]} ]] \
        || { echo "self-test FAILED: unexpected findings:" >&2; echo "$got" >&2; return 1; }
    if run "$tmp/src" >/dev/null 2>&1; then
        echo "self-test FAILED: check passed with planted violations" >&2
        return 1
    fi
    echo "OK: self-test passed"
}

case "${1:-}" in
    --self-test) self_test ;;
    -h|--help) sed -n '2,25p' "$0" ;;
    "") run "$PROJECT_ROOT/crates/osml-imagery-io/src" ;;
    *) run "$1" ;;
esac
