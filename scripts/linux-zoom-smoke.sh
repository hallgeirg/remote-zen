#!/usr/bin/env bash
# Exercise a local release without access to the caller's display, credentials
# or tailnet. Usage: scripts/linux-zoom-smoke.sh dist/remote-zen-*.tar.gz
set -euo pipefail
umask 077
package=$(realpath "${1:?Supply the local Linux release archive}")
test -f "$package"
cd "$(dirname "$0")/.."
export TMPDIR="${TMPDIR:-$HOME/.cache/tmp}"
mkdir -p -m 700 "$TMPDIR"
private=$(mktemp -d "$TMPDIR/gui.XXXXXX")
trap 'rm -rf -- "$private"' EXIT
xml=$(find "${CARGO_HOME:-$HOME/.cargo}/registry/src" -path '*/wayland-protocols-wlr-*/wlr-protocols/unstable/wlr-virtual-pointer-unstable-v1.xml' -print -quit)
test -f "$xml"
mkdir -m 700 "$private/run" "$private/bin" "$private/data"
ln -s /usr/bin/false "$private/bin/tailscale"
# Only pass the headless display settings and the test dependencies to the
# child bus. Do not inherit WAYLAND_SOCKET or another connection to a user seat.
env -i HOME="$private" PATH="$private/bin:$(dirname "$(command -v sway)"):/usr/bin:/bin" \
    LD_LIBRARY_PATH="${RZ_SWAY_LIB:-}" XDG_CONFIG_HOME="$private/config" XDG_CACHE_HOME="$private/cache" \
    XDG_DATA_HOME="$private/data" XDG_RUNTIME_DIR="$private/run" TMPDIR="$private" \
    WLR_BACKENDS=headless WLR_RENDERER=pixman WLR_LIBINPUT_NO_DEVICES=1 WLR_HEADLESS_OUTPUTS=1 \
    LIBGL_ALWAYS_SOFTWARE=1 XDG_CURRENT_DESKTOP=sway WINIT_UNIX_BACKEND=wayland GDK_BACKEND=wayland \
    RZ_VIRTUAL_POINTER_XML="$xml" dbus-run-session -- bash -s -- "$package" <<'PRIVATE'
set -euo pipefail
cat > "$HOME/sway.conf" <<'CONF'
xwayland disable
output HEADLESS-1 mode 1100x760
default_border none
focus_follows_mouse no
CONF
sway -c "$HOME/sway.conf" > "$HOME/sway.log" 2>&1 &
compositor=$!
trap 'kill "$compositor" 2>/dev/null || true; wait "$compositor" 2>/dev/null || true' EXIT
for i in $(seq 1 90); do
  SWAYSOCK=$(find "$XDG_RUNTIME_DIR" -maxdepth 1 -type s -name 'sway-ipc.*.sock' -print -quit)
  WAYLAND_DISPLAY=$(find "$XDG_RUNTIME_DIR" -maxdepth 1 -name 'wayland-[0-9]*' -type s -printf '%f' -quit)
  if test -n "$SWAYSOCK" && test -n "$WAYLAND_DISPLAY"; then break; fi
  kill -0 "$compositor" 2>/dev/null || { tail -5 "$HOME/sway.log"; exit 4; }
  sleep .1
done
test -n "$SWAYSOCK"; test -S "$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY"; export SWAYSOCK WAYLAND_DISPLAY
swaymsg -r -t get_outputs | python3 -c 'import json,sys; assert [o["name"] for o in json.load(sys.stdin)]==["HEADLESS-1"]; print("Private headless display verified")'
scripts/linux-smoke.sh "$1" "$HOME/fixture.png"
tar -xf "$1" -C "$HOME"
python3 -B scripts/test-linux-zoom.py "$HOME"/remote-zen-*-x86_64-linux
PRIVATE
