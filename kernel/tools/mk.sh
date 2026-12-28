#!/bin/bash
# Builds the kernel image. Shows errors in full and only counts warnings. Source env.sh first.
cd "$(dirname "$0")/../.." && [ -n "$CARGO_TARGET_DIR" ] || { echo "source env.sh first"; exit 1; }
mkdir -p "$CARGO_TARGET_DIR"; L="$CARGO_TARGET_DIR/build.log"
if ! cargo build --release -p kernel --target aarch64-unknown-none-softfloat > "$L" 2>&1; then
  echo "BUILD FAILED"; grep -nE "^error" -A14 "$L" | cut -c1-300 | head -${1:-90}; exit 1
fi
OBJ=$(ls -d "$RUSTUP_HOME"/toolchains/*/lib/rustlib/x86_64*/bin | head -1)
E="$CARGO_TARGET_DIR/aarch64-unknown-none-softfloat/release/kernel"
"$OBJ/llvm-objcopy" -O binary "$E" "$CARGO_TARGET_DIR/kernel8.img" || exit 1
echo "built, $(stat -c %s "$CARGO_TARGET_DIR/kernel8.img") bytes, $(grep -c '^warning' "$L") warning lines"
