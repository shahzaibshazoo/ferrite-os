# Build environment. Usage: source /home/zuu/ferrite/env.sh [name]
# The toolchain, the emulator and all build output live on the second disk.
# Every parallel job passes its own name so that builds do not wait for each other.
export FERRITE_BUILD="${FERRITE_BUILD:-/run/media/zuu/backup2/ferrite_build}"
if [ ! -x "$FERRITE_BUILD/cargo/bin/cargo" ]; then
  echo "ferrite: toolchain not found at $FERRITE_BUILD, is the backup2 disk connected and mounted?" >&2
  return 1 2>/dev/null || exit 1
fi
export RUSTUP_HOME="$FERRITE_BUILD/rustup" CARGO_HOME="$FERRITE_BUILD/cargo"
case ":$PATH:" in *":$CARGO_HOME/bin:"*) ;; *) export PATH="$FERRITE_BUILD/bin:$CARGO_HOME/bin:$PATH" ;; esac
export CARGO_TARGET_DIR="$FERRITE_BUILD/target/${1:-main}"
export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-2}" CARGO_INCREMENTAL=0 CARGO_TERM_COLOR=never
# Test builds without debug information, they would fill the disk. Panics still show file and line.
export CARGO_PROFILE_DEV_DEBUG=false
