#!/bin/bash
# SPDX-License-Identifier: GPL-2.0-only
# Copy the system on the SD card (bootloader, boot partition [, data area]) to the eMMC using U-Boot's own mmc commands, and
# verify it with CRC32. The board boots from the eMMC afterwards (the boot ROM tries eMMC before SD), so the SD card can be removed.
#   scripts/install-emmc.sh          copies sectors 0..294911 (bootloader + boot partition): the eMMC's /data area is kept
#   scripts/install-emmc.sh --all    copies everything up to sector 315391 including the /data area (factory contents)
# Needs: the card with the image in the SD slot, the serial adapter connected. WARNING: overwrites the eMMC from sector 0.
set -e
HERE="$(cd "$(dirname "$0")/.." && pwd)"
if [ "$1" = "--all" ]; then CNT=0x4d000; BYTES=0x9a00000; else CNT=0x48000; BYTES=0x9000000; fi
python3 -I "$HERE/scripts/uboot-shell.py" \
  "mmc dev 1" "mmc read 0x20000000 0 $CNT" \
  "mmc dev 0" "mmc write 0x20000000 0 $CNT" "mmc read 0x40000000 0 $CNT" \
  "crc32 0x20000000 $BYTES" "crc32 0x40000000 $BYTES"
echo "compare the two crc32 values above: they must be equal"
