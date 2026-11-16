#!/bin/bash
# SPDX-License-Identifier: GPL-2.0-only
set -e
cd "$(dirname "$0")/../hello"
aarch64-linux-gnu-as -o hello.o hello.S
aarch64-linux-gnu-ld -T link.ld -o hello.elf hello.o
aarch64-linux-gnu-objcopy -O binary hello.elf hello.img
rm -f hello.o
ls -l hello.img; xxd hello.img | sed -n 1,4p
