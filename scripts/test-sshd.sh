#!/bin/bash
# Starts a throwaway SSH server for tests, as the current user, on 127.0.0.1:2222.
# Key login only, with a key made here; nothing outside $DIR is touched.
# Usage: scripts/test-sshd.sh [dir]   (prints the env vars the tests read)
set -euo pipefail
DIR=${1:-${TMPDIR:-/tmp}/rz-test-sshd}
PORT=${RZ_SSHD_PORT:-2222}
mkdir -p "$DIR"
[ -f "$DIR/host_ed25519" ] || ssh-keygen -q -t ed25519 -N '' -f "$DIR/host_ed25519"
[ -f "$DIR/client_ed25519" ] || ssh-keygen -q -t ed25519 -N '' -f "$DIR/client_ed25519"
cp "$DIR/client_ed25519.pub" "$DIR/authorized_keys"
cat > "$DIR/sshd_config" <<CFG
Port $PORT
ListenAddress 127.0.0.1
HostKey $DIR/host_ed25519
AuthorizedKeysFile $DIR/authorized_keys
PidFile $DIR/sshd.pid
PasswordAuthentication no
KbdInteractiveAuthentication no
UsePAM no
StrictModes no
CFG
[ -f "$DIR/sshd.pid" ] && kill "$(cat "$DIR/sshd.pid")" 2>/dev/null || true
/usr/sbin/sshd -f "$DIR/sshd_config" -E "$DIR/sshd.log"
echo "export RZ_TEST_SSH_ADDR=127.0.0.1:$PORT RZ_TEST_SSH_USER=$(id -un) RZ_TEST_SSH_KEY=$DIR/client_ed25519 RZ_TEST_SSH_HOSTKEY=$DIR/host_ed25519.pub"
