#!/bin/sh
# Print the release installer with its one empty commit line filled in.
set -eu
export LC_ALL=C
case ${1:-} in *[!0-9a-f]*) commit= ;; *) commit=${1:-} ;; esac
[ "${#commit}" = 40 ] || { echo "Give the full commit hash." >&2; exit 1; }
awk -v commit="$commit" '
  /^[[:blank:]]*commit=/ { assignments++ }
  /^[[:blank:]]*commit=$/ { $0 = $0 commit; stamped = 1 }
  { print }
  END {
    if (assignments != 1 || !stamped) {
      print "Expected one empty commit line in install.sh." > "/dev/stderr"
      exit 1
    }
  }
' install.sh
