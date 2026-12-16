#!/bin/bash
# Private Apple clients built from a single checkout. Never installs or publishes.
set -euo pipefail
umask 077
cd "$(dirname "$0")/.."
test "$(uname -s)-$(uname -m)" = Darwin-arm64
mode=${1:-test}
case "$mode" in test|release|all) ;; *) exit 2;; esac
export PATH="$HOME/.cargo/bin:/opt/homebrew/bin:$PATH"
export MACOSX_DEPLOYMENT_TARGET=13.0 RZ_TAILSCALE_MACOS=13.0 IPHONEOS_DEPLOYMENT_TARGET=17.0
export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-2}"
cache="$HOME/.cache/remote-zen"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$cache/macos-target}"
export TMPDIR="$HOME/.cache/tmp"
mkdir -p "$TMPDIR" "$CARGO_TARGET_DIR"
sha=$(git rev-parse HEAD)
test -z "$(git status --porcelain --untracked-files=no)"
git submodule update --init -- third_party/libtailscale
test "$(git rev-parse HEAD:third_party/libtailscale)" = "$(git -C third_party/libtailscale rev-parse HEAD)"
test -z "$(git -C third_party/libtailscale status --porcelain --untracked-files=no)"
work=$(mktemp -d "$TMPDIR/mobilzoom.XXXXXXXX")
sim=
cleanup_sim() {
    if [ -n "$sim" ]; then
        xcrun simctl shutdown "$sim" >/dev/null 2>&1 || true
        xcrun simctl delete "$sim" || true
        sim=
    fi
}
trap 'cleanup_sim; rm -rf "$work"' EXIT
out="$cache/builds/$sha"
mkdir -p "$out"
echo "Mobilzoom 1.1 source $sha ($mode)"
(
    cd third_party/libtailscale
    test -f libtailscale_macos13.0_arm64.a || GOOS=darwin GOARCH=arm64 CGO_ENABLED=1 CC="clang -arch arm64" \
        CGO_CFLAGS="-mmacos-version-min=13.0" CGO_LDFLAGS="-mmacos-version-min=13.0" \
        go build -buildmode=c-archive -o libtailscale_macos13.0_arm64.a
    if [ "$mode" != release ]; then make libtailscale_ios_sim_arm64.a; fi
    if [ "$mode" != test ]; then make libtailscale_ios.a; fi
)
git archive HEAD apple/App apple/ZoomTests apple/project.yml apple/Mobilzoom.svg | tar -xf - -C "$work"
apple="$work/apple"
mkdir -p "$apple/Generated" "$work/headers"
swift scripts/mobilzoom-icons.swift "$apple"
(
    cd core
    cargo test --locked --release -p rz-sync -p rz-net -p rz-vnc -p rz-common -p rz-ssh -p rz-core
    cargo build --locked --release -p rz-core --lib --features cli
    cargo run --locked --release --features cli -p rz-core --bin uniffi-bindgen -- \
        generate --library "$CARGO_TARGET_DIR/release/librz_core.dylib" --language swift --out-dir "$apple/Generated"
)
cp "$apple/Generated/rz_coreFFI.h" "$work/headers/"
cp "$apple/Generated/rz_coreFFI.modulemap" "$work/headers/module.modulemap"
slices=(-library "$CARGO_TARGET_DIR/release/librz_core.a" -headers "$work/headers")
build_slice() {
    cargo build --locked --release --manifest-path core/Cargo.toml -p rz-core --lib --target "$1"
    slices+=(-library "$CARGO_TARGET_DIR/$1/release/librz_core.a" -headers "$work/headers")
}
if [ "$mode" != release ]; then build_slice aarch64-apple-ios-sim; fi
if [ "$mode" != test ]; then build_slice aarch64-apple-ios; fi
xcodebuild -create-xcframework "${slices[@]}" -output "$apple/RzCore.xcframework"
cd "$apple"
xcodegen generate
flags=(-project RemoteZen.xcodeproj -derivedDataPath "$work/Derived"
        -clonedSourcePackagesDirPath "$cache/swift-packages" -jobs "$CARGO_BUILD_JOBS" -skipPackageUpdates)
