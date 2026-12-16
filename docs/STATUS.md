# Mobilzoom 1.1

This private build brings together the Tailscale machine list, local desktop
zoom and [optional VNC login sync](DESKTOP-SYNC.md). The original project
notes below also describe parts of the official app's release process.
Use `scripts/unified-apple.sh all` and `scripts/linux-build.sh` for the
private clients. Neither command installs or distributes an app. The Apple
build keeps the existing private Mac sandbox and updates only the separately
signed Mobilzoom application on iPhone. Never distribute the compatibility
Mac build or use the upstream TestFlight workflow for it.

| Device | Zoom and pan |
|---|---|
| iPhone | Spread two fingers directly on the desktop. Drag the enlarged view. A parallel swipe in control mode scrolls the remote screen. |
| iPad | Tap the magnifying glass, then pinch or drag. |
| Mac | Pinch the trackpad, use Control+scroll or open the magnifying glass. Drag or scroll the enlarged view in zoom mode. For a separate display, use Option+scroll to pan. |
| Linux | Pinch on a Wayland touchpad when the compositor supports pointer gestures. Use Ctrl+scroll or the toolbar on any desktop. Drag in Zoom mode. |

**Done** keeps the zoom level and gives control back to the remote desktop.
**Fit** restores the whole picture. Zoom is local to each session, up to 8×.

## SSH in this build

On your own Tailscale SSH hosts, tap **Terminal** and enter the computer's
username. If the tailnet requires confirmation, tap **Approve in Tailscale**
and return to Mobilzoom. The app checks the device ID, advertised SSH host
key and previous pin. The server still applies its own Tailscale policy.

The private iOS client can also use an [enrolled device key](DEVICE-SSH.md)
for an ordinary OpenSSH computer. Other hosts keep their existing SSH login
form. Desktop login sync never supplies SSH passwords or signing keys.

## Upstream project notes (2026‑12‑06)

M1 (terminal), M2 (VNC) and M3 (RDP) are built in the Rust core and wired into one SwiftUI app for Mac, iPhone and iPad. What follows is what has been run, what hasn't, and what is waiting on you.

## What exists

| Piece | Where | State |
|---|---|---|
| Shared types, trust store, keymaps | `core/rz-common` | Unit-tested |
| SSH terminal (russh, ed25519/ECDSA keys, password → keyboard‑interactive) | `core/rz-ssh` | **Tested end to end** against a local sshd (`tests/local_sshd.rs`) |
| VNC: RFB 3.8 and Apple's 3.889, Apple login (type 30), VeNCrypt X509Plain/X509Vnc/X509None (type 19, TLS with the certificate pinned as `vnc:host:port`; tested live against wayvnc on Raspberry Pi OS), VNC password, ZRLE/CopyRect/Raw, input, clipboard | `core/rz-vnc` | **Tested** against the built-in fake server (`tests/fake_server.rs`), all ZRLE tile types |
| RDP: IronRDP with NLA, EGFX/graphics pipeline, fast-path input, resize | `core/rz-rdp` | Builds; certificate pinning is tested; **a live session is not yet tested** |
| Tailscale (embedded libtailscale), dial, peer list, service scan | `core/rz-net` | From S3; used by `rz-core` |
| UniFFI surface for the apps | `core/rz-core` | **Tested from Swift** (`scripts/smoke-ffi.sh`): VNC frames + input + clipboard, SSH trust prompt → trust → shell → resize → exit |
| Apple app (SwiftUI, one target for macOS 13+ / iOS 17+) | `apple/` | **Builds for macOS and the iOS Simulator**; starts on the Mac. Not yet clicked through. |

### The app

