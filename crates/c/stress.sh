#!/usr/bin/env bash
set -euo pipefail
here=$(cd -P "$(dirname "$0")" && pwd)
usage() {
    cat <<'HELP'
Usage: bash crates/c/stress.sh SDK_PREFIX [CYCLES]
Run an installed Linux x86_64 glibc SDK through 10000 lifecycle checks.
Each lifecycle uses a real PTY. Checks alternate direct cancellation/shutdown,
wait ownership, callback shutdown and callback release without explicit shutdown.

TE_STRESS_SANITIZE=1 enables AddressSanitizer and UndefinedBehaviorSanitizer.
Sanitizer mode defaults to 32 cycles. An explicit CYCLES value takes precedence.
Only this C consumer is instrumented; the supplied library is not rebuilt.
Use an instrumented SDK_PREFIX to check library internals with a sanitizer.
TE_STRESS_RSS_LIMIT_KIB sets the post-warmup RSS growth limit (default 16384;
131072 with sanitizers, whose allocator retains freed allocations).
TE_STRESS_TIMEOUT_SECONDS sets the process deadline (default 300 seconds).
CC selects the C compiler. The command never builds or changes the SDK.
HELP
}
case $#:${1-} in
    1:--help|1:-h) usage; exit 0 ;;
    1:*|2:*) ;;
    *) usage >&2; exit 2 ;;
esac
fail() { printf '%s\n' "$*" >&2; exit 2; }
[[ $(uname -s) == Linux && $(uname -m) == x86_64 ]] || fail 'Requires Linux x86_64 with glibc.'
sdk=$(cd -P -- "$1" && pwd)
[[ -f $sdk/include/terminal-engine-interop.h && -f $sdk/lib/libterminal_engine_interop.so.1 ]] ||
    fail 'SDK_PREFIX must contain include/terminal-engine-interop.h and lib/libterminal_engine_interop.so.1.'
flags=(-std=c11 -Wall -Wextra -Werror -pthread)
case ${TE_STRESS_SANITIZE:-0} in
    0) flags+=(-O2); default_cycles=10000; default_rss=16384 ;;
    1)
        flags+=(-O1 -g -fno-omit-frame-pointer "-fsanitize=address,undefined")
        default_cycles=32
        default_rss=131072
        export ASAN_OPTIONS="${ASAN_OPTIONS:+$ASAN_OPTIONS:}detect_leaks=1:abort_on_error=1"
        export UBSAN_OPTIONS="${UBSAN_OPTIONS:+$UBSAN_OPTIONS:}halt_on_error=1:print_stacktrace=1"
        ;;
    *) fail 'TE_STRESS_SANITIZE must be 0 or 1.' ;;
esac
cycles=${2:-$default_cycles}
deadline=${TE_STRESS_TIMEOUT_SECONDS:-300}
export TE_STRESS_RSS_LIMIT_KIB=${TE_STRESS_RSS_LIMIT_KIB:-$default_rss}
for value in "$cycles" "$deadline" "$TE_STRESS_RSS_LIMIT_KIB"; do
    [[ $value =~ ^[0-9]+$ && $value =~ [1-9] ]] || fail 'Cycle count, deadline and RSS limit must be positive integers.'
done
export LC_ALL=C
unset LD_PRELOAD LD_LIBRARY_PATH
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
# Compile against the installed header only, not a checkout-relative include.
"${CC:-cc}" "${flags[@]}" -I "$sdk/include" "$here/stress.c" \
    "$sdk/lib/libterminal_engine_interop.so.1" -o "$work/stress"
printf 'C stress: SDK %s; sanitizer=%s\n' "$sdk" "${TE_STRESS_SANITIZE:-0}"
LD_LIBRARY_PATH="$sdk/lib" timeout --foreground --kill-after=5s "${deadline}s" \
    "$work/stress" "$cycles"
