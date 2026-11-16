#!/bin/bash
# SPDX-License-Identifier: GPL-2.0-only
# Keeps the laptop's Realtek RTS5228 SD reader (10ec:5228) and its AMD PCIe bridge (1022:14ee) out of
# runtime suspend, so inserting a card while the system is running is noticed. Run with sudo.
set -e
cat > /etc/udev/rules.d/90-rtsx-no-runtime-pm.rules <<'RULE'
ACTION=="add", SUBSYSTEM=="pci", ATTR{vendor}=="0x10ec", ATTR{device}=="0x5228", ATTR{power/control}="on"
ACTION=="add", SUBSYSTEM=="pci", ATTR{vendor}=="0x1022", ATTR{device}=="0x14ee", ATTR{power/control}="on"
RULE
udevadm control --reload
# apply right now
echo on > /sys/bus/pci/devices/0000:03:00.0/power/control
echo on > /sys/bus/pci/devices/0000:00:02.2/power/control
# reload the reader driver so it starts clean with the card in the slot
modprobe -r rtsx_pci_sdmmc rtsx_pci 2>/dev/null || true
sleep 2
modprobe rtsx_pci; modprobe rtsx_pci_sdmmc
sleep 6
echo "--- kernel says:"; journalctl -k --no-pager | grep -E "mmc0: new|mmcblk0:" | tail -3
echo "--- block devices:"; lsblk -o NAME,SIZE,RM,LABEL | grep -v -E "loop|nvme"
