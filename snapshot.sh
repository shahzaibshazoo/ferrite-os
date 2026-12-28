#!/bin/bash
# Local safety copy of the sources in $FERRITE_BUILD/snapshots, next to the copy that git keeps
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"; . "$here/env.sh"
D="$FERRITE_BUILD/snapshots"; mkdir -p "$D"
F="$D/$(date +%Y%m%d-%H%M%S)-${1:-manual}.tar.zst"
tar -C "$here" --exclude=./target --exclude=./out -c . | zstd -q -10 -T4 -o "$F"
stat -c '%s %n' "$F"
