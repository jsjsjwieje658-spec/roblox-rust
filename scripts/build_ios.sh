#!/usr/bin/env bash
# Build `librbx_tool.a` (C ABI v1) for iOS on macOS with Xcode Command Line Tools.
#
# Usage (on macOS):
#   rustup target add aarch64-apple-ios
#   ./scripts/build_ios.sh                       # device arm64 -> ios/dist/device/
#   BUILD_SIMULATOR=1 ./scripts/build_ios.sh     # + fat simulator staticlib (arm64 + x86_64)
#
# Environment:
#   IPHONEOS_DEPLOYMENT_TARGET   default 14.0 (original IPA floor; raise if your Xcode requires)
#   CARGO_TARGET_DIR             default $ROOT/target-ios
#   CARGO_JOBS                   default 2
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

if [[ "$(uname -s)" != "Darwin" ]]; then
  echo "error: building/linking an iOS staticlib requires macOS + Xcode SDK (xcrun)." >&2
  echo "       On Linux you can only run: cargo check -p rbx-runtime --no-default-features --target aarch64-apple-ios" >&2
  exit 2
fi

XCODE_SDK_PATH="$(xcrun --sdk iphoneos --show-sdk-path)"
export IPHONEOS_DEPLOYMENT_TARGET="${IPHONEOS_DEPLOYMENT_TARGET:-14.0}"
: "${CARGO_TARGET_DIR:=$ROOT/target-ios}"
: "${CARGO_JOBS:=2}"
export CARGO_TARGET_DIR
unset RUSTFLAGS CARGO_ENCODED_RUSTFLAGS

DIST="$ROOT/ios/dist"
mkdir -p "$DIST/device/lib" "$DIST/include"
cp "$ROOT/ios/include/rbx_lowspec_core.h" "$DIST/include/"

apple_arch() {
  case "$1" in
    aarch64) printf 'arm64' ;;
    *)       printf '%s' "$1" ;;
  esac
}

# Join argv with ASCII Unit Separator (0x1f) for CARGO_ENCODED_RUSTFLAGS (portable bash, no GNU sed).
encode_rustflags() {
  local IFS=$'\x1f'
  printf '%s' "$*"
}

build_one() {
  local target="$1" sdk="$2" flavor="$3"
  local raw_arch="${target%%-apple*}"
  local arch
  arch="$(apple_arch "$raw_arch")"
  local tvar linker_var
  tvar="$(printf '%s' "$target" | tr '-' '_')"
  linker_var="CARGO_TARGET_$(printf '%s' "$target" | tr 'a-z-' 'A-Z_')_LINKER"

  local sdk_path clang clangxx ar_bin min_flag
  sdk_path="$(xcrun --sdk "$sdk" --show-sdk-path)"
  clang="$(xcrun --sdk "$sdk" --find clang)"
  clangxx="$(xcrun --sdk "$sdk" --find clang++)"
  ar_bin="$(xcrun --sdk "$sdk" --find ar)"
  if [[ "$flavor" == "sim" ]]; then
    min_flag="-mios-simulator-version-min=$IPHONEOS_DEPLOYMENT_TARGET"
  else
    min_flag="-miphoneos-version-min=$IPHONEOS_DEPLOYMENT_TARGET"
  fi

  echo "==> $target (arch=$arch, min iOS $IPHONEOS_DEPLOYMENT_TARGET, SDK $sdk_path)"
  export "CC_${tvar}=$clang" "CXX_${tvar}=$clangxx" "AR_${tvar}=$ar_bin"
  export "CFLAGS_${tvar}=-arch $arch -isysroot $sdk_path $min_flag -O2"
  export "CXXFLAGS_${tvar}=-arch $arch -isysroot $sdk_path $min_flag -O2 -std=c++17"
  export "$linker_var=$clang"
  # Disable embedded LLVM bitcode for locally compiled crates (Apple removed bitcode in
  # Xcode 14+). Note: rustup's prebuilt std/core rlibs still contain __LLVM bitcode sections;
  # Apple `ld` ignores them when Enable Bitcode = NO (verified by scripts/ios_link_probe.c
  # in CI), while older Apple `nm` may print "Unknown attribute kind" — use llvm-nm from
  # `rustup component add llvm-tools` when auditing the raw .a on macOS.
  CARGO_ENCODED_RUSTFLAGS="$(encode_rustflags \
    "-Cembed-bitcode=no" \
    "-Clink-arg=-arch" "-Clink-arg=$arch" \
    "-Clink-arg=-isysroot" "-Clink-arg=$sdk_path" \
    "-Clink-arg=$min_flag")"
  export CARGO_ENCODED_RUSTFLAGS

  rustup target add "$target"
  cargo rustc -j "$CARGO_JOBS" -p rbx-tool --lib --release \
    --target "$target" --crate-type staticlib
}

build_one aarch64-apple-ios iphoneos device
cp "$CARGO_TARGET_DIR/aarch64-apple-ios/release/librbx_tool.a" "$DIST/device/lib/librbx_tool.a"
lipo -info "$DIST/device/lib/librbx_tool.a"

if [[ "${BUILD_SIMULATOR:-0}" == "1" ]]; then
  build_one aarch64-apple-ios-sim iphonesimulator sim
  build_one x86_64-apple-ios iphonesimulator sim
  mkdir -p "$DIST/simulator/lib"
  lipo -create \
    "$CARGO_TARGET_DIR/aarch64-apple-ios-sim/release/librbx_tool.a" \
    "$CARGO_TARGET_DIR/x86_64-apple-ios/release/librbx_tool.a" \
    -output "$DIST/simulator/lib/librbx_tool.a"
  lipo -info "$DIST/simulator/lib/librbx_tool.a"
fi

cat > "$DIST/LINKING.txt" <<EOF
Xcode target settings:
  - Link Binary With Libraries: librbx_tool.a (device slice for iOS Device, simulator slice for Simulator)
  - Other Linker Flags: -lc++ -framework Metal -framework MetalKit -framework UIKit -framework Foundation
  - Library Search Paths: \$(PROJECT_DIR)/../ios/dist/device/lib (device)
  - Import Paths (Swift): \$(PROJECT_DIR)/../ios/LowSpecCore   (module.modulemap -> RbxLowSpecC, RbxLowSpecMetalBridge)
  - Compile Sources: add ios/LowSpecCore/RbxMetalFormats.m (maps plan format names to SDK MTLPixelFormat constants)
  - Enable Bitcode: NO (bitcode was removed by Apple; Rust built with -Cembed-bitcode=no)
  - Architectures: arm64 for physical devices (iPhone 6s / SE1 / iPad Air 2 / mini 4 and newer)
Built with IPHONEOS_DEPLOYMENT_TARGET=$IPHONEOS_DEPLOYMENT_TARGET using SDK $XCODE_SDK_PATH
EOF

echo "Done. See $DIST/LINKING.txt and ios/LowSpecCore/README.md."
