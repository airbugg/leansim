#!/bin/sh
# Print the release installer with its one empty commit line filled in.
set -eu
LC_ALL=C awk -v commit="$1" '
  /^[[:blank:]]*commit=/ { assignments++ }
  /^[[:blank:]]*commit=$/ { $0 = $0 commit; stamped = 1 }
  { print }
  END {
    if (assignments != 1 || !stamped || length(commit) != 40 || commit !~ /^[0-9a-f]+$/) {
      print "Expected one empty commit line in install.sh and a full commit hash." > "/dev/stderr"
      exit 1
    }
  }
' install.sh
