#!/bin/bash
# run.sh "<kernel arguments>" <seconds> [more options for the emulator]
[ -n "$FERRITE_LLVM" ] || . "$(dirname "$0")/../../env.sh" kernel || exit 1
args="$1"; secs="$2"; shift 2
timeout --foreground "$secs" "${FERRITE_QEMU:?no emulator, run setup.sh}" -M raspi4b -kernel "$CARGO_TARGET_DIR/kernel8.img" \
  -dtb "$(dirname "$0")/../../third_party/firmware/bcm2711-rpi-4-b.dtb" -append "$args" \
  -display none -serial stdio -no-reboot "$@" < /dev/null 2>&1
echo "[emulator ended with code $?]"
