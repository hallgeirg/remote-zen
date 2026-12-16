# Remote Zen privacy policy

Remote Zen collects no data about you. It has no analytics, no tracking, no ads
and no account with us, and it sends nothing to its developer.

- **What stays on your device:** the hosts you add, the identities of machines
  you have trusted, saved passwords (in the system Keychain) and, if you use it,
  your Tailscale login. None of it leaves your device, except as below.
- **Optional desktop sync in Mobilzoom** shares existing and newly remembered
  VNC usernames and passwords with five locally enrolled computers and,
  if separately paired, one iPhone. The app encrypts each copy for a specific
  recipient. A dedicated Syncthing service moves these encrypted files between
  the computers over Tailscale. A separate service on the first computer
  exchanges encrypted files with the paired app while it is open. File sizes,
  update times and device addresses can be visible to the transport. Local diagnostics contain
  aggregate counts. SSH and RDP credentials, private device keys, Tailscale
  credentials and certificates are excluded. See [setup and limits](docs/DESKTOP-SYNC.md).
- **Optional SSH setup in Mobilzoom** stores a separate signing key for
  each enrolled OpenSSH account in the unlocked device's local iOS Keychain.
  The paired Mac can collect the corresponding public keys to register on
  the selected computers. Neither SSH passwords nor private keys are part
  of enrollment or desktop sync. Tailscale SSH can request an approval in
  your browser. See [setup and removal](docs/DEVICE-SSH.md).
- **Connections you make:** the app connects only to the computers you choose,
  over SSH, VNC or RDP, directly or through your Tailscale network. What you do
  in those sessions goes between your device and your computer.
- **Tailscale:** if you sign in to Tailscale in the app, it talks to Tailscale's
  servers to join your network, as the Tailscale apps do. Tailscale's own
  privacy policy applies to that: https://tailscale.com/privacy-policy
- **Apple:** crash reports and TestFlight feedback reach the developer only if you
  choose to share them with Apple, under Apple's privacy policy.

Questions: open an issue at https://github.com/owe/remote-zen/issues
