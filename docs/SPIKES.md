# M0 spike results (2026‑12‑05)

Test machine: MacBook with Apple M1, macOS 27.2.1, Rust 1.100, Xcode 27.2.

| Spike | Status | Result |
|---|---|---|
| S1 Apple Screen Sharing login (VNC) | **Half done**: needs a real login | Protocol accepted; full login not yet tried |
| S2 IronRDP ↔ Fedora GNOME Remote Desktop | **Half done**: needs a Fedora host | Client built; certificate pinning proven in tests |
| S3 Tailscale inside the app | **Passed on Mac**; iPhone still to test | Joined the tailnet without a VPN, found 10 machines and their SSH/RDP/VNC |
| S4 Rust → Metal frame path | **Passed** | 5K full frames at ~360 fps |

## S1 — Apple Screen Sharing login

Code: `core/rz-vnc` (`src/ard.rs` is the Apple login, type 30), probe in `examples/vnc_probe.rs`.

What this Mac's Screen Sharing offers: version `RFB 003.889`, security types **[30, 33, 36, 31, 32, 35]**. Type 30 (the Diffie‑Hellman login with a macOS account) is offered, so we don't need the legacy "VNC password" setting.

Tested: a login attempt with a made‑up account got a clean "authentication failed" result from the server, not a dropped connection. So the server parsed our encrypted credentials message correctly.

Not tested: a successful login, first frame, update rate. Run it yourself with your own macOS account (the password is typed into the terminal, never stored):

```bash
cd core && cargo run --release --example vnc_probe -- 127.0.0.1:5900 <your-mac-username> 5
```

Expect: "logged in", a frame size, `s1-frame.png`, and an update rate. Also try it against another Mac on the network.

Still open:
- Types 31–36 are Apple‑specific and undocumented. Newer macOS may prefer them (or limit what type 30 gives you). Worth capturing which one Apple's own Screen Sharing app picks.
- The probe asks for Raw pixels only. Real use needs Tight/ZRLE compression, and Apple's own encodings for good speed.

## S2 — RDP to Fedora (GNOME Remote Desktop)

Code: `core/rz-rdp` on IronRDP 0.17, probe in `examples/rdp_probe.rs`, test in `tests/pinning.rs`.

**Certificate trust: proven in tests.** A local TLS server with a self‑signed certificate, like the one GNOME Remote Desktop generates:
1. first connection marked "over Tailscale" → pinned with **no prompt**;
2. second connection → matched, no prompt;
3. server presents a different certificate → **refused** with both fingerprints shown.

The TLS signature is still checked, so a stolen copy of the certificate alone doesn't pass.

Not tested: a real connection to Fedora. On a Fedora machine with Settings → System → Remote Desktop turned on:

```bash
cd core && cargo run --release --example rdp_probe -- <fedora-host> <user> --tailnet --seconds 5
```

Run it twice. The second run must not prompt for anything.

**Biggest risk:** GNOME Remote Desktop sends the screen through RDP's graphics pipeline (a channel for H.264/progressive video codecs). If IronRDP doesn't handle what GNOME sends, the probe connects but `s2-frame.png` stays black. If so, either add that support to IronRDP (open source, we could contribute it) or fall back to FreeRDP for that path.

## S3 — Tailscale inside the app

Code: `core/rz-net` (Rust wrapper around Tailscale's `libtailscale`, cloned into `third_party/libtailscale`), probe in `examples/ts_probe.rs`.

What's done:
- `libtailscale` builds for macOS (`make libtailscale.a`, 56 MB archive) and iPhone (`make libtailscale_ios.a`, 27 MB archive) with Go 1.27. Tailscale ships official iOS support for it (TailscaleKit), so we're not on an unsupported path.
- `rz-net` compiles for macOS and iOS. The macOS probe binary is 23.5 MB in total.
- The app joins the tailnet **as its own device, with no VPN**: `dial()` returns an ordinary socket that the VNC, RDP and SSH code can use unchanged.
- Machine list comes from Tailscale's status (name, OS, online, addresses), and the probe checks each online machine for SSH/RDP/VNC. That is the planned "add host" discovery.

**Result (2026‑12‑05, on the M1):** signed in and on the tailnet in 35 s (most of that was the person signing in). It found 10 machines (8 online) and checked each for SSH/RDP/VNC in parallel, every answer in under 140 ms:
- Mac mini and MacBook Pro 16": SSH + VNC
- `fedora` (mainframe): SSH + RDP. **This is the S2 test target.**
- iPhone, iPad, Linux servers: none of the three open

Found while testing: iOS devices report their name as `localhost`, so the "add host" list should fall back to the MagicDNS name (`iphone-14-pro`). tsnet also prints the sign‑in reminder to the terminal every 5 s, ignoring the log file setting.

Run it (first run prints a sign‑in link; it's an ephemeral device, removed from your tailnet when it goes offline):

```bash
cd core && cargo run --release --example ts_probe
```

Still open:
- On‑device test: link `rz-net` into an iOS test app and confirm it works with another VPN switched on, and what happens when the app goes to the background.
- How much the app grows on iPhone once linked (the archive sizes above are not the final size).
- Detecting the system Tailscale app and using it instead (decision D2).

## S4 — Rust → Metal frame path

Code: `core/rz-ffi-spike` (Rust side), `spikes/s4-metal/main.swift` (Swift/Metal side).

Rust writes pixels into memory that Metal reads directly (a shared buffer). Measured per frame on the M1, double‑buffered, one frame in flight:

| Size | Changed area | Zero‑copy: CPU ms / fps | Extra copy: CPU ms / fps |
|---|---|---|---|
| 4K (3840×2160) | 100% | 0.89 / 635 | 4.57 / 216 |
| 5K (5120×2880) | 100% | 1.51 / 362 | 8.54 / 116 |
| iPad Pro 12.9" | 100% | 0.57 / 896 | 2.83 / 348 |
| 4K | 25% | 0.19 / 1634 | 1.18 / 722 |

Conclusion: the path between Rust and the GPU costs about 1.5 ms per full 5K frame, far inside the 16.7 ms budget for 60 fps. Decoding (Tight, H.264) will dominate, not this path. Use the zero‑copy design: Swift owns two shared Metal buffers, and Rust decodes into the one the GPU isn't reading.

Not measured: on a real iPad. The memory design is the same, so expect it to scale with the chip.

Rebuild and rerun:

```bash
cargo build --release -p rz-ffi-spike --manifest-path core/Cargo.toml
swiftc -O spikes/s4-metal/main.swift -import-objc-header spikes/s4-metal/rz.h -L core/target/release -lrz_ffi_spike -framework Metal -o spikes/s4-metal/build/s4 && spikes/s4-metal/build/s4
```
