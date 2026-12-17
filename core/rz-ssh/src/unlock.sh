# Unlocks the SSH user's own locked graphical sessions (systemd-logind).
# Prints "unlocked N failed M others K", then loginctl's words for each
# failure, and exits 1 when any unlock failed. K counts locked sessions that
# belong to someone else, which this user can't unlock.
command -v loginctl >/dev/null 2>&1 || { echo no-loginctl; exit 0; }
me=$(id -un)
n=0 m=0 o=0 errors=
for t in $(loginctl list-sessions --no-legend | awk '{ print $1 ":" $3 }'); do
  s=${t%%:*} u=${t#*:}
  [ "$(loginctl show-session "$s" -p LockedHint --value 2>/dev/null)" = yes ] || continue
  if [ "$u" != "$me" ]; then
    o=$((o + 1))
  elif e=$(loginctl unlock-session "$s" 2>&1); then
    n=$((n + 1))
  else
    m=$((m + 1))
    errors="$errors
session $s: $e"
  fi
done
echo "unlocked $n failed $m others $o"
[ -n "$errors" ] && printf '%s\n' "$errors" | sed '/^$/d'
[ "$m" -eq 0 ] || exit 1
