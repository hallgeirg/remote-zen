# Desktop login sync

Mobilzoom optionally shares saved VNC logins between five enrolled computers.
One separately paired iPhone can receive and update those same five logins.
Nothing is enabled by a normal installation. Other devices, terminals, RDP,
Tailscale authentication, TLS pins and manually typed hosts are outside this
group. Each computer can still have different server passwords. Changing a
saved login does not reset the password on the server.

## Daily use

1. Pick a computer from Tailscale and open **Desktop**. Confirm any new TLS
   fingerprint separately on the computer where it appears.
2. Use **Remember login** on Linux or **Remember in Keychain** on macOS
   or iPhone to share a new password after a successful login. Leaving it
   off keeps a typed password out of sync. A failed login never publishes the attempt.
3. If two computers already have different logins, both retain their own
   copy. Choose **Use** and the source computer on Linux, or **Use login
   from** on the Mac or iPhone. This explicitly selects that version for the group.
   A stale choice cannot overwrite a more recent conflict.
4. **Forget here** on Linux forgets the locally usable login and pauses
   receipt for that desktop until the next saved successful login. It does
   not erase other devices' copies or encrypted replication history.

The user service moves only encrypted envelopes. Remote Zen updates the local
keyring when the app runs, on startup and periodically while open. Allow a
minute for idle refresh. On Apple devices the embedded Tailscale session must be
running and the destination must be a saved VNC host. A sleeping or offline
computer catches up after reconnecting. The first computer in the roster acts
as the relay for the other four. Local sign-in still works on Linux while the
relay is offline. Keep Mobilzoom open on the unlocked iPhone for a refresh.
The host details screen has a **Refresh desktop logins** button. A locked
Keychain or unavailable keyring can delay sync.

## Trust and storage

Only enroll computers and user accounts you trust with **every** selected
desktop login. An enrolled device can decrypt its own addressed envelopes,
including those already stored when the device is offline. Compromising any
one enrolled account may expose the group. Disable transport and rotate the
affected server passwords if a device is lost. Removing a device cannot
revoke a password it has already received.

Each desktop is bound to its stable Tailscale node ID, port 5900 and exact
authenticated VNC method. The app seals every version individually to each
recipient with authenticated HPKE (X25519, HKDF-SHA256, ChaCha20-Poly1305).
The roster, desktop, writer, recipient and purpose are authenticated.
The system keyring holds the device key. No private key or login appears in
the roster. Opaque filenames, sizes and update times remain visible to the
transport. A private encrypted local snapshot preserves version counters,
concurrent copies and pending deliveries. Do not roll back or synchronize it.

On Linux the app uses the Secret Service default collection. On macOS a new
Keychain service stores the enrolled login by stable scope. On first use
the app checks the single matching legacy desktop item and leaves that item
intact for rollback. A changed ad-hoc signature can trigger a Keychain access
prompt. Grant access only to the local build you expect. The private iPhone
app uses its own Keychain and creates new sync items with the device-only,
when-unlocked protection class. It cannot import an App Store app's Keychain.
Synced passwords are never used as SSH credentials.

## Local setup

Use a fresh dedicated user service for this build. Keep any existing
Syncthing configuration separate. Review the group on every machine over
authenticated administration channels. Never copy a private key, keyring,
application database, Tailscale state or working tree.

- Install a signature-verified Syncthing 2.2.0 or newer as
  `~/.local/opt/remote-zen-sync/bin/syncthing`. The helper uses its own
  transport directory under `~/.local/state/remote-zen/transport-v1`.
- On Linux, run `remote-zen --init-desktop-sync` in the signed-in user's
  session. This creates only a keyring identity and a public key.
- Run `python3 scripts/desktop-sync.py prepare` on each computer. On the Mac,
  run the updated app after the first prepare, then run prepare again.
  Record the **public** app key and Syncthing ID. Lock the SSH host keys
  before collecting the public pins.
- Prepare one private JSON roster with `version` equal to 1 and a `members`
  array ordered identically on all five computers. Each entry contains
  `name` (short DNS label), `dns` (full MagicDNS name without final dot),
  `node_id` (Tailscale stable ID), `ip` (Tailscale IPv4), `method`
  (`tls-plain`, `tls-vnc` or `apple`), `public_key` and `sync_id`.
  Supply it on stdin to `python3 scripts/desktop-sync.py pair`. Keep it
  outside the source tree. An existing different group is refused.
- The first member listens only on its Tailscale address at TCP 22152.
  Other members use outbound connections to that address. Peer IDs and
  source addresses are restricted. Global and local discovery, relaying,
  UPnP, browser UI, upgrades, crash reporting and usage reports are disabled.
  Maintain this private binary when security fixes ship.
