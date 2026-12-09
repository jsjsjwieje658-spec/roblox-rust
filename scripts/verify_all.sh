#!/usr/bin/env bash
# Reproducible verification gate for the Rust workspace + C ABI + optional real-IPA audit.
#
#   ./scripts/verify_all.sh
#   RBX_TEST_IPA=/path/to/app.ipa \
#   RBX_TEST_EXPORTED_DIR=/path/to/exported/Payload/Roblox.app/Frameworks/RobloxLib.framework \
#     ./scripts/verify_all.sh
#
# Small-RAM hosts: if `/tmp` is tmpfs (which consumes RAM), prefer local disk such as
#   CARGO_TARGET_DIR=/var/tmp/rbx-target TMPDIR=/var/tmp CARGO_JOBS=1 ./scripts/verify_all.sh
# Avoid network/FUSE mounts for Cargo target directories.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

: "${CARGO_TARGET_DIR:=/tmp/rbx-target}"
: "${CARGO_JOBS:=1}"
: "${CARGO_INCREMENTAL:=0}"
: "${TMPDIR:=/tmp}"
export CARGO_TARGET_DIR CARGO_INCREMENTAL TMPDIR

# If the caller opts into `-C prefer-dynamic` on Linux, make test/run binaries find libstd.
if [[ "${RUSTFLAGS:-}" == *"prefer-dynamic"* ]]; then
  export LD_LIBRARY_PATH="$(rustc --print target-libdir):${LD_LIBRARY_PATH:-}"
fi

step() { printf '\n\033[1m==> %s\033[0m\n' "$*"; }

step "1/7 rustfmt"
cargo fmt --all -- --check

step "2/7 clippy (workspace, all targets, -D warnings)"
cargo clippy -j "$CARGO_JOBS" --workspace --all-targets -- -D warnings

step "3/7 workspace unit + integration + property tests"
cargo test -j "$CARGO_JOBS" --workspace

step "4/7 pure core without Luau (no-default-features)"
cargo test -j "$CARGO_JOBS" -p rbx-runtime --no-default-features

step "5/7 C11/C++17 header + real C staticlib smoke test + safe-extractor unit tests"
./scripts/test_c_abi_host.sh
PYTHONDONTWRITEBYTECODE=1 python3 -m unittest discover -s scripts -p 'test_*.py' -v

step "6/7 pure-Rust aarch64-apple-ios type check (no Apple SDK link)"
if rustc --print target-list | grep -qx 'aarch64-apple-ios'; then
  if rustup target list --installed 2>/dev/null | grep -qx 'aarch64-apple-ios' \
     || [[ -d "$(rustc --print sysroot)/lib/rustlib/aarch64-apple-ios" ]]; then
    # Unset host-only prefer-dynamic for the cross-target check.
    RUSTFLAGS="" CARGO_ENCODED_RUSTFLAGS="" \
      cargo check -j "$CARGO_JOBS" -p rbx-runtime --no-default-features --target aarch64-apple-ios
    if command -v xcrun >/dev/null 2>&1; then
      RUSTFLAGS="" CARGO_ENCODED_RUSTFLAGS="" \
        cargo check -j "$CARGO_JOBS" -p rbx-ipa --target aarch64-apple-ios
    else
      echo "note: rbx-ipa/rbx-place iOS builds need Apple clang + xcrun (blake3 cc glue, zstd-sys;"
      echo "      rbx-tool also compiles vendored Luau C++). Run scripts/build_ios.sh on macOS."
    fi
  else
    echo "note: rust-std for aarch64-apple-ios not installed; run 'rustup target add aarch64-apple-ios' to enable"
  fi
fi

step "7/7 optional real-IPA & preserved-tree verification"
if [[ -n "${RBX_TEST_IPA:-}" && -f "${RBX_TEST_IPA:-}" ]]; then
  RBX_TEST_IPA="$RBX_TEST_IPA" \
    cargo test -j 1 -p rbx-place --test place_tests real_ipa -- --ignored --nocapture
  mkdir -p reports/devices
  cargo run -j "$CARGO_JOBS" -p rbx-tool --bin rbx-tool -- \
    audit-ipa "$RBX_TEST_IPA" --machine "${RBX_AUDIT_MACHINE:-iPhone8,4}" \
    --max-compile "${RBX_MAX_COMPILE:-2000}" --out-dir reports > /dev/null
  if [[ -n "${RBX_TEST_EXPORTED_DIR:-}" && -d "${RBX_TEST_EXPORTED_DIR:-}" ]]; then
    RBX_TEST_EXPORTED_DIR="$RBX_TEST_EXPORTED_DIR" \
      cargo test -j 1 -p rbx-place --test place_tests real_exported_tree -- --ignored --nocapture
  fi
else
  echo "note: set RBX_TEST_IPA to run the 31-model real-IPA integration test and refresh reports/*.json"
fi

echo
echo "verify_all: PASS"
