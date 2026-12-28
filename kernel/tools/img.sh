#!/bin/bash
# Builds test.img with the example programs of the user library in /bin.
set -e
here="$(cd "$(dirname "$0")" && pwd)"; O="$CARGO_TARGET_DIR"; T=aarch64-unknown-none
cargo build -q --offline --release --manifest-path "$here/../../Cargo.toml" -p fe-ulib --target $T --examples 2>&1 | grep -E "^error" -A9 || true
cargo build -q --offline --release --manifest-path "$here/../../Cargo.toml" -p ktest --target $T 2>&1 | grep -E "^error" -A14 || true
cargo build -q --offline --release --manifest-path "$here/mkimg/Cargo.toml" --target-dir "$O/mkimg-build"
strip=$(ls "$RUSTUP_HOME"/toolchains/*/lib/rustlib/*/bin/llvm-strip 2>/dev/null | head -1)
for p in selftest hello ktest; do
  f="$O/$T/release/examples/$p"; [ -f "$f" ] || f="$O/$T/release/$p"
  if [ -n "$strip" ]; then "$strip" --strip-debug -o "$O/$p.elf" "$f"; else cp "$f" "$O/$p.elf"; fi
done
printf 'root:x:0:0:root:/root:/bin/sh\n' > "$O/passwd"
"$O/mkimg-build/release/mkimg" "$O/test.img" /bin /dev /proc /tmp /run /etc /root /home /mnt \
  "/bin/selftest=$O/selftest.elf" "/bin/hello=$O/hello.elf" "/bin/ktest=$O/ktest.elf" "/etc/passwd=$O/passwd:644"
