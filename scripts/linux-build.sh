#!/bin/bash
# Builds and tests Remote Zen for Linux (core/rz-linux, a VNC viewer), and packs
# the release into dist/remote-zen-<version>-x86_64-linux.tar.gz.
#   scripts/linux-build.sh                 test + release build + package
# Rust from rustup (~/.cargo/bin); set CARGO_BUILD_JOBS to limit parallel jobs.
# Builds into $CARGO_TARGET_DIR (default core/target). Offline after `cargo fetch`.
set -euo pipefail
cd "$(dirname "$0")/.."
ROOT=$PWD
export PATH="$HOME/.cargo/bin:$PATH"
cargo --version
TARGET=${CARGO_TARGET_DIR:-$ROOT/core/target}
export CARGO_TARGET_DIR=$TARGET

echo "== fetch"
cargo fetch --locked --manifest-path core/Cargo.toml
echo "== test rz-linux (session layer against the local test screen) and rz-vnc"
cargo test --locked --offline --manifest-path core/Cargo.toml -p rz-linux -p rz-vnc -p rz-common -p rz-sync
echo "== release build"
cargo build --locked --offline --release --manifest-path core/Cargo.toml -p rz-linux --bin remote-zen --example test_screen

cargo build --locked --offline --release --manifest-path core/Cargo.toml -p rz-sync --bin mobile-relay

VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' core/rz-linux/Cargo.toml | head -1)
COMMIT=$(git rev-parse --short=12 HEAD 2>/dev/null || echo unknown)
NAME=remote-zen-$VERSION-x86_64-linux
STAGE=$(mktemp -d "${TMPDIR:-$HOME/.cache/tmp}/rz-pack.XXXXXX")
trap 'rm -rf "$STAGE"' EXIT
mkdir -p "$STAGE/$NAME/bin" "$STAGE/$NAME/share/applications" "$STAGE/$NAME/libexec"
install -m 755 "$TARGET/release/remote-zen" "$STAGE/$NAME/bin/remote-zen"
install -m 755 "$TARGET/release/examples/test_screen" "$STAGE/$NAME/libexec/remote-zen-test-screen"
install -m 755 "$TARGET/release/mobile-relay" "$STAGE/$NAME/libexec/mobile-relay"
strip "$STAGE/$NAME/libexec/mobile-relay" "$STAGE/$NAME/bin/remote-zen" "$STAGE/$NAME/libexec/remote-zen-test-screen"
install -Dm644 apple/Mobilzoom.svg "$STAGE/$NAME/share/icons/hicolor/scalable/apps/mobilzoom.svg"
install -Dm644 scripts/mobilzoom-relay.service "$STAGE/$NAME/share/systemd/user/mobilzoom-relay.service"
install -Dm644 docs/DESKTOP-SYNC.md "$STAGE/$NAME/share/doc/mobilzoom/DESKTOP-SYNC.md"
cp LICENSE "$STAGE/$NAME/LICENSE"
cat > "$STAGE/$NAME/share/applications/remote-zen.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=Mobilzoom
Icon=mobilzoom
Comment=Connect to VNC desktops on your Tailscale network
Exec=remote-zen
Terminal=false
Categories=Network;RemoteAccess;
StartupWMClass=remote-zen
EOF
cat > "$STAGE/$NAME/README.txt" <<EOF
Mobilzoom 1.1 for Linux (Remote Zen core $VERSION, commit $COMMIT)

Spread two fingers over the desktop to zoom on supported Wayland touchpads.
Ctrl+scroll or + and - also zoom, up to 8x. Click Zoom to drag the view.
Done keeps the current view and resumes remote control. Fit shows the entire
desktop. The remote computer keeps its original screen resolution.

Run:            bin/remote-zen
Connect now:    bin/remote-zen --connect HOST[:PORT]  (port 5900 if none)
Test screen:    libexec/remote-zen-test-screen 120    (prints PORT n, 127.0.0.1 only)
                bin/remote-zen --connect 127.0.0.1:n

For automatic discovery, install the Tailscale CLI and start tailscaled on
Linux. Mobilzoom reads this computer's Tailscale session every 20 seconds
while the device list is open. Choose All devices to include shared computers,
phones and Remote Zen nodes. Online indicates network presence only.

Sign in to Tailscale opens the system browser via xdg-open. If Linux requires
administrator permission, run sudo tailscale up in a terminal and click Refresh.
Discovery uses the coreutils timeout command. Manual VNC works without Tailscale.

Select a computer and use its own Screen Sharing or VNC account. Changing
the host clears the password. Cancel or press Escape to stop a connection.

Remember login is on by default. After a successful password login, the Linux
Secret Service keyring stores one username and password per Tailscale node
(or manual address) and port. Select the desktop again and press Connect.
Type a new password to replace it on success. Forget removes that login.
Uncheck Remember login to enter a login without saving or using a stored one.
Your keyring belongs to this Linux account. If it is locked or unavailable,
you can still enter credentials manually. Desktop sync is off by default.
For an enrolled desktop, Mobilzoom shares an encrypted copy with each
enrolled computer and the optional paired iPhone. Forget here pauses sync
locally until you save again. See share/doc/mobilzoom/DESKTOP-SYNC.md.
Command-line autoconnect does not fetch a password.

The app needs libdbus-1. For login storage use a desktop Secret Service provider
such as GNOME Keyring with an unlocked default collection. TLS (VeNCrypt)
certificates are pinned in \$XDG_DATA_HOME/remote-zen/trust.txt after you accept
their fingerprint. A changed certificate is refused.
EOF
mkdir -p dist
tar -C "$STAGE" -czf "dist/$NAME.tar.gz" "$NAME"
echo "== artifact"
sha256sum "dist/$NAME.tar.gz" "$STAGE/$NAME/bin/remote-zen"
echo "== dynamic libraries the binary needs (GUI libraries load at run time)"
ldd "$STAGE/$NAME/bin/remote-zen"
"$STAGE/$NAME/bin/remote-zen" --version
echo "BUILD OK dist/$NAME.tar.gz commit $COMMIT"
