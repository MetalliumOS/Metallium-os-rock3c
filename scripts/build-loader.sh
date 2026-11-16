#!/bin/bash
# SPDX-License-Identifier: GPL-2.0-only
set -e
cd "$(dirname "$0")/../loader"
aarch64-linux-gnu-as -o loader.o loader.S
aarch64-linux-gnu-ld -T link.ld -o loader.elf loader.o
aarch64-linux-gnu-objcopy -O binary loader.elf loader.img
rm -f loader.o loader.elf
ls -l loader.img
