#!/usr/bin/env bash
# The local macOS-only build. Stages XcodeGen outputs entirely outside the
# checkout and does not sign for distribution, install or launch the app.
set -euo pipefail
cd "$(dirname "$0")/.."
[ "$(uname -s)-$(uname -m)" = Darwin-arm64 ]
export PATH="$HOME/.cargo/bin:/opt/homebrew/bin:$PATH"
export MACOSX_DEPLOYMENT_TARGET=13.0 RZ_TAILSCALE_MACOS=13.0
export TMPDIR="${TMPDIR:-$HOME/.cache/tmp}"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$HOME/.cache/remote-zen/macos-target}"
export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-3}"
mkdir -p "$TMPDIR" "$CARGO_TARGET_DIR"
work=$(mktemp -d "$TMPDIR/remote-zen-mac.XXXXXX")
trap 'rm -rf -- "$work"' EXIT
test -z "$(git status --porcelain --untracked-files=no)"
sha=$(git rev-parse HEAD)
git submodule update --init -- third_party/libtailscale
test "$(git rev-parse HEAD:third_party/libtailscale)" = "$(git -C third_party/libtailscale rev-parse HEAD)"
test -z "$(git -C third_party/libtailscale status --porcelain --untracked-files=no)"
echo "Building native macOS client at $sha"
(cd third_party/libtailscale && GOOS=darwin GOARCH=arm64 CGO_ENABLED=1 CC="clang -arch arm64" \
    CGO_CFLAGS="-mmacos-version-min=13.0" CGO_LDFLAGS="-mmacos-version-min=13.0" \
    go build -buildmode=c-archive -o libtailscale_macos13.0_arm64.a)
git archive HEAD apple/App apple/ZoomTests apple/project.yml apple/Mobilzoom.svg | tar -xf - -C "$work"
apple="$work/apple"
mkdir -p "$apple/Generated" "$work/headers"
swift scripts/mobilzoom-icons.swift "$apple"
(
  cd core
  cargo test --locked --release -p rz-sync -p rz-net -p rz-vnc -p rz-common
  cargo build --locked --release -p rz-core --lib --features cli
  cargo run --locked --release --features cli -p rz-core --bin uniffi-bindgen -- \
    generate --library "$CARGO_TARGET_DIR/release/librz_core.dylib" --language swift --out-dir "$apple/Generated"
)
cp "$apple/Generated/rz_coreFFI.h" "$work/headers/"
cp "$apple/Generated/rz_coreFFI.modulemap" "$work/headers/module.modulemap"
xcodebuild -create-xcframework -library "$CARGO_TARGET_DIR/release/librz_core.a" \
    -headers "$work/headers" -output "$apple/RzCore.xcframework"
(
  cd "$apple"
  xcodegen generate
  xcodebuild -scheme RemoteZen -configuration Release -project RemoteZen.xcodeproj \
      -destination 'platform=macOS,arch=arm64' -derivedDataPath "$work/Derived" \
      -clonedSourcePackagesDirPath "$HOME/.cache/remote-zen/swift-packages" \
      -jobs "$CARGO_BUILD_JOBS" ARCHS=arm64 ONLY_ACTIVE_ARCH=YES CODE_SIGN_IDENTITY=- \
      CODE_SIGNING_ALLOWED=YES CODE_SIGN_STYLE=Manual CODE_SIGN_INJECT_BASE_ENTITLEMENTS=NO DEVELOPMENT_TEAM= build
)
app="$work/Derived/Build/Products/Release/RemoteZen.app"
codesign --verify --deep --strict "$app"
test "$(plutil -extract CFBundleIdentifier raw -o - "$app/Contents/Info.plist")" = no.erlingowe.remotezen
codesign -d --entitlements :- "$app" 2>/dev/null | python3 -c '
import plistlib,sys
entitlements=plistlib.loads(sys.stdin.buffer.read())
assert all(entitlements.get(k) is True for k in ("com.apple.security.app-sandbox",
    "com.apple.security.network.client", "com.apple.security.network.server"))
assert not entitlements.get("com.apple.security.get-task-allow", False)
'
out="$HOME/.cache/remote-zen/builds/$sha"
mkdir -p "$out"
test ! -e "$out/RemoteZen.app"
ditto "$app" "$out/RemoteZen.app"
codesign --verify --deep --strict "$out/RemoteZen.app"
shasum -a 256 "$out/RemoteZen.app/Contents/MacOS/RemoteZen"
