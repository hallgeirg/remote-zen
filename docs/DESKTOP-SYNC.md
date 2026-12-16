# Desktop login sync

This build optionally shares saved VNC logins between five enrolled computers.
Nothing is enabled by a normal installation. The iPhone, iPad, terminals, RDP,
Tailscale authentication, TLS pins and manually typed hosts are outside this
group. Each computer can still have different server passwords. Changing a
saved login does not reset the password on the server.

## Daily use

1. Pick a computer from Tailscale and open **Desktop**. Confirm any new TLS
   fingerprint separately on the computer where it appears.
2. Use **Remember login** on Linux or **Remember in Keychain** on macOS to
   share a new password after a successful login. Leaving it off keeps a
   typed password out of sync. A failed login never publishes the attempt.
3. If two computers already have different logins, both retain their own
   copy. Choose **Use** and the source computer on Linux, or **Use login
   from** on the Mac. This explicitly selects that version for the group.
   A stale choice cannot overwrite a more recent conflict.
4. **Forget here** on Linux forgets the locally usable login and pauses
   receipt for that desktop until the next saved successful login. It does
   not erase other devices' copies or encrypted replication history.

The user service moves only encrypted envelopes. Remote Zen updates the local
keyring when the app runs, on startup and periodically while open. Allow a
minute for idle refresh. On the Mac the embedded Tailscale session must be
running and the destination must be a saved VNC host. A sleeping or offline
computer catches up after reconnecting. The first computer in the roster acts
as the relay for the other four. Local sign-in still works on Linux while the
relay is offline. A locked Keychain or unavailable keyring can delay sync.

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
prompt. Grant access only to the local build you expect. Synced passwords
are never used as SSH credentials.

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

## Disable and recover

Quit Remote Zen and stop the dedicated user service. Move `group.json`
out of the app directory to disable the feature on this machine. Keep the
private app directory, transport identity and keyring intact. Restore the
same configuration to resume. To return to a previous build, restore the
previous launcher or app bundle. Each prior local keyring and the Mac's
legacy desktop items remain available. If a key or its version history is
lost, provision a new group after verifying the remaining devices. Do not
replace a public key in place.

## Checks

`cargo test --manifest-path core/Cargo.toml -p rz-sync` covers encryption,
five-way delivery, concurrent saves, explicit choices, stale input, rejection
of the wrong scope and retry after interrupted writes. On Linux,
`scripts/desktop-sync-smoke.sh` uses a temporary home, user bus and disposable
GNOME Keyring. It exercises synthetic credentials only. The macOS arm64
build helper produces a local ad-hoc build outside the checkout.
