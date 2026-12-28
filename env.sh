# Build environment, for bash and zsh. Usage: source env.sh [name]
# Jobs that run at the same time pass different names, then their builds do not wait for each other.
#
# FERRITE_BUILD is the place for everything large: build output, and the toolchain and the emulator
# when setup.sh has installed them. The default is ~/ferrite_build. Settings for one computer go into
# the file local.env next to this one, for example:   FERRITE_BUILD=/path/on/a/large/disk
FERRITE_SOURCE="$(cd "$(dirname "${BASH_SOURCE[0]:-${(%):-%x}}")" && pwd)"
_ferrite_given="${FERRITE_BUILD:-}"
if [ -f "$FERRITE_SOURCE/local.env" ]; then set -a; . "$FERRITE_SOURCE/local.env"; set +a; fi
export FERRITE_BUILD="${_ferrite_given:-${FERRITE_BUILD:-$HOME/ferrite_build}}"; unset _ferrite_given
if [ ! -d "$FERRITE_BUILD" ]; then
  echo "ferrite: $FERRITE_BUILD does not exist. Run ./setup.sh first, or connect the disk it is on." >&2
  return 1 2>/dev/null || exit 1
fi
if [ -x "$FERRITE_BUILD/cargo/bin/cargo" ]; then
  export RUSTUP_HOME="$FERRITE_BUILD/rustup" CARGO_HOME="$FERRITE_BUILD/cargo"
  case ":$PATH:" in *":$CARGO_HOME/bin:"*) ;; *) export PATH="$FERRITE_BUILD/bin:$CARGO_HOME/bin:$PATH" ;; esac
fi
if ! command -v rustc > /dev/null; then
  echo "ferrite: no Rust toolchain found. Run ./setup.sh first." >&2
  return 1 2>/dev/null || exit 1
fi
# llvm-objcopy, llvm-strip and llvm-nm of the toolchain
export FERRITE_LLVM="$(dirname "$(rustc --print target-libdir)")/bin"
# The emulator needs the Ethernet and PCIe models of QEMU 11.2 or later.
if [ -x "$FERRITE_BUILD/bin/qemu-pi4" ]; then export FERRITE_QEMU="$FERRITE_BUILD/bin/qemu-pi4"
else export FERRITE_QEMU="${FERRITE_QEMU:-$(command -v qemu-system-aarch64)}"; fi
export CARGO_TARGET_DIR="$FERRITE_BUILD/target/${1:-main}"
export CARGO_INCREMENTAL=0 CARGO_TERM_COLOR=never
# Test builds without debug information, they would fill the disk. Panics still show file and line.
export CARGO_PROFILE_DEV_DEBUG=false