- Start `remote-zen-sync.service` with the user's systemd manager on Linux
  or load `~/Library/LaunchAgents/no.remotezen.desktop-sync.plist` in the
  macOS GUI domain. Verify a random non-credential `probe-<name>.rz`
  from each member arrives on all the others. Delete the probes at their
  sources and verify removal. Then supply the same roster on stdin to
  `python3 scripts/desktop-sync.py activate` and open Remote Zen.

The app directory is `$XDG_DATA_HOME/remote-zen/sync-v1` on Linux (under
`~/.local/share` by default) or `Library/Application Support/RemoteZen/sync-v1`
inside the app's sandbox on macOS. Only `exchange/` is shared. A local `status.json` reports counts of checked, ready, paused, conflicting and
unavailable logins after a refresh. No account details appear there. The transport
ignores everything except the exact per-device envelope names and the five
probe slots. Keep this folder dedicated to the app.

## Pair one private iPhone

Update all five computers and check for pending conflicts first. Keep the
existing order, group, transport, keyrings and private snapshots in place.
Use a trusted, already paired Mac to send public enrollment data only into
the private development app's container. The official app is separate.

1. On the first computer (Linux), create a dedicated identity by running
   `libexec/mobile-relay --init` from the installed package. Its directory is
   `~/.local/state/remote-zen/mobile-relay`. Only `transport.pub` is public.
2. Put an empty `enroll-phone` file in `Library/Application Support/RemoteZen`
   in the development app. Open it and sign into its embedded Tailscale. Read
   only `sync-v1/phone-public.json` for the phone's public key, stable node ID
   and Tailscale IPv4. Check those against the private app and your tailnet.
   This address can differ from the system Tailscale app's address.
3. Add a `phone` object to the desktop setup roster. It must contain `version`
   set to 2, `phone_key`, `relay_key`, `phone_node`, `phone_ip` and `hub_ip`.
   The hub address must match the first roster entry. Supply the same JSON
   on stdin to `python3 scripts/desktop-sync.py stage-phone` on all five
   computers. This pins the public data and only widens the encrypted file
   allowlist. Once all five succeed, use `activate-phone` with that input
   on each computer. Open the updated clients.
4. On the hub, link `~/.local/bin/mobilzoom-relay` to the installed
   `libexec/mobile-relay`. Install `scripts/mobilzoom-relay.service` into
   `~/.config/systemd/user/` and enable it with
   `systemctl --user enable --now mobilzoom-relay.service`. Only the pinned
   Tailscale IPv4 address listens on TCP 22153. The service accepts one
   paired source, checks both parties' proofs with fresh nonces and has no
   access to login values through the protocol. It can move only the 25
   precomputed encrypted slots in each direction. The hub's desktop app
   remains a trusted recipient like every other computer.
5. Send `sync-v1/invite.json` to that private phone app. Its two fields are
   `group` (the exact public desktop `group.json`, without IP addresses or
   Syncthing IDs) and `phone` (the same public object from step 3).
   Refresh on the phone. Check `status.json` and `phone-status.json` for
   login availability and transport counts independently. A successful
   transport alone says nothing about availability in the Keychain.

The expanded group uses separate history and envelope names. Each device
checks its own saved login before considering peer updates. The desktop-only
snapshots stay in place and local pauses survive the transition. The phone
never becomes a new VNC destination. A changed phone, address, relay key or
roster needs a new, explicitly verified enrollment.

## Disable and recover

To stop phone exchange immediately, disable the hub's
`mobilzoom-relay.service` with `systemctl --user disable --now mobilzoom-relay.service`.
An enrolled phone retains whatever it already received. Do not delete the
pairing pins or restore stale snapshots to try to remove it. The expanded
group rejects a silent downgrade. Rotate affected server logins after a loss
and pair a fresh group of trusted devices before resuming sync.

To pause a desktop locally, quit Mobilzoom and stop the dedicated user service. Move `group.json`
out of the app directory to disable the feature on this machine. Keep the
private app directory, transport identity and keyring intact. Restore the
same configuration to resume. To return to a previous build, restore the
previous launcher or app bundle. Each prior local keyring and the Mac's
legacy desktop items remain available. If a key or its version history is
lost, provision a new group after verifying the remaining devices. Do not
replace a public key in place.

## Checks

`cargo test --manifest-path core/Cargo.toml -p rz-sync` covers encryption,
five-way delivery, the optional phone round trip, replay rejection, concurrent
saves, explicit choices, stale input, rejection
of the wrong scope and retry after interrupted writes. On Linux,
`scripts/desktop-sync-smoke.sh` uses a temporary home, user bus and disposable
GNOME Keyring. It exercises synthetic credentials only. The macOS arm64
build helper produces a local ad-hoc build outside the checkout.
`scripts/linux-zoom-smoke.sh dist/remote-zen-*.tar.gz` starts a private
Sway compositor, checks the touchpad protocol binding and measures zoom,
pan, pointer position and Fit on a loopback test screen. It uses Sway,
grim, wtype, a C compiler and Wayland development files.
