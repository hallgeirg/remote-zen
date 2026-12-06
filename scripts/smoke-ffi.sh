#!/bin/bash
# Builds and runs apple/Smoke: the app's Swift bindings + static core, without UI.
# Needs scripts/build-core.sh to have run. For the SSH part, eval "$(scripts/test-sshd.sh)" first.
set -euo pipefail
cd "$(dirname "$0")/.."
OUT=${TMPDIR:-/tmp}/rz-smoke
mkdir -p "$OUT"
LIB=core/target/aarch64-apple-darwin/${PROFILE:-release}
swiftc -O -o "$OUT/smoke" \
  -Xcc -fmodule-map-file=apple/Generated/rz_coreFFI.modulemap -I apple/Generated \
  apple/Generated/rz_core.swift apple/Smoke/main.swift \
  -L "$LIB" -lrz_core -lresolv -lz -framework IOKit -framework SystemConfiguration -framework Security
"$OUT/smoke"
