# Status: M1–M3 (2026‑12‑06)

M1 (terminal), M2 (VNC) and M3 (RDP) are built in the Rust core and wired into one SwiftUI app for Mac, iPhone and iPad. What follows is what has been run, what hasn't, and what is waiting on you.

## What exists

| Piece | Where | State |
|---|---|---|
| Shared types, trust store, keymaps | `core/rz-common` | Unit-tested |
| SSH terminal (russh, ed25519/ECDSA keys, password → keyboard‑interactive) | `core/rz-ssh` | **Tested end to end** against a local sshd (`tests/local_sshd.rs`) |
| VNC: RFB 3.8 and Apple's 3.889, Apple login (type 30), VNC password, ZRLE/CopyRect/Raw, input, clipboard | `core/rz-vnc` | **Tested** against the built-in fake server (`tests/fake_server.rs`), all ZRLE tile types |
| RDP: IronRDP with NLA, EGFX/graphics pipeline, fast-path input, resize | `core/rz-rdp` | Builds; certificate pinning is tested; **a live session is not yet tested** |
| Tailscale (embedded libtailscale), dial, peer list, service scan | `core/rz-net` | From S3; used by `rz-core` |
| UniFFI surface for the apps | `core/rz-core` | **Tested from Swift** (`scripts/smoke-ffi.sh`): VNC frames + input + clipboard, SSH trust prompt → trust → shell → resize → exit |
| Apple app (SwiftUI, one target for macOS 14+ / iOS 17+) | `apple/` | **Builds for macOS and the iOS Simulator**; starts on the Mac. Not yet clicked through. |

### The app

- **Hosts list**, plus a **Tailnet** section: "Connect to Tailscale" → sign-in link → online machines with **Add**. Adding a machine checks which of SSH, RDP and VNC it answers on and fills in the host.
- **Each host has two big buttons: Terminal and Desktop.**
  - Terminal uses SwiftTerm.
  - Desktop uses a Metal view, with mouse, scroll, keyboard and modifier keys on the Mac, and touch, gestures and a keyboard toggle on iPad and iPhone.
- **Login prompt.**
  - Passwords are kept in the Keychain if you tick Remember.
  - A wrong password sends you back to the prompt, and the saved password is deleted.
- **Certificate and host-key trust, with no fiddling on either side:**
  - Over Tailscale, the key or certificate is pinned silently on first use.
  - Otherwise you see the fingerprint once, then it is pinned.
  - A changed identity is shown as a warning, never as an automatic accept.
- **+ → Add Test Screen** starts a built-in VNC test server inside the app. It lets you try the desktop view without a real machine.

## How to run things

```bash
scripts/build-core.sh                 # Rust → apple/RzCore.xcframework + Swift bindings
cd apple && xcodegen && open RemoteZen.xcodeproj
```

```bash
cd core && cargo test                 # unit + fake-server tests
eval "$(scripts/test-sshd.sh)" && (cd core && cargo test -p rz-ssh)   # SSH against a throwaway sshd
scripts/smoke-ffi.sh                  # Swift ↔ Rust, headless
```

## TestFlight

```bash
scripts/testflight.sh "What to test: ..."     # iOS and Mac
PLATFORMS=ios scripts/testflight.sh           # or mac
```

Builds the core, archives, signs, uploads with the App Store Connect API key and waits until App Store Connect has processed each build (it raises the build number itself). The same route as OpenGTD and Encore:

- Bundle ID `no.erlingowe.remotezen`, team 8PSP3GXSQA.
- iOS is archived unsigned and signed at export with "Apple Distribution: Erling Owe" and the "Remote Zen App Store" profile.
- The Mac is archived signed (so the sandbox entitlements are in it) with the "Remote Zen Mac App Store" profile, and exported as a .pkg signed with the Mac Installer certificate. Mac builds are Apple silicon only, like the core.
- Certificates and profiles expire 2027-12-03.
- Everyday builds still sign ad-hoc.
- Encryption: the app ships its own standard SSH/TLS crypto. Until App Store Connect has approved its encryption declaration, `ITSAppUsesNonExemptEncryption` is left out and each build asks; then add it (YES) with `ITSEncryptionExportComplianceCode` (see `apple/project.yml`).
- The icon is drawn by `apple/tools/make-icon.swift`.

## Not tested yet (needs your machines or your logins)

1. **RDP to Fedora (mainframe):**
   ```bash
   cd core && cargo run --release -p rz-rdp --example rdp_probe -- mainframe.tail2d4f18.ts.net <user>
   ```
   It asks for the password, trusts the certificate on the first run, and saves `s2-frame.png`.
2. **VNC to the Mac mini with your Mac account:** use `vnc_probe`, or the app.
3. **The app by hand.** The iOS Simulator access request timed out while you were away, so I didn't click through the UI. The Mac build is at `apple/build/DerivedData/Build/Products/Debug/RemoteZen.app`.

## Choices made without you (easy to change)

- **SwiftTerm is pinned to 1.11.2.**
  - 1.12 and later ship a Metal shader, which needs Xcode's separate Metal Toolchain download. It installs with `xcodebuild -downloadComponent MetalToolchain`.
  - 1.19 and later also add a build plugin that Xcode asks you to approve.
  - Once you install the toolchain, we can move up to 1.18.
- **No RSA keys in SSH.** russh's RSA feature conflicts with IronRDP's crypto crates. ed25519 and ECDSA work. This should be revisited when the crates align.
- **The app logs in with passwords only for SSH.** The core supports private keys (the smoke test uses one), but there is no key-import UI yet.
- **Generated files are not committed.** `apple/Generated`, `RzCore.xcframework` and the `.xcodeproj` are rebuilt by the scripts.

## Waiting on you

- Q5: App Store or direct download for the Mac app.
- Whether to install the Metal Toolchain (see above).

## Next (M4+)

- Sync server (passkeys + Sign in with Apple, hosted and self-hostable).
- SSH key import and agent.
- H.264 for RDP.
- The GNOME/Linux app.
