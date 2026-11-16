#!/bin/bash
# SPDX-License-Identifier: GPL-2.0-only
# Hot-swap an SD card on this laptop, whose Realtek reader never reports insert/remove events:
# unload the reader driver, let you swap the card, load the driver (which scans the slot, like at boot).
# Run with sudo.
set -e
umount /dev/mmcblk0* 2>/dev/null || true
modprobe -r rtsx_pci_sdmmc rtsx_pci
echo "Reader driver unloaded. Remove the card, put the new one in (push until it clicks)."
read -r -p "Press Enter when the card is in the slot... " _
modprobe rtsx_pci
modprobe rtsx_pci_sdmmc
sleep 6
journalctl -k --no-pager | grep -E "mmc0: new|mmcblk0:" | tail -3
lsblk -o NAME,SIZE,RM,LABEL | grep -v -E "loop|nvme"
