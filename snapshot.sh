#!/bin/bash
# Local safety copy of the sources, kept on the second disk
set -euo pipefail
D=/run/media/zuu/backup2/ferrite_build/snapshots; mkdir -p "$D"
F="$D/$(date +%Y%m%d-%H%M%S)-${1:-manual}.tar.zst"
tar -C /home/zuu --exclude=ferrite/target --exclude=ferrite/out -c ferrite | zstd -q -10 -T4 -o "$F"
ls -la "$F" | awk '{print $5, $9}'
