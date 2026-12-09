#!/bin/bash
# SPDX-License-Identifier: GPL-2.0-only
# Builds a bootable microSD image: U-Boot at sector 64 (Rockchip's layout), a GPT, and an ext4 boot
# partition with extlinux. Usage: make-sd-image.sh <kernel Image> [out.img]. No root needed.
# Env: DTB=<file> (default boot/rk3566-rock-3c.dtb; vendor U-Boot cannot boot an Image without one),
#      INITRD=<file> to put on the partition as /disk.img and have U-Boot load as the initrd (Metallium's RAM disk),
#      BOOTLOADER=<disk image> to copy sectors 64..32767 from (e.g. Armbian's, which is known to boot this board).
set -e
HERE="$(cd "$(dirname "$0")/.." && pwd)"
KERNEL="${1:?usage: $0 <kernel Image> [out.img]}"
OUT="${2:-$HERE/rock3c-sd.img}"
STAGE="$(mktemp -d)"; trap 'rm -rf "$STAGE"' EXIT
mkdir -p "$STAGE/extlinux"
cp "$KERNEL" "$STAGE/metal.img"
DTB="${DTB:-$HERE/boot/rk3566-rock-3c.dtb}"
cp "$DTB" "$STAGE/board.dtb"
INITRD_LINE=""
if [ -n "$INITRD" ]; then cp "$INITRD" "$STAGE/disk.img"; INITRD_LINE="  initrd /disk.img"; fi
cat > "$STAGE/extlinux/extlinux.conf" <<CONF
default metal
timeout 10
label metal
  menu label Metallium-OS
  kernel /metal.img
  fdt /board.dtb
$INITRD_LINE
CONF
START=32768                       # sector 32768 = 16 MiB, after U-Boot (sector 64 .. ~9.6 MB)
PART_MB=128
DATA_START=$((START + PART_MB*2048))   # partition 2: Metallium's persistent /data region (raw sectors, 10 MiB; the block driver initialises it on first use)
DATA_SECTORS=20480
rm -f "$OUT"; truncate -s $(( (DATA_START + DATA_SECTORS) / 2048 + 1 ))M "$OUT"
sfdisk -q "$OUT" <<SFD
label: gpt
first-lba: $START
start=$START, size=$((PART_MB*2048)), type=0FC63DAF-8483-4772-8E79-3D69D8477DE4, name=boot, attrs="LegacyBIOSBootable"
start=$DATA_START, size=$DATA_SECTORS, type=0FC63DAF-8483-4772-8E79-3D69D8477DE4, name=metaldata
SFD
if [ -n "$BOOTLOADER" ]; then dd if="$BOOTLOADER" of="$OUT" bs=512 skip=64 seek=64 count=$((START-64)) conv=notrunc status=none
else dd if="$HERE/boot/u-boot-rockchip.bin" of="$OUT" seek=64 conv=notrunc status=none; fi
mke2fs -q -t ext4 -L METALBOOT -d "$STAGE" -E offset=$((START*512)) "$OUT" ${PART_MB}M
echo "wrote $OUT"; sfdisk -l "$OUT" | tail -4
