# Testing & Verification

Recipes for running automated tests, headless FFI checks, live protocol probes, DEBUG app hooks, and macOS VM verification.

## Rust unit & integration tests

```bash
cd core && cargo test
```

Runs unit tests (`rz-common`, `rz-rdp` certificate pinning, `rz-vnc` including `decodes_a_real_full_update` against captured frame data in `core/rz-vnc/tests/data`), the built-in fake VNC server tests (`core/rz-vnc/tests/fake_server.rs`) and TailRemote sessions against a stand-in WebRTC host (`core/rz-tailremote/tests/fake_host.rs`). On a Mac, `cargo test -p rz-rdp` also decodes a known H.264 sample with VideoToolbox. Also runs on Linux without `libtailscale`.

### Local SSH end-to-end tests (`scripts/test-sshd.sh`)

`core/rz-ssh/tests/local_sshd.rs` skips (and passes trivially) when `RZ_TEST_SSH_ADDR` is unset; set `RZ_REQUIRE_SSH_TEST=1` to fail instead of skipping. Start a throwaway local `sshd` (key-only, `127.0.0.1:2222`, override port with `RZ_SSHD_PORT`) and export its environment variables before running `rz-ssh` tests:

```bash
eval "$(scripts/test-sshd.sh)"
cd core && RZ_REQUIRE_SSH_TEST=1 cargo test -p rz-ssh
```

Exports: `RZ_TEST_SSH_ADDR`, `RZ_TEST_SSH_USER`, `RZ_TEST_SSH_KEY`, `RZ_TEST_SSH_HOSTKEY`.

## Headless Swift ↔ Rust FFI smoke test (`scripts/smoke-ffi.sh`)

Builds and runs `apple/Smoke/main.swift` against the generated Swift bindings and static Rust core without launching the UI. Covers VNC frames, input, and clipboard; when `RZ_TEST_SSH_*` is set, also exercises SSH trust prompt → trust → shell → resize → exit.

```bash
scripts/build-core.sh
eval "$(scripts/test-sshd.sh)"   # optional: enables the SSH checks
scripts/smoke-ffi.sh             # uses PROFILE=release by default
```

## Apple app build & Xcode tests

Generate the Xcode project from `apple/project.yml` after building the core:

```bash
scripts/build-core.sh
cd apple && xcodegen
```

Run the iOS Simulator unit tests (filters, viewport) and gesture UI tests (pick an available simulator device):

```bash
# Unit tests (filters, viewport):
xcodebuild test \
  -project apple/RemoteZen.xcodeproj \
  -scheme RemoteZen \
  -only-testing:RemoteZenTests \
  -destination 'platform=iOS Simulator,name=iPhone 17'

# Gesture UI tests:
xcodebuild test \
  -project apple/RemoteZen.xcodeproj \
  -scheme DesktopZoomTests \
  -destination 'platform=iOS Simulator,name=iPhone 17'
```

## DEBUG app automation hooks (`RZ_AUTOTEST_*`)

In `DEBUG` builds, `apple/App/RemoteZenApp.swift` and `apple/App/AppModel.swift` read environment variables to drive automated flows without manual clicks or Keychain prompts:

| Variable | Effect |
|---|---|
| `RZ_AUTOTEST=<host-id\|testscreen>` | Enables autotest mode. Use `testscreen` for the built-in VNC test server (no saved hosts needed), or a saved host ID. Default flow opens Desktop, then Terminal (crash repro). |
| `RZ_AUTOTEST_KIND=tabs` | Opens two sessions and clicks along the tab row. |
| `RZ_AUTOTEST_KIND=tabdrag` | Drags the first tab onto the second to verify tab reordering. |
| `RZ_AUTOTEST_KIND=desktop` | Opens only the Desktop session and leaves it up for 40 s. |
| `RZ_AUTOTEST_KIND=terminal` | Opens only a Terminal session. |
| `RZ_AUTOTEST_DESKTOP=1` | With `RZ_AUTOTEST_KIND=tabs`, makes the first tab a connected test-screen desktop. |
| `RZ_AUTOTEST_WAIT=<seconds>` | Custom delay (in seconds) during `tabs` autotest runs. |
| `RZ_PW_<key>` | Supplies passwords in `RZ_AUTOTEST` mode instead of reading Keychain (`-` and `.` in the key name become `_`). |

## Profiling & protocol debug environment variables

### RDP (`core/rz-rdp`)

