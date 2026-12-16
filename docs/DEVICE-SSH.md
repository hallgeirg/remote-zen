# Terminal on a privately paired iPhone

For an ordinary server, **Terminal** asks for your SSH username and password.
For your own Tailscale SSH server, the server's policy decides whether
approval is required. Use the computer's account name. A desktop sharing
account may be different.

## Optional account setup for the private iOS build

Use a trusted paired Mac and the private development app. The original
App Store installation has a separate container. This feature is scoped to
Terminal on port 22. It leaves the original app, existing SSH passwords,
desktop sync, Tailscale policy and the computer's SSH settings alone.

1. Confirm the owner's permission for each account and identify the private
   app's embedded Tailscale node. Match the stable node IDs and exact MagicDNS
   names to the saved hosts and verify the local username on each computer.
   For ordinary OpenSSH, obtain the server's Ed25519 public host key through
   an already trusted admin session. Stop if any previous pin differs.
2. While Mobilzoom is closed, place a private `ssh-v1` folder under
   `Library/Application Support/RemoteZen` in its container. Use a fresh
   request UUID. The file `enroll` contains that UUID and `accounts.json`
   uses the format below. Substitute verified values locally. Keep this
   directory out of source control and the desktop sync folders.

```json
{
  "version": 1,
  "request_id": "<fresh UUID matching enroll>",
  "client_node": "<embedded node ID>",
  "accounts": [
    {
      "host_id": "<saved host ID>",
      "node_id": "<computer node ID>",
      "dns": "example.example.invalid",
      "user": "localuser",
      "access": { "kind": "device-key", "server_key": "<bare ssh-ed25519 public host key>" }
    },
    {
      "host_id": "<another saved host ID>",
      "node_id": "<another computer node ID>",
      "dns": "other.example.invalid",
      "user": "anotheruser",
      "access": { "kind": "tailscale" }
    }
  ]
}
```

3. Open Mobilzoom while the phone is unlocked and connected to its embedded
   Tailscale network. It validates every target, including ownership and the
   existing SSH username if one is set. The iOS Keychain holds each device
   key locally with when-unlocked, device-only protection. Successful setup
   removes the one-time marker. Opening a terminal never creates a new key.
4. Read only `ssh-v1/public.json` through the same paired device connection.
   Check version, request UUID, client node and the exact set of saved host
   IDs. The `public_keys` object contains one public Ed25519 key per
   device-key entry. Tailscale SSH entries have no key to register. Refuse
   duplicate keys, stale replies and unexpected targets.
5. Register each public key on its own verified user account. Use OpenSSH
   `restrict,pty,from="…"` with the embedded app's Tailscale addresses.
   This allows a shell and commands as that account with forwarding disabled.
   Keep existing entries intact.
   Verify a fresh Terminal tab from this phone on each computer, including
   any Tailscale approval. A successful desktop session or an open port
   cannot establish successful SSH login.

## Removal and recovery

Revoke each device key on its computer by removing only the exact public
key entry you registered. Check for existing sessions separately. Removing
an app or closing the terminal does not revoke a key on the server.
Remove the local SSH setup folder while the app is closed to return to the
normal login forms. Keychain entries may survive an app reinstall. After
a lost phone, revoke the keys and the device's Tailscale access. Verify a
changed server identity independently before setting the account up again.
