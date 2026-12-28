#!/bin/bash
# disk.sh [file]: makes a disk of 128 MiB with an MBR, a FAT32 partition and an ext2 partition.
# disk.sh check [file]: lets the usual Linux tools check both partitions.
set -e
PATH="$PATH:/usr/sbin:/sbin"
[ -n "$FERRITE_LLVM" ] || . "$(dirname "$0")/../../env.sh" kernel
[ "$1" = check ] && { check=1; shift; }
f="${1:-$CARGO_TARGET_DIR/disk.img}"
fat_start=8192 fat_blocks=131072   # 4 MiB, 64 MiB
ext_start=139264 ext_blocks=122880 # 68 MiB, 60 MiB
if [ -n "$check" ]; then
  part="$f.part"
  dd if="$f" of="$part" bs=512 skip=$fat_start count=$fat_blocks status=none conv=sparse
  echo "fsck.vfat:"; fsck.vfat -n "$part" || true
  dd if="$f" of="$part" bs=512 skip=$ext_start count=$ext_blocks status=none conv=sparse,notrunc
  truncate -s $((ext_blocks * 512)) "$part"
  dd if="$f" of="$part" bs=512 skip=$ext_start count=$ext_blocks status=none
  echo "e2fsck:"; e2fsck -fn "$part" 2>&1 || true
  rm -f "$part"
  exit
fi
rm -f "$f"
truncate -s 128M "$f"
printf 'label: dos\nstart=%s, size=%s, type=c, bootable\nstart=%s, size=%s, type=83\n' \
  $fat_start $fat_blocks $ext_start $ext_blocks | sfdisk -q "$f"
mkfs.vfat -F 32 -s 1 -n BOOT --offset $fat_start "$f" $((fat_blocks / 2)) > /dev/null
mkfs.ext2 -q -b 4096 -L data -E offset=$((ext_start * 512)) "$f" $((ext_blocks / 8))
echo "$f ready"
