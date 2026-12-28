#!/bin/bash
# Builds everything and runs all tests of the kernel in the emulator, four emulators at a time.
# usage: test.sh [group ...]     groups: kernel library basic memory terminal net disk-fat disk-ext2 speed
# Most of them use 384 MiB, so that the computer that runs this has some memory left.
# Logs are in $CARGO_TARGET_DIR/logs. The exit code is 1 when something failed.
here="$(cd "$(dirname "$0")" && pwd)"
logs="$CARGO_TARGET_DIR/logs"; mkdir -p "$logs"
img="$CARGO_TARGET_DIR/test.img"
"$here/mk.sh" 170 || exit 1
"$here/img.sh" || exit 1

one() { # name, seconds, kernel arguments, emulator options
  local name="$1" secs="$2" args="$3"; shift 3
  "$here/run.sh" "$args" "$secs" "$@" > "$logs/$name.txt" 2>&1
  if grep -qaE "$pattern" "$logs/$name.txt"; then echo "passed  $name  $(grep -aoE "ktest: .*" "$logs/$name.txt")"
  else echo "FAILED  $name, see $logs/$name.txt"; grep -aE "FAILED|kernel panic|error:|^at " "$logs/$name.txt" | head -5; return 1; fi
}
ktest() { local name="$1" secs="$2" list="$3"; shift 3; one "$name" "$secs" "panic=0 $PROFILE mem=${MEM:-384} init=/bin/ktest -- $list" -initrd "$img" "$@"; }

group() {
  local pattern='the first program has ended: Exited\(0\)'
  case "$1" in
    kernel) pattern='selftest: all [0-9]+ passed'; one kernel 60 "selftest panic=0" ;;
    library) one library 60 "panic=0 init=/bin/selftest" -initrd "$img" ;;
    basic) ktest basic 60 "proc devices input pipe-limits local-stream local-poll local-close local-names local-load bad-pointers bad-numbers" ;;
    memory) MEM=256 ktest memory 60 "rights areas memory-races hungry" ;;
    terminal) ktest terminal 60 "terminal jobs hang-up" ;;
    net) ktest net 60 "tcp net-errors net-load udp" -nic user ;;
    disk-*) local disk="$CARGO_TARGET_DIR/$1.img"
      "$here/disk.sh" "$disk" > /dev/null 2>&1
      ktest "$1" 100 "$1" -drive "if=sd,format=raw,file=$disk" || return 1
      "$here/disk.sh" check "$disk" > "$logs/$1-check.txt"
      if grep -qE "WARNING|errors|Fix|differ|orphan" "$logs/$1-check.txt"; then echo "FAILED  fsck after $1, see $logs/$1-check.txt"; return 1; fi
      echo "passed  fsck.vfat and e2fsck after $1" ;;
    speed) ktest speed 60 "speed" ;;
    *) echo "unknown group $1"; return 1 ;;
  esac
}
export -f one ktest group; export here logs img PROFILE
groups=("$@"); [ $# = 0 ] && groups=(disk-fat disk-ext2 memory basic net library terminal kernel)
printf '%s\n' "${groups[@]}" | xargs -P 4 -I{} bash -c 'group {}'
