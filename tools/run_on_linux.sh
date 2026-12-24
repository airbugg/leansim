#!/bin/sh
# Runs a Linux program of this Mac's in Colima's VM: tools/run_on_linux.sh program [argument...]. Cargo calls it for each
# test program. It is sent over, because Colima sees only some of this Mac's folders, and replaces the one from before.
set -eu
# It may be off, to save memory.
colima status > /dev/null 2>&1 || colima start >&2
program=$1
shift
COPYFILE_DISABLE=1 tar -c --no-xattrs -C "$(dirname "$program")" -s '/.*/program/' "$(basename "$program")" | colima ssh -- sh -c '
  mkdir -p ~/.cache/leansim-checks && cd ~/.cache/leansim-checks && tar -x && exec ./program "$@"' sh "$@"
