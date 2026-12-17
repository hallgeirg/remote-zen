## Summary

<!-- Briefly describe what changed and why. Link related issues, e.g. Closes #123. -->

## Verification

- [ ] `cd core && cargo test`
- [ ] `eval "$(scripts/test-sshd.sh)" && (cd core && cargo test -p rz-ssh)` (if touching SSH)
- [ ] `scripts/build-core.sh` and `scripts/smoke-ffi.sh` (if touching FFI or Apple code)
- [ ] Xcode build / `DesktopZoomTests` (if touching `apple/`)

## Contributor Agreement

I have read and agree to the Contributor Agreement in CONTRIBUTING.md.
