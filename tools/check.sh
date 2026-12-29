#!/bin/bash
# Runs all checks of the project and prints one line for each. Logs are in $FERRITE_BUILD/logs.
# usage: tools/check.sh [part ...]
#   format   the source is formatted
#   lint     clippy finds no errors, warnings are in the logs
#   builds   every library and program builds for the Raspberry Pi
#   tests    the tests of all libraries and programs, on this computer
#   kernel   the tests of the kernel and of the USB driver in the emulator
# The name of a package, such as fe-ulib, runs only its tests. Without a name everything runs.
# Parts can run at the same time in several terminals. The exit code is 1 when something failed.
cd "$(dirname "$0")/.." || exit 1
. ./env.sh check || exit 1
export logs="$FERRITE_BUILD/logs"; mkdir -p "$logs"
failed=0

# The kernel uses these, they are built without floating point.
kernel_side="fe-abi fe-hal fe-bcm fe-dwc2 fe-genet fe-lan7515 fe-pcie fe-sd fe-usb fe-xhci fe-ext2 fe-fat fe-vfs fe-net fe-tty kernel"
crates="$(ls crates)"
programs="$(for d in user/*/; do basename "$d"; done)"
host="$(for p in $crates $programs xtask; do [ "$p" = ktest ] || echo "$p"; done)"
packages() { for p in "$@"; do printf -- '-p %s ' "$p"; done; }

# A package that only has the few lines of its placeholder
is_empty() {
  local d
  for d in "crates/$1" "user/$1" "$1"; do
    [ -d "$d/src" ] && [ "$(find "$d/src" -name '*.rs' -exec cat {} + | wc -l)" -lt 12 ] && return 0
  done
  return 1
}

# Prints one line for each package, from the log of a cargo command that kept going after errors
result() { # log, packages
  local log="$1" p; shift
  for p in "$@"; do
    if is_empty "$p"; then echo "empty   $p"
    elif grep -qE "could not compile \`$p\`" "$log"; then echo "FAILED  $p, see $log"; failed=1
    else echo "passed  $p"; fi
  done
  if ! grep -qE "Finished|could not compile" "$log"; then echo "FAILED  the command itself, see $log"; tail -3 "$log"; failed=1; fi
}

one_test() {
  local log="$logs/test-$1.txt" start=$SECONDS code sum
  if is_empty "$1"; then echo "empty   $1"; return 0; fi
  cargo test -p "$1" > "$log" 2>&1; code=$?
  sum="$(awk '/^test result:/ {p+=$4; f+=$6; i+=$8} END {printf "%d passed, %d failed, %d ignored", p, f, i}' "$log")"
  if [ $code = 0 ]; then echo "passed  $1: $sum, $((SECONDS - start)) s"
  else
    echo "FAILED  $1: $sum, see $log"
    grep -E "^error|^test .* FAILED|panicked at" "$log" | sort -u | head -6 | cut -c1-200
    return 1
  fi
}
export -f one_test is_empty

# One test that needs its own command
separate() { # title, name of the log, command ...
  local title="$1" log="$logs/$2.txt"; shift 2
  if "$@" > "$log" 2>&1 && grep -qE "^test result: ok. [1-9]" "$log"; then echo "passed  $title"
  else echo "FAILED  $title, see $log"; failed=1; fi
}

run_tests() { printf '%s\n' "$@" | xargs -P 4 -I{} bash -c 'one_test {}' || failed=1; }

part() {
  local user p
  case "$1" in
    format)
      if cargo fmt --all --check > "$logs/format.txt" 2>&1; then echo "passed  format"
      else
        echo "FAILED  format, see $logs/format.txt"; failed=1
        grep -E '^(Diff in|error)' "$logs/format.txt" | sed -E 's/:[0-9]+:?$//' | sort | uniq -c | head -20
      fi ;;
    lint)
      CARGO_TARGET_DIR="$CARGO_TARGET_DIR-lint" cargo clippy --keep-going --all-targets $(packages $host) > "$logs/lint.txt" 2>&1
      result "$logs/lint.txt" $host
      CARGO_TARGET_DIR="$CARGO_TARGET_DIR-lint" cargo clippy --release --target aarch64-unknown-none-softfloat -p kernel > "$logs/lint-kernel.txt" 2>&1
      result "$logs/lint-kernel.txt" kernel
      CARGO_TARGET_DIR="$CARGO_TARGET_DIR-lint" cargo clippy --release --target aarch64-unknown-none -p ktest > "$logs/lint-ktest.txt" 2>&1
      result "$logs/lint-ktest.txt" ktest ;;
    builds)
      cargo build --release --keep-going --target aarch64-unknown-none-softfloat $(packages $kernel_side) > "$logs/build-kernel.txt" 2>&1
      result "$logs/build-kernel.txt" $kernel_side
      user="$(for p in $crates $programs; do case " $kernel_side " in *" $p "*) ;; *) echo "$p" ;; esac; done)"
      cargo build --release --keep-going --target aarch64-unknown-none $(packages $user) > "$logs/build-user.txt" 2>&1
      result "$logs/build-user.txt" $user ;;
    tests)
      cargo build --tests --keep-going $(packages $host) > "$logs/build-tests.txt" 2>&1
      run_tests $host
      # Needs a release build, because the kernel has small stacks
      separate "fe-net on a small stack" test-fe-net-release cargo test --release -p fe-net small_stack ;;
    kernel)
      kernel/tools/test.sh || failed=1
      FE_QEMU="$FERRITE_QEMU" separate "fe-xhci with the emulated USB controller" test-fe-xhci-emulator \
        cargo test -p fe-xhci --test qemu -- --ignored ;;
    *) run_tests "$1" ;;
  esac
}

[ $# = 0 ] && set -- format lint builds tests kernel
for part in "$@"; do echo "--- $part"; part "$part"; done
exit $failed