xcodebuild "${flags[@]}" -scheme RemoteZen -configuration Release -destination 'platform=macOS,arch=arm64' \
    ARCHS=arm64 ONLY_ACTIVE_ARCH=YES CODE_SIGN_IDENTITY=- CODE_SIGNING_ALLOWED=YES \
    CODE_SIGN_STYLE=Manual CODE_SIGN_INJECT_BASE_ENTITLEMENTS=NO DEVELOPMENT_TEAM= build
mac="$work/Derived/Build/Products/Release/RemoteZen.app"
codesign --verify --deep --strict "$mac"
test "$(plutil -extract CFBundleIdentifier raw -o - "$mac/Contents/Info.plist")" = no.erlingowe.remotezen
test "$(plutil -extract CFBundleDisplayName raw -o - "$mac/Contents/Info.plist")" = Mobilzoom
codesign -d --entitlements :- "$mac" 2>/dev/null | python3 -c '
import plistlib,sys
e=plistlib.loads(sys.stdin.buffer.read())
assert all(e.get(k) is True for k in ("com.apple.security.app-sandbox","com.apple.security.network.client","com.apple.security.network.server"))
assert not e.get("com.apple.security.get-task-allow", False)'
echo "Verified sandboxed Mac application"
if [ "$mode" != release ]; then
    # Compile once before starting a cold simulator. Compiling during the first
    # boot competes for memory with the simulator on smaller development Macs.
    xcodebuild "${flags[@]}" -scheme DesktopZoomTests -configuration Debug \
        -destination "generic/platform=iOS Simulator" ARCHS=arm64 build-for-testing
    runtime=$(xcrun simctl list runtimes --json | python3 -c 'import json,sys;print([r["identifier"] for r in json.load(sys.stdin)["runtimes"] if "iOS" in r["identifier"] and r["isAvailable"]][-1])')
    for model in ${MOBILZOOM_SIMULATORS:-iPhone-17 iPad-mini-A17-Pro}; do
        case "$model" in iPhone-17|iPad-mini-A17-Pro|iPhone-SE-3rd-generation) ;; *) exit 2;; esac
        sim=$(xcrun simctl create "Mobilzoom-${sha:0:8}-$model" "com.apple.CoreSimulator.SimDeviceType.$model" "$runtime")
        echo "Testing private simulator $model"
        xcrun simctl boot "$sim"
        xcrun simctl bootstatus "$sim" -b
        bundle="$out/$model-$(date +%s).xcresult"
        xcodebuild "${flags[@]}" -scheme DesktopZoomTests -configuration Debug -destination "platform=iOS Simulator,id=$sim" \
            -parallel-testing-enabled NO -resultBundlePath "$bundle" test-without-building
        cleanup_sim
    done
fi
if [ "$mode" != test ]; then
    xcodebuild "${flags[@]}" -scheme RemoteZen -configuration Release -destination generic/platform=iOS \
        CODE_SIGNING_ALLOWED=NO CODE_SIGNING_REQUIRED=NO build
    ios="$work/Derived/Build/Products/Release-iphoneos/RemoteZen.app"
    test "$(plutil -extract CFBundleIdentifier raw -o - "$ios/Info.plist")" = no.hallgeirg.mobilzoom
    test "$(plutil -extract CFBundleDisplayName raw -o - "$ios/Info.plist")" = Mobilzoom
    test ! -e "$out/Mobilzoom-unsigned.app" && test ! -e "$out/RemoteZen.app" || exit 1
    ditto "$ios" "$out/Mobilzoom-unsigned.app"
    ditto "$mac" "$out/RemoteZen.app"
    codesign --verify --deep --strict "$out/RemoteZen.app"
    shasum -a 256 "$out/RemoteZen.app/Contents/MacOS/RemoteZen" "$out/Mobilzoom-unsigned.app/RemoteZen"
fi
echo "Completed Mobilzoom build $mode at $sha"
