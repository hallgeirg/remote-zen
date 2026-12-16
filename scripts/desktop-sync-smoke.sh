#!/usr/bin/env bash
# Run only the ignored keyring test, in a disposable home with a private
# D-Bus and a private secrets daemon. No access to the desktop session.
set -euo pipefail
umask 077
: "${TMPDIR:=$HOME/.cache/tmp}"
export TMPDIR
mkdir -p "$TMPDIR"
test_bin=$(cargo test --locked --offline --manifest-path core/Cargo.toml \
  -p rz-linux --bin remote-zen --no-run --message-format=json | python3 -c '
import sys, json
for line in sys.stdin:
    msg = json.loads(line)
    if msg.get("executable") and msg.get("target", {}).get("name") == "remote-zen":
        print(msg["executable"])
')
test -x "$test_bin"
sandbox=$(mktemp -d "$TMPDIR/rz-private-XXXXXX")
cleanup() {
  if [ -n "${keyring_pid:-}" ]; then kill "$keyring_pid" 2>/dev/null || true; fi
  if [ -n "${bus_pid:-}" ]; then kill "$bus_pid" 2>/dev/null || true; fi
  rm -rf -- "$sandbox"
}
trap cleanup EXIT
export HOME="$sandbox" XDG_DATA_HOME="$sandbox/data" XDG_CONFIG_HOME="$sandbox/config"
export XDG_RUNTIME_DIR="$sandbox/runtime" XDG_CACHE_HOME="$sandbox/cache"
unset DISPLAY WAYLAND_DISPLAY DBUS_SESSION_BUS_ADDRESS GNOME_KEYRING_CONTROL SSH_AUTH_SOCK
mkdir -m 700 "$XDG_RUNTIME_DIR" "$XDG_DATA_HOME"
export DBUS_SESSION_BUS_ADDRESS="unix:path=$sandbox/bus"
bus_pid=$(dbus-daemon --session --fork --address="$DBUS_SESSION_BUS_ADDRESS" --print-pid=1)
export GNOME_KEYRING_CONTROL="$XDG_RUNTIME_DIR/keyring"
mkdir -m 700 "$GNOME_KEYRING_CONTROL"
head -c 24 /dev/urandom | base64 | gnome-keyring-daemon --foreground --login \
  --components=secrets --control-directory="$GNOME_KEYRING_CONTROL" >"$sandbox/daemon.log" 2>&1 &
keyring_pid=$!
export RZ_TEST_KEYRING_PID="$keyring_pid"
for ((i=0;i<100;i++)); do
  [ -S "$GNOME_KEYRING_CONTROL/control" ] && break
  sleep .05
done
gnome-keyring-daemon --start --components=secrets --control-directory="$GNOME_KEYRING_CONTROL" >/dev/null
busctl --address="$DBUS_SESSION_BUS_ADDRESS" --timeout=5s get-property \
  org.freedesktop.secrets /org/freedesktop/secrets org.freedesktop.Secret.Service Collections >/dev/null
"$test_bin" --ignored --exact credentials::sync::integration::isolated_secret_service
