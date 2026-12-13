#!/bin/bash
# Builds the Rust core for macOS, iOS and the iOS simulator, generates the Swift
# bindings and packages everything as apple/RzCore.xcframework.
# Usage: scripts/build-core.sh [debug|release]   (default: release)
set -euo pipefail
cd "$(dirname "$0")/.."
PROFILE=${1:-release}
FLAG=$([ "$PROFILE" = release ] && echo --release || echo "")
TS=third_party/libtailscale
MACOS_MIN=13.0
export MACOSX_DEPLOYMENT_TARGET=$MACOS_MIN IPHONEOS_DEPLOYMENT_TARGET=17.0

# Tailscale's library, once per platform.
for lib in libtailscale_ios.a libtailscale_ios_sim_arm64.a; do
  [ -f "$TS/$lib" ] || (cd "$TS" && make "$lib" >/dev/null)
done
# The Mac's, once per processor (Apple silicon, Intel), for the oldest macOS the app
# supports. Named for both, so a library built for another macOS isn't picked up.
for arch in arm64 x86_64; do
  lib=$TS/libtailscale_macos${MACOS_MIN}_$arch.a
  [ -f "$lib" ] && continue
  echo "== libtailscale for macOS $MACOS_MIN $arch"
  goarch=$([ $arch = arm64 ] && echo arm64 || echo amd64)
  (cd "$TS" && GOOS=darwin GOARCH=$goarch CGO_ENABLED=1 CC="clang -arch $arch" \
    CGO_CFLAGS="-mmacos-version-min=$MACOS_MIN" CGO_LDFLAGS="-mmacos-version-min=$MACOS_MIN" \
    go build -buildmode=c-archive -o "libtailscale_macos${MACOS_MIN}_$arch.a")
done
export RZ_TAILSCALE_MACOS=$MACOS_MIN

# Cargo doesn't rebuild for a new MACOSX_DEPLOYMENT_TARGET: start the Mac targets over.
STAMP=core/target/.macos-min
if [ "$(cat $STAMP 2>/dev/null)" != "$MACOS_MIN" ]; then
  rm -rf core/target/{aarch64,x86_64}-apple-darwin/$PROFILE
  mkdir -p core/target && echo "$MACOS_MIN" > $STAMP
fi

TARGETS=(aarch64-apple-darwin x86_64-apple-darwin aarch64-apple-ios aarch64-apple-ios-sim)
for t in "${TARGETS[@]}"; do
  echo "== rz-core for $t ($PROFILE)"
  cargo build $FLAG -q -p rz-core --lib --target "$t" --manifest-path core/Cargo.toml
done
# One Mac library for both processors.
MAC=core/target/universal-apple-darwin/$PROFILE
mkdir -p "$MAC"
lipo -create core/target/{aarch64,x86_64}-apple-darwin/$PROFILE/librz_core.a -output "$MAC/librz_core.a"

OUT=apple/Generated
mkdir -p "$OUT"
echo "== Swift bindings"
(cd core && cargo run -q --release --features cli -p rz-core --bin uniffi-bindgen -- \
  generate --library "target/aarch64-apple-darwin/$PROFILE/librz_core.dylib" --language swift --out-dir "../$OUT")

HDR=$(mktemp -d)
cp "$OUT/rz_coreFFI.h" "$HDR/"
sed 's/module rz_coreFFI/module rz_coreFFI/' "$OUT/rz_coreFFI.modulemap" > "$HDR/module.modulemap"

rm -rf apple/RzCore.xcframework
args=()
args+=(-library "$MAC/librz_core.a" -headers "$HDR")
for t in aarch64-apple-ios aarch64-apple-ios-sim; do args+=(-library "core/target/$t/$PROFILE/librz_core.a" -headers "$HDR"); done
xcodebuild -create-xcframework "${args[@]}" -output apple/RzCore.xcframework >/dev/null
rm -rf "$HDR"
echo "== apple/RzCore.xcframework"
du -sh apple/RzCore.xcframework/*/ 2>/dev/null
