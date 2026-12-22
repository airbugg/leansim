#!/bin/sh
# Diffs the --json output of simslim and leansim for every read-only command,
# on real simulators. Usage: tests/parity/parity.sh <simslim> <leansim> [udid...]
# UDIDs are required, so it never touches simulators you didn't name.
# Exits non-zero on any difference.
# Read-only: it never boots, shuts down, or changes a simulator.
set -u
old=$1 new=$2; shift 2
if [ $# -eq 0 ]; then
  echo "usage: $0 <simslim> <leansim> <udid>..." >&2
  exit 2
fi
udids=$*
tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
fail=0

# Drops fields that legitimately differ between two runs (live memory, CPU).
# Key order is kept, so a field-order difference shows up as a diff.
norm() {
  python3 -I -c '
import json, sys
VOLATILE = {"memory", "bytes", "footprintBytes", "cpu", "processes", "memoryError"}
def strip(v):
    if isinstance(v, dict):
        return {k: strip(x) for k, x in v.items() if k not in VOLATILE}
    if isinstance(v, list):
        return [strip(x) for x in v]
    return v
raw = sys.stdin.read()
print(json.dumps(strip(json.loads(raw)), indent=1) if raw.strip() else "<no output>")'
}

check() {
  name=$1; shift
  "$old" "$@" --json >"$tmp/old.raw" 2>"$tmp/old.err"; o=$?
  "$new" "$@" --json >"$tmp/new.raw" 2>"$tmp/new.err"; n=$?
  norm <"$tmp/old.raw" >"$tmp/old.json" || echo "<invalid JSON>" >"$tmp/old.json"
  norm <"$tmp/new.raw" >"$tmp/new.json" || echo "<invalid JSON>" >"$tmp/new.json"
  if [ $o -ne $n ] || ! diff -u "$tmp/old.json" "$tmp/new.json" >"$tmp/diff"; then
    echo "DIFF  $name (exit $o vs $n)"; head -40 "$tmp/diff"; fail=1
  else
    echo "same  $name"
  fi
}

check "list" list
check "list --booted" list --booted
check "profiles" profiles
for id in $("$old" profiles --json | python3 -I -c 'import json,sys; print(" ".join(c["id"] for c in json.load(sys.stdin)))'); do
  check "profiles $id" profiles "$id"
done
check "doctor --list" doctor --list
for u in $udids; do
  check "status $u" status "$u"
  check "status --dropped $u" status "$u" --dropped
  check "verify $u" verify "$u"
  check "doctor $u" doctor "$u" --requires push,storekit
  check "measure $u (structure)" measure "$u"
  check "size $u (structure)" size "$u"
  check "disk-plan $u (structure)" disk-plan "$u"
done
check "disk-categories" disk-categories
exit $fail