- `RZ_PROFILE=1` — prints per-2-second timing breakdown (`decode`, `deliver`, `wait`, bytes, PDUs, pixels) to stderr.
- `RZ_VT_TRACE=1` — traces VideoToolbox H.264 decoding (`core/rz-rdp/src/vt.rs`).
- `RZ_AVC444=1` — enables AVC444 mode (sharper coloured text; higher decode cost than AVC420).
- `RZ_NO_H264=1` — disables H.264 decoding so the server falls back to RemoteFX.
- `RZ_LOG=<filter>` — enables IronRDP logging on stderr in `rdp_probe` (e.g. `RZ_LOG=ironrdp_egfx=debug`).
- `RZ_VERBOSE=1` — verbose output in `rdp_probe`.

### VNC (`core/rz-vnc`)

- `RZ_VNC_STATS=1` — prints per-second frame, rectangle, byte, pixel, and encoding statistics to stderr.
- `RZ_VNC_ENCS=<id,id,...>` — overrides the offered RFB encoding list when probing server support.
- `RZ_VNC_TRACE=1` — verbose VNC update/request tracing.
- `RZ_VNC_NOKICK=1` — disables the idle/AutoFBUpdate kick behaviour.

### TailRemote (`core/rz-tailremote`)

- `RZ_TR_STATS=1` — prints per-second picture, bitrate and decoding statistics, and every loss and keyframe request, to stderr.

## Live protocol probes (`examples/`)

Run from `core/`:

### `vnc_probe`

Logs in to a VNC server (macOS Screen Sharing or VNC-password server), saves the first full frame as a PNG, and counts updates:

```bash
cd core
RZ_PASSWORD=... RZ_VNC_STATS=1 cargo run --release -p rz-vnc --example vnc_probe -- <host:port> [username] [seconds]
```

Useful flags: `--fake` (built-in test server), `--no-png`, `--clip TEXT`, `--display` (inspect and switch macOS multi-display layouts). Certificate pins are written to `RZ_PINS` (default `./rz-pins.txt`).

### `vnc_lag`

Measures pointer-to-pixel lag by moving the remote cursor back and forth:

```bash
cd core
RZ_PASSWORD=... cargo run --release -p rz-vnc --example vnc_lag -- <host:port> <username> [--full] [--slow MS] [--moves N] [--gap MS]
```

### `rdp_probe`

Connects to GNOME Remote Desktop (e.g. Fedora) over RDP, pins its TLS certificate, captures the screen to `s2-frame.png`, and optionally tests clipboard:

```bash
cd core
RZ_PASSWORD=... RZ_PROFILE=1 cargo run --release -p rz-rdp --example rdp_probe -- <host> <username> [--port 3389] [--tailnet] [--seconds 5] [--clip]
```

Run twice to verify the second run connects with no trust prompt (pins stored in `RZ_PINS`, default `./rz-pins.txt`).

### `tailremote_probe`

Connects to a TailRemote host over the Tailscale app, saves the last picture, and measures key-to-pixel lag (`--lag N` presses N keys, `x` and Backspace in turn, in whatever has the focus there; `--region` looks for them in one part of the screen, for when something else is moving). Decodes with VideoToolbox on a Mac and `ffmpeg` on Linux:

```bash
cd core
RZ_ACCESS_CODE=... RZ_TR_STATS=1 cargo run --release -p rz-tailremote --example tailremote_probe -- <host> [--port 7443] [--fps 60] [--seconds 5] [--png FILE] [--type TEXT] [--lag N] [--region X,Y,W,H]
```

A `….ts.net` name needs no access code.

## macOS `tart` VMs (`ventura` & `sequoia`)

Two local `tart` VMs are used to verify older macOS compatibility and Screen Sharing behaviour (both use login `admin`/`admin`):

- **`ventura` (macOS 13.7):** Verifies macOS 13 deployment-target compatibility (`Compat.swift`, universal `MACOSX_DEPLOYMENT_TARGET=13.0` builds). Launch the app with `RZ_AUTOTEST=testscreen RZ_AUTOTEST_KIND=desktop` and capture screenshots over the VM's Screen Sharing with `vnc_probe` (`screencapture` over SSH sees no windows).
- **`sequoia` (macOS 15.7):** Reachable via `tart ip sequoia`. Used to verify tab click/drag behaviour (`RZ_AUTOTEST_KIND=tabs`, `tabdrag`) and macOS Screen Sharing MVS/ZRLE performance (`vnc_probe` with `RZ_VNC_STATS=1`).
