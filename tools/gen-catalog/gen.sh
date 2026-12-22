#!/bin/sh
# Regenerates crates/leansim-core/data/catalog.json from an upstream simslim version.
# Usage: tools/gen-catalog/gen.sh [simslim-version]   (default: the version in go.mod)
set -eu
cd "$(dirname "$0")"
if [ $# -gt 0 ]; then GOFLAGS=-mod=mod go get "github.com/mobai-app/simslim@$1"; fi
rev=$(go list -m -f '{{.Version}}' github.com/mobai-app/simslim)
SIMSLIM_REV="$rev" go run . > ../../crates/leansim-core/data/catalog.json
echo "catalog.json generated from simslim $rev"
