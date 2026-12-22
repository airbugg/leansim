#!/bin/bash
# Benchmark a simslim-compatible binary against simulators this script creates and deletes itself.
#
#   bench/run.sh <binary> <outdir> [phase...]     phases: quick lifecycle memory fleet (default: all)
#
# Safety: only simulators created here (leansim-bench-*) are booted, changed or deleted. It waits for
# normal memory pressure and MIN_DISK_GB free disk before booting, and, where a shared simulator
# pool is installed, holds one of its two Mac-wide boot slots while it boots.
# Env: RUNTIME, DEVICE_TYPE, SETTLE (60), RUNS_FAST (10), RUNS_SLOW (3), MIN_DISK_GB (40), WAIT_MIN (20)
set -euo pipefail

[ $# -ge 2 ] || { sed -n '2,10p' "$0"; exit 2; }
BIN=$(cd "$(dirname "$1")" && pwd)/$(basename "$1")
mkdir -p "$2"; OUT=$(cd "$2" && pwd); shift 2
PHASES=" ${*:-quick lifecycle memory fleet} "
SETTLE=${SETTLE:-60} RUNS_FAST=${RUNS_FAST:-10} RUNS_SLOW=${RUNS_SLOW:-3}
MIN_DISK_GB=${MIN_DISK_GB:-40} WAIT_MIN=${WAIT_MIN:-20}
RUNTIME=${RUNTIME:-$(xcrun simctl list runtimes -j | jq -r '[.runtimes[]|select(.isAvailable and .platform=="iOS")]|sort_by(.version|split(".")|map(tonumber))|last.identifier')}
DEVICE_TYPE=${DEVICE_TYPE:-com.apple.CoreSimulator.SimDeviceType.iPhone-17}
SLOTS=$HOME/Library/Caches/simpool
UDIDS=()

log() { printf '%s %s\n' "$(date +%T)" "$*" | tee -a "$OUT/run.log" >&2; }
die() { log "ERROR: $*"; exit 1; }

cleanup() {
  local rc=$?
  trap - EXIT INT TERM
  for u in ${UDIDS[@]+"${UDIDS[@]}"}; do
    xcrun simctl shutdown "$u" >/dev/null 2>&1 || true
    xcrun simctl delete "$u" && log "deleted $u" || log "FAILED to delete $u"
  done
  exit $rc
}
trap cleanup EXIT; trap 'exit 130' INT TERM

guard() {
  local deadline=$((SECONDS + WAIT_MIN * 60)) free level
  while :; do
    free=$(df -g "$HOME" | awk 'END{print $4}'); level=$(sysctl -n kern.memorystatus_vm_pressure_level)
    [ "$free" -ge "$MIN_DISK_GB" ] && [ "$level" -eq 1 ] && return
    [ $SECONDS -lt $deadline ] || die "host not ready after ${WAIT_MIN} min (disk ${free} GB, pressure level $level)"
    sleep 10
  done
}

# Take a pool boot slot on fd 9 (flock on the open file, so it is released if this script dies).
slot() {
  [ -d "$SLOTS" ] || return 0
  local n=0
  while :; do
    exec 9<>"$SLOTS/boot$n.lock"
    python3 -c 'import fcntl; fcntl.flock(9, fcntl.LOCK_EX | fcntl.LOCK_NB)' 2>/dev/null && return
    exec 9>&-; n=$((1 - n)); sleep 1
  done
}
unslot() { exec 9>&-; }

create() { # sets NEW
  NEW=$(xcrun simctl create "leansim-bench-$$-$((${#UDIDS[@]} + 1))" "$DEVICE_TYPE" "$RUNTIME")
  UDIDS+=("$NEW"); log "created $NEW"
}

booted() { xcrun simctl list devices booted -j | jq '[.devices[][]]|length'; }

# bench <name> <hyperfine args...>: one JSON per case, plus the host state it ran under.
bench() {
  local name=$1; shift
  log "bench $name"
  printf '%s\t%s\t%s\t%s\n' "$name" "$(sysctl -n vm.loadavg | tr -d '{}')" \
    "$(sysctl -n kern.memorystatus_vm_pressure_level)" "$(booted)" >>"$OUT/conditions.tsv"
  hyperfine --style basic --command-name "$name" --export-json "$OUT/$name.json" "$@" >>"$OUT/run.log" 2>&1 \
    || die "$name failed; run its command by hand to see the error (hyperfine hides it)"
}
fast() { local n=$1; shift; bench "$n" -N --warmup 1 --runs "$RUNS_FAST" "$*"; }
has() { [[ $PHASES == *" $1 "* ]]; }

{ sw_vers; sysctl -n machdep.cpu.brand_string hw.ncpu hw.memsize; xcodebuild -version
  echo "runtime $RUNTIME, device $DEVICE_TYPE"; hyperfine --version; "$BIN" version
  shasum -a 256 "$BIN" | cut -d' ' -f1; date -u +%FT%TZ; uptime; sysctl vm.swapusage; } >"$OUT/machine.txt" 2>&1
[ -e "$OUT/conditions.tsv" ] || printf 'case\tload_1_5_15\tpressure_level\tbooted_sims\n' >"$OUT/conditions.tsv"

if has quick; then
  fast profiles "$BIN profiles --json"
  fast ref-simctl-list "xcrun simctl list devices -j"
fi

guard; create; A=$NEW
off_down="$BIN off $A && xcrun simctl shutdown $A"

if has lifecycle; then
  slot
  bench on-first-boot --runs 1 "$BIN on $A"
  bench on-cold --runs "$RUNS_SLOW" --prepare "$off_down" "$BIN on $A"
  bench on-noop --warmup 1 --runs 5 "$BIN on $A"
  bench enable-icloud --runs 5 --prepare "$BIN disable $A icloud --json" "$BIN enable $A icloud --json"
  bench disable-icloud --runs 5 --prepare "$BIN enable $A icloud --json" "$BIN disable $A icloud --json"
  bench off --runs "$RUNS_SLOW" --prepare "$BIN on $A" "$BIN off $A"
  bench on-no-reboot --runs "$RUNS_SLOW" --prepare "$BIN off $A" "$BIN on $A --no-reboot"
  unslot
fi

if has memory; then
  for state in stock slim; do
    guard; slot
    if [ $state = stock ]; then "$BIN" off "$A"; else "$BIN" on "$A"; fi >>"$OUT/run.log"
    unslot
    log "settling $state for ${SETTLE}s"; sleep "$SETTLE"
    "$BIN" measure "$A" --json >"$OUT/memory-$state.json"
    "$BIN" top "$A" --json >"$OUT/processes-$state.json"
  done
fi

if has fleet; then
  slot; "$BIN" on "$A" >>"$OUT/run.log"; unslot
  for n in 1 4; do
    while [ ${#UDIDS[@]} -lt $n ]; do
      guard; create; slot; "$BIN" on "$NEW" >>"$OUT/run.log"; unslot
    done
    log "fleet of $n: settling 20s"; sleep 20
    fast "list-$n" "$BIN list --json"
    fast "status-$n" "$BIN status $A --json"
    fast "measure-$n" "$BIN measure $A --json"
    fast "top-$n" "$BIN top --json"
  done
fi
log "done"
