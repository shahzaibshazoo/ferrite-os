#!/bin/bash
# Builds everything and runs all tests of the kernel in the emulator. The group "kernel" runs alone, because
# it measures time and fails on a busy computer. The others run together, one for every two cores, at most four.
# usage: test.sh [group ...]     groups: kernel library basic memory terminal net disk-fat disk-ext2 usb speed
# A new check of user/ktest runs only when its name is in one of the groups below.
# Most of them use 384 MiB, so that the computer that runs this has some memory left.
# Logs are in $CARGO_TARGET_DIR/logs. The exit code is 1 when something failed.
here="$(cd "$(dirname "$0")" && pwd)"
[ -n "$FERRITE_LLVM" ] || . "$here/../../env.sh" kernel || exit 1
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
    basic) ktest basic 60 "proc devices input pipe-limits pipe-quota klog-rights read-fault open-emfile shm-seeded entropy-write fb-mode-busy fb-dev file-flags dgram-msgsize local-stream local-poll local-close local-names local-load bad-pointers bad-numbers" ;;
    memory) MEM=256 ktest memory 60 "rights areas memory-races hungry" ;;
    terminal) ktest terminal 60 "terminal jobs hang-up ioctl-rights ctty-rights pty-eof" ;;
    net) ktest net 60 "tcp net-errors net-load udp" -nic user ;;
    disk-*) local disk="$CARGO_TARGET_DIR/$1.img"
      "$here/disk.sh" "$disk" > /dev/null 2>&1
      ktest "$1" 100 "$1" -drive "if=sd,format=raw,file=$disk" || return 1
      "$here/disk.sh" check "$disk" > "$logs/$1-check.txt"
      if grep -qE "WARNING|errors|Fix|differ|orphan" "$logs/$1-check.txt"; then echo "FAILED  fsck after $1, see $logs/$1-check.txt"; return 1; fi
      echo "passed  fsck.vfat and e2fsck after $1" ;;
    usb) local disk="$CARGO_TARGET_DIR/usb.img" qmp="$CARGO_TARGET_DIR/usb.qmp"
      "$here/disk.sh" "$disk" > /dev/null 2>&1
      rm -f "$qmp" "$logs/usb.txt"
      python3 "$here/usb_qmp.py" "$qmp" "$logs/usb.txt" &
      local qmp_pid=$!
      local rc=0
      ktest usb 120 "usb-enum usb-hid usb-storage usb-hotplug" \
        -qmp "unix:$qmp,server,nowait" \
        -device qemu-xhci,msi=off,msix=off,id=xhci,bus=pcie.1 \
        -device usb-kbd,bus=xhci.0 \
        -device usb-tablet,bus=xhci.0 \
        -drive "if=none,id=stick,format=raw,file=$disk" \
        -device usb-storage,id=usbstick,drive=stick,bus=xhci.0 || rc=1
      kill "$qmp_pid" 2>/dev/null; wait "$qmp_pid" 2>/dev/null; rm -f "$qmp"
      [ $rc = 0 ] || return 1
      "$here/disk.sh" check "$disk" > "$logs/usb-check.txt"
      if grep -qE "WARNING|errors|Fix|differ|orphan" "$logs/usb-check.txt"; then echo "FAILED  fsck after usb, see $logs/usb-check.txt"; return 1; fi
      echo "passed  fsck.vfat and e2fsck after usb" ;;
    speed) ktest speed 60 "speed" ;;
    *) echo "unknown group $1"; return 1 ;;
  esac
}
export -f one ktest group; export here logs img PROFILE
groups=("$@"); [ $# = 0 ] && groups=(kernel disk-fat disk-ext2 usb memory basic net library terminal)
failed=0; together=()
for g in "${groups[@]}"; do if [ "$g" = kernel ]; then group kernel || failed=1; else together+=("$g"); fi; done
at_once=$(($(nproc) / 2)); [ $at_once -gt 4 ] && at_once=4; [ $at_once -lt 1 ] && at_once=1
[ ${#together[@]} = 0 ] || printf '%s\n' "${together[@]}" | xargs -P $at_once -I{} bash -c 'group {}' || failed=1
exit $failed
