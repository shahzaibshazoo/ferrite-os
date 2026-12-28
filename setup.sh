#!/bin/bash
# Prepares a Linux computer (x86-64 or ARM, 64 bit) for work on Ferrite.
# usage: ./setup.sh          installs what is missing: Rust, the libraries, the emulator
#        ./setup.sh check    only says what is there and what is missing
#
# Everything goes to $FERRITE_BUILD, by default ~/ferrite_build, or to the place named in local.env.
# Rust takes 1 GB, the emulator 1.5 GB while it is built, the output of all tests about 2 GB.
# Packages of the system are never installed by this script. It prints the command for them.
set -uo pipefail
cd "$(dirname "$0")" || exit 1
only_check=; [ "${1:-}" = check ] && only_check=1
given="${FERRITE_BUILD:-}"
if [ -f local.env ]; then set -a; . ./local.env; set +a; fi
B="${given:-${FERRITE_BUILD:-$HOME/ferrite_build}}"
export PATH="$B/bin:$PATH:/usr/sbin:/sbin"
machine="$(uname -m)"
QEMU=11.2.0
QEMU_SHA256=baae6eac4a6dbeffaff194e23f0fe7f72514480071bb2d0f0e9b70c3b4aaded5
missing=0

say() { printf '%-10s %s\n' "$1" "$2"; }
stop() { say STOP "$1"; exit 1; }

# The first list of packages is for the tests, the second one for building the emulator (Debian and Ubuntu names).
packages() { # "command or library:package" ...
  local want=() pair
  for pair in "$@"; do
    case "$pair" in
      lib/*) pkg-config --exists "$(echo "${pair#lib/}" | cut -d: -f1)" 2> /dev/null || want+=("${pair#*:}") ;;
      *) command -v "${pair%%:*}" > /dev/null || want+=("${pair#*:}") ;;
    esac
  done
  [ ${#want[@]} = 0 ] && return 0
  say missing "sudo apt-get install -y $(printf '%s\n' "${want[@]}" | sort -u | tr '\n' ' ')"
  missing=1; return 1
}

echo "build directory: $B"
packages cc:gcc curl:curl tar:tar xz:xz-utils python3:python3 sfdisk:fdisk blkid:util-linux mkfs.vfat:dosfstools \
  mke2fs:e2fsprogs mcopy:mtools ssh:openssh-client && say ok "programs for builds and tests"
[ -e /usr/lib/openssh/sftp-server ] || say note "openssh-sftp-server is not installed, one test of the emulated SSH client needs it"

# --- Rust
if [ -x "$B/cargo/bin/cargo" ]; then export RUSTUP_HOME="$B/rustup" CARGO_HOME="$B/cargo" PATH="$B/cargo/bin:$PATH"; fi
if ! command -v rustup > /dev/null; then
  if [ -n "$only_check" ]; then say missing "Rust, setup.sh installs it"; missing=1
  else
    command -v curl > /dev/null || stop "curl is needed to download Rust"
    mkdir -p "$B/dl" || stop "cannot create $B"
    url="https://static.rust-lang.org/rustup/dist/$machine-unknown-linux-gnu/rustup-init"
    curl -fsSL -o "$B/dl/rustup-init" "$url" && curl -fsSL -o "$B/dl/rustup-init.sha256" "$url.sha256" || stop "download of Rust failed"
    [ "$(cut -d' ' -f1 "$B/dl/rustup-init.sha256")" = "$(sha256sum "$B/dl/rustup-init" | cut -d' ' -f1)" ] || stop "checksum of rustup-init is wrong"
    chmod +x "$B/dl/rustup-init"
    export RUSTUP_HOME="$B/rustup" CARGO_HOME="$B/cargo" PATH="$B/cargo/bin:$PATH"
    "$B/dl/rustup-init" -y -q --no-modify-path --profile minimal --default-toolchain none || stop "rustup did not install"
  fi
fi
if command -v rustup > /dev/null; then
  # Reads rust-toolchain.toml and installs that version with its targets
  if [ -z "$only_check" ] && [ -z "${RUSTUP_TOOLCHAIN:-}" ]; then rustup toolchain install || stop "the Rust toolchain did not install"; fi
  if version="$(rustc --version 2> /dev/null)"; then say ok "$version"; else say missing "the Rust toolchain"; missing=1; fi
fi

# --- libraries from crates.io, afterwards builds work without a network
if [ -z "$only_check" ]; then
  cargo fetch --locked --quiet && cargo fetch --locked --quiet --manifest-path kernel/tools/mkimg/Cargo.toml || stop "the libraries could not be downloaded"
  say ok "libraries downloaded"
fi

# --- the emulator: the Ethernet and PCIe parts of the Raspberry Pi 4 came with QEMU 11.2
good_emulator() {
  command -v "$1" > /dev/null || return 1
  local v; v="$("$1" --version | sed -nE '1s/.*version ([0-9.]+).*/\1/p')"
  printf '11.1.90\n%s\n' "$v" | sort -VC && "$1" -M help | grep -q raspi4b && say ok "emulator $v, $(command -v "$1")"
}
if ! good_emulator "$B/bin/qemu-pi4" && ! good_emulator qemu-system-aarch64; then
  if [ -n "$only_check" ]; then say missing "QEMU 11.2 or later, setup.sh builds it"; missing=1
  else
    packages ninja:ninja-build pkg-config:pkg-config g++:g++ bzip2:bzip2 lib/glib-2.0:libglib2.0-dev lib/pixman-1:libpixman-1-dev \
      lib/slirp:libslirp-dev || stop "these packages are needed to build the emulator, then run setup.sh again"
    python3 -c 'import ensurepip, venv' 2> /dev/null || stop "sudo apt-get install -y python3-venv, then run setup.sh again"
    mkdir -p "$B/dl" "$B/src" "$B/bin"
    f="$B/dl/qemu-$QEMU.tar.xz"
    [ -f "$f" ] || curl -fL --progress-bar -o "$f" "https://download.qemu.org/qemu-$QEMU.tar.xz" || stop "download of the emulator failed"
    [ "$(sha256sum "$f" | cut -d' ' -f1)" = "$QEMU_SHA256" ] || stop "checksum of $f is wrong"
    # The sources of firmware for other computers are most of the archive and not needed.
    tar -xJf "$f" -C "$B/src" --exclude="qemu-$QEMU/roms/*/*" || stop "the archive could not be unpacked"
    mkdir -p "$B/src/build-qemu" && cd "$B/src/build-qemu" || exit 1
    echo "building the emulator, log in $B/src/build-qemu/setup.log"
    { "$B/src/qemu-$QEMU/configure" --prefix="$B/qemu" --target-list=aarch64-softmmu --without-default-features \
        --enable-system --enable-tcg --enable-slirp --enable-pixman --enable-vnc --enable-fdt=internal --disable-docs --disable-werror &&
      ninja && ninja install; } > setup.log 2>&1 || { tail -20 setup.log; stop "the emulator did not build"; }
    cd - > /dev/null || exit 1
    printf '#!/bin/sh\nexec "%s" "$@"\n' "$B/qemu/bin/qemu-system-aarch64" > "$B/bin/qemu-pi4"; chmod +x "$B/bin/qemu-pi4"
    good_emulator "$B/bin/qemu-pi4" || stop "the new emulator does not start"
    say note "$B/src and $B/dl are not needed any more"
  fi
fi

if [ $missing = 0 ]; then echo "ready. Next: tools/check.sh"; else echo "something is missing, see above"; exit 1; fi
