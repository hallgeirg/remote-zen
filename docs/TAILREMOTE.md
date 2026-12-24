# TailRemote (experimental)

[TailRemote](https://github.com/LewisOrton/tailremote) is a host program for Mac, Linux and Windows that sends its screen as H.264 over WebRTC, made for use inside a tailnet. `core/rz-tailremote` lets Remote Zen connect to one, as a third desktop protocol next to VNC and RDP.

This is a prototype: **picture, mouse and keyboard, in the Mac app**. The aim is to find out whether video is worth having next to the picture-by-picture protocols.

## Whose code this is

The client is written for Remote Zen. The protocol was learned by reading TailRemote's source, which is **AGPL-3.0**, and by running its host. None of its code is copied, but this wasn't a clean-room job either (one party reading, another writing). Whoever publishes the app under other terms than the GPL should know that and decide whether it's good enough.

[str0m](https://github.com/algesten/str0m) (MIT/Apache-2.0) does ICE, DTLS, SRTP and SCTP. The rest is ours: signalling, input, the session loop, keyframe handling and the decoder's thread.

## How a session works

1. `GET /api/status` lists the host's screens and its platform. We take the primary screen.
2. `POST /api/offer` with our WebRTC offer: receive-only H.264 and two data channels. The answer has the host's side and a session ID.
3. The picture and the input go over UDP, straight between the two machines. The offer leaves out our address, so the host can't send before we have. If it does, the Mac's firewall shuts it out, unless the app is on its list.
4. `DELETE /api/sessions/<id>` at the end.

There are two ways in, chosen by the address:

| Address | Transport | Who gets in | Default port |
|---|---|---|---|
| `….ts.net` | HTTPS through Tailscale Serve, with a public certificate | the tailnet decides; no code | 7443 |
| anything else | the host's direct mode: plain HTTP | an access code | 7444 (Mac), 7442 (Linux command line) |

Because direct mode is plain HTTP, `rz-core` looks at the connection itself before it sends anything, and refuses unless it runs between two Tailscale addresses, out through Tailscale's own network interface (`dialer::dial_through_tailscale_app`). The address alone isn't enough: some network operators number their customers from the same IPv4 range.

Requests that change something need an `Origin` header with the host's own address.

### Input messages

Little-endian, one per data channel message. Positions are a share of the picture, 0–65535. `mods` is Shift 1, Control 2, Alt 4, Command 8.

| First byte | Then | Channel |
|---|---|---|
| `01` move | mods u8, x u16, y u16, seq u32 | `mouse` (lossy); `input` while a button is down |
| `02` / `03` button down / up | mods u8, button u8 (0 left, 1 middle, 2 right), x u16, y u16, seq u32 | `input` (reliable, in order) |
| `04` wheel | mods u8, flags u8, x u16, y u16, dx f32, dy f32 | `input` |
| `05` / `06` key down / up | mods u8, repeat u8, length u8, W3C key code (`KeyA`) | `input` |
| `07` text | length u16, UTF-8 | `input` |

A lost move is made up for by repeating the pointer's resting place twice.

A lost key press or click is made up for by SCTP, but its library waits at least a second before it sends a packet again, and str0m has no setting for that. It sends at once only when the host has confirmed three later packets. So while the host hasn't confirmed all input after 40 ms, the client sends a one-byte message (`00`) on `mouse` every 15 ms, for up to a second. Hosts ignore messages that start with a byte they don't know. The library does this fast resend once per packet, so if that one is lost too, the second's wait is back.

## What it needs

- **The Tailscale app, connected on this device.** The built-in node can't be used: libtailscale's C API has streams only, and the picture comes over UDP. This is also the main obstacle on iPhone and iPad.
- IPv4 to the host.
- H.264 decoding: VideoToolbox on Apple. On Linux `rz-core` has no decoder yet; the probe uses `ffmpeg`.

## Saved hosts

Apps from before this drop the whole host list over a desktop kind they don't know, and overwrite it at the next save. So `hosts.json` stores a TailRemote host as `"desktop": "None"` plus `"tailremote": true`. An older app then shows it without a desktop and keeps the rest.

## Not in the prototype

iPhone and iPad, sound, HEVC, clipboard, choosing a screen, following a changed screen layout (the session ends with a message), and reconnecting by itself.

## Measured over a real network (2026-12-23)

From TailRemote's Linux host, with VA-API encoding, to `rz-tailremote` with VideoToolbox on a MacBook Air (M2, Wi-Fi) on another internet connection, straight through Tailscale. The host showed a 1920×1080 sway desktop. Time is from a key press on the Mac until the changed pixels are decoded there. Each round is 40 presses; the numbers are the middle one of the rounds' medians (lowest to highest), and the same for the 90th percentile. TailRemote and VNC took turns, with the same pause between presses.

| Desktop | | TailRemote | VNC (`rz-vnc`) |
|---|---|---|---|
| Still, 6 rounds | median | 24 ms (21–26) | **19 ms** (18–26) |
| | 90 % within | 101 ms | 95 ms |
| Video on half the screen, 5 rounds | median | **61 ms** (46–95) | 218 ms (183–233) |
| | 90 % within | **156 ms** (132–462) | 330 ms (306–360) |
| | pictures/s | 42 (24–47) | not measured |

- The fastest round trip was 4–5 ms, but pings averaged 7–46 ms and 0–15 % were lost, so the slow presses are largely the Wi-Fi. The host machine was busy too (load 42–72 on 8 threads).
- VNC went through an SSH tunnel, which costs it a little.
- Decoding and showing a picture took 4–6 ms on the Mac.
- In these runs about one press in 200 took around a second on the still desktop. The key press was lost on the way, and SCTP waited a second before it sent it again. That is fixed (see [Input messages](#input-messages)). Old and new version in turn afterwards, on the same network: 8 of 2400 presses took over half a second before, none of 2400 after, the slowest 375 ms. The median stayed at 22–23 ms.
- Leave the same pause between presses for both. With 600 ms for VNC and 170 ms for TailRemote, the Wi-Fi radio dozed off in the longer one and VNC looked up to four times slower on the still desktop.

## Measured on a simulated network (2026-12-23)

TailRemote's Linux host and `wayvnc` showed the same 1920×1080 sway desktop on one Linux machine, with software H.264 encoding. The network was simulated (`tc netem`). Time is from a key press until the changed pixels arrive, median of 40, 90th percentile in brackets. The machine was busy (load 32–45), so read differences of a few ms as noise.

| Desktop | Network | TailRemote | VNC (`rz-vnc`) |
|---|---|---|---|
| Still | no delay | 26 ms (62) | **5 ms** (8) |
| Still | 20 ms round trip, 50 Mbit/s | 41 ms | **25 ms** |
| Still | the same, 1 % loss | 38 ms | **26 ms** |
| Video on half the screen | no delay | **64 ms** (182), 39 pictures/s, 19 Mbit/s | 181 ms (252), 2.7 pictures/s, 55 Mbit/s |
| Video on half the screen | 20 ms round trip, 50 Mbit/s | **88 ms**, 40 pictures/s | 308 ms, 1.1 pictures/s |
| Video on half the screen | the same, 1 % loss | **225 ms** (462), 15 pictures/s | 360 ms, 1.0 pictures/s |

So VNC is quicker for a still desktop, and TailRemote is far ahead as soon as much of the screen moves. This compares with `wayvnc`, not with macOS Screen Sharing, whose MVS encoding manages about 36 pictures/s (see [STATUS.md](STATUS.md)).

**Packet loss is the weak spot.** str0m remembers only the last 100 packets for retransmission (about 50 ms at 20 Mbit/s) and asks at most every 33 ms. After that it gives the picture up, and we have to ask for a new keyframe. In an experiment with a patched str0m (1000 packets, 5 ms), 1 % loss gave 34 and 24 pictures/s in two runs, against 24 and 18 unpatched, and the 90th percentile fell from about 400 ms to 200–290 ms. The patch isn't included here.

## Known gaps

- Characters outside the remote keymap (`æøå` typed as text) didn't arrive on the Linux host in sway. The bytes we send are right. The Mac host's source types any character, but that hasn't been tried.
- Nothing has been run against TailRemote on a Mac yet.
- The Mac runs above used the probe. The app itself has had only a short try against the Linux host: it connected in 0.3–0.4 s three times out of three, showed the desktop and typed a command.
- A key press lost twice in a row still takes a second to get through. A shorter SCTP timer would remove that, but str0m would have to offer the setting.
