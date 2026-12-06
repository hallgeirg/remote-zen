#!/bin/bash
# Builds the Rust core for macOS, iOS and the iOS simulator, generates the Swift
# bindings and packages everything as apple/RzCore.xcframework.
# Usage: scripts/build-core.sh [debug|release]   (default: release)
set -euo pipefail
cd "$(dirname "$0")/.."
PROFILE=${1:-release}
FLAG=$([ "$PROFILE" = release ] && echo --release || echo "")
TS=third_party/libtailscale
export MACOSX_DEPLOYMENT_TARGET=14.0 IPHONEOS_DEPLOYMENT_TARGET=17.0

# Tailscale's library, once per platform.
for lib in libtailscale.a libtailscale_ios.a libtailscale_ios_sim_arm64.a; do
  [ -f "$TS/$lib" ] || (cd "$TS" && make "$lib" >/dev/null)
done

TARGETS=(aarch64-apple-darwin aarch64-apple-ios aarch64-apple-ios-sim)
for t in "${TARGETS[@]}"; do
  echo "== rz-core for $t ($PROFILE)"
  cargo build $FLAG -q -p rz-core --lib --target "$t" --manifest-path core/Cargo.toml
done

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
for t in "${TARGETS[@]}"; do args+=(-library "core/target/$t/$PROFILE/librz_core.a" -headers "$HDR"); done
xcodebuild -create-xcframework "${args[@]}" -output apple/RzCore.xcframework >/dev/null
rm -rf "$HDR"
echo "== apple/RzCore.xcframework"
du -sh apple/RzCore.xcframework/*/ 2>/dev/null
