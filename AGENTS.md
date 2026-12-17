# AGENTS.md

Remote Zen is a native Apple (macOS 13+, iOS/iPadOS 17+) remote desktop and terminal app backed by a shared Rust core (`core/`) bridged via UniFFI (`apple/`).

## Key docs

- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) — system design, protocols (RFB/ARD, IronRDP, russh, libtailscale), trust model, and repo layout.
- [docs/TESTING.md](docs/TESTING.md) — unit/FFI/SSH/UI tests, live protocol probes (`vnc_probe`, `rdp_probe`, `vnc_lag`), `RZ_*` debug hooks, and `tart` VM checks.
- [docs/STATUS.md](docs/STATUS.md) — current feature status, TestFlight signing notes, and open decisions.
- [CONTRIBUTING.md](CONTRIBUTING.md) — PR workflow and required Contributor Agreement.

## Core commands

```bash
# Build universal macOS + iOS/Simulator Rust core, Swift bindings, and RzCore.xcframework
scripts/build-core.sh              # release (default) or: scripts/build-core.sh debug

# Generate Xcode project from apple/project.yml
cd apple && xcodegen

# Rust tests (unit + built-in fake VNC server; also works on Linux without libtailscale)
cd core && cargo test

# End-to-end SSH tests against a throwaway local sshd
eval "$(scripts/test-sshd.sh)" && (cd core && RZ_REQUIRE_SSH_TEST=1 cargo test -p rz-ssh)

# Headless Swift ↔ Rust FFI smoke test (requires build-core.sh; add test-sshd.sh for SSH)
scripts/smoke-ffi.sh
```

See [docs/TESTING.md](docs/TESTING.md) for Xcode UI tests, protocol probes, profiling flags, and macOS VM verification.

## Gotchas & invariants

- **CLA required in every PR:** Every pull request description must include the exact sentence from [CONTRIBUTING.md](CONTRIBUTING.md):
  `I have read and agree to the Contributor Agreement in CONTRIBUTING.md.`
- **`apple/project.yml` is the source of truth:** Never hand-edit `apple/RemoteZen.xcodeproj`. Regenerate it with `cd apple && xcodegen`. Do not commit generated artifacts (`apple/Generated/`, `apple/RzCore.xcframework`, `apple/RemoteZen.xcodeproj`).
- **`SwiftTerm` is pinned to `1.11.2`:** Do not bump it casually. `1.12+` requires Xcode's separate Metal Toolchain download, and `1.19+` adds a build plugin that requires manual approval.
- **Deployment targets & signing:** macOS 13.0+ (universal arm64 + x86_64) and iOS 17.0+. Use `apple/App/Compat.swift` rather than unguarded macOS 14+ SwiftUI APIs. `scripts/build-core.sh` tracks `MACOSX_DEPLOYMENT_TARGET=13.0` via `core/target/.macos-min` because Cargo does not rebuild on deployment-target changes. Keep sandbox entitlements scoped to `CODE_SIGN_ENTITLEMENTS[sdk=macosx*]` — iOS App Store profiles reject macOS sandbox keys.
- **Vendored `ironrdp-egfx`:** `core/Cargo.toml` patches `ironrdp-egfx` to `core/vendor/ironrdp-egfx` (parallel AVC444 colour conversion; local edits are marked `remote-zen:`).
- **MPL-2.0 file:** `core/rz-vnc/src/mvs.rs` is a Rust port of `noVNC-ARD` and remains under **MPL-2.0**. Preserve its license header and ensure its source stays published with any app release.
- **SSH RSA keys disabled:** `russh`'s RSA feature currently conflicts with IronRDP's crypto crates; only Ed25519 and ECDSA are enabled.
- **SSH tests skip silently without `RZ_TEST_SSH_ADDR`:** `core/rz-ssh/tests/local_sshd.rs` returns early and passes when `RZ_TEST_SSH_ADDR` is unset (unless `RZ_REQUIRE_SSH_TEST=1` is set); run `eval "$(scripts/test-sshd.sh)"` first when touching SSH.
