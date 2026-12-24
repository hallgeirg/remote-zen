# Remote Zen — Architecture Proposal (draft 0.1)

A single app that replaces **Panic Prompt** (terminal/SSH) and **Screens 5** (VNC/remote desktop), with Tailscale built in and settings synced across devices.

## 1. Goals

| # | Goal | Non‑negotiable detail |
|---|------|----------------------|
| G1 | Platforms: macOS, iOS, iPadOS now; Linux/GNOME next; more later | Shared core so a new platform is "a UI + glue", not a rewrite |
| G2 | **Desktop control** of Mac and Linux over VNC | Must speak Apple's Screen Sharing auth, not just plain VNC |
| G3 | **Desktop control** of Linux/Fedora over RDP | **Zero certificate fiddling** on either side |
| G4 | **Terminal control** of any host over SSH | Feels as good as Prompt: keys, agent, Mosh later |
| G5 | Tailscale from day one | Works on iOS *even when another VPN is active* |
| G6 | Sync server | Connections, settings, trusted host keys/certs — secrets end‑to‑end encrypted |

Every saved **Host** has two entry points: **Desktop** (VNC or RDP) and **Terminal** (SSH). One host record, two buttons.

## 2. High‑level shape

```
┌──────────────────────────── Clients ────────────────────────────┐
│  Apple app (SwiftUI)          Linux app (GTK4/libadwaita)        │
│  macOS · iOS · iPadOS         GNOME (later)                      │
│        │  Swift bindings (UniFFI)        │  Rust directly         │
│        └──────────────┬──────────────────┘                        │
│              rz-core  (Rust, shared)                              │
│   ┌────────┬────────┬────────┬─────────┬──────────┬──────────┐    │
│   │ vnc    │ rdp    │ ssh    │ net     │ trust    │ sync     │    │
│   │ (RFB + │(IronRDP│(russh) │(TS node │(TOFU +   │(E2EE     │    │
│   │ ARD)   │)       │        │ + dial) │ pinning) │ client)  │    │
│   └────────┴────────┴────────┴─────────┴──────────┴──────────┘    │
└─────────────────────────────────────────────────────────────────┘
                 │ HTTPS (+ optionally over tailnet)
         ┌───────┴────────┐          Optional on target hosts:
         │  rz-sync       │          ┌───────────────────────┐
         │  (Rust, Axum,  │          │ rz-agent (Linux)      │
         │  Postgres)     │          │ one-shot setup of GRD │
         └────────────────┘          │ certs/creds via TS    │
                                     └───────────────────────┘
```

**Why a Rust core:** Linux is coming, and the hard parts (protocol stacks, crypto, trust store, sync, Tailscale dialing) are identical on every platform. Writing them once in Rust and exposing them to Swift via UniFFI avoids maintaining two implementations of RFB/ARD auth and RDP. UI, rendering and input stay native per platform (SwiftUI + Metal on Apple; GTK4 on Linux).

## 3. Protocols

### 3.1 VNC (RFB) — Mac and Linux targets
- Own RFB 3.8 client in Rust (small protocol; we control the pixel path for Metal/GL).
- Security types required:
  - **30 — Apple Remote Desktop (DH + AES)**: required for macOS Screen Sharing with a macOS user account. Without it you only get the legacy "VNC password" mode, which users must enable separately — exactly the friction we're avoiding.
  - **2 — VNC auth**: legacy/Linux servers.
  - **VeNCrypt / TLS** variants for Linux servers that offer them.
  - Investigate the newer Apple security types macOS offers on recent releases during the spike (see §8).
- Encodings: Tight, ZRLE, Raw, CopyRect, cursor pseudo‑encodings, desktop‑resize, extended clipboard.
- Linux targets: works against `gnome-remote-desktop` VNC (where the distro still ships it), `wayvnc`, `x11vnc`, TigerVNC.

