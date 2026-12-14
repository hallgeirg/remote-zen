#!/bin/bash
# GUI smoke test for Remote Zen for Linux, inside the logged-in Wayland session:
# starts the local test screen (127.0.0.1, a port the system picks), opens the
# release app connected to it, and has the app save its own window as a PNG.
# Then checks the PNG: right format, window-sized, many colours (a picture, not
# a blank window).
#   scripts/linux-smoke.sh dist/remote-zen-<v>-x86_64-linux.tar.gz OUT.png
# Exit 0 pass, 1 fail, 77 no graphical session (GUI unverified).
set -uo pipefail
TARBALL=$1
OUT=$2
RUNTIME=${XDG_RUNTIME_DIR:-/run/user/$(id -u)}
WL=${WAYLAND_DISPLAY:-}
if [ -z "$WL" ]; then
  WL=$(ls "$RUNTIME" 2>/dev/null | grep -E '^wayland-[0-9]+$' | head -1)
fi
if [ -z "$WL" ] || [ ! -S "$RUNTIME/$WL" ]; then
  echo "GUI unverified: no Wayland session for $(id -un) under $RUNTIME"
  exit 77
fi
export XDG_RUNTIME_DIR=$RUNTIME WAYLAND_DISPLAY=$WL
WORK=$(mktemp -d "${TMPDIR:-$HOME/.cache/tmp}/rz-smoke.XXXXXX")
trap 'kill "$SCREEN_PID" 2>/dev/null; rm -rf "$WORK"' EXIT
tar -C "$WORK" -xzf "$TARBALL"
APP=$(ls -d "$WORK"/remote-zen-*/)
"$APP/libexec/remote-zen-test-screen" 90 > "$WORK/screen.out" &
SCREEN_PID=$!
for _ in $(seq 50); do grep -q '^PORT ' "$WORK/screen.out" && break; sleep 0.1; done
PORT=$(sed -n 's/^PORT //p' "$WORK/screen.out")
[ -n "$PORT" ] || { echo "FAIL test screen did not start"; exit 1; }
echo "test screen on 127.0.0.1:$PORT, session $WAYLAND_DISPLAY"
# A throwaway data folder, so the smoke run never touches the real trust store.
XDG_DATA_HOME="$WORK/data" "$APP/bin/remote-zen" --connect "127.0.0.1:$PORT" --smoke-screenshot "$OUT" --smoke-timeout 40
RC=$?
echo "app exit $RC"
[ "$RC" = 0 ] || { echo "FAIL app"; exit 1; }
python3 -I - "$OUT" <<'EOF'
import struct, sys, zlib
data = open(sys.argv[1], 'rb').read()
assert data[:8] == b'\x89PNG\r\n\x1a\n', 'not a PNG'
pos, idat, w = 8, b'', None
while pos < len(data):
    n, kind = struct.unpack('>I4s', data[pos:pos + 8]); body = data[pos + 8:pos + 8 + n]; pos += 12 + n
    if kind == b'IHDR':
        w, h, depth, ctype = struct.unpack('>IIBB', body[:10]); assert (depth, ctype) == (8, 6), (depth, ctype)
    elif kind == b'IDAT':
        idat += body
raw = zlib.decompress(idat); stride = w * 4; prev = bytearray(stride); colours = set(); pos = 0
for _ in range(h):
    f = raw[pos]; line = bytearray(raw[pos + 1:pos + 1 + stride]); pos += 1 + stride
    for i in range(stride):
        a = line[i - 4] if i >= 4 else 0; b = prev[i]; c = prev[i - 4] if i >= 4 else 0
        if f == 1: line[i] = (line[i] + a) & 255
        elif f == 2: line[i] = (line[i] + b) & 255
        elif f == 3: line[i] = (line[i] + (a + b) // 2) & 255
        elif f == 4:
            p = a + b - c; pa, pb, pc = abs(p - a), abs(p - b), abs(p - c)
            line[i] = (line[i] + (a if pa <= pb and pa <= pc else b if pb <= pc else c)) & 255
    for i in range(0, stride, 4): colours.add(bytes(line[i:i + 3]))
    prev = line
print(f'PNG {w}x{h}, {len(colours)} colours')
assert w >= 400 and h >= 300, 'window too small'
assert len(colours) >= 20, 'too few colours: the remote picture is not on screen'
# The test screen's first band, (B,G,R) 80,40,20 on the wire, is RGB (20,40,80) on screen.
assert any(abs(c[0] - 20) <= 3 and abs(c[1] - 40) <= 3 and abs(c[2] - 80) <= 3 for c in colours), 'test screen colour missing'
print('SMOKE PASS')
EOF