- **Hosts list**, plus the tailnet after "Connect to Tailscale" → sign-in link:
  - **Tailscale** (sidebar section): machines on your own Tailscale account (same `UserID` as this node), except the computer the app runs on (`ThisDevice`: its Tailscale address is on a local network interface, or on the Mac its host name matches computer name), and iPhones, iPads and Apple TVs (nothing to log in to). No Add step: as soon as one is online, the app checks in the background which of SSH, RDP and VNC answer and saves it as a host; devices where nothing answers are checked again every 5 minutes. Logins are asked on first connect and kept in the Keychain. "Check Again" (right-click, or on the host screen) checks now. Remote Zen's own nodes on your other devices are left out.
  - **Shared with me**: folded under Tailscale (closed at first, with a count; open/closed is remembered): machines shared from other accounts, with the owner's name and a small bordered **Add** button.
- **Several sessions at once, as tabs**: every Terminal opens a new session (several to the same machine are fine), Desktop reuses that machine's open desktop. Open sessions are tabs across the top of the main window (`SessionTabs.swift`; the sidebar keeps Hosts and Tailnet only): a status dot (green connected, spinner connecting, orange waiting for a login, grey/red over), × to disconnect, drag to reorder, right-click for Rename…, Open in New Window and Disconnect. Closing the shown tab shows the one next to it. The Session menu switches tabs: Cmd+Shift+] / [ and Cmd+1…9 (on the Mac these don't work while a Desktop has the keyboard, since Cmd keys go to the remote machine). Custom tabs rather than macOS window tabs, so Mac and iPad look and work the same and the sidebar stays. No ScrollView around the tabs (they share the bar's width): on macOS 15 its AppKit clip view sat on top of the tabs and took every click. Each tab is a Button; on the Mac reordering is our own simultaneous DragGesture (`.draggable` swallowed clicks), on iPad the system drag and drop. Checked on macOS 15.7 in the `sequoia` tart VM (`tart ip sequoia`, login admin/admin) and on macOS 27 with the DEBUG hooks `RZ_AUTOTEST_KIND=tabs` (add `RZ_AUTOTEST_DESKTOP=1` for a connected test-screen desktop) and `tabdrag`.
- **Sessions in their own windows** (Mac, iPad): Open in New Window (toolbar or sidebar) moves a session into a window of its own, still connected; it can be resized, moved and made full screen. Closing that window (or Back to Main Window) puts it back. A terminal keeps its screen and scrollback when it moves (the controller owns its one SwiftTerm view).
- **Special keys bar** (like Sidecar's) at the left of a Desktop session, toggled from the toolbar:
  - Mac (VNC): Mission Control (Ctrl+Up), Apps (macOS 26+; Launchpad before), Show Desktop (F11), previous/next space (Ctrl+Left/Right). Apps/Launchpad has no shortcut: it's opened with `open -a Apps || open -a Launchpad` over SSH, using the desktop login (the same macOS account), and typed into Spotlight when SSH isn't available. The version comes from `sw_vers -productVersion`.
  - GNOME (RDP, Linux VNC): Activities (Super), Show Applications (GNOME's "shift overview up", Super+Alt+Up, twice; sent with both Alt keys because some layouts make one of them AltGr; Super twice only toggles the overview in GNOME 50, and its own app grid shortcut may be a key RDP can't send), previous/next workspace (Super+Page Up/Down). Tested live against GNOME 50.
- **File upload by drag and drop** in Desktop sessions (Mac: from Finder; iPad: from Files or another app): files and folders are copied over SSH into `~/Downloads` on the host, with unique names ("a (1).txt") and a progress bar. Uses the host's SSH login (asked once, kept in the Keychain). Plain `sh`/`mkdir`/`cat` on the remote side, no SFTP (`rz_ssh::upload`, tested live against Fedora in `tests/local_sshd.rs`).
- **Mac desktops: speed, picture quality and displays** (`core/rz-vnc/src/mvs.rs`, `lib.rs`). macOS Screen Sharing (RFB 003.889) gets Apple's own extensions, as Screen Sharing's viewer uses them:
  - **Standard picture (default):** Apple's adaptive-quality encoding MVS (1011), an 8×8 DCT picture with a tile cache. `mvs.rs` is a Rust port of noVNC-ARD's decoder (https://github.com/davidarny/noVNC-ARD) and stays under **MPL-2.0** (file header): its source has to be published with the app before a public release. Measured against macOS 15.7 in the `sequoia` VM (1920×1200, `vnc_probe` with `RZ_VNC_STATS=1`): a full desktop is ~77 KB (ZRLE: 5.4 MB); a playing full-screen video runs at ~36 pictures/s at 5.6 MB/s (ZRLE: 5/s at 28 MB/s). Decoding a full screen takes ~15 ms. Test: `decodes_a_real_full_update` (a captured frame in `tests/data`).
  - **Full Quality:** ZRLE, every pixel; 8 pictures/s of video at 43 MB/s on the same VM. Chosen per host in the session's Picture menu (remembered).
  - **Pushed updates only to get the whole picture.** One request per picture, sent after the last one is drawn, so a slow viewer gets fewer pictures instead of a queue. AutoFBUpdate (0x09) is sent only at the start, after a size change, and when the Mac "tickles" (StateChange 4: after ~3 s without a word from the viewer it stops sending until it hears from it): Macs don't always answer a full request (an idle MacBook stayed black in about two connections of three, builds 35-38) but always send the whole picture when AutoFBUpdate arrives. Sent again after every update (build 34) the screen fell seconds behind a slow viewer (3.2 s median, 7.4 s worst and growing, receiver slowed 15 ms a rectangle); sent only then, 0.03-0.08 s median and 0.1-0.6 s worst with the receiver slowed 15-80 ms a rectangle (`examples/vnc_lag.rs`). AutoFBUpdate with "off" is ignored by the Mac. The first full request is sent twice (the Mac answers the first with DisplayInfo2 only). The display list (DisplayInfo2, 1105) comes only when the viewer also offers the older DisplayInfo (1101), as noVNC-ARD does; without it (builds 34–35) there was no display menu.
  - **Displays:** ViewerInfo (0x21), ClientInit 0x81 (enhanced; the server name then starts with flags), SetMode, SetDisplay (0x0d) and DisplayInfo2 (1105 / message 0x51; per display its place on the desktop in points, its place in the combined picture in pixels, and its backing scale). With several displays a **Displays** toolbar menu, as Screens 5 has it: Both/All Displays, "Display N: W x H" (points), and on the Mac **Separate Windows**, each item with a small layout picture. Separate Windows keeps one connection showing all displays; the session's window shows the main display and every other display gets a window cut from the same picture (`DesktopController.primaryCrop`, `DesktopMTKView.ownCrop`, `DisplayWindows`); closing one of those windows goes back to the main display alone. Command-Option-Left/Right switches, the side bar gets a Next Display button, and the choice is remembered per host (main display, its place left to right, or separate). Tested with `vnc_probe --display` against a MacBook Pro with a 5K display (list, switching to one display and back); Separate Windows not yet seen on a real one.
  - Apple's other server messages (acknowledge, NOP, StateChange, clipboard, drag) are read and skipped. `RZ_VNC_ENCS=…` offers other encodings, for probing.
  - Apple's "High Performance" mode (HEVC, encoding 1010 and a media stream) isn't supported.
- **Shared clipboard** in Desktop sessions, text both ways: RDP over the CLIPRDR channel (`core/rz-rdp/src/clip.rs`, tested live against GNOME with `rdp_probe --clip`), VNC over RFB cut text, except Macs: macOS Screen Sharing ignores RFB cut text both ways (tested against macOS 27), so for a Mac the clipboard goes over SSH (`pbcopy` when it changes here, with the paste keys held back until it's there; `pbpaste` after Cmd+C/Cmd+X there), using the desktop login. Without Remote Login on the Mac, a note says so. The app offers this device's clipboard whenever it changes while the session is open, and again right before a paste shortcut; over RDP the new clipboard reaches the server before the paste keys (tested with copy-then-immediate-paste against GNOME).
- **Command key on Linux desktops** works as Control (Cmd+C, Cmd+V, Cmd+X, Cmd+A… as on a Mac); Command pressed alone is Super (GNOME's Activities). Macs get Command as Command.
- **Each host has two big buttons: Terminal and Desktop.**
  - Terminal uses SwiftTerm (1.11). Its output passes through `KittyKeyFilter`, which drops the kitty keyboard protocol's `CSI <>=? … u` sequences: SwiftTerm 1.11 took them for "restore cursor" and scrambled the screen (seen with Claude Code's installer; replayed headlessly and fixed). SwiftTerm 1.99 handles them itself, but it's a large rewrite. Copy and paste use this device's shortcuts: Cmd+C copies the selection, Cmd+V pastes, Cmd+A selects all (Mac, and iPad with a keyboard); Ctrl+C still goes to the shell. Mac also has a right-click menu; touch uses SwiftTerm's own menu. Links (OSC 8) open in the default browser with a plain click or tap (http, https and mailto only); SwiftTerm alone needed Cmd+click. The pointer shows what a click does: on the Mac a pointing hand over a link, the text beam over text and the arrow over anything on top of the terminal (SwiftTerm's own cursor rect gives the text beam everywhere and can't be overridden, so a tracking area of our own sets the cursor, using a hit test to tell the terminal from overlays); on iPad with a trackpad a highlight around the link and a text beam elsewhere (`UIPointerInteraction`). Programs on the remote side that want to open a browser (`gh auth login`, `gcloud auth login`, Python's `webbrowser`) get one: on connect the core writes a small helper to `~/.cache/remote-zen/browser` over an exec channel and starts the login shell with `BROWSER` pointing at it (`exec sh -c '… exec "$SHELL" -l'`; plain shell where `sh` is missing, e.g. Windows). The helper sends the link back as OSC 7701 (wrapped for tmux), `OpenLinkFilter` takes it out of the output, and a banner offers **Open** (http/https only; never opened without a click). Trade-off: sshd's "Last login" line no longer shows, as with `ssh host -t cmd`.
  - Desktop uses a Metal view, with mouse, scroll, keyboard and modifier keys on the Mac, and touch, gestures and a keyboard toggle on iPad and iPhone.
  - In this fork, **Zoom Desktop** is also available from the side bar or the toolbar if the bar is hidden. The + and − buttons zoom around the centre.
- **Login prompt.**
  - Passwords are kept in the Keychain if you tick Remember.
  - A wrong password sends you back to the prompt, and the saved password is deleted.
- **Certificate and host-key trust, with no fiddling on either side:**
  - Through the app's own Tailscale connection, the key or certificate is pinned silently on first use (Tailscale has already checked the machine).
  - On every direct connection, including addresses that look like Tailscale ones (100.64/10, `*.ts.net`) and the system Tailscale app, you see the fingerprint once, then it is pinned.
  - A VNC server that offers TLS (VeNCrypt) is always logged in to over TLS, and once its certificate is pinned an unencrypted login to it is refused.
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
# After generating the project, use an available iPhone simulator for viewport and gesture tests.
xcodebuild test -project apple/RemoteZen.xcodeproj -scheme DesktopZoomTests -destination 'platform=iOS Simulator,name=iPhone 17'
```

## TestFlight

```bash
scripts/testflight.sh "What to test: ..."     # iOS and Mac
PLATFORMS=ios scripts/testflight.sh           # or mac
```

Builds the core, archives, signs, uploads with the App Store Connect API key and waits until App Store Connect has processed each build (it raises the build number itself). The same route as OpenGTD and Encore:

- Bundle ID `no.erlingowe.remotezen`, team 8PSP3GXSQA.
- iOS is archived unsigned and signed at export with "Apple Distribution: Erling Owe" and the "Remote Zen App Store" profile.
- The Mac is archived signed (so the sandbox entitlements are in it) with the "Remote Zen Mac App Store" profile, and exported as a .pkg signed with the Mac Installer certificate. Mac builds are universal (Apple silicon and Intel) for macOS 13+: `scripts/build-core.sh` builds the core and Tailscale for both processors at MACOS_MIN and lipos them; `Compat.swift` stands in for the few macOS 14 SwiftUI pieces. Checked on macOS 13.7 in the `ventura` tart VM (admin/admin; `RZ_AUTOTEST=testscreen RZ_AUTOTEST_KIND=desktop` opens the built-in test screen; screenshots over the VM's Screen Sharing with `vnc_probe`, since screencapture over SSH sees no windows). The Intel half is built but not run here (no Rosetta on this Mac, none in a macOS VM).
- Certificates and profiles expire 2027-12-03.
- Everyday builds still sign ad-hoc.
- Encryption: standard algorithms only, not for France, which App Store Connect records as exempt; `ITSAppUsesNonExemptEncryption` is NO, so builds don't ask.
- The icon is drawn by `apple/tools/make-icon.swift`.

## Tested live (2026-12-10)

- **RDP to Fedora 44 / GNOME 50 (mainframe)** works, through TestFlight on the Mac. On the way:
  - GNOME's Remote Desktop has its own login (`grdctl rdp set-credentials`), not the Linux password. A wrong one now reads as such.
  - GNOME sends Deactivate All after login; the app now runs the reactivation sequence.
  - GNOME won't share a locked screen. If the host has a saved SSH login, the app unlocks it first (`loginctl unlock-session`).
  - Without an H.264 decoder the app offers EGFX V10 with AVC off, so GNOME sends RemoteFX (the whole screen draws).
  - On Apple devices pictures come as H.264 (AVC420), decoded by VideoToolbox; colour conversion runs on all cores (vendored ironrdp-egfx).
  - **Lag when dragging large windows (root cause):** GNOME lets as many pictures be in flight as the round-trip time it measures with pings allows. One thread used to read, decode and answer pings, so a ping waited behind queued pictures; the "round trip" grew with the queue, GNOME sent further ahead, and the screen fell 1–3 s behind the mouse. Now a network thread answers pings and sends input at once, and pictures reach Swift in place (no copies across the bridge). Large window at 4K: 40–50 pictures/s, the picture settles ~60 ms after the mouse stops.
- Hosts, pins and the Tailscale login are kept in the Keychain too, so a reinstall keeps them.

## Not tested yet

1. **VNC to the Mac mini with your Mac account.**
2. **iPhone/iPad** by hand (TestFlight builds exist).
3. Why TestFlight sometimes wants the app deleted before updating (waiting for a screenshot of the message).

## Choices made without you (easy to change)

- **SwiftTerm is pinned to 1.11.2.**
  - 1.12 and later ship a Metal shader, which needs Xcode's separate Metal Toolchain download. It installs with `xcodebuild -downloadComponent MetalToolchain`.
  - 1.19 and later also add a build plugin that Xcode asks you to approve.
  - Once you install the toolchain, we can move up to 1.18.
- **No RSA keys in SSH.** russh's RSA feature conflicts with IronRDP's crypto crates. ed25519 and ECDSA work. This should be revisited when the crates align.
- **Generated files are not committed.** `apple/Generated`, `RzCore.xcframework` and the `.xcodeproj` are rebuilt by the scripts.

## Waiting on you

- Q5: App Store or direct download for the Mac app.
- Whether to install the Metal Toolchain (see above).

## Next (M4+)

- Sync server (passkeys + Sign in with Apple, hosted and self-hostable).
- SSH key import and agent.
- H.264 for RDP.
- The GNOME/Linux app.