### 3.2 RDP — Linux/Fedora targets
- **IronRDP** (Rust, Devolutions, Apache/MIT) as the client stack: NLA/CredSSP, TLS, graphics pipeline (RDPGFX/H.264 where possible), clipboard, dynamic resize.
- Target: **GNOME Remote Desktop** (Fedora's default since GNOME 46), both "Desktop Sharing" (attached session) and "Remote Login" (headless/system session).

### 3.3 TailRemote — experimental
- H.264 over WebRTC from a [TailRemote](https://github.com/LewisOrton/tailremote) host, for desktops where much of the screen moves. Own client in `core/rz-tailremote` on top of **str0m** (MIT/Apache-2.0). Tailnet only, through the Tailscale app. Details, limits and measurements in [TAILREMOTE.md](TAILREMOTE.md).

### 3.4 SSH — terminal control
- **russh** in the core: keys (Ed25519/ECDSA/RSA), agent forwarding, jump hosts, port forwards, known‑hosts via the shared trust store.
- Terminal emulator stays native: **SwiftTerm** on Apple, **VTE** on GNOME. Core hands them a byte stream.
- **Tailscale SSH** support: if the target runs Tailscale SSH, no key setup at all — identity comes from the tailnet.
- Mosh: phase 2.

## 4. "No certificate issues" — the trust model

The pain today: GNOME Remote Desktop generates a self‑signed TLS cert; clients either warn every time or require copying cert files around. Our approach, in order of preference:

1. **Tailnet‑authenticated pinning (automatic, default).** When we reach a host *through Tailscale*, WireGuard has already cryptographically proven which machine we're talking to (its node key, owned by the user's tailnet). We bind the RDP/VNC TLS cert fingerprint to that Tailscale node identity on first connect — silently, no prompt. If the cert later changes but the node identity is the same, we re‑pin and log it; if the node identity differs, hard fail.
2. **Real certs via `tailscale cert`.** The optional `rz-agent` on Linux runs `tailscale cert <host>.<tailnet>.ts.net` and installs it into GRD (`grdctl rdp set-tls-cert / set-tls-key`), renewing on a timer. Then the cert is publicly valid for its ts.net name and there's nothing to pin at all.
3. **TOFU with synced pins (LAN / non‑Tailscale).** First connect shows the fingerprint once; the pin is stored in the trust store and **synced**, so you never see the prompt again on any of your devices.

The same trust store holds SSH host keys, so "known_hosts" syncs too.

Nothing in this model asks the user to export, copy or install a certificate by hand.

## 5. Tailscale

- **Embedded node via `libtailscale` (tsnet, userspace networking)**. Each app instance joins the tailnet as its own node *without* a system VPN profile — so on iOS it works alongside a corporate VPN, and on macOS it doesn't fight the Tailscale app.
- **Detect system Tailscale** too: if the OS already routes to the tailnet (Tailscale app installed), dial normally and skip the embedded node.
- **Discovery:** list tailnet peers (LocalAPI from the embedded node) and offer "Add host" with MagicDNS name, OS and online status pre‑filled. Probe 5900/3389/22 to suggest which entry points exist.
- **Auth:** standard Tailscale interactive login on first run; auth state stored in Keychain / libsecret.
- Cost: `libtailscale` is Go, compiled as a C archive and linked into the Rust core (or directly into the Swift app). Adds ~15–25 MB; acceptable.

## 6. Sync server (`rz-sync`)

**What syncs:** hosts, groups, tags, per‑host display/input prefs, app settings, SSH public keys, trust pins, snippets.
**What's secret:** passwords, private keys, Tailscale auth state (latter never syncs).

- **End‑to‑end encrypted.** The server stores opaque, versioned encrypted records. A per‑account vault key is generated on the first device and shared to new devices by device‑to‑device approval (QR/code), with a printable recovery key. The server can't read hosts or credentials.
- **Data model:** records `{id, type, version, deleted, ciphertext, updated_at, device_id}`; last‑writer‑wins per record with vector/Lamport versions; tombstones for deletes. Simple, debuggable, good enough for settings.
- **Transport:** HTTPS REST for push/pull + a WebSocket/SSE channel for "something changed" pokes.
- **Stack:** Rust (Axum) + Postgres, single Docker image; self‑hostable. Can be reachable only on the tailnet if desired.
- **Accounts:** passkeys + Sign in with Apple (D3). Self‑hosted instances can also run single‑user with per‑device tokens.

Why not CloudKit/iCloud: doesn't reach Linux, and we'd still need a second system later.

## 7. Repo layout (proposed)

```
remote-zen/
  core/            Rust workspace
    rz-core/         facade exported via UniFFI
    rz-vnc/  rz-rdp/  rz-tailremote/  rz-ssh/  rz-net/  rz-trust/  rz-sync-client/
  apple/           Xcode project: RemoteZen (macOS, iOS, iPadOS) — SwiftUI, Metal renderer
  linux/           GTK4/libadwaita app (later)
  server/          rz-sync (Axum + Postgres) + docker-compose
  agent/           rz-agent for Linux targets (Tailscale cert → GRD)
  docs/
```

## 8. Risks / spikes to do first

| Spike | Why | Exit criteria |
|------|-----|---------------|
| S1 ARD auth to current macOS | Apple's VNC auth is undocumented; newer macOS versions add security types | Log in to a Mac with a macOS user account from our RFB client, no "VNC password" enabled |
| S2 IronRDP ↔ Fedora GRD | Verify NLA, GFX/H.264, resize, clipboard against GNOME Remote Desktop | Fedora desktop at native res, clipboard both ways |
| S3 libtailscale on iOS | Userspace tsnet inside an iOS app: memory, background behavior, battery | Connect to a tailnet host from iPhone with another VPN active |
| S4 Rust ↔ Swift pixel path | Frames must reach Metal without copies | 60 fps 4K damage updates on an M‑series Mac, smooth on iPad |

## 9. Milestones

1. **M0 – Spikes S1–S4** (de‑risk).
2. **M1 – Terminal MVP:** host list, SSH via Tailscale, SwiftTerm, Keychain. macOS + iOS.
3. **M2 – VNC MVP:** Mac and Linux targets, ARD auth, trust store.
4. **M3 – RDP MVP:** Fedora GRD, auto‑pinning via Tailscale.
5. **M4 – Sync:** server + E2EE client, device approval.
6. **M5 – Polish:** trackpad/pointer modes on iPad, external keyboard, Stage Manager, multi‑monitor, clipboard.
7. **M6 – Linux client** (GTK4) on the same core; `rz-agent`.

## 10. Decisions (2026‑12‑05)

- **D1 Stack:** Rust shared core + native UIs (SwiftUI on Apple, GTK4 on Linux), bridged with UniFFI.
- **D2 Tailscale:** embedded `libtailscale` node, plus use of the system Tailscale app when present.
- **D3 Sync accounts:** passkeys (WebAuthn) + Sign in with Apple. Passkeys cover Linux; vault stays E2EE regardless.
- **D4 Hosting:** we run a hosted sync service; the same Docker image is self‑hostable.

## 11. Open questions

- **Q5 Distribution:** App Store (sandbox constraints on macOS) vs. direct download for Mac.
