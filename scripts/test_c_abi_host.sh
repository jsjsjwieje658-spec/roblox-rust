#!/usr/bin/env bash
# Compile `ios/include/rbx_lowspec_core.h` as strict C11 and C++17, build a host
# `librbx_tool.a`, link `scripts/ffi_smoke.c` with the system C compiler, and run it.
# This validates the real C header + static archive boundary (not only Rust callers).
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

: "${CARGO_TARGET_DIR:=/tmp/rbx-target}"
: "${CARGO_INCREMENTAL:=0}"
: "${TMPDIR:=/tmp}"
export CARGO_TARGET_DIR CARGO_INCREMENTAL TMPDIR

CC_BIN="${CC:-cc}"
CXX_BIN="${CXX:-c++}"
INCLUDE_DIR="$ROOT/ios/include"
WORK="$(mktemp -d "${TMPDIR}/rbx-c-abi.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT

# 1) Header must compile cleanly on its own in both C11 and C++17.
"$CC_BIN" -std=c11 -Wall -Wextra -Wpedantic -Werror -fsyntax-only \
  -I"$INCLUDE_DIR" -x c "$INCLUDE_DIR/rbx_lowspec_core.h"
if command -v "$CXX_BIN" >/dev/null 2>&1; then
  "$CXX_BIN" -std=c++17 -Wall -Wextra -Wpedantic -Werror -fsyntax-only \
    -I"$INCLUDE_DIR" -x c++ "$INCLUDE_DIR/rbx_lowspec_core.h"
fi

# 2) Build only rbx-tool as a staticlib; dependencies already built for host tests are reused.
#    Do NOT put `staticlib` in Cargo.toml [lib] crate-type for normal test runs: doing so
#    archives every dependency on every test build (slow and memory-heavy on small CI hosts).
cargo rustc -j "${CARGO_JOBS:-1}" -p rbx-tool --lib --crate-type staticlib

TARGET_TRIPLE="$(rustc -vV | awk '/^host:/{print $2}')"
LIBDIR="$(rustc --print target-libdir)"
STATIC_LIB="$CARGO_TARGET_DIR/debug/librbx_tool.a"
test -f "$STATIC_LIB"

# 3) Link & run from C. Vendored Luau is C++, so link the platform C++ runtime after the
#    archive (`-lstdc++` on GNU/Linux, `-lc++` on Apple). With `-C prefer-dynamic`, also
#    link the toolchain's shared libstd. Keep these AFTER `librbx_tool.a` for one-pass ld.
case "$(uname -s)" in
  Darwin) EXTRA_LIBS=(-lc++ -lpthread -ldl -lm) ;;
  *)      EXTRA_LIBS=(-lstdc++ -lpthread -ldl -lm) ;;
esac
if [[ "${RUSTFLAGS:-}" == *"prefer-dynamic"* ]]; then
  STD_SO="$(find "$LIBDIR" -maxdepth 1 -name 'libstd-*.so' | head -n 1)"
  if [[ -n "$STD_SO" ]]; then
    EXTRA_LIBS+=("-L$LIBDIR" "-l:$(basename "$STD_SO")" "-Wl,-rpath,$LIBDIR")
  fi
fi

"$CC_BIN" -std=c11 -O2 -Wall -Wextra -Werror \
  -I"$INCLUDE_DIR" "$ROOT/scripts/ffi_smoke.c" "$STATIC_LIB" \
  "${EXTRA_LIBS[@]}" -o "$WORK/ffi_smoke"
"$WORK/ffi_smoke"
echo "host target: $TARGET_TRIPLE"

# The host static archive is ~90 MB; remove it on small tmpfs CI runners unless kept explicitly.
if [[ "${KEEP_HOST_STATICLIB:-0}" != "1" ]]; then
  rm -f "$STATIC_LIB"
fi
